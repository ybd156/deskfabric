package com.remotedesktop.core.controller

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

/** Persistence boundary for controller credentials (`controller_id` + `controller_token`). */
interface ControllerCredentialStore {
    fun load(): ControllerCredentials?

    fun save(creds: ControllerCredentials)

    fun clear()
}

/** Test / preview store. */
class InMemoryControllerCredentialStore(initial: ControllerCredentials? = null) : ControllerCredentialStore {
    private var creds: ControllerCredentials? = initial

    override fun load(): ControllerCredentials? = creds

    override fun save(creds: ControllerCredentials) {
        creds.validate()
        this.creds = creds
    }

    override fun clear() {
        creds = null
    }
}

/**
 * Production store: `controller_token` encrypted with an AES-256-GCM key held in the Android
 * Keystore; only ciphertext + IV and the non-secret `controller_id` live in private
 * SharedPreferences (separate file/alias from the host's [com.remotedesktop.core.store.EncryptedTokenStore]).
 * Any Keystore/decrypt failure yields `null` from [load] so the UI can re-pair.
 */
class EncryptedControllerCredentialStore(context: Context) : ControllerCredentialStore {
    private val prefs = context.applicationContext
        .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    override fun load(): ControllerCredentials? {
        val controllerId = prefs.getString(KEY_CONTROLLER_ID, null) ?: return null
        val cipherText = prefs.getString(KEY_TOKEN_CIPHER, null) ?: return null
        val iv = prefs.getString(KEY_TOKEN_IV, null) ?: return null
        val token = runCatching { decrypt(cipherText, iv) }.getOrNull() ?: return null
        if (!ControllerCredentials.isValid(controllerId, token)) return null
        return ControllerCredentials(controllerId, token)
    }

    override fun save(creds: ControllerCredentials) {
        if (!Protocol.CONTROLLER_ID_REGEX.matches(creds.controllerId)) throw IllegalArgumentException("invalid controller_id")
        if (!Protocol.TOKEN_REGEX.matches(creds.controllerToken)) throw IllegalArgumentException("invalid controller token")
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, secretKey())
        val encrypted = cipher.doFinal(creds.controllerToken.toByteArray(Charsets.UTF_8))
        prefs.edit()
            .putString(KEY_CONTROLLER_ID, creds.controllerId)
            .putString(KEY_TOKEN_CIPHER, Base64.encodeToString(encrypted, Base64.NO_WRAP))
            .putString(KEY_TOKEN_IV, Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
            .apply()
    }

    override fun clear() {
        prefs.edit().remove(KEY_CONTROLLER_ID).remove(KEY_TOKEN_CIPHER).remove(KEY_TOKEN_IV).apply()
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
        private const val KEY_ALIAS = "rd_controller_token_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val GCM_TAG_BITS = 128
        private const val PREFS_NAME = "rd_core_controller_credentials"
        private const val KEY_CONTROLLER_ID = "controller_id"
        private const val KEY_TOKEN_CIPHER = "controller_token_cipher"
        private const val KEY_TOKEN_IV = "controller_token_iv"
    }
}
