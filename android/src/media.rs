//! Плеер в шторке уведомлений и на экране блокировки. Саму шторку ведёт MediaService.java.

use yamusic_core::api::Track;
use yamusic_core::config::log;
use yamusic_core::data::images;
use yamusic_core::lang;
use yamusic_core::player::{Cmd, Player};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jint, jlong};
use jni::{JNIEnv, NativeMethod};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const CLASS_NAME: &str = "io.github.spolzermod.yamusicrs.MediaService";

static PLAYER: OnceLock<Player> = OnceLock::new();
static WAKE: OnceLock<Sender<()>> = OnceLock::new();
static CLASS: OnceLock<GlobalRef> = OnceLock::new();
/// Появилась сеть: обложку, которая не скачалась, можно просить снова.
static ONLINE: AtomicBool = AtomicBool::new(false);

/// Сменился язык: шторку надо показать заново, хотя трек тот же.
static IS_RELABELED: AtomicBool = AtomicBool::new(false);

/// Что сейчас показано в шторке.
struct Shown {
    id: String,
    playing: bool,
    /// Трек ещё качается: музыка включена, но время стоит.
    buffering: bool,
    liked: bool,
    duration: f32,
    position: f32,
    at: Instant,
}

impl Shown {
    fn position_now(&self) -> f32 {
        if self.playing && !self.buffering {
            self.position + self.at.elapsed().as_secs_f32()
        } else {
            self.position
        }
    }
}

/// Сменился язык: у шторки другие надписи на кнопках.
pub fn relabel() {
    IS_RELABELED.store(true, Ordering::Relaxed);
    changed();
}

/// Плеер что-то поменял.
pub fn changed() {
    if let Some(tx) = WAKE.get() {
        let _ = tx.send(());
    }
}

pub fn start(player: Player) {
    let _ = PLAYER.set(player.clone());
    if !register() {
        log("шторка: MediaService не загрузился");
        return;
    }
    let (tx, rx) = channel();
    let _ = WAKE.set(tx);
    std::thread::spawn(move || {
        let mut shown: Option<Shown> = None;
        // У какого трека обложка уже дошла до Java.
        let mut cover_of: Option<String> = None;
        let mut last: Option<Track> = None;
        let mut covers = Covers::default();
        let mut downloading = false;
        let mut handed_over = player.state().handed_over;
        while rx.recv().is_ok() {
            // Плеер зовёт пачками, хватит одного обновления на пачку.
            std::thread::sleep(Duration::from_millis(150));
            while rx.try_recv().is_ok() {}
            let s = player.state();
            if s.downloading != downloading {
                downloading = s.downloading;
                set_loading(downloading);
            }
            if s.handed_over != handed_over {
                handed_over = s.handed_over;
                // Пока шёл звонок, музыку включили на другом устройстве: здесь она уже не нужна.
                forget_resume();
            }
            // Следующий трек ещё качается: для шторки и блокировки сна это та же музыка, а не пауза.
            let buffering = s.loading && !s.paused;
            let playing = s.playing || buffering;
            // Волна ждёт новую пачку: трека ещё нет, но убрать шторку значит лишиться переднего
            // плана, и система вправе закрыть приложение.
            let Some(t) = s.track.or_else(|| last.take().filter(|_| s.loading)) else {
                last = None;
                if shown.take().is_some() {
                    cover_of = None;
                    hide();
                }
                continue;
            };
            last = Some(t.clone());
            // Шторку оригинал показывает, только когда музыку включили.
            if shown.is_none() && !playing {
                continue;
            }
            let liked = player.is_liked(&t.id);
            let same = shown.as_ref().is_some_and(|w| {
                w.id == t.id
                    && w.playing == playing
                    && w.buffering == buffering
                    && w.liked == liked
                    && w.duration == s.duration
                    && (w.position_now() - s.position).abs() < 2.0
            });
            // Обложку Java помнит сама: на паузу и лайк картинку заново не передаём.
            let same_cover = cover_of.as_deref() == Some(t.id.as_str());
            let url = t.cover_url(600).filter(|_| !same_cover);
            let cover = url.as_deref().and_then(images::saved);
            // Состояние не ждёт картинку: она придёт отдельным обновлением.
            if ONLINE.swap(false, Ordering::Relaxed) {
                covers.tries = 0;
            }
            if let Some(url) = url.filter(|_| cover.is_none()) {
                covers.fetch(url);
            }
            if same && cover.is_none() && !IS_RELABELED.swap(false, Ordering::Relaxed) {
                continue;
            }
            let state = PlayerState { duration: s.duration, position: s.position, playing, buffering, liked };
            if update(&t.title, &t.artists, cover.as_deref(), same_cover, state) && !same_cover {
                // Без картинки Java стирает и прошлую: помнить её больше нельзя.
                cover_of = cover.is_some().then(|| t.id.clone());
            }
            shown = Some(Shown {
                id: t.id,
                playing,
                buffering,
                liked,
                duration: s.duration,
                position: s.position,
                at: Instant::now(),
            });
        }
    });
}

/// Обложки, которых ещё нет на диске: одна загрузка на текущий трек, смена трека не ждёт старый таймаут.
#[derive(Default)]
struct Covers {
    url: String,
    tries: u32,
    next_epoch: u64,
    /// `0`, если ничего не качается; иначе номер активной попытки (CAS исключает гонку со старым потоком).
    in_flight: Arc<std::sync::atomic::AtomicU64>,
}

impl Covers {
    const TRIES: u32 = 3;
    const PAUSE: Duration = Duration::from_secs(5);
    const TIMEOUT: Duration = Duration::from_secs(15);

    /// Положить обложку на диск и разбудить шторку.
    fn fetch(&mut self, url: String) {
        if self.url == url {
            if self.in_flight.load(Ordering::Acquire) != 0 || self.tries >= Self::TRIES {
                return;
            }
        } else {
            (self.url, self.tries) = (url, 0);
        }
        self.tries += 1;
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        let my_epoch = self.next_epoch;
        self.in_flight.store(my_epoch, Ordering::Release);
        let (url, in_flight) = (self.url.clone(), self.in_flight.clone());
        std::thread::spawn(move || {
            if let Err(e) = images::load(&url, Self::TIMEOUT) {
                log(format!("обложка шторки: {e}"));
                if in_flight.load(Ordering::Acquire) == my_epoch {
                    std::thread::sleep(Self::PAUSE);
                }
            }
            if in_flight.compare_exchange(my_epoch, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                changed();
            }
        });
    }
}

fn register() -> bool {
    crate::sys::with_env(|env, activity| {
        let class = crate::sys::app_class(env, activity, CLASS_NAME)?;
        env.register_native_methods(
            &class,
            &[
                NativeMethod { name: "translate".into(), sig: "(Ljava/lang/String;)Ljava/lang/String;".into(), fn_ptr: on_translate as *mut c_void },
                NativeMethod { name: "action".into(), sig: "(I)V".into(), fn_ptr: on_action as *mut c_void },
                NativeMethod { name: "seek".into(), sig: "(J)V".into(), fn_ptr: on_seek as *mut c_void },
                NativeMethod { name: "volume".into(), sig: "(II)V".into(), fn_ptr: on_volume as *mut c_void },
            ],
        )?;
        env.call_static_method(&class, "start", "(Landroid/content/Context;)V", &[JValue::Object(activity)])?;
        let global = env.new_global_ref(&class)?;
        let _ = CLASS.set(global);
        Ok(())
    })
    .is_some()
}

/// Что показывает шторка, кроме названия и обложки.
struct PlayerState {
    duration: f32,
    position: f32,
    playing: bool,
    buffering: bool,
    liked: bool,
}

/// Возвращает, дошло ли до Java. `same_cover`: оставить ту обложку, что там уже есть.
fn update(title: &str, artists: &str, cover: Option<&[u8]>, same_cover: bool, state: PlayerState) -> bool {
    let Some(class) = CLASS.get() else { return false };
    let ok = crate::sys::with_env(|env, _| {
        let title = env.new_string(title)?;
        let artists = env.new_string(artists)?;
        let cover = match cover {
            Some(b) => JObject::from(env.byte_array_from_slice(b)?),
            None => JObject::null(),
        };
        let class: &JClass = class.as_obj().into();
        env.call_static_method(
            class,
            "update",
            "(Ljava/lang/String;Ljava/lang/String;[BZJJZZZ)V",
            &[
                JValue::Object(&title),
                JValue::Object(&artists),
                JValue::Object(&cover),
                JValue::Bool(same_cover.into()),
                JValue::Long((state.duration * 1000.0) as i64),
                JValue::Long((state.position * 1000.0) as i64),
                JValue::Bool(state.playing.into()),
                JValue::Bool(state.buffering.into()),
                JValue::Bool(state.liked.into()),
            ],
        )?;
        Ok(())
    });
    if ok.is_none() {
        log("шторка: update не прошёл");
    }
    ok.is_some()
}

/// Качается ли что-нибудь: от этого зависит, на полной ли скорости держать Wi-Fi.
fn set_loading(on: bool) {
    let Some(class) = CLASS.get() else { return };
    crate::sys::with_env(|env, _| {
        let class: &JClass = class.as_obj().into();
        env.call_static_method(class, "setLoading", "(Z)V", &[JValue::Bool(on.into())])?;
        Ok(())
    });
}

/// Музыка, прерванная звонком, после него не продолжится.
pub fn forget_resume() {
    let Some(class) = CLASS.get() else { return };
    crate::sys::with_env(|env, _| {
        let class: &JClass = class.as_obj().into();
        env.call_static_method(class, "forgetResume", "()V", &[])?;
        Ok(())
    });
}

fn hide() {
    let Some(class) = CLASS.get() else { return };
    crate::sys::with_env(|env, _| {
        let class: &JClass = class.as_obj().into();
        env.call_static_method(class, "hide", "()V", &[])?;
        Ok(())
    });
}

/// Запомнить на сервере, где остановились, и дописать настройки на диск: процесса сейчас не станет.
pub fn leave() {
    crate::profile::flush_pending_eq();
    crate::profile::flush_config(std::time::Duration::from_millis(250));
    if let Some(p) = PLAYER.get() {
        p.leave();
    }
}

extern "system" fn on_action(_env: JNIEnv, _class: JClass, code: jint) {
    let Some(p) = PLAYER.get() else { return };
    let s = p.state();
    match code {
        0 => p.send(Cmd::Resume),
        1 => p.send(Cmd::Pause),
        2 => p.send(Cmd::Next),
        3 => p.send(Cmd::Prev),
        4 => {
            if let Some(t) = s.track {
                p.send(Cmd::LikeTrack(t, None));
            }
        }
        5 => p.send(Cmd::Dislike(None)),
        // Приложение смахнули: после этого вызова процесса не станет.
        6 => leave(),
        7 => {
            p.send(Cmd::Online);
            ONLINE.store(true, Ordering::Relaxed);
            changed();
            crate::online::returned();
            let _ = slint::invoke_from_event_loop(|| {
                crate::home::online();
                crate::now::online();
                crate::pages::online();
            });
        }
        _ => {}
    }
}

/// Надпись для шторки на языке приложения.
extern "system" fn on_translate<'a>(mut env: JNIEnv<'a>, _class: JClass<'a>, text: JString<'a>) -> JString<'a> {
    let translated = env.get_string(&text).ok().and_then(|text| env.new_string(lang::saved(&String::from(text))).ok());
    translated.unwrap_or(text)
}

extern "system" fn on_seek(_env: JNIEnv, _class: JClass, ms: jlong) {
    if let Some(p) = PLAYER.get() {
        p.seek(ms as f32 / 1000.0);
    }
}

extern "system" fn on_volume(_env: JNIEnv, _class: JClass, level: jint, max: jint) {
    if let Some(p) = PLAYER.get() {
        p.send(Cmd::SystemVolume(level, max));
    }
}
