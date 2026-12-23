package com.remotedesktop.core.store

/** Host credentials issued by `POST /api/v1/devices/register` (PROTOCOL §4.2). */
data class DeviceCredentials(
    val deviceId: String,
    val deviceToken: String,
)

/**
 * Persistence boundary for host credentials.
 *
 * Production code on Android MUST use [EncryptedTokenStore] (Android Keystore-wrapped AES-GCM).
 * Tests and previews use [InMemoryTokenStore]. Tokens are never written to logs or plain files
 * (SECURITY §4: host token lives only in encrypted storage).
 */
interface TokenStore {
    fun load(): DeviceCredentials?

    fun save(creds: DeviceCredentials)

    fun clear()
}

class InMemoryTokenStore(initial: DeviceCredentials? = null) : TokenStore {
    private var creds: DeviceCredentials? = initial

    override fun load(): DeviceCredentials? = creds

    override fun save(creds: DeviceCredentials) {
        this.creds = creds
    }

    override fun clear() {
        creds = null
    }
}
