package com.remotedesktop.phone

import android.content.Context

data class PhoneSettingsData(
    val relayUrl: String,
    val deviceName: String,
    val enrollSecret: String,
    val remoteSwitchAllowed: Boolean,
)

/** SharedPreferences-backed app settings (non-secret; the device token lives in EncryptedTokenStore). */
class PhoneSettings(context: Context) {

    private val prefs = context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    fun load(): PhoneSettingsData = PhoneSettingsData(
        relayUrl = RelayAddress.normalize(prefs.getString(KEY_RELAY_URL, null) ?: BuildConfig.RD_RELAY_URL),
        deviceName = prefs.getString(KEY_DEVICE_NAME, null)?.takeIf { it.isNotBlank() } ?: defaultDeviceName(),
        enrollSecret = prefs.getString(KEY_ENROLL_SECRET, null) ?: "",
        remoteSwitchAllowed = prefs.getBoolean(KEY_REMOTE_SWITCH, true),
    )

    fun save(relayUrl: String, deviceName: String, enrollSecret: String) {
        prefs.edit()
            .putString(KEY_RELAY_URL, RelayAddress.normalize(relayUrl))
            .putString(KEY_DEVICE_NAME, deviceName)
            .putString(KEY_ENROLL_SECRET, enrollSecret)
            .apply()
    }

    fun saveRemoteSwitchAllowed(allowed: Boolean) {
        prefs.edit().putBoolean(KEY_REMOTE_SWITCH, allowed).apply()
    }

    private fun defaultDeviceName(): String {
        val model = android.os.Build.MODEL?.trim().orEmpty()
        return if (model.isNotEmpty()) model else "Android Phone"
    }

    companion object {
        private const val PREFS = "rd_phone_settings"
        private const val KEY_RELAY_URL = "relay_url"
        private const val KEY_DEVICE_NAME = "device_name"
        private const val KEY_ENROLL_SECRET = "enroll_secret"
        private const val KEY_REMOTE_SWITCH = "remote_switch_allowed"

        fun normalizeRelayUrl(raw: String): String = RelayAddress.normalize(raw)
    }
}
