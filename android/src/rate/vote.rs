//! `ANativeWindow_setFrameRate`: окно говорит, сколько картинок в секунду покажет, а частоту
//! выбирает система. Есть с Android 11, прошивка Xiaomi на Android 16 её не слушает.

use super::Way;
use slint::android::AndroidApp;
use std::ffi::{c_char, c_void};

type SetFrameRate = unsafe extern "C" fn(window: *mut c_void, frames: f32, compatibility: i8) -> i32;

pub struct Vote {
    app: AndroidApp,
    set: Option<SetFrameRate>,
}

impl Vote {
    pub fn new(app: &AndroidApp) -> Self {
        Self { app: app.clone(), set: find() }
    }
}

impl Way for Vote {
    fn name(&self) -> &'static str {
        "частота картинок"
    }

    fn ask(&self, frames: Option<f32>) {
        let Some((set, window)) = self.set.zip(self.app.native_window()) else { return };
        // SAFETY: окно держит `window`, а подпись у функции одна с Android 11. Ноль картинок
        // значит «как решит система», ноль во втором числе: обычное содержимое, не видео.
        unsafe { set(window.ptr().as_ptr().cast(), frames.unwrap_or(0.0), 0) };
    }
}

/// Раньше Android 11 функции нет, и прямая ссылка на неё не дала бы приложению запуститься.
fn find() -> Option<SetFrameRate> {
    unsafe extern "C" {
        fn dlopen(name: *const c_char, flags: i32) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const RTLD_NOW: i32 = 2;
    // SAFETY: библиотека системная и уже загружена, имена кончаются нулём, пустой адрес отсеян.
    unsafe {
        let library = dlopen(c"libandroid.so".as_ptr(), RTLD_NOW);
        if library.is_null() {
            return None;
        }
        let found = dlsym(library, c"ANativeWindow_setFrameRate".as_ptr());
        (!found.is_null()).then(|| std::mem::transmute::<*mut c_void, SetFrameRate>(found))
    }
}
