//! Шрифты и иконки: при первом запуске скачиваются в фоне, дальше лежат на диске.

use super::*;
use assets::Sprite;

/// После какой неудачной попытки показать то, что всё-таки скачалось.
const SHOW_AFTER: u64 = 3;
/// Первый кадр к этому времени готов, а открыть плеер ещё не успеть.
const OTHER_ICONS_DELAY: Duration = Duration::from_millis(200);

pub(super) fn load(ui: &App) {
    fonts::sweep();
    if show(ui) {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        online::retry(|attempt| {
            let is_ready = assets::download();
            if is_ready || attempt == SHOW_AFTER {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    show(&ui);
                    lay_out_again(ui.window());
                });
            }
            is_ready
        })
    });
}

/// Показать то, что уже на диске. Возвращает, всё ли там есть.
fn show(ui: &App) -> bool {
    let has_fonts = fonts::register();
    let Some(sprite) = Sprite::saved() else { return false };
    set_first_icons(ui, &sprite);
    // До первого кадра остальных никто не увидит.
    let weak = ui.as_weak();
    slint::Timer::single_shot(OTHER_ICONS_DELAY, move || {
        if let Some(ui) = weak.upgrade() {
            set_other_icons(&ui, &sprite);
        }
    });
    has_fonts
}

/// Раскладку текста Slint помнит и новых шрифтов не замечает, пока не сменится масштаб.
fn lay_out_again(window: &slint::Window) {
    let scale_factor = window.scale_factor();
    for scale_factor in [scale_factor * 1.01, scale_factor] {
        window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor });
    }
}

/// Иконка из спрайта.
fn icon(sprite: &Sprite, id: &str) -> Option<slint::Image> {
    let vars = std::collections::HashMap::from([
        ("--ym-logo-color-primary-back", "transparent"),
        ("--ym-logo-text-color", "#fff"),
        ("currentColor", "#fff"),
    ]);
    slint::Image::load_from_svg_data(sprite.svg(id, &vars)?.as_bytes()).ok()
}

/// Иконка, которой в спрайте нет.
fn own(svg: &str) -> slint::Image {
    slint::Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default()
}

const LOGOUT_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10 4H6.5A2.5 2.5 0 0 0 4 6.5v11A2.5 2.5 0 0 0 6.5 20H10"/><path d="M15 8l4 4-4 4M19 12H9"/></svg>"##;

/// Векторный бейдж `18+` в скруглённой рамке (без `<text>`, чтобы не зависеть от шрифтов SVG).
const EXPLICIT_18_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 28 18" fill="none"><rect x="1" y="1.5" width="26" height="15" rx="3.5" stroke="#fff" stroke-width="1.6"/><path d="M5.2 6.8L7.3 5.2V12.8" stroke="#fff" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><circle cx="13" cy="7.0" r="1.9" stroke="#fff" stroke-width="1.55"/><circle cx="13" cy="10.9" r="2.1" stroke="#fff" stroke-width="1.55"/><path d="M20.7 6.5V11.5M18.2 9H23.2" stroke="#fff" stroke-width="1.6" stroke-linecap="round"/></svg>"##;

/// Иконки, которые видны сразу после запуска: вход, волна, вкладки и мини-плеер.
fn set_first_icons(ui: &App, sprite: &Sprite) {
    let icon = |id: &str| icon(sprite, id).unwrap_or_default();
    let g = ui.global::<Icons>();
    g.set_logo(icon("musicLogoLeftRu"));
    g.set_search(icon("search_xs"));
    g.set_play(icon("play_m"));
    g.set_pause(icon("pause_m"));
    g.set_like(icon("like_xs"));
    g.set_liked(icon("liked_xs"));
    g.set_tab_wave(icon("navigationMyVibe_xs"));
    g.set_tab_home(icon("home_m"));
    g.set_tab_concerts(icon("navigationConcerts_xs"));
    g.set_tab_collection(icon("navigationCollection_xs"));
    g.set_explicit(own(EXPLICIT_18_SVG));
}

/// Все остальные.
fn set_other_icons(ui: &App, sprite: &Sprite) {
    let icon = |id: &str| icon(sprite, id).unwrap_or_default();
    let g = ui.global::<Icons>();
    g.set_chevron_down(icon("arrowDown_xs"));
    g.set_queue(icon("playQueue_xs"));
    g.set_share(icon("share_m"));
    g.set_more(icon("more_xs"));
    g.set_dislike(icon("dislike_xs"));
    g.set_repeat(icon("repeat_xs"));
    g.set_repeat_one(icon("repeat_one_xs"));
    g.set_shuffle(icon("shuffle_xs"));
    g.set_shuffle_on(icon("shuffle_xs"));
    g.set_lyrics(icon("syncLyrics_m"));
    g.set_download(icon("download_xxs"));
    g.set_timer(icon("history_m"));
    g.set_sound(icon("filter_xs"));
    g.set_listeners(icon("users_xxxs"));
    g.set_info(icon("info_xxs"));
    g.set_add(icon("add_xxs"));
    g.set_fullscreen(icon("fullscreen_xs"));
    g.set_arrow_right(icon("arrowRight_xxs"));
    g.set_check(icon("check_xs"));
    g.set_sort(icon("filter_xs"));
    g.set_text(icon("lyrics_xxs"));
    g.set_trailer(icon("trailer_xs"));
    g.set_play_small(icon("play_xs"));
    g.set_chart(icon("crown_xxs"));
    g.set_book(icon("note_xs"));
    g.set_kids(icon("kids_m"));
    g.set_podcast(icon("podcasts_xxs"));
    g.set_clip(icon("clip_xxs"));
    g.set_best(icon("lightning_xxs"));
    g.set_playlist(icon("playlist_xs"));
    g.set_album(icon("album_xs"));
    g.set_logout(own(LOGOUT_SVG));
    g.set_open(icon("link_xxs"));
}
