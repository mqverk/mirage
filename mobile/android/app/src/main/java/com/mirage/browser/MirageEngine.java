package com.mirage.browser;

/**
 * JNI surface for the Mirage engine.
 *
 * Every method maps 1:1 to a `#[no_mangle] extern "C"` function in
 * `mobile/android/rust-bridge/src/lib.rs`. Nothing here is a stub: a `false`
 * return means the native layer refused or failed, and the caller must show
 * that honestly.
 */
public final class MirageEngine {

    /** Receives engine events as JSON on a native thread. */
    public interface EventSink {
        void onNativeEvent(String json);
    }

    static {
        System.loadLibrary("mirage_android_bridge");
    }

    private MirageEngine() {}

    /**
     * Boot the Servo-backed engine and start the event pump.
     *
     * @param sink receives every {@code EngineEvent} as JSON; may be null.
     * @return true when the engine is live.
     */
    public static native boolean nativeStart(EventSink sink);

    /** Stop the engine and join its threads. */
    public static native void nativeShutdown();

    public static native long nativeCreateTab(long containerId, long workspaceId,
                                              String url, boolean ephemeral,
                                              int width, int height, float scale);

    public static native boolean nativeCloseTab(long tabId);

    public static native boolean nativeNavigate(long tabId, String url);

    public static native boolean nativeResize(long tabId, int width, int height, float scale);

    /** Evaluate JS in a tab. */
    public static native boolean nativeEval(long tabId, String script);

    /** Copy the latest rendered frame of a tab into an ARGB_8888 Bitmap. */
    public static native boolean nativeBlitFrame(long tabId, android.graphics.Bitmap target);

    /** Ask Tor for a new circuit. Returns the new exit IP, or null. */
    public static native String nativeRotateTor();

    /** Current exit IP, or null when Tor is off / not bootstrapped. */
    public static native String nativeExitIp();
}
