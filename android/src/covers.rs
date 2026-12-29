//! Slint-кэш обложек поверх `yamusic_core::data::images::Loader`.
//!
//! Распакованная обложка живёт только в видеопамяти, здесь остаётся сжатый файл: он в десятки раз
//! меньше. Потерянную текстуру распаковывают заново те же потоки, что и загружают.

use i_slint_renderer_skia::{set_image_remaker, set_texture_budget, DiscardableImage, Maker, Pixels};
use slint::Image;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use yamusic_core::data::images::{decode, Ask, Loader, RgbaImage};

/// Сколько занимают сжатые файлы: сотни обложек.
const FILES: usize = 12 << 20;
/// Картинку, которую за это время не показали, при встрече распакуют снова.
const UNSEEN: Duration = Duration::from_secs(4);

/// Сколько памяти в телефоне.
fn total_memory() -> usize {
    static TOTAL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *TOTAL.get_or_init(|| parse_total(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default()))
}

fn parse_total(meminfo: &str) -> usize {
    let total = meminfo.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<usize>().ok());
    total.unwrap_or(0) * 1024
}

/// Сколько видеопамяти держать под обложки, которых сейчас не видно. `level` из настроек: 0 экономно, 1 обычно, 2 больше.
fn budget_for(total: usize, level: u8) -> usize {
    match level {
        0 => 8 << 20,
        1 => 24 << 20,
        _ => (total / 48).clamp(48 << 20, 256 << 20),
    }
}

type Waiter = Box<dyn FnOnce(&Image)>;

fn to_pixels(img: &RgbaImage) -> Pixels {
    Pixels::clone_from_slice(&img.pixels, img.width, img.height)
}

/// Картинка, которую по `make` можно нарисовать заново: её пиксели живут, пока их не заберёт видеочип.
pub fn picture(pixels: Pixels, make: impl Fn() -> Option<Pixels> + Send + Sync + 'static) -> Image {
    let image = DiscardableImage::image(pixels, Arc::new(make));
    UNSEEN_PICTURES.with(|(list, timer)| {
        list.borrow_mut().push(image.clone());
        // Отсчёт идёт от последней: пока страница грузится, её обложки ждут показа.
        timer.start(slint::TimerMode::SingleShot, UNSEEN, discard_unseen);
    });
    image
}

/// Освободить пиксели, до которых видеочип не дошёл: сжатых файлов хватит.
fn discard_unseen() {
    let list = UNSEEN_PICTURES.with(|(list, _)| list.take());
    list.iter().filter_map(DiscardableImage::of).for_each(|picture| picture.discard());
}

/// Как получить пиксели картинки снова, в любом потоке.
pub fn maker(image: &Image) -> Option<Maker> {
    DiscardableImage::of(image).map(|picture| picture.maker())
}

fn key(url: &str, px: u32) -> String {
    format!("{url}#{px}")
}

struct Entry {
    image: Image,
    bytes: usize,
    tick: u64,
}

#[derive(Default)]
struct Inner {
    cache: HashMap<String, Entry>,
    bytes: usize,
    tick: u64,
    waiting: HashMap<String, Vec<Waiter>>,
    /// Текстуру этих потеряли, пиксели делаются заново.
    remade: HashMap<u64, Image>,
}

/// Кэш обложек в UI-потоке с бюджетом по байтам сжатых файлов.
#[derive(Clone)]
pub struct Images {
    inner: Rc<RefCell<Inner>>,
    loader: Loader,
}

thread_local! {
    static CURRENT: RefCell<Option<Images>> = const { RefCell::new(None) };
    /// Новые картинки и когда перестать их ждать.
    static UNSEEN_PICTURES: (RefCell<Vec<Image>>, slint::Timer) = (RefCell::default(), slint::Timer::default());
}

/// Из рабочего потока к кэшу в UI-потоке.
fn with_current(f: impl FnOnce(&Images) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        CURRENT.with(|c| {
            if let Some(images) = c.borrow().as_ref() {
                f(images);
            }
        });
    });
}

impl Images {
    pub fn new() -> Images {
        let loader = Loader::new(|key, picture| {
            // Копию пикселей делаем здесь: в UI-потоке она задержала бы кадр.
            let picture = picture.map(|p| (to_pixels(&p.image), p.file));
            with_current(move |images| images.done(key, picture));
        });
        let images = Images { inner: Default::default(), loader };
        images.set_memory(1);
        CURRENT.with(|c| *c.borrow_mut() = Some(images.clone()));
        set_image_remaker(|image| {
            CURRENT.with(|c| {
                if let Some(images) = c.borrow().as_ref() {
                    images.remake(image);
                }
            });
        });
        images
    }

    pub fn set_memory(&self, level: u8) {
        set_texture_budget(budget_for(total_memory(), level));
    }

    /// Распаковать в фоне картинку, чью текстуру потеряли. Зовётся посреди кадра.
    fn remake(&self, image: Image) {
        let Some(make) = maker(&image) else { return };
        let mut inner = self.inner.borrow_mut();
        inner.tick += 1;
        let id = inner.tick;
        inner.remade.insert(id, image);
        self.loader.run(move || {
            let pixels = make();
            with_current(move |images| {
                let image = images.inner.borrow_mut().remade.remove(&id);
                if let Some(picture) = image.as_ref().and_then(DiscardableImage::of) {
                    picture.put(pixels);
                }
            });
        });
    }

    /// Дальше просят обложки другого куска страницы: он важнее прежних.
    pub fn start_batch(&self) {
        self.loader.start_batch();
    }

    /// `px` — сторона в физических пикселях. Колбэк вызывается сразу, если картинка уже в кэше.
    pub fn get(&self, url: &str, px: u32, f: impl FnOnce(&Image) + 'static) {
        self.request(url, px, Ask::Never, f)
    }

    /// То же, но запрос снимается `cancel_pending`, если до него не дошла очередь.
    pub fn get_cancellable(&self, url: &str, px: u32, f: impl FnOnce(&Image) + 'static) {
        self.request(url, px, Ask::Page, f)
    }

    /// То же, но снимается ещё и при быстрой прокрутке, когда очередь переполняется.
    pub fn get_shown(&self, url: &str, px: u32, f: impl FnOnce(&Image) + 'static) {
        self.request(url, px, Ask::Shown, f)
    }

    fn request(&self, url: &str, px: u32, ask: Ask, f: impl FnOnce(&Image) + 'static) {
        if url.trim_start_matches("https://").is_empty() {
            return;
        }
        let key = key(url, px);
        let mut inner = self.inner.borrow_mut();
        inner.tick += 1;
        let tick = inner.tick;
        if let Some(e) = inner.cache.get_mut(&key) {
            e.tick = tick;
            let image = e.image.clone();
            drop(inner);
            f(&image);
            return;
        }
        let first = !inner.waiting.contains_key(&key);
        inner.waiting.entry(key.clone()).or_default().push(Box::new(f));
        drop(inner);
        if !first {
            self.loader.promote(&key, ask);
            return;
        }
        if let Some(old) = self.loader.enqueue(key, px, ask) {
            self.forget(&old);
        }
    }

    /// Картинка больше не понадобится.
    pub fn drop_cached(&self, url: &str, px: u32) {
        let mut inner = self.inner.borrow_mut();
        if let Some(e) = inner.cache.remove(&key(url, px)) {
            inner.bytes -= e.bytes;
        }
    }

    fn forget(&self, key: &str) {
        let waiters = self.inner.borrow_mut().waiting.remove(key);
        drop(waiters);
    }

    /// Убрать из очереди отменяемые запросы, которые ещё не начали качать.
    pub fn cancel_pending(&self) {
        for key in self.loader.cancel_pending() {
            self.forget(&key);
        }
    }

    pub fn clear(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.cache.clear();
        inner.bytes = 0;
    }

    /// Окно свернули: ждать показа больше некому.
    pub fn shrink(&self) {
        discard_unseen();
    }

    fn evict(inner: &mut Inner, limit: usize) {
        while inner.bytes > limit && inner.cache.len() > 1 {
            let Some(oldest) = inner.cache.iter().min_by_key(|(_, e)| e.tick).map(|(k, _)| k.clone()) else { break };
            if let Some(e) = inner.cache.remove(&oldest) {
                inner.bytes = inner.bytes.saturating_sub(e.bytes);
            }
        }
    }

    fn done(&self, key: String, picture: Option<(Pixels, Arc<[u8]>)>) {
        let mut inner = self.inner.borrow_mut();
        let waiters = inner.waiting.remove(&key).unwrap_or_default();
        let Some((pixels, file)) = picture else { return };
        let bytes = file.len();
        let px = key.rsplit_once('#').and_then(|(_, px)| px.parse().ok()).unwrap_or(pixels.width().max(pixels.height()));
        let image = self::picture(pixels, move || decode(&file, px).as_ref().map(to_pixels));
        inner.tick += 1;
        let tick = inner.tick;
        inner.bytes += bytes;
        inner.cache.insert(key, Entry { image: image.clone(), bytes, tick });
        Self::evict(&mut inner, FILES);
        drop(inner);
        for w in waiters {
            w(&image);
        }
    }
}

#[cfg(test)]
#[test]
fn budget_follows_the_memory_of_the_phone() {
    let small = parse_total("MemTotal:        2000000 kB\nMemFree: 1 kB");
    let big = parse_total("MemTotal:       15800000 kB");
    assert_eq!([0, 1, 2].map(|level| budget_for(small, level) >> 20), [8, 24, 48]);
    assert_eq!([0, 1, 2].map(|level| budget_for(big, level) >> 20), [8, 24, 256]);
    assert_eq!(budget_for(parse_total(""), 2) >> 20, 48);
}
