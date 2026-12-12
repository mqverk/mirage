package com.mirage.browser

import android.app.Application

/**
 * Process-wide entry point.
 *
 * The native bridge is loaded lazily by [BrowserViewModel] so that a build
 * without the cargo-ndk output still starts and can show an honest error
 * instead of crashing on class load.
 */
class MirageApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        instance = this
    }

    companion object {
        lateinit var instance: MirageApplication
            private set
    }
}
