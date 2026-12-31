//! Настоящий интерфейс приложения в двух окнах с одними и теми же случайными касаниями и данными.
//! Первое перерисовывает только изменившееся, второе рисует всё. Кадры обязаны совпасть.
//!
//! `run.sh <первое зерно> <зёрен на процесс> <шагов> <процессов>`, с `GL=1` на видеочипе.
//! `GL=1 NO_READ=1 partial-check bench` меряет процессорное время обычных экранов,
//! `bench-wave` движение волны, `bench-player` открытый плеер. `shots ПАПКА` снимает экраны.
use i_slint_core::partial_renderer::DirtyRegion;
use i_slint_core::renderer::DrawOutcome;
use i_slint_renderer_skia::{DiscardableImage, Pixels, SkiaRenderer, SkiaSharedContext, Surface};
use slint::platform::{Platform, PlatformError, PointerEventButton, Renderer, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Image, LogicalPosition, Model, ModelRc, PhysicalSize, SharedString, VecModel, Window};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

#[macro_use]
extern crate yamusic_core;

slint::include_modules!();

// The wave below the interface is the app's own as well.
#[allow(dead_code)]
#[path = "../../../android/src/mood.rs"]
mod mood;
#[allow(dead_code)]
#[path = "../../../android/src/rate/choice.rs"]
mod rate_choice;
#[allow(dead_code)]
#[path = "../../../android/src/pulse.rs"]
mod pulse;
#[allow(dead_code)]
#[path = "../../../android/src/wave_audio.rs"]
mod wave_audio;
mod shots;
mod wave_layer;
#[allow(dead_code)]
#[path = "../../../android/src/wave_gl.rs"]
mod wave_gl;
#[allow(dead_code)]
#[path = "../../../android/src/look.rs"]
mod look;
/// What look.rs asks the phone for.
mod sys {
    pub fn wallpaper_tones() -> Option<[u32; crate::look::TONES.len()]> { None }
}

const SCALE: f32 = 1.3125;
/// Skia's software rasterizer smooths an edge a little differently when it draws only a part of it.
const LIMIT: u8 = 48;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 { (self.next() >> 11) % n }
    fn unit(&mut self) -> f32 { self.below(10_001) as f32 / 10_000. }
    fn flag(&mut self) -> bool { self.below(2) == 0 }
}

struct Buffer { surface: skia_safe::Surface, frame: Option<u64> }
struct Shared { buffers: Vec<Buffer>, frame: u64, shown: usize, repainted: f64, partial_frames: u64, seen: Vec<u8>, spent: Duration, gpu: usize }
struct TestSurface { partial: bool, state: Rc<RefCell<Shared>> }

fn raster(size: PhysicalSize) -> skia_safe::Surface {
    let info = skia_safe::ImageInfo::new((size.width as i32, size.height as i32), skia_safe::ColorType::RGBA8888, skia_safe::AlphaType::Premul, None);
    let mut surface = skia_safe::surfaces::raster(&info, None, None).unwrap();
    surface.canvas().clear(skia_safe::Color::MAGENTA);
    surface
}

impl Surface for TestSurface {
    fn new(_: &SkiaSharedContext, _: Arc<dyn raw_window_handle::HasWindowHandle + Sync + Send>, _: Arc<dyn raw_window_handle::HasDisplayHandle + Sync + Send>,
        _: PhysicalSize, _: Option<i_slint_core::graphics::RequestedGraphicsAPI>, _: bool) -> Result<Self, PlatformError> { unreachable!() }
    fn name(&self) -> &'static str { "test" }
    fn render(&self, _: &Window, size: PhysicalSize,
        callback: &dyn Fn(&skia_safe::Canvas, Option<&mut skia_safe::gpu::DirectContext>, u8) -> Result<Option<DirtyRegion>, PlatformError>,
        _: &RefCell<Option<Box<dyn FnMut()>>>) -> Result<DrawOutcome, PlatformError> {
        let (mut surface, age, index) = {
            let mut state = self.state.borrow_mut();
            state.frame += 1;
            let (frame, index) = (state.frame, (state.shown + 1) % state.buffers.len());
            let age = state.buffers[index].frame.map_or(0, |drawn| frame - drawn);
            state.buffers[index].frame = Some(frame);
            (state.buffers[index].surface.clone(), age, index)
        };
        let canvas = surface.canvas();
        canvas.save();
        let region = callback(canvas, None, age as u8)?;
        canvas.restore();
        let mut state = self.state.borrow_mut();
        state.shown = index;
        if let Some(region) = region {
            let area: f32 = region.iter().map(|b| b.area()).sum();
            state.partial_frames += 1;
            state.repainted += (area * SCALE * SCALE / (size.width * size.height) as f32).min(1.) as f64;
        }
        Ok(DrawOutcome::Success)
    }
    fn resize_event(&self, _: PhysicalSize) -> Result<(), PlatformError> { Ok(()) }
    fn bits_per_pixel(&self) -> Result<u8, PlatformError> { Ok(32) }
    fn use_partial_rendering(&self) -> bool { self.partial }
}

/// The app's own OpenGL surface over a window nobody sees: buffers, their ages and the damage
/// regions are the driver's.
/// What this thread has computed, without the waiting for the GPU.
fn cpu_time() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

struct GlSurface { inner: i_slint_renderer_skia::opengl_surface::OpenGLSurface, partial: bool, buffers: gbm::Surface<()>, held: RefCell<std::collections::VecDeque<gbm::BufferObject<()>>>, state: Rc<RefCell<Shared>> }
struct Handles { device: Rc<gbm::Device<std::fs::File>>, surface: *mut std::ffi::c_void }
impl raw_window_handle::HasDisplayHandle for Handles {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        use gbm::AsRaw;
        let handle = raw_window_handle::GbmDisplayHandle::new(std::ptr::NonNull::new(self.device.as_raw() as *mut _).unwrap());
        Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(raw_window_handle::RawDisplayHandle::Gbm(handle)) })
    }
}
impl raw_window_handle::HasWindowHandle for Handles {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let handle = raw_window_handle::GbmWindowHandle::new(std::ptr::NonNull::new(self.surface).unwrap());
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw_window_handle::RawWindowHandle::Gbm(handle)) })
    }
}
thread_local!(static DEVICE: Rc<gbm::Device<std::fs::File>> = Rc::new(gbm::Device::new(std::fs::OpenOptions::new().read(true).write(true).open("/dev/dri/renderD128").unwrap()).unwrap()));
impl GlSurface {
    fn create(partial: bool, size: PhysicalSize, state: Rc<RefCell<Shared>>) -> Self {
        use gbm::AsRaw;
        let device = DEVICE.with(|d| d.clone());
        let buffers = device.create_surface::<()>(size.width, size.height, gbm::Format::Xrgb8888, gbm::BufferObjectFlags::RENDERING).unwrap();
        #[allow(clippy::arc_with_non_send_sync)]
        let handles = Arc::new(Handles { device, surface: buffers.as_raw() as *mut _ });
        let config = glutin::config::ConfigTemplateBuilder::new().with_transparency(false).with_alpha_size(0);
        let fits = |config: &glutin::config::Config| { let glutin::config::Config::Egl(config) = config; config.native_visual() == gbm::Format::Xrgb8888 as u32 };
        let inner = i_slint_renderer_skia::opengl_surface::OpenGLSurface::new_with_config(handles.clone(), handles, size, None, config, Some(&fits)).unwrap();
        assert!(inner.use_partial_rendering(), "the driver tells no buffer age");
        GlSurface { inner, partial, buffers, held: Default::default(), state }
    }
}
impl Surface for GlSurface {
    fn new(_: &SkiaSharedContext, _: Arc<dyn raw_window_handle::HasWindowHandle + Sync + Send>, _: Arc<dyn raw_window_handle::HasDisplayHandle + Sync + Send>,
        _: PhysicalSize, _: Option<i_slint_core::graphics::RequestedGraphicsAPI>, _: bool) -> Result<Self, PlatformError> { unreachable!() }
    fn name(&self) -> &'static str { "gl test" }
    fn with_graphics_api(&self, callback: &mut dyn FnMut(slint::GraphicsAPI<'_>)) {
        // Two windows, two contexts: the notifier of one must not work in the other's.
        self.inner.with_active_surface(&mut || {}).unwrap();
        self.inner.with_graphics_api(callback)
    }
    fn with_active_surface(&self, callback: &mut dyn FnMut()) -> Result<(), PlatformError> { self.inner.with_active_surface(callback) }
    fn render(&self, window: &Window, size: PhysicalSize,
        callback: &dyn Fn(&skia_safe::Canvas, Option<&mut skia_safe::gpu::DirectContext>, u8) -> Result<Option<DirtyRegion>, PlatformError>,
        pre: &RefCell<Option<Box<dyn FnMut()>>>) -> Result<DrawOutcome, PlatformError> {
        let started = cpu_time();
        let _ = self.inner.render(window, size, &|canvas, context, age| {
            let region = callback(canvas, context, age)?;
            if let Some(region) = &region {
                let mut state = self.state.borrow_mut();
                state.partial_frames += 1;
                state.repainted += (region.iter().map(|b| b.area()).sum::<f32>() * SCALE * SCALE / (size.width * size.height) as f32).min(1.) as f64;
            }
            Ok(region)
        }, pre)?;
        self.state.borrow_mut().spent += cpu_time() - started;
        let gpu = self.inner.gpu_cache_bytes();
        self.state.borrow_mut().gpu = gpu;
        let buffer = unsafe { self.buffers.lock_front_buffer() }.unwrap();
        if std::env::var_os("NO_READ").is_none() {
            self.state.borrow_mut().seen = buffer.map(0, 0, size.width, size.height, |map| {
                let (stride, row) = (map.stride() as usize, size.width as usize * 4);
                map.buffer().chunks(stride).take(size.height as usize).flat_map(|line| line[..row].iter().enumerate().map(|(i, b)| if i % 4 == 3 { 255 } else { *b })).collect()
            }).unwrap();
        }
        // The screen keeps a buffer for a while, that makes the others older.
        let mut held = self.held.borrow_mut();
        held.push_back(buffer);
        if held.len() > 2 { held.pop_front(); }
        Ok(DrawOutcome::Success)
    }
    fn resize_event(&self, size: PhysicalSize) -> Result<(), PlatformError> { self.inner.resize_event(size) }
    fn bits_per_pixel(&self) -> Result<u8, PlatformError> { Ok(24) }
    fn use_partial_rendering(&self) -> bool { self.partial }
    fn set_damage_region(&self, region: &DirtyRegion, scale: i_slint_core::lengths::ScaleFactor, size: PhysicalSize) { self.inner.set_damage_region(region, scale, size) }
    fn free_gpu_resources(&self) { self.inner.free_gpu_resources() }
}

struct Adapter { window: Window, renderer: SkiaRenderer, size: PhysicalSize, dirty: Cell<bool>, state: Rc<RefCell<Shared>> }
impl WindowAdapter for Adapter {
    fn window(&self) -> &Window { &self.window }
    fn size(&self) -> PhysicalSize { self.size }
    fn renderer(&self) -> &dyn Renderer { &self.renderer }
    fn request_redraw(&self) { self.dirty.set(true) }
}

thread_local! {
    static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static NEXT: RefCell<Option<(bool, PhysicalSize)>> = const { RefCell::new(None) };
    static MADE: RefCell<Option<Rc<Adapter>>> = const { RefCell::new(None) };
}
struct Host;
impl Platform for Host {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let (partial, size) = NEXT.take().expect("one window at a time");
        let count = if partial { 3 } else { 1 };
        let state = Rc::new(RefCell::new(Shared {
            buffers: (0..count).map(|_| Buffer { surface: raster(size), frame: None }).collect(), frame: 0, shown: 0, repainted: 0., partial_frames: 0, seen: Vec::new(), spent: Duration::ZERO, gpu: 0 }));
        let surface: Box<dyn Surface> = if std::env::var_os("GL").is_some() {
            Box::new(GlSurface::create(partial, size, state.clone()))
        } else {
            Box::new(TestSurface { partial, state: state.clone() })
        };
        let mut surface = Some(surface);
        let adapter = Rc::<Adapter>::new_cyclic(|weak| Adapter {
            window: Window::new(weak.clone() as _),
            renderer: SkiaRenderer::new_with_surface(&SkiaSharedContext::default(), surface.take().unwrap()),
            size, dirty: Cell::new(true), state,
        });
        MADE.set(Some(adapter.clone()));
        Ok(adapter)
    }
    fn duration_since_start(&self) -> Duration { NOW.get() }
}

fn window(partial: bool, size: PhysicalSize) -> (App, Rc<Adapter>) {
    window_of(partial, size, App::new)
}
fn window_of<T: ComponentHandle>(partial: bool, size: PhysicalSize, make: impl FnOnce() -> Result<T, PlatformError>) -> (T, Rc<Adapter>) {
    NEXT.set(Some((partial, size)));
    let app = make().unwrap();
    app.show().unwrap();
    let adapter = MADE.take().expect("the window exists");
    adapter.window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: SCALE });
    adapter.window.dispatch_event(WindowEvent::Resized { size: size.to_logical(SCALE) });
    adapter.window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    (app, adapter)
}

fn picture(n: u64) -> Image { picture_of(n, 48) }
/// Every other one keeps no pixels, as covers in the app.
fn picture_of(n: u64, side: u32) -> Image {
    if n % 2 == 1 { return Image::from_rgba8(pixels_of(n, side)); }
    DiscardableImage::image(pixels_of(n, side), Arc::new(move || Some(pixels_of(n, side))))
}
fn pixels_of(n: u64, side: u32) -> Pixels {
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(side, side);
    for (i, px) in buffer.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i as u64 % side as u64, i as u64 / side as u64);
        *px = slint::Rgba8Pixel { r: (n * 67 + x * 3) as u8, g: (n * 131 + y * 4) as u8, b: (n * 29 + x + y) as u8, a: 255 };
    }
    buffer
}

thread_local!(static LOST: RefCell<Vec<Image>> = const { RefCell::new(Vec::new()) });

/// Textures hardly fit, so that pictures are lost and made again all the time.
fn lose_pictures() {
    i_slint_renderer_skia::set_texture_budget(30_000);
    i_slint_renderer_skia::set_image_remaker(|image| LOST.with_borrow_mut(|lost| lost.push(image)));
}

/// What the threads of the app do.
fn remake_pictures() {
    for image in LOST.take() {
        let picture = DiscardableImage::of(&image).unwrap();
        picture.put((picture.maker())());
    }
}

const WORDS: [&str; 9] = ["Трек", "Очень длинное название, которое не влезет в строку никогда", "Йод", "fjord Ägypten", "Группа и друзья", "", "Волна", "Концерт 12", "Q̂j"];
fn word(r: &mut Rng) -> SharedString { WORDS[r.below(9) as usize].into() }
fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> { ModelRc::new(VecModel::from(items)) }

fn block(r: &mut Rng, pics: &[Image], kind: i32) -> PBlock {
    let pic = |r: &mut Rng| if r.below(4) == 0 { Image::default() } else { pics[r.below(pics.len() as u64) as usize].clone() };
    let color = |r: &mut Rng| slint::Color::from_rgb_u8(r.below(256) as u8, r.below(256) as u8, r.below(256) as u8);
    let has_rows = matches!(kind, 3 | 27);
    let cards = if has_rows { 0 } else { 1 + r.below(9) };
    let cards = (0..cards).map(|_| PCard { title: word(r), subtitle: word(r), sub2: word(r), cover: pic(r), cover2: pic(r), round: r.flag(), explicit: r.flag(),
        bg: color(r), fg: color(r), plate: r.below(5) == 0, month: "фев".into(), day: "12".into(), weekday: "пн".into() }).collect();
    let rows = if has_rows { 1 + r.below(12) } else { 0 };
    let rows = (0..rows).map(|i| PRow { id: i.to_string().into(), title: word(r), subtitle: word(r), cover: pic(r), explicit: r.flag(), pos: (i + 1).to_string().into(), best: r.flag() }).collect();
    let chips = if matches!(kind, 14 | 6) { vec!["Одна".into(), "Другая".into(), "Третья вкладка".into()] } else { vec![] };
    PBlock { kind, title: word(r), subtitle: word(r), more: r.flag(), cards: model(cards), rows: model(rows), chips: model(chips), chip: r.below(3) as i32, image: pic(r),
        text: "Текст страницы, который переносится на несколько строк, потому что он длинный.".into(), bg: color(r), liked: r.flag(), disliked: r.flag() }
}

fn page(r: &mut Rng, pics: &[Image]) -> PPage {
    let n = 1 + r.below(9);
    let mut blocks: Vec<_> = (0..n).map(|_| { let kind = 1 + r.below(28) as i32; block(r, pics, kind) }).collect();
    let overlay = r.below(3) == 0;
    if overlay { let kind = if r.flag() { 16 } else { 26 }; blocks.insert(0, block(r, pics, kind)); }
    PPage { title: word(r), overlay, search: r.below(8) == 0, has_search: r.flag(), has_sort: r.flag(), root: r.flag(), loading: r.below(9) == 0,
        error: if r.below(12) == 0 { "Не удалось загрузить: нет связи с сервером".into() } else { "".into() }, blocks: model(blocks) }
}

type Step = Box<dyn Fn(&App, &Window)>;
struct Script { rng: Rng, pics: Vec<Image>, at: LogicalPosition, down: bool, size: slint::LogicalSize }
impl Script {
    fn step(&mut self) -> (String, Step) {
        let r = &mut self.rng;
        let near = |r: &mut Rng, p: LogicalPosition, d: f32| LogicalPosition::new(p.x + (r.unit() - 0.5) * d * 0.4, p.y + (r.unit() - 0.5) * d);
        if self.down {
            // A finger on the screen mostly moves and then leaves.
            if r.below(3) > 0 {
                self.at = near(r, self.at, 160.);
                let position = self.at;
                return (format!("move {position:?}"), Box::new(move |_, w| w.dispatch_event(WindowEvent::PointerMoved { position })));
            }
            self.down = false;
            let position = self.at;
            return (format!("up {position:?}"), Box::new(move |_, w| {
                w.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
                w.dispatch_event(WindowEvent::PointerExited);
            }));
        }
        let pic = self.pics[r.below(self.pics.len() as u64) as usize].clone();
        match r.below(27) {
            0..=7 => {
                self.at = LogicalPosition::new(r.unit() * self.size.width, r.unit() * self.size.height);
                self.down = true;
                let position = self.at;
                (format!("down {position:?}"), Box::new(move |_, w| w.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left })))
            }
            8 | 9 => { let p = page(r, &self.pics); let kinds: Vec<_> = p.blocks.iter().map(|b| b.kind).collect(); (format!("page {kinds:?}"), Box::new(move |a, _| { a.global::<Pages>().set_page(clone_page(&p)); a.global::<Pages>().set_shown(true); })) }
            10 => { let shown = r.below(4) > 0; (format!("shown {shown}"), Box::new(move |a, _| a.global::<Pages>().set_shown(shown))) }
            11 | 12 => { let v = r.unit(); (format!("progress {v}"), Box::new(move |a, _| { a.global::<Now>().set_progress(v); a.global::<Now>().set_position_text(format!("{}:07", (v * 9.) as i32).into()); })) }
            13 => { let (t, u) = (word(r), word(r)); (format!("title {t}"), Box::new(move |a, _| { let n = a.global::<Now>(); n.set_has_track(true); n.set_title(t.clone()); n.set_artists(u.clone()); })) }
            14 => ("cover".into(), Box::new(move |a, _| { a.global::<Now>().set_cover(pic.clone()); a.global::<Now>().set_cover_big(pic.clone()); })),
            15 => { let v = r.flag(); let ready = r.below(4) > 0; (format!("playing {v}, ready {ready}"), Box::new(move |a, _| { a.global::<Now>().set_playing(v); a.global::<Now>().set_on(v); a.global::<Now>().set_can_seek(ready); })) }
            16 => { let v = r.flag(); (format!("liked {v}"), Box::new(move |a, _| { a.global::<Now>().set_liked(v); a.global::<Pages>().set_here(v); })) }
            17 => { let t = if r.flag() { "Воспроизведение переведено на «Колонка»" } else { "" }; (format!("toast {t}"), Box::new(move |a, _| a.global::<Now>().set_toast(t.into()))) }
            18 => { let v = -r.unit() * 900.; (format!("scroll {v}"), Box::new(move |a, _| a.global::<Pages>().set_scroll(v))) }
            19 => { let v = r.flag(); (format!("dark {v}"), Box::new(move |a, _| a.global::<T>().set_dark(v))) }
            20 => { let v = r.below(3) as i32; (format!("tab {v}"), Box::new(move |a, _| a.set_tab(v))) }
            21 => {
                // One card or row of the shown page, as when its cover arrives.
                let (b, i) = (r.below(9) as usize, r.below(9) as usize);
                (format!("cover of {b}/{i}"), Box::new(move |a, _| {
                    let Some(block) = a.global::<Pages>().get_page().blocks.row_data(b) else { return };
                    if let Some(mut card) = block.cards.row_data(i) { card.cover = pic.clone(); block.cards.set_row_data(i, card); }
                    if let Some(mut row) = block.rows.row_data(i) { row.cover = pic.clone(); block.rows.set_row_data(i, row); }
                }))
            }
            22 => { let v = r.below(6) as i32 - 1; (format!("lyric {v}"), Box::new(move |a, _| { let n = a.global::<Now>(); n.set_has_lyrics(true); n.set_lyric(v); })) }
            23 => { let v = r.below(7) as i32; (format!("profile {v}"), Box::new(move |a, _| a.global::<Prof>().set_screen(v))) }
            25 => { let code = if r.flag() { "en" } else { "" }; (format!("language {code:?}"), Box::new(move |_, _| slint::select_bundled_translation(code).unwrap())) }
            24 => { let n = r.below(5) as i32; let v = r.flag(); (format!("sheet {n} {v}"), Box::new(move |a, _| { let p = a.global::<Pages>(); match n { 0 => p.set_menu_open(v), 1 => p.set_pick_open(v), 2 => p.set_sort_open(v), 3 => p.set_about_open(v), _ => p.set_viewer_open(v) } })) }
            _ => { let n = 1 + r.below(8); let list: Vec<_> = (0..n).map(|_| Row { title: word(r), subtitle: word(r), cover: self.pics[r.below(4) as usize].clone(), explicit: r.flag() }).collect();
                (format!("queue of {n}"), Box::new(move |a, _| { let g = a.global::<Now>(); g.set_queue(model(list.clone())); g.set_similar(model(list.clone())); g.set_playlists(model(list.clone())); })) }
        }
    }
}

/// Each window gets models of its own: a cover that arrives goes to both separately.
fn clone_page(p: &PPage) -> PPage {
    let mut copy = p.clone();
    copy.blocks = model(p.blocks.iter().map(|b| { let mut c = b.clone(); c.cards = model(b.cards.iter().collect()); c.rows = model(b.rows.iter().collect()); c }).collect());
    copy
}

fn prepare(app: &App, pics: &[Image]) {
    app.set_logged_in(true);
    app.set_started(true);
    look::apply(app, false);
    look::draw_wave(app);
    look::run_wave(app);
    let icon = slint::Image::load_from_svg_data(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 4h16v16H4z M8 8l8 4-8 4z" fill="black" fill-rule="evenodd"/></svg>"#).unwrap();
    let icons = app.global::<Icons>();
    icons.set_play(icon.clone());
    icons.set_pause(icon.clone());
    icons.set_like(icon.clone());
    icons.set_liked(icon.clone());
    icons.set_tab_concerts(icon.clone());
    icons.set_download(icon);
    let now = app.global::<Now>();
    now.set_lyrics(model((0..12).map(|i| format!("Строка песни номер {i}").into()).collect()));
    now.set_artist_cards(model((0..2).map(|i| ArtistCard { name: "Группа".into(), listeners: "1 234 за месяц".into(), photo: pics[i].clone(), color: slint::Color::from_rgb_u8(80, 40, 90), liked: i == 0 }).collect()));
    app.set_wheel(model((0..8).map(|i| WheelCard { name: format!("Волна {i}").into(), description: "волна".into(), cover: pics[i % pics.len()].clone(), round: i % 2 == 0, blob: pics[i % pics.len()].clone() }).collect()));
    app.set_wheel_offset(app.get_wheel_home());
    app.global::<Prof>().set_eq_gains(model(vec![0.; 10]));
    app.global::<Prof>().set_languages(model(vec![ChoiceText { title: "Русский".into(), text: "".into() }, ChoiceText { title: "English".into(), text: "Английский".into() }]));
}

fn pixels(state: &RefCell<Shared>) -> Vec<u8> {
    let mut state = state.borrow_mut();
    if !state.seen.is_empty() { return state.seen.clone(); }
    let shown = state.shown;
    let surface = &mut state.buffers[shown].surface;
    let info = surface.image_info();
    let mut out = vec![0; info.compute_min_byte_size()];
    assert!(surface.read_pixels(&info, &mut out, info.min_row_bytes(), (0, 0)));
    out
}

fn save(name: &str, size: PhysicalSize, data: &[u8]) { image::save_buffer(name, data, size.width, size.height, image::ColorType::Rgba8).unwrap(); }

/// Both windows draw at the same moments: a list guesses its height from the rows it has drawn.
fn draw(a: &Adapter, b: &Adapter) {
    remake_pictures();
    let (x, y) = (a.dirty.take(), b.dirty.take());
    if x || y || a.window.has_active_animations() || b.window.has_active_animations() {
        let _ = a.renderer.render().unwrap();
        let _ = b.renderer.render().unwrap();
    }
}

/// Window-thread time of ordinary screens: `partial-check bench`, with GL=1 NO_READ=1.
fn bench() {
    // As big as covers are on a phone, and enough of them for a page.
    let pics: Vec<_> = (0..40).map(|n| picture_of(n, 325)).collect();
    let size = PhysicalSize::new(1080, 2400);
    let mut made = Vec::new();
    for partial in [true, false] {
        let (app, adapter) = window(partial, size);
        prepare(&app, &pics);
        let mut rng = Rng(77);
        let blocks: Vec<_> = [1, 27, 20, 1, 3, 2, 3, 20, 27].iter().map(|kind| block(&mut rng, &pics, *kind)).collect();
        app.global::<Pages>().set_page(PPage { title: "Страница".into(), root: true, blocks: model(blocks), ..Default::default() });
        app.global::<Pages>().set_shown(true);
        let now = app.global::<Now>();
        now.set_has_track(true); now.set_title("Трек".into()); now.set_artists("Группа".into()); now.set_playing(true);
        made.push((partial, app, adapter));
    }
    let scenes: [(&str, fn(&App, u32)); 5] = [
        ("track strip moves", |a, i| a.global::<Now>().set_progress(i as f32 / 400.)),
        ("scroll", |a, i| a.global::<Pages>().set_scroll(-4. * (i % 300) as f32)),
        ("new covers all the time", |a, i| {
            // Every tenth frame another cover, as when one scrolls through concerts.
            if i % 10 == 0 {
                let b = a.global::<Pages>().get_page().blocks.row_data(2).unwrap();
                let at = (i / 10) as usize % b.cards.row_count();
                let mut c = b.cards.row_data(at).unwrap();
                c.cover = picture_of(i as u64, 650);
                b.cards.set_row_data(at, c);
            }
            a.global::<Pages>().set_scroll(-1. * (i % 300) as f32);
        }),
        ("like toggles", |a, i| a.global::<Pages>().set_here(i % 2 == 0)),
        ("one cover arrives", |a, i| { let b = a.global::<Pages>().get_page().blocks.row_data(0).unwrap(); let mut c = b.cards.row_data(0).unwrap(); c.title = i.to_string().into(); b.cards.set_row_data(0, c); }),
    ];
    for (name, act) in scenes {
        for (partial, app, adapter) in &made {
            app.global::<Pages>().set_scroll(0.);
            let mut each = Vec::new();
            let looked = adapter.state.borrow().partial_frames;
            for i in 0..400u32 {
                act(app, i);
                NOW.set(NOW.get() + Duration::from_millis(8));
                slint::platform::update_timers_and_animations();
                let before = adapter.state.borrow().spent;
                let _ = adapter.renderer.render().unwrap();
                if i >= 100 { each.push((adapter.state.borrow().spent - before).as_secs_f64() * 1e3); }
            }
            each.sort_by(f64::total_cmp);
            println!("{name:20} {} {:.3} ms, slowest 5% {:.3} ms, average {:.3}, frames with a search {}, GPU cache {} MB", if *partial { "partial" } else { "whole  " }, each[each.len() / 2], each[each.len() * 95 / 100], each.iter().sum::<f64>() / each.len() as f64, adapter.state.borrow().partial_frames - looked, adapter.state.borrow().gpu >> 20);
        }
    }
}

/// The same for the moving wave: `partial-check bench-wave`, with GL=1 NO_READ=1.
fn bench_wave() {
    let pics: Vec<_> = (0..8).map(|n| picture_of(n, 325)).collect();
    for partial in [true, false] {
        let (app, adapter) = window(partial, PhysicalSize::new(1080, 2400));
        wave_gl::install_wave(&app, Rc::new(wave_gl::Scene::default()), Default::default());
        prepare(&app, &pics);
        let now = app.global::<Now>();
        now.set_has_track(true); now.set_title("Трек".into()); now.set_artists("Группа".into()); now.set_playing(true);
        app.global::<Prof>().set_wave_pace(1);
        let _ = adapter.renderer.render().unwrap();
        std::thread::sleep(Duration::from_millis(700));
        let (mut each, mut looks) = (Vec::new(), 0);
        for i in 0..1200 {
            // A screen of 120 Hz and a wave of 30.
            NOW.set(NOW.get() + Duration::from_micros(8333));
            slint::platform::update_timers_and_animations();
            if !adapter.dirty.take() { continue; }
            looks += 1;
            let before = adapter.state.borrow().spent;
            let _ = adapter.renderer.render().unwrap();
            if i > 120 { each.push((adapter.state.borrow().spent - before).as_secs_f64() * 1e3); }
        }
        each.sort_by(f64::total_cmp);
        println!("wave moves {} {:.3} ms a frame, slowest 5% {:.3} ms, {} frames in 10 s, {} partial, repainted {:.0}%", if partial { "partial" } else { "whole  " }, each[each.len() / 2], each[each.len() * 95 / 100], looks,
            adapter.state.borrow().partial_frames, 100. * adapter.state.borrow().repainted / adapter.state.borrow().partial_frames.max(1) as f64);
    }
}

/// The same for the open player: `partial-check bench-player`, with GL=1 NO_READ=1.
fn bench_player() {
    let pics: Vec<_> = (0..8).map(|n| picture_of(n, 325)).collect();
    for (name, pace, playing) in [("paused", 1, false), ("still", 0, true), ("30 a second", 1, true), ("60 a second", 2, true)] {
        let (app, adapter) = window(true, PhysicalSize::new(1080, 2400));
        i_slint_renderer_skia::set_underlay_query(|| i_slint_renderer_skia::Underlay::None);
        prepare(&app, &pics);
        app.global::<Prof>().set_wave_pace(pace);
        open_player(&app, &adapter);
        app.global::<Now>().set_playing(playing);
        pass(&adapter, 600);
        let (mut each, mut frames) = (Vec::new(), 0);
        for i in 0..1200 {
            // A screen of 120 Hz, the track is asked for its place five times a second.
            NOW.set(NOW.get() + Duration::from_micros(8333));
            slint::platform::update_timers_and_animations();
            if i % 24 == 0 { app.global::<Now>().set_progress(0.5 + i as f32 / 24_000.); }
            if !adapter.dirty.take() { continue; }
            frames += 1;
            let before = adapter.state.borrow().spent;
            let _ = adapter.renderer.render().unwrap();
            each.push((adapter.state.borrow().spent - before).as_secs_f64() * 1e3);
        }
        let all: f64 = each.iter().sum();
        each.sort_by(f64::total_cmp);
        println!("seek bar {name:12} {:.3} ms a frame, slowest 5% {:.3} ms, {frames} frames in 10 s, {:.2}% of a core", each[each.len() / 2], each[each.len() * 95 / 100], all / 100.);
    }
}

/// Time goes on by `ms`, frame after frame.
fn pass(adapter: &Adapter, ms: u64) {
    for _ in 0..ms.div_ceil(8) {
        NOW.set(NOW.get() + Duration::from_millis(8));
        slint::platform::update_timers_and_animations();
        if adapter.dirty.take() || adapter.window.has_active_animations() { let _ = adapter.renderer.render().unwrap(); }
    }
}

fn tap(adapter: &Adapter, position: LogicalPosition) {
    adapter.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    pass(adapter, 150);
    adapter.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    adapter.window.dispatch_event(WindowEvent::PointerExited);
}

/// A track plays, and its strip below a page is tapped.
fn open_player(app: &App, adapter: &Adapter) {
    let now = app.global::<Now>();
    now.set_has_track(true); now.set_title("Трек".into()); now.set_artists("Группа".into());
    now.set_playing(true); now.set_can_seek(true); now.set_progress(0.6);
    app.global::<Pages>().set_shown(true);
    pass(adapter, 50);
    let size = adapter.size.to_logical(adapter.window.scale_factor());
    let above = if size.width >= 600. { 0. } else { 72. };
    tap(adapter, LogicalPosition::new(size.width / 2., size.height - above - 40.));
    pass(adapter, 900);
    assert!(app.get_player_open());
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("shots") {
        slint::platform::set_platform(Box::new(Host)).unwrap();
        return shots::run(&std::env::args().nth(2).expect("папка для снимков"));
    }
    if std::env::args().nth(1).as_deref() == Some("bench-player") {
        slint::platform::set_platform(Box::new(Host)).unwrap();
        return bench_player();
    }
    if std::env::args().nth(1).as_deref() == Some("bench-wave") {
        slint::platform::set_platform(Box::new(Host)).unwrap();
        return bench_wave();
    }
    if std::env::args().nth(1).as_deref() == Some("bench") {
        slint::platform::set_platform(Box::new(Host)).unwrap();
        return bench();
    }
    let args: Vec<u64> = std::env::args().skip(1).map(|a| a.parse().unwrap()).collect();
    let (first, seeds, steps) = (args[0], args[1], args[2]);
    slint::platform::set_platform(Box::new(Host)).unwrap();
    lose_pictures();
    let pics: Vec<_> = (0..8).map(picture).collect();
    let mut ms = (0., 0.);
    let (mut bad, mut drift, mut late, mut frames, mut repainted, mut partial) = (0, 0, 0, 0u64, 0., 0u64);
    for seed in first..first + seeds {
        let wide = seed % 5 == 4;
        let size = if wide { PhysicalSize::new(900, 520) } else { PhysicalSize::new(500, 1040) };
        let (a, aw) = window(true, size);
        let (b, bw) = window(false, size);
        let waves: Rc<RefCell<Option<wave_gl::Wave>>> = Default::default();
        let scenes = [0, 1].map(|_| Rc::new(wave_gl::Scene::default()));
        if std::env::var_os("GL").is_some() {
            // The last one answers what changed: the window that asks is the partial one.
            wave_gl::install_wave(&b, scenes[1].clone(), Default::default());
            wave_gl::install_wave(&a, scenes[0].clone(), waves.clone());
        } else {
            i_slint_renderer_skia::set_underlay_query(|| i_slint_renderer_skia::Underlay::None);
        }
        for app in [&a, &b] { prepare(app, &pics); app.global::<Prof>().set_wave_pace(1 + (seed % 3) as i32); }
        let mut script = Script { rng: Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1), pics: pics.clone(), at: LogicalPosition::default(), down: false, size: size.to_logical(SCALE) };
        if std::env::var_os("GL").is_some() {
            // The wave lives by the real clock and fades in during its first moments.
            draw(&aw, &bw);
            std::thread::sleep(Duration::from_millis(700));
        }
        let mut history = Vec::new();
        'seed: for step in 0..steps {
            let (name, act) = script.step();
            for (app, adapter) in [(&a, &aw), (&b, &bw)] { act(app, &adapter.window); }
            history.push(name);
            // A wave that has moved is far from where it was.
            for scene in &scenes { scene.time.set(step as f32 * 1.7); }
            // Half of the runs stay on the wave, or it would hardly be seen.
            if seed % 2 == 1 && step % 40 < 32 {
                for app in [&a, &b] {
                    app.global::<Pages>().set_shown(false);
                    app.global::<Prof>().set_screen(0);
                    app.global::<Now>().set_playing(step % 40 > 6);
                }
            }
            for _ in 0..1 + script.rng.below(4) {
                NOW.set(NOW.get() + Duration::from_millis([8, 16, 33, 120, 400][script.rng.below(5) as usize]));
                slint::platform::update_timers_and_animations();
                draw(&aw, &bw);
                frames += 1;
                let compare = || {
                    let (x, y) = (pixels(&aw.state), pixels(&bw.state));
                    let differ = x.iter().zip(&y).enumerate().filter(|(_, (p, q))| p.abs_diff(**q) > LIMIT).map(|(i, _)| i / 4).collect::<Vec<_>>();
                    (x, y, differ)
                };
                let (mut x, mut y, mut differ) = compare();
                // A list learns its height while it's drawn: what follows from it may come a frame later.
                for _ in 0..3 {
                    if differ.is_empty() { break; }
                    NOW.set(NOW.get() + Duration::from_millis(16));
                    slint::platform::update_timers_and_animations();
                    draw(&aw, &bw);
                    (x, y, differ) = compare();
                    if differ.is_empty() { late += 1; }
                }
                if !differ.is_empty() {
                    // Lists that guessed their heights differently aren't stale pixels: those go away when
                    // the same window is repainted whole.
                    aw.renderer.mark_whole();
                    let _ = aw.renderer.render().unwrap();
                    // The whole window needs pictures that were lost, and gets them a frame later.
                    draw(&aw, &bw);
                    y = pixels(&aw.state);
                    differ = x.iter().zip(&y).enumerate().filter(|(_, (p, q))| p.abs_diff(**q) > LIMIT).map(|(i, _)| i / 4).collect::<Vec<_>>();
                    if differ.len() < 16 {
                        drift += 1;
                        println!("drift of {} bytes at step {step}: {}", differ.len(), history[history.len().saturating_sub(4)..].join(" | "));
                        break 'seed;
                    }
                }
                if !differ.is_empty() {
                    bad += 1;
                    let (w, xs, ys) = (size.width as usize, differ.iter().map(|i| i % size.width as usize), differ.iter().map(|i| i / size.width as usize));
                    let (x0, x1, y0, y1) = (xs.clone().min().unwrap(), xs.max().unwrap(), ys.clone().min().unwrap(), ys.max().unwrap());
                    let most = x.iter().zip(&y).map(|(p, q)| p.abs_diff(*q)).max().unwrap();
                    println!("seed {seed} step {step}: up to {most}, {} bytes differ in x {x0}..{x1} y {y0}..{y1} of {w}x{}", differ.len(), size.height);
                    println!("   last steps: {}", history[history.len().saturating_sub(7)..].join(" | "));
                    save(&format!("bad-{seed}-partial.png"), size, &x);
                    save(&format!("bad-{seed}-full.png"), size, &y);
                    break 'seed;
                }
            }
        }
        if std::env::var_os("LOOK").is_some() {
            println!("   seed {seed}: wave visible {}, drawn {}, pace {}", a.get_wave_visible(), waves.borrow().is_some(), a.get_wave_pace());
            save(&format!("look-{seed}.png"), size, &pixels(&aw.state));
        }
        let s = aw.state.borrow();
        repainted += s.repainted;
        partial += s.partial_frames;
        let whole = bw.state.borrow().spent;
        ms = (ms.0 + s.spent.as_secs_f64() * 1e3, ms.1 + whole.as_secs_f64() * 1e3);
        a.hide().unwrap();
        b.hide().unwrap();
    }
    if std::env::var_os("GL").is_some() { println!("   window thread: {:.2} ms per partial frame, {:.2} ms per whole one", ms.0 / frames as f64, ms.1 / frames as f64); }
    println!("sum {bad} {frames} {partial} {repainted} {late} {drift}");
}

#[cfg(test)]
#[test]
fn a_lost_picture_is_asked_for_once_and_drawn_when_it_comes() {
    use i_slint_core::properties::PropertyTracker;
    lose_pictures();
    let image = picture(0);
    let picture = DiscardableImage::of(&image).unwrap();
    assert!(picture.take_pixels(&image).is_some() && !picture.is_ready());

    let drawing = Box::pin(PropertyTracker::<false, ()>::default());
    assert!(drawing.as_ref().evaluate(|| picture.take_pixels(&image)).is_none());
    assert!(picture.take_pixels(&image).is_none());
    assert_eq!(LOST.with_borrow(|lost| lost.len()), 1);
    assert!(!drawing.is_dirty());

    remake_pictures();
    assert!(drawing.is_dirty() && picture.is_ready());
    assert!(picture.take_pixels(&image).is_some());
}

#[cfg(test)]
#[test]
fn old_gpus_are_told_from_new_ones() {
    use i_slint_renderer_skia::opengl_surface::spoils_partial_frames;
    for bad in ["Mali-T880", "Mali-450 MP", "Adreno (TM) 308"] { assert!(spoils_partial_frames(bad), "{bad}"); }
    for good in ["Mali-G925-Immortalis MC11", "Mali-G52", "Adreno (TM) 630", "Adreno (TM) 530", "PowerVR Rogue GE8320"] { assert!(!spoils_partial_frames(good), "{good}"); }
}

#[cfg(test)]
#[test]
fn src_in_color_filter_matches_offscreen_colorize() {
    let mut data = vec![0u8; 8 * 8 * 4];
    for i in 0..64 {
        let a = ((i * 4) % 256) as u8;
        data[i * 4..i * 4 + 4].copy_from_slice(&[a, a, a, a]);
    }
    let info = skia_safe::ImageInfo::new((8, 8), skia_safe::ColorType::RGBA8888, skia_safe::AlphaType::Premul, None);
    let img = skia_safe::images::raster_from_data(&info, skia_safe::Data::new_copy(&data), 8 * 4).unwrap();
    for (tint, opacity) in [
        (skia_safe::Color::from_argb(255, 255, 200, 0), 1.0f32),
        (skia_safe::Color::from_argb(140, 220, 230, 240), 1.0f32),
        (skia_safe::Color::from_argb(140, 220, 230, 240), 0.5f32),
    ] {
        let mut off = skia_safe::surfaces::raster_n32_premul((8, 8)).unwrap();
        let mut cp = skia_safe::Paint::default();
        cp.set_image_filter(skia_safe::image_filters::blend(
            skia_safe::BlendMode::SrcIn,
            skia_safe::image_filters::image(img.clone(), None, None, None),
            skia_safe::image_filters::shader(skia_safe::shaders::color(tint), None),
            None,
        ));
        off.canvas().draw_paint(&cp);
        let baked = off.image_snapshot();

        let mut s1 = skia_safe::surfaces::raster_n32_premul((8, 8)).unwrap();
        s1.canvas().clear(skia_safe::Color::from_argb(255, 30, 40, 50));
        let mut p1 = skia_safe::Paint::default();
        p1.set_alpha_f(opacity);
        s1.canvas().draw_image(&baked, (0, 0), Some(&p1));

        let mut s2 = skia_safe::surfaces::raster_n32_premul((8, 8)).unwrap();
        s2.canvas().clear(skia_safe::Color::from_argb(255, 30, 40, 50));
        let mut p2 = skia_safe::Paint::default();
        p2.set_alpha_f(opacity);
        p2.set_color_filter(skia_safe::color_filters::blend(tint, skia_safe::BlendMode::SrcIn));
        s2.canvas().draw_image(&img, (0, 0), Some(&p2));

        let (mut b1, mut b2) = (vec![0u8; 8 * 8 * 4], vec![0u8; 8 * 8 * 4]);
        let dst_info = skia_safe::ImageInfo::new((8, 8), skia_safe::ColorType::RGBA8888, skia_safe::AlphaType::Premul, None);
        assert!(s1.read_pixels(&dst_info, &mut b1, 8 * 4, (0, 0)));
        assert!(s2.read_pixels(&dst_info, &mut b2, 8 * 4, (0, 0)));
        // Direct color_filter avoids the extra 8-bit premul rounding of the offscreen surface,
        // so it matches exact f32 blending within 1 and the offscreen path within 2.
        let bg = [30.0f32, 40.0, 50.0];
        let tc = [tint.r() as f32, tint.g() as f32, tint.b() as f32];
        let ta = tint.a() as f32 / 255.0;
        let mut max_exact = 0u8;
        for i in 0..64 {
            let a_eff = (((i * 4) % 256) as f32 / 255.0) * ta * opacity;
            for c in 0..3 {
                let want = (tc[c] * a_eff + bg[c] * (1.0 - a_eff)).round() as u8;
                max_exact = max_exact.max(b2[i * 4 + c].abs_diff(want));
            }
        }
        let max_diff = b1.iter().zip(&b2).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
        assert!(max_exact <= 1 && max_diff <= 2, "exact={max_exact} offscreen={max_diff} tint={tint:?} opacity={opacity}");
    }
}

#[cfg(test)]
#[test]
fn discardable_take_cached_pixels_never_runs_maker() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let image = DiscardableImage::image(
        pixels_of(7, 16),
        Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
            Some(pixels_of(7, 16))
        }),
    );
    let picture = DiscardableImage::of(&image).unwrap();
    assert!(picture.take_cached_pixels().is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    picture.add_upload();
    assert!(picture.is_ready());
    assert!(picture.take_cached_pixels().is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// How many pixels differ to the eye.
#[cfg(test)]
fn diff_count(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > 8)).count()
}

#[cfg(test)]
impl Adapter {
    fn frame(&self) -> Vec<u8> {
        slint::platform::update_timers_and_animations();
        let _ = self.renderer.render().unwrap();
        pixels(&self.state)
    }

    /// `take_snapshot` with the alpha multiplied in, as frames have it.
    fn snapshot(&self) -> Vec<u8> {
        use i_slint_core::renderer::RendererSealed;
        let premul = |c: u8, a: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
        self.renderer.take_snapshot().unwrap().as_bytes().chunks_exact(4)
            .flat_map(|p| [premul(p[0], p[3]), premul(p[1], p[3]), premul(p[2], p[3]), p[3]]).collect()
    }
}

#[cfg(test)]
mod small {
    slint::slint! {
        export component Covers inherits Window {
            in property <image> plain;
            in property <image> sliced;
            background: black;
            HorizontalLayout {
                Image { source: root.plain; }
                Image { source: root.plain; colorize: @linear-gradient(90deg, #ff4000, #00c0ff); }
                Image { source: root.sliced; width: 90px; height: 90px; }
            }
        }
        export component Tinted inherits Window {
            in property <image> glyph;
            in property <color> tint;
            background: black;
            Image { x: 0px; width: 40px; height: 40px; source: root.glyph; colorize: root.tint; }
            Path {
                x: 40px; width: 40px; height: 40px; viewbox-width: 10; viewbox-height: 10; fill: root.tint;
                MoveTo { x: 0; y: 0; } LineTo { x: 10; y: 0; } LineTo { x: 10; y: 10; } LineTo { x: 0; y: 10; } Close {}
            }
        }
        export component Stripes inherits Window {
            in property <length> scroll;
            in property <color> late: red;
            background: black;
            for i in 40: Rectangle { y: root.scroll + i * 60px; height: 50px; background: i < 10 ? gray : root.late; }
        }
        export component Row inherits Window {
            in property <length> cards;
            out property <int> clicks;
            out property <length> place: row.content-x;
            row := Flickable {
                content-width: root.cards;
                content-height: self.height;
                TouchArea { clicked => { root.clicks += 1; } }
            }
        }
    }
}

/// A texture made of `pixels()` counts as shown as well as one made of `take_pixels()`.
#[cfg(test)]
#[test]
fn a_cover_uploaded_after_a_loss_is_made_again_for_a_snapshot() {
    let image = DiscardableImage::image(pixels_of(7, 16), Arc::new(|| Some(pixels_of(7, 16))));
    let picture = DiscardableImage::of(&image).unwrap();
    assert!(picture.pixels().is_some());
    picture.discard();
    assert!(picture.snapshot_pixels().is_none(), "nobody has seen it yet");
    picture.add_upload();
    picture.remove_upload();
    assert!(picture.snapshot_pixels().is_some());
}

#[cfg(test)]
#[test]
fn a_snapshot_shows_every_cover_the_window_shows() {
    let _ = slint::platform::set_platform(Box::new(Host));
    let size = PhysicalSize::new(420, 160);
    let covers = [picture_of(2, 48), picture_of(4, 48)];
    let [first, second] = [(); 2].map(|()| {
        let (app, adapter) = window_of(true, size, small::Covers::new);
        app.set_plain(covers[0].clone());
        let mut sliced = covers[1].clone();
        sliced.set_nine_slice_edges(8, 8, 8, 8);
        app.set_sliced(sliced);
        (app, adapter)
    });
    let pics = covers.each_ref().map(|c| DiscardableImage::of(c).unwrap());
    let empty = vec![0; (size.width * size.height * 4) as usize];
    let shown = [&first, &second].map(|(_, adapter)| adapter.frame());
    for ((_, adapter), frame) in [&first, &second].into_iter().zip(&shown) {
        assert!(diff_count(&empty, frame) > 3 * 48 * 48, "all three are on the screen");
        assert_eq!(diff_count(frame, &adapter.snapshot()), 0, "the snapshot lost a cover");
    }
    assert!(pics.iter().all(|p| p.cached_pixels().is_none()), "the pixels are gone, only the textures are left");

    first.1.renderer.free_gpu_resources();
    assert!(pics[0].is_uploaded(), "the other window still has its texture");
    assert_eq!(diff_count(&shown[1], &second.1.snapshot()), 0, "the first window took the cover away from the second");
    second.1.renderer.free_gpu_resources();
    assert!(!pics[0].is_uploaded());
    first.0.hide().unwrap();
    second.0.hide().unwrap();
}

#[cfg(test)]
#[test]
fn every_tint_reaches_the_icon_and_the_path() {
    let _ = slint::platform::set_platform(Box::new(Host));
    let size = PhysicalSize::new(105, 53);
    let (app, adapter) = window_of(true, size, small::Tinted::new);
    app.set_glyph(Image::load_from_svg_data(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4"><rect width="4" height="4"/></svg>"#).unwrap());
    // More colors than the renderer keeps filters for, twice: some are found, others made again.
    for i in (0..40u8).chain(0..40).chain([39, 39, 38]) {
        let (r, g, b, a) = (i * 6, 255 - i * 5, 90, if i % 3 == 0 { 128 } else { 255 });
        app.set_tint(slint::Color::from_argb_u8(a, r, g, b));
        let frame = adapter.frame();
        let want = [r, g, b].map(|c| ((u16::from(c) * u16::from(a) + 127) / 255) as u8);
        for (what, x) in [("icon", 26), ("path", 78)] {
            let at = (26 * size.width as usize + x) * 4;
            assert!((0..3).all(|c| frame[at + c].abs_diff(want[c]) <= 1), "{what} {i}: {:?}, not {want:?}", &frame[at..at + 3]);
        }
    }
    app.hide().unwrap();
}

/// While everything moves, the frames don't note what they draw. What came into view meanwhile has
/// to be noted once the movement ends, and the window has to come to rest.
#[cfg(test)]
#[test]
fn what_a_scroll_brings_into_view_still_changes_after_it() {
    let _ = slint::platform::set_platform(Box::new(Host));
    let (app, adapter) = window_of(true, PhysicalSize::new(262, 262), small::Stripes::new);
    let frame = |ms: u64| {
        NOW.set(NOW.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
        let asked = adapter.dirty.take();
        if asked { let _ = adapter.renderer.render().unwrap(); }
        asked
    };
    (0..5).for_each(|_| { frame(16); });
    let searched = adapter.state.borrow().partial_frames;
    for i in 1..=25 {
        app.set_scroll(-40. * i as f32);
        assert!(frame(8), "every step of the scroll is drawn, step {i}");
    }
    assert!(adapter.state.borrow().partial_frames - searched < 5, "the scroll is painted whole");

    // Nothing has noted the color of the stripes that are in view now.
    let before = pixels(&adapter.state);
    app.set_late(slint::Color::from_rgb_u8(0, 200, 0));
    let asked: Vec<_> = (0..30).map(|_| frame(8)).collect();
    assert!(asked[..5].iter().any(|a| *a), "the movement ended: a frame notes everything");
    assert!(asked[10..].iter().all(|a| !a), "the window comes to rest: {asked:?}");
    assert_ne!(diff_count(&before, &pixels(&adapter.state)), 0, "the stripes changed their color");

    app.set_late(slint::Color::from_rgb_u8(0, 0, 200));
    assert!(frame(16), "noted by now: the change asks for a frame by itself");
    app.hide().unwrap();
}

trait MarkWhole { fn mark_whole(&self); }
impl MarkWhole for SkiaRenderer {
    fn mark_whole(&self) {
        use i_slint_core::renderer::RendererSealed;
        self.mark_dirty_region(i_slint_core::lengths::LogicalRect::new(Default::default(), i_slint_core::lengths::LogicalSize::new(2000., 2000.)).into());
    }
}

#[cfg(test)]
#[test]
fn a_row_that_shrinks_under_the_finger_lets_the_card_be_tapped() {
    let _ = slint::platform::set_platform(Box::new(Host));
    let (app, adapter) = window_of(true, PhysicalSize::new(262, 132), small::Row::new);
    let at = |x: f32| LogicalPosition::new(x, 50.);
    let button = PointerEventButton::Left;
    let drag = |cards: f32| {
        app.set_cards(400.);
        adapter.frame();
        adapter.window.dispatch_event(WindowEvent::PointerPressed { position: at(120.), button });
        app.set_cards(cards);
        for x in [100., 80.] {
            NOW.set(NOW.get() + Duration::from_millis(16));
            slint::platform::update_timers_and_animations();
            adapter.window.dispatch_event(WindowEvent::PointerMoved { position: at(x) });
        }
        let place = app.get_place();
        adapter.window.dispatch_event(WindowEvent::PointerReleased { position: at(80.), button });
        (app.get_clicks(), place)
    };
    assert_eq!(drag(150.), (1, 0.), "nothing to scroll: the drag belongs to the card");
    let (clicks, place) = drag(400.);
    assert!(clicks == 1 && place < 0., "a long row scrolls as before: {place}");
    app.hide().unwrap();
}

#[cfg(test)]
#[test]
fn dynamic_icon_source_and_snapshot_update_visible_pixels() {
    let _ = slint::platform::set_platform(Box::new(Host));
    let size = PhysicalSize::new(500, 1040);
    let (app, adapter) = window(true, size);
    app.set_logged_in(true);
    app.set_started(true);
    look::apply(&app, false);
    let now = app.global::<Now>();
    now.set_has_track(true);
    now.set_title("Трек".into());
    now.set_artists("Группа".into());
    now.set_playing(false);
    let cover = picture_of(2, 96);
    now.set_cover(cover.clone());

    let render = || adapter.frame();

    // 1. First launch starts with empty Icons::default(); once SVGs arrive, pixels must appear.
    let frame_empty = render();

    let svg_play = Image::load_from_svg_data(
        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="2" y="2" width="20" height="20" fill="black"/></svg>"#,
    ).unwrap();
    let svg_pause = Image::load_from_svg_data(
        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="3" y="3" width="3" height="18" fill="black"/><rect x="18" y="3" width="3" height="18" fill="black"/></svg>"#,
    ).unwrap();
    let icons = app.global::<Icons>();
    icons.set_play(svg_play);
    icons.set_pause(svg_pause);

    let frame_play = render();
    assert!(
        diff_count(&frame_empty, &frame_play) > 20,
        "empty icon must redraw once SVG source arrives"
    );

    // 2. Switching between two same-sized SVGs on the same Image item must repaint it.
    now.set_playing(true);
    let frame_pause = render();
    assert!(
        diff_count(&frame_play, &frame_pause) > 20,
        "same-size play/pause SVG swap must change visible pixels"
    );

    // 3. take_snapshot after a small partial frame must return the whole screen (including uploaded
    // DiscardableImage covers whose CPU pixels were discarded) and keep partial state intact.
    let pic = DiscardableImage::of(&cover).unwrap();
    assert!(pic.is_uploaded() && pic.cached_pixels().is_none(), "cover must be uploaded with discarded CPU copy");
    now.set_progress(0.42);
    let frame_before_snap = render();
    assert_eq!(
        diff_count(&frame_before_snap, &adapter.snapshot()),
        0,
        "take_snapshot must render the whole window, not only the last dirty rect"
    );

    now.set_playing(false);
    let frame_after_snap = render();
    assert!(
        diff_count(&frame_before_snap, &frame_after_snap) > 20,
        "partial rendering after take_snapshot must still repaint subsequent changes"
    );
    app.hide().unwrap();
}
