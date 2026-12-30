package io.github.spolzermod.yamusicrs;

import android.app.Activity;
import android.os.Build;
import android.view.HapticFeedbackConstants;
import android.view.View;

/** Короткий тактильный отклик при прокрутке колеса волн. */
public final class Haptics {
    private Haptics() {}

    /** Одиночный тик через системный виброотклик, без разрешения VIBRATE. */
    public static void tick(Activity activity) {
        activity.runOnUiThread(() -> {
            View decor = activity.getWindow() != null ? activity.getWindow().getDecorView() : null;
            if (decor == null) {
                return;
            }
            int code = Build.VERSION.SDK_INT >= 34
                ? HapticFeedbackConstants.SEGMENT_FREQUENT_TICK
                : HapticFeedbackConstants.CLOCK_TICK;
            decor.performHapticFeedback(code);
        });
    }
}
