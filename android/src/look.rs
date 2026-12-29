//! Палитра окна: из обоев телефона, а где их цветов нет, из жёлтого.

use crate::{sys, App, Palette, T};
use slint::{Color, ComponentHandle};

/// Собрать обе палитры. Зовётся и при смене обоев.
pub fn apply(ui: &App, from_wallpaper: bool) {
    let system = if from_wallpaper { sys::wallpaper_tones() } else { None };
    let (day, night) = system.map_or_else(yellow, |tones| from_tones(&tones));
    let t = ui.global::<T>();
    t.set_day(day);
    t.set_night(night);
}

/// Контур волны для полосы проигрывания.
pub fn draw_wave(ui: &App) {
    /// Шире любого экрана телефона.
    const WIDTH: usize = 1400;
    const HALF: usize = 11;
    let mut path = String::from("M0 10");
    for x in (0..WIDTH).step_by(2 * HALF) {
        path += &format!(" q{} -7 {HALF} 0 q{} 7 {HALF} 0", HALF as f32 / 2.0, HALF as f32 / 2.0);
        debug_assert!(x < WIDTH);
    }
    let t = ui.global::<T>();
    t.set_wave(path.into());
    t.set_wave_width(WIDTH.div_ceil(2 * HALF) as f32 * 2.0 * HALF as f32);
}

/// Какие цвета системы нужны палитре: имя ряда и тон в нём.
pub const TONES: [(&str, u16); 21] = [
    ("accent1", 0), ("accent1", 100), ("accent1", 200), ("accent1", 600), ("accent1", 700), ("accent1", 800), ("accent1", 900),
    ("accent2", 100), ("accent2", 200), ("accent2", 700), ("accent2", 900),
    ("neutral1", 10), ("neutral1", 50), ("neutral1", 100), ("neutral1", 800), ("neutral1", 900), ("neutral1", 1000),
    ("neutral2", 200), ("neutral2", 700), ("neutral2", 100), ("neutral2", 800),
];

fn from_tones(tones: &[u32; TONES.len()]) -> (Palette, Palette) {
    let of = |row: &str, tone: u16| {
        let i = TONES.iter().position(|t| *t == (row, tone)).expect("тон есть в TONES");
        Color::from_argb_encoded(tones[i] | 0xff00_0000)
    };
    let day = Palette {
        primary: of("accent1", 600),
        on_primary: of("accent1", 0),
        r#box: of("accent1", 100),
        on_box: of("accent1", 900),
        second: of("accent2", 100),
        on_second: of("accent2", 900),
        bg: of("neutral1", 10),
        sheet: of("neutral1", 50),
        card: of("neutral1", 50),
        high: of("neutral1", 50).mix(&of("neutral1", 100), 0.4),
        fg: of("neutral1", 900),
        line: of("neutral2", 200),
    };
    let night = Palette {
        primary: of("accent1", 200),
        on_primary: of("accent1", 800),
        r#box: of("accent1", 700),
        on_box: of("accent1", 100),
        second: of("accent2", 700),
        on_second: of("accent2", 100),
        bg: of("neutral1", 1000).mix(&of("neutral1", 900), 0.45),
        sheet: of("neutral1", 900),
        card: of("neutral1", 900).mix(&of("neutral1", 800), 0.75),
        high: of("neutral1", 900).mix(&of("neutral1", 800), 0.4),
        fg: of("neutral1", 100),
        line: of("neutral2", 700),
    };
    (day, night)
}

/// Яркость канала в линейной шкале, как её считает WCAG.
fn linear(v: u8) -> f32 {
    let v = v as f32 / 255.0;
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn luminance(rgb: [u8; 3]) -> f32 {
    0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
}

/// Цвет обложки под белым текстом: светлые затемняются, пока текст не станет читаться.
pub fn under_white(rgb: [u8; 3]) -> Color {
    dimmed(rgb, 0.18)
}

/// Фон плеера: на нём кроме белого есть и подписи в 80 % белого.
pub fn under_text(rgb: [u8; 3]) -> Color {
    dimmed(rgb, 0.12)
}

/// Тот же цвет не ярче `limit`. Контраст с белым при 0,18 выходит 4,5.
fn dimmed(rgb: [u8; 3], limit: f32) -> Color {
    let k = (limit / luminance(rgb).max(limit)).min(1.0);
    let [r, g, b] = rgb.map(|v| {
        let v = linear(v) * k;
        let v = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        (v * 255.0).round() as u8
    });
    Color::from_rgb_u8(r, g, b)
}

/// Те же роли, посчитанные от жёлтого Яндекс Музыки.
fn yellow() -> (Palette, Palette) {
    let c = |rgb: u32| Color::from_argb_encoded(rgb | 0xff00_0000);
    let day = Palette {
        primary: c(0x6a5f00),
        on_primary: c(0xffffff),
        r#box: c(0xffe24d),
        on_box: c(0x201c00),
        second: c(0xece3bc),
        on_second: c(0x1f1c05),
        bg: c(0xfffbf0),
        sheet: c(0xf8f3e4),
        card: c(0xf5f0e1),
        high: c(0xebe6d6),
        fg: c(0x1d1c14),
        line: c(0xd9d3bf),
    };
    let night = Palette {
        primary: c(0xffe24d),
        on_primary: c(0x373100),
        r#box: c(0x504700),
        on_box: c(0xffe97a),
        second: c(0x4b4628),
        on_second: c(0xece3bc),
        bg: c(0x121109),
        sheet: c(0x1d1c14),
        card: c(0x211f17),
        high: c(0x2c2a22),
        fg: c(0xe7e2d5),
        line: c(0x4a4733),
    };
    (day, night)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Контраст по WCAG.
    fn contrast(a: Color, b: Color) -> f32 {
        let light = |c: Color| luminance([c.red(), c.green(), c.blue()]) + 0.05;
        light(a).max(light(b)) / light(a).min(light(b))
    }

    #[test]
    fn white_text_is_readable_over_any_cover() {
        let white = Color::from_rgb_u8(255, 255, 255);
        for rgb in [[255, 255, 255], [250, 240, 190], [255, 235, 0], [120, 220, 250], [90, 90, 90]] {
            assert!(contrast(white, under_white(rgb)) >= 4.4, "{rgb:?}");
        }
        assert_eq!(under_white([0x55, 0x20, 0x10]), Color::from_rgb_u8(0x55, 0x20, 0x10));
    }

    #[test]
    fn faded_labels_are_readable_over_any_cover() {
        for rgb in [[255, 255, 255], [250, 240, 190], [255, 235, 0], [120, 220, 250], [90, 90, 90]] {
            let bg = under_text(rgb);
            let label = Color::from_rgb_u8(255, 255, 255).mix(&bg, 0.8);
            assert!(contrast(label, bg) >= 4.5, "{rgb:?}: {}", contrast(label, bg));
        }
    }

    #[test]
    fn text_is_readable_on_every_fill() {
        let (day, night) = yellow();
        for p in [day, night] {
            for (ink, fill) in [(p.on_primary, p.primary), (p.on_box, p.r#box), (p.on_second, p.second), (p.fg, p.bg), (p.fg, p.high)] {
                assert!(contrast(ink, fill) >= 4.5, "{ink:?} на {fill:?}: {}", contrast(ink, fill));
            }
        }
    }
}
