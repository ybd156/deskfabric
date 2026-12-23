// Root build file for the Android host modules (`:core` shared core, `:tv` Android TV host app).
// Versions are pinned to what the local Gradle cache already holds (AGP 8.13.2, Kotlin 2.0.20).
plugins {
    id("com.android.library") version "8.13.2" apply false
    id("com.android.application") version "8.13.2" apply false
    id("org.jetbrains.kotlin.android") version "2.0.20" apply false
}
