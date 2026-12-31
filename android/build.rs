/// Имя, которое Яндекс показывает в списке устройств аккаунта.
const APP_NAME: &str = "Яндекс Музыка RS";

fn main() {
    println!("cargo:rustc-env=APP_NAME={APP_NAME}");
    println!("cargo:rustc-env=APP_VERSION={}", app_version());
    // Таблица перемещений в разы меньше. Вид `android+relr` ещё меньше, но с ним библиотека не
    // загрузится на Android 8. BOLT сжатую не читает: после него её сжимает tools/bolt/finish.py.
    println!("cargo:rerun-if-env-changed=FOR_BOLT");
    let packing = if std::env::var_os("FOR_BOLT").is_some() { "none" } else { "android" };
    println!("cargo:rustc-link-arg-cdylib=-Wl,--pack-dyn-relocs={packing}");
    let config = slint_build::CompilerConfiguration::new()
        // Словарь общий с кодом: crates/core/src/lang.
        .with_bundled_translations("../lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config).unwrap();
}

/// Версия живёт только в манифесте. В Cargo.toml она постоянная: от неё зависят имена функций, и с
/// новой запись PGO не подошла бы.
fn app_version() -> String {
    const MANIFEST: &str = "AndroidManifest.xml";
    println!("cargo:rerun-if-changed={MANIFEST}");
    let manifest = std::fs::read_to_string(MANIFEST).expect("манифест");
    let name = manifest.split_once("android:versionName=\"").and_then(|(_, rest)| rest.split_once('"'));
    name.expect("versionName в манифесте").0.to_owned()
}
