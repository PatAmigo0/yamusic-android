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
        let (api, uid) = (s.api.clone(), s.uid.clone());
        std::thread::spawn(move || {
            if let Err(e) = api.like_entity(&uid, "artists", &id, remove) {
                log(format!("лайк исполнителя: {e}"));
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
        let (api, uid) = (s.api.clone(), s.uid.clone());
        std::thread::spawn(move || {
            if let Err(e) = api.dislike_artist(&uid, &id, remove) {
                log(format!("дизлайк исполнителя: {e}"));
            }
        });
        !remove
    })
    .unwrap_or(false)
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
