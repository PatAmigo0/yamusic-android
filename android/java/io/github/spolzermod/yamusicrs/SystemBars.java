package io.github.spolzermod.yamusicrs;

import android.app.Activity;
import android.os.Build;
import android.view.View;
import android.view.WindowInsetsController;

/** Цвет значков статус-бара и навигации поверх приложения. */
public final class SystemBars {
    private SystemBars() {}

    /** Тёмные значки над светлым экраном, светлые над тёмным. */
    @SuppressWarnings("deprecation")
    public static void setLight(Activity activity, boolean light) {
        activity.runOnUiThread(() -> {
            if (Build.VERSION.SDK_INT >= 30) {
                WindowInsetsController c = activity.getWindow().getInsetsController();
                if (c == null) {
                    return;
                }
                int mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                c.setSystemBarsAppearance(light ? mask : 0, mask);
                return;
            }
            View decor = activity.getWindow().getDecorView();
            int mask = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
            int flags = decor.getSystemUiVisibility();
            decor.setSystemUiVisibility(light ? (flags | mask) : (flags & ~mask));
        });
    }
}
