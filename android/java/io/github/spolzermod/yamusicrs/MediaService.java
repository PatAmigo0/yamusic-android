package io.github.spolzermod.yamusicrs;

import android.app.Notification;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.media.session.MediaSession;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;

/** Пока играет музыка, держит процесс на переднем плане и передаёт плееру команды системы. */
public class MediaService extends Service {
    static final int PLAY = 0, PAUSE = 1, NEXT = 2, PREV = 3, LIKE = 4, DISLIKE = 5, LEAVE = 6, ONLINE = 7;
    /** Сколько ждать плеер после «Слушать», прежде чем отпустить передний план. */
    private static final int PLAY_WAIT_MS = 2000;
    /**
     * Сколько после паузы держать передний план. Музыку могут продолжить с другого устройства, а
     * приложению в фоне Android его уже не вернёт. Столько же ждёт и соединение с Яндексом.
     */
    private static final int PAUSED_MS = 5 * 60 * 1000;

    static native void action(int code);

    private static native String translate(String text);

    /** Надпись на языке приложения. Словарь один на всех и лежит в Rust, без него она остаётся русской. */
    static String tr(String text) {
        return ready ? translate(text) : text;
    }

    static native void seek(long ms);

    static native void volume(int level, int max);

    private static final Handler main = new Handler(Looper.getMainLooper());

    private static Context app;
    private static MediaService running;
    /** Плеер на Rust запущен. В процессе, который поднял старое уведомление, его нет. */
    private static volatile boolean ready;
    private static boolean playing;
    private static boolean inForeground;
    /** Звук забрали ненадолго: музыка продолжится сама. */
    private static boolean resumeOnGain;
    /** Пауза идёт, и передний план скоро отпустим. */
    private static boolean leaving;
    /** Нажали «Слушать», а плеер ещё не ответил. */
    private static boolean pendingPlay;

    // ---------- вызовы из Rust, с любого потока ----------

    public static void start(final Context ctx) {
        main.post(new Runnable() {
            public void run() {
                app = ctx.getApplicationContext();
                ready = true;
                Volume.watch(app);
                Online.watch(app);
            }
        });
    }

    public static void update(String title, String artist, byte[] cover, final boolean sameCover, long duration,
            long position, boolean isPlaying, boolean buffering, boolean liked) {
        final Shade.Track t = new Shade.Track();
        t.title = title;
        t.artist = artist;
        t.duration = duration;
        t.position = position;
        t.playing = isPlaying;
        t.buffering = buffering;
        t.liked = liked;
        // Картинку разбираем здесь: главный поток занят окном.
        final Bitmap art = cover == null ? null : BitmapFactory.decodeByteArray(cover, 0, cover.length);
        main.post(new Runnable() {
            public void run() {
                if (!sameCover) Shade.setArt(art);
                show(t);
            }
        });
    }

    public static void setLoading(final boolean now) {
        main.post(new Runnable() {
            public void run() { Awake.setLoading(app, now); }
        });
    }

    /** Таймер сна истёк во время звонка. */
    public static void forgetResume() {
        main.post(new Runnable() {
            public void run() {
                if (resumeOnGain) pause();
            }
        });
    }

    public static void hide() {
        main.post(new Runnable() {
            public void run() {
                resumeOnGain = false;
                cancelPendingPlay();
                if (running != null) running.dismiss();
                Shade.clear(app);
                setPlaying(false);
                // Музыка могла стоять на паузе из-за звонка: тогда фокус ещё наш.
                release();
            }
        });
    }

    // ---------- показ и передний план ----------

    private static void show(Shade.Track t) {
        if (app == null) return;
        Shade.show(app, t, buttons);
        if (t.playing) cancelPendingPlay();
        if (t.playing || resumeOnGain || pendingPlay) {
            stayForeground();
            if (inForeground) {
                Shade.post(app);
            } else if (!promote() && t.playing) {
                // Без переднего плана музыка заглохла бы через минуту, а телефон считал бы, что она играет.
                pause();
                return;
            }
        } else {
            detachLater();
            Shade.post(app);
        }
        setPlaying(t.playing);
    }

    /** Возвращает false, если из фона на передний план не пустили. */
    private static boolean promote() {
        if (app == null || inForeground) return true;
        if (running != null) return running.enterForeground();
        try {
            app.startForegroundService(new Intent(app, MediaService.class));
            return true;
        } catch (IllegalStateException | SecurityException e) {
            Shade.post(app);
            return false;
        }
    }

    private boolean enterForeground() {
        Notification n = Shade.shown != null ? Shade.shown : Shade.blank(this);
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(Shade.ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            } else {
                startForeground(Shade.ID, n);
            }
            inForeground = true;
        } catch (IllegalStateException | SecurityException e) {
            inForeground = false;
            Shade.post(this);
        }
        return inForeground;
    }

    /** Уведомление остаётся, но процесс система уже вправе закрыть. */
    private static final Runnable detach = new Runnable() {
        public void run() {
            leaving = false;
            if (running == null || !inForeground || playing || resumeOnGain || pendingPlay) return;
            running.stopForeground(STOP_FOREGROUND_DETACH);
            inForeground = false;
        }
    };

    private static void detachLater() {
        if (leaving || !inForeground) return;
        leaving = true;
        main.postDelayed(detach, PAUSED_MS);
    }

    private static void stayForeground() {
        leaving = false;
        main.removeCallbacks(detach);
    }

    private void dismiss() {
        // Служба уже уходит: новой музыке нужна новая.
        if (running == this) running = null;
        stayForeground();
        stopForeground(STOP_FOREGROUND_REMOVE);
        inForeground = false;
        stopSelf();
    }

    // ---------- команды ----------

    private static final MediaSession.Callback buttons = new MediaSession.Callback() {
        public void onPlay() { play(); }
        public void onPause() { pause(); }
        public void onStop() { pause(); }
        public void onSkipToNext() { action(NEXT); }
        public void onSkipToPrevious() { action(PREV); }
        public void onSeekTo(long pos) { seek(pos); }
        public void onCustomAction(String a, Bundle extras) { action("like".equals(a) ? LIKE : DISLIKE); }
    };

    private static final AudioFocus.Owner owner = new AudioFocus.Owner() {
        public void lost() { pause(); }

        public void lostForNow() {
            resumeOnGain = playing || pendingPlay || resumeOnGain;
            cancelPendingPlay();
            action(PAUSE);
        }

        public void regained() {
            if (resumeOnGain) play();
        }
    };

    private static void play() {
        resumeOnGain = false;
        markPendingPlay();
        promote();
        action(PLAY);
    }

    private static void pause() {
        resumeOnGain = false;
        cancelPendingPlay();
        action(PAUSE);
        if (!playing) {
            release();
            detachLater();
        }
    }

    private static void release() {
        AudioFocus.give(app);
        AudioFocus.forgetUnplugging(app);
    }

    private static final Runnable clearPendingPlay = new Runnable() {
        public void run() {
            pendingPlay = false;
            if (!playing && !resumeOnGain) {
                release();
                detachLater();
            }
        }
    };

    private static void markPendingPlay() {
        cancelPendingPlay();
        pendingPlay = true;
        main.postDelayed(clearPendingPlay, PLAY_WAIT_MS);
    }

    private static void cancelPendingPlay() {
        pendingPlay = false;
        main.removeCallbacks(clearPendingPlay);
    }

    private static void setPlaying(boolean now) {
        if (now == playing || app == null) return;
        playing = now;
        Awake.setPlaying(app, now);
        if (now) {
            if (AudioFocus.take(app, main, owner)) {
                resumeOnGain = false;
            } else if (resumeOnGain) {
                // Звонок успел раньше этого обновления: музыка продолжится после него.
                action(PAUSE);
            } else {
                pause();
            }
            return;
        }
        // Во время звонка наушники тоже могут выдернуть: тогда музыка после него не нужна.
        if (!resumeOnGain && !pendingPlay) release();
    }

    // ---------- служба ----------

    private static int parseAction(Intent intent) {
        String a = intent == null ? null : intent.getAction();
        try {
            return a == null ? -1 : Integer.parseInt(a);
        } catch (NumberFormatException e) {
            return -1;
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        running = this;
        int code = parseAction(intent);
        // Система ждёт startForeground в ответ на startForegroundService, даже если это пауза.
        if (!inForeground) enterForeground();
        // Плеер успели закрыть, или кнопку нажали на уведомлении прошлого процесса.
        if (!ready || Shade.shown == null) {
            dismiss();
            return START_NOT_STICKY;
        }
        if (code == PLAY) {
            play();
        } else if (code == PAUSE) {
            pause();
        } else if (code >= 0) {
            action(code);
        }
        if (!(playing || resumeOnGain || pendingPlay)) detachLater();
        return START_NOT_STICKY;
    }

    // Окно Slint поднимается раз на процесс, поэтому смахнутое приложение закрываем целиком.
    @Override
    public void onTaskRemoved(Intent root) {
        if (ready) action(LEAVE);
        stopForeground(STOP_FOREGROUND_REMOVE);
        Shade.clear(this);
        android.os.Process.killProcess(android.os.Process.myPid());
    }

    @Override
    public void onDestroy() {
        if (running != this) return;
        running = null;
        inForeground = false;
        // Следующее update включит блокировки заново.
        playing = false;
        Awake.setPlaying(app, false);
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
