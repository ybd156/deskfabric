package com.remotedesktop.core.host

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pure-JVM tests for the host-side bitrate budget (protocol v1.5). */
class BitrateBudgetTest {

    @Test
    fun frameBudgetBytes_dividesKbpsByFps() {
        // 0 = unlimited → no budget at all
        assertEquals(0L, BitrateBudget.frameBudgetBytes(0, 60))
        assertEquals(0L, BitrateBudget.frameBudgetBytes(-1, 60))
        // balanced preset: 12000 kbps @ 60 fps → 25000 bytes per frame
        assertEquals(25000L, BitrateBudget.frameBudgetBytes(12000, 60))
        // low preset: 4000 kbps @ 30 fps → 16666 bytes per frame
        assertEquals(16666L, BitrateBudget.frameBudgetBytes(4000, 30))
        // high preset: 25000 kbps @ 60 fps → 52083 bytes per frame
        assertEquals(52083L, BitrateBudget.frameBudgetBytes(25000, 60))
        // fps 0 is treated as 1 instead of dividing by zero
        assertEquals(1500000L, BitrateBudget.frameBudgetBytes(12000, 0))
    }

    @Test
    fun overBudget_allowsOneAndAHalfTimesTheBudget() {
        // budget 25000 → 1.5x = 37500 bytes
        assertFalse(BitrateBudget.overBudget(0, 12000, 60))
        assertFalse(BitrateBudget.overBudget(25000, 12000, 60))
        assertFalse(BitrateBudget.overBudget(37500, 12000, 60))
        assertTrue(BitrateBudget.overBudget(37501, 12000, 60))
        // unlimited bitrate never trims a frame
        assertFalse(BitrateBudget.overBudget(1_000_000, 0, 60))
    }

    @Test
    fun retryQuality_stepsDownOnceWithFloorOf40() {
        assertEquals(70, BitrateBudget.retryQuality(85))
        assertEquals(45, BitrateBudget.retryQuality(60))
        assertEquals(40, BitrateBudget.retryQuality(55))
        assertEquals(40, BitrateBudget.retryQuality(41))
        assertNull(BitrateBudget.retryQuality(40))
        assertNull(BitrateBudget.retryQuality(39))
    }

    @Test
    fun kbps_measuresBytesOverWindow() {
        // 25000 bytes over 2 s → 100 kbps
        assertEquals(100, BitrateBudget.kbps(25000, 2000))
        // 1 MB over 1 s → 8388 kbps
        assertEquals(8388, BitrateBudget.kbps(1_048_576, 1000))
        assertEquals(0, BitrateBudget.kbps(0, 2000))
        assertEquals(0, BitrateBudget.kbps(25000, 0))
    }
}
