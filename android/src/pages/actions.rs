//! Нажатия на странице: карточки, треки, меню, кнопки шапки.

use super::*;

pub(super) fn card(b: usize, i: usize) {
    if let Some(card) = with(|s| s.block(b)?.shown_cards().get(i).cloned()).flatten() {
        open_target(&card.target, &card.title, Some(&card));
    }
}

/// Палец на карточке: её страницу просим уже сейчас, до отпускания проходит десятая доля секунды.
pub(super) fn touched(b: usize, i: usize) {
    with(|s| {
        let Some(target) = s.block(b).and_then(|b| b.shown_cards().get(i)).map(|c| c.target.clone()) else { return };
        if let Some(key @ (Key::Album(_) | Key::Artist(_) | Key::Playlist(..))) = page_of(&target, "") {
            s.ask_ahead(key);
        }
    });
}

pub(super) fn track(b: usize, i: usize) {
    with(|s| {
        let Some(block) = s.block(b) else { return };
        let current = s.player.state().track.map(|t| t.id);
        if current.is_some() && block.tracks.get(i).map(|t| &t.id) == current.as_ref() {
            s.player.send(Cmd::PlayPause);
            return;
        }
        let (kind, id, title) = s.list_source();
        let title = if title.is_empty() { block.title.clone() } else { title };
        s.play(block.tracks.clone(), i, kind, id, title);
    });
}

pub(super) fn menu(b: usize, i: usize) {
    with(|s| {
        let Some(t) = s.block(b).and_then(|b| b.tracks.get(i).cloned()) else { return };
        let Some(ui) = s.ui.upgrade() else { return };
        let pages = ui.global::<Pages>();
        let mut row = prow(&t, None, false);
        let id = row.id.clone();
        s.menu_track = Some(t.clone());
        pages.set_menu_track(row.clone());
        show_marks(&pages, &s.player, &t.id);
        pages.set_menu_open(true);
        if let Some(uri) = &t.cover {
            let px = ((80.0 * ui.window().scale_factor()).round() as u32).min(1000);
            let weak = s.ui.clone();
            IMAGES.with(|images| {
                images.get(&api::pic(uri, px), px, move |img| {
                    let Some(ui) = weak.upgrade() else { return };
                    // Меню могли успеть открыть на другом треке.
                    if ui.global::<Pages>().get_menu_track().id == id {
                        row.cover = img.clone();
                        ui.global::<Pages>().set_menu_track(row.clone());
                    }
                })
            });
        }
    });
}

pub(super) fn menu_action(n: i32) {
    let Some((t, player, api)) = with(|s| s.menu_track.clone().map(|t| (t, s.player.clone(), s.api.clone()))).flatten() else { return };
    match n {
        0 => {
            player.send(Cmd::Wave(Source::Seed { station: format!("track:{}", t.id), header: tr_later!("Моя волна по треку").into(), title: t.title.clone() }));
            player.send(Cmd::Resume);
        }
        1 => player.send(Cmd::LikeTrack(t, None)),
        2 | 3 => player.send(Cmd::Enqueue { tracks: vec![t], next: n == 2 }),
        4 => sys::share(&crate::track_link(&t)),
        6 => {
            if let Some(a) = &t.album_id {
                open(&format!("album:{a}"));
            }
        }
        7 => open_artists(&t.artist_list),
        8 => player.send(Cmd::DislikeTrack(t, None)),
        9 => {
            crate::download::start(api, std::path::Path::new(""), Naming::Plain, vec![t]);
            crate::warn_no_plus(&player.state());
        }
        10 => about(&t),
        _ => {}
    }
}

/// Отметки в меню трека: на экране то, что знает плеер, и отказ сервера тоже.
pub fn sync_menu(player: &Player) {
    with(|s| {
        let Some(ui) = s.ui.upgrade() else { return };
        let pages = ui.global::<Pages>();
        if let Some(t) = s.menu_track.as_ref().filter(|_| pages.get_menu_open()) {
            show_marks(&pages, player, &t.id);
        }
    });
}

fn show_marks(pages: &Pages, player: &Player, id: &str) {
    pages.set_menu_liked(player.is_liked(id));
    pages.set_menu_disliked(player.is_disliked(id));
}

thread_local! {
    /// О каком треке открыта шторка: ответ про прошлый туда не попадёт.
    static ABOUT: RefCell<String> = RefCell::default();
    /// Чья обложка открыта во весь экран.
    static VIEWED: RefCell<String> = RefCell::default();
}

/// Шторка «О треке»: шапка сразу, участники записи — когда придут.
pub fn about(t: &Track) {
    let Some((Some(ui), api)) = with(|s| (s.ui.upgrade(), s.api.clone())) else { return };
    let pages = ui.global::<Pages>();
    let title = if t.version.is_empty() { t.title.clone() } else { format!("{} ({})", t.title, t.version) };
    pages.set_about_title(title.into());
    pages.set_about_artists(t.artists.clone().into());
    pages.set_about_roles(ModelRc::default());
    pages.set_about_names(ModelRc::default());
    pages.set_about_status(tr!("Загрузка…").into());
    pages.set_about_open(true);
    let id = t.id.clone();
    ABOUT.with(|a| a.replace(id.clone()));
    std::thread::spawn(move || {
        let res = api.track_credits(&id);
        let _ = slint::invoke_from_event_loop(move || {
            if ABOUT.with(|a| *a.borrow() != id) {
                return;
            }
            let Some(ui) = crate::UI.get().and_then(|w| w.upgrade()) else { return };
            let pages = ui.global::<Pages>();
            match res {
                Ok(credits) if credits.is_empty() => pages.set_about_status(tr!("Нет данных об участниках записи").into()),
                Ok(credits) => {
                    let (roles, names): (Vec<SharedString>, Vec<SharedString>) = credits.into_iter().map(|(r, n)| (r.into(), n.into())).unzip();
                    pages.set_about_roles(ModelRc::new(VecModel::from(roles)));
                    pages.set_about_names(ModelRc::new(VecModel::from(names)));
                }
                Err(e) => {
                    log(format!("о треке: {e}"));
                    pages.set_about_status(tr!("Не удалось загрузить: {why}", why = api::for_screen(&e)).into());
                }
            }
        });
    });
}

pub(super) fn pick(i: usize) {
    if let Some(t) = with(|s| s.menu_track.clone()).flatten() {
        now::add_to_playlist(i, t);
    }
}

pub(super) fn more(b: usize) {
    if let Some(key) = with(|s| s.block(b).and_then(|b| b.more.clone())).flatten() {
        push(key);
    }
}

pub(super) fn sort_picked(sort: i32) {
    PLAYLIST_SORT.store(sort, Ordering::Relaxed);
    with(|s| {
        let Some(d) = s.stack.last_mut().and_then(|e| e.data.as_mut()).map(Rc::make_mut) else { return };
        if d.playlists.is_empty() {
            return;
        }
        d.tabs = sorted_playlists(&d.playlists, sort);
        s.remember_top();
        s.show();
    });
}

pub(super) fn chip(b: usize, i: usize) {
    with(|s| {
        let Some(e) = s.stack.last_mut() else { return };
        let Some(d) = e.data.as_mut().map(Rc::make_mut) else { return };
        let Some(block) = d.visible_mut(b) else { return };
        if block.kind == CHIPS {
            // Вкладки всей страницы: блоки ниже полосы меняются целиком.
            block.chip = i;
            d.tab = i;
            s.remember_top();
            s.show();
            return;
        }
        let old_block = block.clone();
        block.chip = i;
        s.remember_top();
        s.rebuild_block(b, Some(&old_block));
    });
}

pub(super) fn close_viewer() {
    VIEWED.with(|v| v.borrow_mut().clear());
    with(|s| {
        if let Some(ui) = s.ui.upgrade() {
            let pages = ui.global::<Pages>();
            pages.set_viewer_open(false);
            pages.set_viewer(Image::default());
        }
    });
}

pub(super) fn action(b: usize, n: i32) {
    with(|s| {
        let Some(e) = s.top() else { return };
        let Some(d) = e.data.clone() else { return };
        let Some(block) = d.visible().get(b).map(|b| (*b).clone()) else { return };
        match (n, &d.entity) {
            // «Моя волна по исполнителю» и «Слушать» у исполнителя.
            (_, Entity::Album(id)) if block.kind == WAVE => {
                s.player.send(Cmd::Wave(Source::Seed { station: format!("album:{id}"), header: tr_later!("Моя волна по альбому").into(), title: d.title.clone() }));
                s.player.send(Cmd::Resume);
            }
            (4, _) => {
                let Some(ui) = s.ui.upgrade() else { return };
                let pages = ui.global::<Pages>();
                let info = block.cards.first().cloned().unwrap_or_default();
                pages.set_viewer_title(block.title.clone().into());
                pages.set_viewer_artist(info.title.into());
                pages.set_viewer_year(info.subtitle.into());
                pages.set_viewer_bg(crate::look::under_white(block.bg.unwrap_or([0x55; 3])));
                pages.set_viewer(Image::default());
                pages.set_viewer_open(true);
                VIEWED.with(|v| v.replace(block.image.clone().unwrap_or_default()));
                if let Some(uri) = &block.image {
                    let (weak, uri) = (s.ui.clone(), uri.clone());
                    IMAGES.with(|images| {
                        images.get(&api::pic(&uri, 1000), 1000, move |img| {
                            if let Some(ui) = weak.upgrade().filter(|ui| {
                                ui.global::<Pages>().get_viewer_open() && VIEWED.with(|v| *v.borrow() == uri)
                            }) {
                                ui.global::<Pages>().set_viewer(img.clone());
                            }
                        })
                    });
                }
            }
            (5, Entity::Album(_)) if block.artists.iter().filter(|a| !a.id.is_empty()).count() > 1 => open_artists(&block.artists),
            (5, _) => {
                if let Some(key) = block.more.clone() {
                    s.open(key);
                }
            }
            (2, _) if d.is_playing(&s.player.state(), &s.list_source()) => s.player.send(Cmd::PlayPause),
            (7, _) => {
                let now = s.player.state();
                if d.is_playing(&now, &s.list_source()) {
                    return s.player.send(Cmd::Shuffle(!now.shuffle));
                }
                if d.tracks().is_empty() && e.is_preview {
                    if let Some(top) = s.stack.last_mut() {
                        top.pending_action = Some((b, n));
                    }
                    return crate::toast(tr!("Загружаем треки…"));
                }
                let tracks = d.tracks().to_vec();
                let (kind, id, title) = s.list_source();
                s.player.send(Cmd::Shuffle(true));
                s.play(tracks, random_below(d.tracks().len()), kind, id, title);
            }
            (_, Entity::Artist(id)) if block.kind == WAVE || n == 2 => {
                let name = d.title.clone();
                s.player.send(Cmd::Wave(Source::Seed { station: format!("artist:{id}"), header: tr_later!("Моя волна по исполнителю").into(), title: name }));
                s.player.send(Cmd::Resume);
            }
            (0 | 3, Entity::Artist(id)) => {
                if n == 0 {
                    now::toggle_artist(id);
                } else {
                    now::toggle_artist_dislike(id);
                }
                let (liked, disliked) = (now::artist_liked(id), now::artist_disliked(id));
                if let Some(e) = s.stack.last_mut() {
                    if let Some(bl) = e.data.as_mut().and_then(|d| Rc::make_mut(d).visible_mut(b)) {
                        bl.liked = liked;
                        bl.disliked = disliked;
                    }
                }
                s.rebuild_block(b, None);
            }
            (1, Entity::Artist(id)) => {
                let (api, p) = (s.api.clone(), s.player.clone());
                let (id, session) = (id.clone(), Session::now());
                std::thread::spawn(move || match api.trailer(&format!("artists/{id}")) {
                    Ok((title, tracks)) => session.post(move || {
                        p.send(Cmd::PlayList { source: Source::List { kind: ListKind::Artist, id, title }, tracks, start: 0, after: After::Wave(Source::Wave) });
                        p.send(Cmd::Resume);
                    }),
                    Err(e) => log(format!("трейлер: {e}")),
                });
            }
            (2, _) => {
                if d.tracks().is_empty() && e.is_preview {
                    if let Some(top) = s.stack.last_mut() {
                        top.pending_action = Some((b, n));
                    }
                    return crate::toast(tr!("Загружаем треки…"));
                }
                let tracks: Vec<Track> = d.tracks().to_vec();
                let (kind, id, title) = s.list_source();
                s.play(tracks, 0, kind, id, title);
            }
            (0, Entity::Album(id)) | (0, Entity::Playlist(_, id)) => {
                let what = if matches!(d.entity, Entity::Album(_)) { "albums" } else { "playlists" };
                let key = match &d.entity {
                    Entity::Playlist(u, k) => format!("{u}:{k}"),
                    _ => id.clone(),
                };
                let (liked, uid) = (!block.liked, now::uid());
                if uid.is_empty() {
                    return;
                }
                let page = e.key.clone();
                let number = s.likes.start(&page, !liked, liked);
                s.show_like(&page, b, liked);
                let (api, session) = (s.api.clone(), Session::now());
                crate::session::in_order(move || {
                    let sent = api.like_entity(&uid, what, &key, !liked);
                    let accepted = sent.inspect_err(|e| log(format!("лайк: {e}"))).is_ok();
                    session.post(move || {
                        let back = with(|s| s.likes.finish(&page, number, liked, accepted).inspect(|&saved| s.show_like(&page, b, saved))).flatten();
                        if back.is_some() {
                            crate::toast(tr!("Отметка не сохранилась"));
                        }
                    });
                });
            }
            (6, _) => {
                if d.tracks().is_empty() && e.is_preview {
                    if let Some(top) = s.stack.last_mut() {
                        top.pending_action = Some((b, n));
                    }
                    return crate::toast(tr!("Загружаем треки…"));
                }
                let tracks: Vec<Track> = d.tracks().to_vec();
                let artist = matches!(d.entity, Entity::Album(_)).then(|| d.head.first().map(|h| h.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default());
                let (folder, naming) = list_dir(artist.as_deref(), &d.title);
                crate::download::start(s.api.clone(), &folder, naming, tracks);
                crate::warn_no_plus(&s.player.state());
            }
            (3, Entity::Album(id)) => sys::share(&format!("https://music.yandex.ru/album/{id}")),
            (3, Entity::Playlist(u, k)) => sys::share(&format!("https://music.yandex.ru/users/{u}/playlists/{k}")),
            _ => {}
        }
    });
}

/// Случайный номер меньше `n`: с какого трека начать вперемешку.
fn random_below(n: usize) -> usize {
    use std::hash::{BuildHasher, Hasher};
    let roll = std::collections::hash_map::RandomState::new().build_hasher().finish();
    (roll % n.max(1) as u64) as usize
}
