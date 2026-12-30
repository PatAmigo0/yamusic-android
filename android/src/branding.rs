//! Шрифты и иконки: из установленной Яндекс Музыки или с music.yandex.ru.

use super::*;

/// После какой неудачной попытки показать те шрифты и иконки, что есть.
pub(super) const ASSET_SHOW_AFTER: u64 = 3;
/// При первом запуске шрифты и иконки едут в фоне, дальше лежат на диске.
pub(super) fn load_web_assets(ui: &App) {
    if assets::web_ready() {
        return show_web_assets(ui);
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        online::retry(|attempt| {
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
            ready
        })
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
    let mut icon = |name: &str| web_icon(&sprite, name);
    set_first_icons(ui, &mut icon);
    set_other_icons(ui, &mut icon);
}

/// Зарегистрировать шрифты YS Text из веб-кэша в fontique через отображение с диска.
pub(super) fn register_web_fonts(src: &mut assets::Source) {
    thread_local! {
        static REGISTERED: RefCell<std::collections::HashSet<&'static str>> = RefCell::default();
    }
    let mut collection = slint::fontique_012::shared_collection();
    let dir = crate::config::cache_dir().join("fonts-web");
    for name in assets::FONTS {
        if REGISTERED.with(|set| set.borrow().contains(name)) {
            continue;
        }
        let Some(blob) = original::cached_font(&dir, &format!("{name}.ttf"), || {
            src.read(&format!("app/fonts/{name}.woff")).and_then(|w| assets::woff_to_sfnt(&w))
        }) else {
            log(format!("шрифт {name} не найден"));
            continue;
        };
        collection.register_fonts(blob, None);
        REGISTERED.with(|set| set.borrow_mut().insert(name));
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

/// Векторный бейдж `18+` в скруглённой рамке (без `<text>`, чтобы не зависеть от шрифтов SVG).
const EXPLICIT_18_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 28 18" fill="none"><rect x="1" y="1.5" width="26" height="15" rx="3.5" stroke="#fff" stroke-width="1.6"/><path d="M5.2 6.8L7.3 5.2V12.8" stroke="#fff" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><circle cx="13" cy="7.0" r="1.9" stroke="#fff" stroke-width="1.55"/><circle cx="13" cy="10.9" r="2.1" stroke="#fff" stroke-width="1.55"/><path d="M20.7 6.5V11.5M18.2 9H23.2" stroke="#fff" stroke-width="1.6" stroke-linecap="round"/></svg>"##;

/// Иконки, которые видны сразу после запуска: вход, волна, вкладки и мини-плеер.
pub(super) fn set_first_icons(ui: &App, icon: &mut dyn FnMut(&str) -> Option<slint::Image>) {
    let mut icon = |name: &str| icon(name).unwrap_or_default();
    let g = ui.global::<Icons>();
    g.set_logo(icon("ic_yandex_music_logo_ru"));
    g.set_search(icon("ic_search_24"));
    g.set_play(icon("ic_play_32"));
    g.set_pause(icon("ic_pause_32"));
    g.set_like(icon("ic_like_unactive_24"));
    g.set_liked(icon("ic_like_active_24"));
    g.set_tab_wave(icon("ic_android_my_wibe"));
    g.set_tab_home(icon("ic_landing_default"));
    g.set_tab_concerts(icon("ic_android_concerts_light_theme_default"));
    g.set_tab_collection(icon("ic_android_my_music_test_default"));
    g.set_explicit(slint::Image::load_from_svg_data(EXPLICIT_18_SVG.as_bytes()).unwrap_or_default());
}

/// Все остальные.
pub(super) fn set_other_icons(ui: &App, icon: &mut dyn FnMut(&str) -> Option<slint::Image>) {
    let mut icon = |name: &str| icon(name).unwrap_or_default();
    let g = ui.global::<Icons>();
    g.set_chevron_down(icon("ic_arrow_mid_down_24"));
    g.set_queue(icon("ui_kit_ic_list_24"));
    g.set_share(icon("ic_share_new_24"));
    g.set_more(icon("ic_more_24"));
    g.set_dislike(icon("ic_dislike_24"));
    g.set_repeat(icon("ic_repeat_default_40"));
    g.set_repeat_one(icon("ic_repeat_active_1_40"));
    g.set_shuffle(icon("ic_shuffle_default_40"));
    g.set_shuffle_on(icon("ic_shuffle_active_40"));
    g.set_lyrics(icon("ic_lyrics_default_40"));
    g.set_download(icon("ui_kit_ic_download_24"));
    g.set_timer(icon("ic_timer_24"));
    g.set_sound(icon("ui_kit_ic_filter_24"));
    g.set_listeners(icon("ic_listeners_16"));
    g.set_info(icon("ui_kit_ic_circle_attention_outline_16"));
    g.set_add(icon("ui_kit_ic_add_24"));
    g.set_fullscreen(icon("ui_kit_ic_full_screen_24"));
    g.set_arrow_right(icon("ic_arrow_right_small"));
    g.set_check(icon("ui_kit_ic_done_24"));
    g.set_sort(icon("ic_sort_24"));
    g.set_text(icon("ic_tracklyrics_24"));
    g.set_trailer(icon("ic_trailer_24"));
    g.set_play_small(icon("ui_kit_ic_play_24"));
    g.set_chart(icon("ic_chart_crown_20"));
    g.set_book(icon("ic_book_24"));
    g.set_kids(icon("ui_kit_ic_kids_24"));
    g.set_podcast(icon("ic_podcast_24"));
    g.set_clip(icon("ic_clip_24"));
    g.set_best(icon("ic_lightning_16"));
    g.set_playlist(icon("ic_playlist_24"));
    g.set_album(icon("ic_album_24"));
    g.set_logout(icon("ic_logout_24"));
    g.set_open(icon("ui_kit_ic_open_new_24"));
}
