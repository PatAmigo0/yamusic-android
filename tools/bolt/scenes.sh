# Запускает на телефоне tools/bolt.sh collect: каждый экран столько, чтобы счёт набрали его кадры.
# Координаты под экран 1280×2772. Лайков, скачиваний и выхода здесь нет.
P=io.github.patamigo0.yamusic
v() { dumpsys audio 2>/dev/null | grep -A6 'STREAM_MUSIC:' | grep streamVolume | grep -oE '[0-9]+' | head -1; }
to() { for _ in $(seq 40); do c=$(v); [ "$c" = "$1" ] && return; if [ "$c" -gt "$1" ]; then input keyevent KEYCODE_VOLUME_DOWN; else input keyevent KEYCODE_VOLUME_UP; fi; sleep 0.25; done; }
was=$(v); to 0; [ "$(v)" = 0 ] || { echo "громкость не ноль"; exit 1; }
up() { for i in $(seq $1); do input swipe 640 1900 640 700 160; sleep 0.35; done; }; down() { for i in $(seq $1); do input swipe 640 700 640 1900 160; sleep 0.35; done; }
left() { input swipe 1050 $1 250 $1 200; sleep 0.4; }
am force-stop $P; sleep 0.5; am start -W -n $P/android.app.NativeActivity >/dev/null; sleep 6
input tap 640 2470; sleep 3; up 8; down 8; left 1300; left 1300; up 4; down 4
input tap 1067 2470; sleep 2.5; up 4; down 4; left 1000; left 1800; input tap 640 470; sleep 3; up 8; down 5; input keyevent KEYCODE_BACK; sleep 1
input tap 280 1800; sleep 3; up 5; down 3; input keyevent KEYCODE_BACK; sleep 1
input tap 213 2470; sleep 1; input tap 640 1268; sleep 14; left 2150; left 2150; sleep 2; input tap 1067 2470; sleep 1.5; input tap 400 2252; sleep 9; input keyevent KEYCODE_BACK; sleep 1
input tap 640 2470; sleep 1; input tap 1132 450; sleep 3; up 4; down 4; input keyevent KEYCODE_BACK; sleep 1; input keyevent KEYCODE_MEDIA_PAUSE; sleep 1
input keyevent KEYCODE_HOME; sleep 2; am start -n $P/android.app.NativeActivity >/dev/null 2>&1; sleep 7
to "$was"
