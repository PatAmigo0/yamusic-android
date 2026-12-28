package io.github.spolzermod.yamusicrs;

import android.content.Context;
import android.net.wifi.WifiManager;
import android.os.PowerManager;

/** Погашенный экран не усыпляет декодер, а Wi-Fi не замедляется, пока что-то качается. */
final class Awake {
    private static PowerManager.WakeLock cpu;
    private static WifiManager.WifiLock wifi;
    private static boolean playing, loading;

    private Awake() {}

    static void setPlaying(Context app, boolean now) {
        playing = now;
        apply(app);
    }

    /** Скачанному треку сеть не нужна: полная скорость Wi-Fi зря тратила бы батарею. */
    static void setLoading(Context app, boolean now) {
        loading = now;
        apply(app);
    }

    private static void apply(Context app) {
        if (app == null) return;
        if (cpu == null) {
            PowerManager pm = app.getSystemService(PowerManager.class);
            if (pm != null) {
                cpu = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "yamusic-rs:playback");
                cpu.setReferenceCounted(false);
            }
        }
        if (wifi == null) {
            WifiManager wm = app.getSystemService(WifiManager.class);
            if (wm != null) {
                wifi = wm.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "yamusic-rs:playback");
                wifi.setReferenceCounted(false);
            }
        }
        if (cpu != null && playing != cpu.isHeld()) {
            if (playing) cpu.acquire(); else cpu.release();
        }
        boolean fast = playing && loading;
        if (wifi != null && fast != wifi.isHeld()) {
            if (fast) wifi.acquire(); else wifi.release();
        }
    }
}
