//! Синхронизация плеера с Ynison. До запуска звука только читаем состояние.

#[cfg(test)]
mod tests;

use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use crate::api::ynison::{Away, Change, Event, Now, Playback, Playing, Session, Update};
use crate::player::wave_session::resolve_playing;
use crate::player::{Done, Msg};

use super::Engine;

const YNISON_EVERY: Duration = Duration::from_secs(60);
/// Столько соединение живёт на паузе: дольше оно только будило бы радио.
const IDLE_SESSION: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct Ynison {
    pub session: Option<Session>,
    pub seek_due: Option<Instant>,
    pub volume_due: Option<Instant>,
    pub system_volume: Option<f32>,
    pub remote_request: u64,
    pub remote_pending: bool,
    /// Поколение удалённой загрузки и признак локального изменения паузы.
    pub remote_load: Option<(u64, bool)>,
    /// Позиция на случай выхода, пока следующий трек ещё грузится.
    pub last_playback: Option<Playback>,
    published: Option<Instant>,
    paused_since: Option<Instant>,
    pub transfer: Transfer,
    /// Просьба сервера не приходить переживает сессию, а новый вход её снимает.
    pub away: Away,
}

/// Перевод музыки на другое устройство. Пока сервер не ответил, следующий выбор ждёт.
#[derive(Default)]
pub(super) struct Transfer {
    pub busy: bool,
    pub next: Option<(Option<String>, Done)>,
}

impl Ynison {
    pub fn cancel_remote(&mut self) {
        self.remote_request += 1;
        self.remote_pending = false;
    }

    pub fn reset(&mut self) {
        let (transfer, away) = (std::mem::take(&mut self.transfer), self.away.clone());
        *self = Self { remote_request: self.remote_request + 1, system_volume: self.system_volume, transfer, away, ..Self::default() };
    }
}

impl Engine {
    pub(super) fn playback(&self) -> Option<Playback> {
        let current = self.q.current.as_ref()?;
        let pos = self.awaited_pos();
        Some(Playback {
            duration_ms: current.duration_ms,
            progress_ms: ((pos * 1000.0).round() as u64).min(current.duration_ms),
            // Перемотка ждёт сеть, но музыка включена: сказать «пауза» значит отдать её другому устройству.
            paused: self.paused || !self.loaded || self.seek_wait.is_none() && self.deck().is_some_and(|deck| deck.is_paused()),
        })
    }

    pub(super) fn ynison_now(&self) -> Option<Now> {
        self.wave.ynison_now(&self.q, &self.uid, self.playback()?)
    }

    /// Возвращает `true`, если уже вызвал `publish_queue` (и запомнил `place.json`).
    pub(super) fn publish_start(&mut self) -> bool {
        if self.ynison.session.is_none() {
            if self.paused || !self.loaded {
                return false;
            }
            let Some(api) = &self.api else { return false };
            let volume = self.ynison.system_volume.unwrap_or(self.volume);
            self.ynison.session = Some(Session::start(api.token().to_owned(), volume, self.ynison.away.clone(), {
                let tx = self.tx.clone();
                move || {
                    let _ = tx.send(Msg::Wake);
                }
            }));
        }
        self.publish_queue();
        true
    }

    pub(super) fn publish_queue(&mut self) {
        self.remember_place();
        if !self.loaded {
            // Локальное изменение очереди опубликует play_loaded после загрузки.
            self.ynison.remote_load = None;
            return;
        }
        if self.ynison.remote_pending {
            return;
        }
        let Some(session) = &self.ynison.session else { return };
        if let Some(now) = self.ynison_now() {
            self.ynison.seek_due = None;
            self.ynison.published = Some(Instant::now());
            // На сервере теперь этот трек: место прежнего к нему не относится.
            self.ynison.last_playback = None;
            session.send(Update::Queue(now));
        }
    }

    pub(super) fn publish_status(&mut self) {
        self.remember_place();
        self.ynison.seek_due = None;
        self.ynison.published = Some(Instant::now());
        if let Some((_, changed)) = &mut self.ynison.remote_load {
            *changed = true;
        }
        if self.loaded && !self.ynison.remote_pending {
            if let (Some(session), Some(status)) = (&self.ynison.session, self.playback()) {
                session.send(Update::Status(status));
            }
        }
    }

    pub(super) fn publish_end(&mut self, finished: bool) {
        self.ynison.seek_due = None;
        if let (Some(session), Some(mut status)) = (&self.ynison.session, self.playback()) {
            status.paused = true;
            if finished {
                status.progress_ms = status.duration_ms;
            }
            session.send(Update::Status(status));
        }
    }

    pub(super) fn leave(&mut self, done: Sender<()>) {
        self.cancel_load();
        self.drop_prefetch();
        self.keep_audio_on_exit();
        self.remember_place_now();
        let reply = match self.progress_job(false) {
            Some(job) => {
                let (tx, rx) = mpsc::channel();
                let _ = self.bg.send(Box::new(move || {
                    job();
                    let _ = rx.recv();
                    let _ = done.send(());
                }));
                tx
            }
            None => done,
        };
        let Some(session) = self.ynison.session.take() else {
            let _ = reply.send(());
            return;
        };
        let status = if self.ynison.remote_pending {
            None
        } else if self.loaded {
            self.playback().or(self.ynison.last_playback)
        } else {
            self.ynison.last_playback
        };
        let status = status.map(|p| Playback { paused: true, ..p });
        session.send(Update::Leave(status, reply));
    }

    pub(super) fn lose_ynison(&mut self) {
        self.ynison.reset();
        self.sh().handed_over += 1;
        if !self.paused {
            self.pause();
        }
    }

    /// Что получит другое устройство. `None`: пока здесь выполняют чужую команду, на сервере новее.
    pub(super) fn transfer_snapshot(&self) -> Option<Now> {
        if self.ynison.remote_pending {
            return None;
        }
        let mut now = self.ynison_now()?;
        // Без сессии музыка на паузе давно, и выбор устройства её включает. Трек, который ещё
        // грузится, паузой не считается.
        now.playback.paused = self.ynison.session.is_some() && self.paused;
        Some(now)
    }

    pub(super) fn transfer_device(&mut self, target: Option<String>, done: Done) {
        if self.ynison.transfer.busy {
            if let Some((_, forgotten)) = self.ynison.transfer.next.replace((target, done)) {
                forgotten(Err("отменено".into()));
            }
            return;
        }
        let Some(api) = self.api.clone() else {
            done(Err("нет входа".into()));
            return;
        };
        if let Some(target_id) = target {
            let now = self.transfer_snapshot();
            if self.ynison.session.is_some() {
                self.remember_place();
                self.ynison.seek_due = None;
                self.ynison.published = Some(Instant::now());
            }
            self.ynison.transfer.busy = true;
            let (tx, auth_gen) = (self.tx.clone(), self.auth_gen);
            std::thread::spawn(move || {
                let res = crate::api::ynison::transfer(api.token(), &crate::api::ynison::device_id(), &target_id, now);
                let _ = tx.send(Msg::Transferred { auth_gen, accepted: res.is_ok() });
                done(res);
            });
            return;
        }
        if !self.paused && self.ynison.session.is_some() {
            done(Ok(()));
            return;
        }
        let (tx, auth_gen, request) = (self.tx.clone(), self.auth_gen, self.ynison.remote_request);
        std::thread::spawn(move || {
            let ctl = crate::api::ynison::controller_id(&crate::api::ynison::device_id());
            let res = crate::api::ynison::playing(api.token(), &ctl).and_then(|p| resolve_playing(&api, p));
            let _ = tx.send(Msg::Claimed { auth_gen, request, res, done });
        });
    }

    /// Сервер ответил на перевод: музыка уже там, а если за это время выбрали другое, черёд за ним.
    pub(super) fn transferred(&mut self, accepted: bool) {
        self.ynison.transfer.busy = false;
        if accepted {
            self.lose_ynison();
        }
        if let Some((target, done)) = self.ynison.transfer.next.take() {
            self.transfer_device(target, done);
        }
    }

    pub(super) fn tick_ynison(&mut self) {
        self.poll_ynison();
        let now = Instant::now();
        if !self.paused {
            self.ynison.paused_since = None;
        } else if self.ynison.session.is_some() && now.duration_since(*self.ynison.paused_since.get_or_insert(now)) > IDLE_SESSION {
            self.ynison.reset();
        }
        let due = self.ynison.published.is_some_and(|at| at.elapsed() >= YNISON_EVERY);
        if self.ynison.seek_due.is_some_and(|at| now >= at) || (self.loaded && !self.paused && due) {
            self.publish_status();
        }
        if self.ynison.volume_due.is_some_and(|at| now >= at) {
            self.ynison.volume_due = None;
            if let Some(session) = &self.ynison.session {
                session.send(Update::Volume(self.ynison.system_volume.unwrap_or(self.volume)));
            }
        }
    }

    pub(super) fn poll_ynison(&mut self) {
        while let Some(event) = self.ynison.session.as_mut().and_then(Session::poll) {
            match event {
                Event::Lost => self.lose_ynison(),
                // Соединение закрылось на паузе само. Успели нажать «Играть»: открываем новое.
                Event::Idle => {
                    self.ynison.session = None;
                    self.publish_start();
                }
                Event::AuthFailed(e) => self.fail_auth(e),
                // Громкостью телефона заправляет система: усиление трека трогать нельзя, вернуть его было бы нечем.
                Event::Volume(_) if self.ynison.system_volume.is_some() => {}
                Event::Resync if self.paused => {}
                Event::Resync => self.publish_status(),
                Event::Volume(volume) => {
                    self.ynison.volume_due = None;
                    self.volume = volume;
                    self.apply_volume();
                }
                Event::Player(p, change) => self.remote_player(p, change),
            }
            self.sync();
            (self.notify)();
        }
    }

    fn remote_player(&mut self, mut p: Playing, change: Change) {
        self.ynison.remote_request += 1;
        self.ynison.seek_due = None;
        self.ynison.published = Some(Instant::now());
        let same = self.q.current.as_ref().is_some_and(|t| Some(t.id.as_str()) == p.track_id());
        // Изменение повтора приходит как полная очередь с прежним статусом.
        // В этом случае не перезагружаем аудио и не перематываем его назад.
        let queue_changed = change != Change::Status;
        let now = (queue_changed && !self.ynison.remote_pending).then(|| self.ynison_now()).flatten();
        let same_queue = now.as_ref().is_some_and(|now| now.same_queue(&p));
        if same_queue {
            self.q.set_repeat(p.repeat);
            if change == Change::Queue {
                return;
            }
        } else if change == Change::Queue && same && self.loaded {
            if let Some(now) = now {
                keep_local_status(&now, &mut p);
            }
        }
        if (queue_changed && !same_queue) || !same || self.ynison.remote_pending {
            let Some(api) = self.api.clone() else { return };
            self.ynison.remote_pending = true;
            if !self.paused {
                self.pause();
            }
            let (tx, request, paused) = (self.tx.clone(), self.ynison.remote_request, p.paused);
            std::thread::spawn(move || {
                let res = resolve_playing(&api, p);
                let _ = tx.send(Msg::Remote { request, paused, res });
            });
            return;
        }
        if let Some((_, changed)) = &mut self.ynison.remote_load {
            *changed = false;
        }
        if p.paused && !self.paused {
            self.pause();
        }
        let position = p.progress_ms as f32 / 1000.0;
        if !self.loaded {
            self.resume_at = p.track_id().map(|id| (id.to_owned(), position));
        } else if (position - self.pos()).abs() > 0.25 {
            self.seek_to(position);
        }
        if !p.paused && self.paused {
            self.play();
        }
    }
}

/// При смене очереди прежний статус может отставать на минуту. Различаем повторы одного трека.
fn keep_local_status(now: &Now, p: &mut Playing) {
    let Some(id) = p.track_id() else { return };
    let local = now.tracks[..now.index].iter().filter(|t| t.id == id).count();
    let remote = p.track_ids[..p.index].iter().filter(|t| t.as_str() == id).count();
    if now.entity_type == p.entity_type && now.entity_id == p.entity_id && local == remote {
        p.progress_ms = now.playback.progress_ms;
        p.paused = now.playback.paused;
    }
}
