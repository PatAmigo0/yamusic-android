//! HTTP-клиент API Яндекс Музыки: заголовки, подписи запросов, потоки скачивания.

use crate::audio::stream::{is_same_version, strong_etag, Segment};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::Method;
use serde_json::Value;
use sha2::Sha256;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::json::{Array, Json, Reply};
use super::types::{s, str_of, Account, Res};
use crate::data::replies::{ReplyKey, ReplyStore};

/// Адрес API Музыки.
pub const API_BASE: &str = "https://api.music.yandex.net";

/// OAuth-приложение Яндекс Музыки для Android: вход по коду устройства на ya.ru/device.
pub const OAUTH_CLIENT_ID: &str = "23cabbbdc6cd418abb4b39c32c41195d";
pub const OAUTH_CLIENT_SECRET: &str = "53bc75238f0c4d08a118e51fe9203300";
pub const OAUTH_BASE: &str = "https://oauth.yandex.ru";

/// Соль ссылки на mp3 из download-info.
pub const MP3_SALT: &str = "XGRlBW9FXlekgbPrRHuSiA";
/// Ключ подписи запросов get-file-info и текстов песен.
pub const SIGN_KEY: &str = "p93jhgh689SBReK6ghtw62";

/// Заголовок клиента для старых методов (стрим, лайки, очередь).
pub const ANDROID_CLIENT: &str = "YandexMusicAndroid/24023621";
/// Версия десктопного клиента, если официальное приложение не установлено.
const DESKTOP_VERSION_FALLBACK: &str = "5.126.1";

/// Ошибка `download_to` и ссылок на трек, когда загрузку остановили.
pub const STOPPED: &str = "остановлено";
const API_TIMEOUT: Duration = Duration::from_secs(120);
const STREAM_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(10);
const PING_TIMEOUT: Duration = Duration::from_secs(5);
const USER_AGENT: &str = "Yandex-Music-API";

/// Качество звука из настроек: 0 превосходное, 1 оптимальное, 2 экономичное, 3 автоматическое.
pub static QUALITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);


static LANG: std::sync::RwLock<reqwest::header::HeaderValue> =
    std::sync::RwLock::new(reqwest::header::HeaderValue::from_static("ru"));

/// Язык ответов сервера (названия блоков, описания).
pub fn set_lang(l: &str) {
    let val = if l.is_empty() {
        reqwest::header::HeaderValue::from_static("ru")
    } else {
        reqwest::header::HeaderValue::from_str(l)
            .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("ru"))
    };
    *LANG.write().unwrap() = val;
}

pub(super) fn lang_header() -> reqwest::header::HeaderValue {
    LANG.read().unwrap().clone()
}

/// Заголовок десктопного клиента для лендингов и блоков.
pub fn desktop_client() -> &'static str {
    static CLIENT: OnceLock<String> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let version = crate::data::assets::Asar::open()
            .and_then(|mut a| a.read("package.json"))
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v.get("version")?.as_str().map(String::from))
            .filter(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
            .unwrap_or_else(|| DESKTOP_VERSION_FALLBACK.to_string());
        format!("YandexMusicDesktopAppWindows/{version}")
    })
}

/// Версия Android-клиента 2026.11.2: под неё сервер отдаёт нынешние страницы.
#[cfg(target_os = "android")]
pub const ANDROID_APP_CLIENT: &str = "YandexMusicAndroid/24026572";

#[cfg(target_os = "android")]
pub fn mobile_device_header() -> &'static str {
    static HEADER: OnceLock<String> = OnceLock::new();
    HEADER.get_or_init(|| device_header().replace("os=win32; os_version=", "os=Android; os_version=15"))
}

/// Заголовок `X-Yandex-Music-Device` в формате десктопного клиента.
pub fn device_header() -> &'static str {
    static HEADER: OnceLock<String> = OnceLock::new();
    HEADER.get_or_init(|| {
        let id = super::auth::device_id();
        let uuid = format!("{}-{}-{}-{}-{}", &id[..8], &id[8..12], &id[12..16], &id[16..20], &id[20..32]);
        let device: String = Sha256::digest(id.as_bytes()).iter().map(|x| format!("{x:02x}")).collect();
        format!("manufacturer=; model=; uuid={uuid}; os=win32; os_version=; device_id={device}; clid=0")
    })
}

/// Токен уходит только по https и только на хосты Яндекса.
pub fn token_allowed(url: &reqwest::Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    host == "yandex.net" || host == "yandex.ru" || host.ends_with(".yandex.net") || host.ends_with(".yandex.ru")
}

/// Адрес, безопасный для открытия в системном браузере (только https с хостом без логина).
pub fn browser_url(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url.trim()).ok()?;
    let ok = u.scheme() == "https" && u.host_str().is_some_and(|h| !h.is_empty()) && u.username().is_empty() && u.password().is_none();
    ok.then(|| u.to_string())
}

pub(super) fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Время для фидбека сессий — ISO 8601 в UTC, как `new Date().toISOString()`.
pub fn iso_now() -> String {
    let d = now();
    let secs = d.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Дата из числа дней с 1970-01-01 (алгоритм civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        d.subsec_millis()
    )
}

pub(super) fn sign(msg: &str) -> Res<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(SIGN_KEY.as_bytes()).map_err(|e| e.to_string())?;
    mac.update(msg.as_bytes());
    Ok(base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes()))
}

fn network_error(e: &reqwest::Error) -> String {
    format!("сеть: {}", crate::config::chain(e))
}

/// Итог потока из `thread::scope`. Паника в нём остаётся паникой.
pub(super) fn joined<T>(thread: std::thread::ScopedJoinHandle<'_, T>) -> T {
    thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

pub(super) fn short(s: &str) -> String {
    s.chars().take(200).collect()
}

fn xml_tag<'a>(xml: &'a str, name: &str) -> Res<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = xml.find(&open).ok_or(format!("нет <{name}> в download-info"))? + open.len();
    let end = xml[start..].find(&close).ok_or(format!("нет </{name}>"))? + start;
    Ok(&xml[start..end])
}

/// Прямая ссылка `get-mp3` из XML download-info.
fn direct_mp3(xml: &str) -> Res<String> {
    let host = xml_tag(xml, "host")?;
    let path = xml_tag(xml, "path")?;
    let ts = xml_tag(xml, "ts")?;
    let sg = xml_tag(xml, "s")?;
    let digest = Md5::digest(format!("{MP3_SALT}{}{sg}", path.get(1..).unwrap_or("")).as_bytes());
    let hash: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("https://{host}/get-mp3/{hash}/{ts}{path}"))
}

/// Какой вариант download-info уже играет: докачка ищет его, а не выбирает качество заново.
#[derive(PartialEq, Eq)]
struct VariantKey {
    codec: String,
    bitrate: u64,
    preview: bool,
}

fn variant_key(x: Json) -> VariantKey {
    VariantKey {
        codec: x.get("codec").and_then(|c| c.as_str()).unwrap_or("mp3").to_string(),
        bitrate: x.get("bitrateInKbps").and_then(|b| b.as_u64()).unwrap_or(0),
        preview: x.get("preview").and_then(|p| p.as_bool()).unwrap_or(false),
    }
}

fn find_variant<'a>(arr: Array<'a>, key: &VariantKey) -> Option<Json<'a>> {
    arr.iter().find(|x| variant_key(*x) == *key)
}

/// Вариант под текущее качество: 0 — максимальный mp3, 1 — mp3 до 192, 2 — минимальный mp3.
fn pick_variant(arr: Array, quality: u8) -> Option<Json> {
    let rank = |x: &Json| {
        (
            !x.get("preview").and_then(|p| p.as_bool()).unwrap_or(false),
            x.get("bitrateInKbps").and_then(|b| b.as_u64()).unwrap_or(0),
        )
    };
    let mp3 = || arr.iter().filter(|x| x.get("codec").and_then(|c| c.as_str()) == Some("mp3"));
    let full = |x: &Json| !x.get("preview").and_then(|p| p.as_bool()).unwrap_or(false);
    let bitrate = |x: &Json| x.get("bitrateInKbps").and_then(|b| b.as_u64()).unwrap_or(0);
    match quality {
        2 => mp3().filter(full).min_by_key(bitrate),
        1 => mp3().filter(full).filter(|x| bitrate(x) <= 192).max_by_key(bitrate),
        _ => None,
    }
    .or_else(|| mp3().max_by_key(rank))
    .or_else(|| arr.iter().max_by_key(rank))
}

/// Ответ get-file-info.
struct FileInfo {
    codec: String,
    url: String,
    /// У lossless ноль.
    bitrate: u64,
}

/// «MP3 320», а без битрейта «MP3».
fn named_format(codec: &str, bitrate: u64) -> String {
    match bitrate {
        0 => codec.to_owned(),
        kbps => format!("{codec} {kbps}"),
    }
}

/// Прямая ссылка на аудио и его формат («MP3 320»).
pub struct StreamUrl {
    pub url: String,
    pub format: String,
    again: Again,
}

impl StreamUrl {
    pub(crate) fn expects_flac(&self) -> bool {
        let codec = match &self.again {
            Again::Variant(key) => &key.codec,
            Again::File { codec, .. } => codec,
        };
        codec.eq_ignore_ascii_case("flac") || codec.eq_ignore_ascii_case("flac-mp4")
    }
}

enum Again {
    /// Тот же вариант download-info.
    Variant(VariantKey),
    /// get-file-info с тем же качеством и одним кодеком.
    File { quality: &'static str, codec: String },
}

/// Ответ `account/experiments/details` → имена экспериментов с группой `on`.
fn experiments_on(v: Json) -> std::collections::HashSet<String> {
    v.as_object()
        .map(|m| m.filter(|(_, e)| e.get("group").and_then(|g| g.as_str()) == Some("on")).map(|(k, _)| k.to_owned()).collect())
        .unwrap_or_default()
}

/// Ошибка указывает на истёкший или отозванный OAuth-токен (HTTP 401 или отказ `/account/status`).
pub fn is_auth_error(err: &str) -> bool {
    err.contains("HTTP 401")
        || err.contains("401 Unauthorized")
        || err.contains("HTTP error: 401")
        || err.contains("Яндекс не узнал токен")
}

/// Ошибка соединения, а не ответ сервера.
pub fn is_network_error(err: &str) -> bool {
    err.starts_with("сеть")
}

/// Чужая страница с кодом 200: так отвечает публичный Wi-Fi, пока в нём не вошли.
fn is_portal(err: &str) -> bool {
    err.starts_with("HTTP 200")
}

/// Отказ временный: тот же запрос чуть позже может пройти.
pub fn is_temporary(err: &str) -> bool {
    is_network_error(err) || is_auth_error(err) || is_portal(err) || ["HTTP 5", "HTTP 429"].iter().any(|code| err.starts_with(code))
}

/// Ошибка словами для экрана: адреса запросов и коды сокетов остаются в журнале.
pub fn for_screen(err: &str) -> &str {
    if is_network_error(err) || err.starts_with("ynison:") {
        "нет связи с сервером"
    } else if is_portal(err) {
        "Wi-Fi просит войти в сеть"
    } else if is_temporary(err) && !is_auth_error(err) {
        "сервер сейчас не отвечает"
    } else {
        err
    }
}

/// Необязательные части одной страницы: отказ сервера оставляет их пустыми, а обрыв сети нет.
/// Иначе страница без половины блоков сошла бы за настоящую.
#[derive(Default)]
pub(super) struct Optional(std::sync::atomic::AtomicBool);

impl Optional {
    pub(super) fn part(&self, reply: Res<Reply>) -> Res<Reply> {
        match reply {
            Err(e) if is_network_error(&e) => Err(e),
            Err(e) => {
                if is_temporary(&e) {
                    crate::config::log(format!("часть страницы: {e}"));
                    self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(Reply::default())
            }
            reply => reply,
        }
    }

    /// Чего-то нет только сейчас: позже сервер это отдаст.
    pub(super) fn is_unsure(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Сколько файла уже на диске после оборвавшейся загрузки.
#[derive(Default)]
pub struct Partial {
    have: u64,
    total: Option<u64>,
    /// Версия файла: у новой размер бывает тот же.
    etag: Option<reqwest::header::HeaderValue>,
}

/// Между запросами ссылки: нужна ли она ещё.
fn check_stop(is_stopped: &dyn Fn() -> bool) -> Res<()> {
    if is_stopped() {
        return Err(STOPPED.into());
    }
    Ok(())
}

/// Откуда берутся ответы.
#[derive(Clone)]
pub(super) enum Replies {
    Network,
    /// Из сети, а удачные ложатся на диск.
    Record(ReplyStore),
    /// Только с диска, без сети.
    Replay(ReplyStore),
}

#[derive(Clone)]
pub struct Api {
    #[cfg(test)]
    test_base: Option<String>,
    pub(super) http: Client,
    stream_http: Option<Client>,
    timeout: Duration,
    token: String,
    auth: Option<reqwest::header::HeaderValue>,
    pub(super) replies: Replies,
}

/// Общий клиент для API, обложек, входа, обновлений и файлов веб-версии. Срок задаёт запрос.
pub fn http() -> &'static Client {
    static HTTP: OnceLock<Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        // Блоки страницы едут вместе по одному соединению. Пинг замечает, что оно умерло при смене сети.
        reqwest::blocking::ClientBuilder::from(
            reqwest::Client::builder().http2_keep_alive_interval(PING_EVERY).http2_keep_alive_timeout(PING_TIMEOUT),
        )
        .timeout(None)
        .connect_timeout(CONNECT_TIMEOUT)
        .gzip(true)
        .build()
        .expect("http client")
    })
}

/// Отдельный клиент для звука: `http1_only` и таймаут простоя чтения на самом клиенте.
fn stream_http() -> &'static Client {
    static STREAM: OnceLock<Client> = OnceLock::new();
    STREAM.get_or_init(|| {
        Client::builder()
            .timeout(STREAM_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(USER_AGENT)
            // Придержанный трек не должен занимать окно соединения у того, который играет.
            .http1_only()
            .build()
            .expect("stream http client")
    })
}

impl Api {
    pub fn new(token: &str) -> Self {
        let token = token.trim().to_string();
        let auth = (!token.is_empty())
            .then(|| {
                let mut v = reqwest::header::HeaderValue::from_str(&format!("OAuth {token}")).ok()?;
                v.set_sensitive(true);
                Some(v)
            })
            .flatten();
        Api {
            http: http().clone(),
            stream_http: None,
            timeout: API_TIMEOUT,
            token,
            auth,
            replies: Replies::Network,
            #[cfg(test)]
            test_base: None,
        }
    }

    /// Тот же клиент, который запоминает удачные ответы. Только для запросов на чтение.
    pub fn recording(&self) -> Self {
        self.recording_to(ReplyStore::open())
    }

    /// Тот же клиент без сети: отвечает тем, что запомнил [`Api::recording`].
    pub fn replaying(&self) -> Self {
        self.replaying_from(ReplyStore::open())
    }

    /// Тот же клиент, который ничего не запоминает.
    pub(super) fn forgetting(&self) -> Self {
        Self { replies: Replies::Network, ..self.clone() }
    }

    pub(super) fn recording_to(&self, store: ReplyStore) -> Self {
        Self { replies: Replies::Record(store), ..self.clone() }
    }

    pub(super) fn replaying_from(&self, store: ReplyStore) -> Self {
        Self { replies: Replies::Replay(store), ..self.clone() }
    }

    #[cfg(test)]
    pub(crate) fn local_server(base: String) -> Self {
        Self::local_server_with_stream_timeout(base, Duration::from_secs(5))
    }

    #[cfg(test)]
    fn local_server_with_stream_timeout(base: String, timeout: Duration) -> Self {
        Self {
            test_base: Some(base),
            http: Client::builder().no_proxy().timeout(None).build().unwrap(),
            stream_http: Some(Client::builder().no_proxy().timeout(timeout).build().unwrap()),
            timeout: Duration::from_secs(5),
            token: String::new(),
            auth: None,
            replies: Replies::Network,
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Запрос к API или по адресу из ответа сервера.
    pub(super) fn req(&self, method: Method, path_or_url: &str) -> RequestBuilder {
        self.req_as(method, path_or_url, ANDROID_CLIENT)
    }

    /// Запрос от имени десктопного клиента, с теми же заголовками, что у оригинала.
    pub(super) fn desktop_req(&self, method: Method, path: &str) -> RequestBuilder {
        self.req_as(method, path, desktop_client())
            .header("X-Yandex-Music-Device", device_header())
            .header("X-Yandex-Music-Without-Invocation-Info", "1")
    }

    fn req_as(&self, method: Method, path_or_url: &str, client: &str) -> RequestBuilder {
        let joined;
        let raw = if path_or_url.starts_with("https://") || path_or_url.starts_with("http://") {
            path_or_url
        } else {
            let base = API_BASE;
            #[cfg(test)]
            let base = self.test_base.as_deref().unwrap_or(base);
            joined = format!("{base}{path_or_url}");
            &joined
        };
        let parsed = reqwest::Url::parse(raw).ok();
        let trusted = parsed.as_ref().is_some_and(token_allowed);
        let mut rb = match parsed {
            Some(u) => self.http.request(method, u),
            None => self.http.request(method, raw),
        }
        .timeout(self.timeout)
        .header(reqwest::header::USER_AGENT, reqwest::header::HeaderValue::from_static(USER_AGENT))
        .header("X-Yandex-Music-Client", client)
        .header(reqwest::header::ACCEPT_LANGUAGE, lang_header());
        if trusted {
            if let Some(auth) = &self.auth {
                rb = rb.header(reqwest::header::AUTHORIZATION, auth.clone());
            } else if !self.token.is_empty() {
                rb = rb.header(reqwest::header::AUTHORIZATION, format!("OAuth {}", self.token));
            }
        }
        rb
    }

    pub(super) fn send_text(&self, rb: RequestBuilder) -> Res<(reqwest::StatusCode, String)> {
        self.execute(rb.build().map_err(|e| network_error(&e))?)
    }

    fn execute(&self, mut request: reqwest::blocking::Request) -> Res<(reqwest::StatusCode, String)> {
        if request.timeout().is_none() {
            *request.timeout_mut() = Some(self.timeout);
        }
        request
            .headers_mut()
            .entry(reqwest::header::USER_AGENT)
            .or_insert(reqwest::header::HeaderValue::from_static(USER_AGENT));
        let resp = self.http.execute(request).map_err(|e| network_error(&e))?;
        let status = resp.status();
        let bytes = resp.bytes().map_err(|e| network_error(&e))?;
        // `Response::text` держал бы рядом две копии ответа.
        let text = String::from_utf8(bytes.into()).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        Ok((status, text))
    }

    /// Ответ, а если это не JSON, его текст. На диск ложится только то, что разобралось: публичный Wi-Fi вместо
    /// ответа присылает свою страницу входа, и тоже с кодом 200.
    pub(super) fn send_json(&self, rb: RequestBuilder) -> Res<(reqwest::StatusCode, Result<Reply, (String, serde_json::Error)>)> {
        let request = rb.build().map_err(|e| network_error(&e))?;
        let record = match &self.replies {
            Replies::Network => None,
            Replies::Record(store) => Some((store, ReplyKey::new(&self.token, &request))),
            Replies::Replay(store) => {
                let text = store.read(&ReplyKey::new(&self.token, &request)).ok_or("ответа нет на диске")?;
                return Ok((reqwest::StatusCode::OK, Reply::parse(text)));
            }
        };
        let (status, text) = self.execute(request)?;
        let reply = Reply::parse(text);
        if let (Some((store, key)), Ok(reply)) = (record.filter(|_| status.is_success()), &reply) {
            store.write(&key, reply.text());
        }
        Ok((status, reply))
    }

    /// Запрос к API, возвращает поле `result`.
    pub(super) fn send(&self, rb: RequestBuilder) -> Res<Reply> {
        let (status, reply) = self.send_json(rb)?;
        let v = reply.map_err(|(text, _)| format!("HTTP {status}: {}", short(&text)))?;
        if !status.is_success() {
            let msg = v
                .pointer("/error/message")
                .or_else(|| v.pointer("/error/name"))
                .and_then(|m| m.as_str())
                .unwrap_or("");
            if status.as_u16() == 401 {
                return Err(format!("нет доступа (HTTP {status}) — токен не подошёл или истёк. {msg}"));
            }
            if status.as_u16() == 403 {
                return Err(format!("нет доступа (HTTP {status}): {msg}"));
            }
            return Err(format!("HTTP {status}: {msg}"));
        }
        Ok(v.into_result().unwrap_or_default())
    }

    pub(super) fn get(&self, path: &str, query: &[(&str, &str)]) -> Res<Reply> {
        self.send(self.req(Method::GET, path).query(query))
    }

    /// Блоки лендингов отвечают так же, как официальному приложению для Windows.
    #[cfg(not(target_os = "android"))]
    pub fn get_raw(&self, path: &str) -> Res<Reply> {
        self.send_raw(self.desktop_req(Method::GET, path))
    }

    /// На телефоне блоки как у мобильного клиента: сервер собирает страницы по его версии.
    #[cfg(target_os = "android")]
    pub fn get_raw(&self, path: &str) -> Res<Reply> {
        let rb = self
            .req_as(Method::GET, path, ANDROID_APP_CLIENT)
            .header("X-Yandex-Music-Device", mobile_device_header());
        self.send_raw(rb)
    }

    pub fn post_raw(&self, path: &str, body: &Value) -> Res<Reply> {
        self.send_raw(self.desktop_req(Method::POST, path).json(body))
    }

    pub(super) fn send_raw(&self, rb: RequestBuilder) -> Res<Reply> {
        let (status, reply) = self.send_json(rb)?;
        if !status.is_success() {
            let said = short(reply.as_ref().map_or_else(|(text, _)| text, Reply::text));
            if status.as_u16() == 401 {
                return Err(format!("нет доступа (HTTP {status}) — токен не подошёл или истёк. {said}"));
            }
            return Err(format!("HTTP {status}: {said}"));
        }
        let v = reply.map_err(|(text, _)| format!("HTTP {status}: {}", short(&text)))?;
        Ok(v.into_result().unwrap_or_else(|whole| whole))
    }

    /// Настройки аккаунта: `aiContentReductionEnabled` и прочее.
    pub fn account_settings(&self) -> Res<Reply> {
        self.get("/account/settings", &[])
    }

    pub fn set_account_setting(&self, key: &str, value: &str) -> Res<()> {
        self.send(self.req(Method::POST, "/account/settings").form(&[(key, value)])).map(|_| ())
    }

    pub fn account(&self) -> Res<Account> {
        let v = self.get("/account/status", &[])?;
        let acc = v.get("account").ok_or("в ответе нет account")?;
        let uid = s(acc.get("uid")).ok_or("Яндекс не узнал токен — нужно войти заново")?;
        Ok(Account {
            uid,
            login: str_of(acc, "login"),
            has_plus: v.pointer("/plus/hasPlus").and_then(|x| x.as_bool()).unwrap_or(false),
        })
    }

    /// Имя для показа и ссылка на аватар 100×100.
    pub fn about(&self) -> Res<(String, Option<String>)> {
        let v = self.get("/account/about", &[])?;
        let name = s(v.get("publicName")).filter(|n| !n.is_empty()).unwrap_or_else(|| str_of(v.root(), "login"));
        let avatar = s(v.get("avatarId")).map(|id| format!("https://avatars.yandex.net/get-yapic/{id}/islands-retina-50"));
        Ok((name, avatar))
    }

    /// Включённые серверные эксперименты оригинала (`account/experiments/details`).
    pub fn experiments_on(&self) -> Res<std::collections::HashSet<String>> {
        let v = self.get_raw("/account/experiments/details")?;
        Ok(experiments_on(v.root()))
    }

    // ---------- аудио ----------

    /// Что играть и его формат («FLAC», «MP3 320»). При «Превосходном» качестве — lossless.
    /// `is_stopped` проверяется перед каждым следующим запросом.
    pub(crate) fn stream_url(&self, track_id: &str, quality: u8, is_stopped: &dyn Fn() -> bool) -> Res<StreamUrl> {
        if quality == 0 {
            match self.file_info(track_id, "lossless", "flac-mp4,flac") {
                Ok(FileInfo { codec, url, .. }) if codec.starts_with("flac") => {
                    return Ok(StreamUrl { url, format: "FLAC".into(), again: Again::File { quality: "lossless", codec } });
                }
                Ok(_) => {}
                // Мигнула сеть: MP3 вместо FLAC играл бы весь трек.
                Err(e) if is_network_error(&e) => return Err(e),
                Err(e) => crate::config::log(format!("flac {track_id}: {e}")),
            }
        }
        check_stop(is_stopped)?;
        self.mp3_url(track_id, quality, is_stopped)
    }

    /// Прямая ссылка на mp3 и его формат («MP3 320»). Get-file-info отвечает одним запросом и даёт
    /// ближний сервер, download-info нужен, когда он отказал.
    pub(crate) fn mp3_url(&self, track_id: &str, quality: u8, is_stopped: &dyn Fn() -> bool) -> Res<StreamUrl> {
        let name = match quality {
            1 => "nq",
            2 => "lq",
            _ => "hq",
        };
        match self.file_info(track_id, name, "mp3,aac,he-aac") {
            Ok(FileInfo { codec, url, bitrate }) => {
                let format = named_format(&codec.replace("he-", "HE-").to_uppercase(), bitrate);
                Ok(StreamUrl { url, format, again: Again::File { quality: name, codec } })
            }
            // Сервер тот же: без сети и без входа он откажет и во второй раз.
            Err(e) if is_network_error(&e) || is_auth_error(&e) => Err(e),
            Err(e1) => {
                check_stop(is_stopped)?;
                self.stream_url_legacy(track_id, quality, is_stopped).map_err(|e2| {
                    if e2 == STOPPED {
                        return e2;
                    }
                    // Временный отказ узнают по началу строки.
                    let of = if is_temporary(&e1) && is_temporary(&e2) { "" } else { "get-file-info: " };
                    format!("{of}{e1}; download-info: {e2}")
                })
            }
        }
    }

    /// Новая подпись того же файла, что у `link`.
    pub fn stream_again(&self, track_id: &str, link: &StreamUrl) -> Res<String> {
        match &link.again {
            Again::Variant(key) => {
                let v = self.get(&format!("/tracks/{track_id}/download-info"), &[])?;
                let arr = v.as_array().ok_or("пустой download-info")?;
                let pick = find_variant(arr, key).ok_or("вариант файла больше не отдаётся")?;
                let info_url = pick.get("downloadInfoUrl").and_then(|u| u.as_str()).ok_or("нет downloadInfoUrl")?;
                self.mp3_from_info(info_url)
            }
            Again::File { quality, codec } => {
                let codecs = if codec.is_empty() { "mp3,aac,he-aac" } else { codec.as_str() };
                let FileInfo { codec: got, url, .. } = self.file_info(track_id, quality, codecs)?;
                if !codec.is_empty() && !got.eq_ignore_ascii_case(codec) {
                    return Err(format!("докачка получила кодек {got}"));
                }
                Ok(url)
            }
        }
    }

    /// Lossless без шифрования есть только как FLAC в MP4. None — у трека нет FLAC.
    pub fn flac_url(&self, track_id: &str) -> Res<Option<String>> {
        let FileInfo { codec, url, .. } = self.file_info(track_id, "lossless", "flac-mp4,flac")?;
        Ok(codec.starts_with("flac").then_some(url))
    }

    fn stream_url_legacy(&self, track_id: &str, quality: u8, is_stopped: &dyn Fn() -> bool) -> Res<StreamUrl> {
        let v = self.get(&format!("/tracks/{track_id}/download-info"), &[])?;
        let arr = v.as_array().ok_or("пустой download-info")?;
        let pick = pick_variant(arr, quality).ok_or("нет вариантов загрузки")?;
        let key = variant_key(pick);
        let format = named_format(&key.codec.to_uppercase(), key.bitrate);
        let info_url = pick.get("downloadInfoUrl").and_then(|u| u.as_str()).ok_or("нет downloadInfoUrl")?;
        check_stop(is_stopped)?;
        Ok(StreamUrl { url: self.mp3_from_info(info_url)?, format, again: Again::Variant(key) })
    }

    /// XML одного варианта download-info → прямая ссылка.
    fn mp3_from_info(&self, info_url: &str) -> Res<String> {
        if !reqwest::Url::parse(info_url).is_ok_and(|u| token_allowed(&u)) {
            return Err("download-info: адрес не на сервере Яндекса".into());
        }
        let (status, xml) = self.send_text(self.req(Method::GET, info_url))?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: download-info"));
        }
        direct_mp3(&xml)
    }

    fn file_info(&self, track_id: &str, quality: &str, codecs: &str) -> Res<FileInfo> {
        let ts = now().as_secs().to_string();
        let transports = "raw";
        let mut sg = sign(&format!("{ts}{track_id}{quality}{codecs}{transports}").replace(',', ""))?;
        sg.pop();
        let v = self.get(
            "/get-file-info",
            &[
                ("ts", ts.as_str()),
                ("trackId", track_id),
                ("quality", quality),
                ("codecs", codecs),
                ("transports", transports),
                ("sign", sg.as_str()),
            ],
        )?;
        let di = v.get("downloadInfo").ok_or("нет downloadInfo")?;
        let url = di
            .get("url")
            .and_then(|u| u.as_str())
            .or_else(|| di.pointer("/urls/0")?.as_str())
            .ok_or("нет url в downloadInfo")?;
        Ok(FileInfo { codec: str_of(di, "codec"), url: url.to_string(), bitrate: di.get("bitrate").and_then(Json::as_u64).unwrap_or(0) })
    }

    /// Скачать файл потоком на диск, продолжая с места прошлой попытки; поднятый `stop` прерывает
    /// загрузку на следующем куске.
    pub fn download_to(&self, url: &str, path: &std::path::Path, part: &mut Partial, stop: &std::sync::atomic::AtomicBool) -> Res<u64> {
        use std::io::{Read as _, Seek as _, Write as _};
        // Систему могли попросить очистить кэш: дописывать стало не к чему.
        if part.have > 0 && !path.metadata().is_ok_and(|m| m.len() >= part.have) {
            *part = Partial::default();
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("файл: {e}"))?;
        }
        let mut resp = match self.open_from(url, part.have) {
            // Середину не отдали: начинаем сначала.
            Err(e) if part.have > 0 && !is_network_error(&e) => {
                let whole = self.open_from(url, 0)?;
                *part = Partial::default();
                whole
            }
            resp => resp?,
        };
        // По новой ссылке лежит другой файл, или прислали не ту часть: склеивать их нельзя.
        let fits = |r: &reqwest::blocking::Response| {
            is_same_version(part.etag.as_ref(), r) && Segment::from_response(r, part.have, part.total).is_ok_and(|s| s.total == part.total)
        };
        if part.have > 0 && !fits(&resp) {
            resp = self.open_from(url, 0)?;
            *part = Partial::default();
        }
        if part.have == 0 {
            part.total = resp.content_length();
        }
        if part.etag.is_none() {
            part.etag = strong_etag(&resp);
        }
        let mut file = std::fs::File::options().write(true).create(true).truncate(false).open(path).map_err(|e| format!("файл: {e}"))?;
        // Оборвавшаяся запись могла оставить лишнее после последнего учтённого байта.
        file.set_len(part.have).and_then(|()| file.seek(std::io::SeekFrom::Start(part.have))).map_err(|e| format!("файл: {e}"))?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(STOPPED.into());
            }
            let n = resp.read(&mut buf).map_err(|e| format!("загрузка прервалась: {e}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| format!("файл: {e}"))?;
            part.have += n as u64;
        }
        file.sync_all().map_err(|e| format!("файл: {e}"))?;
        match part.total {
            Some(total) if total != part.have => Err(format!("загрузка оборвалась: {} из {total} байт", part.have)),
            _ => Ok(part.have),
        }
    }

    /// Открыть аудио с байта `from` с таймаутом простоя чтения `STREAM_TIMEOUT`.
    pub fn open_from(&self, url: &str, from: u64) -> Res<reqwest::blocking::Response> {
        let client = self.stream_http.as_ref().unwrap_or_else(|| stream_http());
        let mut req = client.get(url).header(reqwest::header::ACCEPT_ENCODING, "identity");
        if from > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={from}-"));
        }
        let resp = req.send().map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        if from > 0 && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err("сервер не отдаёт файл с середины".into());
        }
        Ok(resp)
    }

    pub fn fetch_bytes(&self, url: &str) -> Res<Vec<u8>> {
        let resp = self
            .http
            .get(url)
            .timeout(self.timeout)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.bytes().map(|b| b.to_vec()).map_err(|e| format!("сеть: {}", crate::config::chain(&e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn browser_urls() {
        assert_eq!(browser_url("https://music.yandex.ru/promo").as_deref(), Some("https://music.yandex.ru/promo"));
        assert!(browser_url(" https://github.com/a/b/releases/tag/v1.2.0 ").is_some());
        assert!(browser_url("http://music.yandex.ru/").is_none());
        assert!(browser_url("file:///C:/Windows/System32/calc.exe").is_none());
        assert!(browser_url(r"\\evil.com\share\x.exe").is_none());
        assert!(browser_url("ms-msdt:/id PCWDiagnostic").is_none());
        assert!(browser_url("search-ms:query=x").is_none());
        assert!(browser_url("javascript:alert(1)").is_none());
        assert!(browser_url("httpx://music.yandex.ru/").is_none());
        assert!(browser_url("https://music.yandex.ru@evil.com/").is_none());
        assert!(browser_url("").is_none());
    }

    #[test]
    fn auth_error_detection_matches_401_and_unknown_token_only() {
        assert!(is_auth_error("нет доступа (HTTP 401 Unauthorized) — токен не подошёл или истёк."));
        assert!(is_auth_error("download-info HTTP 401 Unauthorized"));
        assert!(is_auth_error("ynison: HTTP error: 401 Unauthorized"));
        assert!(is_auth_error("Яндекс не узнал токен — нужно войти заново"));
        assert!(!is_auth_error("нет доступа (HTTP 403 Forbidden): private"));
        assert!(!is_auth_error("сеть: connection reset"));
        for passing in ["сеть: обрыв", "HTTP 200 OK: <html>", "HTTP 502 Bad Gateway: <html>", "HTTP 429 Too Many Requests: ", "нет доступа (HTTP 401 Unauthorized)"] {
            assert!(super::is_temporary(passing), "{passing}");
        }
        for lasting in ["HTTP 404 Not Found: not-found", "ответа нет на диске", "нет доступа (HTTP 403 Forbidden): "] {
            assert!(!super::is_temporary(lasting), "{lasting}");
        }
    }

    #[test]
    fn hosts() {
        let ok = |s: &str| token_allowed(&reqwest::Url::parse(s).unwrap());
        assert!(ok("https://api.music.yandex.net/account/status"));
        assert!(ok("https://storage.mds.yandex.net/download-info/1"));
        assert!(!ok("http://api.music.yandex.net/"));
        assert!(!ok("https://evil.com/yandex.net"));
        assert!(!ok("https://yandex.net.evil.com/"));
        assert!(!ok("https://notyandex.ru/"));
    }

    #[test]
    fn experiments_on_are_those_in_group_on() {
        let v = json!({
            "WebNextWaveLikesAndShares": { "group": "on", "value": { "title": "on" } },
            "WebNextVibeDescription": { "group": "default", "value": { "title": "default" } },
            "WebNextOther": { "value": { "title": "on" } }
        });
        let on = experiments_on(crate::api::json::tree(v.clone()));
        assert!(on.contains("WebNextWaveLikesAndShares"));
        assert_eq!(on.len(), 1);
        assert!(experiments_on(crate::api::json::tree(json!([]))).is_empty());
    }

    fn list(items: Value) -> Array<'static> {
        crate::api::json::tree(items).as_array().unwrap()
    }

    fn link(variant: Option<Json>) -> String {
        str_of(variant.unwrap(), "downloadInfoUrl").replace("https://storage.mds.yandex.net/", "")
    }

    fn variants() -> Array<'static> {
        list(json!([
            {"codec": "mp3", "bitrateInKbps": 320, "preview": true, "downloadInfoUrl": "https://storage.mds.yandex.net/preview"},
            {"codec": "mp3", "bitrateInKbps": 64, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/low"},
            {"codec": "mp3", "bitrateInKbps": 192, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/mid"},
            {"codec": "mp3", "bitrateInKbps": 320, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/high"},
        ]))
    }

    #[test]
    fn quality_picks_bitrate_and_resume_keeps_that_variant() {
        let arr = variants();
        assert_eq!(link(pick_variant(arr, 0)), "high");
        assert_eq!(link(pick_variant(arr, 1)), "mid");
        assert_eq!(link(pick_variant(arr, 2)), "low");
        let key = variant_key(pick_variant(arr, 0).unwrap());
        let later = list(json!([
            {"codec": "mp3", "bitrateInKbps": 64, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/low-2"},
            {"codec": "mp3", "bitrateInKbps": 320, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/high-2"},
            {"codec": "aac", "bitrateInKbps": 320, "preview": false, "downloadInfoUrl": "https://storage.mds.yandex.net/aac"},
        ]));
        assert_eq!(link(find_variant(later, &key)), "high-2");
        assert_eq!(link(pick_variant(later, 2)), "low-2");
        assert!(find_variant(list(json!([{"codec": "mp3", "bitrateInKbps": 64}])), &key).is_none());
    }

    #[test]
    fn direct_mp3_keeps_host_path_and_ts() {
        let xml = "<download-info><host>storage.mds.yandex.net</host><path>/x/y</path><ts>1700000000</ts><s>abc</s></download-info>";
        let url = direct_mp3(xml).unwrap();
        assert!(url.starts_with("https://storage.mds.yandex.net/get-mp3/"), "{url}");
        assert!(url.ends_with("/1700000000/x/y"), "{url}");
        assert_eq!(url, direct_mp3(xml).unwrap());
    }

    #[test]
    fn open_from_keeps_streaming_past_timeout() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut sock, _) = server.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 256];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 { break; }
                request.extend_from_slice(&buf[..n]);
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n").unwrap();
            for b in b"abcdef" {
                std::thread::sleep(Duration::from_millis(80));
                sock.write_all(&[*b]).unwrap();
                sock.flush().unwrap();
            }
        });
        let api = Api::local_server_with_stream_timeout(format!("http://{addr}"), Duration::from_millis(150));
        let mut resp = api.open_from(&format!("http://{addr}/track.flac"), 0).unwrap();
        let mut body = Vec::new();
        resp.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"abcdef");
        h.join().unwrap();
    }

    #[test]
    fn open_from_times_out_when_stream_stalls() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut sock, _) = server.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 256];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 { break; }
                request.extend_from_slice(&buf[..n]);
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n").unwrap();
            sock.write_all(b"a").unwrap();
            sock.flush().unwrap();
            std::thread::sleep(Duration::from_millis(500));
            let _ = sock.write_all(b"bcdef");
        });
        let api = Api::local_server_with_stream_timeout(format!("http://{addr}"), Duration::from_millis(150));
        let mut resp = api.open_from(&format!("http://{addr}/track.flac"), 0).unwrap();
        let mut first = [0u8; 1];
        resp.read_exact(&mut first).unwrap();
        assert_eq!(&first, b"a");
        let mut rest = [0u8; 5];
        let started = std::time::Instant::now();
        assert!(resp.read(&mut rest).is_err());
        assert!(started.elapsed() < Duration::from_millis(450));
        h.join().unwrap();
    }

    /// Сервер, который отвечает заготовленными ответами и записывает заголовок Range.
    fn serve(replies: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead, BufReader, Write};
        let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            replies.into_iter().map(|reply| {
                let (mut client, _) = server.accept().unwrap();
                let lines = BufReader::new(&client).lines().map(Result::unwrap).take_while(|l| !l.is_empty());
                let range = lines.filter_map(|l| Some(l.to_lowercase().strip_prefix("range: ")?.to_string())).last().unwrap_or_default();
                client.write_all(reply.as_bytes()).unwrap();
                range
            }).collect()
        });
        (base, asked)
    }

    #[test]
    fn interrupted_download_continues_unless_the_file_changed() {
        let full = |body: &str, len: usize| format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}");
        let rest = |body: &str, total: usize| {
            format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/{total}\r\nContent-Length: 3\r\nConnection: close\r\n\r\n{body}")
        };
        let path = std::env::temp_dir().join(format!("yamusic-partial-{}", std::process::id()));
        let stop = std::sync::atomic::AtomicBool::new(false);
        for (second, third, expected) in [(rest("def", 6), None, "abcdef"), (rest("xyz", 9), Some(full("other!", 6)), "other!")] {
            let replies: Vec<_> = [full("abc", 6), second].into_iter().chain(third).collect();
            let count = replies.len();
            let (base, asked) = serve(replies);
            let api = Api::local_server(base.clone());
            let mut part = Partial::default();
            assert!(api.download_to(&base, &path, &mut part, &stop).is_err());
            assert_eq!(api.download_to(&base, &path, &mut part, &stop).unwrap(), 6);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
            assert_eq!(asked.join().unwrap(), ["", "bytes=3-", ""][..count]);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_new_version_of_the_same_size_is_downloaded_from_the_start() {
        let reply = |status: &str, tag: &str, extra: &str, body: &str, len: usize| {
            format!("HTTP/1.1 {status}\r\n{tag}{extra}Content-Length: {len}\r\nConnection: close\r\n\r\n{body}")
        };
        let range = "Content-Range: bytes 3-5/6\r\n";
        let path = std::env::temp_dir().join(format!("yamusic-etag-{}", std::process::id()));
        let stop = std::sync::atomic::AtomicBool::new(false);
        // Слабая метка те же байты не обещает, и по ней версии не сверяют.
        for (first, second, is_same) in [
            ("ETag: \"a\"\r\n", "ETag: \"a\"\r\n", true),
            ("ETag: \"a\"\r\n", "ETag: \"b\"\r\n", false),
            ("ETag: \"a\"\r\n", "", false),
            ("ETag: W/\"a\"\r\n", "ETag: W/\"b\"\r\n", true),
        ] {
            let mut replies = vec![reply("200 OK", first, "", "abc", 6), reply("206 Partial Content", second, range, "def", 3)];
            if !is_same {
                replies.push(reply("200 OK", second, "", "other!", 6));
            }
            let (base, asked) = serve(replies);
            let (api, mut part) = (Api::local_server(base.clone()), Partial::default());
            assert!(api.download_to(&base, &path, &mut part, &stop).is_err());
            assert_eq!(api.download_to(&base, &path, &mut part, &stop).unwrap(), 6);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), if is_same { "abcdef" } else { "other!" }, "{first}{second}");
            asked.join().unwrap();
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn two_temporary_refusals_of_a_link_stay_temporary() {
        let refuse = |status: &str| format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        for (first, second, is_passing) in [
            ("503 Service Unavailable", "429 Too Many Requests", true),
            ("503 Service Unavailable", "404 Not Found", false),
        ] {
            let (base, asked) = serve(vec![refuse(first), refuse(second)]);
            let err = Api::local_server(base).mp3_url("7", 0, &|| false).err().unwrap();
            assert_eq!(is_temporary(&err), is_passing, "{err}");
            asked.join().unwrap();
        }
        let (base, asked) = serve(vec![refuse("503 Service Unavailable")]);
        // Трек пролистали, пока ждали первый ответ: второго запроса уже нет.
        assert_eq!(Api::local_server(base).mp3_url("7", 0, &|| true).err().as_deref(), Some(STOPPED));
        asked.join().unwrap();
        // Остановили перед третьим запросом: ответ тот же, без текста прежних отказов.
        let variants = r#"{"result":[{"codec":"mp3","bitrateInKbps":320,"downloadInfoUrl":"https://storage.mds.yandex.net/1"}]}"#;
        let found = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{variants}", variants.len());
        let (base, asked) = serve(vec![refuse("503 Service Unavailable"), found]);
        let checks = std::cell::Cell::new(0);
        let is_stopped = || checks.replace(checks.get() + 1) > 0;
        assert_eq!(Api::local_server(base).mp3_url("7", 0, &is_stopped).err().as_deref(), Some(STOPPED));
        asked.join().unwrap();
    }

    #[test]
    fn lost_network_is_not_an_empty_page() {
        let page = Optional::default();
        assert!(page.part(Err("сеть: обрыв".into())).is_err());
        assert!(page.part(Err("HTTP 404 Not Found: ".into())).is_ok_and(|v| v.root().is_null()));
        assert!(!page.is_unsure(), "404 не пройдёт и через минуту");
        assert!(page.part(Err("HTTP 502 Bad Gateway: ".into())).is_ok_and(|v| v.root().is_null()));
        assert!(page.is_unsure());
    }

    #[test]
    fn request_timeout_and_user_agent_apply_without_client_timeout() {
        use std::io::{BufRead, BufReader, Write};
        let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut s1, _) = server.accept().unwrap();
            let ua = BufReader::new(&s1)
                .lines()
                .map(Result::unwrap)
                .take_while(|l| !l.is_empty())
                .find_map(|l| l.to_lowercase().strip_prefix("user-agent: ").map(str::to_owned));
            s1.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
            // Второй запрос подвисает: должен оборваться по таймауту запроса.
            let (_s2, _) = server.accept().unwrap();
            std::thread::sleep(Duration::from_millis(400));
            ua
        });
        let mut api = Api::local_server(format!("http://{addr}"));
        api.timeout = Duration::from_millis(120);
        let (status, body) = api.send_text(api.http.get(format!("http://{addr}/ok"))).unwrap();
        assert_eq!((status, body.as_str()), (reqwest::StatusCode::OK, "ok"));
        let started = std::time::Instant::now();
        assert!(api.send_text(api.http.get(format!("http://{addr}/slow"))).is_err());
        assert!(started.elapsed() < Duration::from_millis(350));
        assert_eq!(h.join().unwrap().as_deref(), Some("yandex-music-api"));
    }

    #[test]
    fn send_raw_marks_captive_portal_html_as_temporary() {
        let html = "<html><body>Sign in to Wi-Fi</body></html>";
        let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len());
        let (base, asked) = serve(vec![reply]);
        let api = Api::local_server(base);
        let err = api.get_raw("/landing/skeleton/main").err().unwrap();
        assert!(is_temporary(&err), "portal error must be temporary: {err}");
        assert_eq!(for_screen(&err), "Wi-Fi просит войти в сеть");
        let page = Optional::default();
        assert!(page.part(Err(err)).is_ok());
        assert!(page.is_unsure());
        asked.join().unwrap();
    }
}
