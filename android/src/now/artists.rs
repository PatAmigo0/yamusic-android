//! Лайки и дизлайки исполнителей.

use super::*;

/// Лайк исполнителя с карточки: сразу перекрасить сердце, запрос — в фоне.
/// Исполнитель карточки под плеером; -1 — первый исполнитель трека.
pub fn artist_id(i: i32) -> Option<String> {
    with(|s| s.artists.get(i.max(0) as usize).cloned()).flatten()
}

pub fn artist_liked(id: &str) -> bool {
    with(|s| s.liked_artists.contains(id)).unwrap_or(false)
}

pub fn toggle_artist_like(i: usize) {
    if let Some(id) = with(|s| s.artists.get(i).cloned()).flatten() {
        toggle_artist(&id);
    }
}

/// Лайк исполнителя по id; возвращает, лайкнут ли он теперь.
pub fn toggle_artist(id: &str) -> bool {
    with(|s| {
        let id = id.to_string();
        let remove = !s.liked_artists.insert(id.clone());
        if remove {
            s.liked_artists.remove(&id);
        } else {
            s.disliked_artists.remove(&id);
        }
        refresh_liked(s);
        let (api, uid, session) = (s.api.clone(), s.uid.clone(), Session::now());
        std::thread::spawn(move || {
            if let Err(e) = api.like_entity(&uid, "artists", &id, remove) {
                log(format!("лайк исполнителя: {e}"));
                session.post(move || undo(|s| &mut s.liked_artists, id, remove));
            }
        });
        !remove
    })
    .unwrap_or(false)
}

pub fn artist_disliked(id: &str) -> bool {
    with(|s| s.disliked_artists.contains(id)).unwrap_or(false)
}

/// Дизлайк исполнителя по id; возвращает, стоит ли он теперь. Дизлайк снимает лайк.
pub fn toggle_artist_dislike(id: &str) -> bool {
    with(|s| {
        let id = id.to_string();
        let remove = !s.disliked_artists.insert(id.clone());
        if remove {
            s.disliked_artists.remove(&id);
        } else if s.liked_artists.remove(&id) {
            refresh_liked(s);
        }
        let (api, uid, session) = (s.api.clone(), s.uid.clone(), Session::now());
        std::thread::spawn(move || {
            if let Err(e) = api.dislike_artist(&uid, &id, remove) {
                log(format!("дизлайк исполнителя: {e}"));
                session.post(move || undo(|s| &mut s.disliked_artists, id, remove));
            }
        });
        !remove
    })
    .unwrap_or(false)
}

/// Сервер отметку не принял: на экране снова то, что было.
fn undo(marks: fn(&mut State) -> &mut HashSet<String>, id: String, was_marked: bool) {
    crate::toast("Отметка не сохранилась");
    with(|s| {
        let marks = marks(s);
        if was_marked {
            marks.insert(id);
        } else {
            marks.remove(&id);
        }
        refresh_liked(s);
    });
}

pub(super) fn refresh_liked(s: &State) {
    let Some(ui) = s.ui.upgrade() else { return };
    let model = ui.global::<Now>().get_artist_cards();
    for (i, id) in s.artists.iter().enumerate() {
        if let Some(mut card) = model.row_data(i) {
            card.liked = s.liked_artists.contains(id);
            model.set_row_data(i, card);
        }
    }
}
