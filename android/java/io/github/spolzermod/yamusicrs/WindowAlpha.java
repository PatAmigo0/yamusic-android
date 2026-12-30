package io.github.spolzermod.yamusicrs;

import android.app.Activity;
import android.graphics.PixelFormat;

/** Окно с прозрачностью: под ним лежит слой волны. */
public final class WindowAlpha {
    private WindowAlpha() {}

    public static void allow(Activity activity) {
        activity.runOnUiThread(() -> activity.getWindow().setFormat(PixelFormat.RGBA_8888));
    }
}
