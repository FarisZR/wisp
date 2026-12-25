package io.github.fariszr.wisp

import android.content.Context

object Native {
    init {
        System.loadLibrary("wisp_ffi")
    }

    external fun init(context: Context)
}
