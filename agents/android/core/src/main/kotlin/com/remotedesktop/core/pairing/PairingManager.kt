package com.remotedesktop.core.pairing

/**
 * Host-side pairing state for the phone/TV UI.
 *
 * - [requestNewCode] asks the relay for a fresh 6-digit code (`POST /api/v1/pairing/codes`);
 *   the code lives ONLY in memory (SECURITY §4.3: never persisted, never logged) and is shown
 *   on the host screen until it expires (TTL 300 s) or is replaced by a newer code.
 * - [currentCode] returns the active code only while `now < expires_at`; expired codes are
 *   dropped immediately so the UI can never display a stale code.
 * - Controller list / revoke call the relay's host pairing endpoints (`GET /api/v1/host/pairings`,
 *   `DELETE /api/v1/host/pairings/{controller_id}`); revoking closes any active session.
 *
 * All methods are thread-safe (the UI thread requests codes while the network thread refreshes).
 */
class PairingManager(
    private val rest: RelayRestClient,
    private val clock: () -> Long = { System.currentTimeMillis() },
) {
    private var active: PairingCode? = null

    @Synchronized
    fun requestNewCode(): PairingCode {
        val code = rest.createPairingCode()
        active = code
        return code
    }

    @Synchronized
    fun currentCode(nowMs: Long = clock()): PairingCode? {
        val code = active ?: return null
        if (nowMs >= code.expiresAt) {
            active = null
            return null
        }
        return code
    }

    /** Time left before the displayed code expires, in ms (0 when none is active). */
    @Synchronized
    fun remainingMs(nowMs: Long = clock()): Long {
        val code = currentCode(nowMs) ?: return 0
        return (code.expiresAt - nowMs).coerceAtLeast(0)
    }

    @Synchronized
    fun clear() {
        active = null
    }

    fun listControllers(): List<PairedController> = rest.listHostPairings()

    /** Revokes a controller; returns false when the pairing did not exist (404). */
    fun revokeController(controllerId: String): Boolean = rest.revokePairing(controllerId)
}
