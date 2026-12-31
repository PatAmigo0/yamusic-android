//! Плеер и экран: кнопки, таймер сна, очередь и состояние, которое опрашивается по таймеру.

use super::*;

/// Таймер сна: когда поставить паузу. «До конца трека» ведёт сам плеер.
pub(super) type SleepTimer = Option<Instant>;

/// Кнопки плеера, шторок и плашки волны.
pub(super) fn bind_player(ui: &App, player: &Player, sleep: &Rc<RefCell<SleepTimer>>) {
    let now = ui.global::<Now>();
    let p = player.clone();
    now.on_play_pause(move || p.send(Cmd::PlayPause));
    let p = player.clone();
    now.on_next(move || p.send(Cmd::Next));
    let p = player.clone();
    now.on_prev(move || p.send(Cmd::Prev));
    let p = player.clone();
    now.on_like(move || {
        if let Some(t) = p.state().track {
            p.send(Cmd::LikeTrack(t, None));
        }
    });
    let p = player.clone();
    now.on_dislike(move || p.send(Cmd::Dislike(None)));
    let (weak, p) = (ui.as_weak(), player.clone());
    now.on_seek(move |f| {
        // Без обновления бегунок до следующего опроса стоял бы на прежнем месте.
        if let Some(ui) = weak.upgrade().filter(|_| p.seek(f * p.state().duration).is_some()) {
            ui.invoke_refresh();
        }
    });
    let p = player.clone();
    now.on_toggle_repeat(move || {
        let s = p.state();
        let next = match s.repeat {
            // У волны нет конца: повторять можно только трек.
            Repeat::Off if s.source.station().is_some() => Repeat::One,
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
        p.send(Cmd::Repeat(next));
    });
    let p = player.clone();
    now.on_toggle_shuffle(move || p.send(Cmd::Shuffle(!p.state().shuffle)));
    let p = player.clone();
    now.on_track_wave(move || {
        let Some(t) = p.state().track else { return };
        p.send(Cmd::Wave(Source::Seed { station: format!("track:{}", t.id), header: tr_later!("Моя волна по треку").into(), title: t.title }));
        p.send(Cmd::Resume);
    });
    let p = player.clone();
    now.on_share(move || {
        if let Some(t) = p.state().track {
            sys::share(&track_link(&t));
        }
    });
    let p = player.clone();
    now.on_trailer(move || {
        let (Some(t), Some(api)) = (p.state().track, now::api()) else { return };
        let Some(album) = t.album_id else { return };
        let (p, session) = (p.clone(), Session::now());
        std::thread::spawn(move || match api.trailer(&format!("albums/{album}")) {
            Ok((title, tracks)) => session.post(move || {
                p.send(Cmd::PlayList { source: Source::List { kind: ListKind::Album, id: album, title }, tracks, start: 0, after: After::Wave(Source::Wave) });
                p.send(Cmd::Resume);
            }),
            Err(e) => log(format!("трейлер: {e}")),
        });
    });
    let p = player.clone();
    now.on_play_similar(move |i| {
        let tracks = now::similar();
        if (i as usize) < tracks.len() {
            p.send(Cmd::PlayList {
                source: Source::List { kind: ListKind::Tracks, id: String::new(), title: tr!("Похожие треки").into() },
                tracks,
                start: i as usize,
                after: After::Wave(Source::Wave),
            });
            p.send(Cmd::Resume);
        }
    });
    let p = player.clone();
    now.on_add_to_playlist(move |i| {
        if let Some(t) = p.state().track {
            now::add_to_playlist(i as usize, t);
        }
    });
    now.on_like_artist(|i| now::toggle_artist_like(i as usize));
    let p = player.clone();
    now.on_open_artist(move |i| {
        if i >= 0 {
            let id = now::artist_id(i);
            return id.inspect(|id| pages::open(&format!("artist:{id}"))).is_some();
        }
        let artists = p.state().track.map(|t| t.artist_list).unwrap_or_default();
        pages::open_artists(&artists);
        artists.iter().any(|a| !a.id.is_empty())
    });
    let p = player.clone();
    now.on_open_album(move || {
        let album = p.state().track.and_then(|t| t.album_id);
        album.inspect(|a| pages::open(&format!("album:{a}"))).is_some()
    });
    let p = player.clone();
    now.on_open_source(move || {
        let Source::List { kind, id, .. } = p.state().source else { return false };
        match kind {
            ListKind::Album => pages::open(&format!("album:{id}")),
            ListKind::Playlist => pages::open(&format!("playlist:{id}")),
            ListKind::Artist => pages::open(&format!("artist:{id}")),
            ListKind::Likes => pages::open("likes:"),
            ListKind::Tracks => return false,
        }
        true
    });
    let p = player.clone();
    now.on_back_to_wave(move || {
        p.send(Cmd::Wave(Source::Wave));
        p.send(Cmd::Resume);
    });
    let (weak, p) = (ui.as_weak(), player.clone());
    now.on_queue_toggled(move |open| {
        QUEUE_OPEN.set(open);
        if let Some(ui) = weak.upgrade().filter(|_| open) {
            set_queue(&ui, &p.state().upcoming);
        }
    });
    let p = player.clone();
    now.on_jump(move |i| p.send(Cmd::Jump(i as usize)));
    let weak = ui.as_weak();
    now.on_set_quality(move |i| {
        let q = [3, 0, 1, 2][i.clamp(0, 3) as usize];
        api::QUALITY.store(q, std::sync::atomic::Ordering::Relaxed);
        crate::profile::save_config_async(move |c| c.quality = q);
        if let Some(ui) = weak.upgrade() {
            ui.global::<Now>().set_quality(i);
        }
    });
    let (s, p) = (sleep.clone(), player.clone());
    now.on_start_timer(move |minutes, end_of_track| {
        p.send(Cmd::StopAfterTrack(end_of_track));
        *s.borrow_mut() = (!end_of_track).then(|| Instant::now() + Duration::from_secs(minutes.max(1) as u64 * 60));
    });
    let (s, p) = (sleep.clone(), player.clone());
    now.on_stop_timer(move || {
        p.send(Cmd::StopAfterTrack(false));
        *s.borrow_mut() = None;
    });
    now.on_load_devices(now::load_devices);
    let p = player.clone();
    now.on_select_device(move |i| {
        // Ответ на прошлый выбор не должен перебить новый.
        thread_local!(static PICKED: Cell<u64> = const { Cell::new(0) });
        let picked = PICKED.get() + 1;
        PICKED.set(picked);
        let dev = if i < 0 { None } else { now::device(i as usize) };
        if i >= 0 && dev.is_none() {
            return;
        }
        let (id, title) = dev.map(|d| (d.id, d.title)).unzip();
        let session = Session::now();
        p.send(Cmd::TransferDevice(
            id.clone(),
            Box::new(move |res| {
                session.post(move || match res {
                    _ if PICKED.get() != picked => {}
                    Ok(()) => {
                        if let Some(title) = title {
                            toast(tr!("Воспроизведение переведено на «{device}»", device = title));
                        }
                        now::mark_active_device(id.as_deref());
                    }
                    Err(e) => {
                        log(format!("перевод музыки: {e}"));
                        toast(tr!("Не удалось переключить: {why}", why = api::for_screen(&e)));
                    }
                })
            }),
        ));
    });
}

/// Качество из настроек → пункт шторки. «Автоматическое» хранится как 3, на десктопе его нет.
pub(super) fn quality_index(q: u8) -> i32 {
    match q {
        3 => 0,
        0 => 1,
        1 => 2,
        _ => 3,
    }
}

pub(crate) fn track_link(t: &Track) -> String {
    match &t.album_id {
        Some(a) => format!("https://music.yandex.ru/album/{a}/track/{}", t.id),
        None => format!("https://music.yandex.ru/track/{}", t.id),
    }
}

/// Возвращает, идёт ли таймер сна.
pub(super) fn tick_sleep(ui: &App, player: &Player, s: &Shared, sleep: &RefCell<SleepTimer>) -> bool {
    let now = ui.global::<Now>();
    // Таймер принадлежит тому, кто его поставил: после выхода из аккаунта он не нужен.
    if !ui.get_logged_in() {
        sleep.take();
    }
    let at = *sleep.borrow();
    let left = match at {
        Some(at) => at.saturating_duration_since(Instant::now()).as_secs_f32(),
        None if s.stop_after_track => (s.duration - s.position).max(0.1),
        None => 0.0,
    };
    if at.is_some() && left <= 0.0 {
        // Следующий трек мог ещё не загрузиться: остановить нужно и его.
        // Музыку мог прервать звонок: после него она бы заиграла снова.
        media::forget_resume();
        player.send(Cmd::Pause);
        sleep.take();
    }
    now.set_timer_on(left > 0.0);
    if left > 0.0 {
        now.set_timer_left(timer_text(left.ceil()).into());
    }
    left > 0.0
}

/// Как часто опрашивать плеер. На паузе и в фоне хватает его собственных событий.
pub(super) fn set_pace(playing: bool, sleeping: bool, player_open: bool) {
    let hidden = HIDDEN.get();
    let every = match (hidden, playing, sleeping) {
        (false, true, _) if player_open => Some(POLL_PLAYER),
        (false, true, _) | (_, _, true) => Some(POLL_SLOW),
        _ => None,
    };
    pulse::every(Beat::Place, every);
}

pub(super) fn timer_text(sec: f32) -> String {
    let s = sec.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// Состояние плеера → свойства окна и сцена волны.
/// Как назвать список, у которого своего названия нет: оно меняется вместе с языком.
fn own_title(kind: ListKind) -> Option<&'static str> {
    (kind == ListKind::Likes).then(|| tr!("Мне нравится"))
}

pub(super) fn sync(ui: &App, player: &Player, s: &Shared, scene: &wave_gl::Scene, queue: &Rc<RefCell<Arc<[Track]>>>) {
    now::set_uid(&s.uid);
    now::track_changed(s.track.as_ref());
    pages::source_changed(s);
    pages::sync_menu(player);
    let now = ui.global::<Now>();
    now.set_track_id(s.track.as_ref().map(|t| t.id.as_str()).unwrap_or("").into());
    now.set_playing(s.playing);
    now.set_on(s.playing || s.loading && !s.paused);
    now.set_loading(s.loading);
    now.set_can_seek(s.can_seek);
    if s.playing && ui.get_logged_in() {
        ui.set_started(true);
        warn_no_plus(s);
    }
    now.set_liked(s.track.as_ref().is_some_and(|t| player.is_liked(&t.id)));
    now.set_progress(if s.duration > 0.0 { s.position / s.duration } else { 0.0 });
    now.set_position_text(now::time(s.position).into());
    if s.duration > 0.0 {
        now.set_duration_text(now::time(s.duration).into());
    }
    now.set_lyric(now::lyric_at(s.position));
    now.set_shuffle(s.shuffle);
    now.set_repeat(match s.repeat {
        Repeat::Off => 0,
        Repeat::All => 1,
        Repeat::One => 2,
    });
    let source = match &s.source {
        Source::Wave => tr!("Моя волна"),
        Source::Seed { header, .. } => &lang::saved(header),
        Source::List { title, kind, .. } => own_title(*kind).unwrap_or(title),
    };
    now.set_source(source.into());
    let pill = match &s.source {
        Source::Wave => "",
        Source::Seed { title, .. } if !title.is_empty() => title.as_str(),
        Source::Seed { header, .. } => &lang::saved(header),
        Source::List { title, kind, .. } => own_title(*kind).unwrap_or(title),
    };
    now.set_pill(pill.into());
    let status = match &s.status {
        Status::LoggedOut => "",
        Status::Connecting => tr!("Подключаемся…"),
        Status::Ready if s.track.is_none() => tr!("Загружаем волну…"),
        Status::Ready => "",
        Status::Failed(e) => &api::for_screen(e),
    };
    let status = s.error.as_ref().map(|(e, _)| e.as_str()).unwrap_or(status);
    now.set_status(status.into());
    // На месте этой строки обычно название трека: ошибку иначе не увидят.
    if let Some((e, at)) = s.error.as_ref().filter(|(_, at)| s.track.is_some() && !HIDDEN.get() && TOLD.get() != Some(*at)) {
        TOLD.set(Some(*at));
        toast(e.as_str());
    }

    // Плеер меняет список целиком, только когда очередь стала другой.
    if !Arc::ptr_eq(&queue.borrow(), &s.upcoming) {
        set_queue(ui, &s.upcoming);
        *queue.borrow_mut() = s.upcoming.clone();
    }
    if scene.set_mood(crate::mood::WaveMood::from_track(s.track.as_ref()), ui.get_wave_eases()) {
        ui.window().request_redraw();
    }
}

pub(super) fn set_queue(ui: &App, tracks: &[Track]) {
    let model = Rc::new(VecModel::from(tracks.iter().map(now::track_row).collect::<Vec<_>>()));
    ui.global::<Now>().set_queue(ModelRc::from(model.clone()));
    if !QUEUE_OPEN.get() {
        return;
    }
    let px = (52.0 * ui.window().scale_factor()).round() as u32;
    IMAGES.with(|images| {
        for (i, t) in tracks.iter().enumerate() {
            let Some(uri) = &t.cover else { continue };
            let m = model.clone();
            images.get(&api::pic(uri, px), px, move |img| {
                if let Some(mut row) = m.row_data(i) {
                    row.cover = img.clone();
                    m.set_row_data(i, row);
                }
            });
        }
    });
}
