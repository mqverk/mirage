# Keep the JNI bridge: method names are resolved from native code.
-keep class com.mirage.browser.MirageEngine { *; }
-keepclasseswithmembernames class * {
    native <methods>;
}
