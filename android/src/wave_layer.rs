//! Волна отдельным слоем под окном. Интерфейс над ней не перерисовывается: система сама складывает
//! слои и растягивает маленькую картинку волны на весь экран. Нужен Android 10, на старых волну
//! рисует под интерфейсом `wave_gl.rs`.

use glow::HasContext;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

type Ptr = *mut c_void;

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// `AHardwareBuffer_Desc`.
#[repr(C)]
struct BufferDesc {
    width: u32,
    height: u32,
    layers: u32,
    format: u32,
    usage: u64,
    stride: u32,
    rfu0: u32,
    rfu1: u64,
}

const RGBX: u32 = 2;
/// Читает видеочип, рисует видеочип, показывает сам экран.
const USAGE: u64 = 1 << 8 | 1 << 9 | 1 << 11;
const NATIVE_BUFFER: u32 = 0x3140;
const NATIVE_FENCE: u32 = 0x3144;
const EGL_NONE: i32 = 0x3038;
/// GL рисует снизу вверх, а буфер экрана идёт сверху вниз.
const MIRROR_VERTICAL: i32 = 2;
const OPAQUE: i8 = 2;

macro_rules! api {
    ($($name:ident: $symbol:literal $kind:ty,)*) => {
        #[derive(Clone, Copy)]
        struct Api { $($name: $kind,)* }
        impl Api {
            /// `None`: система старше Android 10 или драйвер чего-то не умеет.
            fn load() -> Option<Api> {
                let find = finder()?;
                // SAFETY: подписи взяты из заголовков NDK и расширений EGL, пустой адрес отсеян.
                Some(Api { $($name: unsafe { std::mem::transmute::<Ptr, $kind>(find($symbol)?) },)* })
            }
        }
    };
}

api! {
    create_control: c"ASurfaceControl_createFromWindow" unsafe extern "C" fn(Ptr, *const c_char) -> Ptr,
    release_control: c"ASurfaceControl_release" unsafe extern "C" fn(Ptr),
    begin: c"ASurfaceTransaction_create" unsafe extern "C" fn() -> Ptr,
    delete: c"ASurfaceTransaction_delete" unsafe extern "C" fn(Ptr),
    apply: c"ASurfaceTransaction_apply" unsafe extern "C" fn(Ptr),
    set_z: c"ASurfaceTransaction_setZOrder" unsafe extern "C" fn(Ptr, Ptr, i32),
    set_visibility: c"ASurfaceTransaction_setVisibility" unsafe extern "C" fn(Ptr, Ptr, i8),
    set_buffer: c"ASurfaceTransaction_setBuffer" unsafe extern "C" fn(Ptr, Ptr, Ptr, i32),
    set_geometry: c"ASurfaceTransaction_setGeometry" unsafe extern "C" fn(Ptr, Ptr, *const Rect, *const Rect, i32),
    set_transparency: c"ASurfaceTransaction_setBufferTransparency" unsafe extern "C" fn(Ptr, Ptr, i8),
    set_on_complete: c"ASurfaceTransaction_setOnComplete" unsafe extern "C" fn(Ptr, Ptr, unsafe extern "C" fn(Ptr, Ptr)),
    previous_release: c"ASurfaceTransactionStats_getPreviousReleaseFenceFd" unsafe extern "C" fn(Ptr, Ptr) -> i32,
    allocate: c"AHardwareBuffer_allocate" unsafe extern "C" fn(*const BufferDesc, *mut Ptr) -> i32,
    free: c"AHardwareBuffer_release" unsafe extern "C" fn(Ptr),
    display: c"eglGetCurrentDisplay" unsafe extern "C" fn() -> Ptr,
    context: c"eglGetCurrentContext" unsafe extern "C" fn() -> Ptr,
    client_buffer: c"eglGetNativeClientBufferANDROID" unsafe extern "C" fn(Ptr) -> Ptr,
    create_image: c"eglCreateImageKHR" unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, *const i32) -> Ptr,
    destroy_image: c"eglDestroyImageKHR" unsafe extern "C" fn(Ptr, Ptr) -> u32,
    image_to_texture: c"glEGLImageTargetTexture2DOES" unsafe extern "C" fn(u32, Ptr),
    create_sync: c"eglCreateSyncKHR" unsafe extern "C" fn(Ptr, u32, *const i32) -> Ptr,
    destroy_sync: c"eglDestroySyncKHR" unsafe extern "C" fn(Ptr, Ptr) -> u32,
    dup_fence: c"eglDupNativeFenceFDANDROID" unsafe extern "C" fn(Ptr, Ptr) -> i32,
    choreographer: c"AChoreographer_getInstance" unsafe extern "C" fn() -> Ptr,
    post_delayed: c"AChoreographer_postFrameCallbackDelayed64" unsafe extern "C" fn(Ptr, unsafe extern "C" fn(i64, Ptr), Ptr, u32),
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref()
}

/// Звать до появления окна: оно станет прозрачным там, где интерфейс ничего не рисует.
pub fn prepare() {
    if is_possible() {
        crate::sys::let_layers_through();
    }
}

/// Система умеет показывать волну отдельным слоем.
pub fn is_possible() -> bool {
    api().is_some()
}

/// Позвать `run` в начале обновления экрана, которое придёт не раньше чем через `wait`. Таймер
/// сбивался бы с ритма экрана.
pub fn on_refresh(wait: Duration, run: impl FnOnce() + 'static) {
    unsafe extern "C" fn call(_: i64, run: Ptr) {
        // SAFETY: указатель отдан ниже, зовут один раз и в этом же потоке.
        (unsafe { Box::from_raw(run.cast::<Box<dyn FnOnce()>>()) })();
    }
    let Some(api) = api() else { return };
    let run: Box<Box<dyn FnOnce()>> = Box::new(Box::new(run));
    // SAFETY: зовём из потока окна, у него есть свой цикл событий.
    unsafe { (api.post_delayed)((api.choreographer)(), call, Box::into_raw(run).cast(), wait.as_millis() as u32) };
}

/// Волна движется `frames` раз в секунду: экрану можно не спешить.
pub fn moved(ui: &crate::App, frames: f32) {
    crate::rate::decorated(ui, frames);
}

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: i32) -> Ptr;
    fn dlsym(library: Ptr, name: *const c_char) -> Ptr;
    fn close(fd: i32) -> i32;
    fn poll(fds: *mut PollFd, count: u64, timeout: i32) -> i32;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

fn finder() -> Option<impl Fn(&CStr) -> Option<Ptr>> {
    // SAFETY: библиотеки системные, имена кончаются нулём.
    let (android, egl) = unsafe { (dlopen(c"libandroid.so".as_ptr(), 2), dlopen(c"libEGL.so".as_ptr(), 2)) };
    if android.is_null() || egl.is_null() {
        return None;
    }
    let by_name = unsafe { dlsym(egl, c"eglGetProcAddress".as_ptr()) };
    if by_name.is_null() {
        return None;
    }
    // SAFETY: подпись из заголовка EGL.
    let by_name = unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn(*const c_char) -> Ptr>(by_name) };
    Some(move |name: &CStr| {
        let places = [unsafe { dlsym(android, name.as_ptr()) }, unsafe { dlsym(egl, name.as_ptr()) }];
        let found = places.into_iter().find(|p| !p.is_null()).unwrap_or_else(|| unsafe { by_name(name.as_ptr()) });
        (!found.is_null()).then_some(found)
    })
}

const COUNT: usize = 3;
/// Буфер у экрана.
const SHOWN: i64 = -2;
/// Свободен сразу. От нуля и выше: свободен, когда сработает этот дескриптор.
const FREE: i64 = -1;

struct Slots([AtomicI64; COUNT]);

impl Drop for Slots {
    fn drop(&mut self) {
        for slot in &self.0 {
            let fd = slot.load(Ordering::Acquire);
            if fd >= 0 {
                // SAFETY: дескриптор наш, больше его никто не закроет.
                unsafe { close(fd as i32) };
            }
        }
    }
}

/// Слой системы. Ответ о показанном буфере приходит и после [`Layer::destroy`], поэтому отпускает
/// его последний, кому он нужен.
struct Control {
    ptr: Ptr,
    api: &'static Api,
}

impl Drop for Control {
    fn drop(&mut self) {
        // SAFETY: ссылка наша и последняя, система разрешает отпускать её в любом потоке.
        unsafe { (self.api.release_control)(self.ptr) };
    }
}

struct Done {
    slots: Arc<Slots>,
    previous: Option<usize>,
    control: Arc<Control>,
}

/// Система показала новый буфер: прежний скоро освободится. Зовётся в потоке системы.
unsafe extern "C" fn shown(context: Ptr, stats: Ptr) {
    // SAFETY: `context` мы же и отдали, зовут один раз.
    let done = unsafe { Box::from_raw(context.cast::<Done>()) };
    if let Some(previous) = done.previous {
        let fd = unsafe { (done.control.api.previous_release)(stats, done.control.ptr) };
        done.slots.0[previous].store(if fd < 0 { FREE } else { fd.into() }, Ordering::Release);
    }
}

struct Buffer {
    hardware: Ptr,
    image: Ptr,
    tex: glow::Texture,
    fbo: glow::Framebuffer,
    /// Неподвижный низ картинки в нём уже есть.
    pub is_whole: bool,
}

pub struct Layer {
    api: &'static Api,
    control: Arc<Control>,
    /// Контекст, в котором созданы текстуры.
    context: Ptr,
    display: Ptr,
    width: i32,
    height: i32,
    buffers: Vec<Buffer>,
    slots: Arc<Slots>,
    on_screen: Option<usize>,
    visible: bool,
}

impl Layer {
    /// # Safety
    /// Контекст GL окна текущий.
    pub unsafe fn new(gl: &glow::Context, width: i32, height: i32) -> Option<Layer> {
        let api = api()?;
        // Держим окно, пока система делает из него слой.
        let window = crate::sys::window()?;
        let (display, context) = unsafe { ((api.display)(), (api.context)()) };
        let control = unsafe { (api.create_control)(window.ptr().as_ptr().cast(), c"wave".as_ptr()) };
        if control.is_null() {
            return None;
        }
        // Счёт ссылок атомарный ради ответа системы: он приходит в её потоке.
        #[allow(clippy::arc_with_non_send_sync)]
        let control = Arc::new(Control { ptr: control, api });
        let slots = Arc::new(Slots(std::array::from_fn(|_| AtomicI64::new(FREE))));
        let mut layer = Layer { api, control, context, display, width, height, buffers: Vec::new(), slots, on_screen: None, visible: false };
        let old_tex = unsafe { gl.get_parameter_i32(glow::TEXTURE_BINDING_2D) };
        let old_fbo = unsafe { gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING) };
        for _ in 0..COUNT {
            match unsafe { layer.buffer(gl) } {
                Some(buffer) => layer.buffers.push(buffer),
                None => break,
            }
        }
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, std::num::NonZeroU32::new(old_tex as u32).map(glow::NativeTexture));
            gl.bind_framebuffer(glow::FRAMEBUFFER, std::num::NonZeroU32::new(old_fbo as u32).map(glow::NativeFramebuffer));
        }
        if layer.buffers.len() < COUNT {
            unsafe { layer.destroy(Some(gl)) };
            return None;
        }
        Some(layer)
    }

    unsafe fn buffer(&self, gl: &glow::Context) -> Option<Buffer> {
        let api = self.api;
        let desc = BufferDesc { width: self.width as u32, height: self.height as u32, layers: 1, format: RGBX, usage: USAGE, stride: 0, rfu0: 0, rfu1: 0 };
        let mut hardware = std::ptr::null_mut();
        unsafe {
            if (api.allocate)(&desc, &mut hardware) != 0 {
                return None;
            }
            let image = (api.create_image)(self.display, std::ptr::null_mut(), NATIVE_BUFFER, (api.client_buffer)(hardware), [EGL_NONE].as_ptr());
            if image.is_null() {
                (api.free)(hardware);
                return None;
            }
            let (tex, fbo) = (gl.create_texture().ok(), gl.create_framebuffer().ok());
            gl.bind_texture(glow::TEXTURE_2D, tex);
            (api.image_to_texture)(glow::TEXTURE_2D, image);
            gl.bind_framebuffer(glow::FRAMEBUFFER, fbo);
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, tex, 0);
            let is_complete = gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
            if let (Some(tex), Some(fbo), true) = (tex, fbo, is_complete) {
                return Some(Buffer { hardware, image, tex, fbo, is_whole: false });
            }
            fbo.into_iter().for_each(|fbo| gl.delete_framebuffer(fbo));
            tex.into_iter().for_each(|tex| gl.delete_texture(tex));
            (api.destroy_image)(self.display, image);
            (api.free)(hardware);
            None
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// Контекст GL волны сейчас текущий.
    pub fn is_current(&self) -> bool {
        // SAFETY: без аргументов.
        unsafe { (self.api.context)() == self.context }
    }

    /// Свободный буфер. `None`: экран ещё не отдал ни одного, кадр пропускаем.
    pub fn free_buffer(&self) -> Option<usize> {
        (0..COUNT).find(|i| {
            let slot = &self.slots.0[*i];
            match slot.load(Ordering::Acquire) {
                SHOWN => false,
                FREE => true,
                fd => {
                    let mut wait = PollFd { fd: fd as i32, events: 1, revents: 0 };
                    // SAFETY: дескриптор наш и открыт, ждём ноль миллисекунд.
                    if unsafe { poll(&mut wait, 1, 0) } == 0 {
                        return false;
                    }
                    unsafe { close(fd as i32) };
                    slot.store(FREE, Ordering::Release);
                    true
                }
            }
        })
    }

    pub fn target(&self, buffer: usize) -> (glow::Framebuffer, bool) {
        (self.buffers[buffer].fbo, self.buffers[buffer].is_whole)
    }

    /// Цвета сменились: неподвижный низ устарел во всех буферах.
    pub fn repaint_whole(&mut self) {
        self.buffers.iter_mut().for_each(|b| b.is_whole = false);
    }

    /// Показать нарисованный буфер растянутым на `[left, left + width) x [0, height)` окна.
    ///
    /// # Safety
    /// Контекст GL волны текущий.
    pub unsafe fn show(&mut self, gl: &glow::Context, buffer: usize, left: i32, width: i32, height: i32) {
        let api = self.api;
        self.buffers[buffer].is_whole = true;
        self.slots.0[buffer].store(SHOWN, Ordering::Release);
        unsafe {
            let sync = (api.create_sync)(self.display, NATIVE_FENCE, [EGL_NONE].as_ptr());
            gl.flush();
            let fence = if sync.is_null() { -1 } else { (api.dup_fence)(self.display, sync) };
            if !sync.is_null() {
                (api.destroy_sync)(self.display, sync);
            }
            let (t, control) = ((api.begin)(), self.control.ptr);
            (api.set_buffer)(t, control, self.buffers[buffer].hardware, fence);
            let source = Rect { left: 0, top: 0, right: self.width, bottom: self.height };
            let place = Rect { left, top: 0, right: left + width, bottom: height };
            (api.set_geometry)(t, control, &source, &place, MIRROR_VERTICAL);
            if !self.visible {
                (api.set_z)(t, control, -1);
                (api.set_transparency)(t, control, OPAQUE);
                (api.set_visibility)(t, control, 1);
                self.visible = true;
            }
            let done = Done { slots: self.slots.clone(), previous: self.on_screen.replace(buffer), control: self.control.clone() };
            (api.set_on_complete)(t, Box::into_raw(Box::new(done)).cast(), shown);
            (api.apply)(t);
            (api.delete)(t);
        }
    }

    pub fn is_shown(&self) -> bool {
        self.visible
    }

    pub fn hide(&mut self) {
        if !std::mem::take(&mut self.visible) {
            return;
        }
        // SAFETY: слой ещё не освобождён.
        unsafe {
            let t = (self.api.begin)();
            (self.api.set_visibility)(t, self.control.ptr, 0);
            (self.api.apply)(t);
            (self.api.delete)(t);
        }
    }

    /// Убрать слой. `gl`: контекст, в котором он создан; `None`, если контекст уже потерян.
    ///
    /// # Safety
    /// Переданный контекст текущий.
    pub unsafe fn destroy(mut self, gl: Option<&glow::Context>) {
        self.hide();
        for b in self.buffers.drain(..) {
            unsafe {
                if let Some(gl) = gl {
                    gl.delete_framebuffer(b.fbo);
                    gl.delete_texture(b.tex);
                }
                (self.api.destroy_image)(self.display, b.image);
                (self.api.free)(b.hardware);
            }
        }
    }
}
