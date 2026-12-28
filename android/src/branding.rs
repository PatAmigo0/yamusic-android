//! Шрифты и иконки: из установленной Яндекс Музыки или с music.yandex.ru.

use super::*;

pub(super) fn set_icons(ui: &App, icons: Icons) {
    ui.set_icons(icons.clone());
    ui.global::<Now>().set_icons(icons);
}

/// После какой неудачной попытки показать те шрифты и иконки, что есть.
pub(super) const ASSET_SHOW_AFTER: u64 = 3;
/// Около десяти минут.
pub(super) const ASSET_TRIES: u64 = 30;
/// Дольше этого между попытками не ждём.
pub(super) const ASSET_PAUSE: u64 = 30;

/// Шрифты и иконки сейчас качаются.
static LOADING: AtomicBool = AtomicBool::new(false);
/// Появилась сеть: попробовать сейчас.
static HURRY: AtomicBool = AtomicBool::new(false);
/// Попытки кончились, а файлов всё нет: пробуем снова, когда появится сеть.
static MISSING: AtomicBool = AtomicBool::new(false);

/// Появилась сеть.
pub(super) fn online() {
    HURRY.store(LOADING.load(Ordering::Relaxed), Ordering::Relaxed);
    if MISSING.swap(false, Ordering::Relaxed) {
        if let Some(ui) = UI.get().and_then(|w| w.upgrade()) {
            load_web_assets(&ui);
        }
    }
}

/// При первом запуске шрифты и иконки едут в фоне, дальше лежат на диске.
pub(super) fn load_web_assets(ui: &App) {
    if assets::web_ready() {
        return show_web_assets(ui);
    }
    if LOADING.swap(true, Ordering::Relaxed) {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        for attempt in 1..=ASSET_TRIES {
            let ready = assets::download_web();
            if ready || attempt == ASSET_SHOW_AFTER {
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        show_web_assets(&ui);
                        lay_out_again(ui.window());
                    }
                });
            }
            if ready {
                return LOADING.store(false, Ordering::Relaxed);
            }
            // Сеть вернулась: ждать дальше незачем.
            for _ in 0..(2 * attempt).min(ASSET_PAUSE) {
                if HURRY.swap(false, Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        MISSING.store(true, Ordering::Relaxed);
        LOADING.store(false, Ordering::Relaxed);
    });
}

/// Раскладку текста Slint помнит и новых шрифтов не замечает, пока не сменится масштаб.
pub(super) fn lay_out_again(window: &slint::Window) {
    let scale_factor = window.scale_factor();
    for scale_factor in [scale_factor * 1.01, scale_factor] {
        window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor });
    }
}

/// Шрифта YS Display в веб-версии нет.
pub(super) fn show_web_assets(ui: &App) {
    let mut src = assets::Source::downloaded();
    register_web_fonts(&mut src);
    ui.global::<T>().set_display_font("YS Text".into());
    let Some(sprite) = assets::Sprite::load(&mut src) else {
        log("спрайт иконок music.yandex.ru не скачался");
        return;
    };
    set_icons(ui, load_icons(|name| web_icon(&sprite, name)));
}

/// Зарегистрировать шрифты YS Text из веб-кэша в fontique.
pub(super) fn register_web_fonts(src: &mut assets::Source) {
    use slint::fontique_012::fontique;
    let mut collection = slint::fontique_012::shared_collection();
    for name in assets::FONTS {
        let Some(sfnt) = src.read(&format!("app/fonts/{name}.woff")).and_then(|w| assets::woff_to_sfnt(&w)) else {
            log(format!("шрифт {name} не найден"));
            continue;
        };
        collection.register_fonts(fontique::Blob::new(Arc::new(sfnt)), None);
    }
}

/// Иконка по имени из оригинала: своя или из спрайта веб-версии.
pub(super) fn web_icon(sprite: &assets::Sprite, name: &str) -> Option<slint::Image> {
    if let Some((_, svg)) = OWN_ICONS.iter().find(|(android, _)| *android == name) {
        return slint::Image::load_from_svg_data(svg.as_bytes()).ok();
    }
    let id = WEB_ICONS.iter().find(|(android, _)| *android == name)?.1;
    let vars = std::collections::HashMap::from([
        ("--ym-logo-color-primary-back", "transparent"),
        ("--ym-logo-text-color", "#fff"),
        ("currentColor", "#fff"),
    ]);
    let svg = sprite.svg(id, &vars)?;
    slint::Image::load_from_svg_data(svg.as_bytes()).ok()
}

/// Иконки, для которых в спрайте веб-версии нет похожих.
pub(super) const OWN_ICONS: &[(&str, &str)] = &[
    (
        "ui_kit_ic_profile_24",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round"><circle cx="12" cy="8" r="4"/><path d="M4.5 20c1.4-3.3 4.2-5 7.5-5s6.1 1.7 7.5 5"/></svg>"##,
    ),
    (
        "ic_logout_24",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10 4H6.5A2.5 2.5 0 0 0 4 6.5v11A2.5 2.5 0 0 0 6.5 20H10"/><path d="M15 8l4 4-4 4M19 12H9"/></svg>"##,
    ),
];

/// Иконки Android и ближайшие к ним символы спрайта веб-версии.
pub(super) const WEB_ICONS: &[(&str, &str)] = &[
    ("ic_yandex_music_logo_ru", "musicLogoLeftRu"),
    ("ic_lightning_16", "lightning_xxs"),
    ("ic_search_24", "search_xs"),
    ("ic_play_32", "play_m"),
    ("ic_pause_32", "pause_m"),
    ("ic_like_unactive_24", "like_xs"),
    ("ic_like_active_24", "liked_xs"),
    ("ic_android_my_wibe", "navigationMyVibe_xs"),
    ("ic_landing_default", "home_m"),
    ("ic_android_concerts_light_theme_default", "navigationConcerts_xs"),
    ("ic_android_my_music_test_default", "navigationCollection_xs"),
    ("ic_arrow_mid_down_24", "arrowDown_xs"),
    ("ui_kit_ic_list_24", "playQueue_xs"),
    ("ic_share_new_24", "share_m"),
    ("ic_more_24", "more_xs"),
    ("ic_dislike_24", "dislike_xs"),
    ("ic_repeat_default_40", "repeat_xs"),
    ("ic_repeat_active_1_40", "repeat_one_xs"),
    ("ic_shuffle_default_40", "shuffle_xs"),
    ("ic_shuffle_active_40", "shuffle_xs"),
    ("ic_lyrics_default_40", "syncLyrics_m"),
    ("ui_kit_ic_download_24", "download_xxs"),
    ("ic_timer_24", "history_m"),
    ("ui_kit_ic_filter_24", "filter_xs"),
    ("ic_listeners_16", "users_xxxs"),
    ("ui_kit_ic_circle_attention_outline_16", "info_xxs"),
    ("ui_kit_ic_add_24", "add_xxs"),
    ("ui_kit_ic_full_screen_24", "fullscreen_xs"),
    ("ic_arrow_right_small", "arrowRight_xxs"),
    ("ui_kit_ic_done_24", "check_xs"),
    ("ic_sort_24", "filter_xs"),
    ("ic_tracklyrics_24", "lyrics_xxs"),
    ("ic_trailer_24", "trailer_xs"),
    ("ui_kit_ic_play_24", "play_xs"),
    ("ic_chart_crown_20", "crown_xxs"),
    ("ic_book_24", "note_xs"),
    ("ui_kit_ic_kids_24", "kids_m"),
    ("ic_podcast_24", "podcasts_xxs"),
    ("ic_clip_24", "clip_xxs"),
    ("ic_playlist_24", "playlist_xs"),
    ("ic_album_24", "album_xs"),
    ("ui_kit_ic_open_new_24", "link_xxs"),
];

pub(super) fn load_icons(mut icon: impl FnMut(&str) -> Option<slint::Image>) -> Icons {
    let mut icon = |name: &str| icon(name).unwrap_or_default();
    Icons {
        logo: icon("ic_yandex_music_logo_ru"),
        search: icon("ic_search_24"),
        play: icon("ic_play_32"),
        pause: icon("ic_pause_32"),
        like: icon("ic_like_unactive_24"),
        liked: icon("ic_like_active_24"),
        tab_wave: icon("ic_android_my_wibe"),
        tab_home: icon("ic_landing_default"),
        tab_concerts: icon("ic_android_concerts_light_theme_default"),
        tab_collection: icon("ic_android_my_music_test_default"),
        chevron_down: icon("ic_arrow_mid_down_24"),
        queue: icon("ui_kit_ic_list_24"),
        share: icon("ic_share_new_24"),
        more: icon("ic_more_24"),
        dislike: icon("ic_dislike_24"),
        repeat: icon("ic_repeat_default_40"),
        repeat_one: icon("ic_repeat_active_1_40"),
        shuffle: icon("ic_shuffle_default_40"),
        shuffle_on: icon("ic_shuffle_active_40"),
        lyrics: icon("ic_lyrics_default_40"),
        download: icon("ui_kit_ic_download_24"),
        timer: icon("ic_timer_24"),
        sound: icon("ui_kit_ic_filter_24"),
        listeners: icon("ic_listeners_16"),
        explicit: icon("ui_kit_ic_circle_attention_outline_16"),
        info: icon("ui_kit_ic_circle_attention_outline_16"),
        add: icon("ui_kit_ic_add_24"),
        fullscreen: icon("ui_kit_ic_full_screen_24"),
        arrow_right: icon("ic_arrow_right_small"),
        check: icon("ui_kit_ic_done_24"),
        sort: icon("ic_sort_24"),
        text: icon("ic_tracklyrics_24"),
        trailer: icon("ic_trailer_24"),
        play_small: icon("ui_kit_ic_play_24"),
        chart: icon("ic_chart_crown_20"),
        book: icon("ic_book_24"),
        kids: icon("ui_kit_ic_kids_24"),
        podcast: icon("ic_podcast_24"),
        clip: icon("ic_clip_24"),
        best: icon("ic_lightning_16"),
        playlist: icon("ic_playlist_24"),
        album: icon("ic_album_24"),
        profile: icon("ui_kit_ic_profile_24"),
        logout: icon("ic_logout_24"),
        open: icon("ui_kit_ic_open_new_24"),
    }
}
