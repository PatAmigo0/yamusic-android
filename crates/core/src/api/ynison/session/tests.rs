use super::*;
use crate::api::ynison::{hello, player_queue, Playable, APP};
use crate::player::Repeat;
use std::net::{TcpListener, TcpStream};
use tungstenite::WebSocket;

fn queue() -> Now {
    Now {
        entity_type: "PLAYLIST",
        entity_id: "1:3".into(),
        from: "test".into(),
        tracks: ["1", "2", "1"]
            .iter()
            .map(|id| Playable { id: id.to_string(), album_id: String::new(), title: String::new(), batch_id: String::new() })
            .collect(),
        index: 2,
        shuffle_indices: Some(vec![1, 2, 0]),
        repeat: Repeat::Off,
        playback: Playback { duration_ms: 10_000, progress_ms: 100, paused: false },
        seeds: vec![],
        session: String::new(),
    }
}

#[test]
fn shadow_does_not_claim_playback_and_active_reports_volume() {
    let shadow = hello("pc", None);
    let active = hello("pc", Some(0.75));
    for msg in [&shadow, &active] {
        assert_eq!(msg["update_full_state"]["is_currently_active"], false);
        assert_eq!(msg["update_full_state"]["player_state"]["status"]["version"]["version"], 0);
        assert_eq!(msg["activity_interception_type"], "DO_NOT_INTERCEPT_BY_DEFAULT");
    }
    assert_eq!(shadow["update_full_state"]["device"]["is_shadow"], true);
    let device = &active["update_full_state"]["device"];
    assert_eq!(device["is_shadow"], false);
    assert_eq!(device["capabilities"]["can_be_player"], true);
    assert_eq!(device["capabilities"]["can_be_remote_controller"], false);
    assert_eq!(device["volume_info"]["volume"], 0.75);
    assert_eq!(device["info"]["app_name"], APP);
}

#[test]
fn latest_status_is_combined_with_pending_queue() {
    for repeat in [Repeat::Off, Repeat::One, Repeat::All] {
        let mut pending = Pending::default();
        let mut now = queue();
        now.repeat = repeat;
        let mut playback = now.playback;
        pending.push(Update::Queue(now));
        playback.progress_ms = 9_000;
        playback.paused = true;
        pending.push(Update::Status(playback));
        let msg = pending.player_request("pc", 100, false).unwrap();
        let state = parse(&msg["update_player_state"]).unwrap();
        assert_eq!(state.progress_ms, 9_000);
        assert!(state.paused);
        assert_eq!(state.index, 2);
        assert_eq!(state.repeat, repeat);
        assert_eq!(state.shuffle_indices.unwrap(), [1, 2, 0]);
        assert_eq!(msg["activity_interception_type"], "DO_NOT_INTERCEPT_BY_DEFAULT");
    }
}

#[test]
fn wave_recommendations_have_source_and_batch() {
    let mut now = queue();
    now.entity_type = "RADIO";
    now.session = "s".into();
    now.seeds = vec!["artist:5".into(), "setting:rock".into()];
    now.index = 0;
    now.shuffle_indices = None;
    now.tracks[2].batch_id = "batch".into();
    let q = player_queue(&now, &version("pc", 2));
    let wave = &q["queue"]["wave_queue"];
    assert_eq!(wave["entity_options"]["wave_entity_optional"]["seeds"], json!(now.seeds));
    assert_eq!(wave["recommended_playable_list"][0]["track_info"]["batch_id_optional"], "batch");
    assert_eq!(q["playable_list"][1]["playable_id"], "2");
    assert!(q.get("shuffle_optional").is_none());
}

#[test]
fn ignores_echoes_duplicates_and_late_events() {
    let mut pending = Pending::default();
    pending.push(Update::Queue(queue()));
    let mut state = pending.player_request("pc", 10, true).unwrap()["update_player_state"].take();
    let mut versions = Versions::default();
    state["active_device_id_optional"] = json!("pc");
    state["timestamp_ms"] = json!("100");
    assert!(versions.observe(&state, "pc", false).is_empty());
    state["player_state"]["status"]["version"] = version("phone", 20);
    state["timestamp_ms"] = json!("101");
    assert!(matches!(versions.observe(&state, "pc", false).as_slice(), [Event::Player(_, Change::Status)]));
    assert!(versions.observe(&state, "pc", false).is_empty());
    state["active_device_id_optional"] = json!("phone");
    state["timestamp_ms"] = json!("99");
    assert!(versions.observe(&state, "pc", false).is_empty());
    state["timestamp_ms"] = json!("102");
    assert!(matches!(versions.observe(&state, "pc", false).as_slice(), [Event::Lost]));
}

#[test]
fn own_snapshot_before_a_transfer_is_not_a_command() {
    let mut pending = Pending::default();
    pending.push(Update::Queue(queue()));
    let mut versions = Versions::default();
    let mut from = |device: &str, time: &str| {
        let mut state = pending.player_request(device, 20, true).unwrap()["update_player_state"].take();
        state["active_device_id_optional"] = json!("pc");
        state["timestamp_ms"] = json!(time);
        versions.observe(&state, "pc", false)
    };
    assert!(from("pc-ctl", "100").is_empty(), "плеер перемотал бы сам себя");
    assert!(matches!(from("tv-ctl", "101").as_slice(), [Event::Player(_, Change::Both)]));
}

#[test]
fn stale_local_updates_cannot_overwrite_phone_after_disconnect() {
    let (mut session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    worker.retried = true;
    let mut pending = Pending::default();
    pending.push(Update::Queue(queue()));
    let mut state = pending.player_request("phone", 60, true).unwrap()["update_player_state"].take();
    assert!(!worker.receive(&state, true).unwrap());
    state["active_device_id_optional"] = json!("pc");
    session.send(Update::Queue(queue()));
    assert!(worker.receive(&state, false).unwrap());
    assert!(matches!(session.poll(), Some(Event::Player(_, Change::Both))));
    assert!(worker.drain());
    assert!(worker.pending.queue.is_none());
    state["active_device_id_optional"] = json!("phone");
    session.send(Update::Leave(Some(queue().playback), mpsc::channel().0));
    assert!(!worker.receive(&state, false).unwrap());
}

#[test]
fn slow_local_clock_and_pre_claim_frames_do_not_pause_playback() {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = server.local_addr().unwrap();
    let (mut session, updates, events) = Session::channel();
    let future = now_ms() + 3_600_000;
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    let initial = json!({
        "timestamp_ms": future,
        "active_device_id_optional": "phone",
        "player_state": {
            "player_queue": { "version": version("phone", future - 10_000) },
            "status": { "version": version("phone", future - 10_000) },
        }
    });
    let handle = std::thread::spawn(move || {
        let tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let (mut socket, _) = tungstenite::client(format!("ws://{addr}"), MaybeTlsStream::Plain(tcp)).unwrap();
        worker.exchange(&mut socket, &initial).unwrap();
    });
    let (tcp, _) = server.accept().unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut peer = tungstenite::accept(tcp).unwrap();
    let read = |ws: &mut WebSocket<TcpStream>| -> Value { serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap() };

    session.send(Update::Queue(queue()));
    let msg = read(&mut peer);
    assert_eq!(msg["activity_interception_type"], "INTERCEPT_EAGER");
    let ts = num(&msg["player_action_timestamp_ms"]).unwrap();
    assert!(ts > future, "ts должен быть старше серверных часов: {ts} <= {future}");

    // Промежуточный кадр со старым active до обработки захвата не должен ставить паузу.
    let stale = json!({
        "timestamp_ms": future + 1,
        "active_device_id_optional": "phone",
        "player_state": {
            "player_queue": { "version": version("phone", future - 10_000) },
            "status": { "version": version("phone", future - 5_000) },
        }
    });
    peer.send(Message::text(stale.to_string())).unwrap();
    assert!(session.rx.recv_timeout(Duration::from_millis(150)).is_err());

    // После подтверждения нашего захвата передача на телефон уже должна отпускать сессию.
    let ack = json!({
        "timestamp_ms": future + 2,
        "active_device_id_optional": "pc",
        "player_state": {
            "player_queue": { "version": version("pc", ts) },
            "status": { "version": version("pc", ts) },
        }
    });
    peer.send(Message::text(ack.to_string())).unwrap();
    assert!(session.rx.recv_timeout(Duration::from_millis(150)).is_err());

    let handoff = json!({
        "timestamp_ms": future + 3,
        "active_device_id_optional": "phone",
        "player_state": {
            "player_queue": { "version": version("phone", future + 3) },
            "status": { "version": version("phone", future + 3) },
        }
    });
    peer.send(Message::text(handoff.to_string())).unwrap();
    handle.join().unwrap();
    assert!(matches!(session.poll(), Some(Event::Lost)));
}

#[test]
fn retry_checks_foreign_updates_in_server_clock() {
    let server_now = now_ms() + 7_200_000;
    let (_session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    worker.retried = true;
    worker.started_at = uptime() - Duration::from_secs(60);

    // Старое состояние телефона до старта сессии не мешает даже при отстающих часах ПК.
    let old = json!({
        "timestamp_ms": server_now,
        "player_state": { "status": { "version": version("phone", server_now - 120_000) } }
    });
    assert!(worker.receive(&old, true).unwrap());

    // Чужие часы в будущем относительно сервера не считаются более новым действием.
    let future_phone = json!({
        "timestamp_ms": server_now,
        "player_state": { "status": { "version": version("phone", server_now + 30_000) } }
    });
    assert!(worker.receive(&future_phone, true).unwrap());

    // Реальное действие на телефоне за время офлайна останавливает локальный захват.
    let recent = json!({
        "timestamp_ms": server_now,
        "player_state": { "status": { "version": version("phone", server_now - 10_000) } }
    });
    assert!(!worker.receive(&recent, true).unwrap());
}

#[test]
fn unconfirmed_queue_is_resent_after_reconnect() {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = server.local_addr().unwrap();
    let (_session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    worker.inflight_queue = Some((42, queue()));
    let state = json!({
        "timestamp_ms": 100,
        "active_device_id_optional": "phone",
        "player_state": {
            "player_queue": { "version": version("phone", 90) },
            "status": { "version": version("phone", 90) },
        }
    });
    let handle = std::thread::spawn(move || {
        let tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let (mut socket, _) = tungstenite::client(format!("ws://{addr}"), MaybeTlsStream::Plain(tcp)).unwrap();
        let _ = worker.exchange(&mut socket, &state);
    });
    let (tcp, _) = server.accept().unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut peer = tungstenite::accept(tcp).unwrap();
    let msg: Value = serde_json::from_str(peer.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(msg["activity_interception_type"], "INTERCEPT_EAGER");
    assert!(msg.get("update_player_state").is_some());
    let _ = peer.close(None);
    handle.join().unwrap();
}

#[test]
fn reconnect_does_not_send_pending_position_for_a_different_queue() {
    let (session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    worker.queue_version = Some(45);
    session.send(Update::Status(queue().playback));
    let state = json!({
        "active_device_id_optional": "phone",
        "player_state": {
            "player_queue": {"version":version("phone", 60)},
            "status":{"version":version("phone", 61)}
        }
    });
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let tcp = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut socket = WebSocket::from_raw_socket(MaybeTlsStream::Plain(tcp), tungstenite::protocol::Role::Client, None);
    worker.exchange(&mut socket, &state).unwrap();
    assert_eq!(worker.sent, 0);
}

#[test]
fn socket_handles_play_seek_volume_ping_and_final_pause_on_one_connection() {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = server.local_addr().unwrap();
    let (mut session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    let handle = std::thread::spawn(move || {
        let tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let (mut socket, _) = tungstenite::client(format!("ws://{addr}"), MaybeTlsStream::Plain(tcp)).unwrap();
        worker.exchange(&mut socket, &json!({})).unwrap();
    });
    let (tcp, _) = server.accept().unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut peer = tungstenite::accept(tcp).unwrap();
    let read = |ws: &mut WebSocket<TcpStream>| -> Value { serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap() };
    session.send(Update::Queue(queue()));
    let msg = read(&mut peer);
    assert_eq!(msg["activity_interception_type"], "INTERCEPT_EAGER");
    assert_eq!(msg["update_player_state"]["player_state"]["status"]["paused"], false);
    peer.send(Message::Ping(Default::default())).unwrap();
    assert!(matches!(peer.read().unwrap(), Message::Pong(_)));
    let status = Playback { progress_ms: 1234, ..queue().playback };
    session.send(Update::Status(status));
    let msg = read(&mut peer);
    assert_eq!(msg["update_playing_status"]["playing_status"]["progress_ms"], 1234);
    assert!(msg.get("update_player_state").is_none());
    session.send(Update::Volume(0.75));
    assert_eq!(read(&mut peer)["update_volume_info"]["volume_info"]["volume"], 0.75);
    let state = json!({"active_device_id_optional":"pc", "devices":[{
        "info":{"device_id":"pc"}, "volume_info":{"volume":0.25,"version":version("phone",101)}
    }]});
    peer.send(Message::text(state.to_string())).unwrap();
    let event = session.rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(event, Event::Volume(0.25)));
    session.send(Update::Leave(Some(status), mpsc::channel().0));
    assert!(matches!(peer.read().unwrap(), Message::Ping(_)));
    peer.flush().unwrap();
    let msg = read(&mut peer);
    let last = &msg["update_playing_status"]["playing_status"];
    assert_eq!(last["paused"], true);
    assert_eq!(last["progress_ms"], 1234);
    peer.send(Message::text(json!({"player_state":{"status":last}}).to_string())).unwrap();
    handle.join().unwrap();
    assert!(matches!(session.poll(), Some(Event::Lost)));
}

#[test]
#[cfg(unix)]
fn bell_interrupts_the_sleep_and_closing_it_does_too() {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let tcp = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    let (bell, sleeper) = super::bell::pair().unwrap();
    let nap = |limit| {
        let since = Instant::now();
        sleeper.sleep(&tcp, Duration::from_millis(limit));
        since.elapsed()
    };
    assert!(nap(60) >= Duration::from_millis(55), "без звонка спит до срока");
    bell.ring();
    bell.ring();
    assert!(nap(5000) < Duration::from_secs(1));
    assert!(nap(60) >= Duration::from_millis(55), "один сон съедает все звонки");
    drop(bell);
    assert!(nap(5000) < Duration::from_secs(1));
}

#[test]
fn a_failed_transfer_does_not_take_the_music_away() {
    let (_session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    let written_by = |device: &str| json!({
        "active_device_id_optional": "pc",
        "player_state": { "player_queue": { "version": version(device, 99) }, "status": { "version": version(device, 99) } },
    });
    // Снимок перед переводом сервер записал, сам перевод нет, и тут связь оборвалась.
    assert!(worker.can_resume(&written_by("pc-ctl"), 42));
    assert!(!worker.can_resume(&written_by("tv-ctl"), 42));
    worker.retried = true;
    assert!(worker.receive(&written_by("pc-ctl"), true).unwrap());
    assert!(!worker.receive(&written_by("tv"), true).unwrap());
}

#[test]
fn a_refusal_after_a_reconnect_is_heard() {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = server.local_addr().unwrap();
    let peer = std::thread::spawn(move || tungstenite::accept(server.accept().unwrap().0).unwrap());
    let (mut socket, _) = tungstenite::client(format!("ws://{addr}"), MaybeTlsStream::Plain(TcpStream::connect(addr).unwrap())).unwrap();
    let (_session, updates, events) = Session::channel();
    let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
    worker.queue_version = Some(42);
    let refused = json!({ "error": { "http_code": 503, "details": { "ynison-go-away-for-seconds": "3600" } } });
    let e = worker.exchange(&mut socket, &refused).unwrap_err();
    assert_eq!(worker.away.hear(&e), Some(Duration::from_secs(3600)));
    drop(peer.join());
}

#[test]
fn a_server_that_asked_to_go_away_is_left_alone() {
    let status = |progress_ms| Update::Status(Playback { duration_ms: 10_000, progress_ms, paused: false });
    let waiting = || {
        let (session, updates, events) = Session::channel();
        (session, Worker::new("pc".into(), events, updates, 0.5, 50))
    };
    // Обычную паузу новая сеть обрывает.
    let (session, mut worker) = waiting();
    session.send(Update::Reconnect);
    let since = Instant::now();
    assert!(worker.rest(Duration::from_secs(30)) && since.elapsed() < Duration::from_secs(5));

    let (session, mut worker) = waiting();
    worker.away.hear(r#"{"ynison-go-away-for-seconds":"1"}"#);
    for update in [status(1), Update::Reconnect, status(2)] {
        session.send(update);
    }
    let since = Instant::now();
    assert!(worker.rest(Duration::ZERO));
    assert!(since.elapsed() >= Duration::from_millis(900), "срок сервера оборвался через {:?}", since.elapsed());
    assert_eq!(worker.pending.status.unwrap().progress_ms, 2, "уйдёт последнее место");

    // Сеть сменилась, пока ждали сервер: дальше его срока ждать незачем.
    let (session, mut worker) = waiting();
    worker.away.hear(r#"{"ynison-go-away-for-seconds":"1"}"#);
    session.send(Update::Reconnect);
    let since = Instant::now();
    assert!(worker.rest(Duration::from_secs(30)) && since.elapsed() < Duration::from_secs(5));

    // Музыку выключили: ждать больше некому.
    worker.away.hear(r#"{"ynison-go-away-for-seconds":"3600"}"#);
    drop(session);
    assert!(!worker.rest(Duration::ZERO));
}

#[test]
fn unconfirmed_pause_is_resent_after_reconnect() {
    for (confirmed, resent) in [(42, true), (43, false)] {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let (session, updates, events) = Session::channel();
        let mut worker = Worker::new("pc".into(), events, updates, 0.5, 50);
        worker.queue_version = Some(42);
        worker.inflight_pause = Some((43, Playback { paused: true, ..queue().playback }));
        let state = json!({
            "timestamp_ms": 100,
            "active_device_id_optional": "pc",
            "player_state": { "player_queue": { "version": version("pc", 42) }, "status": { "version": version("pc", confirmed) } }
        });
        let handle = std::thread::spawn(move || {
            let tcp = TcpStream::connect(addr).unwrap();
            tcp.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            let (mut socket, _) = tungstenite::client(format!("ws://{addr}"), MaybeTlsStream::Plain(tcp)).unwrap();
            let _ = worker.exchange(&mut socket, &state);
        });
        let (tcp, _) = server.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let mut peer = tungstenite::accept(tcp).unwrap();
        let paused = peer.read().ok().map(|msg| {
            let msg: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            msg["update_playing_status"]["playing_status"]["paused"] == true
        });
        assert_eq!(paused, resent.then_some(true));
        drop(session);
        let _ = peer.close(None);
        handle.join().unwrap();
    }
}
