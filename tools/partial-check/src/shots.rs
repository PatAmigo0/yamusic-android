//! `partial-check shots ПАПКА`: каждый экран на каждом языке картинкой, чтобы глазами найти слова,
//! которые не влезли. Шрифты те же, что в приложении: скачиваются в `XDG_CACHE_HOME`.

use super::*;
use yamusic_core::data::assets;
use yamusic_core::lang::{self, LANGUAGES};

const WIDTH: f32 = 411.0;
const SCREEN: f32 = 890.0;
/// Настройки длиннее экрана: окно такое, чтобы они вошли целиком.
const LONG: f32 = 1500.0;
const DENSITY: f32 = 1.75;

type Scene = (&'static str, f32, fn(&App, &Adapter));

const SCENES: &[Scene] = &[
    ("login", SCREEN, |a, _| {
        a.set_logged_in(false);
        a.set_login_code("ABCD1234".into());
        a.set_login_hint(tr!("Откройте ya.ru/device и введите этот код. Можно на этом же телефоне.").into());
    }),
    ("wave", SCREEN, |_, _| {}),
    ("profile", SCREEN, |a, _| a.global::<Prof>().set_screen(1)),
    ("settings", LONG, |a, _| a.global::<Prof>().set_screen(2)),
    ("quality", SCREEN, |a, _| a.global::<Prof>().set_screen(3)),
    ("equalizer", SCREEN, |a, _| a.global::<Prof>().set_screen(4)),
    ("tuning", LONG, |a, _| a.global::<Prof>().set_screen(5)),
    ("language", SCREEN, |a, _| a.global::<Prof>().set_screen(6)),
    ("about", SCREEN, |a, _| a.global::<Prof>().set_about_open(true)),
    ("logout", SCREEN, |a, _| a.global::<Prof>().set_logout_open(true)),
    ("track-menu", SCREEN, |a, _| {
        a.global::<Pages>().set_menu_track(PRow { title: "Название трека".into(), subtitle: "Группа".into(), ..Default::default() });
        a.global::<Pages>().set_menu_open(true);
    }),
    ("sort", SCREEN, |a, _| a.global::<Pages>().set_sort_open(true)),
    ("pick", SCREEN, |a, _| a.global::<Pages>().set_pick_open(true)),
    ("player", SCREEN, open_player),
];

fn load_fonts() {
    assert!(assets::download(), "шрифты не скачались");
    let mut fonts = slint::fontique_012::shared_collection();
    for file in assets::font_files() {
        fonts.register_fonts(slint::fontique_012::fontique::Blob::new(Arc::new(std::fs::read(file).unwrap())), None);
    }
}

pub fn run(dir: &str) {
    load_fonts();
    i_slint_renderer_skia::set_underlay_query(|| i_slint_renderer_skia::Underlay::None);
    std::fs::create_dir_all(dir).unwrap();
    let pics: Vec<_> = (0..8).map(|n| picture_of(n, 200)).collect();
    for (number, language) in LANGUAGES.iter().enumerate() {
        lang::set(number);
        for (name, height, show) in SCENES {
            let size = slint::LogicalSize::new(WIDTH, *height).to_physical(DENSITY);
            let (app, adapter) = window(true, size);
            adapter.window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: DENSITY });
            adapter.window.dispatch_event(WindowEvent::Resized { size: size.to_logical(DENSITY) });
            slint::select_bundled_translation(if number == 0 { "" } else { language.code }).unwrap();
            prepare(&app, &pics);
            let prof = app.global::<Prof>();
            prof.set_name("Имя Фамилия".into());
            prof.set_version("1.8.0".into());
            prof.set_eq_presets(model(yamusic_core::audio::eq::PRESETS.iter().map(|(name, _)| lang::tr(name).into()).collect()));
            let now = app.global::<Now>();
            now.set_has_track(true);
            now.set_title("Трек с довольно длинным названием".into());
            now.set_artists("Группа".into());
            now.set_can_seek(true);
            show(&app, &adapter);
            // Экраны выезжают: ждём, пока встанут.
            for _ in 0..60 {
                NOW.set(NOW.get() + Duration::from_millis(33));
                slint::platform::update_timers_and_animations();
                let _ = adapter.renderer.render().unwrap();
            }
            adapter.renderer.mark_whole();
            let _ = adapter.renderer.render().unwrap();
            save(&format!("{dir}/{name}-{}.png", language.code), size, &pixels(&adapter.state));
            app.hide().unwrap();
        }
    }
}
