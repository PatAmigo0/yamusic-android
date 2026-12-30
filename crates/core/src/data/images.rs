//! Фоновая загрузка и декодирование обложек в RGBA без привязки к UI-фреймворку.
//! Последняя порция обслуживается первой — при прокрутке видимые обложки приходят раньше.

use super::disk::{file_name, DiskCache};
use crate::config::log;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

const WORKERS: usize = 4;
const TIMEOUT: Duration = Duration::from_secs(30);
/// Сколько запросов `Ask::Shown` ждёт в очереди: при быстрой прокрутке старые снимаются.
const QUEUED: usize = 128;

/// Декодированное изображение в RGBA8.
pub struct RgbaImage {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Картинка и файл, из которого её можно распаковать снова.
pub struct Picture {
    pub image: RgbaImage,
    pub file: Arc<[u8]>,
}

/// Когда запрос можно снять с очереди.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ask {
    Never,
    /// Обложки сменяющегося трека: снимаются при переключении на другой трек.
    Track,
    /// При уходе со страницы.
    Page,
    /// И при прокрутке: строка спросит обложку снова, когда вернётся на экран.
    Shown,
    /// Заготовка для ещё не открытой страницы: уступает всем остальным.
    Ahead,
}

struct Job {
    /// `url#px`
    key: String,
    px: u32,
    ask: Ask,
    /// Обложки одного куска страницы просят вместе, и нужны они сверху вниз.
    batch: u64,
    /// Поколение запроса: поздний сбой отменённой задачи не снимает нового ожидающего.
    gen: u64,
}

type Errand = Box<dyn FnOnce() + Send>;

/// Что взял рабочий поток.
enum Work {
    Load(Job),
    Errand(Errand),
}

#[derive(Default)]
struct Jobs {
    list: Vec<Job>,
    /// Без них на экране дыра: идут раньше загрузок.
    errands: std::collections::VecDeque<Errand>,
    batch: u64,
}

impl Jobs {
    /// Самая свежая порция, а внутри неё то, что попросили раньше. Заготовки в самом конце.
    fn next(&mut self) -> Option<Job> {
        let turn = |job: &Job| (job.ask != Ask::Ahead, job.batch);
        let first = self.list.iter().map(turn).max()?;
        let at = self.list.iter().position(|job| turn(job) == first)?;
        Some(self.list.remove(at))
    }

    /// Очередь переполнена: убрать то, что нужно позже всего.
    fn drop_last(&mut self) -> Option<Job> {
        let shown = || self.list.iter().enumerate().filter(|(_, job)| job.ask == Ask::Shown);
        let oldest = shown().map(|(_, job)| job.batch).min()?;
        let at = shown().filter(|(_, job)| job.batch == oldest).last()?.0;
        Some(self.list.remove(at))
    }
}

type Queue = Arc<(Mutex<Jobs>, Condvar)>;
type OnDone = Arc<dyn Fn(String, u64, Option<Picture>) + Send + Sync>;

/// Картинки крупнее не разбираем: четыре потока вместе заняли бы сотни мегабайт.
const MAX_SIDE: u32 = 4096;
/// Обложка столько не весит.
const MAX_BYTES: u64 = 16 << 20;

/// Вдвое меньше по каждой стороне: точка становится средним из четырёх.
#[cfg(target_arch = "aarch64")]
#[inline]
fn halve_row_rgb(top: &[u8], bottom: &[u8], out: &mut [u8]) {
    use std::arch::aarch64::*;
    let vec_chunks = (out.len() / 3) / 8;
    assert!(top.len() >= vec_chunks * 48 && bottom.len() >= vec_chunks * 48);
    // SAFETY: AArch64 baseline guarantees NEON; `top`, `bottom` have at least `vec_chunks * 48`
    // bytes and `out` has at least `vec_chunks * 24` bytes.
    unsafe {
        let avg = |tc: uint8x16_t, bc: uint8x16_t| -> uint8x8_t {
            let sum = vaddq_u16(vpaddlq_u8(tc), vpaddlq_u8(bc));
            vrshrn_n_u16::<2>(sum)
        };
        let (tp, bp, op) = (top.as_ptr(), bottom.as_ptr(), out.as_mut_ptr());
        for i in 0..vec_chunks {
            let t3 = vld3q_u8(tp.add(i * 48));
            let b3 = vld3q_u8(bp.add(i * 48));
            let rgb = uint8x8x3_t(avg(t3.0, b3.0), avg(t3.1, b3.1), avg(t3.2, b3.2));
            vst3_u8(op.add(i * 24), rgb);
        }
    }
    let done = vec_chunks * 8;
    for ((o, a), b) in out[done * 3..]
        .chunks_exact_mut(3)
        .zip(top[done * 6..].chunks_exact(6))
        .zip(bottom[done * 6..].chunks_exact(6))
    {
        for c in 0..3 {
            o[c] = ((a[c] as u16 + a[c + 3] as u16 + b[c] as u16 + b[c + 3] as u16 + 2) / 4) as u8;
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn halve_row_rgba(top: &[u8], bottom: &[u8], out: &mut [u8]) {
    use std::arch::aarch64::*;
    let vec_chunks = (out.len() / 4) / 8;
    assert!(top.len() >= vec_chunks * 64 && bottom.len() >= vec_chunks * 64);
    // SAFETY: AArch64 baseline guarantees NEON; `top`, `bottom` have at least `vec_chunks * 64`
    // bytes and `out` has at least `vec_chunks * 32` bytes.
    unsafe {
        let avg = |tc: uint8x16_t, bc: uint8x16_t| -> uint8x8_t {
            let sum = vaddq_u16(vpaddlq_u8(tc), vpaddlq_u8(bc));
            vrshrn_n_u16::<2>(sum)
        };
        let (tp, bp, op) = (top.as_ptr(), bottom.as_ptr(), out.as_mut_ptr());
        for i in 0..vec_chunks {
            let t4 = vld4q_u8(tp.add(i * 64));
            let b4 = vld4q_u8(bp.add(i * 64));
            let rgba = uint8x8x4_t(
                avg(t4.0, b4.0),
                avg(t4.1, b4.1),
                avg(t4.2, b4.2),
                avg(t4.3, b4.3),
            );
            vst4_u8(op.add(i * 32), rgba);
        }
    }
    let done = vec_chunks * 8;
    for ((o, a), b) in out[done * 4..]
        .chunks_exact_mut(4)
        .zip(top[done * 8..].chunks_exact(8))
        .zip(bottom[done * 8..].chunks_exact(8))
    {
        for c in 0..4 {
            o[c] = ((a[c] as u16 + a[c + 4] as u16 + b[c] as u16 + b[c + 4] as u16 + 2) / 4) as u8;
        }
    }
}

fn halve<const C: usize>(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (nw, nh) = (w / 2, h / 2);
    let mut out = vec![0u8; nw * nh * C];
    #[cfg(target_arch = "aarch64")]
    if C == 3 {
        for (dst, rows) in out.chunks_exact_mut(nw * 3).zip(src.chunks_exact(w * 6)) {
            let (top, bottom) = rows.split_at(w * 3);
            halve_row_rgb(top, bottom, dst);
        }
        return out;
    } else if C == 4 {
        for (dst, rows) in out.chunks_exact_mut(nw * 4).zip(src.chunks_exact(w * 8)) {
            let (top, bottom) = rows.split_at(w * 4);
            halve_row_rgba(top, bottom, dst);
        }
        return out;
    }
    for (dst, rows) in out.chunks_exact_mut(nw * C).zip(src.chunks_exact(w * C * 2)) {
        let (top, bottom) = rows.split_at(w * C);
        for ((o, a), b) in dst.chunks_exact_mut(C).zip(top.chunks_exact(C * 2)).zip(bottom.chunks_exact(C * 2)) {
            for c in 0..C {
                o[c] = ((a[c] as u16 + a[c + C] as u16 + b[c] as u16 + b[c + C] as u16 + 2) / 4) as u8;
            }
        }
    }
    out
}

/// Для каждой новой точки: левый из двух соседей (старшие 23 бита) и вес правого 0..=256 (9 бит).
fn neighbours(from: usize, to: usize) -> Vec<u32> {
    assert!((2..(1 << 23)).contains(&from));
    let step = from as f32 / to as f32;
    (0..to)
        .map(|i| {
            let at = ((i as f32 + 0.5) * step - 0.5).clamp(0.0, (from - 1) as f32);
            let left = (at as usize).min(from - 2);
            let k = ((at - left as f32) * 256.0).round() as u32;
            ((left as u32) << 9) | k
        })
        .collect()
}

/// Откуда берётся каждая точка сжатой строки, `C` байт на точку.
struct Columns<const C: usize> {
    /// Как у [`neighbours`], только левая точка задана байтом.
    taps: Vec<u32>,
    /// Длина строки в байтах.
    line: usize,
    /// У скольких первых точек от левого соседа до конца строки есть восемь байт.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    wide: usize,
}

impl<const C: usize> Columns<C> {
    fn new(from: usize, to: usize) -> Self {
        assert!(C == 3 || C == 4);
        let line = from * C;
        let taps: Vec<u32> = neighbours(from, to).iter().map(|tap| (tap >> 9) * C as u32 * 512 + (tap & 0x1ff)).collect();
        let wide = taps.iter().take_while(|&tap| (tap >> 9) as usize + 8 <= line).count();
        Self { taps, line, wide }
    }

    /// Сжать строку. На выходе по четыре канала, у RGB альфа 255 * 256: вертикальный проход сразу
    /// пишет RGBA.
    fn squeeze(&self, line: &[u8], row: &mut [u16]) {
        assert!(line.len() == self.line && row.len() == self.taps.len() * 4);
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        let done = self.squeeze_pairs(line, row);
        #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
        let done = 0;
        for (o, &tap) in row[done * 4..].chunks_exact_mut(4).zip(&self.taps[done..]) {
            let k = (tap & 0x1ff) as u16;
            let pair = &line[(tap >> 9) as usize..][..C * 2];
            for (c, o) in o.iter_mut().enumerate() {
                *o = if c < C { pair[c] as u16 * (256 - k) + pair[c + C] as u16 * k } else { 255 * 256 };
            }
        }
    }

    /// То же по две точки за раз. Возвращает, сколько точек готово.
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    fn squeeze_pairs(&self, line: &[u8], row: &mut [u16]) -> usize {
        use std::arch::aarch64::*;
        assert_eq!(line.len(), self.line);
        let (pairs, _) = self.taps[..self.wide].as_chunks::<2>();
        let (outs, _) = row.as_chunks_mut::<8>();
        // SAFETY: у первых `wide` точек от левого соседа до конца строки есть восемь байт, длина
        // строки сверена. Остальное читает `taps` и пишет `out` ровно по их длине.
        unsafe {
            let spread = vcreate_u8(0xff05_0403_ff02_0100);
            let weight = vreinterpretq_u8_u64(vcombine_u64(vcreate_u64(0x0100_0100_0100_0100), vcreate_u64(0x0504_0504_0504_0504)));
            let opaque = vdup_n_u32(if C == 3 { 0xff00_0000 } else { 0 });
            for (taps, out) in pairs.iter().zip(outs) {
                let two = |tap: u32| {
                    let two = vld1_u8(line.as_ptr().add((tap >> 9) as usize));
                    vreinterpret_u32_u8(if C == 3 { vtbl1_u8(two, spread) } else { two })
                };
                let (first, second) = (two(taps[0]), two(taps[1]));
                let left = vzip1_u32(first, second);
                let right = vreinterpret_u8_u32(vzip2_u32(first, second));
                let k = vand_u32(vld1_u32(taps.as_ptr()), vdup_n_u32(0x1ff));
                let k = vreinterpretq_u16_u8(vqtbl1q_u8(vcombine_u8(vreinterpret_u8_u32(k), vdup_n_u8(0)), weight));
                // left * 256 + (right - left) * k: по модулю 65536 это та же взвешенная сумма.
                let step = vsubl_u8(right, vreinterpret_u8_u32(left));
                let base = vshll_n_u8::<8>(vreinterpret_u8_u32(vorr_u32(left, opaque)));
                vst1q_u16(out.as_mut_ptr(), vmlaq_u16(base, step, k));
            }
        }
        pairs.len() * 2
    }
}

/// Точки между двумя сжатыми строками, `k` из 256 приходится на нижнюю.
fn blend_rows(top: &[u16], bottom: &[u16], k: u32, out: &mut [u8]) {
    assert!(k <= 256 && top.len() == out.len() && bottom.len() == out.len());
    let (a, b) = (256 - k, k);
    #[cfg(target_arch = "aarch64")]
    let done = {
        use std::arch::aarch64::*;
        let (tops, _) = top.as_chunks::<8>();
        let (bottoms, _) = bottom.as_chunks::<8>();
        let (outs, _) = out.as_chunks_mut::<8>();
        for ((out, top), bottom) in outs.iter_mut().zip(tops).zip(bottoms) {
            // SAFETY: в каждом куске ровно восемь чисел.
            unsafe {
                let (t, d) = (vld1q_u16(top.as_ptr()), vld1q_u16(bottom.as_ptr()));
                let low = vmlal_n_u16(vmull_n_u16(vget_low_u16(t), a as u16), vget_low_u16(d), b as u16);
                let high = vmlal_high_n_u16(vmull_high_n_u16(t, a as u16), d, b as u16);
                vst1_u8(out.as_mut_ptr(), vmovn_u16(vrshrn_high_n_u32::<16>(vrshrn_n_u32::<16>(low), high)));
            }
        }
        outs.len() * 8
    };
    #[cfg(not(target_arch = "aarch64"))]
    let done = 0;
    for ((o, &t), &d) in out[done..].iter_mut().zip(&top[done..]).zip(&bottom[done..]) {
        *o = ((t as u32 * a + d as u32 * b + (1 << 15)) >> 16) as u8;
    }
}

/// Уменьшить картинку, где на точку `C` байт (3 или 4). На выходе RGBA. `image::imageops::resize`
/// тратит на это втрое больше, чем на разбор самого JPEG.
fn shrink<const C: usize>(mut src: Vec<u8>, (mut w, mut h): (usize, usize), (nw, nh): (usize, usize)) -> Vec<u8> {
    assert!(C == 3 || C == 4);
    while w >= nw * 2 && h >= nh * 2 && w >= 4 && h >= 4 {
        src = halve::<C>(&src, w, h);
        (w, h) = (w / 2, h / 2);
    }
    assert!(w >= 2 && h >= 2 && src.len() >= w * h * C);
    let columns = Columns::<C>::new(w, nw);
    let squeeze = |y: usize, row: &mut [u16]| columns.squeeze(&src[y * w * C..][..w * C], row);
    let (mut top, mut bottom) = (vec![0u16; nw * 4], vec![0u16; nw * 4]);
    let mut shown = None;
    let mut out = vec![0u8; nw * nh * 4];
    for (row, tap) in out.chunks_exact_mut(nw * 4).zip(neighbours(h, nh)) {
        let (y, k) = ((tap >> 9) as usize, tap & 0x1ff);
        if shown.is_some_and(|s| s + 1 == y) {
            std::mem::swap(&mut top, &mut bottom);
            squeeze(y + 1, &mut bottom);
        } else if shown != Some(y) {
            squeeze(y, &mut top);
            squeeze(y + 1, &mut bottom);
        }
        shown = Some(y);
        blend_rows(&top, &bottom, k, row);
    }
    out
}

/// Размер, в котором большая сторона не превышает `px`. `None`: картинка и так не больше.
fn fitted(w: u32, h: u32, px: u32) -> Option<(usize, usize)> {
    let side = |a: u32| (px as u64 * a as u64 / w.max(h) as u64).max(1) as usize;
    // Полоски в одну точку сглаживать не с чем.
    (w.max(h) > px && w.min(h) > 1).then(|| (side(w), side(h)))
}

/// RGB8 -> RGBA8 (A = 255) без промежуточных проверок ёмкости в цикле.
#[cfg(target_arch = "aarch64")]
fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    use std::arch::aarch64::*;
    let px = rgb.len() / 3;
    let mut pixels = Vec::with_capacity(px * 4);
    let vec_chunks = px / 16;
    // SAFETY: AArch64 baseline гарантирует NEON; `rgb` содержит не менее `px * 3 >= vec_chunks * 48`
    // байт, `pixels` выделен на `px * 4 >= vec_chunks * 64` байт, хвост дописывает ровно до `px * 4`.
    unsafe {
        let alpha = vdupq_n_u8(255);
        let (mut src, mut dst) = (rgb.as_ptr(), pixels.as_mut_ptr());
        for _ in 0..vec_chunks {
            let c = vld3q_u8(src);
            vst4q_u8(dst, uint8x16x4_t(c.0, c.1, c.2, alpha));
            src = src.add(48);
            dst = dst.add(64);
        }
        for c in rgb[vec_chunks * 48..px * 3].chunks_exact(3) {
            *dst = c[0];
            *dst.add(1) = c[1];
            *dst.add(2) = c[2];
            *dst.add(3) = 255;
            dst = dst.add(4);
        }
        pixels.set_len(px * 4);
    }
    pixels
}

#[cfg(not(target_arch = "aarch64"))]
fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let px = rgb.len() / 3;
    let mut pixels = Vec::with_capacity(px * 4);
    for (d, c) in pixels.spare_capacity_mut()[..px * 4].chunks_exact_mut(4).zip(rgb.chunks_exact(3)) {
        d[0].write(c[0]);
        d[1].write(c[1]);
        d[2].write(c[2]);
        d[3].write(255);
    }
    // SAFETY: все `px * 4` байт в `spare_capacity_mut()[..px * 4]` записаны выше.
    unsafe {
        pixels.set_len(px * 4);
    }
    pixels
}

/// Декодировать JPEG напрямую через вендорный `zune-jpeg`, без копии сжатого файла и повторного
/// разбора заголовков, которые делает обёртка `image::ImageReader`.
fn decode_jpeg(bytes: &[u8], px: u32) -> Option<RgbaImage> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize)
        .set_strict_mode(false);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    decoder.decode_headers().ok()?;
    let (w, h) = decoder.dimensions()?;
    let (w32, h32) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
    if w32 == 0 || h32 == 0 || w32 > MAX_SIDE || h32 > MAX_SIDE {
        return None;
    }
    let mut rgb = vec![0u8; decoder.output_buffer_size()?];
    decoder.decode_into(&mut rgb).ok()?;
    if let Some(to) = fitted(w32, h32, px) {
        let pixels = shrink::<3>(rgb, (w, h), to);
        return Some(RgbaImage { pixels, width: to.0 as u32, height: to.1 as u32 });
    }
    let pixels = rgb_to_rgba(&rgb[..w * h * 3]);
    Some(RgbaImage { pixels, width: w32, height: h32 })
}

/// Декодировать картинку и уменьшить так, чтобы большая сторона не превышала `px`.
pub fn decode(bytes: &[u8], px: u32) -> Option<RgbaImage> {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return decode_jpeg(bytes, px);
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let from = (img.width() as usize, img.height() as usize);
    if let Some(to) = fitted(img.width(), img.height(), px) {
        let pixels = match img {
            image::DynamicImage::ImageRgb8(img) => shrink::<3>(img.into_raw(), from, to),
            img => shrink::<4>(img.into_rgba8().into_raw(), from, to),
        };
        return Some(RgbaImage { pixels, width: to.0 as u32, height: to.1 as u32 });
    }
    let (width, height) = (img.width(), img.height());
    let pixels = match img {
        // Общая дорога `image` ведёт каждую точку через дробные числа.
        image::DynamicImage::ImageRgb8(img) => rgb_to_rgba(&img.into_raw()),
        img => img.into_rgba8().into_raw(),
    };
    Some(RgbaImage { pixels, width, height })
}

/// Сколько места занимают обложки.
const DISK_LIMIT: u64 = 64 << 20;

fn disk() -> &'static DiskCache {
    static CACHE: OnceLock<DiskCache> = OnceLock::new();
    CACHE.get_or_init(|| DiskCache::new(crate::config::cache_dir().join("covers"), DISK_LIMIT))
}

/// Забыть сохранённые обложки: при выходе из аккаунта.
pub fn clear_disk() {
    disk().clear();
}

/// Публичный Wi-Fi отвечает своей страницей с кодом 200: на диске она осталась бы вместо обложки.
fn is_picture(bytes: &[u8]) -> bool {
    use image::ImageFormat::{Jpeg, Png, WebP};
    matches!(image::guess_format(bytes), Ok(Jpeg | Png | WebP))
}

/// Файл картинки, если он уже на диске.
pub fn saved(url: &str) -> Option<Vec<u8>> {
    disk().read(&file_name(&[url.as_bytes()])).filter(|bytes| is_picture(bytes))
}

/// Файл картинки: с диска, а если его там нет, из сети.
pub fn load(url: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    if let Some(bytes) = saved(url) {
        return Ok(bytes);
    }
    let name = file_name(&[url.as_bytes()]);
    let epoch = disk().epoch();
    let resp = crate::api::client::http()
        .get(url)
        .timeout(timeout)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| crate::config::chain(&e))?;
    let mut bytes = Vec::with_capacity(resp.content_length().unwrap_or(0).min(MAX_BYTES) as usize);
    std::io::Read::read_to_end(&mut std::io::Read::take(resp, MAX_BYTES + 1), &mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("слишком большая картинка".into());
    }
    if !is_picture(&bytes) {
        return Err("ответ не картинка".into());
    }
    // Аватар по тому же адресу меняется, обложка нет.
    if !url.contains("/get-yapic/") {
        disk().write(&name, &bytes, epoch);
    }
    Ok(bytes)
}

fn worker(queue: Queue, on_done: OnDone) {
    loop {
        let work = {
            let (lock, cv) = &*queue;
            let mut q = lock.lock().unwrap();
            loop {
                if let Some(work) = q.errands.pop_front().map(Work::Errand).or_else(|| q.next().map(Work::Load)) {
                    break work;
                }
                q = cv.wait(q).unwrap();
            }
        };
        let Job { key, px, gen, .. } = match work {
            Work::Load(job) => job,
            Work::Errand(run) => {
                run();
                continue;
            }
        };
        let src = key.rsplit_once('#').map_or(key.as_str(), |(u, _)| u);
        let file = load(src, TIMEOUT).map_err(|e| log(format!("обложка {key}: {e}"))).ok();
        let picture = file.and_then(|file| Some(Picture { image: decode(&file, px)?, file: file.into() }));
        on_done(key, gen, picture);
    }
}

/// Фоновый пул загрузки и декодирования обложек.
#[derive(Clone)]
pub struct Loader {
    queue: Queue,
}

impl Loader {
    /// Запустить пул воркеров; `on_done` вызывается из рабочего потока.
    pub fn new(on_done: impl Fn(String, u64, Option<Picture>) + Send + Sync + 'static) -> Loader {
        let queue: Queue = Default::default();
        let on_done: OnDone = Arc::new(on_done);
        for i in 0..WORKERS {
            let (queue, on_done) = (queue.clone(), on_done.clone());
            std::thread::Builder::new()
                .name(format!("img{i}"))
                .spawn(move || worker(queue, on_done))
                .expect("img thread");
        }
        Loader { queue }
    }

    /// Сделать что-то в тех же потоках раньше всех загрузок.
    pub fn run(&self, errand: impl FnOnce() + Send + 'static) {
        let (lock, cv) = &*self.queue;
        lock.lock().unwrap().errands.push_back(Box::new(errand));
        cv.notify_one();
    }

    /// Дальше просят обложки другого куска страницы: он важнее прежних.
    pub fn start_batch(&self) {
        self.queue.0.lock().unwrap().batch += 1;
    }

    /// Поставить запрос в очередь; возвращает снятый `(ключ, поколение)` `Ask::Shown`, если очередь переполнена.
    pub fn enqueue(&self, key: String, px: u32, ask: Ask, gen: u64) -> Option<(String, u64)> {
        let (lock, cv) = &*self.queue;
        let mut q = lock.lock().unwrap();
        let batch = q.batch;
        q.list.push(Job { key, px, ask, batch, gen });
        let full = q.list.iter().filter(|job| job.ask == Ask::Shown).count() > QUEUED;
        let old = if full { q.drop_last().map(|job| (job.key, job.gen)) } else { None };
        drop(q);
        cv.notify_one();
        old
    }

    /// Поднять приоритет уже стоящего в очереди запроса.
    pub fn promote(&self, key: &str, ask: Ask) {
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap();
        let batch = q.batch;
        if let Some(job) = q.list.iter_mut().find(|job| job.key == key) {
            (job.ask, job.batch) = (job.ask.min(ask), batch);
        }
    }

    /// Снять из очереди отменяемые запросы страницы и вернуть их ключи.
    pub fn cancel_pending(&self) -> Vec<String> {
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap();
        q.list.extract_if(.., |job| job.ask >= Ask::Page).map(|job| job.key).collect()
    }

    /// Снять из очереди устаревшие обложки прежнего трека и вернуть их ключи.
    pub fn cancel_track(&self) -> Vec<String> {
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap();
        q.list.extract_if(.., |job| job.ask == Ask::Track).map(|job| job.key).collect()
    }

    /// Очистить всю очередь загрузок (при нехватке памяти или выходе из аккаунта).
    pub fn cancel_all(&self) -> Vec<String> {
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap();
        q.list.drain(..).map(|job| job.key).collect()
    }

    /// Снять из очереди конкретные ключи, у которых не осталось ни одного ожидающего.
    pub fn remove_keys(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap();
        q.list.retain(|job| !keys.iter().any(|k| k == &job.key));
    }

    /// Пересчитать приоритет стоящей в очереди задачи после снятия части её ожидающих.
    pub fn set_ask(&self, key: &str, ask: Ask) {
        let (lock, _) = &*self.queue;
        let mut q = lock.lock().unwrap();
        if let Some(job) = q.list.iter_mut().find(|job| job.key == key) {
            job.ask = ask;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat, RgbImage, RgbaImage as Rgba};

    fn encoded(img: DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn the_newest_part_of_a_page_goes_first_and_from_the_top() {
        let mut jobs = Jobs::default();
        for (batch, key) in [(1, "a1"), (1, "a2"), (2, "b1"), (2, "b2"), (1, "a3")] {
            jobs.list.push(Job { key: key.into(), px: 1, ask: Ask::Shown, batch, gen: 1 });
        }
        let order: Vec<_> = std::iter::from_fn(|| jobs.next()).map(|job| job.key).collect();
        assert_eq!(order, ["b1", "b2", "a1", "a2", "a3"]);
    }

    #[test]
    fn pictures_prepared_ahead_wait_for_everything_on_the_screen() {
        let mut jobs = Jobs::default();
        for (batch, key, ask) in [(0, "cover", Ask::Never), (1, "ahead", Ask::Ahead), (0, "row", Ask::Shown)] {
            jobs.list.push(Job { key: key.into(), px: 1, ask, batch, gen: 1 });
        }
        let order: Vec<_> = std::iter::from_fn(|| jobs.next()).map(|job| job.key).collect();
        assert_eq!(order, ["cover", "row", "ahead"]);
    }

    #[test]
    fn direct_jpeg_decode_matches_image_crate_for_multiple_and_non_multiple_of_16_widths() {
        // Проверяет оба пути `color_convert_ycbcr` (width % 16 == 0 и != 0), shrink и no-shrink.
        for (w, h, px) in [(400u32, 400u32, 400u32), (400, 400, 160), (700, 350, 200), (19, 13, 100)] {
            let src = RgbImage::from_fn(w, h, |x, y| {
                image::Rgb([((x * 13 + y * 5) & 0xff) as u8, ((x * 3 + y * 17) & 0xff) as u8, ((x ^ y) & 0xff) as u8])
            });
            let bytes = encoded(src.into(), ImageFormat::Jpeg);
            let got = decode(&bytes, px).expect("direct jpeg decode");
            let img = image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg).unwrap();
            let expected = if let Some(to) = fitted(w, h, px) {
                shrink::<3>(img.into_rgb8().into_raw(), (w as usize, h as usize), to)
            } else {
                img.into_rgba8().into_raw()
            };
            assert_eq!(got.pixels, expected, "mismatch for {w}x{h} -> {px}");
        }
    }

    #[test]
    fn a_png_without_alpha_gets_the_same_pixels_as_from_the_image_crate() {
        // Каждое значение байта, хвост короче шестнадцати точек.
        let img = RgbImage::from_fn(37, 29, |x, y| image::Rgb([(x * 29 + y) as u8, (y * 37 + x) as u8, (x * y) as u8]));
        let got = decode(&encoded(img.clone().into(), ImageFormat::Png), 100).expect("png decode");
        assert_eq!((got.width, got.height), (37, 29));
        assert_eq!(got.pixels, DynamicImage::from(img).into_rgba8().into_raw());
    }

    #[test]
    fn halve_rgba_matches_scalar_on_odd_widths() {
        let (w, h) = (35usize, 27usize);
        let src: Vec<u8> = (0..w * h * 4).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
        let got = halve::<4>(&src, w, h);
        let (nw, nh) = (w / 2, h / 2);
        let mut expected = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            for x in 0..nw {
                for c in 0..4 {
                    let a = src[(2 * y * w + 2 * x) * 4 + c] as u16;
                    let b = src[(2 * y * w + 2 * x + 1) * 4 + c] as u16;
                    let d = src[((2 * y + 1) * w + 2 * x) * 4 + c] as u16;
                    let e = src[((2 * y + 1) * w + 2 * x + 1) * 4 + c] as u16;
                    expected[(y * nw + x) * 4 + c] = ((a + b + d + e + 2) / 4) as u8;
                }
            }
        }
        assert_eq!(got, expected);
    }

    #[test]
    fn a_full_queue_gives_up_the_farthest_cover() {
        let mut jobs = Jobs::default();
        // Первую попросили раньше всех, но она снова на экране.
        for (batch, key, ask) in [(3, "seen", Ask::Shown), (1, "a1", Ask::Shown), (1, "a2", Ask::Shown), (1, "head", Ask::Page), (2, "b1", Ask::Shown)] {
            jobs.list.push(Job { key: key.into(), px: 1, ask, batch, gen: 1 });
        }
        let order: Vec<_> = std::iter::from_fn(|| jobs.drop_last()).map(|job| job.key).collect();
        assert_eq!(order, ["a2", "a1", "b1", "seen"]);
    }

    #[test]
    fn cancel_scopes_separate_track_and_page_jobs() {
        let queue: Queue = Default::default();
        {
            let mut q = queue.0.lock().unwrap();
            for (key, ask) in [("never", Ask::Never), ("track", Ask::Track), ("page", Ask::Page), ("shown", Ask::Shown)] {
                q.list.push(Job { key: key.into(), px: 1, ask, batch: 1, gen: 1 });
            }
        }
        let loader = Loader { queue };
        assert_eq!(loader.cancel_pending(), vec!["page", "shown"]);
        assert_eq!(loader.cancel_track(), vec!["track"]);
        assert_eq!(loader.cancel_all(), vec!["never"]);
    }

    #[test]
    fn remove_keys_and_set_ask_update_queue_selectively() {
        let queue: Queue = Default::default();
        {
            let mut q = queue.0.lock().unwrap();
            for (key, ask) in [("shared", Ask::Track), ("only_track", Ask::Track), ("page", Ask::Page)] {
                q.list.push(Job { key: key.into(), px: 1, ask, batch: 1, gen: 1 });
            }
        }
        let loader = Loader { queue };
        loader.remove_keys(&["only_track".to_string()]);
        loader.set_ask("shared", Ask::Page);
        let left: Vec<_> = loader.queue.0.lock().unwrap().list.iter().map(|j| (j.key.clone(), j.ask)).collect();
        assert!(left == vec![("shared".to_string(), Ask::Page), ("page".to_string(), Ask::Page)]);
    }

    #[test]
    fn covers_keep_their_shape_and_transparency() {
        let photo = encoded(RgbImage::from_pixel(700, 350, image::Rgb([200, 40, 90])).into(), ImageFormat::Jpeg);
        let small = decode(&photo, 100).unwrap();
        assert_eq!((small.width, small.height, small.pixels.len()), (100, 50, 100 * 50 * 4));
        assert!(small.pixels.chunks(4).all(|p| p[3] == 255 && p[0].abs_diff(200) < 4));
        let cutout = encoded(Rgba::from_pixel(40, 80, image::Rgba([10, 20, 30, 0])).into(), ImageFormat::Png);
        let shown = decode(&cutout, 100).unwrap();
        assert_eq!((shown.width, shown.height, shown.pixels[3]), (40, 80, 0));
    }

    #[test]
    fn shrunk_covers_look_like_the_slow_ones() {
        let photo = RgbImage::from_fn(700, 500, |x, y| image::Rgb([(x / 3) as u8, (y / 2) as u8, ((x + y) / 5) as u8]));
        for px in [650, 351, 350, 349, 120, 40] {
            let (w, h) = fitted(700, 500, px).unwrap();
            let fast = shrink::<3>(photo.as_raw().clone(), (700, 500), (w, h));
            let slow = DynamicImage::from(image::imageops::resize(&photo, w as u32, h as u32, image::imageops::FilterType::Triangle)).into_rgba8();
            let worst = fast.iter().zip(slow.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert_eq!(fast.len(), slow.as_raw().len());
            assert!(worst <= 4, "{px}: разница {worst}");
        }
        assert_eq!(fitted(50, 50, 100), None);
        assert_eq!(decode(&encoded(RgbImage::new(300, 1).into(), ImageFormat::Png), 100).unwrap().width, 300);
    }

    #[test]
    fn narrow_images_shrink_without_panicking() {
        for (w, h, ew, eh) in [(3, 300, 1, 100), (2, 300, 1, 100), (300, 3, 100, 1), (300, 2, 100, 1)] {
            let rgb = encoded(RgbImage::from_pixel(w, h, image::Rgb([10, 20, 30])).into(), ImageFormat::Png);
            let small = decode(&rgb, 100).unwrap();
            assert_eq!((small.width, small.height, small.pixels.len()), (ew, eh, (ew * eh * 4) as usize));
            let rgba = encoded(Rgba::from_pixel(w, h, image::Rgba([10, 20, 30, 128])).into(), ImageFormat::Png);
            let small = decode(&rgba, 100).unwrap();
            assert_eq!((small.width, small.height, small.pixels[3]), (ew, eh, 128));
        }
    }

    #[test]
    fn shrink_rgb_and_rgba_are_bit_exact_with_scalar_reference() {
        fn ref_shrink<const C: usize>(mut src: Vec<u8>, (mut w, mut h): (usize, usize), (nw, nh): (usize, usize)) -> Vec<u8> {
            while w >= nw * 2 && h >= nh * 2 && w >= 4 && h >= 4 {
                let (hw, hh) = (w / 2, h / 2);
                let mut next = Vec::with_capacity(hw * hh * C);
                for rows in src.chunks_exact(w * C * 2).take(hh) {
                    let (top, bottom) = rows.split_at(w * C);
                    for (a, b) in top.chunks_exact(C * 2).zip(bottom.chunks_exact(C * 2)) {
                        next.extend((0..C).map(|c| ((a[c] as u16 + a[c + C] as u16 + b[c] as u16 + b[c + C] as u16 + 2) / 4) as u8));
                    }
                }
                src = next;
                (w, h) = (hw, hh);
            }
            let cols = neighbours(w, nw);
            let sq = |y: usize, row: &mut [u16]| {
                let line = &src[y * w * C..][..w * C];
                for (o, &tap) in row.chunks_exact_mut(C).zip(&cols) {
                    let (left, k) = ((tap >> 9) as usize, (tap & 0x1ff) as u16);
                    for c in 0..C {
                        o[c] = line[left * C + c] as u16 * (256 - k) + line[(left + 1) * C + c] as u16 * k;
                    }
                }
            };
            let (mut top, mut bottom, mut line) = (vec![0u16; nw * C], vec![0u16; nw * C], vec![0u8; nw * C]);
            let mut out = vec![255u8; nw * nh * 4];
            for (row, tap) in out.chunks_exact_mut(nw * 4).zip(neighbours(h, nh)) {
                let (y, k) = ((tap >> 9) as usize, tap & 0x1ff);
                sq(y, &mut top);
                sq(y + 1, &mut bottom);
                for ((o, t), d) in line.iter_mut().zip(&top).zip(&bottom) {
                    *o = ((*t as u32 * (256 - k) + *d as u32 * k + (1 << 15)) >> 16) as u8;
                }
                for (o, p) in row.chunks_exact_mut(4).zip(line.chunks_exact(C)) {
                    o[..C].copy_from_slice(p);
                }
            }
            out
        }
        let rgb: Vec<u8> = (0..137 * 99 * 3).map(|i| ((i * 73 + 17) & 255) as u8).collect();
        for (nw, nh) in [(101, 73), (33, 21), (1, 17)] {
            assert_eq!(shrink::<3>(rgb.clone(), (137, 99), (nw, nh)), ref_shrink::<3>(rgb.clone(), (137, 99), (nw, nh)));
        }
        let rgba: Vec<u8> = (0..137 * 99 * 4).map(|i| ((i * 59 + 31) & 255) as u8).collect();
        for (nw, nh) in [(101, 73), (33, 21), (1, 17)] {
            assert_eq!(shrink::<4>(rgba.clone(), (137, 99), (nw, nh)), ref_shrink::<4>(rgba.clone(), (137, 99), (nw, nh)));
        }
    }

    /// Замер, а не проверка: `cargo test --release decode_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn decode_speed() {
        let photo = |n: u32| RgbImage::from_fn(n, n, |x, y| image::Rgb([(x * 7 ^ y * 3) as u8, (x + y) as u8, (x * y / 97) as u8]));
        for (from, px) in [(200, 169), (400, 325), (700, 650), (1000, 1000)] {
            let bytes = encoded(photo(from).into(), ImageFormat::Jpeg);
            let time = |f: &dyn Fn()| {
                let mut all: Vec<_> = (0..60).map(|_| { let t = std::time::Instant::now(); f(); t.elapsed().as_micros() }).collect();
                all.sort_unstable();
                all[30]
            };
            let whole = time(&|| { std::hint::black_box(decode(&bytes, px)); });
            let parse = time(&|| { std::hint::black_box(image::load_from_memory(&bytes).unwrap()); });
            let old = time(&|| {
                let img = image::load_from_memory(&bytes).unwrap().into_rgba8();
                std::hint::black_box(if from > px { image::imageops::resize(&img, px, px, image::imageops::FilterType::Triangle) } else { img });
            });
            println!("{from} -> {px}: разбор {parse} мкс, раньше всего {old} мкс, теперь {whole} мкс");
        }
    }
}
