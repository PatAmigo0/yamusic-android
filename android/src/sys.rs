//! То, что на Android даёт система: папки приложения, модель телефона, браузер и путь
//! к установленным приложениям. Всё, кроме папок, идёт через JNI.

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use slint::android::AndroidApp;
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Музыка играет и без окна, а указатели из `AndroidApp` живут не дольше него. Поэтому ссылка на окно своя.
struct Phone {
    vm: JavaVM,
    activity: GlobalRef,
}

static PHONE: OnceLock<Phone> = OnceLock::new();
static APP: OnceLock<AndroidApp> = OnceLock::new();
static FILES: OnceLock<PathBuf> = OnceLock::new();
static SCALE: OnceLock<f32> = OnceLock::new();

/// Звать, пока окно живо: сразу в начале `android_main`.
pub fn init(app: &AndroidApp) {
    let _ = APP.set(app.clone());
    if let Some(files) = app.internal_data_path() {
        let _ = FILES.set(files);
    }
    if let Some(dpi) = app.config().density() {
        let _ = SCALE.set(dpi as f32 / 160.0);
    }
    let hold = || -> jni::errors::Result<Phone> {
        // SAFETY: `android_main` только начался, окно и оба его указателя ещё живы.
        let (vm, activity) = unsafe { (JavaVM::from_raw(app.vm_as_ptr().cast())?, JObject::from_raw(app.activity_as_ptr().cast())) };
        let activity = vm.attach_current_thread_permanently()?.new_global_ref(activity)?;
        Ok(Phone { vm, activity })
    };
    match hold() {
        Ok(phone) => drop(PHONE.set(phone)),
        Err(e) => yamusic_core::config::log(format!("Java недоступна: {e}")),
    }
}

/// Окно приложения, пока оно есть.
pub fn window() -> Option<slint::android::android_activity::ndk::native_window::NativeWindow> {
    APP.get()?.native_window()
}

/// Сделать окно прозрачным там, где интерфейс ничего не рисует.
pub fn let_layers_through() {
    let _ = with_env(|env, activity| {
        let class = app_class(env, activity, "io.github.spolzermod.yamusicrs.WindowAlpha")?;
        env.call_static_method(class, "allow", "(Landroid/app/Activity;)V", &[JValue::Object(activity)])?;
        Ok(())
    });
}

/// Пикселей экрана в одном dp при запуске, как их считает Slint.
pub fn start_scale() -> f32 {
    SCALE.get().copied().unwrap_or(1.0)
}

fn files_dir() -> PathBuf {
    FILES.get().cloned().unwrap_or_else(|| PathBuf::from("/data/local/tmp"))
}

/// Папка настроек: личная папка приложения, другим приложениям её не прочесть.
pub fn config_base() -> PathBuf {
    files_dir()
}

/// `files` и `cache` лежат рядом в папке приложения; cache система чистит сама, когда мало места.
pub fn cache_base() -> PathBuf {
    let files = files_dir();
    files.parent().map(|p| p.join("cache")).unwrap_or(files)
}

/// Лимитная ли сеть: мобильная или раздача с телефона. Не удалось узнать: считаем, что да.
pub fn is_metered() -> bool {
    with_env(|env, activity| {
        let service = env.new_string("connectivity")?;
        let manager = env
            .call_method(activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&service)])?
            .l()?;
        env.call_method(&manager, "isActiveNetworkMetered", "()Z", &[])?.z()
    })
    .unwrap_or(true)
}

/// Просят ли поменьше движения: включена экономия заряда или в системе отключены анимации.
pub fn wants_calm() -> bool {
    is_power_save() || !has_animations()
}

fn has_animations() -> bool {
    with_env(|env, _| env.call_static_method("android/animation/ValueAnimator", "areAnimatorsEnabled", "()Z", &[])?.z()).unwrap_or(true)
}

fn is_power_save() -> bool {
    with_env(|env, activity| {
        let service = env.new_string("power")?;
        let manager = env
            .call_method(activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&service)])?
            .l()?;
        env.call_method(&manager, "isPowerSaveMode", "()Z", &[])?.z()
    })
    .unwrap_or(false)
}

/// Частота, на которой микширует выход телефона (`PROPERTY_OUTPUT_SAMPLE_RATE`).
/// На большинстве аппаратов это 48 кГц, не 44,1.
pub fn output_sample_rate() -> Option<u32> {
    let text = with_env(|env, activity| {
        let service = env.new_string("audio")?;
        let manager = env
            .call_method(activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&service)])?
            .l()?;
        let key = env.new_string("android.media.property.OUTPUT_SAMPLE_RATE")?;
        let value = env
            .call_method(&manager, "getProperty", "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&key)])?
            .l()?;
        if value.as_raw().is_null() {
            return Ok(String::new());
        }
        java_string(env, value)
    })?;
    let rate = text.trim().parse::<u32>().ok()?;
    (8_000..=384_000).contains(&rate).then_some(rate)
}

/// Модель телефона: Яндекс показывает её в списке устройств аккаунта.
pub fn hostname() -> Option<String> {
    with_env(|env, _| {
        let model = env.get_static_field("android/os/Build", "MODEL", "Ljava/lang/String;")?.l()?;
        java_string(env, model)
    })
}

/// Свернуть приложение. Закрытое окно Slint второй раз не откроет, и музыка бы оборвалась.
pub fn to_background() -> bool {
    with_env(|env, activity| env.call_method(activity, "moveTaskToBack", "(Z)Z", &[JValue::Bool(true.into())])?.z()).unwrap_or(false)
}

/// Открыть адрес в браузере.
pub fn open_url(url: &str) {
    let Some(url) = yamusic_core::api::client::browser_url(url) else { return };
    let ok = with_env(|env, activity| {
        let text = env.new_string(&url)?;
        let uri = env
            .call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&text)])?
            .l()?;
        let action = env.new_string("android.intent.action.VIEW")?;
        let intent = env.new_object(
            "android/content/Intent",
            "(Ljava/lang/String;Landroid/net/Uri;)V",
            &[JValue::Object(&action), JValue::Object(&uri)],
        )?;
        const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
        env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(FLAG_ACTIVITY_NEW_TASK)])?;
        env.call_method(activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
        Ok(())
    });
    if ok.is_none() {
        yamusic_core::config::log(format!("не удалось открыть {url}"));
    }
}

/// Отдать ссылку системному «Поделиться».
pub fn share(text: &str) {
    let ok = with_env(|env, activity| {
        let action = env.new_string("android.intent.action.SEND")?;
        let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
        let mime = env.new_string("text/plain")?;
        env.call_method(&intent, "setType", "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&mime)])?;
        let key = env.new_string("android.intent.extra.TEXT")?;
        let value = env.new_string(text)?;
        env.call_method(
            &intent,
            "putExtra",
            "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&key), JValue::Object(&value)],
        )?;
        let chooser = env
            .call_static_method(
                "android/content/Intent",
                "createChooser",
                "(Landroid/content/Intent;Ljava/lang/CharSequence;)Landroid/content/Intent;",
                &[JValue::Object(&intent), JValue::Object(&JObject::null())],
            )?
            .l()?;
        env.call_method(activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&chooser)])?;
        Ok(())
    });
    if ok.is_none() {
        yamusic_core::config::log("не удалось открыть «Поделиться»");
    }
}

/// Путь к APK установленного приложения. Без `<queries>` в манифесте Android 11+ его не покажет.
pub fn package_path(package: &str) -> Option<PathBuf> {
    with_env(|env, activity| {
        let pm = env.call_method(activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
        let name = env.new_string(package)?;
        let info = env
            .call_method(
                &pm,
                "getApplicationInfo",
                "(Ljava/lang/String;I)Landroid/content/pm/ApplicationInfo;",
                &[JValue::Object(&name), JValue::Int(0)],
            )?
            .l()?;
        let dir = env.get_field(&info, "sourceDir", "Ljava/lang/String;")?.l()?;
        java_string(env, dir)
    })
    .map(PathBuf::from)
}

/// Общая папка «Музыка» во внешней памяти.
pub fn music_dir() -> Option<PathBuf> {
    with_env(|env, _| {
        let kind = env.get_static_field("android/os/Environment", "DIRECTORY_MUSIC", "Ljava/lang/String;")?.l()?;
        let dir = env
            .call_static_method(
                "android/os/Environment",
                "getExternalStoragePublicDirectory",
                "(Ljava/lang/String;)Ljava/io/File;",
                &[JValue::Object(&kind)],
            )?
            .l()?;
        let path = env.call_method(&dir, "getAbsolutePath", "()Ljava/lang/String;", &[])?.l()?;
        java_string(env, path)
    })
    .map(PathBuf::from)
}

/// Показать файл в медиатеке, чтобы его сразу видели другие плееры.
pub fn scan_file(path: &std::path::Path) {
    with_env(|env, activity| {
        let path = env.new_string(path.to_string_lossy())?;
        let paths = env.new_object_array(1, "java/lang/String", &path)?;
        let null = JObject::null();
        env.call_static_method(
            "android/media/MediaScannerConnection",
            "scanFile",
            "(Landroid/content/Context;[Ljava/lang/String;[Ljava/lang/String;Landroid/media/MediaScannerConnection$OnScanCompletedListener;)V",
            &[JValue::Object(activity), JValue::Object(&paths), JValue::Object(&null), JValue::Object(&null)],
        )?;
        Ok(())
    });
}

/// Можно ли писать в «Музыку». До Android 10 включительно на это нужно разрешение: спросим его.
pub fn storage_permission() -> bool {
    with_env(|env, activity| {
        let sdk = env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?.i()?;
        if sdk > 29 {
            return Ok(true);
        }
        let perm = env.new_string("android.permission.WRITE_EXTERNAL_STORAGE")?;
        let granted = env.call_method(activity, "checkSelfPermission", "(Ljava/lang/String;)I", &[JValue::Object(&perm)])?.i()? == 0;
        if !granted {
            let perms = env.new_object_array(1, "java/lang/String", &perm)?;
            env.call_method(activity, "requestPermissions", "([Ljava/lang/String;I)V", &[JValue::Object(&perms), JValue::Int(1)])?;
        }
        Ok(granted)
    })
    .unwrap_or(false)
}

/// Тона обоев из темы системы, в порядке [`crate::look::TONES`]. До Android 12 их нет.
pub fn wallpaper_tones() -> Option<[u32; crate::look::TONES.len()]> {
    with_env(|env, activity| {
        let res = env.call_method(activity, "getResources", "()Landroid/content/res/Resources;", &[])?.l()?;
        let theme = JObject::null();
        let (kind, package) = (env.new_string("color")?, env.new_string("android")?);
        let mut tones = [0; crate::look::TONES.len()];
        for (tone, (row, n)) in tones.iter_mut().zip(crate::look::TONES) {
            let name = env.new_string(format!("system_{row}_{n}"))?;
            let id = env
                .call_method(&res, "getIdentifier", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I", &[(&name).into(), (&kind).into(), (&package).into()])?
                .i()?;
            if id == 0 {
                return Ok(None);
            }
            *tone = env.call_method(&res, "getColor", "(ILandroid/content/res/Resources$Theme;)I", &[id.into(), (&theme).into()])?.i()? as u32;
        }
        Ok(Some(tones))
    })
    .flatten()
}

/// Включена ли тёмная тема системы.
pub fn night_mode() -> bool {
    with_env(|env, activity| {
        let res = env.call_method(activity, "getResources", "()Landroid/content/res/Resources;", &[])?.l()?;
        let conf = env.call_method(&res, "getConfiguration", "()Landroid/content/res/Configuration;", &[])?.l()?;
        // UI_MODE_NIGHT_MASK и UI_MODE_NIGHT_YES.
        Ok(env.get_field(&conf, "uiMode", "I")?.i()? & 0x30 == 0x20)
    })
    .unwrap_or(false)
}

/// Тёмные значки статус-бара и навигации над светлым экраном (#254).
pub fn set_light_bars(light: bool) {
    with_env(|env, activity| {
        let class = app_class(env, activity, "io.github.spolzermod.yamusicrs.SystemBars")?;
        env.call_static_method(class, "setLight", "(Landroid/app/Activity;Z)V", &[JValue::Object(activity), JValue::Bool(light.into())])?;
        Ok(())
    });
}

/// Короткий тактильный тик при прокрутке колеса волн; ограничен 40 мс, чтобы быстрый бросок не сливался в гул.
pub fn haptic_tick() {
    const MIN_GAP: Duration = Duration::from_millis(40);
    thread_local! {
        static LAST: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    let now = Instant::now();
    if LAST.with(|last| last.get().is_some_and(|at| now.duration_since(at) < MIN_GAP)) {
        return;
    }
    LAST.with(|last| last.set(Some(now)));
    with_env(|env, activity| {
        static CLASS: OnceLock<GlobalRef> = OnceLock::new();
        let class = if let Some(cached) = CLASS.get() {
            cached
        } else {
            let loaded = app_class(env, activity, "io.github.spolzermod.yamusicrs.Haptics")?;
            let global = env.new_global_ref(loaded)?;
            CLASS.get_or_init(|| global)
        };
        env.call_static_method(<&JClass>::from(class.as_obj()), "tick", "(Landroid/app/Activity;)V", &[JValue::Object(activity)])?;
        Ok(())
    });
}

/// Высота статус-бара в dp.
pub fn status_bar_height() -> Option<f32> {
    with_env(|env, activity| {
        let res = env.call_method(activity, "getResources", "()Landroid/content/res/Resources;", &[])?.l()?;
        let name = env.new_string("status_bar_height")?;
        let kind = env.new_string("dimen")?;
        let package = env.new_string("android")?;
        let id = env
            .call_method(&res, "getIdentifier", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I", &[(&name).into(), (&kind).into(), (&package).into()])?
            .i()?;
        let px = env.call_method(&res, "getDimensionPixelSize", "(I)I", &[id.into()])?.i()?;
        let metrics = env.call_method(&res, "getDisplayMetrics", "()Landroid/util/DisplayMetrics;", &[])?.l()?;
        let density = env.get_field(&metrics, "density", "F")?.f()?;
        Ok(px as f32 / density)
    })
}

fn java_string(env: &mut JNIEnv, obj: JObject) -> jni::errors::Result<String> {
    Ok(env.get_string(&JString::from(obj))?.into())
}

/// Сколько ссылок на объекты Java хватает одному вызову; кадр при нужде растёт сам.
const FRAME: i32 = 32;

/// Класс самого приложения: из потоков Rust он виден только через загрузчик окна.
pub(crate) fn app_class<'a>(env: &mut JNIEnv<'a>, activity: &JObject, name: &str) -> jni::errors::Result<jni::objects::JClass<'a>> {
    let loader = env.call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
    let name = env.new_string(name)?;
    let class = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?.l()?;
    Ok(class.into())
}

/// Вызов Java из любого потока. Исключение Java гасится и превращается в None.
pub(crate) fn with_env<T>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>) -> Option<T> {
    let phone = PHONE.get()?;
    let mut env = phone.vm.attach_current_thread_permanently().ok()?;
    // Потоки Rust в Java не возвращаются: без своего кадра ссылки копились бы до конца процесса.
    let res = env.with_local_frame(FRAME, |env| f(env, phone.activity.as_obj()));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
        return None;
    }
    res.ok()
}
