package io.github.spolzermod.yamusicrs;

import android.app.Activity;
import android.os.Build;
import android.view.Display;
import android.view.Window;
import android.view.WindowManager;

/** Частота экрана, которой хватает окну. */
final class ScreenRate {
    private ScreenRate() {}

    static float current(Activity activity) {
        return activity.getWindowManager().getDefaultDisplay().getRefreshRate();
    }

    /** 0: решает система. */
    static void prefer(final Activity activity, final float rate) {
        activity.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (rate > 0 && !switchesSmoothly(activity, rate)) return;
                Window window = activity.getWindow();
                WindowManager.LayoutParams p = window.getAttributes();
                if (p.preferredRefreshRate == rate) return;
                p.preferredRefreshRate = rate;
                window.setAttributes(p);
            }
        });
    }

    /** Без гаснущего экрана. До Android 12 узнать нельзя, но быстрые экраны телефонов переходят плавно. */
    private static boolean switchesSmoothly(Activity activity, float rate) {
        if (Build.VERSION.SDK_INT < 31) return true;
        Display.Mode mode = activity.getWindowManager().getDefaultDisplay().getMode();
        if (Math.abs(mode.getRefreshRate() - rate) < 1) return true;
        for (float other : mode.getAlternativeRefreshRates()) {
            if (Math.abs(other - rate) < 1) return true;
        }
        return false;
    }
}
