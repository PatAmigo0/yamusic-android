#!/bin/bash
# Собирает APK для arm64-v8a без Gradle, на Linux.
# Нужны ANDROID_HOME (SDK с NDK, build-tools и platforms) и JAVA_HOME.
# Подпись: ключ из ANDROID_KEYSTORE (base64), ANDROID_KEYSTORE_PASSWORD и ANDROID_KEY_ALIAS.
# Без них APK подписывается временным отладочным ключом: такой годится только для проверки.
# Результат: target/apk/yamusic-android-arm64-v8a.apk.
set -euo pipefail
cd "$(dirname "$0")/.."

: "${ANDROID_HOME:?ANDROID_HOME не задан}"
: "${JAVA_HOME:?JAVA_HOME не задан}"
# Ключ нужен только apksigner: сборочным скриптам чужих крейтов его не показываем.
export -n ANDROID_KEYSTORE ANDROID_KEYSTORE_PASSWORD
latest() { ls -d "$1"/*/ | sort -V | tail -1 | sed 's:/$::'; }
# Skia из Slint 1.19 собрана под libc++ из NDK r30: с libc++_shared.so из NDK постарше APK
# падает при запуске (нет std::__hash_memory).
NDK_VERSION=30.0.16248370
NDK="$ANDROID_HOME/ndk/$NDK_VERSION"
[ -d "$NDK" ] || { echo "Нет NDK $NDK_VERSION: sdkmanager \"ndk;$NDK_VERSION\"" >&2; exit 1; }
BT=$(latest "$ANDROID_HOME/build-tools")
# Старше targetSdkVersion: `assetsPaths` в configChanges появился только здесь.
PLATFORM="$ANDROID_HOME/platforms/android-36"
[ -d "$PLATFORM" ] || { echo "Нет платформы 36: sdkmanager \"platforms;android-36\"" >&2; exit 1; }

# Свой id: форк встаёт рядом с Яндекс Музыка RS, а не вместо неё.
APP_ID="${APP_ID:-io.github.patamigo0.yamusic}"
ABI=arm64-v8a
TRIPLE=aarch64-linux-android
API=26
LLVM="$NDK/toolchains/llvm/prebuilt/linux-x86_64"
export CC_aarch64_linux_android="$LLVM/bin/$TRIPLE$API-clang"
export CXX_aarch64_linux_android="$LLVM/bin/$TRIPLE$API-clang++"
export AR_aarch64_linux_android="$LLVM/bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export ANDROID_NDK_ROOT="$NDK" ANDROID_NDK="$NDK" ANDROID_NDK_HOME="$NDK"

TARGET="${CARGO_TARGET_DIR:-android/target}"
PROFILE="${PROFILE:-release}"
# Какой код горячий, компилятор знает из записи живого приложения: её делает tools/pgo.sh.
if [ -z "${RUSTFLAGS:-}" ] && [ "$PROFILE" = release ]; then
  # Имя по содержимому: за самим файлом cargo не следит и собрал бы выпуск со старой записью.
  RECORD="$PWD/target/pgo-$(sha256sum android/pgo.profdata.xz | cut -c1-16).profdata"
  mkdir -p target
  xz -dc android/pgo.profdata.xz > "$RECORD"
  export RUSTFLAGS="-Cprofile-use=$RECORD"
fi
cargo build --profile "$PROFILE" --target "$TRIPLE" --manifest-path android/Cargo.toml --target-dir "$TARGET"

OUT=target/apk
STAGE="$OUT/stage"
rm -rf "$OUT"
mkdir -p "$STAGE/lib/$ABI"
cp "$TARGET/$TRIPLE/$PROFILE/libyamusic.so" "$STAGE/lib/$ABI/"
# oboe собран с c++_shared: библиотеку надо положить рядом, без отладочных символов.
"$LLVM/bin/llvm-strip" --strip-unneeded -o "$STAGE/lib/$ABI/libc++_shared.so" "$LLVM/sysroot/usr/lib/$TRIPLE/libc++_shared.so"

UNSIGNED="$OUT/unsigned.apk"
"$BT/aapt2" compile --dir android/res -o "$OUT/res.zip"
"$BT/aapt2" link ${AAPT_FLAGS:-} -o "$UNSIGNED" --rename-manifest-package "$APP_ID" --manifest android/AndroidManifest.xml -I "$PLATFORM/android.jar" --java "$OUT/gen" "$OUT/res.zip"

# Java нужен только сервису шторки: у NativeActivity своего кода нет.
find android/java "$OUT/gen" -name '*.java' > "$OUT/sources.txt"
"$JAVA_HOME/bin/javac" --release 11 -nowarn -encoding UTF-8 -classpath "$PLATFORM/android.jar" -d "$OUT/classes" @"$OUT/sources.txt"
"$BT/d8" --release --min-api "$API" --lib "$PLATFORM/android.jar" --output "$STAGE" $(find "$OUT/classes" -name '*.class')

"$JAVA_HOME/bin/jar" --update --no-manifest --file "$UNSIGNED" -C "$STAGE" .
"$BT/zipalign" -p -f 4 "$UNSIGNED" "$OUT/aligned.apk"

# Имя файла ищет проверка обновлений: `<имя крейта>-arm64-v8a.apk`.
APK="$OUT/yamusic-android-$ABI.apk"
# Подпись v1 apksigner при minSdk 26 пропускает, а установщики некоторых оболочек без неё пишут «нет сертификата».
SIGN="--v1-signing-enabled true"
if [ -n "${ANDROID_KEYSTORE:-}" ]; then
  KS="$OUT/release.keystore"
  echo "$ANDROID_KEYSTORE" | base64 -d > "$KS"
  ANDROID_KEYSTORE_PASSWORD="$ANDROID_KEYSTORE_PASSWORD" "$BT/apksigner" sign $SIGN --ks "$KS" --ks-pass env:ANDROID_KEYSTORE_PASSWORD --ks-key-alias "$ANDROID_KEY_ALIAS" --out "$APK" "$OUT/aligned.apk"
  rm -f "$KS"
else
  echo "::warning::Нет ключа выпуска: APK подписан временным ключом, в релиз он не годится"
  KS="$OUT/debug.keystore"
  "$JAVA_HOME/bin/keytool" -genkeypair -keystore "$KS" -storepass android -alias debug -keypass android \
    -dname 'CN=Debug' -keyalg RSA -keysize 2048 -validity 30 >/dev/null
  "$BT/apksigner" sign $SIGN --ks "$KS" --ks-pass pass:android --out "$APK" "$OUT/aligned.apk"
fi
"$BT/apksigner" verify "$APK"
ls -l "$APK"
