//! Яндекс Музыка RS для Android: окно, системные вызовы и фон «Моей волны» поверх `yamusic-core`.

mod allocator;
mod blob;
mod branding;
mod covers;
mod download;
mod home;
mod look;
mod media;
mod mood;
mod now;
mod online;
mod original;
mod pages;
mod player_ui;
mod profile;
mod pulse;
mod rate;
mod session;
mod sys;
mod vector;
mod wave_audio;
mod wave_gl;

use branding::*;
use covers::Images;
use player_ui::*;
use pulse::Beat;
use session::*;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use yamusic_core::api::{self, auth, Api, Track};
use yamusic_core::config::{self, log, Config, Secrets};
use yamusic_core::data::assets;
use wave_gl::{install_wave, Scene};
use yamusic_core::player::{After, Cmd, ListKind, Player, Repeat, Shared, Source, Status};

slint::include_modules!();

static UI: std::sync::OnceLock<slint::Weak<App>> = std::sync::OnceLock::new();

const TOAST_TIME: Duration = Duration::from_secs(3);
/// Сообщение, на которое ещё нужно успеть нажать.
const TOAST_LINK_TIME: Duration = Duration::from_secs(10);

/// Короткое сообщение над мини-плеером, с любого потока.
pub fn toast(text: impl Into<String>) {
    show_toast(text.into(), false);
}

/// Вышла новая версия: нажатие открывает её страницу.
fn toast_update(version: &str) {
    show_toast(format!("Вышла версия {version}. Нажмите, чтобы скачать"), true);
}

fn show_toast(text: String, opens_update: bool) {
    let Some(weak) = UI.get().cloned() else { return };
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.global::<Now>().set_toast(text.into());
        ui.global::<Now>().set_toast_opens_update(opens_update);
        let weak = ui.as_weak();
        let time = if opens_update { TOAST_LINK_TIME } else { TOAST_TIME };
        TOAST.with(|t| {
            t.start(slint::TimerMode::SingleShot, time, move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<Now>().set_toast("".into());
                }
            })
        });
    });
}

thread_local! {
    static IMAGES: Images = Images::new();
    /// Когда убрать сообщение; новое сообщение начинает отсчёт заново.
    static TOAST: slint::Timer = slint::Timer::default();
    /// Открыта ли очередь: обложки нужны только тогда.
    static QUEUE_OPEN: Cell<bool> = const { Cell::new(false) };
    /// Последняя ошибка плеера, о которой уже сказали.
    static TOLD: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Окно не на экране.
    static HIDDEN: Cell<bool> = const { Cell::new(false) };
}

/// Открыт плеер: ползунок и строка песни идут плавно.
const POLL_PLAYER: Duration = Duration::from_millis(200);
/// В остальных местах от опроса зависят тонкая полоска трека и таймер сна.
const POLL_SLOW: Duration = Duration::from_secs(1);
/// Столько последних страниц остаётся в памяти при уходе в фон.
const BG_PAGES: usize = 4;

#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    // Slint ставит платформу раз на процесс: второе окно в живом процессе останется чёрным.
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        media::leave();
        // Не `exit`: тот разбирает память, а потоки звука ещё работают и падают. Окно Android откроет сам.
        unsafe extern "C" {
            fn _exit(code: i32) -> !;
        }
        // SAFETY: вызов ничего не трогает в процессе, система закрывает его целиком.
        unsafe { _exit(0) }
    }
    allocator::keep_nothing_big();
    sys::init(&app);
    rate::init(&app);
    config::init(config::resolve_app_dir(&sys::config_base()), sys::cache_base().join("yamusic-rs"), Secrets::noop());
    // cpal на Android сам берёт 44,1 кГц. Пока выход не на частоте микшера, sinc не запускается,
    // а систему слышно: она пересчитывает поток быстрым ресемплером.
    let rate = match sys::output_sample_rate() {
        Some(rate) => rate,
        None => {
            log("частота устройства не прочиталась, берём 48 кГц");
            48_000
        }
    };
    yamusic_core::audio::output::set_device_rate(rate);
    api::adaptive::set_metered_check(sys::is_metered);
    if let Err(e) = slint::android::init_with_event_listener(app, on_lifecycle) {
        log(format!("slint: {e}"));
        return;
    }
    if let Err(e) = run() {
        log(format!("окно: {e}"));
    }
}

/// Приложение скрыто или системе не хватает памяти: лишние обложки прочитаются с диска, когда
/// понадобятся, а освобождённое аллокатор сразу отдаёт системе.
fn on_lifecycle(event: &slint::android::android_activity::PollEvent<'_>) {
    use slint::android::android_activity::{MainEvent, PollEvent};
    match event {
        PollEvent::Main(MainEvent::Start) => {
            set_hidden(false);
            rate::started();
        }
        PollEvent::Main(MainEvent::Stop) => {
            set_hidden(true);
            profile::flush_pending_eq();
        }
        PollEvent::Main(MainEvent::InputAvailable) => rate::touched(),
        // Экономию заряда включают из шторки: окно при этом не прячется, а только теряет фокус.
        PollEvent::Main(MainEvent::GainedFocus) => {
            if let Some(ui) = UI.get().and_then(|w| w.upgrade()) {
                ui.set_calm(sys::wants_calm());
            }
        }
        PollEvent::Main(MainEvent::ConfigChanged { .. }) => {
            if let Some(ui) = UI.get().and_then(|w| w.upgrade()) {
                profile::apply_theme(&ui);
                set_top(&ui);
            }
        }
        _ => {}
    }
    #[cfg(pgo_train)]
    if let PollEvent::Main(MainEvent::Stop) = event {
        write_profile();
    }
    if let PollEvent::Main(stopped @ (MainEvent::Stop | MainEvent::LowMemory)) = event {
        let is_stop = matches!(stopped, MainEvent::Stop);
        IMAGES.with(|i| if is_stop { i.shrink() } else { i.clear() });
        pages::trim(if is_stop { BG_PAGES } else { 0 });
        allocator::give_back();
    }
}

/// Сборка для обучения (tools/pgo.sh): Android не завершает приложение, а убивает, и сам профиль
/// на диск не попал бы.
#[cfg(pgo_train)]
fn write_profile() {
    unsafe extern "C" {
        fn __llvm_profile_write_file() -> i32;
    }
    // SAFETY: функция из рантайма профиля, без аргументов; пишет счётчики в файл.
    log(format!("профиль записан: {}", unsafe { __llvm_profile_write_file() }));
}

/// Отступ под статус-бар: лёжа и в другом масштабе экрана он свой.
fn set_top(ui: &App) {
    if let Some(top) = sys::status_bar_height() {
        ui.global::<T>().set_top(top);
    }
}

/// Окно показали или убрали: от этого зависит, как часто опрашивать плеер.
fn set_hidden(hidden: bool) {
    HIDDEN.set(hidden);
    if let Some(ui) = UI.get().and_then(|w| w.upgrade()) {
        ui.set_on_screen(!hidden);
        ui.invoke_refresh();
    }
}

/// Первый кадр к этому времени готов, а открыть плеер ещё не успеть.
const OTHER_ICONS_DELAY: Duration = Duration::from_millis(200);

/// Иконки оригинала. В другой его версии иконку могут переименовать: тогда берём её из веб-версии.
fn original_icons(mut apk: original::Apk) -> impl FnMut(&str) -> Option<slint::Image> {
    let mut sprite = None;
    move |name| {
        apk.icon(name).and_then(|svg| slint::Image::load_from_svg_data(svg.as_bytes()).ok()).or_else(|| {
            log(format!("иконки {name} нет в оригинале, берём с music.yandex.ru"));
            // Только с диска: ждать сеть в потоке окна нельзя.
            let sprite = sprite.get_or_insert_with(|| {
                if !assets::web_ready() {
                    // К следующему запуску иконка будет.
                    std::thread::spawn(assets::download_web);
                }
                assets::Sprite::load(&mut assets::Source::downloaded())
            });
            web_icon(sprite.as_ref()?, name)
        })
    }
}

fn run() -> Result<(), slint::PlatformError> {
    let ui = App::new()?;
    let _ = UI.set(ui.as_weak());
    ui.set_calm(sys::wants_calm());
    set_top(&ui);
    look::draw_wave(&ui);
    let scene = match original::Apk::open_installed() {
        Some(mut apk) => {
            original::register_fonts(&mut apk);
            let scene = original::wave_shader(&mut apk).map(Scene::original);
            let mut icon = original_icons(apk);
            set_first_icons(&ui, &mut icon);
            // До первого кадра их никто не увидит.
            let weak = ui.as_weak();
            slint::Timer::single_shot(OTHER_ICONS_DELAY, move || {
                if let Some(ui) = weak.upgrade() {
                    set_other_icons(&ui, &mut icon);
                }
            });
            scene
        }
        None => {
            log("Яндекс Музыка не установлена: шрифты и иконки с music.yandex.ru, волна своя");
            load_web_assets(&ui);
            // Комментарии в .frag только латиницей: часть драйверов GLSL ES не берёт остальное.
            Some(Scene::own())
        }
    };

    let wave: Rc<RefCell<Option<wave_gl::Wave>>> = Default::default();
    if let Some(scene) = scene {
        install_wave(&ui, scene.into(), wave.clone());
    }

    let weak = ui.as_weak();
    let player = Player::spawn(std::sync::Arc::new(move || {
        media::changed();
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_refresh();
            }
        });
    }));

    // Громкость на телефоне задают кнопки системы, своего ползунка у оригинала нет.
    player.send(Cmd::Volume(1.0));
    media::start(player.clone());
    profile::bind(&ui, &player);
    {
        let (weak, p) = (ui.as_weak(), player.clone());
        ui.global::<Prof>().on_logout(move || {
            let Some(ui) = weak.upgrade() else { return };
            logout(&ui, &p);
        });
    }
    // Slint узнаёт масштаб вместе с окном, а обложки с диска просят раньше: без него они мутные.
    // Шрифты уже подключены: от смены масштаба Slint заодно забывает раскладку без них.
    ui.window().dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: sys::start_scale() });
    let cfg = Config::load();
    api::QUALITY.store(cfg.quality, std::sync::atomic::Ordering::Relaxed);
    ui.global::<Now>().set_quality(quality_index(cfg.quality));
    if let Some(token) = cfg.token {
        logged_in(&ui, &token, &player);
        player.send(Cmd::Login(token));
    } else {
        start_login(&ui, player.clone());
    }

    let sleep: Rc<RefCell<SleepTimer>> = Default::default();
    bind_player(&ui, &player, &sleep);
    {
        let p = player.clone();
        ui.on_play_wheel(move |i| {
            let Some(w) = home::wheel_item(i as usize) else { return };
            let source = match w.station() {
                Some(station) => Source::Seed { station, header: "Моя волна".into(), title: w.name },
                None => Source::Wave,
            };
            p.send(Cmd::Wave(source));
            p.send(Cmd::Resume);
        });
    }
    ui.on_wheel_tick(sys::haptic_tick);
    {
        let weak = ui.as_weak();
        let p = player.clone();
        ui.on_retry_login(move || {
            if let Some(ui) = weak.upgrade() {
                start_login(&ui, p.clone());
            }
        });
    }
    ui.on_open_login(|| sys::open_url("https://ya.ru/device"));
    ui.on_to_background(sys::to_background);

    // Плеер шлёт notify на каждое событие, а позиция трека меняется и без событий.
    let refresh = {
        let weak = ui.as_weak();
        let player = player.clone();
        let wave = wave.clone();
        let queue: Rc<RefCell<Arc<[Track]>>> = Default::default();
        move || {
            if let Some(ui) = weak.upgrade() {
                let s = player.state();
                sync(&ui, &player, &s, &wave, &queue);
                let sleeping = tick_sleep(&ui, &player, &s, &sleep);
                set_pace(s.playing, sleeping, ui.get_player_open());
                if ui.get_player_open() {
                    now::player_opened(&ui);
                }
            }
        }
    };
    ui.on_refresh(refresh.clone());
    pulse::on(Beat::Place, refresh);
    pulse::every(Beat::Place, Some(POLL_SLOW));
    look::run_wave(&ui);
    for beat in [Beat::Wave, Beat::Line] {
        let weak = ui.as_weak();
        pulse::on(beat, move || {
            if let Some((ui, every)) = weak.upgrade().zip(pulse::period()) {
                rate::decorated(&ui, 1.0 / every.as_secs_f32());
            }
        });
    }
    ui.on_decorations_stopped(rate::rest);
    ui.on_light_bars_changed(sys::set_light_bars);

    ui.set_entered(false);
    {
        let weak = ui.as_weak();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_entered(true);
            }
        });
    }
    ui.run()
}

