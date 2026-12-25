package io.github.fariszr.wisp

import android.app.Application
import android.content.Context

class WispApp : Application() {
    val core: Core by lazy { Core(this) }

    override fun onCreate() {
        super.onCreate()
        Notifications.createChannels(this)
    }
}

val Context.wispCore: Core
    get() = (applicationContext as WispApp).core
