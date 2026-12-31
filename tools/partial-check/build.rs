fn main() {
    // Slint looks the dictionary up by the name of the package.
    std::env::set_var("CARGO_PKG_NAME", "yamusic-android");
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("../../lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("../../android/ui/app.slint", config).unwrap();
}
