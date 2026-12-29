//! Slint-кэш обложек поверх `yamusic_core::data::images::Loader`.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use yamusic_core::data::images::{Ask, Loader};

/// Меньше нельзя: экран крупных обложек вытеснял бы сам себя.
const MIN_BUDGET: usize = 24 << 20;

/// Сколько памяти в телефоне.
fn total_memory() -> usize {
    static TOTAL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *TOTAL.get_or_init(|| parse_total(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default()))
}

fn parse_total(meminfo: &str) -> usize {
    let total = meminfo.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<usize>().ok());
    total.unwrap_or(0) * 1024
}

/// Сколько памяти занимают обложки. `level` из настроек: 0 экономно, 1 обычно, 2 больше.
fn budget_for(total: usize, level: u8) -> usize {
    match level {
        0 => MIN_BUDGET,
        1 => (total / 120).clamp(MIN_BUDGET, 96 << 20),
        _ => (total / 48).clamp(2 * MIN_BUDGET, 256 << 20),
    }
}

type Waiter = Box<dyn FnOnce(&Image)>;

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
    budget: usize,
    tick: u64,
    waiting: HashMap<String, Vec<Waiter>>,
}

/// Кэш обложек в UI-потоке с бюджетом по байтам.
#[derive(Clone)]
pub struct Images {
    inner: Rc<RefCell<Inner>>,
    loader: Loader,
}

thread_local! {
    static CURRENT: RefCell<Option<Images>> = const { RefCell::new(None) };
}

impl Images {
    pub fn new() -> Images {
        let loader = Loader::new(|key, img| {
            // Копию пикселей делаем здесь: в UI-потоке она задержала бы кадр.
            let img = img.map(|i| SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&i.pixels, i.width, i.height));
            let _ = slint::invoke_from_event_loop(move || {
                CURRENT.with(|c| {
                    if let Some(images) = c.borrow().as_ref() {
                        images.done(key, img);
                    }
                });
            });
        });
        let images = Images { inner: Default::default(), loader };
        images.set_memory(1);
        CURRENT.with(|c| *c.borrow_mut() = Some(images.clone()));
        images
    }

    pub fn set_memory(&self, level: u8) {
        let mut inner = self.inner.borrow_mut();
        inner.budget = budget_for(total_memory(), level);
        let budget = inner.budget;
        Self::evict(&mut inner, budget);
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

    /// Окно свернули: остаются только обложки, которые видели последними.
    pub fn shrink(&self) {
        let mut inner = self.inner.borrow_mut();
        let few = inner.budget / 4;
        Self::evict(&mut inner, few);
    }

    fn evict(inner: &mut Inner, limit: usize) {
        while inner.bytes > limit && inner.cache.len() > 1 {
            let Some(oldest) = inner.cache.iter().min_by_key(|(_, e)| e.tick).map(|(k, _)| k.clone()) else { break };
            if let Some(e) = inner.cache.remove(&oldest) {
                inner.bytes = inner.bytes.saturating_sub(e.bytes);
            }
        }
    }

    fn done(&self, key: String, img: Option<SharedPixelBuffer<Rgba8Pixel>>) {
        let mut inner = self.inner.borrow_mut();
        let waiters = inner.waiting.remove(&key).unwrap_or_default();
        let Some(img) = img else { return };
        let bytes = img.as_bytes().len();
        let image = Image::from_rgba8(img);
        inner.tick += 1;
        let tick = inner.tick;
        inner.bytes += bytes;
        inner.cache.insert(key, Entry { image: image.clone(), bytes, tick });
        let budget = inner.budget;
        Self::evict(&mut inner, budget);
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
    assert_eq!([0, 1, 2].map(|level| budget_for(small, level) >> 20), [24, 24, 48]);
    assert_eq!([0, 1, 2].map(|level| budget_for(big, level) >> 20), [24, 96, 256]);
    assert_eq!(budget_for(parse_total(""), 1), MIN_BUDGET);
}
