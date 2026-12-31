//! Загрузка треков: скачивание, префетч следующего и запуск загруженного.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use crate::api::{adaptive, Api, Res, StreamUrl, Track};
use crate::audio::decode::Decoded;
use crate::audio::stream::{Buf, Interrupt};
use crate::config::log;
use crate::player::{Audio, Msg, PrefetchKey, Repeat};

use super::output::NO_OUTPUT;
use super::Engine;

#[derive(Default)]
struct CancelState {
    cancelled: bool,
    buf: Option<Weak<Buf>>,
    interrupt: Option<Interrupt>,
}

/// Отмена фонового открытия трека: будит `Buf::download` и прерывает чтение в `Decoded::of_reader`.
#[derive(Clone, Default)]
pub(super) struct Cancel(Arc<Mutex<CancelState>>);

impl Cancel {
    pub(super) fn cancel(&self) {
        let (buf, interrupt) = {
            let mut st = self.0.lock().unwrap();
            st.cancelled = true;
            (st.buf.take().and_then(|b| b.upgrade()), st.interrupt.take())
        };
        if let Some(buf) = buf {
            buf.abandon();
        }
        if let Some(interrupt) = interrupt {
            interrupt.close();
        }
    }

    fn is_cancelled(&self) -> bool {
        self.0.lock().unwrap().cancelled
    }

    fn attach(&self, buf: &Arc<Buf>, interrupt: Interrupt) -> bool {
        let mut st = self.0.lock().unwrap();
        if st.cancelled {
            drop(st);
            buf.abandon();
            interrupt.close();
            return false;
        }
        st.buf = Some(Arc::downgrade(buf));
        st.interrupt = Some(interrupt);
        true
    }
}

/// Загрузка текущего трека: что скачать и для какого поколения.
struct Load {
    gen: u64,
    api: Api,
    track: Track,
    quality: u8,
    cancel: Cancel,
}

#[derive(Default)]
struct Slots {
    running: usize,
    /// Новая просьба вытесняет прежнюю: пролистанный трек никто не ждёт.
    waiting: Option<Load>,
}

/// Потоки загрузки текущего трека. Запрос ссылки не прервать, и без предела каждое «Дальше» на
/// медленной сети оставляло бы за собой поток с соединением.
#[derive(Clone, Default)]
pub(super) struct Loaders(Arc<Mutex<Slots>>);

impl Loaders {
    fn start(&self, load: Load, tx: &Sender<Msg>) {
        {
            let mut slots = self.0.lock().unwrap();
            slots.waiting = Some(load);
            if slots.running >= LOADERS {
                return;
            }
            slots.running += 1;
        }
        let (loaders, tx) = (self.clone(), tx.clone());
        thread::spawn(move || {
            while let Some(Load { gen, api, track, quality, cancel }) = loaders.next() {
                let res = load_track(&api, &track, quality, &cancel);
                let _ = tx.send(Msg::Audio { gen, res });
            }
        });
    }

    /// Следующая загрузка для освободившегося потока; `None`: поток уходит, и место уже свободно.
    fn next(&self) -> Option<Load> {
        let mut slots = self.0.lock().unwrap();
        let load = slots.waiting.take().filter(|load| !load.cancel.is_cancelled());
        if load.is_none() {
            slots.running -= 1;
        }
        load
    }

    #[cfg(test)]
    pub(super) fn state(&self) -> (usize, Option<u64>) {
        let slots = self.0.lock().unwrap();
        (slots.running, slots.waiting.as_ref().map(|load| load.gen))
    }
}

/// Сколько загрузок текущего трека идёт разом. Вторая не даёт новому треку ждать, пока ответят на
/// запрос отменённого.
const LOADERS: usize = 2;
/// Как часто проверять, не стала ли сеть лимитной.
const METERED_EVERY: Duration = Duration::from_secs(5);
/// Треки, сменившиеся быстрее, пролистывают, а не слушают.
const LEAFING: Duration = Duration::from_millis(250);
/// С этого начинаются ошибки соединения в `Api` и в [`Buf`].
pub(super) const NETWORK: &str = "сеть:";
/// Сколько раз пробовать снова: вместе с паузами около десяти минут.
const NETWORK_TRIES: u32 = 24;
/// То же, когда сеть есть, а сервер отказывает: около минуты. Дальше виноват уже сам трек.
const SERVER_TRIES: u32 = 5;
/// Ошибку моложе этого экран мог ещё не показать.
const ERROR_FRESH: Duration = Duration::from_secs(5);

/// Пауза перед новой попыткой загрузить текущий трек: 2 с, 4 с и так до тридцати.
fn network_pause(tries: u32) -> Duration {
    Duration::from_secs((2 << tries.min(4)).min(30))
}

/// FLAC взяли по быстрой сети, а качать остаток пришлось бы по медленной или лимитной.
pub(super) fn too_heavy(key: &PrefetchKey, (buf, _, format): &Audio) -> bool {
    format == "FLAC" && buf.is_held() && adaptive::resolve(key.quality) != adaptive::LOSSLESS
}

/// Пауза перед новой попыткой взять следующий трек: 5 с, 10 с и так до двух минут.
pub(super) fn prefetch_pause(tries: u32) -> Duration {
    Duration::from_secs((5 << tries.min(5)).min(120))
}

pub(super) fn load_track(api: &Api, t: &Track, quality: u8, cancel: &Cancel) -> Res<Audio> {
    if cancel.is_cancelled() {
        return Err("отменено".into());
    }
    let link = api.stream_url(&t.id, quality, &|| cancel.is_cancelled())?;
    if !link.expects_flac() {
        return open_track(api, t, link, cancel);
    }
    open_track(api, t, link, cancel).or_else(|e| {
        if cancel.is_cancelled() {
            return Err(e);
        }
        log(format!("трек {}: FLAC не открылся ({e}), играет mp3", t.id));
        open_track(api, t, api.mp3_url(&t.id, quality, &|| cancel.is_cancelled())?, cancel)
    })
}

fn open_track(api: &Api, t: &Track, link: StreamUrl, cancel: &Cancel) -> Res<Audio> {
    if cancel.is_cancelled() {
        return Err("отменено".into());
    }
    let expect_flac = link.expects_flac();
    let (first, format) = (api.open_from(&link.url, 0)?, link.format.clone());
    let (again, id) = (api.clone(), t.id.clone());
    let buf = Buf::download(first, move |from| again.open_from(&again.stream_again(&id, &link)?, from))?;
    let reader = buf.reader();
    if !cancel.attach(&buf, reader.interrupt()) {
        return Err("отменено".into());
    }
    let dec = Decoded::of_reader(reader, &buf, expect_flac).map_err(|e| format!("не удалось декодировать: {e}"))?;
    if cancel.is_cancelled() {
        buf.abandon();
        return Err("отменено".into());
    }
    Ok((buf, dec, format))
}

impl Engine {
    pub(super) fn cancel_load(&mut self) {
        if let Some(cancel) = self.load_cancel.take() {
            cancel.cancel();
        }
    }

    pub(super) fn start_current(&mut self) {
        self.gen += 1;
        self.cancel_load();
        self.loaded = false;
        self.load_retry.reset();
        self.ynison.seek_due = None;
        self.wave.listen = None;
        self.current_buf = None;
        let Some(t) = self.q.current.clone() else { return };
        self.wave.begin_listen(&self.q.source, &self.uid, &t, false, false);
        self.feedback("trackStarted", Some(&t), None);
        {
            let mut s = self.sh();
            s.track_generation = self.gen;
            s.disliked = self.dislikes.lock().unwrap().contains(&t.id);
            s.track = Some(t.clone());
            s.position = 0.0;
            s.duration = t.duration_ms as f32 / 1000.0;
            s.loading = true;
        }
        if let Some((_, audio)) = self.kept.take().filter(|(key, _)| key.matches(&t.id)) {
            self.play_loaded(audio);
            return;
        }
        if self.prefetch.as_ref().is_some_and(|(key, audio)| key.matches(&t.id) && !too_heavy(key, audio)) {
            let (_, b) = self.prefetch.take().unwrap();
            self.play_loaded(b);
            return;
        }
        if self.prefetching.as_ref().is_some_and(|key| key.matches(&t.id)) {
            return;
        }
        self.drop_prefetch();
        // «Дальше» жмут несколько раз подряд: качать каждый пролистанный трек незачем.
        let hurried = self.started_at.replace(Instant::now()).is_some_and(|at| at.elapsed() < LEAFING);
        if hurried {
            self.load_retry.delay(LEAFING);
        } else {
            self.start_download();
        }
    }

    pub(super) fn start_download(&mut self) {
        let (Some(api), Some(t)) = (self.api.clone(), self.q.current.clone()) else { return };
        self.cancel_load();
        let cancel = Cancel::default();
        self.load_cancel = Some(cancel.clone());
        let quality = adaptive::resolve(crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed));
        self.loaders.start(Load { gen: self.gen, api, track: t, quality, cancel }, &self.tx);
    }

    /// Забыть заранее взятый трек вместе с начатой загрузкой: очереди больше нет.
    pub(super) fn drop_prefetch(&mut self) {
        self.abandon_prefetch();
        if let Some(cancel) = self.prefetch_cancel.take() {
            cancel.cancel();
        }
        self.prefetching = None;
        self.prefetch_request = self.prefetch_request.wrapping_add(1);
        self.prefetch_failed = None;
    }

    /// Начало трека, который уже не включат: его загрузка держала бы соединение ещё полминуты.
    fn abandon_prefetch(&mut self) {
        if let Some((_, (buf, ..))) = self.prefetch.take() {
            buf.abandon();
        }
    }

    /// Очередь изменилась. Загрузку, которую уже ждёт текущий трек, не трогаем.
    pub(super) fn clear_prefetch(&mut self) {
        // Качество могли сменить, пока она едет: новую начнёт её приход, а без него ждать некого.
        let awaited = !self.loaded
            && self.q.current.as_ref().zip(self.prefetching.as_ref()).is_some_and(|(t, key)| key.id == t.id);
        if awaited {
            self.abandon_prefetch();
        } else {
            self.drop_prefetch();
        }
    }


    pub(super) fn prefetch_next(&mut self) {
        if self.paused || self.ynison.remote_pending || self.q.repeat == Repeat::One {
            return;
        }
        // Текущему треку сети не хватает: следующий отнимал бы её.
        if self.starving || self.seek_wait.is_some() {
            return;
        }
        let near_end = self.near_end();
        // Начало следующего трека едет, как только докачан текущий: у них общий канал.
        if !near_end && !self.current_buf.as_ref().is_some_and(|buf| buf.done()) {
            return;
        }
        let Some(next) = self.q.queue.front() else { return };
        if self.prefetching.as_ref().is_some_and(|key| key.matches(&next.id)) {
            return;
        }
        if let Some((key, audio)) = self.prefetch.as_ref().filter(|(key, _)| key.matches(&next.id)) {
            if !near_end || !audio.0.is_held() {
                return;
            }
            if !too_heavy(key, audio) {
                audio.0.release();
                return;
            }
        }
        let Some(api) = self.api.clone() else { return };
        let key = PrefetchKey::current(&next.id);
        if self.prefetch_failed.as_ref().is_some_and(|(failed, at, _)| *failed == key && Instant::now() < *at) {
            return;
        }
        let next = next.clone();
        self.abandon_prefetch();
        if let Some(cancel) = self.prefetch_cancel.take() {
            cancel.cancel();
        }
        let level = adaptive::resolve(key.quality);
        self.prefetch_request = self.prefetch_request.wrapping_add(1);
        let request = self.prefetch_request;
        self.prefetching = Some(key.clone());
        let cancel = Cancel::default();
        self.prefetch_cancel = Some(cancel.clone());
        let tx = self.tx.clone();
        thread::spawn(move || {
            let res = load_track(&api, &next, level, &cancel).inspect(|(buf, ..)| buf.hold());
            let _ = tx.send(Msg::Prefetch { request, key, res });
        });
    }

    pub(super) fn is_downloading(&self) -> bool {
        let busy = |buf: &Buf| !buf.done() && !buf.is_held();
        self.prefetching.is_some()
            || self.q.current.is_some() && !self.loaded && self.load_retry.due().is_none()
            || self.current_buf.as_ref().is_some_and(|buf| busy(buf))
            || self.prefetch.as_ref().is_some_and(|(_, (buf, ..))| busy(buf))
    }

    /// Скоро понадобится следующий трек целиком.
    fn near_end(&self) -> bool {
        let s = self.sh();
        s.duration > 0.0 && s.duration - s.position <= 45.0
    }

    pub(super) fn play_loaded(&mut self, (buf, src, format): Audio) {
        buf.release();
        let Some(t) = self.q.current.clone() else { return };
        self.errors_in_row = 0;
        let paused = self.paused;
        let resume = self.resume_at.take().filter(|(id, _)| *id == t.id).map(|(_, pos)| pos).or_else(|| self.progress_of(&t));
        if !paused || self.audio.is_some() {
            if !self.ensure_audio() {
                // Трек уже скачан: оставляем его на паузе, чтобы Play открыл выход заново,
                // когда тот появится, и качать трек второй раз не пришлось.
                self.current_buf = Some(buf);
                self.loaded = true;
                self.held_pos = Some(resume.unwrap_or(0.0));
                self.paused = true;
                self.sh().format = format;
                self.sh().loading = false;
                self.error(crate::lang::tr(NO_OUTPUT));
                self.publish_status();
                return;
            }
            let fade_in = std::mem::take(&mut self.fade_in);
            let src = self.source(src, fade_in);
            if let Some(deck) = self.free_deck() {
                deck.load(src);
                if !paused {
                    deck.play();
                }
            }
            self.held_pos = None;
        } else {
            self.fade_in = std::time::Duration::ZERO;
            self.held_pos = Some(0.0);
        }
        self.current_buf = Some(buf);
        self.sh().format = format;
        self.loaded = true;
        self.load_retry.reset();
        self.sh().loading = false;
        self.forget_error(ERROR_FRESH);
        if let Some(l) = self.wave.listen.as_mut().filter(|_| !paused) {
            l.go();
        }
        self.wave.remember_wave(&self.q.source, &self.uid, &t, &self.bg);
        self.progress_at = Instant::now();
        if let Some(pos) = resume.filter(|&pos| pos > 0.0) {
            self.seek_to(pos);
        }
        let saved = match self.ynison.remote_load.take() {
            Some((gen, changed)) if gen == self.gen && self.ynison.session.is_some() => {
                if changed {
                    self.publish_status();
                    true
                } else {
                    false
                }
            }
            _ => self.publish_start(),
        };
        if !saved {
            self.remember_place();
        }
        self.prefetch_next();
    }

    /// Сеть или сервер сейчас не отвечают: трек остаётся текущим и загрузится, когда они вернутся.
    /// `false`: ждём уже слишком долго.
    fn wait_for_network(&mut self, e: &str) -> bool {
        let is_offline = e.contains(NETWORK);
        let tries = if is_offline { NETWORK_TRIES } else { SERVER_TRIES };
        if self.load_retry.tries() >= tries || self.q.current.is_none() {
            return false;
        }
        if self.load_retry.tries() == 0 {
            if is_offline {
                self.error(tr!("Нет сети. Музыка продолжится, когда она появится"));
            } else {
                self.error(tr!("Трек ждёт: {why}", why = crate::api::for_screen(e)));
            }
        }
        self.stop_audio();
        // Ждать можно и десять минут: открытый выход всё это время будил бы процессор.
        self.release_output();
        self.load_retry.schedule(network_pause);
        self.sh().loading = true;
        true
    }

    /// FLAC, начатый по Wi-Fi, по лимитной сети не докачиваем: дальше с того же места играет MP3.
    pub(super) fn spare_metered(&mut self) {
        if self.metered_check.elapsed() < METERED_EVERY {
            return;
        }
        self.metered_check = Instant::now();
        let auto = crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed) == adaptive::AUTO;
        let heavy = auto && self.loaded && !self.paused && self.sh().format == "FLAC";
        let unfinished = self.current_buf.as_ref().is_some_and(|buf| !buf.done());
        if !heavy || !unfinished || !adaptive::is_metered() {
            return;
        }
        log("сеть стала лимитной: трек продолжается в MP3");
        self.hold_position();
        self.stop_audio();
        // Пока на файл есть ссылка, он продолжает качаться.
        self.current_buf = None;
        self.reload_current();
    }

    /// Загрузить текущий трек заново: ответы на прежние запросы больше не подойдут.
    pub(super) fn reload_current(&mut self) {
        self.load_retry.reset();
        self.gen += 1;
        {
            let mut s = self.sh();
            s.track_generation = self.gen;
            s.loading = true;
        }
        self.start_download();
    }

    /// Повтор после обрыва на паузе не нужен: трек никто не ждёт.
    pub(super) fn load_waits_for_play(&self) -> bool {
        self.paused && self.load_retry.tries() > 0
    }

    /// Пора ли пробовать ещё раз.
    pub(super) fn retry_load(&mut self) {
        if !self.loaded && !self.load_waits_for_play() && self.load_retry.take_due() {
            self.start_download();
        }
    }

    pub(super) fn on_load_error(&mut self, e: String) {
        if crate::api::is_auth_error(&e) {
            self.wave.listen = None;
            self.fail_auth(e);
            return;
        }
        let is_offline = e.contains(NETWORK);
        if (is_offline || crate::api::is_temporary(&e)) && self.wait_for_network(&e) {
            log(format!("трек ждёт сеть: {e}"));
            return;
        }
        if is_offline {
            self.error(tr!("Сети всё нет. Музыка на паузе"));
            self.give_up();
            return;
        }
        self.errors_in_row += 1;
        let name = self.q.current.as_ref().map(|t| t.title.clone()).unwrap_or_default();
        self.error(tr!("«{name}» не загрузился: {why}", name, why = crate::api::for_screen(&e)));
        self.wave.listen = None;
        if self.errors_in_row < 5 {
            self.q.current = None;
            self.resume_at = None;
            self.stop_audio();
            self.play_from_queue();
        } else {
            self.give_up();
        }
    }

    /// Дальше пробовать бессмысленно: пауза, а «Играть» начнёт этот же трек заново.
    fn give_up(&mut self) {
        if self.wave.listen.as_ref().is_some_and(|l| l.played() > 0.0) {
            self.end_current(None, true, "skip");
        }
        self.errors_in_row = 0;
        self.load_retry.reset();
        self.publish_end(false);
        self.stop_audio();
        self.release_output();
        self.paused = true;
        self.sh().loading = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn cancelling_stalled_open_returns_promptly() {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let hold = thread::spawn(move || {
            let (mut sock, _) = server.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 256];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n").unwrap();
            sock.flush().unwrap();
            thread::sleep(Duration::from_secs(2));
        });
        let api = Api::local_server(format!("http://{addr}"));
        let first = api.open_from(&format!("http://{addr}/stalled.mp3"), 0).unwrap();
        let buf = Buf::download(first, |_| Err("сеть: нет ответа".into())).unwrap();
        let reader = buf.reader();
        let cancel = Cancel::default();
        assert!(cancel.attach(&buf, reader.interrupt()));
        let cancel_bg = cancel.clone();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            cancel_bg.cancel();
        });
        let started = Instant::now();
        let res = Decoded::of_reader(reader, &buf, false);
        assert!(res.is_err());
        assert!(started.elapsed() < Duration::from_millis(500), "stalled open took {:?}", started.elapsed());
        assert!(buf.is_abandoned());
        trigger.join().unwrap();
        drop(hold);
    }
}
