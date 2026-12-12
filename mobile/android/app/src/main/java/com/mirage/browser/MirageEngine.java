package com.mirage.browser;

public class MirageEngine {
    static {
        System.loadLibrary("mirage_android_bridge");
    }

    public static native boolean nativeStart();
    public static native boolean nativeNavigate(long tabId, String url);
    public static native boolean nativeResize(long tabId, int width, int height, float scale);
    public static native boolean nativeEmit(String eventJson);
    public static native long nativeCreateTab(long containerId, long workspaceId, String url, boolean ephemeral, int width, int height, float scale);
    public static native boolean nativeCloseTab(long tabId);
}
