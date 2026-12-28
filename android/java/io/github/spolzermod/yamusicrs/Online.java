package io.github.spolzermod.yamusicrs;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;

/** Сеть появилась или сменилась: всё, что её ждёт, пробует сразу, а не по таймеру. */
final class Online {
    private Online() {}

    static void watch(Context app) {
        ConnectivityManager cm = app.getSystemService(ConnectivityManager.class);
        if (cm == null) return;
        try {
            cm.registerDefaultNetworkCallback(new ConnectivityManager.NetworkCallback() {
                public void onAvailable(Network network) { MediaService.action(MediaService.ONLINE); }
            });
        } catch (RuntimeException e) {
            // Система ограничивает число подписок. Без неё останутся повторы по таймеру.
        }
    }
}
