//! `preferredRefreshRate` окна: режим экрана называет само приложение. Есть на любом Android, и
//! его слушают прошивки, которые не слушают голос.

use super::Way;
use crate::sys;
use jni::objects::JValue;
use yamusic_core::config::log;

const CLASS_NAME: &str = "io.github.spolzermod.yamusicrs.ScreenRate";
/// Меньше умеет не каждый экран, а на 60 Гц переходят все.
const CALM: f32 = 60.0;

pub struct WindowMode;

impl Way for WindowMode {
    fn name(&self) -> &'static str {
        "режим окна"
    }

    fn ask(&self, frames: Option<f32>) {
        let rate = if frames.is_some() { CALM } else { 0.0 };
        let done = sys::with_env(|env, activity| {
            let class = sys::app_class(env, activity, CLASS_NAME)?;
            env.call_static_method(class, "prefer", "(Landroid/app/Activity;F)V", &[JValue::Object(activity), JValue::Float(rate)])?;
            Ok(())
        });
        if done.is_none() {
            log("частота экрана: просьба не дошла");
        }
    }
}

/// Сколько герц у экрана сейчас.
pub fn screen_rate() -> Option<f32> {
    sys::with_env(|env, activity| {
        let class = sys::app_class(env, activity, CLASS_NAME)?;
        env.call_static_method(class, "current", "(Landroid/app/Activity;)F", &[JValue::Object(activity)])?.f()
    })
}
