package com.remotedesktop.core.controller

import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.ProtocolException

/**
 * Pure orchestration for "ensure an account-bound controller token, then list hosts".
 *
 * Rules (API contract v1.7):
 *  - Existing valid controller credentials are reused when `GET /controller/pairings` returns 200.
 *  - Missing credentials → create directly via `POST /controller/session` (account Bearer).
 *  - Existing credentials rejected with 401/403 → recreate via `POST /controller/session`,
 *    presenting the previous generated `controllerId` so the relay rotates that same
 *    controller (identity is the generated id, never the display name).
 *  - Any other failure propagates untouched; account-token failures from `createSession`
 *    propagate to the caller so the UI can return to the login screen.
 */
object ControllerSessionBinder {
    sealed interface Outcome {
        val credentials: ControllerCredentials
        val hosts: List<ControllerHost>

        data class Reused(
            override val credentials: ControllerCredentials,
            override val hosts: List<ControllerHost>,
        ) : Outcome

        data class Created(
            override val credentials: ControllerCredentials,
            override val hosts: List<ControllerHost>,
        ) : Outcome
    }

    fun isControllerAuthRejection(e: ProtocolException): Boolean = when (e.code) {
        ErrorCode.AUTH_REQUIRED, ErrorCode.AUTH_FAILED, ErrorCode.FORBIDDEN -> true
        else -> false
    }

    fun isAccountAuthRejection(e: ProtocolException): Boolean =
        e.code == ErrorCode.AUTH_REQUIRED || e.code == ErrorCode.AUTH_FAILED

    fun bind(
        existing: ControllerCredentials?,
        listHosts: (ControllerCredentials) -> List<ControllerHost>,
        createSession: (ControllerCredentials?) -> ControllerCredentials,
    ): Outcome {
        if (existing != null && ControllerCredentials.isValid(existing.controllerId, existing.controllerToken)) {
            try {
                return Outcome.Reused(existing, ControllerHosts.sortHosts(listHosts(existing)))
            } catch (e: ProtocolException) {
                if (!isControllerAuthRejection(e)) throw e
            }
        }
        val fresh = createSession(existing)
        fresh.validate()
        return Outcome.Created(fresh, ControllerHosts.sortHosts(listHosts(fresh)))
    }
}
