#!/bin/bash
# Записать, какой код в приложении горячий. По записи android/pgo.profdata.xz выпуск собирается быстрее.
#   tools/pgo.sh build     приложение для записи, ставится рядом с обычным
#   ...поставить его, пару минут пользоваться всем подряд и свернуть...
#   tools/pgo.sh collect   забрать запись с телефона
# Нужен llvm-profdata не старше LLVM в rustc: `rustc -vV`.
set -euo pipefail
cd "$(dirname "$0")/.."
ID=io.github.patamigo0.yamusic.pgo
DIR=/data/user/0/$ID/cache/pgo

case "${1:-}" in
  build)
    # Профиль тот же, что у выпуска: от него зависят имена функций, а с чужими именами компилятор
    # не узнаёт в записи ни одной и молчит об этом.
    APP_ID=$ID AAPT_FLAGS=--debug-mode PROFILE=release CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-android/target/pgo}" \
      RUSTFLAGS="-Cprofile-generate=$DIR --cfg pgo_train" tools/apk.sh
    ;;
  collect)
    raw=$(mktemp -d)
    trap 'rm -rf "$raw"' EXIT
    adb exec-out run-as "$ID" tar -c -C "$DIR" . | tar -x -C "$raw"
    llvm-profdata merge --sparse -o "$raw/all" "$raw"/*.profraw
    xz -9 -c "$raw/all" > android/pgo.profdata.xz
    ls -l android/pgo.profdata.xz
    ;;
  *) sed -n '2,6s/^# \{0,1\}//p' "$0"; exit 1 ;;
esac
