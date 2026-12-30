//! Один сокет на время локального воспроизведения. Движок только передаёт снимки и читает команды.

mod bell;
mod clock;
#[cfg(test)]
mod tests;

use std::io::ErrorKind;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::Message;

use crate::config::log;

use bell::{Bell, Sleeper};
pub(super) use clock::uptime;

use super::away::Away;
use super::{connect, device_id, num, parse, player_request, request, send_json, version, Now, Playback, Playing, Res, Socket, CONTROLLER};

type Wake = Arc<dyn Fn() + Send + Sync>;

pub(crate) enum Update {
    Queue(Now),
    Status(Playback),
    Volume(f32),
    Leave(Option<Playback>, Sender<()>),
    /// Сеть сменилась: прежнее соединение уже не ответит.
    Reconnect,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Change {
    Status,
    Queue,
    Both,
}

pub(crate) enum Event {
    Lost,
    AuthFailed(String),
    Player(Playing, Change),
    Volume(f32),
    /// На паузе и без очереди держать соединение незачем.
    Idle,
    /// После обрыва никто не играет: нужно свежее состояние, чтобы вернуть себе воспроизведение.
    Resync,
}

pub(crate) struct Session {
    tx: Sender<(u64, Update)>,
    rx: Receiver<Event>,
    /// Ответ плеера относится к последнему полученному изменению очереди или позиции.
    revision: u64,
    bell: Option<Bell>,
}

impl Session {
    pub fn channel() -> (Self, Receiver<(u64, Update)>, Sender<Event>) {
        let (tx, updates) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        (Self { tx, rx, revision: 0, bell: None }, updates, events)
    }

    /// `wake` зовётся из потока сессии, когда в [`Session::poll`] появилось событие.
    pub fn start(token: String, volume: f32, away: Away, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (mut session, updates, events) = Self::channel();
        let (bell, sleeper) = bell::pair().inspect_err(|e| log(format!("ynison: {e}"))).ok().unzip();
        session.bell = bell;
        let started = now_ms();
        std::thread::Builder::new()
            .name("ynison".into())
            .spawn(move || {
                let wake: Wake = Arc::new(wake);
                let mut worker = Worker::new(device_id(), events, updates, volume, started);
                worker.sleeper = sleeper;
                worker.away = away;
                worker.wake = wake.clone();
                worker.run(&token);
                // Конец потока тоже событие, но видно его, лишь когда закрыт канал.
                drop(worker);
                wake();
            })
            .expect("ynison thread");
        session
    }

    pub fn send(&self, update: Update) {
        let _ = self.tx.send((self.revision, update));
        if let Some(bell) = &self.bell {
            bell.ring();
        }
    }

    pub fn poll(&mut self) -> Option<Event> {
        let event = match self.rx.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Disconnected) => Event::Lost,
            Err(TryRecvError::Empty) => return None,
        };
        if matches!(event, Event::Player(..)) {
            self.revision += 1;
        }
        Some(event)
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

#[derive(Default)]
struct Pending {
    queue: Option<Now>,
    status: Option<Playback>,
    volume: Option<f32>,
    done: Option<Sender<()>>,
    reconnect: bool,
}

impl Pending {
    fn push(&mut self, update: Update) {
        match update {
            Update::Queue(now) => {
                self.status = Some(now.playback);
                self.queue = Some(now);
            }
            Update::Status(status) => {
                self.status = Some(status);
                // Очередь ещё не ушла, а после обрыва уйдёт и второй раз: пауза должна быть и в ней.
                if let Some(now) = &mut self.queue {
                    now.playback = status;
                }
            }
            Update::Volume(v) => self.volume = Some(v),
            Update::Reconnect => self.reconnect = true,
            Update::Leave(status, done) => {
                self.done = Some(done);
                self.status = status.or(self.status).map(|p| Playback { paused: true, ..p });
            }
        }
    }

    fn player_request(&self, id: &str, ts: u64, claim: bool) -> Option<Value> {
        let playback = self.status?;
        let mut msg = player_request(id, ts, self.queue.as_ref(), playback);
        if claim && !playback.paused {
            msg["activity_interception_type"] = json!("INTERCEPT_EAGER");
        }
        Some(msg)
    }
}

#[derive(Default)]
struct Versions {
    status: Value,
    queue: Value,
    volume: Value,
    server_time: u64,
}

fn foreign(version: &Value, id: &str) -> bool {
    version["device_id"].as_str().is_some_and(|v| !v.is_empty() && v != id)
}

/// Снимок перед переводом музыки прислал наш же плеер, под вторым именем.
fn from_own_controller(version: &Value, id: &str) -> bool {
    version["device_id"].as_str().and_then(|v| v.strip_suffix(CONTROLLER)) == Some(id)
}

/// Состояние записал кто-то другой: выполнить его как команду или уступить ему.
fn from_another(version: &Value, id: &str) -> bool {
    foreign(version, id) && !from_own_controller(version, id)
}

impl Versions {
    /// Версии сравниваем на равенство, порядок определяем по времени ответа.
    fn observe(&mut self, state: &Value, id: &str, initial: bool) -> Vec<Event> {
        let time = num(&state["timestamp_ms"]).unwrap_or_default();
        if time != 0 && time < self.server_time {
            return vec![];
        }
        self.server_time = time.max(self.server_time);
        let active = state["active_device_id_optional"].as_str().unwrap_or_default();
        let player = &state["player_state"];
        let status = &player["status"]["version"];
        let queue = &player["player_queue"]["version"];
        let change_status = from_another(status, id) && status != &self.status;
        let change_queue = from_another(queue, id) && queue != &self.queue;
        if !status.is_null() {
            self.status = status.clone();
        }
        if !queue.is_null() {
            self.queue = queue.clone();
        }
        let mut out = Vec::new();
        if !initial {
            if !active.is_empty() && active != id {
                return vec![Event::Lost];
            }
            if change_status || change_queue {
                let Some(p) = parse(state).filter(|_| active == id) else {
                    return vec![Event::Lost];
                };
                let change = match (change_queue, change_status) {
                    (true, true) => Change::Both,
                    (true, false) => Change::Queue,
                    _ => Change::Status,
                };
                out.push(Event::Player(p, change));
            }
        }
        if let Some(device) = state["devices"].as_array().and_then(|devices| devices.iter().find(|d| d["info"]["device_id"] == id)) {
            let info = &device["volume_info"];
            let v = &info["version"];
            if !initial && foreign(v, id) && self.volume != *v {
                if let Some(volume) = info["volume"].as_f64() {
                    out.push(Event::Volume(volume.clamp(0.0, 1.0) as f32));
                }
            }
            self.volume = v.clone();
        }
        out
    }
}

fn refusal(state: &Value) -> Res<()> {
    match state.get("error").filter(|e| !e.is_null()) {
        Some(e) => Err(format!("сервер отклонил состояние: {e}")),
        None => Ok(()),
    }
}

const AWAY_CHECK: Duration = Duration::from_secs(60);

/// При выходе сначала ждём Pong, затем подтверждение последней паузы.
enum Leave {
    Open,
    WaitPong(Instant),
    SendPause,
    WaitPause(Instant),
}

const CLAIM_TIMEOUT: Duration = Duration::from_secs(5);

/// Самое позднее время в состоянии сервера: наши отметки должны быть новее, даже если часы отстают.
pub(super) fn server_floor(state: &Value) -> u64 {
    let player = &state["player_state"];
    [&state["timestamp_ms"], &player["status"]["version"]["timestamp_ms"], &player["player_queue"]["version"]["timestamp_ms"]]
        .into_iter()
        .filter_map(num)
        .filter(|&t| t < u64::MAX)
        .max()
        .unwrap_or_default()
}

const PING_EVERY: Duration = Duration::from_secs(20);
/// Столько сервер может молчать, прежде чем соединение считается мёртвым.
const SILENCE: Duration = Duration::from_secs(60);

struct Worker {
    device: String,
    events: Sender<Event>,
    updates: Receiver<(u64, Update)>,
    volume: f32,
    pending: Pending,
    versions: Versions,
    revision: u64,
    sent: u64,
    /// Максимальный серверный/чужой timestamp_ms: защита от отстающих локальных часов.
    floor: u64,
    // Последняя подтверждённая очередь. Статус нельзя применять к другой очереди после обрыва.
    queue_version: Option<u64>,
    /// Отправленная, но ещё не подтверждённая сервером очередь.
    inflight_queue: Option<(u64, Now)>,
    /// Отправленная, но ещё не подтверждённая пауза: на паузе её больше никто не повторит.
    inflight_pause: Option<(u64, Playback)>,
    /// Версии отправленных очередей без ответа: сервер мог принять не последнюю.
    sent_queues: Vec<u64>,
    /// Отправленный захват активности, пока сервер его ещё не отразил в ответе.
    claiming: Option<(u64, Instant)>,
    started: u64,
    /// [`uptime`] в начале сессии: телефон между попытками мог проспать часы.
    started_at: Duration,
    retried: bool,
    away: Away,
    /// Без него поток просыпается по таймауту чтения.
    sleeper: Option<Sleeper>,
    wake: Wake,
}

impl Worker {
    fn new(device: String, events: Sender<Event>, updates: Receiver<(u64, Update)>, volume: f32, started: u64) -> Self {
        Self {
            device,
            events,
            updates,
            volume,
            started,
            started_at: uptime(),
            retried: false,
            away: Away::default(),
            sleeper: None,
            wake: Arc::new(|| {}),
            pending: Pending::default(),
            versions: Versions::default(),
            revision: 0,
            sent: 0,
            floor: 0,
            queue_version: None,
            inflight_queue: None,
            inflight_pause: None,
            sent_queues: Vec::new(),
            claiming: None,
        }
    }

    fn bump_floor(&mut self, state: &Value) {
        self.floor = self.floor.max(server_floor(state));
    }

    fn emit(&self, event: Event) -> bool {
        let sent = self.events.send(event).is_ok();
        (self.wake)();
        sent
    }

    fn next_ts(&mut self) -> u64 {
        let ts = now_ms().max(self.sent.saturating_add(1)).max(self.floor.saturating_add(1));
        self.sent = ts;
        ts
    }

    fn drain(&mut self) -> bool {
        loop {
            match self.updates.try_recv() {
                Ok((_, Update::Reconnect)) => self.pending.push(Update::Reconnect),
                Ok((revision, update)) if revision == self.revision => self.pending.push(update),
                Ok((_, Update::Leave(_, _))) => return false,
                Ok(_) => continue,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return self.pending.done.is_some(),
            }
        }
    }

    fn run(&mut self, token: &str) {
        let Ok((_, first)) = self.updates.recv() else { return };
        self.pending.push(first);
        if !self.rest(Duration::ZERO) {
            return;
        }
        let mut retry = 1;
        while self.drain() {
            // Соединение и так будет новым.
            self.pending.reconnect = false;
            let start = Instant::now();
            match self.connected(token) {
                Ok(()) => break,
                Err(e) if crate::api::is_auth_error(&e) => {
                    log(format!("ynison: {e}"));
                    self.emit(Event::AuthFailed(e));
                    break;
                }
                Err(e) => {
                    self.retried = true;
                    log(format!("ynison: {e}"));
                    if let Some(asked) = self.away.hear(&e) {
                        log(format!("ynison: сервер просит не приходить {} с", asked.as_secs()));
                    }
                }
            }
            if self.pending.done.is_some() {
                break;
            }
            if std::mem::take(&mut self.pending.reconnect) && self.away.left().is_zero() {
                retry = 1;
                continue;
            }
            if start.elapsed() >= Duration::from_secs(60) {
                retry = 1;
            }
            if !self.rest(Duration::from_secs(retry)) {
                return;
            }
            retry = (retry * 2).min(60);
        }
        if let Some(done) = self.pending.done.take() {
            let _ = done.send(());
        }
    }

    /// Выждать перед новой попыткой, собирая последние правки. Новая сеть паузу обрывает, но не срок,
    /// на который попросил сервер. `false`: сессию бросили.
    fn rest(&mut self, pause: Duration) -> bool {
        let until = Instant::now() + pause;
        loop {
            let away = self.away.left();
            let left = until.saturating_duration_since(Instant::now()).max(away);
            if left.is_zero() {
                return true;
            }
            // Таймаут во сне телефона стоит, а срок сервера идёт: сверяемся с ним раз в минуту.
            match self.updates.recv_timeout(left.min(AWAY_CHECK)) {
                Ok((_, Update::Reconnect)) if away.is_zero() => return true,
                Ok((_, Update::Leave(_, _))) | Err(mpsc::RecvTimeoutError::Disconnected) => return false,
                Ok((rev, update)) if rev == self.revision => self.pending.push(update),
                _ => {}
            }
        }
    }

    /// На сервере лежит одна из наших очередей: какая именно, помним для обрыва связи.
    fn confirm_queue(&mut self, queue: &Value) {
        let ours = num(&queue["version"]).filter(|_| queue["device_id"] == self.device);
        let Some(version) = ours.filter(|v| self.sent_queues.contains(v) || self.inflight_queue.as_ref().is_some_and(|(sent, _)| sent == v)) else { return };
        self.queue_version = Some(version);
        self.sent_queues.retain(|&sent| sent > version);
        self.inflight_queue.take_if(|(sent, _)| *sent == version);
    }

    fn confirm_pause(&mut self, status: &Value) {
        let ours = num(&status["version"]).filter(|_| status["device_id"] == self.device);
        self.inflight_pause.take_if(|(sent, _)| ours.is_some_and(|v| v >= *sent));
    }

    fn receive(&mut self, state: &Value, initial: bool) -> Res<bool> {
        refusal(state)?;
        self.bump_floor(state);
        let player = &state["player_state"];
        let status = &player["status"]["version"];
        let queue = &player["player_queue"]["version"];
        self.confirm_queue(queue);
        self.confirm_pause(status);
        // После задержки без сети сверяем время по серверным часам, а не по локальным.
        let server_now = num(&state["timestamp_ms"]).unwrap_or_default();
        let origin = if server_now > 0 {
            server_now.saturating_sub(uptime().saturating_sub(self.started_at).as_millis() as u64)
        } else {
            self.started
        };
        let newer = |v: &Value| {
            from_another(v, &self.device)
                && num(&v["timestamp_ms"]).is_some_and(|t| t > origin && (server_now == 0 || t <= server_now))
        };
        if initial && self.retried && (newer(status) || newer(queue)) {
            return Ok(false);
        }
        let active = state["active_device_id_optional"].as_str().unwrap_or_default();
        let mut waiting_claim = false;
        if let Some((claim_ts, at)) = self.claiming {
            let confirmed = |v: &Value| v["device_id"] == self.device && num(&v["version"]).is_some_and(|n| n >= claim_ts);
            if active == self.device || confirmed(status) || confirmed(queue) || at.elapsed() >= CLAIM_TIMEOUT {
                self.claiming = None;
            } else {
                waiting_claim = true;
            }
        }
        for event in self.versions.observe(state, &self.device, initial || waiting_claim) {
            match event {
                Event::Lost | Event::AuthFailed(_) => return Ok(false),
                Event::Player(..) => {
                    // Уже поставленные в канал локальные снимки старше этой команды.
                    self.revision += 1;
                    self.pending.queue = None;
                    self.pending.status = None;
                    self.inflight_queue = None;
                    self.inflight_pause = None;
                    self.sent_queues.clear();
                }
                Event::Volume(v) => {
                    self.volume = v;
                    self.pending.volume = None;
                }
                Event::Resync | Event::Idle => {}
            }
            if !self.emit(event) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn connected(&mut self, token: &str) -> Res<()> {
        let (mut ws, state) = connect(token, &self.device, Some(self.volume))?;
        let tcp = match ws.get_ref() {
            MaybeTlsStream::Rustls(stream) => stream.get_ref(),
            MaybeTlsStream::Plain(stream) => stream,
            _ => return Err("неизвестный транспорт".into()),
        };
        // Когда поток спит на звонке, читаем только готовое.
        let limit = if self.sleeper.is_some() { 5 } else { 80 };
        tcp.set_read_timeout(Some(Duration::from_millis(limit))).map_err(|e| e.to_string())?;
        let result = self.exchange(&mut ws, &state);
        self.claiming = None;
        let _ = ws.close(None);
        result
    }

    fn sleep(&self, ws: &Socket, limit: Duration) {
        let Some(sleeper) = &self.sleeper else { return };
        match ws.get_ref() {
            MaybeTlsStream::Rustls(stream) => sleeper.sleep(stream.get_ref(), limit),
            MaybeTlsStream::Plain(stream) => sleeper.sleep(stream, limit),
            _ => std::thread::sleep(limit.min(Duration::from_millis(80))),
        }
    }

    /// Возвращает true, если отправили позицию и можно ждать подтверждения.
    fn send_pending(&mut self, ws: &mut Socket, reclaim: &mut bool) -> Res<bool> {
        let mut sent_player = false;
        let claim = self.queue_version.is_none() && self.inflight_queue.is_none();
        if self.pending.status.is_some() {
            let ts = self.next_ts();
            if let Some(mut msg) = self.pending.player_request(&self.device, ts, claim) {
                let playing = self.pending.status.is_some_and(|s| !s.paused);
                let mut claimed = claim && playing;
                if *reclaim && playing {
                    msg["activity_interception_type"] = json!("INTERCEPT_IF_NO_ONE_ACTIVE");
                    *reclaim = false;
                    claimed = true;
                }
                send_json(ws, msg)?;
                if let (None, Some((_, now)), Some(status)) = (&self.pending.queue, &mut self.inflight_queue, self.pending.status) {
                    // Очередь ещё без ответа: после обрыва она уйдёт снова, и уже с этой паузой.
                    now.playback = status;
                }
                // С новой очередью пауза уйдёт и второй раз сама.
                self.inflight_pause = self.pending.status.filter(|s| s.paused && self.pending.queue.is_none()).map(|s| (ts, s));
                if let Some(now) = self.pending.queue.take() {
                    self.inflight_queue = Some((ts, now));
                    self.sent_queues.push(ts);
                }
                self.pending.status = None;
                if claimed {
                    self.claiming = Some((ts, Instant::now()));
                }
                sent_player = true;
            }
        }
        if let Some(volume) = self.pending.volume {
            self.volume = volume;
            let ts = self.next_ts();
            let mut msg = request(&self.device, ts);
            msg["update_volume_info"] = json!({
                "device_id": self.device,
                "volume_info": { "volume": volume, "version": version(&self.device, ts) },
            });
            send_json(ws, msg)?;
            self.pending.volume = None;
        }
        Ok(sent_player)
    }

    // После обрыва не переносим позицию на чужую очередь.
    fn can_resume(&self, state: &Value, sent: u64) -> bool {
        let player = &state["player_state"];
        let status = &player["status"]["version"];
        let queue = &player["player_queue"]["version"];
        if status.is_null() || (foreign(status, &self.device) && state["active_device_id_optional"] != self.device) {
            return false;
        }
        (queue["device_id"] == self.device && num(&queue["version"]) == Some(sent))
            || (foreign(queue, &self.device) && queue == &self.versions.queue)
            // Перевод не удался, а снимок перед ним сервер успел записать: очередь там наша.
            || from_own_controller(queue, &self.device)
    }

    fn exchange(&mut self, ws: &mut Socket, state: &Value) -> Res<()> {
        // Отказ приходит вместо состояния. Без этой проверки он сошёл бы за чужую очередь.
        refusal(state)?;
        self.confirm_queue(&state["player_state"]["player_queue"]["version"]);
        if let Some((_, now)) = self.inflight_queue.take() {
            if self.pending.queue.is_none() {
                self.pending.status.get_or_insert(now.playback);
                self.pending.queue = Some(now);
            }
        }
        if self.queue_version.is_some_and(|sent| !self.can_resume(state, sent)) {
            return Ok(());
        }
        let reconnect = self.queue_version.is_some();
        if !self.receive(state, !reconnect)? {
            return Ok(());
        }
        if let Some((_, pause)) = self.inflight_pause.take() {
            self.pending.status.get_or_insert(pause);
        }
        let mut ping = Instant::now();
        let mut last_read = ping;
        let mut leave = Leave::Open;
        let mut reclaim = reconnect && state["active_device_id_optional"].as_str().is_none_or(str::is_empty);
        if reclaim && self.pending.status.is_none() {
            self.emit(Event::Resync);
        }
        loop {
            match leave {
                Leave::Open | Leave::SendPause => {
                    let idle = self.queue_version.is_none() && self.inflight_queue.is_none();
                    if !self.drain() {
                        return Ok(());
                    }
                    if idle && self.pending.status.is_some_and(|s| s.paused) {
                        if self.pending.done.is_none() {
                            self.emit(Event::Idle);
                        }
                        return Ok(());
                    }
                    if self.pending.reconnect {
                        return Err("сеть сменилась".into());
                    }
                    // До Pong успеем получить уже отправленные сервером команды другого клиента.
                    if self.pending.done.is_some() && matches!(leave, Leave::Open) {
                        ws.send(Message::Ping(b"leave".as_slice().into())).map_err(|e| e.to_string())?;
                        leave = Leave::WaitPong(Instant::now());
                        continue;
                    }
                    let sent = self.send_pending(ws, &mut reclaim)?;
                    if self.pending.done.is_some() {
                        if !sent {
                            return Ok(());
                        }
                        leave = Leave::WaitPause(Instant::now());
                    }
                }
                Leave::WaitPong(at) if at.elapsed() >= Duration::from_secs(1) => return Ok(()),
                Leave::WaitPause(at) if at.elapsed() >= Duration::from_secs(2) => return Ok(()),
                _ => {}
            }
            if last_read.elapsed() >= SILENCE {
                return Err("сервер не отвечает".into());
            }
            if ping.elapsed() >= PING_EVERY {
                ws.send(Message::Ping(Default::default())).map_err(|e| e.to_string())?;
                ping = Instant::now();
            }
            let frame = match ws.read() {
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                    let limit = match leave {
                        Leave::Open => (PING_EVERY.saturating_sub(ping.elapsed())).min(SILENCE.saturating_sub(last_read.elapsed())),
                        _ => Duration::from_millis(80),
                    };
                    self.sleep(ws, limit);
                    continue;
                }
                result => result.map_err(|e| e.to_string())?,
            };
            last_read = Instant::now();
            match frame {
                Message::Text(t) => {
                    let state: Value = serde_json::from_str(&t).map_err(|e| e.to_string())?;
                    if !self.receive(&state, false)? {
                        return Ok(());
                    }
                    let v = &state["player_state"]["status"]["version"];
                    if matches!(leave, Leave::WaitPause(_)) && v["device_id"] == self.device && num(&v["version"]) == Some(self.sent) {
                        return Ok(());
                    }
                }
                Message::Pong(data) if matches!(leave, Leave::WaitPong(_)) && data.as_ref() == b"leave" => {
                    leave = Leave::SendPause;
                }
                Message::Ping(_) => ws.flush().map_err(|e| e.to_string())?,
                Message::Close(_) => return Err("соединение закрыто".into()),
                _ => {}
            }
        }
    }
}
