#!/bin/bash
# Выпуск: собирает APK постоянным ключом, подписывает файл minisign и кладёт на GitHub.
#   tools/release.sh build            APK в target/apk/
#   tools/release.sh sign             подпись minisign рядом с ним, пароль спросит сам
#   tools/release.sh publish ТЕКСТ.md выпуск на GitHub с версией из манифеста
set -euo pipefail
cd "$(dirname "$0")/.."

# Другим ключом обновление не встанет поверх установленного, поэтому отпечаток закреплён.
CERT=76d07d9a2561c8c7effaac94eca60e75831c9ffb65866813b0f710e8fb815803
PUBLIC=RWRH89f/zGcWfCa3py0tmstxlOBVKazT4rMy1J3MInPC7brBn3eG4R/C
# Заметка yamusic-android.env из менеджера паролей.
KEY="${YAMUSIC_KEY:-$HOME/.local/share/yamusic-android/release.env}"
SECRET="${MINISIGN_KEY:-$HOME/.minisign/minisign.key}"
APK=target/apk/yamusic-android-arm64-v8a.apk
VERSION=$(sed -n 's/.*android:versionName="\([^"]*\)".*/\1/p' android/AndroidManifest.xml)

stop() { echo "Стоп: $1" >&2; exit 1; }

right_key() {
  local bt certs
  bt=$(ls -d "${ANDROID_HOME:?ANDROID_HOME не задан}"/build-tools/*/ | sort -V | tail -1)
  certs=$("${bt}apksigner" verify --print-certs "$APK")
  [[ $certs == *"SHA-256 digest: $CERT"* ]] || stop "APK подписан не тем ключом"
}

case "${1:-}" in
  build)
    [ -f "$KEY" ] || stop "нет ключа $KEY"
    # shellcheck source=/dev/null
    set -a; . "$KEY"; set +a
    # С чужими флагами apk.sh собирает без записи профиля.
    unset RUSTFLAGS PROFILE LIBRARY BOLT
    NEED_BOLT=1 tools/apk.sh
    right_key
    ;;
  sign)
    right_key
    minisign -S -s "$SECRET" -t "yamusic-android $VERSION" -m "$APK"
    minisign -Vm "$APK" -P "$PUBLIC"
    ;;
  publish)
    [ -f "${2:-}" ] || stop "нужен файл с текстом выпуска"
    right_key
    minisign -qVm "$APK" -P "$PUBLIC" || stop "сначала tools/release.sh sign"
    [ -z "$(git status --porcelain)" ] || stop "не всё закоммичено"
    git fetch -q origin main
    [ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || stop "на GitHub другой main"
    git tag -a "v$VERSION" -m "$VERSION"
    git push -q origin "v$VERSION"
    gh release create "v$VERSION" "$APK" "$APK.minisig" --verify-tag --title "$VERSION" --notes-file "$2"
    ;;
  *) stop "build, sign или publish" ;;
esac
