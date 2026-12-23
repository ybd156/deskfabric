package com.remotedesktop.core.controller

import com.remotedesktop.core.protocol.BackendCapabilities
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.CaptureBackendKind
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.protocol.Capabilities
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.KeyInjection
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.PointerButton
import com.remotedesktop.core.protocol.TextInjection
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ControllerInputTest {

    private fun caps(
        pointer: List<String> = listOf("move", "click", "down", "up", "scroll", "drag"),
        keys: List<String> = listOf("Enter", "Back", "Home", "Escape", "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "F5"),
        text: String = TextInjection.SENDINPUT,
    ): Capabilities = Capabilities(
        backend = BackendCapabilities(Mode.AUTO, BackendKind.NONROOT, false, null, false),
        capture = CaptureCapabilities(CaptureBackendKind.MEDIA_PROJECTION, 10, 1920, true),
        input = InputCapabilities(pointer, keys, KeyInjection.ACCESSIBILITY_NODES, text),
    )

    // ---- normalize / clamp -----------------------------------------------------------------

    @Test
    fun normalizeMapsPixelsIntoUnitSquare() {
        assertEquals(0.5 to 0.25, ControllerInput.normalize(50.0, 50.0, 100, 200))
        assertEquals(0.0 to 0.0, ControllerInput.normalize(0.0, 0.0, 100, 100))
    }

    @Test
    fun normalizeClampsOutOfRangePixels() {
        assertEquals(0.0 to 0.0, ControllerInput.normalize(-40.0, -1.0, 100, 100))
        assertEquals(1.0 to 1.0, ControllerInput.normalize(400.0, 900.0, 100, 100))
    }

    @Test
    fun normalizeHandlesDegenerateSizeAndNaN() {
        assertEquals(0.0 to 0.0, ControllerInput.normalize(10.0, 10.0, 0, 100))
        assertEquals(0.0 to 0.0, ControllerInput.normalize(10.0, 10.0, 100, 0))
        assertEquals(0.0, ControllerInput.clampUnit(Double.NaN), 0.0)
        assertEquals(0.0 to 0.0, ControllerInput.normalize(Double.NaN, Double.NaN, 100, 100))
        // Infinities clamp to the [0,1] bounds instead of producing NaN.
        assertEquals(
            1.0 to 0.0,
            ControllerInput.normalize(Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY, 100, 100),
        )
    }

    // ---- tap -------------------------------------------------------------------------------

    @Test
    fun tapProducesNormalizedClickWhenSupported() {
        val action = ControllerInput.tap(50.0, 25.0, 100, 100, caps())
        assertNotNull(action)
        action!!
        assertEquals(0.5, action.x, 1e-9)
        assertEquals(0.25, action.y, 1e-9)
        assertEquals(PointerButton.LEFT, action.button)
        assertEquals(1, action.count)
    }

    @Test
    fun tapIsNullWhenClickNotAdvertised() {
        assertNull(ControllerInput.tap(10.0, 10.0, 100, 100, caps(pointer = listOf("scroll"))))
        assertNull(ControllerInput.tap(10.0, 10.0, 100, 100, null))
    }

    // ---- drag ------------------------------------------------------------------------------

    @Test
    fun dragMapsBothEndpointsAndClampsDuration() {
        val action = ControllerInput.drag(10.0, 20.0, 90.0, 80.0, 100, 100, durationMs = 1, caps = caps())
        assertNotNull(action)
        action!!
        assertEquals(0.1, action.fromX, 1e-9)
        assertEquals(0.2, action.fromY, 1e-9)
        assertEquals(0.9, action.toX, 1e-9)
        assertEquals(0.8, action.toY, 1e-9)
        assertEquals(InputAction.DRAG_MIN_MS, action.durationMs)

        val long = ControllerInput.drag(0.0, 0.0, 10.0, 10.0, 100, 100, durationMs = 999_999, caps = caps())!!
        assertEquals(InputAction.DRAG_MAX_MS, long.durationMs)

        val def = ControllerInput.drag(0.0, 0.0, 10.0, 10.0, 100, 100, caps = caps())!!
        assertEquals(InputAction.DRAG_DEFAULT_MS, def.durationMs)
    }

    @Test
    fun dragIsNullWithoutDragCapability() {
        assertNull(ControllerInput.drag(0.0, 0.0, 5.0, 5.0, 10, 10, caps = caps(pointer = listOf("click", "move"))))
        assertNull(ControllerInput.drag(0.0, 0.0, 5.0, 5.0, 10, 10, caps = null))
    }

    // ---- scroll ----------------------------------------------------------------------------

    @Test
    fun scrollClampsNotchesAndClampsOrigin() {
        val action = ControllerInput.scroll(200.0, -20.0, 100, 100, 999, -999, caps())
        assertNotNull(action)
        action!!
        assertEquals(InputAction.MAX_SCROLL_DELTA, action.deltaX)
        assertEquals(-InputAction.MAX_SCROLL_DELTA, action.deltaY)
        assertEquals(1.0, action.x, 1e-9)
        assertEquals(0.0, action.y, 1e-9)
    }

    @Test
    fun scrollRejectsZeroDeltaAndMissingCapability() {
        assertNull(ControllerInput.scroll(10.0, 10.0, 100, 100, 0, 0, caps()))
        assertNull(ControllerInput.scroll(10.0, 10.0, 100, 100, 1, 1, caps(pointer = listOf("click"))))
        assertNull(ControllerInput.scroll(10.0, 10.0, 100, 100, 1, 1, null))
    }

    @Test
    fun swipeScrollConvertsFingerMovementToNotches() {
        // Finger moves up 96px → content scrolls down by 2 notches (delta_y = +2).
        val up = ControllerInput.swipeScroll(50.0, 50.0, 100, 100, 0.0, -96.0, caps())
        assertNotNull(up)
        assertEquals(0, up!!.deltaX)
        assertEquals(2, up.deltaY)

        // Finger moves down → delta_y negative.
        val down = ControllerInput.swipeScroll(50.0, 50.0, 100, 100, 0.0, 48.0, caps())!!
        assertEquals(-1, down.deltaY)

        // Small non-zero movement still yields at least one notch, never zero.
        val tinyUp = ControllerInput.swipeScroll(50.0, 50.0, 100, 100, 0.0, -3.0, caps())!!
        assertEquals(1, tinyUp.deltaY)
        val tinyDown = ControllerInput.swipeScroll(50.0, 50.0, 100, 100, 0.0, 3.0, caps())!!
        assertEquals(-1, tinyDown.deltaY)

        // Horizontal swipe maps to delta_x with the same "content follows finger" inversion.
        val left = ControllerInput.swipeScroll(50.0, 50.0, 100, 100, -96.0, 0.0, caps())!!
        assertEquals(2, left.deltaX)
        assertEquals(0, left.deltaY)

        // Large swipe is clamped to the protocol maximum.
        val huge = ControllerInput.swipeScroll(50.0, 50.0, 100, 100, 0.0, -10_000.0, caps())!!
        assertEquals(InputAction.MAX_SCROLL_DELTA, huge.deltaY)
    }

    @Test
    fun swipeScrollReturnsNullWhenNothingToSend() {
        assertNull(ControllerInput.swipeScroll(50.0, 50.0, 100, 100, 0.0, 0.0, caps()))
        assertNull(ControllerInput.swipeScroll(50.0, 50.0, 100, 100, 0.0, -50.0, caps(pointer = listOf("click"))))
    }

    // ---- keys / text -----------------------------------------------------------------------

    @Test
    fun keyIsGatedByWhitelistAndHostCapabilities() {
        val c = caps()
        val enter = ControllerInput.key("Enter", c)
        assertNotNull(enter)
        assertEquals("Enter", enter!!.code)
        assertNull(ControllerInput.key("Home", caps(keys = listOf("Enter"))))
        assertNull(ControllerInput.key("NotAKey", caps(keys = listOf("NotAKey"))))
        assertNull(ControllerInput.key("Enter", null))
        assertEquals("press", enter.action.wire)
    }

    @Test
    fun supportedKeysPreservesProtocolOrder() {
        val c = caps(keys = listOf("F5", "Enter", "Back", "Bogus"))
        assertEquals(listOf("Enter", "Back", "F5"), ControllerInput.supportedKeys(c))
        assertTrue(ControllerInput.supportedKeys(null).isEmpty())
    }

    @Test
    fun textIsGatedByInjectionSupportAndValidation() {
        val ok = ControllerInput.text("hello 世界", caps())
        assertNotNull(ok)
        assertEquals("hello 世界", ok!!.text)

        assertNull(ControllerInput.text("hello", caps(text = TextInjection.NONE)))
        assertNull(ControllerInput.text("hello", null))
        assertNull(ControllerInput.text("", caps()))
        assertNull(ControllerInput.text("x".repeat(InputAction.MAX_TEXT_SCALARS + 1), caps()))
        // 1024 astral scalars = exactly 4096 UTF-8 bytes → accepted; one more scalar is rejected.
        assertNotNull(ControllerInput.text("😀".repeat(InputAction.MAX_TEXT_SCALARS), caps()))
        assertNull(ControllerInput.text("😀".repeat(InputAction.MAX_TEXT_SCALARS + 1), caps()))
    }

    @Test
    fun pointerHelpersReportCapabilityTruthTable() {
        val all = caps()
        assertTrue(ControllerInput.pointerEnabled(all, ControllerInput.POINTER_CLICK))
        assertTrue(ControllerInput.pointerEnabled(all, ControllerInput.POINTER_DRAG))
        assertFalse(ControllerInput.pointerEnabled(caps(pointer = listOf("click")), ControllerInput.POINTER_SCROLL))
        assertFalse(ControllerInput.pointerEnabled(null, ControllerInput.POINTER_CLICK))
    }

    // ---- rate limiter ----------------------------------------------------------------------

    @Test
    fun limiterAllowsBurstThenSustainsRate() {
        var nowNs = 0L
        val limiter = ControllerInputLimiter(maxPerSec = 60, burst = 120, nanoClock = { nowNs })
        var taken = 0
        repeat(200) { if (limiter.tryAcquire()) taken++ }
        assertEquals(120, taken)

        // Nothing refilled yet.
        assertFalse(limiter.tryAcquire())

        // 0.5s → 30 tokens.
        nowNs += 500_000_000L
        taken = 0
        repeat(100) { if (limiter.tryAcquire()) taken++ }
        assertEquals(30, taken)

        // A long idle period never exceeds the burst allowance.
        nowNs += 100_000_000_000L
        taken = 0
        repeat(500) { if (limiter.tryAcquire()) taken++ }
        assertEquals(120, taken)
    }

    @Test
    fun limiterResetRefillsBucket() {
        var nowNs = 0L
        val limiter = ControllerInputLimiter(maxPerSec = 10, burst = 5, nanoClock = { nowNs })
        repeat(5) { assertTrue(limiter.tryAcquire()) }
        assertFalse(limiter.tryAcquire())
        limiter.reset()
        repeat(5) { assertTrue(limiter.tryAcquire()) }
        assertFalse(limiter.tryAcquire())
    }

    @Test
    fun limiterHandlesBackwardsClockWithoutRefilling() {
        var nowNs = 10_000_000_000L
        val limiter = ControllerInputLimiter(maxPerSec = 10, burst = 2, nanoClock = { nowNs })
        assertTrue(limiter.tryAcquire())
        assertTrue(limiter.tryAcquire())
        nowNs -= 5_000_000_000L // clock goes backwards; no refill and no crash
        assertFalse(limiter.tryAcquire())
    }
}
