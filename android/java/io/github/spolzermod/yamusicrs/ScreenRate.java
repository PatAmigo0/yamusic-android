package io.github.spolzermod.yamusicrs;

import android.app.Activity;
import android.view.Window;
import android.view.WindowManager;

/** Частота экрана, которой хватает окну. */
final class ScreenRate {
    private ScreenRate() {}

    /** 0: решает система. */
    static void prefer(final Activity activity, final float rate) {
        activity.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                Window window = activity.getWindow();
                WindowManager.LayoutParams p = window.getAttributes();
                if (p.preferredRefreshRate == rate) return;
                p.preferredRefreshRate = rate;
                window.setAttributes(p);
            }
        });
    }
}
