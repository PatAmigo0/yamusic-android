//! Slint-кэш обложек поверх `yamusic_core::data::images::Loader`.
//!
//! Распакованная обложка живёт только в видеопамяти, здесь остаётся сжатый файл: он в десятки раз
//! меньше. Потерянную текстуру распаковывают заново те же потоки, что и загружают.

use i_slint_renderer_skia::{clear_texture_cache, set_image_remaker, set_texture_budget, DiscardableImage, Maker, Pixels};
use slint::Image;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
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

/// Уменьшить и обернуть картинку из памяти в `DiscardableImage`: буфер пикселей уйдёт после загрузки в GPU.
pub fn encoded_picture(img: &RgbaImage, file: Arc<[u8]>, px: u32) -> Image {
    picture(to_pixels(img), move || decode(&file, px).as_ref().map(to_pixels))
}

/// Картинка, которую по `make` можно нарисовать заново: её пиксели живут, пока их не заберёт видеочип.
pub fn picture(pixels: Pixels, make: impl Fn() -> Option<Pixels> + Send + Sync + 'static) -> Image {
    let image = DiscardableImage::image(pixels, Arc::new(make));
    UNSEEN_PICTURES.with(|(list, timer)| {
        list.borrow_mut().push((Instant::now(), image.clone()));
        if !timer.running() {
            timer.start(slint::TimerMode::SingleShot, UNSEEN, discard_expired);
        }
    });
    image
}

/// Освободить пиксели тех картинок, которые уже отстояли срок `UNSEEN` без показа.
fn discard_expired() {
    let now = Instant::now();
    let (expired, next) = UNSEEN_PICTURES.with(|(list, _)| {
        let mut list = list.borrow_mut();
        let mut expired = Vec::new();
        let mut kept = Vec::new();
        for (at, img) in list.drain(..) {
            if now.saturating_duration_since(at) >= UNSEEN {
                expired.push(img);
            } else {
                kept.push((at, img));
            }
        }
        let next = kept.first().map(|(at, _)| UNSEEN.saturating_sub(now.saturating_duration_since(*at)));
        *list = kept;
        (expired, next)
    });
    expired.iter().filter_map(DiscardableImage::of).for_each(|picture| picture.discard());
    if let Some(wait) = next {
        UNSEEN_PICTURES.with(|(_, timer)| {
            timer.start(slint::TimerMode::SingleShot, wait.max(Duration::from_millis(50)), discard_expired);
        });
    }
}

/// Освободить все невыгруженные пиксели сразу: окно свернули, памяти мало или вышли из аккаунта.
fn discard_unseen() {
    let list = UNSEEN_PICTURES.with(|(list, timer)| {
        timer.stop();
        list.take()
    });
    list.iter().filter_map(|(_, img)| DiscardableImage::of(img)).for_each(|picture| picture.discard());
}

/// Как получить пиксели картинки снова, в любом потоке.
fn maker(image: &Image) -> Option<Maker> {
    DiscardableImage::of(image).map(|picture| picture.maker())
}

/// Забрать уже распакованные пиксели свежей картинки и её `maker`, не запуская повторную распаковку.
pub fn take_ready(image: &Image) -> Option<(Option<Pixels>, Maker)> {
    let picture = DiscardableImage::of(image)?;
    let make = picture.maker();
    let pixels = picture.take_cached_pixels();
    Some((pixels, make))
}

fn key(url: &str, px: u32) -> String {
    format!("{url}#{px}")
}

struct Entry {
    image: Image,
    bytes: usize,
    tick: u64,
}

struct Waiting {
    gen: u64,
    list: Vec<(Ask, Waiter)>,
}

#[derive(Default)]
struct Inner {
    cache: HashMap<String, Entry>,
    bytes: usize,
    tick: u64,
    /// Ожидающие по ключу хранят свой `Ask` и поколение задачи, чтобы сбой отменённой in-flight
    /// загрузки не стирал нового ожидающего.
    waiting: HashMap<String, Waiting>,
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
    static UNSEEN_PICTURES: (RefCell<Vec<(Instant, Image)>>, slint::Timer) = (RefCell::default(), slint::Timer::default());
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
        let loader = Loader::new(|key, gen, picture| {
            // Копию пикселей делаем здесь: в UI-потоке она задержала бы кадр.
            let picture = picture.map(|p| (to_pixels(&p.image), p.file));
            with_current(move |images| images.done(key, gen, picture));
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

    /// Картинка текущего трека: снимается при быстром перелистывании на другой трек.
    pub fn get_track(&self, url: &str, px: u32, f: impl FnOnce(&Image) + 'static) {
        self.request(url, px, Ask::Track, f)
    }

    /// То же, но запрос снимается `cancel_pending`, если до него не дошла очередь.
    pub fn get_cancellable(&self, url: &str, px: u32, f: impl FnOnce(&Image) + 'static) {
        self.request(url, px, Ask::Page, f)
    }

    /// То же, но снимается ещё и при быстрой прокрутке, когда очередь переполняется.
    pub fn get_shown(&self, url: &str, px: u32, f: impl FnOnce(&Image) + 'static) {
        self.request(url, px, Ask::Shown, f)
    }

    /// Приготовить картинку заранее, когда больше делать нечего.
    pub fn prepare(&self, url: &str, px: u32) {
        self.request(url, px, Ask::Ahead, |_| {})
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
        if let Some(waiting) = inner.waiting.get_mut(&key) {
            waiting.list.push((ask, Box::new(f)));
            drop(inner);
            self.loader.promote(&key, ask);
            return;
        }
        let gen = tick;
        inner.waiting.insert(key.clone(), Waiting { gen, list: vec![(ask, Box::new(f))] });
        drop(inner);
        if let Some((old, old_gen)) = self.loader.enqueue(key, px, ask, gen) {
            self.forget(&old, old_gen);
        }
    }

    /// Картинка больше не понадобится.
    pub fn drop_cached(&self, url: &str, px: u32) {
        let mut inner = self.inner.borrow_mut();
        if let Some(e) = inner.cache.remove(&key(url, px)) {
            inner.bytes -= e.bytes;
        }
    }

    fn forget(&self, key: &str, gen: u64) {
        let waiters = {
            let mut inner = self.inner.borrow_mut();
            if inner.waiting.get(key).is_some_and(|w| w.gen == gen) {
                inner.waiting.remove(key)
            } else {
                None
            }
        };
        drop(waiters);
    }

    /// Снять только ожидающих, подходящих под `pred`; задача из очереди уходит, лишь когда
    /// у ключа не осталось ни одного другого ожидающего.
    fn cancel_matching(&self, pred: impl Fn(Ask) -> bool) {
        let mut dropped: Vec<Waiter> = Vec::new();
        let mut empty_keys: Vec<String> = Vec::new();
        let mut reprioritize: Vec<(String, Ask)> = Vec::new();
        {
            let mut inner = self.inner.borrow_mut();
            inner.waiting.retain(|key, waiting| {
                let list = &mut waiting.list;
                let before = list.len();
                let mut i = 0;
                while i < list.len() {
                    if pred(list[i].0) {
                        let (_, cb) = list.swap_remove(i);
                        dropped.push(cb);
                    } else {
                        i += 1;
                    }
                }
                if list.is_empty() {
                    empty_keys.push(key.clone());
                    false
                } else {
                    if list.len() != before {
                        if let Some(min_ask) = list.iter().map(|(a, _)| *a).min() {
                            reprioritize.push((key.clone(), min_ask));
                        }
                    }
                    true
                }
            });
        }
        drop(dropped);
        self.loader.remove_keys(&empty_keys);
        for (key, ask) in reprioritize {
            self.loader.set_ask(&key, ask);
        }
    }

    /// Убрать из очереди отменяемые запросы страницы, которые ещё не начали качать.
    pub fn cancel_pending(&self) {
        self.cancel_matching(|ask| ask >= Ask::Page);
    }

    /// Убрать из очереди обложки прежнего трека, не затрагивая общие загрузки страниц.
    pub fn cancel_track(&self) {
        self.cancel_matching(|ask| ask == Ask::Track);
    }

    /// Мало памяти: сбросить кэш сжатых файлов, непоказанные пиксели и GPU-текстуры, не ломая
    /// текущие пересоздания (`remade`) и активные загрузки видимого экрана.
    pub fn clear(&self) {
        discard_unseen();
        {
            let mut inner = self.inner.borrow_mut();
            inner.cache.clear();
            inner.cache.shrink_to_fit();
            inner.bytes = 0;
        }
        clear_texture_cache();
    }

    /// Выход из аккаунта: отменить очередь, забыть ждущих, сбросить `is_asked_for` и очистить текстуры.
    pub fn reset(&self) {
        let _ = self.loader.cancel_all();
        discard_unseen();
        let (waiters, remade) = {
            let mut inner = self.inner.borrow_mut();
            inner.cache.clear();
            inner.cache.shrink_to_fit();
            inner.bytes = 0;
            (
                std::mem::take(&mut inner.waiting),
                std::mem::take(&mut inner.remade),
            )
        };
        drop(waiters);
        for (_, image) in remade {
            if let Some(picture) = DiscardableImage::of(&image) {
                picture.put(None);
            }
        }
        clear_texture_cache();
    }

    /// Окно свернули: ждать показа больше некому.
    pub fn shrink(&self) {
        self.cancel_matching(|ask| ask == Ask::Ahead);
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

    fn done(&self, key: String, gen: u64, picture: Option<(Pixels, Arc<[u8]>)>) {
        let mut inner = self.inner.borrow_mut();
        let Some(waiting) = inner.waiting.get(&key) else {
            return;
        };
        let same_gen = waiting.gen == gen;
        let Some((pixels, file)) = picture else {
            if same_gen {
                inner.waiting.remove(&key);
            }
            return;
        };
        let waiters = inner.waiting.remove(&key).map(|w| w.list).unwrap_or_default();
        if waiters.is_empty() {
            return;
        }
        let bytes = file.len();
        let px = key.rsplit_once('#').and_then(|(_, px)| px.parse().ok()).unwrap_or(pixels.width().max(pixels.height()));
        let image = self::picture(pixels, move || decode(&file, px).as_ref().map(to_pixels));
        inner.tick += 1;
        let tick = inner.tick;
        inner.bytes += bytes;
        let cancel_key = (!same_gen).then(|| key.clone());
        inner.cache.insert(key, Entry { image: image.clone(), bytes, tick });
        Self::evict(&mut inner, FILES);
        drop(inner);
        if let Some(cancel_key) = cancel_key {
            self.loader.remove_keys(&[cancel_key]);
        }
        for (_, w) in waiters {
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
