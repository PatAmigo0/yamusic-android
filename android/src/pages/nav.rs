//! Переходы: вкладки, назад, открыть по ссылке, привязка к интерфейсу.

use super::*;

/// Выход из аккаунта: ответы, которые ещё едут, показывать больше некому.
pub fn clear() {
    ST.with(|s| *s.borrow_mut() = None);
}

/// Урезать кэш страниц и скрытые уровни стека в памяти при уходе в фон или нехватке памяти.
pub fn trim(keep: usize) {
    with(|s| {
        s.cache.trim(keep);
        // Предзагруженные копии уже лежат на диске: в фоне и при нехватке памяти их не держим.
        s.saved.clear();
        s.saved.shrink_to_fit();
        let len = s.stack.len();
        let drop_until = if keep == 0 { len.saturating_sub(1) } else { len.saturating_sub(keep) };
        for (i, e) in s.stack.iter_mut().enumerate() {
            if keep == 0 || i + 1 < len {
                e.saved = None;
            }
            if i < drop_until {
                e.data = None;
                e.found.clear();
                e.is_preview = false;
                e.is_live = false;
                e.outdated = false;
                e.parts.clear();
                e.blocks = Rc::new(VecModel::default());
            }
        }
    });
}

pub fn start(ui: &App, api: Arc<Api>, player: Player) {
    pub(super) static SESSION: AtomicU64 = AtomicU64::new(0);
    let session = SESSION.fetch_add(1, Ordering::Relaxed) + 1;
    preload(&api, session);
    ST.with(|s| {
        *s.borrow_mut() = Some(St {
            ui: ui.as_weak(),
            api,
            player,
            stack: Vec::new(),
            tab: 0,
            serial: 0,
            session,
            cache: Cache::default(),
            saved: HashMap::new(),
            search_timer: slint::Timer::default(),
            search_seq: 0,
            menu_track: None,
            heard: Default::default(),
            likes: Edits::default(),
            ahead: None,
        })
    });
    ui.on_tab_clicked(tab);
    let p = ui.global::<Pages>();
    p.on_back(back);
    p.on_open_search(|| push(Key::Search));
    p.on_card(|b, i| {
        let (b, first) = part(b);
        card(b, first + i as usize);
    });
    p.on_touched(|b, i| {
        let (b, first) = part(b);
        touched(b, first + i as usize);
    });
    p.on_track(|b, i| {
        let (b, first) = part(b);
        track(b, first + i as usize)
    });
    p.on_appeared(|b| {
        with(|s| s.load_part(b as usize));
    });
    p.on_retry(retry);
    p.on_more(|b| more(part(b).0));
    p.on_chip(|b, i| chip(part(b).0, i as usize));
    p.on_sort_picked(sort_picked);
    p.on_action(|b, n| action(part(b).0, n));
    p.on_close_viewer(close_viewer);
    p.on_search_edited(|t| search_edited(t.to_string(), Duration::from_millis(450)));
    p.on_search_submit(|t| search_edited(t.to_string(), Duration::ZERO));
    p.on_menu(|b, i| {
        let (b, first) = part(b);
        menu(b, first + i as usize)
    });
    p.on_menu_action(menu_action);
    p.on_about_current(|| {
        if let Some(t) = with(|s| s.player.state().track).flatten() {
            about(&t);
        }
    });
    p.on_pick(|i| pick(i as usize));
    p.on_pick_current(|| {
        with(|s| {
            let Some(t) = s.player.state().track else { return };
            s.menu_track = Some(t);
            if now::playlist(0).is_none() {
                now::reload_playlists();
            }
            if let Some(ui) = s.ui.upgrade() {
                ui.global::<Pages>().set_pick_open(true);
            }
        });
    });
    p.on_pick_artist(|i| {
        if let Some(id) = ARTIST_IDS.with(|ids| ids.borrow().get(i as usize).cloned()) {
            open(&format!("artist:{id}"));
        }
    });
}

thread_local! {
    pub(super) static ARTIST_IDS: RefCell<Vec<String>> = RefCell::default();
}

/// Одного исполнителя открывает сразу, из нескольких даёт выбрать в шторке.
pub fn open_artists(artists: &[api::Named]) {
    let artists: Vec<&api::Named> = artists.iter().filter(|a| !a.id.is_empty()).collect();
    match artists.as_slice() {
        [] => {}
        [one] => open(&format!("artist:{}", one.id)),
        many => {
            let Some(ui) = crate::UI.get().and_then(|w| w.upgrade()) else { return };
            ARTIST_IDS.with(|ids| *ids.borrow_mut() = many.iter().map(|a| a.id.clone()).collect());
            let names: Vec<SharedString> = many.iter().map(|a| a.name.as_str().into()).collect();
            let pages = ui.global::<Pages>();
            pages.set_artist_names(ModelRc::new(VecModel::from(names)));
            pages.set_artists_open(true);
        }
    }
}

/// Открыть заново вкладку, которая на экране: сменился язык.
pub fn reopen(ui: &App) {
    tab(ui.get_tab());
}

pub(super) fn tab(t: i32) {
    with(|s| {
        let Some(ui) = s.ui.upgrade() else { return };
        s.search_timer.stop();
        if t == 0 {
            IMAGES.with(|images| images.cancel_pending());
            s.stack.clear();
            s.tab = 0;
            ui.set_tab(0);
            state::hide(&ui);
            return;
        }
        if s.tab == t && s.stack.len() > 1 {
            IMAGES.with(|images| images.cancel_pending());
            s.stack.truncate(1);
            s.show();
            if let Some(top) = s.stack.last().filter(|e| e.data.is_none() && e.error.is_empty()) {
                let (id, key) = (top.id, top.key.clone());
                s.request_saved(id, key.clone());
                s.request(id, key, false);
            }
            return;
        }
        s.tab = t;
        ui.set_tab(t);
        s.stack.clear();
        let key = match t {
            1 => Key::Home,
            _ => Key::Collection,
        };
        s.open(key);
    });
}

pub(super) fn push(key: Key) {
    push_from(key, None);
}

/// Открыть страницу карточки `card`.
fn push_from(key: Key, card: Option<&LCard>) {
    with(|s| {
        s.leave_profile();
        s.open_from(key, card);
    });
}

pub(super) fn back() {
    with(|s| {
        s.search_timer.stop();
        IMAGES.with(|images| images.cancel_pending());
        if s.stack.len() > 1 {
            s.stack.pop();
            s.restore_query();
            s.show();
            if let Some(top) = s.stack.last().filter(|e| e.data.is_none() && e.error.is_empty()) {
                let (id, key) = (top.id, top.key.clone());
                s.request_saved(id, key.clone());
                s.request(id, key, false);
            }
        } else {
            s.stack.clear();
            s.tab = 0;
            if let Some(ui) = s.ui.upgrade() {
                ui.set_tab(0);
                state::hide(&ui);
            }
        }
    });
}

/// Блок страницы и сдвиг треков для номера блока на экране.
pub(super) fn part(shown: i32) -> (usize, usize) {
    let shown = shown as usize;
    with(|s| s.part(shown)).unwrap_or((shown, 0))
}

/// Появилась сеть: страница с ошибкой загружается заново, старая обновляется, остальные добирают обложки.
pub fn online() {
    retry();
    with(|s| {
        if let Some(e) = s.stack.last_mut().filter(|e| e.outdated) {
            e.outdated = false;
            let (id, key) = (e.id, e.key.clone());
            s.request(id, key, true);
        }
        s.reload_images();
    });
}

/// Отметки исполнителей поменялись не здесь: перерисовать шапку открытой страницы.
pub fn marks_changed() {
    with(|s| {
        let is_artist = s.top().and_then(|e| e.data.as_ref()).is_some_and(|d| matches!(d.entity, Entity::Artist(_)));
        if is_artist {
            if let Some(data) = s.stack.last_mut().and_then(|e| e.data.as_mut()) {
                data.mark_artist();
            }
            s.rebuild_block(0, None);
        }
    });
}

/// Загрузить заново страницу, которая не открылась.
pub(super) fn retry() {
    let query = with(|s| {
        let failed = s.top().filter(|e| !e.error.is_empty()).map(|e| e.key.clone());
        let query = s.ui.upgrade().map(|ui| ui.global::<Pages>().get_query()).unwrap_or_default();
        if failed == Some(Key::Search) && !query.trim().is_empty() {
            s.stack.last_mut()?.error.clear();
            s.show();
            return Some(query);
        }
        if let Some(key) = failed {
            s.stack.pop();
            // `open` запомнит место на странице под этой, а на экране сейчас место этой.
            if let Some((ui, under)) = s.ui.upgrade().zip(s.stack.last()) {
                ui.global::<Pages>().set_scroll(under.scroll);
            }
            s.open(key);
        }
        None
    });
    if let Some(query) = query.flatten() {
        search_edited(query.to_string(), Duration::ZERO);
    }
}

/// Сменился трек или источник.
pub fn source_changed(now: &Shared) {
    let id = now.track.as_ref().map_or("", |t| t.id.as_str());
    with(|s| {
        if s.heard.0 != id || s.heard.1 != now.source {
            s.heard = (id.to_string(), now.source.clone());
            s.sync_here(now);
        }
    });
}

/// Открыть страницу поверх волны или плеера: album:ID, artist:ID, playlists.
pub fn open(target: &str) {
    open_target(target, "", None);
}

/// Страница, на которую ведёт карточка. `None`: карточка открывает не страницу.
pub(super) fn page_of(target: &str, title: &str) -> Option<Key> {
    let (kind, arg) = target.split_once(':').unwrap_or((target, ""));
    Some(match kind {
        "album" => Key::Album(arg.into()),
        "playlist" => match arg.split_once(':') {
            Some((u, k)) => Key::Playlist(u.into(), k.into()),
            None => return None,
        },
        "artist" if !arg.is_empty() => Key::Artist(arg.into()),
        "likes" => Key::Likes,
        "history" => Key::History,
        "playlists" => Key::Playlists,
        "albums" => Key::Albums,
        "shelf" => Key::Shelf,
        "new-episodes" => Key::NewEpisodes,
        "landing" => {
            let mut p = arg.splitn(2, ':');
            let skel = p.next().unwrap_or("main").to_string();
            let tab = p.next().and_then(|t| t.parse().ok()).unwrap_or(0);
            Key::Landing(skel, tab, title.into())
        }
        "tag" => Key::Tag(arg.into()),
        "concerts" => Key::Concerts,
        _ => return None,
    })
}

pub(super) fn open_target(target: &str, title: &str, card: Option<&LCard>) {
    let (kind, arg) = target.split_once(':').unwrap_or((target, ""));
    if let Some(key) = page_of(target, title) {
        return push_from(key, card);
    }
    match kind {
        "query" => {
            let q = arg;
            with(|s| {
                s.leave_profile();
                s.open(Key::Search);
                if let Some(ui) = s.ui.upgrade() {
                    ui.global::<Pages>().set_query(q.into());
                }
            });
            search_edited(q.to_string(), Duration::ZERO);
        }
        "station" => {
            with(|s| {
                let own = arg == api::WAVE;
                let source = if own { Source::Wave } else { Source::Seed { station: arg.into(), header: tr_later!("Моя волна").into(), title: title.into() } };
                s.player.send(Cmd::Wave(source));
                s.player.send(Cmd::Resume);
            });
        }
        "url" => sys::open_url(arg),
        "concert" => sys::open_url(&format!("https://music.yandex.ru/concert/{arg}")),
        _ => {}
    }
}
