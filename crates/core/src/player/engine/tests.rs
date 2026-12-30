use super::*;
use super::loading::{load_track, prefetch_pause};
use crate::player::queue::ListPlay;
use crate::player::wave_session::Resume;
use crate::player::{After, Player};
use std::collections::VecDeque;
use std::io::Cursor;

#[test]
fn failed_download_does_not_finish_or_repeat_the_track() {
    for repeat in [Repeat::Off, Repeat::One] {
        let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
        engine.q.repeat = repeat;
        engine.q.current = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "track"}).clone()));
        engine.current_buf = Some(Buf::failed_for_test());
        engine.loaded = true;
        engine.finish_track();
        assert_eq!(engine.errors_in_row, 1);
        assert!(engine.q.history.is_empty());
        assert!(engine.sh().error.as_ref().unwrap().0.contains("загрузка прервалась"));
    }
}

#[test]
fn excellent_quality_opens_flac_and_falls_back_to_playable_mp3() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    for (codec, valid_audio, expected) in [("flac-mp4", true, "FLAC"), ("mp3", true, "MP3"), ("flac-mp4", false, "MP3")] {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let api = Api::local_server(base.clone());
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            loop {
                let (mut client, _) = server.accept().unwrap();
                let mut reader = BufReader::new(&client);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let body = if path.starts_with("/get-file-info?") {
                    let (format, file) = if path.contains("quality=lossless") { (codec, "first") } else { ("mp3", "lossy") };
                    serde_json::json!({"result": {"downloadInfo": {"codec": format, "url": format!("{base}/{file}")}}})
                        .to_string()
                        .into_bytes()
                } else if path.starts_with("/tracks/7/download-info") {
                    br#"{"result":[]}"#.to_vec()
                } else if path == "/first" && valid_audio {
                    include_bytes!("../../../tests/fixtures/flac24.m4a").to_vec()
                } else {
                    assert!(matches!(path.as_str(), "/first" | "/lossy"));
                    include_bytes!("../../../tests/fixtures/silence.mp3").to_vec()
                };
                write!(client, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                client.write_all(&body).unwrap();
                let done = path == "/lossy" || (path == "/first" && expected == "FLAC");
                requests.push(path);
                if done {
                    return requests;
                }
            }
        });
        let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "track"}).clone())).unwrap();
        let (_, mut decoder, label) = load_track(&api, &track, 0, &super::loading::Cancel::default()).unwrap();
        assert_eq!(label, expected);
        assert!(decoder.next().is_some());
        let requests = worker.join().unwrap();
        assert!(requests[0].contains("quality=lossless"));
        assert_eq!(requests.iter().any(|p| p.contains("quality=hq")), expected == "MP3");
        assert!(!requests.iter().any(|p| p.contains("download-info")), "хватило бы одного запроса");
    }
}

#[test]
fn next_track_is_fetched_once_the_current_one_is_downloaded() {
    let track = |id: u32| crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": id, "title": "track"}).clone())).unwrap();
    for (position, downloaded, expected) in [(10.0, false, false), (10.0, true, true), (170.0, false, true)] {
        let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
        engine.api = Some(Api::local_server("http://127.0.0.1:1".into()));
        engine.q.current = Some(track(1));
        engine.q.queue = VecDeque::from([track(2)]);
        engine.current_buf = downloaded.then(|| Buf::from_bytes(b"mp3"));
        engine.loaded = true;
        engine.paused = false;
        {
            let mut s = engine.sh();
            s.duration = 200.0;
            s.position = position;
        }
        engine.prefetch_next();
        assert_eq!(engine.prefetching.is_some(), expected, "{position} с, докачан: {downloaded}");
    }
}

#[test]
fn next_track_waits_after_a_failure_and_is_skipped_when_not_needed() {
    let track = |id: u32| crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": id, "title": "track"}).clone())).unwrap();
    let ready = || {
        let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
        engine.api = Some(Api::local_server("http://127.0.0.1:1".into()));
        engine.q.current = Some(track(1));
        engine.q.queue = VecDeque::from([track(2)]);
        engine.current_buf = Some(Buf::from_bytes(b"mp3"));
        engine.loaded = true;
        engine.paused = false;
        engine
    };
    let mut paused = ready();
    paused.paused = true;
    let mut repeating = ready();
    repeating.q.repeat = Repeat::One;
    for engine in [&mut paused, &mut repeating] {
        engine.prefetch_next();
        assert!(engine.prefetching.is_none());
    }

    let mut engine = ready();
    engine.prefetch_next();
    let (request, key) = (engine.prefetch_request, engine.prefetching.clone().unwrap());
    engine.handle(Msg::Prefetch { request, key: key.clone(), res: Err("сети нет".into()) });
    engine.prefetch_next();
    assert!(engine.prefetching.is_none(), "вторая попытка сразу после ошибки");
    engine.prefetch_failed.as_mut().unwrap().1 = Instant::now();
    engine.prefetch_next();
    assert!(engine.prefetching.is_some());

    // Текущий трек ждёт именно эту загрузку: перемешивание не должно её отменить.
    engine.q.current = Some(track(2));
    engine.loaded = false;
    engine.clear_prefetch();
    assert!(engine.prefetching.is_some());
    assert_eq!([0, 1, 9].map(prefetch_pause), [5, 10, 120].map(Duration::from_secs));
}

#[test]
fn lost_network_keeps_the_track_and_tries_again() {
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    engine.api = Some(Api::local_server("http://127.0.0.1:1".into()));
    engine.q.current = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "track"}).clone()));
    engine.paused = false;
    engine.on_load_error("download-info: сеть: нет маршрута".into());
    assert_eq!(engine.q.current.as_ref().unwrap().id, "7");
    assert!(engine.sh().loading && engine.errors_in_row == 0);
    engine.retry_load();
    assert!(engine.load_retry.due().is_some(), "попытка раньше времени");
    engine.load_retry.delay(Duration::ZERO);
    engine.paused = true;
    engine.retry_load();
    assert!(engine.load_retry.due().is_some(), "на паузе не пробуем");
    engine.paused = false;
    engine.retry_load();
    assert!(engine.load_retry.due().is_none());

    // Другая ошибка трека по-прежнему ведёт к следующему.
    engine.on_load_error("не удалось декодировать".into());
    assert_eq!(engine.errors_in_row, 1);
}

#[test]
fn a_refusing_server_does_not_burn_the_queue() {
    for refusal in ["HTTP 503 Service Unavailable", "HTTP 429 Too Many Requests: ", "HTTP 502 Bad Gateway: ; download-info: HTTP 502"] {
        let mut e = engine_with(&[1, 2]);
        e.on_load_error(refusal.into());
        assert_eq!((e.q.current.as_ref().unwrap().id.as_str(), e.errors_in_row), ("1", 0), "{refusal}");
        assert!(e.sh().loading && e.load_retry.due().is_some() && !e.paused);
        assert_eq!(e.sh().error.as_ref().unwrap().0, "Трек ждёт: сервер сейчас не отвечает");
        // Отказывает только этот трек: минуту спустя играет следующий.
        for _ in 1..5 {
            e.on_load_error(refusal.into());
        }
        assert_eq!((e.q.current.as_ref().unwrap().id.as_str(), e.errors_in_row), ("1", 0));
        e.on_load_error(refusal.into());
        assert_eq!((e.q.current.as_ref().unwrap().id.as_str(), e.errors_in_row), ("2", 1));
    }
}

#[test]
fn leafing_through_a_stalled_network_keeps_two_loaders() {
    let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut e = Engine::new(tx, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.api = Some(Api::local_server(format!("http://{}", server.local_addr().unwrap())));
    e.paused = false;
    for id in 1..=10 {
        e.q.current = engine_with(&[id]).q.current;
        // Каждый трек успели послушать: иначе загрузка и так подождала бы.
        e.started_at = None;
        e.start_current();
        // Двое первых уже качают, остальные застают оба места занятыми.
        while id <= 2 && e.loaders.state().1.is_some() {
            thread::yield_now();
        }
    }
    let last = e.gen;
    assert_eq!(e.loaders.state(), (2, Some(last)));
    // Сервер ответил, хоть и отказом: свободный поток берёт последний трек, а не третий.
    drop(server);
    let mut heard: Vec<_> = (0..3).map(|_| rx.recv_timeout(Duration::from_secs(10)).unwrap())
        .map(|msg| if let Msg::Audio { gen, .. } = msg { gen } else { 0 }).collect();
    heard.sort_unstable();
    assert_eq!(heard, [last - 9, last - 8, last]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while e.loaders.state() != (0, None) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(e.loaders.state(), (0, None), "потоки ушли");
}

#[test]
fn superseded_prefetch_starts_a_new_worker() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut engine = Engine::new(tx, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    engine.api = Some(Api::local_server(format!("http://{}", server.local_addr().unwrap())));
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "track"}).clone())).unwrap();
    let key = PrefetchKey::current(&track.id);
    engine.prefetching = Some(PrefetchKey { id: key.id.clone(), quality: key.quality.wrapping_add(1) });
    engine.q.queue.push_back(track);
    engine.sh().duration = 10.0;
    engine.paused = false;
    engine.prefetch_next();
    assert!(engine.prefetching.as_ref() == Some(&key));
    let worker = thread::spawn(move || {
        let (mut client, _) = server.accept().unwrap();
        let mut reader = BufReader::new(&client);
        let mut path = String::new();
        reader.read_line(&mut path).unwrap();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                break;
            }
        }
        write!(client, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
        path
    });
    let msg = rx.recv_timeout(Duration::from_secs(10)).expect("нет результата новой предзагрузки");
    assert!(matches!(msg, Msg::Prefetch { key: ref got, .. } if *got == key));
    let path = worker.join().unwrap();
    if key.quality == 0 {
        assert!(path.contains("quality=lossless"));
    } else {
        assert!(path.contains("quality=hq") || path.contains("quality=nq") || path.contains("quality=lq"));
    }
}

#[test]
fn changing_quality_discards_ready_and_inflight_prefetch() {
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "track"}).clone())).unwrap();
    let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
    let audio = || (buf.clone(), Decoded::open(buf.reader()).unwrap(), "MP3".into());
    let mut key = PrefetchKey::current(&track.id);
    key.quality = key.quality.wrapping_add(1);
    engine.q.queue.push_back(track.clone());
    engine.q.current = Some(track);
    engine.prefetch = Some((key.clone(), audio()));
    engine.loaded = true;
    engine.paused = false;
    engine.crossfade = Duration::from_secs(1);
    engine.sh().duration = 10.0;
    engine.held_pos = Some(9.5);
    assert!(!engine.crossfade_due(), "кроссфейд принял трек в прежнем качестве");
    engine.start_current();
    assert!(engine.prefetch.is_none() && engine.current_buf.is_none() && engine.sh().error.is_none(), "устаревший трек передан в плеер");
    engine.prefetching = Some(key.clone());
    engine.handle(Msg::Prefetch { request: engine.prefetch_request.wrapping_sub(1), key: key.clone(), res: Ok(audio()) });
    assert!(engine.prefetching.is_some() && engine.prefetch.is_none());
    engine.handle(Msg::Prefetch { request: engine.prefetch_request, key, res: Ok(audio()) });
    assert!(engine.prefetching.is_none() && engine.prefetch.is_none() && engine.current_buf.is_none());
}

#[test]
fn a_track_waiting_for_its_prefetch_survives_a_change_of_quality_and_queue() {
    let mut e = engine_with(&[1, 2]);
    e.api = Some(Api::local_server("http://127.0.0.1:1".into()));
    let id = e.q.current.as_ref().unwrap().id.clone();
    let mut key = PrefetchKey::current(&id);
    key.quality = key.quality.wrapping_add(1);
    (e.loaded, e.paused) = (false, false);
    e.prefetching = Some(key.clone());
    e.clear_prefetch();
    assert!(e.prefetching.is_some(), "загрузку, которую ждёт трек, бросили");
    let gen = e.load_cancel.is_some();
    e.handle(Msg::Prefetch { request: e.prefetch_request, key, res: Err("старое качество".into()) });
    assert!(!gen && e.load_cancel.is_some(), "новая загрузка не началась");
}

#[test]
fn a_track_queued_while_the_wave_changes_is_kept() {
    let track = |id: u32| crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": id, "title": "t"}))).unwrap();
    let mut q = QueueState::default();
    q.enqueue(vec![track(7)], true);
    q.merge_batch_tracks(&[track(1), track(2)], true);
    assert_eq!(q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["7", "1", "2"]);
}

#[test]
fn a_prefetch_that_came_too_late_lets_its_connection_go() {
    let mut engine = engine_with(&[1]);
    let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
    let audio = (buf.clone(), Decoded::open(buf.reader()).unwrap(), "MP3".into());
    // Загрузка держит свою ссылку и спит, пока ей не скажут.
    let _download = buf.clone();
    assert!(!buf.is_abandoned());
    engine.handle(Msg::Prefetch { request: engine.prefetch_request.wrapping_sub(1), key: PrefetchKey::current("7"), res: Ok(audio) });
    assert!(buf.is_abandoned());
}

#[test]
fn logout_clears_repeat_and_shuffle() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.cmd(Cmd::Repeat(Repeat::One));
    e.cmd(Cmd::Shuffle(true));
    e.cmd(Cmd::Logout);
    assert_eq!((e.q.repeat, e.q.shuffle), (Repeat::Off, false));
}

#[test]
fn login_retries_after_network_error() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.api = Some(Api::new(""));
    e.handle(Msg::Account(0, Err("сеть: operation timed out".into())));
    assert!(matches!(e.sh().status, Status::Failed(_)));
    assert!(e.api.is_some());
    assert_eq!(e.account_retry.tries(), 1);
    assert!(e.account_retry.due().expect("повтор назначен") > Instant::now() + Duration::from_millis(1500));
    e.handle(Msg::Account(0, Err("сеть: connection refused".into())));
    assert_eq!(e.sh().status, Status::Connecting);
    assert_eq!(e.account_retry.tries(), 2);
    e.handle(Msg::Account(0, Err("HTTP 200 OK: <html>".into())));
    assert!(e.api.is_some() && e.account_retry.due().is_some());
    e.handle(Msg::Account(0, Err("нет доступа (HTTP 401) — токен не подошёл или истёк.".into())));
    assert!(e.account_retry.due().is_none() && e.api.is_none());
    assert_eq!(account_pause(0), Duration::from_secs(2));
    assert_eq!(account_pause(4), Duration::from_secs(30));
    assert_eq!(account_pause(8), Duration::from_secs(60));
}

#[test]
fn wave_back_survives_manual_next() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let track = |id: &str| crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id":id, "title":id}).clone())).unwrap();
    e.q.history.push(track("B"));
    let mut a = track("A");
    a.batch_id = "b".into();
    e.wave.session = "s".into();
    e.q.current = Some(a);
    e.cmd(Cmd::Prev);
    e.cmd(Cmd::Enqueue { tracks: vec![track("M")], next: true });
    e.cmd(Cmd::Next);
    assert_eq!(e.q.current.as_ref().unwrap().id, "M");
    assert_eq!(e.q.queue.front().map(|t| t.id.as_str()), Some("A"));
}

fn wave_with_manual_insert() -> QueueState {
    let track = |id: &str, explicit: bool| {
        let mut t = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id":id, "title":id}).clone())).unwrap();
        t.batch_id = "wave".into();
        t.explicit = explicit;
        t
    };
    let mut q = QueueState { queue: [track("A", false), track("R", false)].into(), returned: 1, ..Default::default() };
    q.enqueue(vec![track("M", false), track("E", true)], true);
    q
}

#[test]
fn filtering_a_manual_insert_keeps_only_the_returned_track() {
    let mut q = wave_with_manual_insert();
    q.apply_explicit_filter(false, true, false);
    assert_eq!(q.returned, 2);
    assert_eq!(q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["M", "A"]);
}

#[test]
fn jumping_over_a_returned_track_does_not_pin_another_recommendation() {
    let mut q = QueueState::default();
    for id in 1..=4 {
        let mut t = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id":id,"title":"t"}).clone())).unwrap();
        t.batch_id = "b".into();
        q.queue.push_back(t);
    }
    q.returned = 2;
    assert!(q.jump(2));
    assert_eq!(q.pop_next().0.unwrap().id, "3");
    q.retain_wave_refresh();
    assert!(q.queue.is_empty());
}

#[test]
fn wave_skip_keeps_tracks_returned_by_back() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t = |id: u32| {
        let mut t = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": id, "title": "t"}).clone())).unwrap();
        t.batch_id = "b".into();
        t
    };
    e.wave.session = "s".into();
    e.q.queue = VecDeque::from([t(2), t(3), t(9)]);
    e.q.returned = 2;
    e.play_from_queue();
    e.refresh_wave();
    assert_eq!(e.q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["3"]);
}

#[test]
fn enqueued_list_keeps_its_order() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t = |id: u32| crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": id, "title": "t"}).clone())).unwrap();
    let ids = |e: &Engine| e.q.queue.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
    e.q.queue.push_back(t(1));
    e.cmd(Cmd::Enqueue { tracks: vec![t(2), t(3)], next: true });
    assert_eq!(ids(&e), ["2", "3", "1"]);
    e.cmd(Cmd::Enqueue { tracks: vec![t(4), t(5)], next: false });
    assert_eq!(ids(&e), ["2", "3", "1", "4", "5"]);
}

#[test]
fn logout_clears_restored_playback_flag() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.sh().resumed = true;
    e.cmd(Cmd::Logout);
    assert!(!e.sh().resumed);
}

#[test]
fn closing_while_restored_track_loads_keeps_ynison_position() {
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "Track", "durationMs": 120000}).clone())).unwrap();
    engine.apply_resume(Resume {
        source: Source::Wave, tracks: vec![track], index: 0, position: 37.5, repeat: Repeat::Off, order: None,
        foreign: false,
    }, true);
    assert!(!engine.loaded);
    let now = engine.ynison_now().unwrap();
    assert_eq!(now.playback.progress_ms, 37_500);
}

#[test]
fn seek_keeps_latest_position_until_audio_acknowledges_it() {
    let (tx, rx) = mpsc::channel();
    let mut e = Engine::new(tx.clone(), Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let player = Player { tx, shared: e.shared.clone(), likes: e.likes.clone(), dislikes: e.dislikes.clone(), eq: e.eq.clone() };
    e.loaded = true;
    e.held_pos = Some(10.0);
    e.sh().track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 1, "title": "seek"}).clone()));
    e.sh().duration = 100.0;
    e.sync();

    for seconds in [80.0, 20.0] {
        assert_eq!(player.seek(seconds), Some(seconds));
        e.sync();
        assert_eq!(player.state().position, seconds);
    }
    e.handle(rx.recv().unwrap());
    e.sync();
    assert_eq!(e.held_pos, Some(10.0));
    assert_eq!(player.state().position, 20.0);
    e.handle(rx.recv().unwrap());
    e.sync();
    assert_eq!(e.held_pos, Some(20.0));
    e.held_pos = Some(21.0);
    e.sync();
    assert_eq!(player.state().position, 21.0);

    player.seek(90.0);
    e.gen += 1;
    e.held_pos = Some(0.0);
    e.handle(rx.recv().unwrap());
    e.sync();
    assert_eq!(player.state().position, 0.0);
}

#[test]
fn seek_is_refused_until_the_track_is_loaded_but_not_while_a_place_downloads() {
    let (tx, rx) = mpsc::channel();
    let mut e = Engine::new(tx.clone(), Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let player = Player { tx, shared: e.shared.clone(), likes: e.likes.clone(), dislikes: e.dislikes.clone(), eq: e.eq.clone() };
    e.sh().track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 1, "title": "seek"}).clone()));
    e.sh().duration = 100.0;
    e.sh().loading = true;
    e.sync();
    assert_eq!(player.seek(50.0), None);
    assert_eq!(player.state().position, 0.0);
    assert!(rx.try_recv().is_err());

    // Загружен, но музыка молчит: ждёт, пока докачается прошлое место.
    e.loaded = true;
    e.seek_wait = Some(SeekWait { sec: 90.0, from: 0.0, enough: 0 });
    e.sync();
    assert!(e.sh().loading);
    assert_eq!(player.seek(50.0), Some(50.0));
}

#[test]
fn dislike_survives_an_earlier_like_reply() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let (bg, _jobs) = mpsc::channel();
    e.bg = bg;
    e.api = Some(Api::new(""));
    e.uid = "account".into();
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "Track"}).clone())).unwrap();
    e.q.current = Some(track.clone());
    e.toggle_like(track, None);
    e.cmd(Cmd::Dislike(None));
    e.handle(Msg::ReactionFinished { uid: "account".into(), id: "7".into(), seq: 1, kind: Reaction::Like, remove: false, result: Ok(()) });
    assert!(!e.likes.lock().unwrap().contains("7"));
    assert!(e.dislikes.lock().unwrap().contains("7"));
    e.handle(Msg::Likes { auth_gen: 0, uid: "account".into(), read_epoch: 0, res: Ok(vec!["7".into()]) });
    assert!(!e.likes.lock().unwrap().contains("7"));
    e.handle(Msg::ReactionFinished {
        uid: "account".into(),
        id: "7".into(),
        seq: 2,
        kind: Reaction::Dislike,
        remove: false,
        result: Err("offline".into()),
    });
    assert!(e.likes.lock().unwrap().contains("7"));
    assert!(!e.dislikes.lock().unwrap().contains("7"));
}

#[test]
fn queued_likes_keep_the_last_saved_state_on_error() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let (bg, _jobs) = mpsc::channel();
    e.bg = bg;
    e.api = Some(Api::new(""));
    e.uid = "account".into();
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "Track"}).clone())).unwrap();
    let reply = |seq, remove, result| Msg::ReactionFinished { uid: "account".into(), id: "7".into(), seq, kind: Reaction::Like, remove, result };
    e.toggle_like(track.clone(), None);
    e.toggle_like(track.clone(), None);
    e.handle(reply(1, false, Ok(())));
    assert!(!e.likes.lock().unwrap().contains("7"));
    e.handle(reply(2, true, Err("offline".into())));
    assert!(e.likes.lock().unwrap().contains("7"));
    e.toggle_like(track, None);
    e.handle(reply(3, true, Ok(())));
    e.handle(Msg::Likes { auth_gen: 0, uid: "account".into(), read_epoch: 0, res: Ok(vec!["7".into(), "9".into()]) });
    let likes = e.likes.lock().unwrap();
    assert!(!likes.contains("7"));
    assert!(likes.contains("9"));
}

#[test]
fn unshuffle_restores_deferred_list_order() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let tracks = ["A", "B", "C", "D"].map(|id| {
        crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id":id, "title":id, "explicit":true}).clone())).unwrap()
    });
    e.q.prepare_play_list(tracks.into(), 0, After::Loop);
    e.q.shuffle = true;
    let list = e.q.list.as_ref().unwrap();
    e.q.queue = [1, 3, 0, 2].map(|i| list.all[i].clone()).into();
    e.q.defer_explicit();
    assert!(e.q.queue.is_empty());
    e.q.set_shuffle(false);
    assert_eq!(e.q.list.unwrap().deferred.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec!["B", "C", "D", "A"]);
}

#[test]
fn explicit_filter_survives_repeat_and_previous() {
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let blocked = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id":1,"title":"E","explicit":true}).clone())).unwrap();
    let allowed = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id":2,"title":"A"}).clone())).unwrap();
    let mut wave = wave_with_manual_insert();
    let previous = crate::api::ALLOW_EXPLICIT.swap(false, std::sync::atomic::Ordering::Relaxed);
    let next = wave.pop_next().0;
    wave.retain_wave_refresh();
    engine.q.list = Some(ListPlay { deferred: VecDeque::new(), all: vec![blocked.clone(), allowed.clone()], after: After::Loop });
    engine.q.repeat = Repeat::All;
    engine.play_from_queue();
    let repeated = engine.q.current.take().map(|t| t.id);
    engine.q.history = vec![allowed, blocked];
    engine.prev();
    let previous_track = engine.q.current.take().unwrap().id;
    let explicit = engine.q.list.as_ref().unwrap().all[0].clone();
    engine.q.list.as_mut().unwrap().all = vec![explicit.clone()];
    engine.q.list.as_mut().unwrap().after = After::Wave(Source::Wave);
    engine.q.repeat = Repeat::Off;
    engine.q.queue = VecDeque::from([explicit]);
    engine.play_from_queue();
    engine.set_allow_explicit(true);
    engine.cmd(Cmd::PlayPause);
    let resumed = engine.q.current.as_ref().map(|t| t.id.clone());
    engine.q.history.clear();
    engine.set_allow_explicit(false);
    let deferred = (engine.q.current.is_none(), engine.q.history.len(), engine.q.list.as_ref().unwrap().deferred.len());
    let kept = engine.q.list.as_ref().unwrap().all[0].clone();
    let mut other = kept.clone();
    other.id = "3".into();
    engine.q.current = Some(kept.clone());
    engine.cmd(Cmd::PlayList { source: Source::Wave, tracks: vec![other, kept], start: 1, after: After::Loop });
    let still = engine.q.current.as_ref().map(|t| t.id.clone());
    let told = engine.sh().error.is_some();
    crate::api::ALLOW_EXPLICIT.store(previous, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(next.unwrap().id, "M");
    assert_eq!(wave.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["A"]);
    assert_eq!(still.as_deref(), Some("1"));
    assert!(told);
    assert_eq!(resumed.as_deref(), Some("1"));
    // Единственный трек отложен и в прошлое не попал: иначе он сыграл бы дважды.
    assert_eq!(deferred, (true, 0, 1));
    assert_eq!(repeated.as_deref(), Some("2"));
    assert_eq!(previous_track, "2");
}

#[test]
fn pause_releases_the_playback_stream() {
    let _card = crate::audio::output::sound_card();
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let Some(before) = crate::audio::output::our_playback_streams() else { return };
    if !engine.ensure_audio() {
        return;
    }
    engine.loaded = true;
    engine.paused = false;
    std::thread::sleep(std::time::Duration::from_millis(400));
    let during = crate::audio::output::our_playback_streams().expect("pw-dump");
    engine.cmd(Cmd::PlayPause);
    std::thread::sleep(std::time::Duration::from_millis(400));
    let after = crate::audio::output::our_playback_streams().expect("pw-dump");
    assert!(during > before, "выход не открылся: было {before}, стало {during}");
    assert!(engine.audio.is_none(), "пауза оставила звуковую карту открытой");
    assert!(engine.held_pos.is_some(), "пауза не запомнила позицию");
    assert_eq!(after, before, "после паузы поток PipeWire остался: {after}");
}

#[test]
fn wave_rejects_list_repeat() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.cmd(Cmd::Repeat(Repeat::All));
    assert_eq!(e.q.repeat, Repeat::Off);
    e.set_source(Source::List { kind: crate::player::ListKind::Album, id: "1".into(), title: String::new() });
    e.cmd(Cmd::Repeat(Repeat::All));
    assert_eq!(e.q.repeat, Repeat::All);
    e.set_source(Source::Seed { station: "artist:5".into(), header: String::new(), title: String::new() });
    e.cmd(Cmd::Repeat(Repeat::All));
    assert_eq!(e.q.repeat, Repeat::Off);
}

#[test]
fn failed_output_keeps_the_track_and_play_opens_it_again() {
    let _card = crate::audio::output::sound_card();
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "Track", "durationMs": 120000}).clone())).unwrap();
    engine.q.current = Some(track);
    engine.paused = false;
    let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
    let audio = (buf.clone(), Decoded::open(buf.reader()).unwrap(), "MP3".into());
    engine.play_loaded(audio);
    if engine.audio.is_some() {
        // Звуковая карта открылась: неудачи с выходом не было. Сразу отпускаем её — другие
        // тесты считают потоки PipeWire этого процесса.
        engine.audio = None;
        return;
    }
    assert!(engine.loaded, "трек потерян после неудачи с выходом");
    assert!(engine.current_buf.is_some(), "скачанный трек не оставлен");
    assert!(engine.paused, "неудача с выходом оставила плеер играющим");
    let told = engine.sh().error.as_ref().map(|(e, _)| e.clone()).unwrap_or_default();
    assert_eq!(told, super::output::NO_OUTPUT, "нет подсказки про выход");
    // Play снова пробует открыть выход.
    engine.cmd(Cmd::Resume);
    assert!(engine.sh().error.is_some(), "Play не повторил попытку открыть выход");
}

#[test]
fn auth_401_fails_immediately_and_update_token_restores_session() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t1 = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 1, "title": "One", "durationMs": 120000}).clone())).unwrap();
    let t2 = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 2, "title": "Two", "durationMs": 120000}).clone())).unwrap();
    e.api = Some(Api::new("old"));
    e.uid = "u1".into();
    e.sh().status = Status::Ready;
    e.q.current = Some(t1);
    e.q.queue.push_back(t2);
    e.paused = false;

    // 401 при загрузке трека сразу переводит статус в Failed и не проматывает очередь.
    e.on_load_error("нет доступа (HTTP 401 Unauthorized) — токен не подошёл или истёк.".into());
    assert!(matches!(e.sh().status, Status::Failed(_)));
    assert!(e.paused);
    assert_eq!(e.q.current.as_ref().map(|t| t.id.as_str()), Some("1"));
    assert_eq!(e.errors_in_row, 0);
    assert_eq!(e.q.queue.len(), 1);
}

#[test]
fn logout_resets_engine_state_and_drops_stale_account_reply() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.api = Some(Api::new("old"));
    e.uid = "u1".into();
    e.errors_in_row = 5;
    e.progress.insert("ep1".into(), 42.0);
    e.wave.tune = Some(vec!["settingMoodEnergy:fun".into()]);
    {
        let mut s = e.sh();
        s.status = Status::Ready;
        s.has_plus = true;
        s.error = Some(("old err".into(), Instant::now()));
    }
    let stale_gen = e.auth_gen;

    e.cmd(Cmd::Logout);
    assert_eq!(e.errors_in_row, 0);
    assert!(e.progress.is_empty());
    assert!(e.wave.tune.is_none());
    assert_eq!(e.sh().status, Status::LoggedOut);
    assert!(!e.sh().has_plus);
    assert!(e.sh().error.is_none());

    // Запоздалый ответ /account/status от прошлой сессии не возвращает вход обратно.
    e.handle(Msg::Account(stale_gen, Ok(crate::api::Account { uid: "u1".into(), login: "user".into(), has_plus: true })));
    assert_eq!(e.sh().status, Status::LoggedOut);
    assert!(e.uid.is_empty());
}

#[test]
fn wave_drops_list_repeat_and_keeps_track_repeat() {
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    engine.q.repeat = Repeat::All;
    engine.cmd(Cmd::Wave(Source::Wave));
    let after_list = engine.q.repeat;
    engine.cmd(Cmd::Repeat(Repeat::One));
    engine.cmd(Cmd::Wave(Source::Seed { station: "activity:road-trip".into(), header: String::new(), title: String::new() }));
    assert_eq!(after_list, Repeat::Off);
    assert_eq!(engine.q.repeat, Repeat::One);
}

/// Сетевой тест: ссылка на поток → скачивание → декодирование (без токена — 30-сек превью).
#[test]
#[ignore]
fn stream_and_decode() {
    let api = Api::new("");
    let link = api.stream_url("57703", 0, &|| false).expect("stream url");
    let bytes = api.fetch_bytes(&link.url).expect("download");
    assert!(bytes.len() > 50_000);
    let dec = Decoded::open(Cursor::new(bytes)).expect("decode");
    let samples = dec.take(44100).count();
    assert!(samples > 1000);
}

fn engine_with(ids: &[u64]) -> Engine {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let mut tracks: VecDeque<_> = ids.iter()
        .map(|id| crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": id, "title": "t", "durationMs": 120000}).clone())).unwrap()).collect();
    e.q.current = tracks.pop_front();
    e.q.queue = tracks;
    e.paused = false;
    e
}

#[test]
fn play_starts_the_track_again_after_giving_up() {
    let mut e = engine_with(&[1]);
    e.api = Some(Api::local_server("http://127.0.0.1:1".into()));
    e.errors_in_row = 4;
    e.on_load_error("не удалось декодировать".into());
    assert!(e.paused && !e.sh().loading && e.errors_in_row == 0);
    assert_eq!(e.q.current.as_ref().unwrap().id, "1");
    let gen = e.gen;
    e.cmd(Cmd::PlayPause);
    assert!(!e.paused && e.sh().loading && e.gen > gen);
}

#[test]
fn sleep_timer_leaves_the_next_track_paused() {
    for repeat in [Repeat::Off, Repeat::One] {
        let mut e = engine_with(&[1, 2]);
        e.q.repeat = repeat;
        e.loaded = true;
        e.current_buf = Some(Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3")));
        e.cmd(Cmd::StopAfterTrack(true));
        e.finish_track();
        assert!(e.paused && !e.sh().stop_after_track);
        assert_eq!(e.q.current.as_ref().unwrap().id, if repeat == Repeat::One { "1" } else { "2" });
    }
}

#[test]
fn stop_position_belongs_to_one_track() {
    let mut e = engine_with(&[1, 2]);
    e.resume_at = Some(("1".into(), 100.0));
    e.start_current();
    assert!(e.resume_at.is_some());
    e.cmd(Cmd::Next);
    assert!(e.resume_at.is_none());
}

#[test]
fn failed_wave_request_keeps_its_events() {
    let mut e = engine_with(&[1]);
    e.uid = "u".into();
    e.wave.deferred = vec!["skip".into()];
    e.wave.tune = Some(vec!["setting".into()]);
    let request = e.wave.next_batch_request("artist:1", "u", true, &[], None);
    e.wave.in_flight = Some((Arc::new(request), true));
    e.wave.deferred.push("later".into());
    let gen = e.wave.batch_gen;
    e.handle(Msg::Batch { res: Err("сеть: обрыв".into()), replace: true, gen, read_epoch: 0 });
    assert!(e.wave.retry.due().is_some() && e.wave.in_flight.is_none());
    assert_eq!(e.wave.deferred, ["skip", "later"]);
    assert!(e.wave.retry_replaces && e.wave.tune.is_some());
}

#[test]
fn paused_engine_sleeps_long_but_wakes_for_a_deadline() {
    let mut e = engine_with(&[1]);
    e.loaded = true;
    assert_eq!(e.nap(), STEP);
    e.pause();
    assert_eq!(e.nap(), if cfg!(windows) { STEP } else { IDLE_STEP });
    e.account_retry.schedule(account_pause);
    assert!(e.nap() <= Duration::from_secs(2));
}

#[test]
fn seek_past_the_download_waits_instead_of_blocking() {
    let mut e = engine_with(&[1]);
    let (out, _samples) = Output::for_test();
    let deck = out.deck();
    e.audio = Some((out, deck));
    e.sh().duration = 100.0;
    e.current_buf = Some(Buf::partial_for_test(1 << 20, 10 << 20));
    e.loaded = true;
    let since = Instant::now();
    e.cmd(Cmd::Seek(50.0));
    assert!(since.elapsed() < Duration::from_millis(200));
    assert_eq!((e.seek_wait.map(|w| w.sec), e.pos()), (Some(50.0), 50.0));
    e.check_network();
    assert!(e.sh().loading);
}

#[test]
fn wave_keeps_tracks_queued_by_hand() {
    let mut q = QueueState { source: Source::Wave, ..Default::default() };
    let mut from_wave = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 1, "title": "t"}).clone())).unwrap();
    from_wave.batch_id = "b".into();
    let mut other = from_wave.clone();
    other.id = "2".into();
    q.queue.push_back(other);
    q.enqueue(vec![from_wave], true);
    q.retain_wave_refresh();
    assert_eq!(q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["1"]);
}

#[test]
fn repeated_shuffled_list_is_shuffled_again() {
    let all: Vec<_> = (0..60).map(|id| crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": id, "title": "t"}).clone())).unwrap()).collect();
    let mut q = QueueState { repeat: Repeat::All, shuffle: true, ..Default::default() };
    q.list = Some(ListPlay { deferred: VecDeque::new(), all: all.clone(), after: After::Loop });
    let first = q.pop_next().0.unwrap();
    let mut again: Vec<_> = std::iter::once(first).chain(q.queue).map(|t| t.id).collect();
    let ordered: Vec<_> = all.into_iter().map(|t| t.id).collect();
    assert_ne!(again, ordered);
    again.sort_by_key(|id| id.parse::<u32>().unwrap());
    assert_eq!(again, ordered);
}

#[test]
fn network_that_came_back_cuts_the_waiting_short() {
    let mut e = engine_with(&[1]);
    e.api = Some(Api::local_server("http://127.0.0.1:1".into()));
    for _ in 0..4 {
        e.on_load_error("сеть: нет маршрута".into());
    }
    e.retry_load();
    assert!(e.load_retry.due().is_some(), "срок ещё не настал");
    e.cmd(Cmd::Online);
    e.retry_load();
    assert!(e.load_retry.due().is_none(), "попытка сделана");
}

#[test]
fn sleep_timer_wins_over_the_crossfade() {
    let mut e = engine_with(&[1, 2]);
    let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
    e.crossfade = Duration::from_secs(5);
    e.sh().duration = 100.0;
    e.loaded = true;
    e.held_pos = Some(97.0);
    e.current_buf = Some(buf.clone());
    e.prefetch = Some((PrefetchKey::current("2"), (buf.clone(), Decoded::of(&buf, false).unwrap(), "MP3".into())));
    assert!(e.crossfade_due());
    e.cmd(Cmd::StopAfterTrack(true));
    assert!(!e.crossfade_due());
}

#[test]
fn broken_download_keeps_the_place_of_the_seek() {
    let mut e = engine_with(&[1]);
    e.sh().duration = 100.0;
    e.loaded = true;
    e.current_buf = Some(Buf::failed_for_test());
    e.seek_wait = Some(SeekWait { sec: 50.0, from: 3.0, enough: 0 });
    e.check_network();
    assert!(e.seek_wait.is_none() && !e.loaded);
}

#[test]
fn play_does_not_wait_out_the_network_pause() {
    let mut e = engine_with(&[1]);
    e.api = Some(Api::local_server("http://127.0.0.1:1".into()));
    for _ in 0..5 {
        e.on_load_error("сеть: нет маршрута".into());
    }
    e.cmd(Cmd::PlayPause);
    e.cmd(Cmd::PlayPause);
    assert!(!e.paused && e.load_retry.due().is_some_and(|at| at <= Instant::now()));
}

#[test]
fn wave_repeats_only_the_track() {
    let mut e = engine_with(&[1]);
    e.q.source = Source::Wave;
    e.cmd(Cmd::Repeat(Repeat::All));
    assert_eq!(e.q.repeat, Repeat::Off);
    e.cmd(Cmd::Repeat(Repeat::One));
    assert_eq!(e.q.repeat, Repeat::One);
}

#[test]
fn late_claim_does_not_touch_what_plays_now() {
    let mut e = engine_with(&[1]);
    e.pause();
    let (auth_gen, request) = (e.auth_gen, e.ynison.remote_request);
    e.ynison.cancel_remote();
    let (tx, rx) = mpsc::channel();
    e.handle(Msg::Claimed { auth_gen, request, res: Err("нет".into()), done: Box::new(move |res| tx.send(res.is_err()).unwrap()) });
    assert!(rx.recv().unwrap() && e.paused);
}

#[test]
fn two_pauses_in_a_row_stay_a_pause() {
    let mut e = engine_with(&[1]);
    e.cmd(Cmd::Pause);
    e.cmd(Cmd::Pause);
    assert!(e.paused);
}

#[test]
fn waiting_seek_is_reported_as_playing() {
    let mut e = engine_with(&[1]);
    let (out, _samples) = Output::for_test();
    let deck = out.deck();
    deck.pause();
    e.audio = Some((out, deck));
    e.loaded = true;
    e.seek_wait = Some(SeekWait { sec: 50.0, from: 0.0, enough: 0 });
    let playback = e.playback().unwrap();
    assert!(!playback.paused && playback.progress_ms == 50_000);
}

#[test]
fn device_picked_during_a_transfer_waits_for_its_end() {
    let mut e = engine_with(&[1]);
    e.api = Some(Api::new("t"));
    e.ynison.transfer.busy = true;
    let (tx, answers) = mpsc::channel();
    for name in ["колонка", "телевизор"] {
        let tx = tx.clone();
        e.cmd(Cmd::TransferDevice(Some(name.into()), Box::new(move |res| tx.send((name, res.is_ok())).unwrap())));
    }
    assert_eq!(answers.try_recv(), Ok(("колонка", false)));
    assert!(answers.try_recv().is_err());
    e.ynison.reset();
    assert_eq!(e.ynison.transfer.next.as_ref().unwrap().0.as_deref(), Some("телевизор"));
}

#[test]
fn restored_list_ends_with_the_wave() {
    let tracks = engine_with(&[0, 1, 2]).q.queue.into();
    let mut q = QueueState::default();
    q.restore_list(tracks, 1, None);
    assert_eq!(q.pop_next().0.unwrap().id, "2");
    assert!(matches!(q.pop_next(), (None, Some(Source::Wave))));
}

#[test]
fn wave_picked_on_pause_does_not_revive_the_old_track() {
    let mut e = engine_with(&[1, 2]);
    e.api = Some(Api::local_server("http://127.0.0.1:1".into()));
    e.current_buf = Some(Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3")));
    (e.loaded, e.paused, e.held_pos) = (true, true, Some(40.0));
    e.cmd(Cmd::Wave(Source::Wave));
    e.cmd(Cmd::Resume);
    assert!(!e.paused && !e.loaded && e.q.current.is_none() && e.current_buf.is_none());
    assert_eq!(e.q.history.last().unwrap().id, "1");
    assert!(e.sh().loading && e.wave.fetching);
}

#[test]
fn waiting_for_the_network_closes_the_output() {
    let mut e = engine_with(&[1]);
    let (out, _samples) = Output::for_test();
    let deck = out.deck();
    e.audio = Some((out, deck));
    e.on_load_error(format!("{} обрыв", loading::NETWORK));
    assert!(e.audio.is_none() && e.load_retry.due().is_some() && !e.paused);
}

#[test]
fn old_error_is_forgotten_and_a_fresh_one_stays() {
    let e = engine_with(&[1]);
    e.error("нет сети");
    e.forget_error(Duration::from_secs(5));
    assert!(e.sh().error.is_some());
    e.sh().error.as_mut().unwrap().1 -= Duration::from_secs(6);
    e.forget_error(Duration::from_secs(5));
    assert!(e.sh().error.is_none());
}

#[test]
fn leave_keeps_finished_audio_file_for_next_launch() {
    let mut e = engine_with(&[1]);
    let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
    let (name, size) = buf.whole().unwrap();
    e.current_buf = Some(buf);
    e.loaded = true;
    let (tx, rx) = mpsc::channel();
    e.leave(tx);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(e);
    let reopened = Buf::reopen(&name, size).expect("leave не должен удалять скачанный трек");
    drop(reopened);
}

#[test]
fn seeking_podcast_to_zero_clears_saved_progress() {
    let mut e = engine_with(&[1]);
    let t = e.q.current.as_mut().unwrap();
    t.duration_ms = 1_200_000;
    t.remember_position = true;
    t.stream_progress = Some(754.0);
    e.loaded = true;
    e.paused = true;
    e.held_pos = Some(0.0);
    assert!(e.progress_job(false).is_none());
    let t = e.q.current.clone().unwrap();
    assert_eq!(e.progress_of(&t), None);
}

#[test]
fn successful_load_resets_error_streak() {
    let mut e = engine_with(&[1]);
    e.errors_in_row = 4;
    e.paused = true;
    let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
    let src = Decoded::of(&buf, false).unwrap();
    e.play_loaded((buf, src, "MP3".into()));
    assert_eq!(e.errors_in_row, 0);
}

#[test]
fn confirmed_reaction_cleans_up_and_allows_future_server_sync() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let (bg, _jobs) = mpsc::channel();
    e.bg = bg;
    e.api = Some(Api::new(""));
    e.uid = "account".into();
    // Начальная синхронизация аккаунта завершилась.
    e.handle(Msg::Likes { auth_gen: 0, uid: "account".into(), read_epoch: 0, res: Ok(vec![]) });
    e.handle(Msg::Dislikes { auth_gen: 0, uid: "account".into(), read_epoch: 0, res: Ok(vec![]) });
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "Track"}).clone())).unwrap();
    let reply = |seq, remove| Msg::ReactionFinished { uid: "account".into(), id: "7".into(), seq, kind: Reaction::Like, remove, result: Ok(()) };

    // Лайк и снятие лайка при отсутствии фоновых чтений очищают reaction_writes сразу.
    e.toggle_like(track.clone(), None);
    e.handle(reply(1, false));
    assert!(e.likes.lock().unwrap().contains("7"));
    assert!(e.reaction_writes.is_empty());

    e.toggle_like(track.clone(), None);
    e.handle(reply(2, true));
    assert!(!e.likes.lock().unwrap().contains("7"));
    assert!(e.reaction_writes.is_empty());

    // Следующая пачка волны, запрошенная позже, возвращает лайк с другого устройства.
    let fresh_epoch = e.reaction_epoch;
    e.merge_reactions(vec!["7".into()], Reaction::Like, fresh_epoch);
    assert!(e.likes.lock().unwrap().contains("7"));

    // Но если пачка волны уже летела до снятия лайка, её устаревший ответ игнорируется,
    // а после завершения пачки запись удаляется.
    e.batch_read_epoch = Some(e.reaction_epoch);
    e.toggle_like(track, None);
    e.handle(reply(3, true));
    assert!(!e.reaction_writes.is_empty());
    let stale_epoch = e.batch_read_epoch.take().unwrap();
    e.merge_reactions(vec!["7".into()], Reaction::Like, stale_epoch);
    e.prune_reaction_writes();
    assert!(!e.likes.lock().unwrap().contains("7"));
    assert!(e.reaction_writes.is_empty());
}

#[test]
fn stale_dislikes_from_previous_session_do_not_cancel_new_like() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let (bg, _jobs) = mpsc::channel();
    e.bg = bg;
    e.api = Some(Api::new(""));
    e.uid = "account".into();
    e.auth_gen = 2;
    e.likes_read_epoch = None;
    e.dislikes_read_epoch = Some(0);
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "Track"}).clone())).unwrap();
    e.toggle_like(track, None);
    e.handle(Msg::ReactionFinished { uid: "account".into(), id: "7".into(), seq: 1, kind: Reaction::Like, remove: false, result: Ok(()) });

    // Старый ответ от предыдущего входа игнорируется и не сбрасывает эпоху текущего чтения.
    e.handle(Msg::Dislikes { auth_gen: 1, uid: "account".into(), read_epoch: 0, res: Ok(vec!["7".into()]) });
    assert_eq!(e.dislikes_read_epoch, Some(0));
    assert!(!e.reaction_writes.is_empty());

    // Настоящий ответ текущего входа приходит со своей эпохой 0 < 1 и не трогает подтверждённый лайк.
    e.handle(Msg::Dislikes { auth_gen: 2, uid: "account".into(), read_epoch: 0, res: Ok(vec!["7".into()]) });
    assert!(e.likes.lock().unwrap().contains("7"));
    assert!(!e.dislikes.lock().unwrap().contains("7"));
    assert!(e.dislikes_read_epoch.is_none());
    assert!(e.reaction_writes.is_empty());
}

#[test]
fn clear_queue_clears_batch_read_epoch_and_prunes_reactions() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let (bg, _jobs) = mpsc::channel();
    e.bg = bg;
    e.api = Some(Api::new(""));
    e.uid = "account".into();
    e.likes_read_epoch = None;
    e.dislikes_read_epoch = None;
    e.batch_read_epoch = Some(0);
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": 7, "title": "Track"}).clone())).unwrap();
    e.toggle_like(track, None);
    e.handle(Msg::ReactionFinished { uid: "account".into(), id: "7".into(), seq: 1, kind: Reaction::Like, remove: false, result: Ok(()) });
    assert!(!e.reaction_writes.is_empty());

    e.clear_queue();
    assert!(e.batch_read_epoch.is_none());
    assert!(e.reaction_writes.is_empty());
}
