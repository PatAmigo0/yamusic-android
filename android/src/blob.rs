//! Подложка карточки в колесе волн: арка цвета карточки, освещённая сверху справа и
//! тающая книзу. Форма и яркость сняты по пикселям со скриншота оригинала.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::collections::HashMap;

/// Размер арки в dp, как в разметке ui/app.slint.
const WIDTH: f32 = 134.0;
const HEIGHT: f32 = 160.0;
/// Пикселей картинки на dp: подложка размытая, полной плотности экрана ей не нужно.
const DENSITY: f32 = 2.0;

type Blob = SharedPixelBuffer<Rgba8Pixel>;

/// Нарисованная подложка и её цвет.
pub struct Painted {
    color: [u8; 3],
    pixels: Blob,
}

/// Картинки для окна; одинаковые цвета делят одну.
pub fn pictures(blobs: Vec<Painted>) -> Vec<Image> {
    let mut ready: HashMap<[u8; 3], Image> = HashMap::new();
    let again = |color| move || render(&[color]).pop();
    let picture = |b: Painted| ready.entry(b.color).or_insert_with(|| crate::covers::picture(b.pixels, again(b.color))).clone();
    blobs.into_iter().map(picture).collect()
}

/// Подложки для карточек; одинаковые цвета делят одну картинку. Считать в фоне: это сотни тысяч пикселей.
pub fn for_colors(colors: impl Iterator<Item = Option<[u8; 3]>>) -> Vec<Painted> {
    let colors: Vec<_> = colors.map(tint).collect();
    let mut unique = colors.clone();
    unique.sort_unstable();
    unique.dedup();
    let ready: HashMap<_, _> = unique.iter().copied().zip(render(&unique)).collect();
    colors.into_iter().map(|color| Painted { color, pixels: ready[&color].clone() }).collect()
}

/// Сколько света в точке: цвет канала здесь `цвет * body + glare`.
#[derive(Clone, Copy, Default)]
struct Light {
    body: f32,
    glare: f32,
    alpha: u8,
}

/// Форма у всех цветов одна, и считать её дороже, чем красить: на строку она считается один раз.
fn render(colors: &[[u8; 3]]) -> Vec<Blob> {
    let (w, h) = ((WIDTH * DENSITY) as usize, (HEIGHT * DENSITY) as usize);
    let mut blobs: Vec<Blob> = colors.iter().map(|_| Blob::new(w as u32, h as u32)).collect();
    let mut rows: Vec<_> = blobs.iter_mut().map(|blob| blob.make_mut_slice().chunks_exact_mut(w)).collect();
    let mut lights = vec![Light::default(); w];
    for y in 0..h {
        for (x, light) in lights.iter_mut().enumerate() {
            *light = light_at(x as f32 + 0.5, y as f32 + 0.5, w as f32);
        }
        for (rows, color) in rows.iter_mut().zip(colors) {
            let [r, g, b] = color.map(f32::from);
            for (px, light) in rows.next().expect("строк поровну").iter_mut().zip(&lights) {
                let channel = |c: f32| (c * light.body + light.glare).min(255.0) as u8;
                *px = Rgba8Pixel { r: channel(r), g: channel(g), b: channel(b), a: light.alpha };
            }
        }
    }
    blobs
}

/// Свет в точке арки шириной `w`.
fn light_at(x: f32, y: f32, w: f32) -> Light {
    let r = w / 2.0;
    // Свет падает сверху справа.
    let (lx, ly) = (0.6f32, -0.8f32);
    let dx = x - r;
    // Расстояние до края внутрь фигуры и нормаль края.
    let (dist, nx, ny) = if y >= r {
        (r - dx.abs(), dx.signum(), 0.0)
    } else {
        let len = dx.hypot(y - r).max(1e-3);
        (r - len, dx / len, (y - r) / len)
    };
    // Теневой левый край размыт на 10 dp, освещённый правый чёткий.
    let soft = 1.0 + 10.0 * DENSITY * (-nx).max(0.0);
    let cover = ((dist + 0.5) / soft).clamp(0.0, 1.0);
    if cover == 0.0 {
        return Light::default();
    }
    let lit = (nx * lx + ny * ly).max(0.0);
    // Куда свет не падает, там и экспонента не нужна.
    let rim = if lit == 0.0 { 0.0 } else { lit * (-dist / (2.0 * DENSITY)).exp() };
    let fade = 1.0 - ((y / DENSITY - 15.0) / 140.0).clamp(0.0, 1.0);
    let fade = fade * fade * (3.0 - 2.0 * fade);
    Light { body: 0.15 + 0.55 * (x / w) + 0.35 * rim, glare: 255.0 * 0.12 * rim, alpha: (cover * fade * 255.0) as u8 }
}

/// Цвет подложки — корзина палитры «Моей волны» по оттенку обложки, серые по светлоте.
fn tint(cover: Option<[u8; 3]>) -> [u8; 3] {
    use yamusic_core::data::palette::{BUCKETS, LIGHTNESS};
    let by_name = |n: &str| BUCKETS.iter().find(|b| b.0 == n);
    let fallback = by_name("slate").map_or([0x4F, 0x6C, 0x9B], |b| b.3);
    let Some(c) = cover else { return fallback };
    let (h, s, l) = hsl(c);
    let found = if s > 0.0 {
        let h = h as u16;
        BUCKETS.iter().find(|b| if b.1 > b.2 { h >= b.1 || h <= b.2 } else { h >= b.1 && h <= b.2 })
    } else {
        let l = l as u8;
        let last = LIGHTNESS.len() - 1;
        LIGHTNESS
            .iter()
            .enumerate()
            .find(|(i, b)| if *i == last { l >= b.1 && l <= b.2 } else { l >= b.1 && l < b.2 })
            .and_then(|(_, b)| by_name(b.0))
    };
    found.map_or(fallback, |b| b.3)
}

/// Оттенок в градусах, насыщенность и светлота в процентах.
fn hsl(c: [u8; 3]) -> (f32, f32, f32) {
    let [r, g, b] = c.map(|v| v as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, (l * 100.0).round());
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    ((h * 60.0).round(), (s * 100.0).round(), (l * 100.0).round())
}
