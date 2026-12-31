//! Вход по коду, выход и всё, что начинается вместе с аккаунтом.

use super::*;
use std::sync::atomic::AtomicU64;

static LOGINS: AtomicU64 = AtomicU64::new(0);

/// Один вход в аккаунт. Ответ, запрошенный до выхода, новому аккаунту показывать нельзя.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Session(u64);

impl Session {
    pub fn now() -> Self {
        Self(LOGINS.load(Ordering::Relaxed))
    }

    /// Всё, что запросили раньше, больше не нужно.
    fn renew() -> Self {
        Self(LOGINS.fetch_add(1, Ordering::Relaxed) + 1)
    }

    pub fn is_current(self) -> bool {
        self == Self::now()
    }

    /// Выполнить в UI-потоке, если аккаунт всё ещё тот же.
    pub fn post(self, f: impl FnOnce() + Send + 'static) {
        let _ = slint::invoke_from_event_loop(move || {
            if self.is_current() {
                f();
            }
        });
    }
}

/// Выполнить в фоне строго по очереди: лайк и его отмена не должны обогнать друг друга.
pub(crate) fn in_order(job: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::spawn(move || rx.into_iter().for_each(|job| job()));
        tx
    });
    let _ = queue.send(Box::new(job));
}

pub(super) static PLUS_WARNED: AtomicBool = AtomicBool::new(false);

/// Предупредить один раз за сессию, если нет подписки Яндекс Плюс.
pub(crate) fn warn_no_plus(s: &yamusic_core::player::Shared) {
    if s.status == Status::Ready && !s.has_plus && !PLUS_WARNED.swap(true, Ordering::Relaxed) {
        toast(tr!("Нет активной подписки Яндекс Плюс — сервер отдаёт рекламу вместо треков"));
    }
}

pub(super) fn logged_in(ui: &App, token: &str, player: &Player) {
    Session::renew();
    let api = Arc::new(Api::new(token));
    let images = IMAGES.with(|i| i.clone());
    home::start(ui, api.clone(), images.clone());
    pages::start(ui, api.clone(), player.clone());
    now::start(ui, api.clone(), images);
    let p = player.clone();
    let a = api.clone();
    ui.global::<Now>().on_download(move || {
        let s = p.state();
        if let Some(t) = s.track.clone() {
            download::start(a.clone(), std::path::Path::new(""), yamusic_core::data::save::Naming::Plain, vec![t]);
            warn_no_plus(&s);
        }
    });
    profile::start(ui, api);
    ui.set_logged_in(true);
}

pub(super) fn logout(ui: &App, player: &Player) {
    // Отменяем прошлую сессию до очистки диска, чтобы фоновые потоки профиля не переписали файлы.
    Session::renew();
    PLUS_WARNED.store(false, Ordering::Relaxed);
    player.send(Cmd::Logout);
    Config::update(|c| {
        if let Some(token) = c.token.clone() {
            std::thread::spawn(move || {
                if let Err(e) = auth::revoke(&token) {
                    log(format!("выход: токен не отозван: {e}"));
                }
            });
        }
        c.forget_token();
        c.forget_refresh();
        c.token_expires = None;
        c.uid.clear();
    });
    yamusic_core::data::replies::clear();
    yamusic_core::data::images::clear_disk();
    IMAGES.with(|i| i.reset());
    pages::clear();
    profile::clear(ui);
    home::clear(ui);
    now::clear(ui);
    ui.set_started(false);
    ui.set_tab(0);
    let pages = ui.global::<Pages>();
    pages.set_shown(false);
    pages.set_page(PPage::default());
    pages.set_viewer_open(false);
    pages.set_viewer(slint::Image::default());
    start_login(ui, player.clone());
}

/// Вход по коду: показать код, открыть ya.ru/device, ждать подтверждения в фоне.
pub(super) fn start_login(ui: &App, player: Player) {
    // Новая попытка входа отменяет прежнюю: её поток увидит чужую сессию и закончит.
    let session = Session::renew();
    ui.set_logged_in(false);
    ui.set_login_failed(false);
    ui.set_login_code("".into());
    ui.set_login_hint(tr!("Получаем код…").into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let set = |code: String, hint: String| {
            let weak = weak.clone();
            session.post(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_login_failed(code.is_empty());
                    ui.set_login_code(code.into());
                    ui.set_login_hint(hint.into());
                }
            });
        };
        let code = match auth::device_code(env!("APP_NAME"), sys::hostname().as_deref()) {
            Ok(c) => c,
            Err(e) => {
                log(format!("код для входа: {e}"));
                return set(String::new(), tr!("Не удалось получить код: {why}", why = api::for_screen(&e)));
            }
        };
        set(code.user_code.clone(), tr!("Откройте ya.ru/device и введите этот код. Можно на этом же телефоне.").into());
        let mut interval = code.interval;
        let deadline = std::time::Instant::now() + Duration::from_secs(code.expires_in);
        while std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_secs(interval));
            if !session.is_current() {
                return;
            }
            match auth::poll(&code.device_code) {
                auth::Poll::Pending => {}
                auth::Poll::SlowDown => interval += auth::SLOWER,
                auth::Poll::Failed(e) => return set(String::new(), e),
                auth::Poll::Done(token) => {
                    // Пока ждали ответ, вход могли начать заново.
                    if !session.is_current() {
                        return;
                    }
                    Config::update(|c| {
                        c.token = Some(token.access.clone());
                        c.refresh_token = token.refresh;
                        c.token_expires = token.expires_in.map(|s| config::now_secs() + s);
                        c.uid.clear();
                    });
                    player.send(Cmd::Login(token.access.clone()));
                    let weak = weak.clone();
                    let player = player.clone();
                    session.post(move || {
                        if let Some(ui) = weak.upgrade() {
                            logged_in(&ui, &token.access, &player);
                        }
                    });
                    return;
                }
            }
        }
        set(String::new(), tr!("Код истёк. Получите новый.").into());
    });
}
