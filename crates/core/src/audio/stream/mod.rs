//! Трек играет, пока докачивается: декодер читает то, что уже пришло, и ждёт остальное.
//! Байты идут во временный файл: lossless весит 30–40 МБ, а кэш файла держит ядро, не процесс.

mod meter;
mod range;

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use reqwest::blocking::Response;

use meter::Meter;
pub(crate) use range::Segment;

/// Сколько раз подряд переподключаться, если байты после этого так и не пошли: вместе с паузами
/// около десяти минут. Всё это время скачанное остаётся на месте.
const RETRIES: u32 = 60;
/// Перед каждой следующей попыткой ждём вдвое дольше.
const FIRST_PAUSE: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 1000 });
/// Дольше этого между попытками не ждём.
const PAUSE: Duration = Duration::from_secs(10);
/// Запас при оценке, докачано ли место перемотки: битрейт внутри трека гуляет.
pub(crate) const SEEK_MARGIN: u64 = 256 * 1024;

/// Сколько качать заранее для трека, который, может быть, и не включат: секунды звука.
const HEAD: u64 = 512 * 1024;
/// Простоявшее дольше этого соединение не ждём, а открываем заново: сервер его уже мог бросить.
const IDLE: Duration = Duration::from_secs(10);
/// Как часто придержанная загрузка проверяет, нужен ли ещё трек.
const HOLD_CHECK: Duration = Duration::from_secs(30);

#[derive(Default)]
struct State {
    /// Сколько байтов уже в файле.
    have: u64,
    len: Option<u64>,
    done: bool,
    err: Option<String>,
    /// После [`HEAD`] байтов загрузка ждёт, пока трек включат.
    held: bool,
    /// Сеть вернулась: паузу перед новой попыткой досиживать незачем.
    hurry: bool,
    /// Трек больше не нужен: загрузка закрывает соединение и уходит.
    dropped: bool,
}

/// Рубильник чтения. Декодер, который ждёт сеть, держит источник: пока он стоит, трек нельзя ни
/// перемотать, ни закрыть.
#[derive(Clone)]
pub struct Interrupt {
    buf: Weak<Buf>,
    gate: Arc<Gate>,
}

#[derive(Default)]
struct Gate {
    closed: AtomicBool,
    /// До какого момента ждать данные при перемотке.
    deadline: Mutex<Option<Instant>>,
}

impl Interrupt {
    /// Оборвать чтение, которое идёт, и не начинать новых.
    pub fn close(&self) {
        self.gate.closed.store(true, Ordering::SeqCst);
        if let Some(buf) = self.buf.upgrade() {
            // Под замком: иначе ждущий мог бы проверить флаг и уснуть уже после сигнала.
            drop(buf.state.lock().unwrap());
            buf.cv.notify_all();
        }
    }

    pub fn open(&self) {
        self.gate.closed.store(false, Ordering::SeqCst);
    }

    /// Ждать данные не дольше `limit`; `None`: сколько понадобится.
    pub fn limit(&self, limit: Option<Duration>) {
        *self.gate.deadline.lock().unwrap() = limit.map(|limit| Instant::now() + limit);
    }
}

/// Загрузки, которые ещё кому-то нужны.
static LIVE: Mutex<Vec<Weak<Buf>>> = Mutex::new(Vec::new());

pub struct Buf {
    file: File,
    /// Файл удаляется вместе с буфером, если его не оставили для следующего запуска.
    path: PathBuf,
    keep: AtomicBool,
    state: Mutex<State>,
    cv: Condvar,
}

impl Buf {
    fn new() -> io::Result<Buf> {
        let (file, path) = temp_file()?;
        Ok(Buf { file, path, keep: AtomicBool::new(false), state: Mutex::default(), cv: Condvar::new() })
    }

    /// Оставить файл на диске при выходе, чтобы следующий запуск продолжил трек без сети.
    pub(crate) fn keep(&self) {
        self.keep.store(true, Ordering::Release);
    }

    /// Имя и размер файла, если трек скачан целиком.
    pub(crate) fn whole(&self) -> Option<(String, u64)> {
        let st = self.state.lock().unwrap();
        let name = self.path.file_name()?.to_str()?.to_owned();
        (st.done && st.err.is_none()).then_some((name, st.have))
    }

    /// Трек, который целиком скачал прошлый процесс.
    pub(crate) fn reopen(name: &str, size: u64) -> io::Result<Arc<Buf>> {
        let path = dir().join(name);
        let file = File::open(&path)?;
        if file.metadata()?.len() != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let state = State { have: size, len: Some(size), done: true, ..State::default() };
        Ok(Arc::new(Buf { file, path, keep: AtomicBool::new(false), state: Mutex::new(state), cv: Condvar::new() }))
    }

    /// Убрать файлы, которые остались от прошлых процессов, кроме `kept`.
    pub(crate) fn sweep(kept: Option<&str>) {
        let ours = format!("{:x}-", std::process::id());
        for entry in std::fs::read_dir(dir()).into_iter().flatten().flatten() {
            let name = entry.file_name();
            if !name.to_str().is_some_and(|name| name.starts_with(&ours) || Some(name) == kept) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Качает ответ в фоне. Если соединение оборвалось, `reopen` открывает файл заново с нужного
    /// байта. Если буфер больше никому не нужен (трек пропустили), загрузка останавливается.
    pub fn download<F>(mut resp: Response, mut reopen: F) -> Result<Arc<Buf>, String>
    where
        F: FnMut(u64) -> Result<Response, String> + Send + 'static,
    {
        let buf = Arc::new(Buf::new().map_err(|e| format!("временный файл: {e}"))?);
        let mut segment = Segment::from_response(&resp, 0, None)?;
        let mut etag = resp.headers().get(reqwest::header::ETAG)
            .filter(|v| v.as_bytes().starts_with(b"\"")).cloned();
        buf.state.lock().unwrap().len = segment.total;
        {
            let mut live = LIVE.lock().unwrap();
            live.retain(|buf| buf.strong_count() > 0);
            live.push(Arc::downgrade(&buf));
        }
        let b = buf.clone();
        std::thread::spawn(move || {
            let mut chunk = vec![0u8; 64 * 1024];
            let mut failures = 0;
            let mut meter = Meter::default();
            loop {
                let held = b.wait_while_held();
                if b.is_abandoned() {
                    return;
                }
                let have = b.state.lock().unwrap().have;
                let mut next_segment = false;
                let stale = held >= IDLE;
                if !held.is_zero() {
                    // После паузы префетча сбрасываем окно, чтобы байты из сокета прогрелись
                    // вхолостую и дальше скорость снова считалась.
                    meter = Meter::default();
                }
                meter.start();
                let read = if stale {
                    Err(io::Error::new(io::ErrorKind::ConnectionReset, "соединение простаивало"))
                } else {
                    resp.read(&mut chunk)
                };
                let read = read.and_then(|n| {
                    if n == 0 && segment.total.is_some_and(|len| have < len) {
                        next_segment = segment.end == Some(have);
                        Err(io::Error::new(io::ErrorKind::UnexpectedEof, "трек получен не полностью"))
                    } else if segment.end.is_some_and(|end| n as u64 > end.saturating_sub(have)) {
                        Err(io::Error::new(io::ErrorKind::InvalidData, "ответ выходит за пределы диапазона"))
                    } else {
                        Ok(n)
                    }
                });
                let res = match read {
                    Ok(n) => write_at(&b.file, &chunk[..n], have).map(|()| n).map_err(|e| format!("временный файл: {e}")),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        meter.broken();
                        crate::config::log(format!("загрузка оборвалась на {have} байте: {}", crate::config::chain(&e)));
                        let mut resume = |from| {
                            let next = reopen(from)?;
                            let mut part = Segment::from_response(&next, from, segment.total)?;
                            if segment.total.zip(part.total).is_some_and(|(a, b)| a != b)
                                || etag.as_ref().is_some_and(|tag| next.headers().get(reqwest::header::ETAG) != Some(tag)) {
                                return Err("версия файла изменилась".into());
                            }
                            if etag.is_none() {
                                etag = next.headers().get(reqwest::header::ETAG)
                                    .filter(|v| v.as_bytes().starts_with(b"\"")).cloned();
                            }
                            part.total = part.total.or(segment.total);
                            Ok((next, part))
                        };
                        match reconnect(&b, &mut resume, have, &mut failures, next_segment || stale) {
                            Ok((next, part)) => {
                                b.state.lock().unwrap().len = part.total;
                                segment = part;
                                resp = next;
                                continue;
                            }
                            Err(refused) => Err(refused.unwrap_or_else(|| format!("сеть: {e}"))),
                        }
                    }
                };
                let mut st = b.state.lock().unwrap();
                match res {
                    Ok(0) => st.done = true,
                    Ok(n) => {
                        meter.add(n as u64);
                        st.have += n as u64;
                        // Файл пришёл целиком: ждать, пока сервер закроет соединение, незачем.
                        st.done = segment.total == Some(st.have);
                        failures = 0;
                    }
                    Err(e) => {
                        st.err = Some(e);
                        st.done = true;
                    }
                }
                let done = st.done;
                drop(st);
                b.cv.notify_all();
                if done {
                    return;
                }
            }
        });
        Ok(buf)
    }

    #[cfg(test)]
    pub(crate) fn failed_for_test() -> Arc<Self> {
        let buf = Arc::new(Self::new().unwrap());
        {
            let mut state = buf.state.lock().unwrap();
            state.done = true;
            state.err = Some("загрузка прервалась".into());
        }
        buf
    }

    #[cfg(test)]
    pub(crate) fn partial_for_test(have: u64, len: u64) -> Arc<Self> {
        let buf = Arc::new(Self::new().unwrap());
        *buf.state.lock().unwrap() = State { have, len: Some(len), ..State::default() };
        buf
    }

    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: &[u8]) -> Arc<Self> {
        let buf = Arc::new(Buf::new().unwrap());
        write_at(&buf.file, bytes, 0).unwrap();
        {
            let mut state = buf.state.lock().unwrap();
            state.have = bytes.len() as u64;
            state.len = Some(state.have);
            state.done = true;
        }
        buf
    }

    pub fn reader(self: &Arc<Self>) -> Reader {
        Reader { buf: self.clone(), pos: 0, gate: Arc::default() }
    }

    /// Сколько байтов уже пришло.
    pub(crate) fn have(&self) -> u64 {
        self.state.lock().unwrap().have
    }

    /// Докачано ли место на доле `at` от начала трека.
    pub fn covers(&self, at: f32) -> bool {
        let st = self.state.lock().unwrap();
        at <= 0.0 || st.done || st.len.is_some_and(|len| st.have >= ((len as f64 * f64::from(at)) as u64 + SEEK_MARGIN).min(len))
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.state.lock().unwrap().err.clone()
    }

    /// Остановиться на первых [`HEAD`] байтах, пока трек не включат. Звать только после открытия
    /// декодера: ему заголовок нужен целиком, какого бы размера тот ни был.
    pub(crate) fn hold(&self) {
        self.state.lock().unwrap().held = true;
    }

    /// Придержана ли загрузка. Трек, который успел скачаться целиком, держать уже нечему.
    pub(crate) fn is_held(&self) -> bool {
        let st = self.state.lock().unwrap();
        st.held && !st.done
    }

    /// Трек понадобился: качать до конца.
    pub(crate) fn release(&self) {
        self.state.lock().unwrap().held = false;
        self.cv.notify_all();
    }

    /// Трек уже не понадобится: спящая загрузка просыпается и закрывает соединение.
    pub(crate) fn abandon(&self) {
        self.state.lock().unwrap().dropped = true;
        self.cv.notify_all();
    }

    pub(crate) fn is_abandoned(self: &Arc<Self>) -> bool {
        Arc::strong_count(self) == 1 || self.state.lock().unwrap().dropped
    }

    /// Появилась сеть: все загрузки переподключаются сейчас, не дожидаясь конца паузы. И те, что
    /// ещё открываются: плеер о них пока не знает.
    pub(crate) fn hurry_all() {
        for buf in LIVE.lock().unwrap().iter().filter_map(Weak::upgrade) {
            buf.state.lock().unwrap().hurry = true;
            buf.cv.notify_all();
        }
    }

    /// Возвращает, сколько пришлось ждать.
    fn wait_while_held(self: &Arc<Self>) -> Duration {
        let mut st = self.state.lock().unwrap();
        let mut waited = Duration::ZERO;
        while st.held && st.have >= HEAD && !st.dropped && Arc::strong_count(self) > 1 {
            let since = Instant::now();
            st = self.cv.wait_timeout(st, HOLD_CHECK).unwrap().0;
            waited += since.elapsed();
        }
        waited
    }

    /// Загрузка закончилась, успешно или нет.
    pub fn done(&self) -> bool {
        self.state.lock().unwrap().done
    }

    /// Ждёт, пока придёт больше `pos` байтов или загрузка закончится. Сколько ждать сеть, решает
    /// загрузчик: он сам закончит загрузку, когда попытки выйдут.
    fn wait_past(&self, pos: u64, gate: &Gate) -> io::Result<MutexGuard<'_, State>> {
        let mut st = self.state.lock().unwrap();
        while st.have <= pos && !st.done {
            if gate.closed.load(Ordering::SeqCst) {
                return Err(io::Error::other("чтение прервано"));
            }
            let deadline = *gate.deadline.lock().unwrap();
            st = match deadline.map(|at| at.saturating_duration_since(Instant::now())) {
                Some(Duration::ZERO) => return Err(io::Error::other("место перемотки ещё не скачано")),
                Some(left) => self.cv.wait_timeout(st, left).unwrap().0,
                None => self.cv.wait(st).unwrap(),
            };
        }
        Ok(st)
    }

    /// Пауза загрузчика; кончается раньше, если вернулась сеть.
    fn nap(self: &Arc<Self>, pause: Duration) {
        let until = Instant::now() + pause;
        let mut st = self.state.lock().unwrap();
        while Arc::strong_count(self) > 1 && !st.hurry && !st.dropped {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            st = self.cv.wait_timeout(st, left).unwrap().0;
        }
    }
}

/// Ждёт и переоткрывает загрузку с байта `from`. `Err`, если попытки кончились или трек уже не нужен;
/// внутри него отказ в доступе, если дело в нём.
fn reconnect<F>(buf: &Arc<Buf>, reopen: &mut F, from: u64, failures: &mut u32, next_segment: bool) -> Result<(Response, Segment), Option<String>>
where
    F: FnMut(u64) -> Result<(Response, Segment), String>,
{
    while *failures < RETRIES {
        *failures += 1;
        if !next_segment || *failures > 1 {
            buf.nap((FIRST_PAUSE * (1 << (*failures - 1).min(4))).min(PAUSE));
        }
        if buf.is_abandoned() {
            return Err(None);
        }
        // Сеть может вернуться и во время самой попытки: тогда следующая пойдёт без паузы.
        buf.state.lock().unwrap().hurry = false;
        match reopen(from) {
            Ok(resp) => return Ok(resp),
            // Токен сменили: с прежним ждать нечего, плеер откроет трек с новым.
            Err(e) if crate::api::is_auth_error(&e) => return Err(Some(e)),
            Err(e) => crate::config::log(format!("докачка с {from} байта: {e}")),
        }
    }
    Err(None)
}

impl Drop for Buf {
    fn drop(&mut self) {
        if !self.keep.load(Ordering::Acquire) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn dir() -> PathBuf {
    crate::config::cache_dir().join("stream")
}

fn temp_file() -> io::Result<(File, PathBuf)> {
    let dir = dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{:x}-{:x}", std::process::id(), rand_suffix()));
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        const FILE_SHARE_ALL: u32 = 0x7;
        opts.custom_flags(FILE_FLAG_DELETE_ON_CLOSE).share_mode(FILE_SHARE_ALL);
    }
    Ok((opts.open(&path)?, path))
}

fn rand_suffix() -> u128 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    h.finish() as u128
}

#[cfg(unix)]
fn write_at(f: &File, data: &[u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, data, at)
}

#[cfg(windows)]
fn write_at(f: &File, mut data: &[u8], mut at: u64) -> io::Result<()> {
    while !data.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(f, data, at)?;
        data = &data[n..];
        at += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn read_at(f: &File, out: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, out, at)
}

#[cfg(windows)]
fn read_at(f: &File, out: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, out, at)
}

pub struct Reader {
    buf: Arc<Buf>,
    pos: u64,
    gate: Arc<Gate>,
}

impl Reader {
    pub fn interrupt(&self) -> Interrupt {
        Interrupt { buf: Arc::downgrade(&self.buf), gate: self.gate.clone() }
    }
}

impl Read for Reader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let st = self.buf.wait_past(self.pos, &self.gate)?;
        let have = st.have;
        if self.pos >= have {
            return match &st.err {
                Some(e) => Err(io::Error::other(e.clone())),
                None => Ok(0),
            };
        }
        drop(st);
        let n = out.len().min((have - self.pos) as usize);
        let n = read_at(&self.buf.file, &mut out[..n], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => {
                let len = {
                    let st = self.buf.state.lock().unwrap();
                    st.len
                };
                let len = match len {
                    Some(n) => n,
                    None => self.buf.wait_past(u64::MAX, &self.gate)?.have,
                };
                len.checked_add_signed(d)
            }
        };
        self.pos = pos.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "позиция до начала файла"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(b: &Buf, data: &[u8], done: bool) {
        let mut st = b.state.lock().unwrap();
        write_at(&b.file, data, st.have).unwrap();
        st.have += data.len() as u64;
        st.done = done;
        drop(st);
        b.cv.notify_all();
    }

    #[test]
    fn held_download_stops_after_the_head_and_finishes_on_release() {
        use std::io::Write;
        let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let body: Vec<u8> = (0..4 * HEAD).map(|n| (n % 251) as u8).collect();
        let sent = body.clone();
        // Тело уходит только после разрешения: иначе загрузка обогнала бы `hold`.
        let (go, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut client, _) = server.accept().unwrap();
            let mut headers = std::io::BufReader::new(client.try_clone().unwrap());
            let mut line = String::new();
            while line != "\r\n" {
                line.clear();
                std::io::BufRead::read_line(&mut headers, &mut line).unwrap();
            }
            write!(client, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", sent.len()).unwrap();
            wait.recv().unwrap();
            client.write_all(&sent).unwrap();
        });
        let resp = reqwest::blocking::Client::builder().no_proxy().build().unwrap().get(format!("http://{addr}")).send().unwrap();
        let buf = Buf::download(resp, |_| Err("переподключаться незачем".into())).unwrap();
        buf.hold();
        go.send(()).unwrap();
        drop(buf.wait_past(HEAD - 1, &Gate::default()).unwrap());
        std::thread::sleep(Duration::from_millis(150));
        let have = buf.state.lock().unwrap().have;
        assert!((HEAD..HEAD + 64 * 1024).contains(&have), "{have}");
        buf.release();
        let mut all = Vec::new();
        buf.reader().read_to_end(&mut all).unwrap();
        assert!(all == body);
    }

    #[test]
    fn resume_appends_only_the_matching_range_and_representation() {
        use std::io::Write;
        use std::net::TcpListener;
        fn segment(range: &str, etag: &str, bytes: &'static str) -> Response {
            let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = server.local_addr().unwrap();
            let tag_header = if etag.is_empty() { String::new() } else { format!("ETag: \"{etag}\"\r\n") };
            let reply = format!("HTTP/1.1 206 Partial Content\r\nContent-Range: Bytes {range}\r\n{tag_header}Content-Length: {}\r\nConnection: close\r\n\r\n{bytes}", bytes.len());
            std::thread::spawn(move || {
                let (mut client, _) = server.accept().unwrap();
                let mut headers = std::io::BufReader::new(&client);
                let mut line = String::new();
                while std::io::BufRead::read_line(&mut headers, &mut line).unwrap() > 0 {
                    if line == "\r\n" { break; }
                    line.clear();
                }
                client.write_all(reply.as_bytes()).unwrap();
            });
            reqwest::blocking::Client::builder().no_proxy().build().unwrap().get(format!("http://{addr}")).send().unwrap()
        }
        let mut late_tag = [("2-3/6", "v1", "cd"), ("4-5/6", "v2", "NO"), ("4-5/*", "v1", "ef")].into_iter();
        let buf = Buf::download(segment("0-1/6", "", "ab"), move |_| {
            let (range, etag, bytes) = late_tag.next().unwrap();
            Ok(segment(range, etag, bytes))
        }).unwrap();
        let mut all = Vec::new();
        buf.reader().read_to_end(&mut all).unwrap();
        assert_eq!(all, b"abcdef");

        let mut replies = [("2-4/6", "v1", "BAD"), ("3-5/7", "v1", "BAD"), ("3-5/6", "v2", "BAD"), ("3-5/6", "v1", "def")].into_iter();
        let buf = Buf::download(segment("0-2/6", "v1", "abc"), move |from| {
            assert_eq!(from, 3);
            let (range, etag, bytes) = replies.next().unwrap();
            Ok(segment(range, etag, bytes))
        }).unwrap();
        let mut all = Vec::new();
        buf.reader().read_to_end(&mut all).unwrap();
        assert_eq!(all, b"abcdef");
    }

    #[test]
    fn interrupt_frees_a_reader_that_waits_for_the_network() {
        let buf = Arc::new(Buf::new().unwrap());
        push(&buf, b"abc", false);
        let mut r = buf.reader();
        let stop = r.interrupt();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut all = Vec::new();
            tx.send((r.read_to_end(&mut all).is_err(), all, r)).unwrap();
        });
        std::thread::sleep(Duration::from_millis(30));
        stop.close();
        let (failed, all, mut r) = rx.recv_timeout(Duration::from_secs(2)).expect("чтение не прервалось");
        assert!(failed && all == b"abc" && buf.error().is_none());

        // При перемотке ждём недолго, а потом читаем дальше как ни в чём не бывало.
        stop.open();
        stop.limit(Some(Duration::from_millis(20)));
        assert!(r.read(&mut [0; 4]).is_err());
        stop.limit(None);
        push(&buf, b"de", true);
        let mut rest = Vec::new();
        r.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"de");
    }

    #[test]
    fn an_abandoned_download_leaves_its_hold_at_once() {
        let buf = Arc::new(Buf::new().unwrap());
        *buf.state.lock().unwrap() = State { have: HEAD, held: true, ..State::default() };
        let (tx, rx) = std::sync::mpsc::channel();
        let waiting = buf.clone();
        std::thread::spawn(move || tx.send((waiting.wait_while_held(), waiting.is_abandoned())));
        std::thread::sleep(Duration::from_millis(30));
        buf.abandon();
        let (waited, abandoned) = rx.recv_timeout(Duration::from_secs(2)).expect("загрузка так и спит");
        assert!(abandoned && waited < Duration::from_secs(1), "{waited:?}");
    }

    #[test]
    fn seek_target_is_covered_only_by_downloaded_bytes() {
        let buf = Arc::new(Buf::new().unwrap());
        let mut st = buf.state.lock().unwrap();
        (st.have, st.len) = (5 << 20, Some(10 << 20));
        drop(st);
        assert!(buf.covers(0.1) && buf.covers(0.45) && !buf.covers(0.5) && !buf.covers(1.0));
        buf.state.lock().unwrap().done = true;
        assert!(buf.covers(1.0));

        // Поток без Content-Length не считается докачанным до завершения загрузки.
        let chunked = Arc::new(Buf::new().unwrap());
        chunked.state.lock().unwrap().have = 1024;
        assert!(chunked.covers(0.0) && !chunked.covers(0.5));
        chunked.state.lock().unwrap().done = true;
        assert!(chunked.covers(0.5));
    }

    #[test]
    fn kept_buf_survives_drop_and_can_be_reopened() {
        let buf = Buf::from_bytes(b"kept-audio-data");
        let (name, size) = buf.whole().unwrap();
        buf.keep();
        drop(buf);
        let reopened = Buf::reopen(&name, size).expect("сохранённый файл должен пережить Drop");
        let mut data = Vec::new();
        reopened.reader().read_to_end(&mut data).unwrap();
        assert_eq!(data, b"kept-audio-data");
        let path = reopened.path.clone();
        drop(reopened);
        assert!(!path.exists(), "после повторного открытия без keep файл должен удаляться");
    }

    #[test]
    fn reader_waits_for_data() {
        let buf = Arc::new(Buf::new().unwrap());
        let mut r = buf.reader();
        let b = buf.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            push(&b, b"abc", false);
            std::thread::sleep(Duration::from_millis(50));
            push(&b, b"de", true);
        });
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        t.join().unwrap();
        assert_eq!(all, b"abcde");
        assert_eq!(r.seek(SeekFrom::End(-2)).unwrap(), 3);
        let mut tail = String::new();
        r.read_to_string(&mut tail).unwrap();
        assert_eq!(tail, "de");
    }
}
