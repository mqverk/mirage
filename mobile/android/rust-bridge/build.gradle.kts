plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.mirage.bridge"
    compileSdk = 35

    defaultConfig {
        minSdk = 26
    }
}
