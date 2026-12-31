package io.github.spolzermod.yamusicrs;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.drawable.Icon;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.SystemClock;

/** Как плеер выглядит в шторке и на экране блокировки: сессия и уведомление. */
final class Shade {
    static final int ID = 1;
    private static final String CHANNEL = "playback";
    private static String channelName;

    /** Что показать. */
    static final class Track {
        String title, artist;
        long duration, position;
        boolean playing, buffering, liked;
    }

    private static MediaSession session;
    private static Bitmap art;
    /** Последнее показанное уведомление; null, если плеера в шторке нет. */
    static Notification shown;

    private Shade() {}

    static void setArt(Bitmap cover) {
        art = cover;
    }

    static void show(Context app, Track t, MediaSession.Callback buttons) {
        if (session == null) {
            session = new MediaSession(app, "yamusic-rs");
            session.setCallback(buttons);
            session.setSessionActivity(openApp(app));
            session.setActive(true);
        }
        MediaMetadata.Builder meta = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, t.title)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, t.artist)
                .putLong(MediaMetadata.METADATA_KEY_DURATION, t.duration);
        if (art != null) {
            meta.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, art);
            meta.putBitmap(MediaMetadata.METADATA_KEY_ART, art);
        }
        session.setMetadata(meta.build());
        session.setPlaybackState(state(t));
        shown = notification(app, t);
    }

    static void clear(Context app) {
        NotificationManager nm = manager(app);
        if (nm != null) nm.cancel(ID);
        if (session != null) {
            session.release();
            session = null;
        }
        shown = null;
        art = null;
    }

    /** Обновить уведомление без переднего плана. */
    static void post(Context app) {
        NotificationManager nm = manager(app);
        if (nm != null && shown != null) nm.notify(ID, shown);
    }

    /** Что показать, когда плееру показать нечего, а система уже ждёт уведомление. */
    static Notification blank(Context app) {
        ensureChannel(app);
        return new Notification.Builder(app, CHANNEL)
                .setSmallIcon(R.drawable.ic_star)
                .setContentTitle(MediaService.tr("Яндекс Музыка"))
                .setContentIntent(openApp(app))
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setShowWhen(false)
                .build();
    }

    private static PlaybackState state(Track t) {
        int code = t.buffering ? PlaybackState.STATE_BUFFERING
                : t.playing ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED;
        return new PlaybackState.Builder()
                .setActions(PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE | PlaybackState.ACTION_PLAY_PAUSE
                        | PlaybackState.ACTION_SKIP_TO_NEXT | PlaybackState.ACTION_SKIP_TO_PREVIOUS
                        | PlaybackState.ACTION_SEEK_TO | PlaybackState.ACTION_STOP)
                .setState(code, t.position, t.playing && !t.buffering ? 1f : 0f, SystemClock.elapsedRealtime())
                .addCustomAction(new PlaybackState.CustomAction.Builder("dislike", MediaService.tr("Не нравится"),
                        R.drawable.ic_dislike).build())
                .addCustomAction(new PlaybackState.CustomAction.Builder("like",
                        t.liked ? MediaService.tr("Убрать из «Мне нравится»") : MediaService.tr("Нравится"),
                        t.liked ? R.drawable.ic_liked : R.drawable.ic_like).build())
                .build();
    }

    // До Android 13 кнопки берутся из уведомления, а не из сессии.
    private static Notification notification(Context app, Track t) {
        ensureChannel(app);
        return new Notification.Builder(app, CHANNEL)
                .setSmallIcon(R.drawable.ic_star)
                .setContentTitle(t.title)
                .setContentText(t.artist)
                .setLargeIcon(art)
                .setColorized(true)
                .setCategory(Notification.CATEGORY_TRANSPORT)
                .setContentIntent(session.getController().getSessionActivity())
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setShowWhen(false)
                .setOngoing(t.playing)
                .addAction(button(app, R.drawable.ic_prev, MediaService.tr("Предыдущий"), MediaService.PREV))
                .addAction(t.playing ? button(app, R.drawable.ic_pause, MediaService.tr("Пауза"), MediaService.PAUSE)
                        : button(app, R.drawable.ic_play, MediaService.tr("Слушать"), MediaService.PLAY))
                .addAction(button(app, R.drawable.ic_next, MediaService.tr("Следующий"), MediaService.NEXT))
                .addAction(button(app, t.liked ? R.drawable.ic_liked : R.drawable.ic_like, MediaService.tr("Нравится"), MediaService.LIKE))
                .setStyle(new Notification.MediaStyle()
                        .setMediaSession(session.getSessionToken())
                        .setShowActionsInCompactView(0, 1, 2))
                .build();
    }

    private static Notification.Action button(Context app, int icon, String title, int code) {
        Intent press = new Intent(app, MediaService.class).setAction(String.valueOf(code));
        PendingIntent pending = PendingIntent.getForegroundService(app, code, press, PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(Icon.createWithResource(app, icon), title, pending).build();
    }

    private static PendingIntent openApp(Context app) {
        Intent open = app.getPackageManager().getLaunchIntentForPackage(app.getPackageName());
        return PendingIntent.getActivity(app, 0, open, PendingIntent.FLAG_IMMUTABLE);
    }

    private static void ensureChannel(Context app) {
        NotificationManager nm = manager(app);
        String name = MediaService.tr("Плеер");
        // Повторное создание меняет каналу только имя: оно на языке приложения.
        if (nm != null && !name.equals(channelName)) {
            NotificationChannel ch = new NotificationChannel(CHANNEL, name, NotificationManager.IMPORTANCE_LOW);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
            channelName = name;
        }
    }

    private static NotificationManager manager(Context app) {
        return app == null ? null : app.getSystemService(NotificationManager.class);
    }
}
