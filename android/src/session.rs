//! Вход по коду, выход и всё, что начинается вместе с аккаунтом.

use super::*;

pub(super) static PLUS_WARNED: AtomicBool = AtomicBool::new(false);

/// Предупредить один раз за сессию, если нет подписки Яндекс Плюс.
pub(crate) fn warn_no_plus(s: &yamusic_core::player::Shared) {
    if s.status == Status::Ready && !s.has_plus && !PLUS_WARNED.swap(true, Ordering::Relaxed) {
        toast("Нет активной подписки Яндекс Плюс — сервер отдаёт рекламу вместо треков");
    }
}

pub(super) fn logged_in(ui: &App, token: &str, player: &Player) {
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
    pages::clear();
    profile::clear(ui);
    ui.set_tab(0);
    ui.global::<Pages>().set_shown(false);
    start_login(ui, player.clone());
}

/// Вход по коду: показать код, открыть ya.ru/device, ждать подтверждения в фоне.
pub(super) fn start_login(ui: &App, player: Player) {
    ui.set_logged_in(false);
    ui.set_login_code("".into());
    ui.set_login_hint("Получаем код…".into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let set = |code: String, hint: String| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_login_code(code.into());
                    ui.set_login_hint(hint.into());
                }
            });
        };
        let code = match auth::device_code(env!("APP_NAME"), sys::hostname().as_deref()) {
            Ok(c) => c,
            Err(e) => return set(String::new(), format!("Не удалось получить код: {e}")),
        };
        set(code.user_code.clone(), "Откройте ya.ru/device и введите этот код. Можно на этом же телефоне.".into());
        let mut interval = code.interval;
        let deadline = std::time::Instant::now() + Duration::from_secs(code.expires_in);
        while std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_secs(interval));
            match auth::poll(&code.device_code) {
                auth::Poll::Pending => {}
                auth::Poll::SlowDown => interval += auth::SLOWER,
                auth::Poll::Failed(e) => return set(String::new(), e),
                auth::Poll::Done(token) => {
                    Config::update(|c| {
                        c.token = Some(token.access.clone());
                        c.refresh_token = token.refresh;
                        c.token_expires = token.expires_in.map(|s| config::now_secs() + s);
                        c.uid.clear();
                    });
                    player.send(Cmd::Login(token.access.clone()));
                    let weak = weak.clone();
                    let player = player.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            logged_in(&ui, &token.access, &player);
                        }
                    });
                    return;
                }
            }
        }
        set(String::new(), "Код истёк. Откройте приложение заново.".into());
    });
}
