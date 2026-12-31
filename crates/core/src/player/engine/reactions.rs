//! Лайки и дизлайки: запись на сервер по порядку и слияние со списками из сети.

use crate::api::{Res, Track};
use crate::player::{LikeCompleted, Msg, Reaction};

use super::Engine;

pub(super) struct ReactionWrite {
    first: u64,
    latest: u64,
    saved: Option<Reaction>,
    confirmed: bool,
    in_flight: bool,
    confirmed_epoch: Option<u64>,
}

impl Engine {
    pub(super) fn likes_changed(&self) {
        let mut s = self.sh();
        s.likes_revision = s.likes_revision.wrapping_add(1);
    }

    pub(super) fn prune_reaction_writes(&mut self) {
        let oldest_read = [self.likes_read_epoch, self.dislikes_read_epoch, self.batch_read_epoch]
            .into_iter()
            .flatten()
            .min();
        self.reaction_writes.retain(|_, write| {
            write.in_flight || oldest_read.is_some_and(|epoch| write.confirmed_epoch.is_some_and(|c| epoch < c))
        });
    }

    pub(super) fn merge_reactions(&mut self, ids: Vec<String>, kind: Reaction, read_epoch: u64) {
        let mut likes = self.likes.lock().unwrap();
        let mut changed = false;
        for id in ids {
            if let Some(write) = self.reaction_writes.get_mut(&id) {
                if write.in_flight {
                    if !write.confirmed {
                        write.saved = Some(kind);
                    }
                    continue;
                }
                if write.confirmed_epoch.is_some_and(|c| read_epoch < c) {
                    continue;
                }
            }
            match kind {
                Reaction::Like => {
                    self.dislikes.lock().unwrap().remove(&id);
                    changed |= likes.insert(id);
                }
                Reaction::Dislike => {
                    changed |= likes.remove(&id);
                    self.dislikes.lock().unwrap().insert(id);
                }
            }
        }
        drop(likes);
        if changed {
            self.likes_changed();
        }
        self.sh().disliked = self.q.current.as_ref().is_some_and(|t| self.dislikes.lock().unwrap().contains(&t.id));
    }

    fn show_reaction(&mut self, id: &str, state: Option<Reaction>) {
        let mut likes = self.likes.lock().unwrap();
        let changed = if state == Some(Reaction::Like) { likes.insert(id.to_string()) } else { likes.remove(id) };
        drop(likes);
        if changed {
            self.likes_changed();
        }
        let disliked = state == Some(Reaction::Dislike);
        if disliked {
            self.dislikes.lock().unwrap().insert(id.to_string());
        } else {
            self.dislikes.lock().unwrap().remove(id);
        }
        if self.q.current.as_ref().is_some_and(|t| t.id == id) {
            self.sh().disliked = disliked;
        }
    }

    pub(super) fn write_reaction(&mut self, track: &Track, kind: Reaction, remove: bool, done: Option<LikeCompleted>) {
        // Пока сервер не назвал аккаунт, отметку некуда записать.
        let (Some(api), false) = (self.api.clone(), self.uid.is_empty()) else {
            let refused = Err("нет связи с сервером".to_string());
            if let Some(done) = done {
                done(track, !remove, &refused);
            }
            return self.error(tr!("Отметка не сохранилась: нет связи с сервером"));
        };
        let old = if self.likes.lock().unwrap().contains(&track.id) {
            Some(Reaction::Like)
        } else if self.dislikes.lock().unwrap().contains(&track.id) {
            Some(Reaction::Dislike)
        } else {
            None
        };
        self.reaction_seq += 1;
        let seq = self.reaction_seq;
        let entry = self
            .reaction_writes
            .entry(track.id.clone())
            .or_insert(ReactionWrite {
                first: seq,
                latest: seq,
                saved: old,
                confirmed: false,
                in_flight: true,
                confirmed_epoch: None,
            });
        entry.latest = seq;
        entry.in_flight = true;
        self.show_reaction(&track.id, kind.applied(old, remove));
        let (uid, track, tx) = (self.uid.clone(), track.clone(), self.tx.clone());
        let _ = self.bg.send(Box::new(move || {
            let id = track.full_id();
            let result = match kind {
                Reaction::Like => api.like(&uid, &id, remove),
                Reaction::Dislike => api.dislike(&uid, &id, remove),
            };
            if let Some(done) = done {
                done(&track, !remove, &result);
            }
            let _ = tx.send(Msg::ReactionFinished { uid, id: track.id, seq, kind, remove, result });
        }));
    }

    pub(super) fn toggle_like(&mut self, t: Track, done: Option<LikeCompleted>) {
        let remove = self.likes.lock().unwrap().contains(&t.id);
        self.write_reaction(&t, Reaction::Like, remove, done);
        if self.wave.session.is_empty() {
            return;
        }
        if let Some(w) = self.q.find_in_wave(&t.id) {
            self.feedback(if remove { "unlike" } else { "like" }, Some(&w), None);
        }
    }

    /// Принять ответ сервера на запись реакции `seq` к треку `id`.
    pub(super) fn finish_reaction(&mut self, id: &str, seq: u64, kind: Reaction, remove: bool, result: Res<()>) {
        let Some(write) = self.reaction_writes.get_mut(id) else { return };
        if seq < write.first {
            return;
        }
        if result.is_ok() {
            write.saved = kind.applied(write.saved, remove);
            write.confirmed = true;
            self.reaction_epoch += 1;
            write.confirmed_epoch = Some(self.reaction_epoch);
        }
        if seq == write.latest {
            write.in_flight = false;
            let saved = write.saved;
            if !write.confirmed {
                self.reaction_writes.remove(id);
            }
            self.show_reaction(id, saved);
            self.prune_reaction_writes();
        }
        if let Err(e) = result {
            crate::config::log(format!("{}: {e}", if kind == Reaction::Like { "лайк" } else { "дизлайк" }));
            let why = crate::api::for_screen(&e);
            self.error(match kind {
                Reaction::Like => tr!("Лайк не сохранился: {why}", why),
                Reaction::Dislike => tr!("Дизлайк не сохранился: {why}", why),
            });
        }
    }
}
