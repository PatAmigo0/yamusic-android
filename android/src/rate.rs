//! Просьба к экрану не спешить. Пока движутся одни украшения, 30 картинок в секунду держали бы
//! экран на 120 Гц, а он тратит больше самого приложения.
//!
//! Палец и анимации интерфейса снимают просьбу сразу: с ней и прокрутка шла бы на низкой частоте.

use crate::sys;
use jni::objects::JValue;
use slint::ComponentHandle;
use std::cell::Cell;
use std::time::{Duration, Instant};

const CLASS_NAME: &str = "io.github.spolzermod.yamusicrs.ScreenRate";
/// Столько после касания экран не трогаем: список ещё катится.
const QUIET: Duration = Duration::from_secs(3);
/// Меньше умеет не каждый экран, а на 60 Гц и так переходят все.
const CALM: f32 = 60.0;

thread_local! {
    static ASKED: Cell<bool> = const { Cell::new(false) };
    static TOUCHED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Пользователь трогает экран.
pub fn touched() {
    TOUCHED.set(Some(Instant::now()));
    rest();
}

/// Украшения сдвинулись, и больше `CALM` раз в секунду им не нужно.
pub fn decorated(ui: &crate::App) {
    if ui.window().has_active_animations() {
        return rest();
    }
    let is_quiet = TOUCHED.get().is_none_or(|at| at.elapsed() > QUIET);
    if is_quiet && !ASKED.replace(true) {
        prefer(CALM);
    }
}

/// Украшения остановились или на экране что-то поважнее.
pub fn rest() {
    if ASKED.replace(false) {
        prefer(0.0);
    }
}

fn prefer(rate: f32) {
    let done = sys::with_env(|env, activity| {
        let class = sys::app_class(env, activity, CLASS_NAME)?;
        env.call_static_method(class, "prefer", "(Landroid/app/Activity;F)V", &[JValue::Object(activity), JValue::Float(rate)])?;
        Ok(())
    });
    if done.is_none() {
        yamusic_core::config::log("частота экрана: просьба не дошла");
    }
}
