# yamusic-android

Неофициальный клиент Яндекс Музыки для Android 8+ под arm64 на Rust и Slint. Форк [SpolzerMod/yamusic-rs](https://github.com/SpolzerMod/yamusic-rs), с Яндексом не связан.

[Скачать APK](https://github.com/PatAmigo0/yamusic-android/releases/latest/download/yamusic-android-arm64-v8a.apk)

## Сборка

Требуются Rust 1.95+, JDK 21, Android SDK 36 и NDK `30.0.16248370`.

```sh
rustup target add aarch64-linux-android
ANDROID_HOME=... JAVA_HOME=... tools/apk.sh
cargo test
```

## Лицензия

[GPL-3.0](LICENSE).
