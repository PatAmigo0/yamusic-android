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
        crate::pages::marks_changed();
    }
}

/// Лайк исполнителя по id. Снимает «Не нравится».
pub fn toggle_artist(id: &str) {
    mark(id, false);
}

pub fn artist_disliked(id: &str) -> bool {
    with(|s| s.disliked_artists.contains(id)).unwrap_or(false)
}

/// Дизлайк исполнителя по id. Снимает лайк.
pub fn toggle_artist_dislike(id: &str) {
    mark(id, true);
}

/// Лайк и дизлайк исполнителя.
pub(super) type Marks = (bool, bool);

/// Поставить или снять отметку: на экране сразу, на сервере по очереди. Лайк и дизлайк исключают друг
/// друга, вторую отметку сервер снимает сам.
fn mark(id: &str, dislike: bool) {
    let id = id.to_string();
    with(|s| {
        let uid = s.uid();
        if uid.is_empty() {
            return;
        }
        let before = s.marks(&id);
        let after = match (before, dislike) {
            ((liked, true), true) => (liked, false),
            ((true, disliked), false) => (false, disliked),
            (_, true) => (false, true),
            (_, false) => (true, false),
        };
        let number = s.artist_edits.start(&id, before, after);
        s.set_marks(&id, after);
        let (api, session) = (s.api.clone(), Session::now());
        crate::session::in_order(move || {
            let sent = if dislike { api.dislike_artist(&uid, &id, !after.1) } else { api.like_entity(&uid, "artists", &id, !after.0) };
            let accepted = sent.inspect_err(|e| log(format!("отметка исполнителя: {e}"))).is_ok();
            session.post(move || finish(&id, number, after, accepted));
        });
    });
}

fn finish(id: &String, number: u64, sent: Marks, accepted: bool) {
    let back = with(|s| s.artist_edits.finish(id, number, sent, accepted).inspect(|&saved| s.set_marks(id, saved))).flatten();
    if back.is_some() {
        crate::toast(tr!("Отметка не сохранилась"));
        crate::pages::marks_changed();
    }
}

impl State {
    fn marks(&self, id: &str) -> Marks {
        (self.liked_artists.contains(id), self.disliked_artists.contains(id))
    }

    fn set_marks(&mut self, id: &str, (liked, disliked): Marks) {
        for (set, on) in [(&mut self.liked_artists, liked), (&mut self.disliked_artists, disliked)] {
            if on {
                set.insert(id.to_string());
            } else {
                set.remove(id);
            }
        }
        refresh_liked(self);
    }

    /// Списки с сервера; отметки, которые ещё едут, новее их.
    pub(super) fn load_marks(&mut self, liked: Option<HashSet<String>>, disliked: Option<HashSet<String>>) {
        if let Some(liked) = liked {
            self.liked_artists = liked;
        }
        if let Some(disliked) = disliked {
            self.disliked_artists = disliked;
        }
        let waiting: Vec<(String, Marks)> = self.artist_edits.waiting().map(|(id, marks)| (id.clone(), marks)).collect();
        for (id, marks) in waiting {
            self.set_marks(&id, marks);
        }
        refresh_liked(self);
    }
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
