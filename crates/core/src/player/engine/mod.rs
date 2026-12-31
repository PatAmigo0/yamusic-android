//! Движок плеера: главный цикл, команды и сообщения; выход, реакции, очередь и загрузка — в подмодулях.

mod flow;
mod loading;
mod output;
mod progress;
mod reactions;
mod resume;
mod ynison;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};


use crate::api::ynison::Update;
use crate::api::{Api, Track};
use crate::audio::deck::Deck;
use crate::audio::decode::Decoded;
use crate::audio::eq::EqParams;
use crate::audio::ahead::Gap;
use crate::audio::fade::FadeOut;
use crate::audio::output::Output;
use crate::audio::stream::{Buf, SEEK_MARGIN};
use crate::config::log;

use super::queue::QueueState;
use super::retry::Retry;
use super::wave_session::{fetch_resume, Feedback, WaveTracker};
use super::{Audio, Cmd, Job, Likes, Loudness, Msg, Notify, PrefetchKey, Reaction, Repeat, Shared, Source, Status};

use reactions::ReactionWrite;
use ynison::Ynison;

/// Пауза перед повтором входа после сетевой ошибки: 2, 5, 10, 20, 30 с, дальше раз в минуту.
fn account_pause(tries: u32) -> Duration {
    const STEPS: [u64; 5] = [2, 5, 10, 20, 30];
    Duration::from_secs(STEPS.get(tries as usize).copied().unwrap_or(60))
}

/// Пауза перед новым запросом треков волны: 5 с, 10 с и так до пяти минут, а пока их ждут, до тридцати секунд.
pub(super) fn batch_pause(tries: u32, awaited: bool) -> Duration {
    Duration::from_secs((5 << tries.min(6)).min(if awaited { 30 } else { 300 }))
}

/// После стольких отказов сервера сессию волны считаем пропавшей.
const SESSION_TRIES: u32 = 3;
/// Шаг проверок, пока звучит трек.
const STEP: Duration = Duration::from_millis(200);
/// Шаг проверок на паузе: всё срочное приходит командой или имеет свой срок.
const IDLE_STEP: Duration = Duration::from_secs(30);

/// Перемотка на `sec`, которой не хватает скачанного.
#[derive(Clone, Copy)]
struct SeekWait {
    sec: f32,
    /// Откуда мотали: сюда вернёмся, если не выйдет совсем.
    from: f32,
    /// Раньше, чем придёт столько байтов, пробовать снова незачем.
    enough: u64,
}

enum End {
    Finished,
    Skip,
    Dislike,
    /// Волну запустили заново: пропуск, но очередь уже свежая.
    Restart,
}

pub(super) struct Engine {
    tx: Sender<Msg>,
    bg: Sender<Job>,
    shared: Arc<Mutex<Shared>>,
    likes: Likes,
    // Запоминаем реакции на время полёта и пока идут запросы, начатые до подтверждения.
    reaction_writes: HashMap<String, ReactionWrite>,
    reaction_seq: u64,
    reaction_epoch: u64,
    likes_read_epoch: Option<u64>,
    dislikes_read_epoch: Option<u64>,
    batch_read_epoch: Option<u64>,
    pub(super) dislikes: Likes,
    notify: Notify,
    eq: Arc<EqParams>,
    audio: Option<(Output, Deck)>,
    fade_out: Arc<FadeOut>,
    /// Тишина, вставленная в играющий трек из-за нехватки данных.
    gap: Arc<Gap>,
    fading: Option<Deck>,
    crossfade: Duration,
    fade_in: Duration,
    #[cfg(windows)]
    out_name: Option<String>,
    #[cfg(windows)]
    out_checked: Instant,
    broke_at: Option<Instant>,
    held_pos: Option<f32>,
    stall: (f32, Instant),
    api: Option<Api>,
    uid: String,
    q: QueueState,
    wave: WaveTracker,
    current_buf: Option<Arc<Buf>>,
    resume_at: Option<(String, f32)>,
    /// Трек с прошлого раза показан с диска, и его ещё не трогали.
    restored: bool,
    /// Его звук, если он был скачан целиком.
    kept: Option<(PrefetchKey, Audio)>,
    /// Перемотка в место, которое ещё не скачано: выполнится, когда докачается.
    seek_wait: Option<SeekWait>,
    /// Трек молчит, потому что сеть не успевает.
    starving: bool,
    /// Места в выпусках, записанные за этот запуск: свежее, чем `streamProgress` в треках.
    progress: HashMap<String, f32>,
    progress_at: Instant,
    ynison: Ynison,
    account_retry: Retry,
    auth_gen: u64,
    gen: u64,
    loaded: bool,
    paused: bool,
    volume: f32,
    loudness: Loudness,
    prefetch: Option<(PrefetchKey, Audio)>,
    prefetching: Option<PrefetchKey>,
    prefetch_request: u64,
    load_cancel: Option<loading::Cancel>,
    loaders: loading::Loaders,
    prefetch_cancel: Option<loading::Cancel>,
    /// Следующий трек не загрузился: когда пробовать снова и какая это попытка.
    prefetch_failed: Option<(PrefetchKey, Instant, u32)>,
    errors_in_row: u32,
    /// Когда снова пробовать загрузить текущий трек и сколько раз сеть уже подвела.
    load_retry: Retry,
    started_at: Option<Instant>,
    metered_check: Instant,
    /// Что видела оболочка: играет ли музыка и качается ли что-нибудь.
    was_seen: (bool, bool),
    handled_seek: u64,
}

impl Engine {
    pub(super) fn new(tx: Sender<Msg>, shared: Arc<Mutex<Shared>>, likes: Likes, notify: Notify, eq: Arc<EqParams>) -> Self {
        // Фидбек и лайки — по порядку в отдельном потоке, чтобы не блокировать плеер.
        let (bg, bg_rx) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("bg".into())
            .spawn(move || {
                for job in bg_rx {
                    job();
                }
            })
            .expect("bg thread");
        Engine {
            tx,
            bg,
            shared,
            likes,
            reaction_writes: HashMap::new(),
            reaction_seq: 0,
            reaction_epoch: 0,
            likes_read_epoch: Some(0),
            dislikes_read_epoch: Some(0),
            batch_read_epoch: None,
            dislikes: Default::default(),
            notify,
            eq,
            audio: None,
            #[cfg(windows)]
            out_name: None,
            #[cfg(windows)]
            out_checked: Instant::now(),
            broke_at: None,
            held_pos: None,
            stall: (0.0, Instant::now()),
            api: None,
            uid: String::new(),
            q: QueueState::default(),
            wave: WaveTracker::default(),
            current_buf: None,
            resume_at: None,
            restored: false,
            kept: None,
            seek_wait: None,
            starving: false,
            progress: HashMap::new(),
            progress_at: Instant::now(),
            ynison: Ynison::default(),
            account_retry: Retry::default(),
            auth_gen: 0,
            gen: 0,
            loaded: false,
            paused: true,
            volume: 0.6,
            loudness: Loudness::Square,
            prefetch: None,
            prefetching: None,
            prefetch_request: 0,
            load_cancel: None,
            loaders: Default::default(),
            prefetch_cancel: None,
            prefetch_failed: None,
            errors_in_row: 0,
            load_retry: Retry::default(),
            started_at: None,
            metered_check: Instant::now(),
            was_seen: (false, false),
            handled_seek: 0,
            fade_out: Arc::default(),
            gap: Arc::default(),
            fading: None,
            crossfade: Duration::ZERO,
            fade_in: Duration::ZERO,
        }
    }

    pub(super) fn run(mut self, rx: Receiver<Msg>) {
        loop {
            match rx.recv_timeout(self.nap()) {
                Ok(msg) => {
                    let leave = matches!(msg, Msg::Cmd(Cmd::Leave(_)));
                    // Команда с другого устройства пришла раньше этой: иначе она отменила бы свежую.
                    self.poll_ynison();
                    self.handle(msg);
                    if leave {
                        break;
                    }
                    self.sync();
                    (self.notify)();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
        }
    }

    /// Сколько спать без команд.
    fn nap(&self) -> Duration {
        let active = cfg!(windows) || self.audio.is_some() || self.loaded && !self.paused;
        let load = self.load_retry.due().filter(|_| !self.load_waits_for_play());
        let now = Instant::now();
        [load, self.wave.retry.due(), self.account_retry.due(), self.ynison.seek_due, self.ynison.volume_due]
            .into_iter()
            .flatten()
            .map(|at| at.saturating_duration_since(now))
            .fold(if active { STEP } else { IDLE_STEP }, Duration::min)
    }

    pub(super) fn sh(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap()
    }

    pub(super) fn error(&self, e: impl Into<String>) {
        let e = e.into();
        log(format!("error: {e}"));
        self.sh().error = Some((e, Instant::now()));
        (self.notify)();
    }

    /// Музыка пошла: ошибки старше `age` к ней уже не относятся.
    pub(super) fn forget_error(&self, age: Duration) {
        self.sh().error.take_if(|(_, at)| at.elapsed() >= age);
    }

    pub(super) fn feedback(&mut self, kind: &'static str, track: Option<&Track>, played: Option<f64>) {
        self.wave.send_feedback(&self.q.source, self.api.clone(), &self.bg, Feedback { kind, track, played, defer: true });
    }

    /// Трек остановится на полуслове и продолжится с этого же места.
    pub(super) fn hold_position(&mut self) {
        self.resume_at = self.q.current.as_ref().map(|t| (t.id.clone(), self.pos()));
        if self.ynison.session.is_some() {
            self.ynison.last_playback = self.playback();
        }
    }

    pub(super) fn end_current(&mut self, fb: Option<&'static str>, defer: bool, reason: &'static str) {
        if self.loaded && self.ynison.session.is_some() {
            if let Some(mut p) = self.playback() {
                if reason == "finish" {
                    p.progress_ms = p.duration_ms;
                }
                self.ynison.last_playback = Some(p);
            }
        }
        self.save_progress(reason == "finish");
        let pos = self.pos();
        let sent = self.play_sent();
        self.wave.end_current(&self.q.source, self.api.clone(), &self.uid, &self.bg, pos, fb, defer, reason, sent);
    }

    fn play_sent(&self) -> impl FnOnce() + Send + 'static {
        let tx = self.tx.clone();
        move || {
            let _ = tx.send(Msg::PlaySent);
        }
    }

    pub(super) fn clear_queue(&mut self) {
        self.wave.clear_queue(self.api.clone(), &self.bg);
        self.batch_read_epoch = None;
        self.prune_reaction_writes();
        self.q.clear_queue();
        self.drop_prefetch();
    }

    /// Кто вошёл и где остановились. Спрашиваем вместе, но без аккаунта продолжать нечего.
    fn request_account(&self) {
        let Some(api) = self.api.clone() else { return };
        let (tx, auth_gen, gen) = (self.tx.clone(), self.auth_gen, self.gen);
        thread::spawn(move || {
            let resume = thread::spawn({
                let api = api.clone();
                move || fetch_resume(&api)
            });
            let account = api.account();
            let known = account.is_ok();
            let _ = tx.send(Msg::Account(auth_gen, account));
            if known {
                let resume = resume.join().unwrap_or_else(|_| Err("поток прервался".into()));
                let _ = tx.send(Msg::Resume { auth_gen, gen, res: resume });
            }
        });
    }

    fn reset(&mut self) {
        self.ynison.reset();
        self.paused = true;
        self.resume_at = None;
        self.restored = false;
        self.broke_at = None;
        self.errors_in_row = 0;
        self.progress.clear();
        self.stop_audio();
        self.release_output();
        self.gen += 1;
        self.cancel_load();
        self.wave.reset(self.api.clone(), &self.bg);
        self.batch_read_epoch = None;
        self.prune_reaction_writes();
        self.q.reset();
        self.drop_prefetch();
        self.current_buf = None;
        // Трек с прошлого раза принадлежит прежнему аккаунту.
        self.kept = None;
        let mut s = self.sh();
        s.track = None;
        s.resumed = false;
        s.stop_after_track = false;
        s.source = Source::Wave;
        s.loading = false;
        s.playing = false;
        s.paused = true;
        s.position = 0.0;
        s.duration = 0.0;
        s.format.clear();
        s.upcoming = Default::default();
        s.error = None;
    }

    pub(super) fn fail_auth(&mut self, e: String) {
        log(format!("auth: {e}"));
        self.account_retry.reset();
        self.wave.retry.reset();
        self.ynison.reset();
        if !self.paused {
            self.pause();
        }
        {
            let mut s = self.sh();
            s.loading = false;
            s.status = Status::Failed(e);
        }
        self.error(tr!("Вход больше не действует. Выйдите из аккаунта и войдите снова"));
    }

    pub(super) fn set_source(&mut self, src: Source) {
        self.wave.remember_source(&src, &self.uid, &self.bg);
        self.q.set_source(src.clone());
        self.sh().source = src;
    }

    /// Состояние движка → Shared для UI.
    pub(super) fn sync(&mut self) {
        // Перемотка ждёт сеть, но музыка включена: кнопка должна ставить на паузу.
        let playing = self.loaded && !self.paused && (self.seek_wait.is_some() || self.deck().is_some_and(|deck| !deck.is_paused()));
        let pos = self.awaited_pos();
        let downloading = self.is_downloading();
        let mut s = self.shared.lock().unwrap();
        s.playing = playing;
        s.can_seek = self.loaded;
        s.paused = self.paused;
        s.downloading = downloading;
        if s.seek_request == self.handled_seek || s.track.is_none() {
            s.position = pos;
        }
        s.volume = self.volume;
        s.repeat = self.q.repeat;
        s.shuffle = self.q.shuffle;
        if !self.q.is_upcoming(&s.upcoming) {
            s.upcoming = self.q.upcoming();
        }
    }

    fn tick(&mut self) {
        #[cfg(windows)]
        self.check_output();
        self.check_broken();
        self.check_stall();
        self.check_network();
        self.retry_load();
        self.spare_metered();
        self.tick_ynison();
        let playing = self.loaded && !self.paused;
        if playing && self.progress_at.elapsed() >= progress::PROGRESS_EVERY {
            self.save_progress(false);
        }
        if playing {
            let (pos, sent) = (self.pos(), self.play_sent());
            self.wave.report_partial(self.api.clone(), &self.uid, &self.bg, pos, sent);
        }
        if self.wave.retry.take_due() {
            self.fetch_batch();
        }
        if self.account_retry.take_due() {
            self.sh().status = Status::Connecting;
            self.request_account();
        }
        if self.fading.as_ref().is_some_and(Deck::is_empty) {
            self.fading = None;
        }
        if self.crossfade_due() {
            self.start_crossfade();
            self.sync();
            (self.notify)();
            return;
        }
        if self.loaded && !self.paused && self.deck().is_some_and(Deck::is_empty) {
            self.finish_track();
            self.sync();
            (self.notify)();
            return;
        }
        self.sync();
        if self.loaded {
            self.prefetch_next();
        }
        let seen = {
            let s = self.sh();
            (s.playing, s.downloading)
        };
        if seen != self.was_seen {
            // Трек докачан: после перезапуска он заиграет без сети.
            if self.was_seen.1 && !seen.1 {
                self.remember_place();
            }
            self.was_seen = seen;
            (self.notify)();
        }
    }

    pub(super) fn finish_track(&mut self) {
        if let Some(error) = self.current_buf.as_ref().and_then(|buf| buf.error()) {
            if error.contains(loading::NETWORK) {
                // Трек дождётся сети и продолжится с этого места.
                self.hold_position();
            }
            self.stop_audio();
            self.on_load_error(error);
            return;
        }
        self.errors_in_row = 0;
        // Таймер сна: следующий трек встанет на паузе, не прозвучав.
        let stop = std::mem::take(&mut self.sh().stop_after_track);
        self.paused |= stop;
        if self.q.repeat == Repeat::One && self.current_buf.is_some() {
            if let Some(l) = &mut self.wave.listen {
                l.repeated = true;
            }
            self.end_current(None, true, "finish");
            if stop {
                self.release_output();
                self.held_pos = Some(0.0);
            }
            if stop || self.replay() {
                self.publish_status();
                if let Some(t) = self.q.current.clone() {
                    self.wave.begin_listen(&self.q.source, &self.uid, &t, self.loaded && !self.paused, false);
                }
                return;
            }
        }
        if stop {
            self.release_output();
        }
        self.advance(End::Finished);
    }

    fn replay(&mut self) -> bool {
        let Some(buf) = self.current_buf.clone() else { return false };
        let Ok(src) = Decoded::of(&buf, false) else { return false };
        let src = self.source(src, Duration::ZERO);
        let Some(deck) = self.free_deck() else { return false };
        deck.load(src);
        deck.play();
        true
    }

    pub(super) fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Cmd(c) => self.cmd(c),
            Msg::Remote { request, .. } if request != self.ynison.remote_request || self.ynison.session.is_none() => {}
            Msg::Remote { paused, res, .. } => {
                self.ynison.remote_pending = false;
                let applied = res.ok().flatten().is_some_and(|r| self.apply_resume(r, paused));
                if !applied {
                    self.lose_ynison();
                }
            }
            Msg::Transferred { auth_gen, .. } if auth_gen != self.auth_gen => {}
            Msg::Transferred { accepted, .. } => self.transferred(accepted),
            // Пока ждали ответ, сменили аккаунт или включили что-то сами.
            Msg::Claimed { auth_gen, request, done, .. } if auth_gen != self.auth_gen || request != self.ynison.remote_request => {
                done(Err("отменено".into()));
            }
            // Прежнее соединение могло проспать, что музыку забрало другое устройство: берём её новым.
            Msg::Claimed { res, done, .. } => {
                match res {
                    Ok(Some(r)) => {
                        if !self.apply_resume(r, false) {
                            return done(Err("этот трек здесь не включить".into()));
                        }
                        self.ynison.reset();
                    }
                    _ => {
                        self.ynison.reset();
                        self.resume();
                    }
                }
                done(Ok(()));
            }
            Msg::Seek { seconds, track_generation, request } => {
                if self.gen == track_generation && self.sh().seek_request == request {
                    self.cmd(Cmd::Seek(seconds));
                }
                self.handled_seek = request;
            }
            Msg::Account(gen, _) if gen != self.auth_gen => {}
            Msg::Account(_, res) => match res {
                Ok(acc) => {
                    self.account_retry.reset();
                    if self.restored && self.uid != acc.uid {
                        self.reset();
                    }
                    self.uid = acc.uid.clone();
                    {
                        let mut s = self.sh();
                        s.status = Status::Ready;
                        s.uid = acc.uid.clone();
                        s.login = acc.login;
                        s.has_plus = acc.has_plus;
                        s.error = None;
                    }
                    if !self.restored {
                        self.feedback("radioStarted", None, None);
                    }
                    if let Some(api) = self.api.clone() {
                        let read_epoch = self.reaction_epoch;
                        let auth_gen = self.auth_gen;
                        self.likes_read_epoch = Some(read_epoch);
                        self.dislikes_read_epoch = Some(read_epoch);
                        let tx = self.tx.clone();
                        let uid = acc.uid;
                        thread::spawn(move || {
                            let ids = api.liked_ids(&uid);
                            let _ = tx.send(Msg::Likes { auth_gen, uid: uid.clone(), read_epoch, res: ids });
                            let ids = api.disliked_ids(&uid);
                            let _ = tx.send(Msg::Dislikes { auth_gen, uid, read_epoch, res: ids });
                        });
                    } else {
                        self.likes_read_epoch = None;
                        self.dislikes_read_epoch = None;
                        self.prune_reaction_writes();
                    }
                }
                // Без ответа о токене он ещё хорош: публичный Wi-Fi и сбой сервера проходят.
                Err(e) if !crate::api::is_auth_error(&e) && self.api.is_some() => {
                    log(format!("account: {e}"));
                    self.account_retry.schedule(account_pause);
                    self.sh().status = if self.account_retry.tries() == 1 { Status::Failed(e) } else { Status::Connecting };
                }
                Err(e) => {
                    log(format!("account: {e}"));
                    self.account_retry.reset();
                    self.api = None;
                    self.likes_read_epoch = None;
                    self.dislikes_read_epoch = None;
                    self.prune_reaction_writes();
                    self.sh().status = Status::Failed(e);
                }
            },
            Msg::PlaySent => self.sh().plays_sent += 1,
            Msg::Wake => {}
            Msg::Resume { auth_gen, .. } if auth_gen != self.auth_gen => {}
            Msg::Resume { res: Ok(Some(r)), .. } if self.restored => self.reconcile(r),
            Msg::Resume { gen, .. } if gen != self.gen => {}
            Msg::Resume { res, .. } => match res {
                // Пока спрашивали, могли выбрать другую волну: её не трогаем.
                Ok(Some(r)) if self.paused && self.q.current.is_none() && self.q.source == Source::Wave && !self.wave.fetching => {
                    self.apply_resume(r, true);
                }
                Ok(_) => self.fetch_batch(),
                Err(e) => {
                    log(format!("продолжение: {e}"));
                    self.fetch_batch();
                }
            },
            Msg::Likes { auth_gen, uid, .. } if auth_gen != self.auth_gen || uid != self.uid => {}
            Msg::Likes { read_epoch, res, .. } => {
                if self.likes_read_epoch == Some(read_epoch) {
                    self.likes_read_epoch = None;
                }
                match res {
                    Ok(ids) => self.merge_reactions(ids, Reaction::Like, read_epoch),
                    Err(e) => log(format!("likes: {e}")),
                }
                self.prune_reaction_writes();
            }
            Msg::Dislikes { auth_gen, uid, .. } if auth_gen != self.auth_gen || uid != self.uid => {}
            Msg::Dislikes { read_epoch, res, .. } => {
                if self.dislikes_read_epoch == Some(read_epoch) {
                    self.dislikes_read_epoch = None;
                }
                match res {
                    Ok(ids) => self.merge_reactions(ids, Reaction::Dislike, read_epoch),
                    Err(e) => log(format!("dislikes: {e}")),
                }
                self.prune_reaction_writes();
            }
            Msg::ReactionFinished { uid, id, seq, kind, remove, result } => {
                if uid == self.uid {
                    self.finish_reaction(&id, seq, kind, remove, result);
                }
            }
            Msg::Batch { res, replace, gen, read_epoch } => {
                if gen != self.wave.batch_gen {
                    return;
                }
                self.wave.fetching = false;
                if self.batch_read_epoch == Some(read_epoch) {
                    self.batch_read_epoch = None;
                }
                let sent = self.wave.in_flight.take();
                match res {
                    Ok(b) => self.on_batch(b, replace, read_epoch),
                    Err(e) if crate::api::is_auth_error(&e) => {
                        self.prune_reaction_writes();
                        self.wave.take_back(sent);
                        self.fail_auth(e);
                    }
                    Err(e) => {
                        self.prune_reaction_writes();
                        let (offline, first) = (e.contains(loading::NETWORK), self.wave.retry.tries() == 0);
                        log(format!("волна: {e}"));
                        if first && offline {
                            self.error(tr!("Нет сети. Волна продолжится, когда она появится"));
                        } else if first {
                            self.error(tr!("Не удалось получить треки волны: {why}", why = crate::api::for_screen(&e)));
                        }
                        self.wave.take_back(sent);
                        let awaited = !self.paused && self.q.queue.is_empty();
                        self.wave.retry.schedule(|tries| batch_pause(tries, awaited));
                        if !offline && self.wave.retry.tries() >= SESSION_TRIES {
                            self.wave.session.clear();
                        }
                    }
                }
            }
            Msg::Audio { gen, res } => {
                if gen == self.gen {
                    self.load_cancel = None;
                    match res {
                        Ok(b) => self.play_loaded(b),
                        Err(e) => self.on_load_error(e),
                    }
                } else if let Ok((buf, ..)) = res {
                    buf.abandon();
                }
            }
            Msg::Prefetch { request, key, res } => {
                // Загрузка, которая уже не нужна, спит и сама об этом не узнает.
                let refuse = |res: Result<Audio, String>| {
                    if let Ok((buf, ..)) = res {
                        buf.abandon();
                    }
                };
                if request != self.prefetch_request || self.prefetching.as_ref() != Some(&key) {
                    return refuse(res);
                }
                self.prefetching = None;
                self.prefetch_cancel = None;
                let id = &key.id;
                let waiting = !self.loaded && self.q.current.as_ref().is_some_and(|t| t.id == *id);
                if !key.matches(id) {
                    if waiting {
                        self.start_download();
                    }
                    return refuse(res);
                }
                match res {
                    Ok(b) if waiting => self.play_loaded(b),
                    Ok(b) => {
                        self.prefetch_failed = None;
                        self.prefetch = Some((key, b));
                    }
                    Err(e) => {
                        log(format!("prefetch {id}: {e}"));
                        let tries = self.prefetch_failed.take().filter(|(failed, ..)| *failed == key).map_or(0, |(.., n)| n + 1);
                        self.prefetch_failed = Some((key.clone(), Instant::now() + loading::prefetch_pause(tries), tries));
                        if waiting {
                            self.start_download();
                        }
                    }
                }
            }
        }
    }

    fn pause(&mut self) {
        self.save_progress(false);
        self.paused = true;
        if let Some(l) = &mut self.wave.listen {
            l.stop();
            l.pause = true;
        }
        self.release_output();
    }

    fn seek_to(&mut self, sec: f32) -> bool {
        if !self.loaded || !sec.is_finite() {
            return false;
        }
        // Самый конец в файле бывает раньше, чем в описании трека.
        let duration = self.sh().duration;
        let sec = if duration > 1.0 { sec.min(duration - 0.5) } else { sec }.max(0.0);
        if let Some(l) = &mut self.wave.listen {
            l.seek = true;
        }
        self.fading = None;
        if self.deck().is_some() {
            self.seek_or_wait(sec);
        } else if self.held_pos.is_some() {
            self.held_pos = Some(sec);
        } else {
            return false;
        }
        true
    }

    /// Скачано ли место на этой секунде.
    fn is_downloaded(&self, sec: f32) -> bool {
        let duration = self.sh().duration;
        duration <= 0.0 || self.current_buf.as_ref().is_none_or(|buf| buf.covers(sec / duration))
    }

    /// Перемотать сразу или замолчать, пока не докачается нужное место.
    pub(super) fn seek_or_wait(&mut self, sec: f32) {
        let from = self.seek_wait.map_or_else(|| self.pos(), |wait| wait.from);
        let (ready, paused) = (self.is_downloaded(sec), self.paused);
        let Some(deck) = self.deck() else { return };
        let mut enough = 0;
        if ready {
            match deck.seek(Duration::from_secs_f32(sec)) {
                Ok(()) => {
                    if !paused {
                        deck.play();
                    }
                    self.seek_wait = None;
                    return;
                }
                Err(e) => log(format!("перемотка на {sec:.1} с: {e:?}")),
            }
            // Битрейт гуляет, и места в файле ещё нет. Скачан весь файл, значит, его нет совсем.
            match &self.current_buf {
                // Загрузка сорвалась: трек дождётся сети и продолжится уже оттуда.
                Some(buf) if buf.error().is_some() => {
                    self.seek_wait = Some(SeekWait { sec, from, enough });
                    return self.finish_track();
                }
                Some(buf) if !buf.done() => enough = buf.have() + SEEK_MARGIN,
                _ => return self.undo_seek(from),
            }
        }
        if let Some(deck) = self.deck() {
            deck.pause();
        }
        self.seek_wait = Some(SeekWait { sec, from, enough });
    }

    /// После сорвавшейся перемотки источник стоит неизвестно где: открываем файл заново.
    fn undo_seek(&mut self, from: f32) {
        self.seek_wait = None;
        let reopened = self.replay();
        if reopened && from > 0.0 && self.deck().is_some_and(|deck| deck.seek(Duration::from_secs_f32(from)).is_err()) {
            self.replay();
        }
        if let Some(deck) = self.deck().filter(|_| self.paused) {
            deck.pause();
        }
    }

    /// Докачалось ли место перемотки, и не молчит ли трек из-за сети.
    fn check_network(&mut self) {
        // Докачать не вышло: место перемотки запомнится, и трек продолжится с него.
        if self.loaded && self.seek_wait.is_some() && self.current_buf.as_ref().is_some_and(|buf| buf.error().is_some()) {
            return self.finish_track();
        }
        if let Some(wait) = self.seek_wait.filter(|wait| self.loaded && self.is_downloaded(wait.sec)) {
            if self.current_buf.as_ref().is_none_or(|buf| buf.done() || buf.have() >= wait.enough) {
                self.seek_or_wait(wait.sec);
            }
        }
        let starving = self.loaded && !self.paused && (self.seek_wait.is_some() || self.gap.is_open());
        if starving == self.starving {
            return;
        }
        self.starving = starving;
        if self.loaded {
            self.sh().loading = starving;
        }
        // Тишина прослушиванием не считается.
        if let Some(l) = &mut self.wave.listen {
            if starving {
                l.stop();
            } else if self.loaded && !self.paused {
                l.go();
            }
        }
    }

    pub(super) fn cmd(&mut self, c: Cmd) {
        if matches!(c, Cmd::PlayList { .. } | Cmd::Next | Cmd::Prev | Cmd::Jump(_) | Cmd::Wave(_) | Cmd::TuneWave(_)
            | Cmd::Seek(_) | Cmd::Resume | Cmd::Pause | Cmd::PlayPause | Cmd::Shuffle(_) | Cmd::Enqueue { .. } | Cmd::Repeat(_)) {
            self.ynison.cancel_remote();
            // Слушатель взялся за музыку сам: сверять прошлое с сервером уже не нужно.
            self.restored = false;
        }
        match c {
            Cmd::Login(token) => {
                self.auth_gen = self.auth_gen.wrapping_add(1);
                self.ynison.transfer = Default::default();
                self.ynison.away = Default::default();
                self.account_retry.reset();
                self.reset();
                self.reaction_writes.clear();
                self.reaction_epoch = 0;
                self.likes_read_epoch = Some(0);
                self.dislikes_read_epoch = Some(0);
                self.batch_read_epoch = None;
                self.dislikes.lock().unwrap().clear();
                self.sh().disliked = false;
                self.likes.lock().unwrap().clear();
                self.likes_changed();
                let api = Api::new(&token);
                self.api = Some(api.clone());
                {
                    let mut s = self.sh();
                    s.status = Status::Connecting;
                    s.error = None;
                }
                self.restore_place();
                self.request_account();
            }
            Cmd::Logout => {
                self.forget_place();
                self.auth_gen = self.auth_gen.wrapping_add(1);
                self.ynison.transfer = Default::default();
                self.ynison.away = Default::default();
                self.account_retry.reset();
                self.reset();
                self.api = None;
                self.uid.clear();
                self.likes.lock().unwrap().clear();
                self.reaction_writes.clear();
                self.reaction_epoch = 0;
                self.likes_read_epoch = None;
                self.dislikes_read_epoch = None;
                self.batch_read_epoch = None;
                self.dislikes.lock().unwrap().clear();
                self.sh().disliked = false;
                self.likes_changed();
                let mut s = self.sh();
                s.status = Status::LoggedOut;
                s.login.clear();
                s.uid.clear();
                s.has_plus = false;
            }
            Cmd::Resume => self.resume(),
            Cmd::Online => {
                self.load_retry.hurry();
                self.wave.retry.hurry();
                self.account_retry.hurry();
                self.prefetch_failed = None;
                if let Some(session) = &self.ynison.session {
                    session.send(Update::Reconnect);
                }
                Buf::hurry_all();
            }
            Cmd::StopAfterTrack(on) => self.sh().stop_after_track = on,
            Cmd::Leave(done) => self.leave(done),
            Cmd::TransferDevice(target, done) => {
                self.restored = false;
                self.transfer_device(target, done);
            }
            Cmd::Pause if self.paused => {}
            Cmd::PlayPause if self.paused => self.resume(),
            Cmd::PlayPause | Cmd::Pause => {
                self.pause();
                self.publish_status();
            }
            Cmd::Next => {
                self.errors_in_row = 0;
                if self.q.current.is_some() {
                    self.advance(End::Skip);
                }
            }
            Cmd::Prev => self.prev(),
            Cmd::Seek(sec) => {
                if self.seek_to(sec) {
                    self.ynison.seek_due = Some(Instant::now() + Duration::from_millis(200));
                }
            }
            #[cfg(any(target_os = "android", test))]
            Cmd::SystemVolume(level, max) => {
                if max <= 0 {
                    return;
                }
                let v = level.clamp(0, max) as f32 / max as f32;
                if self.ynison.system_volume != Some(v) {
                    self.ynison.system_volume = Some(v);
                    self.ynison.volume_due = Some(Instant::now() + Duration::from_millis(250));
                }
            }
            Cmd::Volume(v) => {
                let v = v.clamp(0.0, 1.0);
                if v.is_finite() && v != self.volume {
                    self.volume = v;
                    self.apply_volume();
                    self.ynison.volume_due = Some(Instant::now() + Duration::from_millis(250));
                }
            }
            Cmd::Loudness(l) => {
                self.loudness = l;
                self.apply_volume();
            }
            Cmd::LikeTrack(t, saved) => self.toggle_like(t, saved),
            Cmd::Dislike(done) => {
                let Some(track) = self.q.current.clone() else { return };
                let remove = self.dislikes.lock().unwrap().contains(&track.id);
                self.write_reaction(&track, Reaction::Dislike, remove, done);
                // Без аккаунта отметка никуда не уйдёт, и пропускать трек рано.
                if !remove && self.api.is_some() && !self.uid.is_empty() {
                    self.ynison.cancel_remote();
                    self.advance(End::Dislike);
                }
            }
            Cmd::DislikeTrack(track, done) => {
                let remove = self.dislikes.lock().unwrap().contains(&track.id);
                self.write_reaction(&track, Reaction::Dislike, remove, done);
            }
            Cmd::Wave(src) => self.start_wave(src, true),
            Cmd::TuneWave(settings) => {
                self.start_wave(Source::Wave, false);
                self.wave.session.clear();
                self.wave.clone_pending = false;
                self.wave.restore_last = None;
                self.wave.wave_restored = true;
                self.wave.tune = Some(settings);
                self.fetch_batch_with(true);
            }
            Cmd::PlayList { source, tracks, start, after } => {
                if tracks.is_empty() {
                    return;
                }
                if !crate::api::allow_explicit() && tracks.iter().all(|t| t.explicit) {
                    self.error(tr!("Здесь только треки 18+. Их можно включить в меню профиля"));
                    return;
                }
                self.end_current(Some("skip"), true, "other_track");
                self.clear_queue();
                self.q.push_current_to_history();
                self.q.prepare_play_list(tracks, start, after);
                self.set_source(source);
                self.advance(End::Skip);
            }
            Cmd::Jump(i) => {
                if i >= self.q.queue.len() {
                    return;
                }
                self.end_current(Some("skip"), true, "other_track");
                if self.q.jump(i) {
                    self.resume_at = None;
                    self.stop_audio();
                    self.play_from_queue();
                    self.refresh_wave();
                    self.wave.flush_feedback(self.api.clone(), &self.bg);
                }
            }
            Cmd::Repeat(r) => {
                // В волне повтора списка нет, и просьба о нём ничего не меняет.
                let before = std::mem::replace(&mut self.q.repeat, Repeat::Off);
                self.q.set_repeat(r);
                if self.q.repeat != before {
                    self.publish_queue();
                    if r == Repeat::One {
                        self.clear_prefetch();
                    }
                }
            }
            Cmd::Enqueue { mut tracks, next } => {
                if !tracks.is_empty() && !crate::api::allow_explicit() {
                    tracks.retain(|t| !t.explicit);
                    if tracks.is_empty() {
                        self.error(tr!("Треки 18+ скрыты. Их можно включить в меню профиля"));
                    }
                }
                if tracks.is_empty() {
                    return;
                }
                self.q.enqueue(tracks, next);
                self.publish_queue();
                if next {
                    self.clear_prefetch();
                    if self.loaded {
                        self.prefetch_next();
                    }
                }
            }
            Cmd::AllowExplicit(allow) => self.set_allow_explicit(allow),
            Cmd::Crossfade(over) => self.crossfade = over,
            Cmd::Shuffle(on) => {
                if self.q.set_shuffle(on) {
                    self.publish_queue();
                    self.clear_prefetch();
                    if self.loaded {
                        self.prefetch_next();
                    }
                }
            }
        }
    }
}
