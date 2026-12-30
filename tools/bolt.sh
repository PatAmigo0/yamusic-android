#!/bin/bash
# Разложить готовую библиотеку по точному счёту переходов: горячий код подряд, холодный в стороне.
#   tools/bolt.sh count           сборка со счётчиками на телефон, поверх обычной, вход сохранится
#   tools/bolt.sh collect         пройти экраны (музыка при нулевой громкости) и забрать счёт
#   tools/bolt.sh layout ИЗ В     разложить библиотеку, это делает сам tools/apk.sh
#   tools/bolt.sh matches ФАЙЛ    от этой ли библиотеки счёт в android/bolt.fdata.xz
# Нужен llvm-bolt 23 или новее. Счёт годится только той сборке, с которой снят.
set -euo pipefail
cd "$(dirname "$0")/.."
ID=io.github.patamigo0.yamusic
CACHE=/data/user/0/$ID/cache
RECORD=android/bolt.fdata.xz
WORK=target/bolt
NDK="${ANDROID_HOME:?ANDROID_HOME не задан}/ndk/30.0.16248370"
LLVM="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
# Заплатки от ошибки Cortex-A53 BOLT снимает, их возвращает finish.py.
COMMON=(--drop-cortex-a53-843419-veneers)
mkdir -p "$WORK"

stop() { echo "Стоп: $1" >&2; exit 1; }

# Имена и размеры функций: счёт привязан к ним, а не к адресам. Номер в конце имени LLVM каждый раз
# даёт заново.
functions() {
  "$LLVM/llvm-nm" -S --defined-only "$1" | awk 'NF==4 && tolower($3)=="t" {sub(/\.[0-9]+$/, "", $4); print $4, $2}' | sort | sha256sum | cut -d' ' -f1
}

# Среда выполнения счётчиков под ARM64: в NDK она только для ПК. Исходник той же версии, что llvm-bolt.
runtime() {
  local version src="$WORK/runtime"
  version=$(llvm-bolt --version | sed -n 's/.*LLVM version \([0-9.]*\).*/\1/p')
  [ -f "$src/$version.a" ] && { echo "$src/$version.a"; return; }
  mkdir -p "$src"
  for f in instr.cpp common.h sys_aarch64.h; do
    curl -fsS -o "$src/$f" "https://raw.githubusercontent.com/llvm/llvm-project/llvmorg-$version/bolt/runtime/$f"
  done
  echo '#define HAVE_ELF_H' > "$src/config.h"
  "$LLVM/clang++" --target=aarch64-linux-android26 -std=c++17 -O2 -ffreestanding -fno-exceptions -fno-rtti -fno-stack-protector \
    -fPIC -fomit-frame-pointer -mno-outline-atomics -mgeneral-regs-only -Wno-unknown-attributes -I"$src" -c "$src/instr.cpp" -o "$src/instr.o"
  "$LLVM/llvm-ar" rcs "$src/$version.a" "$src/instr.o"
  echo "$src/$version.a"
}

case "${1:-}" in
  count)
    [ -f "$WORK/linked.so" ] || stop "сначала tools/apk.sh: он оставит $WORK/linked.so"
    # Приложение не завершается, его убивают: счёт раз в четыре секунды пишет отдельный процесс.
    llvm-bolt "$WORK/linked.so" -o "$WORK/counting.so" -instrument "${COMMON[@]}" \
      --runtime-instrumentation-lib="$PWD/$(runtime)" --instrumentation-file="$CACHE/bolt.fdata" \
      --instrumentation-binpath="$CACHE/libcounting.so" --instrumentation-sleep-time=4 --instrumentation-no-counters-clear > "$WORK/count.log" 2>&1 \
      || stop "BOLT не вставил счётчики, подробности в $WORK/count.log"
    # Раньше нельзя: сорвавшийся счёт подписал бы прошлую запись чужим именем.
    functions "$WORK/linked.so" > "$WORK/counted"
    LIBRARY="$WORK/counting.so" AAPT_FLAGS=--debug-mode tools/apk.sh
    adb install -r target/apk/yamusic-android-arm64-v8a.apk
    # Имена функций наблюдатель читает из самой библиотеки, а в /data/app её путь каждый раз новый.
    adb push "$WORK/counting.so" /data/local/tmp/libcounting.so
    adb shell "cat /data/local/tmp/libcounting.so | run-as $ID sh -c 'cat > cache/libcounting.so; rm -f cache/bolt.fdata'; rm /data/local/tmp/libcounting.so"
    ;;
  collect)
    # Пока телефон считал, linked.so мог смениться: подписываем той библиотекой, которую считали.
    [ -s "$WORK/counted" ] || stop "сначала tools/bolt.sh count"
    adb push tools/bolt/scenes.sh /data/local/tmp/scenes.sh > /dev/null
    adb shell sh /data/local/tmp/scenes.sh || stop "сценарий не прошёл"
    # Копия могла попасть на середину записи: берём только целую, самую полную.
    best=0
    for _ in $(seq 12); do
      adb exec-out run-as $ID cat cache/bolt.fdata > "$WORK/try"
      lines=$(wc -l < "$WORK/try")
      if [ "$lines" -gt "$best" ] && [ "$(tail -c1 "$WORK/try" | od -An -tx1 | tr -d ' ')" = 0a ] && [ "$(awk 'NF != 8' "$WORK/try" | wc -l)" = 0 ]; then
        best=$lines
        mv "$WORK/try" "$WORK/count.fdata"
      fi
      sleep 1
    done
    [ "$best" -gt 0 ] || stop "целой записи нет"
    { echo "functions $(cat "$WORK/counted")"; cat "$WORK/count.fdata"; } | xz -9 -c > "$RECORD"
    adb shell "run-as $ID rm -f cache/libcounting.so cache/bolt.fdata"
    echo "переходов в записи: $best"
    ls -l "$RECORD"
    ;;
  matches)
    [ -f "$RECORD" ] && [ "functions $(functions "$2")" = "$(xz -dc "$RECORD" | head -1)" ]
    ;;
  layout)
    xz -dc "$RECORD" | tail -n +2 > "$WORK/layout.fdata"
    llvm-bolt "$2" -o "$WORK/layout.so" -data="$WORK/layout.fdata" -reorder-blocks=ext-tsp -reorder-functions=cdsort \
      -split-functions -split-eh --lite=1 --compact-code-model --no-huge-pages "${COMMON[@]}" > "$WORK/layout.log" 2>&1 \
      || stop "BOLT отказался, подробности в $WORK/layout.log"
    python3 -I tools/bolt/finish.py "$WORK/layout.so" "$3"
    python3 -I tools/bolt/finish.py --check "$3"
    ;;
  *) sed -n '2,7s/^# \{0,1\}//p' "$0"; exit 1 ;;
esac
