//! Профиль и настройки.

use crate::{covers, original, sys, App, Prof, T};
use crate::session::Session;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;
use yamusic_core::api::{self, Api};
use yamusic_core::audio::eq;
use yamusic_core::config::{log, Config};
use yamusic_core::data::edits::Edits;
use yamusic_core::player::{Cmd, Player};
use yamusic_core::update::{self, AppInfo};

const APP: AppInfo<'static> = AppInfo {
    name: env!("CARGO_PKG_NAME"),
    version: env!("APP_VERSION"),
    repository: env!("CARGO_PKG_REPOSITORY"),
};

const UPDATE_DELAY: Duration = Duration::from_secs(15);
const EQ_SAVE_DELAY: Duration = Duration::from_millis(300);

const SUPPORT_CHAT: &str =
    "https://yandex.ru/chat?context=%7B%22entrypoint%22%3A%22web_desktop%22%7D#/user/ee219503-b69b-9484-405b-6877a510e13c";

thread_local! {
    static API: RefCell<Option<Arc<Api>>> = const { RefCell::new(None) };
    static RELEASE_PAGE: RefCell<String> = const { RefCell::new(String::new()) };
    /// «Меньше ИИ», о котором сервер ещё не ответил.
    static LESS_AI: RefCell<Edits<(), bool>> = RefCell::default();
    static PICTURES_ASKED: Cell<bool> = const { Cell::new(false) };
    /// Кэш настроек в UI-потоке, чтобы клики не читали и не `sync_all()` config.json на кадре.
    static UI_CFG: RefCell<Config> = RefCell::new(Config::default());
    static EQ_TIMER: slint::Timer = slint::Timer::default();
}

static CFG_TX: std::sync::OnceLock<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>> = std::sync::OnceLock::new();
static CFG_PENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Отложенные полосы эквалайзера доступны и из UI-потока, и из `MediaService.onTaskRemoved`.
static EQ_PENDING: std::sync::Mutex<Option<[f32; 10]>> = std::sync::Mutex::new(None);
/// Сериализует запись и очистку `profile.json` и `profile-avatar.img` между фоном и `logout()`.
static PROFILE_IO: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Записать правку `config.json` по порядку в отдельном потоке, не тормозя `sync_all()` поток окна.
pub fn save_config_async(f: impl FnOnce(&mut Config) + Send + 'static) {
    use std::sync::atomic::Ordering;
    let tx = CFG_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let _ = std::thread::Builder::new().name("cfg".into()).spawn(move || {
            while let Ok(job) = rx.recv() {
                job();
            }
        });
        tx
    });
    CFG_PENDING.fetch_add(1, Ordering::Release);
    if tx
        .send(Box::new(move || {
            Config::update(f);
            CFG_PENDING.fetch_sub(1, Ordering::Release);
        }))
        .is_err()
    {
        CFG_PENDING.fetch_sub(1, Ordering::Release);
    }
}

/// Отправить отложенную правку ползунков эквалайзера в очередь записи.
pub fn flush_pending_eq() {
    if let Some(gains) = EQ_PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        save_config_async(move |c| (c.eq_preset, c.eq_gains) = (0, gains));
    }
}

/// Дождаться завершения всех поставленных в очередь записей `config.json` не дольше `timeout`.
pub fn flush_config(timeout: Duration) {
    if CFG_PENDING.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return;
    }
    let Some(tx) = CFG_TX.get() else { return };
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(0);
    if tx.send(Box::new(move || { let _ = done_tx.send(()); })).is_ok() {
        let _ = done_rx.recv_timeout(timeout);
    }
}

/// Ленивая загрузка превью тем в фоне при открытии настроек: в размер 64 dp и через `DiscardableImage`.
fn load_pictures_async(ui: &App) {
    if PICTURES_ASKED.with(|asked| asked.replace(true)) {
        return;
    }
    let px = (64.0 * ui.window().scale_factor()).round().max(64.0) as u32;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let Some(mut apk) = original::Apk::open_density_split() else {
            log("сплит с картинками оригинала не найден");
            return;
        };
        let mut load = |name: &str| -> Option<(yamusic_core::data::images::RgbaImage, Arc<[u8]>)> {
            let raw: Arc<[u8]> = apk.raster(name)?.into();
            let img = yamusic_core::data::images::decode(&raw, px)?;
            Some((img, raw))
        };
        let pics = [load("system_theme"), load("light_theme"), load("dark_theme")];
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let p = ui.global::<Prof>();
            let [sys, light, dark] = pics.map(|pic| pic.map(|(img, raw)| covers::encoded_picture(&img, raw, px)).unwrap_or_default());
            p.set_theme_system(sys);
            p.set_theme_light(light);
            p.set_theme_dark(dark);
        });
    });
}

/// Настройки из config.json в интерфейс и плеер, кнопки экранов настроек.
pub fn bind(ui: &App, player: &Player) {
    let c = Config::load();
    UI_CFG.with(|cfg| *cfg.borrow_mut() = c.clone());
    let p = ui.global::<Prof>();
    p.set_theme(match c.theme.as_str() {
        "light" => 1,
        "dark" => 2,
        _ => 0,
    });
    p.set_wallpaper_colors(c.wallpaper_colors);
    p.set_haptics(c.haptics);
    apply_theme(ui);
    p.set_kids(!c.allow_explicit);
    p.set_to_end(c.add_to_end);
    p.set_wave_pace(c.wave_pace.into());
    p.set_wave_idle_pace(c.wave_idle_pace.into());
    p.set_cover_memory(c.cover_memory.into());
    p.set_whole_frames(c.whole_frames);
    tune(&c);
    p.set_crossfade(c.crossfade_secs > 0);
    p.set_updates(c.check_updates);
    p.set_eq_on(c.eq_on);
    p.set_eq_preset(c.eq_preset.min(eq::PRESETS.len() - 1) as i32);
    p.set_eq_gains(gains_model(&c.eq_gains));
    let names: Vec<SharedString> = eq::PRESETS.iter().map(|(n, _)| (*n).into()).collect();
    p.set_eq_presets(ModelRc::from(Rc::new(VecModel::from(names))));
    p.set_version(env!("APP_VERSION").into());
    api::ALLOW_EXPLICIT.store(c.allow_explicit, Relaxed);
    api::ADD_TO_END.store(c.add_to_end, Relaxed);
    player.send(Cmd::AllowExplicit(c.allow_explicit));
    player.send(Cmd::Crossfade(c.crossfade()));
    player.eq.set(c.eq_on, c.eq_preamp, &c.eq_gains);
    let preamp = c.eq_preamp;
    if c.check_updates {
        // Не раньше, чем загрузится первый экран: спешить с проверкой некуда.
        let weak = ui.as_weak();
        slint::Timer::single_shot(UPDATE_DELAY, move || {
            // За это время проверку могли выключить.
            if let Some(ui) = weak.upgrade().filter(|ui| ui.global::<Prof>().get_updates()) {
                check_updates(&ui);
            }
        });
    }

    let weak = ui.as_weak();
    let pl = player.clone();
    p.on_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let p = ui.global::<Prof>();
        let new_theme = ["system", "light", "dark"][p.get_theme().clamp(0, 2) as usize];
        let new_wallpaper = p.get_wallpaper_colors();
        let haptics = p.get_haptics();
        let allow = !p.get_kids();
        let add_to_end = p.get_to_end();
        let wave_pace = p.get_wave_pace().clamp(0, 3) as u8;
        let wave_idle_pace = p.get_wave_idle_pace().clamp(0, 3) as u8;
        let cover_memory = p.get_cover_memory().clamp(0, 2) as u8;
        let whole_frames = p.get_whole_frames();
        let want_crossfade = p.get_crossfade();
        let want_updates = p.get_updates();

        let (theme_changed, allow_changed, crossfade_changed, start_updates, crossfade, crossfade_dur) = UI_CFG.with(|cfg| {
            let mut c = cfg.borrow_mut();
            let theme_changed = c.theme != new_theme || c.wallpaper_colors != new_wallpaper;
            let allow_changed = allow != c.allow_explicit;
            c.theme = new_theme.into();
            c.wallpaper_colors = new_wallpaper;
            c.haptics = haptics;
            c.allow_explicit = allow;
            c.add_to_end = add_to_end;
            c.wave_pace = wave_pace;
            c.wave_idle_pace = wave_idle_pace;
            c.cover_memory = cover_memory;
            c.whole_frames = whole_frames;
            tune(&c);
            let crossfade = if want_crossfade { c.crossfade_len() } else { 0 };
            let crossfade_changed = crossfade != c.crossfade_secs;
            c.crossfade_secs = crossfade;
            let start_updates = want_updates && !c.check_updates;
            c.check_updates = want_updates;
            (theme_changed, allow_changed, crossfade_changed, start_updates, crossfade, c.crossfade())
        });
        if theme_changed {
            apply_theme(&ui);
        }
        if allow_changed {
            api::ALLOW_EXPLICIT.store(allow, Relaxed);
            pl.send(Cmd::AllowExplicit(allow));
        }
        if crossfade_changed {
            pl.send(Cmd::Crossfade(crossfade_dur));
        }
        api::ADD_TO_END.store(add_to_end, Relaxed);
        if start_updates {
            check_updates(&ui);
        }
        let theme = new_theme.to_string();
        save_config_async(move |c| {
            c.theme = theme;
            c.wallpaper_colors = new_wallpaper;
            c.haptics = haptics;
            c.allow_explicit = allow;
            c.add_to_end = add_to_end;
            c.wave_pace = wave_pace;
            c.wave_idle_pace = wave_idle_pace;
            c.cover_memory = cover_memory;
            c.whole_frames = whole_frames;
            c.crossfade_secs = crossfade;
            c.check_updates = want_updates;
        });
    });

    let weak = ui.as_weak();
    p.on_less_ai_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let on = ui.global::<Prof>().get_less_ai();
        api::LESS_AI.store(on, Relaxed);
        let Some(api) = API.with(|a| a.borrow().clone()) else { return };
        let number = LESS_AI.with(|e| e.borrow_mut().start(&(), !on, on));
        let (weak, session) = (ui.as_weak(), Session::now());
        crate::session::in_order(move || {
            let sent = api.set_account_setting("aiContentReductionEnabled", if on { "true" } else { "false" });
            let accepted = sent.inspect_err(|e| log(format!("меньше ИИ: {e}"))).is_ok();
            session.post(move || {
                let back = LESS_AI.with(|e| e.borrow_mut().finish(&(), number, on, accepted));
                let Some((ui, saved)) = weak.upgrade().zip(back) else { return };
                show_less_ai(&ui, saved);
                crate::toast("Настройка не сохранилась");
            });
        });
    });

    let (weak, pl) = (ui.as_weak(), player.clone());
    p.on_eq_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let p = ui.global::<Prof>();
        let eq_on = p.get_eq_on();
        let eq_gains = shown_gains(&p);
        let eq_preamp = UI_CFG.with(|cfg| {
            let mut c = cfg.borrow_mut();
            c.eq_on = eq_on;
            c.eq_gains = eq_gains;
            c.eq_preamp
        });
        pl.eq.set(eq_on, eq_preamp, &eq_gains);
        save_config_async(move |c| {
            c.eq_on = eq_on;
            c.eq_gains = eq_gains;
        });
    });

    let (weak, pl) = (ui.as_weak(), player.clone());
    p.on_eq_band(move |i, v| {
        let Some(ui) = weak.upgrade() else { return };
        let p = ui.global::<Prof>();
        let model = p.get_eq_gains();
        let i = i.max(0) as usize;
        let gain = (v * 2.0).round() / 2.0;
        if model.row_data(i).is_none_or(|old| old == gain) {
            return;
        }
        model.set_row_data(i, gain);
        p.set_eq_preset(0);
        let gains = shown_gains(&p);
        UI_CFG.with(|cfg| {
            let mut c = cfg.borrow_mut();
            c.eq_preset = 0;
            c.eq_gains = gains;
        });
        pl.eq.set(p.get_eq_on(), preamp, &gains);
        // Ползунок шлёт десятки значений в секунду, а на диск нужно последнее.
        *EQ_PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(gains);
        EQ_TIMER.with(|timer| timer.start(slint::TimerMode::SingleShot, EQ_SAVE_DELAY, flush_pending_eq));
    });

    let (weak, pl) = (ui.as_weak(), player.clone());
    p.on_eq_pick(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let i = (i.max(0) as usize).min(eq::PRESETS.len() - 1);
        // Отложенная запись ползунка затёрла бы пресет.
        *EQ_PENDING.lock().unwrap_or_else(|e| e.into_inner()) = None;
        EQ_TIMER.with(|timer| timer.stop());
        let mut gains = shown_gains(&ui.global::<Prof>());
        // «Своя настройка» оставляет то, что накручено руками.
        if i > 0 {
            gains = eq::PRESETS[i].1;
        }
        let (eq_on, eq_preamp) = UI_CFG.with(|cfg| {
            let mut c = cfg.borrow_mut();
            c.eq_preset = i;
            c.eq_gains = gains;
            (c.eq_on, c.eq_preamp)
        });
        let p = ui.global::<Prof>();
        p.set_eq_preset(i as i32);
        p.set_eq_gains(gains_model(&gains));
        pl.eq.set(eq_on, eq_preamp, &gains);
        save_config_async(move |c| {
            c.eq_preset = i;
            c.eq_gains = gains;
        });
    });

    let weak = ui.as_weak();
    p.on_settings_opened(move || {
        if let Some(ui) = weak.upgrade() {
            load_pictures_async(&ui);
        }
    });

    p.on_link(|id| {
        let url = match id.as_str() {
            "plus" => "https://plus.yandex.ru/my".to_string(),
            "support" => SUPPORT_CHAT.into(),
            "account" => "https://id.yandex.ru/personal".into(),
            "help" => "https://yandex.ru/support/music-app-android/".into(),
            "donate" => "https://pay.cloudtips.ru/p/befb620d".into(),
            "terms" => "https://yandex.ru/legal/music_mobile_agreement/".into(),
            "privacy" => "https://yandex.ru/legal/confidential/".into(),
            "recommendations" => "https://music.yandex.ru/legal/recommendations/ru/#music".into(),
            "components" => env!("CARGO_PKG_REPOSITORY").into(),
            "update" => RELEASE_PAGE.with(|r| r.borrow().clone()),
            _ => return,
        };
        if !url.is_empty() {
            sys::open_url(&url);
        }
    });
}

/// «Тонкая настройка»: сколько памяти тратить и как рисовать.
fn tune(c: &Config) {
    crate::IMAGES.with(|i| i.set_memory(c.cover_memory));
    i_slint_renderer_skia::set_whole_frames(c.whole_frames);
}

/// Кэш имени, логина и URL аватара, чтобы иконка профиля появлялась с диска до ответа сети.
#[derive(Default, Clone, PartialEq, Eq)]
struct CachedProfile {
    name: String,
    login: String,
    avatar: String,
}

fn profile_cache_path() -> std::path::PathBuf {
    yamusic_core::config::dir().join("profile.json")
}

fn profile_avatar_path() -> std::path::PathBuf {
    yamusic_core::config::dir().join("profile-avatar.img")
}

fn remove_with_tmp(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let _ = std::fs::remove_file(std::path::PathBuf::from(tmp));
}

fn load_cached_profile(path: &std::path::Path) -> CachedProfile {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return CachedProfile::default();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return CachedProfile::default();
    };
    let str_field = |k: &str| v.get(k).and_then(|s| s.as_str()).unwrap_or("").to_string();
    CachedProfile { name: str_field("name"), login: str_field("login"), avatar: str_field("avatar") }
}

fn save_cached_profile(path: &std::path::Path, profile: &CachedProfile) {
    let payload = serde_json::json!({
        "name": profile.name,
        "login": profile.login,
        "avatar": profile.avatar,
    });
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = yamusic_core::config::replace_file(path, &bytes);
    }
}

fn save_cached_profile_guarded(path: &std::path::Path, profile: &CachedProfile, session: Session) {
    let _guard = PROFILE_IO.lock().unwrap();
    if !session.is_current() {
        return;
    }
    save_cached_profile(path, profile);
}

fn save_cached_avatar_guarded(path: &std::path::Path, bytes: &[u8], session: Session) {
    let _guard = PROFILE_IO.lock().unwrap();
    if !session.is_current() {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = yamusic_core::config::replace_file(path, bytes);
}

fn remove_cached_avatar_guarded(path: &std::path::Path, session: Session) {
    let _guard = PROFILE_IO.lock().unwrap();
    if !session.is_current() {
        return;
    }
    remove_with_tmp(path);
}

fn post_avatar_bytes(weak: &slint::Weak<App>, bytes: Vec<u8>, session: Session) {
    let Some(img) = yamusic_core::data::images::decode(&bytes, 160) else { return };
    let raw: Arc<[u8]> = bytes.into();
    let weak = weak.clone();
    session.post(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<Prof>().set_avatar(covers::encoded_picture(&img, raw, 160));
        }
    });
}

/// Имя, логин, аватар и «Меньше ИИ» вошедшего аккаунта.
pub fn start(ui: &App, api: Arc<Api>) {
    API.with(|a| *a.borrow_mut() = Some(api.clone()));
    let weak = ui.as_weak();
    let session = Session::now();
    let cache_path = profile_cache_path();
    let avatar_path = profile_avatar_path();
    let cached = {
        let _guard = PROFILE_IO.lock().unwrap();
        load_cached_profile(&cache_path)
    };
    {
        let p = ui.global::<Prof>();
        if !cached.name.is_empty() {
            p.set_name(cached.name.as_str().into());
        }
        if !cached.login.is_empty() {
            p.set_login(cached.login.as_str().into());
        }
    }
    let last_cached = std::sync::Mutex::new(cached.clone());
    let avatar_synced = std::sync::atomic::AtomicBool::new(false);
    std::thread::spawn(move || {
        // Сначала показываем аватар с диска, чтобы он появлялся мгновенно и работал в офлайне.
        let disk_avatar = if !cached.avatar.is_empty() && session.is_current() {
            let bytes = {
                let _guard = PROFILE_IO.lock().unwrap();
                session.is_current().then(|| std::fs::read(&avatar_path).ok()).flatten()
            };
            if let Some(bytes) = bytes.filter(|b| !b.is_empty()) {
                post_avatar_bytes(&weak, bytes.clone(), session);
                Some(bytes)
            } else {
                None
            }
        } else {
            None
        };
        let shown_avatar = std::sync::Mutex::new(disk_avatar);

        crate::online::retry(|_| {
            if !session.is_current() {
                return true;
            }
            let refused = Cell::new(false);
            let note = |e: &String| {
                log(format!("профиль: {e}"));
                refused.set(refused.get() || api::is_auth_error(e));
            };
            let about = api.about().inspect_err(note).ok();
            let login = api.account().inspect_err(note).ok().map(|a| a.login);
            let settings = api.account_settings().inspect_err(note).ok();
            // Токен отозван: просить снова незачем.
            let ready = refused.get() || about.is_some() && login.is_some() && settings.is_some();
            let avatar_changed = {
                let mut prev = last_cached.lock().unwrap();
                let mut next = prev.clone();
                if let Some(ref l) = login {
                    next.login = l.clone();
                }
                let mut changed_avatar = false;
                if let Some((ref name, ref avatar)) = about {
                    next.name = name.clone();
                    let url = avatar.clone().unwrap_or_default();
                    changed_avatar = url != prev.avatar;
                    next.avatar = url;
                }
                if next != *prev && session.is_current() {
                    save_cached_profile_guarded(&cache_path, &next, session);
                    *prev = next;
                }
                changed_avatar
            };
            let avatar_url = about.as_ref().and_then(|(_, avatar)| avatar.clone());
            let avatar_removed = about.as_ref().is_some_and(|(_, avatar)| avatar.is_none());
            let name = about.map(|(name, _)| name);
            if avatar_removed {
                remove_cached_avatar_guarded(&avatar_path, session);
                *shown_avatar.lock().unwrap() = None;
                avatar_synced.store(true, Relaxed);
            }
            let ui_weak = weak.clone();
            session.post(move || {
                let Some(ui) = ui_weak.upgrade() else { return };
                let p = ui.global::<Prof>();
                if let Some(login) = login {
                    p.set_login(login.into());
                }
                let on = settings.and_then(|v| v.get("aiContentReductionEnabled").and_then(|b| b.as_bool()));
                // Переключатель уже тронули: ответ, запрошенный раньше, его не отменяет.
                if let Some(on) = on.filter(|_| LESS_AI.with(|e| e.borrow().untouched())) {
                    show_less_ai(&ui, on);
                }
                if let Some(name) = name {
                    p.set_name(name.into());
                    if avatar_removed {
                        p.set_avatar(Image::default());
                    }
                }
            });
            if let Some(url) = avatar_url {
                if avatar_changed || !avatar_synced.load(Relaxed) {
                    let hi_url = url.replace("islands-retina-50", "islands-200");
                    match yamusic_core::data::images::load(&hi_url, Duration::from_secs(15)) {
                        Ok(bytes) if session.is_current() => {
                            avatar_synced.store(true, Relaxed);
                            let mut prev = shown_avatar.lock().unwrap();
                            if prev.as_deref() != Some(bytes.as_slice()) {
                                save_cached_avatar_guarded(&avatar_path, &bytes, session);
                                *prev = Some(bytes.clone());
                                drop(prev);
                                post_avatar_bytes(&weak, bytes, session);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => log(format!("аватар: {e}")),
                    }
                }
            }
            ready
        })
    });
}

fn show_less_ai(ui: &App, on: bool) {
    api::LESS_AI.store(on, Relaxed);
    ui.global::<Prof>().set_less_ai(on);
}

/// Забыть аккаунт: профиль пустой до следующего входа.
pub fn clear(ui: &App) {
    API.with(|a| *a.borrow_mut() = None);
    {
        let _guard = PROFILE_IO.lock().unwrap();
        remove_with_tmp(&profile_cache_path());
        remove_with_tmp(&profile_avatar_path());
    }
    let p = ui.global::<Prof>();
    p.set_screen(0);
    p.set_name("".into());
    p.set_login("".into());
    p.set_avatar(Image::default());
    LESS_AI.with(|e| *e.borrow_mut() = Edits::default());
    show_less_ai(ui, false);
}

/// Тема экрана; «Как в системе» меняется и на ходу.
pub fn apply_theme(ui: &App) {
    let dark = match ui.global::<Prof>().get_theme() {
        1 => false,
        2 => true,
        _ => sys::night_mode(),
    };
    ui.global::<T>().set_dark(dark);
    crate::look::apply(ui, ui.global::<Prof>().get_wallpaper_colors());
}

/// Когда спросить о новой версии снова; `None`: ещё не спрашивали или ответ в пути. Часы системные:
/// остальные стоят, пока телефон спит.
static NEXT_CHECK: std::sync::Mutex<Option<std::time::SystemTime>> = std::sync::Mutex::new(None);

/// Приложение снова на экране. Процесс с музыкой живёт днями, и одной проверки при запуске мало.
pub fn check_updates_again(ui: &App) {
    let is_due = NEXT_CHECK.lock().unwrap().is_some_and(|at| std::time::SystemTime::now() >= at);
    if is_due && ui.global::<Prof>().get_updates() {
        check_updates(ui);
    }
}

fn check_updates(ui: &App) {
    *NEXT_CHECK.lock().unwrap() = None;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let found = update::check(APP);
        *NEXT_CHECK.lock().unwrap() = Some(std::time::SystemTime::now() + update::next_check());
        show_update(weak, found);
    });
}

fn show_update(weak: slint::Weak<App>, found: Result<Option<update::Release>, String>) {
    match found {
        Ok(Some(r)) => {
            let _ = slint::invoke_from_event_loop(move || {
                RELEASE_PAGE.with(|p| *p.borrow_mut() = r.page);
                let Some(ui) = weak.upgrade() else { return };
                ui.global::<Prof>().set_update(r.version.as_str().into());
                // Один раз на версию: дальше о ней напоминают настройки.
                let tell = UI_CFG.with(|cfg| {
                    let mut c = cfg.borrow_mut();
                    if c.told_update != r.version {
                        c.told_update = r.version.clone();
                        true
                    } else {
                        false
                    }
                });
                if tell {
                    crate::toast_update(&r.version);
                    let ver = r.version;
                    save_config_async(move |c| c.told_update = ver);
                }
            });
        }
        Ok(None) => {}
        Err(e) => log(format!("обновления: {e}")),
    }
}

/// Положение ползунков на экране: на диск оно попадает с задержкой.
fn shown_gains(p: &Prof) -> [f32; 10] {
    let model = p.get_eq_gains();
    std::array::from_fn(|band| model.row_data(band).unwrap_or_default())
}

fn gains_model(g: &[f32; 10]) -> ModelRc<f32> {
    ModelRc::from(Rc::new(VecModel::from(g.to_vec())))
}

#[cfg(test)]
#[test]
fn cached_profile_round_trips_and_recovers_from_corrupt_json() {
    let dir = std::env::temp_dir().join(format!("yamusic-prof-test-{}", std::process::id()));
    let path = dir.join("profile.json");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(load_cached_profile(&path) == CachedProfile::default());
    let want = CachedProfile {
        name: "Тест".into(),
        login: "tester".into(),
        avatar: "https://avatars.yandex.net/get-yapic/1/islands-retina-50".into(),
    };
    save_cached_profile(&path, &want);
    assert!(load_cached_profile(&path) == want);
    std::fs::write(&path, b"{not json").unwrap();
    assert!(load_cached_profile(&path) == CachedProfile::default());
    let _ = std::fs::remove_dir_all(&dir);
}
