package io.github.spolzermod.yamusicrs;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.media.AudioManager;
import android.os.Build;

/** Системная громкость: её показывают другие устройства аккаунта. */
final class Volume {
    private static final String CHANGED = "android.media.VOLUME_CHANGED_ACTION";

    private static int level = -1, max;

    private Volume() {}

    /** Сообщить громкость и дальше сообщать каждое изменение, в том числе с погашенным экраном. */
    static void watch(final Context app) {
        read(app);
        BroadcastReceiver changes = new BroadcastReceiver() {
            public void onReceive(Context c, Intent i) { read(app); }
        };
        if (Build.VERSION.SDK_INT >= 33) {
            app.registerReceiver(changes, new IntentFilter(CHANGED), Context.RECEIVER_NOT_EXPORTED);
        } else {
            app.registerReceiver(changes, new IntentFilter(CHANGED));
        }
    }

    private static void read(Context app) {
        AudioManager am = app.getSystemService(AudioManager.class);
        if (am == null) return;
        int nowMax = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        int now = am.getStreamVolume(AudioManager.STREAM_MUSIC);
        if (nowMax > 0 && (now != level || nowMax != max)) {
            level = now;
            max = nowMax;
            MediaService.volume(now, nowMax);
        }
    }
}
