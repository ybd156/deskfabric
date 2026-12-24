package com.remotedesktop.core.host

/**
 * Host-side bitrate budget shared with the PC host (protocol v1.5).
 *
 * Per-frame budget (bytes) = `maxBitrateKbps * 1000 / 8 / fps`. A frame may exceed the
 * budget by up to 1.5x; above that it is re-encoded once at a lower quality (floor 40)
 * and dropped when it is still over budget.
 */
object BitrateBudget {
    /** 1.5x overrun allowance, kept as integer ratio to avoid floating point drift. */
    const val OVERRUN_NUMERATOR = 3L
    const val OVERRUN_DENOMINATOR = 2L

    /** Quality reduction applied for the single re-encode attempt. */
    const val RETRY_QUALITY_STEP = 15
    const val RETRY_QUALITY_FLOOR = 40

    /** Per-frame byte budget, or 0 when the bitrate cap is disabled (`maxBitrateKbps <= 0`). */
    fun frameBudgetBytes(maxBitrateKbps: Int, fps: Int): Long {
        if (maxBitrateKbps <= 0) return 0L
        val safeFps = fps.coerceAtLeast(1)
        return maxBitrateKbps.toLong() * 1000L / 8L / safeFps.toLong()
    }

    /** True when [frameBytes] exceeds 1.5x the per-frame budget. */
    fun overBudget(frameBytes: Int, maxBitrateKbps: Int, fps: Int): Boolean {
        val budget = frameBudgetBytes(maxBitrateKbps, fps)
        if (budget <= 0L) return false
        return frameBytes.toLong() * OVERRUN_DENOMINATOR > budget * OVERRUN_NUMERATOR
    }

    /** Quality for the single re-encode attempt, or null when already at/below the floor. */
    fun retryQuality(quality: Int): Int? {
        if (quality <= RETRY_QUALITY_FLOOR) return null
        return (quality - RETRY_QUALITY_STEP).coerceAtLeast(RETRY_QUALITY_FLOOR)
    }

    /** Measured kbps from [bytes] sent within [windowMs]. */
    fun kbps(bytes: Long, windowMs: Long): Int {
        if (bytes <= 0L || windowMs <= 0L) return 0
        val value = bytes * 8L / windowMs
        return value.coerceAtMost(Int.MAX_VALUE.toLong()).toInt()
    }
}
