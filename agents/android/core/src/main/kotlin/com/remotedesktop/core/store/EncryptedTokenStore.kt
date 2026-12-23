package com.remotedesktop.core.store

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import com.remotedesktop.core.protocol.Protocol
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Production [TokenStore]: the host `device_token` is encrypted with an AES-256-GCM key that
 * lives inside the Android Keystore (non-exportable; hardware-backed when the device has a TEE
 * or StrongBox). Only the ciphertext + IV and the non-secret `device_id` are kept in private
 * SharedPreferences.
 *
 * Failure policy: any Keystore/decrypt error returns `null` from [load] (caller re-registers)
 * instead of crashing the agent; the corrupt preference entries are cleared on the next [save].
 */
class EncryptedTokenStore(context: Context) : TokenStore {
    private val prefs = context.applicationContext
        .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    override fun load(): DeviceCredentials? {
        val deviceId = prefs.getString(KEY_DEVICE_ID, null) ?: return null
        val cipherText = prefs.getString(KEY_TOKEN_CIPHER, null) ?: return null
        val iv = prefs.getString(KEY_TOKEN_IV, null) ?: return null
        val token = runCatching { decrypt(cipherText, iv) }.getOrNull() ?: return null
        if (!Protocol.DEVICE_ID_REGEX.matches(deviceId) || !Protocol.TOKEN_REGEX.matches(token)) return null
        return DeviceCredentials(deviceId, token)
    }

    override fun save(creds: DeviceCredentials) {
        require(Protocol.DEVICE_ID_REGEX.matches(creds.deviceId)) { "invalid device_id" }
        require(Protocol.TOKEN_REGEX.matches(creds.deviceToken)) { "invalid device token" }
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, secretKey())
        val encrypted = cipher.doFinal(creds.deviceToken.toByteArray(Charsets.UTF_8))
        prefs.edit()
            .putString(KEY_DEVICE_ID, creds.deviceId)
            .putString(KEY_TOKEN_CIPHER, Base64.encodeToString(encrypted, Base64.NO_WRAP))
            .putString(KEY_TOKEN_IV, Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
            .apply()
    }

    override fun clear() {
        prefs.edit().remove(KEY_DEVICE_ID).remove(KEY_TOKEN_CIPHER).remove(KEY_TOKEN_IV).apply()
    }

    private fun decrypt(cipherB64: String, ivB64: String): String {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        val iv = Base64.decode(ivB64, Base64.NO_WRAP)
        cipher.init(Cipher.DECRYPT_MODE, secretKey(), GCMParameterSpec(GCM_TAG_BITS, iv))
        val plain = cipher.doFinal(Base64.decode(cipherB64, Base64.NO_WRAP))
        return String(plain, Charsets.UTF_8)
    }

    private fun secretKey(): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (ks.getEntry(KEY_ALIAS, null) as? KeyStore.SecretKeyEntry)?.let { return it.secretKey }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        generator.init(
            KeyGenParameterSpec.Builder(
                KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setRandomizedEncryptionRequired(true)
                .build(),
        )
        return generator.generateKey()
    }

    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "rd_host_device_token_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val GCM_TAG_BITS = 128
        private const val PREFS_NAME = "rd_core_credentials"
        private const val KEY_DEVICE_ID = "device_id"
        private const val KEY_TOKEN_CIPHER = "device_token_cipher"
        private const val KEY_TOKEN_IV = "device_token_iv"
    }
}
