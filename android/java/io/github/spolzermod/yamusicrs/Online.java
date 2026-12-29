package io.github.spolzermod.yamusicrs;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;

/** Сеть появилась или сменилась: всё, что её ждёт, пробует сразу, а не по таймеру. */
final class Online {
    private Online() {}

    static void watch(Context app) {
        ConnectivityManager cm = app.getSystemService(ConnectivityManager.class);
        if (cm == null) return;
        try {
            cm.registerDefaultNetworkCallback(new ConnectivityManager.NetworkCallback() {
                private boolean works;

                @Override public void onAvailable(Network network) {
                    works = false;
                    MediaService.action(MediaService.ONLINE);
                }

                // Интернет пропал у роутера и вернулся: сеть та же, меняется только её пометка.
                @Override public void onCapabilitiesChanged(Network network, NetworkCapabilities now) {
                    boolean before = works;
                    works = now.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED);
                    if (works && !before) MediaService.action(MediaService.ONLINE);
                }
            });
        } catch (RuntimeException e) {
            // Система ограничивает число подписок. Без неё останутся повторы по таймеру.
        }
    }
}
