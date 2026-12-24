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

/** Relay account session persisted locally (`username` + `rdu_...` user token). */
data class AccountCredentials(
    val username: String,
    val userToken: String,
) {
    fun validate() {
        if (!isValidUsername(username)) throw IllegalArgumentException("invalid account username")
        if (!Protocol.USER_TOKEN_REGEX.matches(userToken)) throw IllegalArgumentException("invalid account token")
    }

    companion object {
        private val USERNAME_REGEX = Regex("^[a-z0-9][a-z0-9_.-]{2,31}$")

        fun isValidUsername(username: String): Boolean = USERNAME_REGEX.matches(username)

        fun isValid(username: String, userToken: String): Boolean =
            isValidUsername(username) && Protocol.USER_TOKEN_REGEX.matches(userToken)
    }
}

/** Persistence boundary for the relay account session (`username` + `rdu_...` token). */
interface AccountCredentialStore {
    fun load(): AccountCredentials?

    fun save(creds: AccountCredentials)

    fun clear()
}

/** Test / preview store. */
class InMemoryAccountCredentialStore(initial: AccountCredentials? = null) : AccountCredentialStore {
    private var creds: AccountCredentials? = initial

    override fun load(): AccountCredentials? = creds

    override fun save(creds: AccountCredentials) {
        creds.validate()
        this.creds = creds
    }

    override fun clear() {
        creds = null
    }
}

/**
 * Production store: `user_token` encrypted with an AES-256-GCM key held in the Android Keystore;
 * only ciphertext + IV and the non-secret `username` live in private SharedPreferences. It uses
 * the same preferences file as [EncryptedControllerCredentialStore] but separate keys and a
 * separate Keystore alias, so account and controller credentials can be cleared independently.
 * Any Keystore/decrypt failure yields `null` from [load] so the UI can ask the user to log in again.
 */
class EncryptedAccountCredentialStore(context: Context) : AccountCredentialStore {
    private val prefs = context.applicationContext
        .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    override fun load(): AccountCredentials? {
        val username = prefs.getString(KEY_USERNAME, null) ?: return null
        val cipherText = prefs.getString(KEY_TOKEN_CIPHER, null) ?: return null
        val iv = prefs.getString(KEY_TOKEN_IV, null) ?: return null
        val token = runCatching { decrypt(cipherText, iv) }.getOrNull() ?: return null
        if (!AccountCredentials.isValid(username, token)) return null
        return AccountCredentials(username, token)
    }

    override fun save(creds: AccountCredentials) {
        if (!AccountCredentials.isValidUsername(creds.username)) throw IllegalArgumentException("invalid account username")
        if (!Protocol.USER_TOKEN_REGEX.matches(creds.userToken)) throw IllegalArgumentException("invalid account token")
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, secretKey())
        val encrypted = cipher.doFinal(creds.userToken.toByteArray(Charsets.UTF_8))
        prefs.edit()
            .putString(KEY_USERNAME, creds.username)
            .putString(KEY_TOKEN_CIPHER, Base64.encodeToString(encrypted, Base64.NO_WRAP))
            .putString(KEY_TOKEN_IV, Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
            .apply()
    }

    override fun clear() {
        prefs.edit().remove(KEY_USERNAME).remove(KEY_TOKEN_CIPHER).remove(KEY_TOKEN_IV).apply()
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
        private const val KEY_ALIAS = "rd_account_token_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val GCM_TAG_BITS = 128
        private const val PREFS_NAME = "rd_core_controller_credentials"
        private const val KEY_USERNAME = "account_username"
        private const val KEY_TOKEN_CIPHER = "account_token_cipher"
        private const val KEY_TOKEN_IV = "account_token_iv"
    }
}
