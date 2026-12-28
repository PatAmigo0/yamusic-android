package io.github.spolzermod.yamusicrs;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.os.Build;
import android.os.Handler;

/** Кому сейчас принадлежит звук: звонок ставит музыку на паузу, выдернутые наушники тоже. */
final class AudioFocus {
    interface Owner {
        /** Звук отобрали насовсем или наушники выдернули. */
        void lost();

        /** Звук забрали ненадолго, после него музыка продолжится. */
        void lostForNow();

        void regained();
    }

    private static AudioFocusRequest request;
    private static BroadcastReceiver noisy;

    private AudioFocus() {}

    /** Возвращает false, если звук занят: например, идёт звонок. */
    static boolean take(Context app, Handler main, final Owner owner) {
        listenForUnplugging(app, owner);
        if (request == null) {
            request = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                            .build())
                    // Под голос навигатора музыку приглушает сама система.
                    .setWillPauseWhenDucked(false)
                    .setOnAudioFocusChangeListener(new AudioManager.OnAudioFocusChangeListener() {
                        public void onAudioFocusChange(int change) {
                            if (change == AudioManager.AUDIOFOCUS_LOSS) owner.lost();
                            else if (change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) owner.lostForNow();
                            else if (change == AudioManager.AUDIOFOCUS_GAIN) owner.regained();
                        }
                    }, main)
                    .build();
        }
        AudioManager am = app.getSystemService(AudioManager.class);
        return am == null || am.requestAudioFocus(request) != AudioManager.AUDIOFOCUS_REQUEST_FAILED;
    }

    static void give(Context app) {
        AudioManager am = app == null ? null : app.getSystemService(AudioManager.class);
        if (am != null && request != null) am.abandonAudioFocusRequest(request);
    }

    private static void listenForUnplugging(Context app, final Owner owner) {
        if (noisy != null) return;
        noisy = new BroadcastReceiver() {
            public void onReceive(Context c, Intent i) { owner.lost(); }
        };
        IntentFilter filter = new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY);
        if (Build.VERSION.SDK_INT >= 33) {
            app.registerReceiver(noisy, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            app.registerReceiver(noisy, filter);
        }
    }

    static void forgetUnplugging(Context app) {
        if (noisy == null || app == null) return;
        try {
            app.unregisterReceiver(noisy);
        } catch (IllegalArgumentException ignored) {
        }
        noisy = null;
    }
}
