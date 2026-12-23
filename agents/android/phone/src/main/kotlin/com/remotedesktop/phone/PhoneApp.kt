package com.remotedesktop.phone

import android.app.Application
import android.content.Context

/** Application entry point: owns the process-wide [PhoneRuntime]. */
class PhoneApp : Application() {

    lateinit var runtime: PhoneRuntime
        private set

    override fun onCreate() {
        super.onCreate()
        runtime = PhoneRuntime(this)
    }
}

/** Convenience accessor for the process-wide runtime (Activity, Fragments, Service). */
val Context.phoneRuntime: PhoneRuntime
    get() = (applicationContext as PhoneApp).runtime
