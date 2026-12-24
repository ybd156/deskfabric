package com.remotedesktop.tv.control

import android.view.KeyEvent
import com.remotedesktop.core.controller.ControllerStage
import com.remotedesktop.core.protocol.BackendCapabilities
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.Capabilities
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.protocol.CaptureBackendKind
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.KeyInjection
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.StreamOption
import com.remotedesktop.core.protocol.StreamOptions
import com.remotedesktop.core.protocol.StreamSpec
import com.remotedesktop.core.protocol.TextInjection
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pure-JVM tests for the TV controller D-pad key mapping ([TvControlUi]). */
class TvControlUiTest {

    private val eps = 0.01f

    private fun caps(pointer: List<String> = emptyList(), keys: List<String> = emptyList()): Capabilities =
        Capabilities(
            backend = BackendCapabilities(Mode.AUTO, BackendKind.NONROOT, false, null, false),
            capture = CaptureCapabilities(CaptureBackendKind.MEDIA_PROJECTION, 12, 1280, false),
            input = InputCapabilities(pointer, keys, KeyInjection.ACCESSIBILITY_NODES, TextInjection.ACCESSIBILITY),
        )

    private val allKeys = caps(
        pointer = listOf("click", "scroll"),
        keys = listOf("Back", "Home", "Enter", "Escape", "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter"),
    )

    private val pointerOnly = caps(pointer = listOf("click"), keys = emptyList())
    private val keysOnlyNoCenter = caps(keys = listOf("Back", "DpadUp"))

    // ---- arrows ----------------------------------------------------------------------------

    @Test
    fun arrows_mapToDpadKeyCodesWhenSupported() {
        assertEquals(TvScreenKey.Send("DpadUp"), TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_UP, allKeys))
        assertEquals(TvScreenKey.Send("DpadDown"), TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_DOWN, allKeys))
        assertEquals(TvScreenKey.Send("DpadLeft"), TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_LEFT, allKeys))
        assertEquals(TvScreenKey.Send("DpadRight"), TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_RIGHT, allKeys))
    }

    @Test
    fun arrows_areNullWhenHostDoesNotAdvertiseThem() {
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_UP, pointerOnly))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_RIGHT, pointerOnly))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_UP, null))
    }

    // ---- OK / center -----------------------------------------------------------------------

    @Test
    fun center_keysPreferDpadCenterWhenSupported() {
        assertEquals(TvScreenKey.Send("DpadCenter"), TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_CENTER, allKeys))
        assertEquals(TvScreenKey.Send("DpadCenter"), TvControlUi.screenKey(KeyEvent.KEYCODE_ENTER, allKeys))
        assertEquals(TvScreenKey.Send("DpadCenter"), TvControlUi.screenKey(KeyEvent.KEYCODE_NUMPAD_ENTER, allKeys))
    }

    @Test
    fun center_keysFallBackToPointerClickWhenNoDpadCenterButClickSupported() {
        assertEquals(TvScreenKey.CenterClick, TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_CENTER, pointerOnly))
        assertEquals(TvScreenKey.CenterClick, TvControlUi.screenKey(KeyEvent.KEYCODE_ENTER, pointerOnly))
        // keys without DpadCenter and no pointer click → not deliverable
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_CENTER, keysOnlyNoCenter))
        // keys with Back but with pointer click → click at center
        assertEquals(
            TvScreenKey.CenterClick,
            TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_CENTER, caps(pointer = listOf("click"), keys = listOf("Back"))),
        )
    }

    @Test
    fun center_keysAreNullWhenNeitherKeyNorClickSupported() {
        val keysNoClick = caps(keys = listOf("Back"))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_CENTER, keysNoClick))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_DPAD_CENTER, null))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_ENTER, caps()))
    }

    // ---- Back / Escape / Home --------------------------------------------------------------

    @Test
    fun backEscapeHome_mapToKeyActionsWhenSupported() {
        assertEquals(TvScreenKey.Send("Back"), TvControlUi.screenKey(KeyEvent.KEYCODE_BACK, allKeys))
        assertEquals(TvScreenKey.Send("Escape"), TvControlUi.screenKey(KeyEvent.KEYCODE_ESCAPE, allKeys))
        assertEquals(TvScreenKey.Send("Home"), TvControlUi.screenKey(KeyEvent.KEYCODE_HOME, allKeys))
    }

    @Test
    fun backEscapeHome_areNullWhenUnsupported() {
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_BACK, pointerOnly))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_ESCAPE, keysOnlyNoCenter))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_HOME, keysOnlyNoCenter))
    }

    @Test
    fun unrelatedKeyCodesAreIgnored() {
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_A, allKeys))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_VOLUME_UP, allKeys))
        assertNull(TvControlUi.screenKey(KeyEvent.KEYCODE_MENU, allKeys))
    }

    @Test
    fun isCenterKey_matchesOnlyOkVariants() {
        assertTrue(TvControlUi.isCenterKey(KeyEvent.KEYCODE_DPAD_CENTER))
        assertTrue(TvControlUi.isCenterKey(KeyEvent.KEYCODE_ENTER))
        assertTrue(TvControlUi.isCenterKey(KeyEvent.KEYCODE_NUMPAD_ENTER))
        assertFalse(TvControlUi.isCenterKey(KeyEvent.KEYCODE_DPAD_UP))
        assertFalse(TvControlUi.isCenterKey(KeyEvent.KEYCODE_BACK))
    }

    // ---- buttons & gating ------------------------------------------------------------------

    @Test
    fun buttonKeyCodes_coverBackHomeEscapeEnterAndCenter() {
        assertEquals(
            listOf("Back", "Home", "Escape", "Enter", "DpadCenter"),
            TvControlUi.BUTTON_KEY_CODES,
        )
    }

    @Test
    fun keyAndClickGating_followCapabilities() {
        assertTrue(TvControlUi.keyEnabled(allKeys, "Enter"))
        assertFalse(TvControlUi.keyEnabled(keysOnlyNoCenter, "Enter"))
        assertFalse(TvControlUi.keyEnabled(null, "Back"))
        assertTrue(TvControlUi.clickEnabled(allKeys))
        assertTrue(TvControlUi.clickEnabled(pointerOnly))
        assertFalse(TvControlUi.clickEnabled(keysOnlyNoCenter))
        assertFalse(TvControlUi.clickEnabled(null))
    }

    // ---- geometry --------------------------------------------------------------------------

    @Test
    fun centerPoint_isFrameCenterOrZero() {
        assertEquals(640 to 360, TvControlUi.centerPoint(1280, 720))
        assertEquals(0 to 0, TvControlUi.centerPoint(0, 720))
        assertEquals(0 to 0, TvControlUi.centerPoint(1280, -1))
    }

    @Test
    fun aspectFitRect_letterboxesWideFrameAndPillarboxesTallFrame() {
        val wide = TvControlUi.aspectFitRect(400f, 400f, 1600, 800)!!
        assertEquals(0f, wide.left, eps)
        assertEquals(100f, wide.top, eps)
        assertEquals(400f, wide.width, eps)
        assertEquals(200f, wide.height, eps)

        val tall = TvControlUi.aspectFitRect(400f, 400f, 800, 1600)!!
        assertEquals(100f, tall.left, eps)
        assertEquals(0f, tall.top, eps)
        assertEquals(200f, tall.width, eps)
        assertEquals(400f, tall.height, eps)

        assertNull(TvControlUi.aspectFitRect(400f, 0f, 1600, 800))
        assertNull(TvControlUi.aspectFitRect(400f, 400f, 0, 800))
    }

    // ---- labels / hints --------------------------------------------------------------------

    @Test
    fun stageLabel_coversAllStages() {
        for (stage in ControllerStage.values()) {
            assertTrue(TvControlUi.stageLabel(stage).isNotBlank())
        }
        assertEquals("控制中", TvControlUi.stageLabel(ControllerStage.IN_SESSION))
    }

    @Test
    fun presetLabelsRoundTrip() {
        for (p in Preset.values()) {
            assertEquals(p, TvControlUi.presetFromLabel(TvControlUi.presetLabel(p)))
        }
        assertEquals(Preset.BALANCED, TvControlUi.presetFromLabel("unknown"))
    }

    @Test
    fun onlineLabel_distinguishesOnline() {
        assertEquals("在线", TvControlUi.onlineLabel(true))
        assertEquals("离线", TvControlUi.onlineLabel(false))
    }

    // ---- stream option selectors -----------------------------------------------------------

    @Test
    fun nextOption_cyclesAndSkipsDisabledOptions() {
        val options = StreamOptions.FPS
        // "follow preset" → next enabled option
        assertEquals(30, TvControlUi.nextOption(options, 0)!!.value)
        // last option wraps around to the first one
        assertEquals(0, TvControlUi.nextOption(options, 165)!!.value)
        // host capture caps at 15 fps → only "follow preset" stays selectable
        assertEquals(0, TvControlUi.nextOption(options, 0) { it.value <= 15 }!!.value)
        // host capture caps at 60 fps → 120/144/165 are skipped
        assertEquals(30, TvControlUi.nextOption(options, 0) { it.value <= 60 }!!.value)
        assertEquals(60, TvControlUi.nextOption(options, 30) { it.value <= 60 }!!.value)
        assertEquals(0, TvControlUi.nextOption(options, 60) { it.value <= 60 }!!.value)
        // nothing selectable → null
        assertNull(TvControlUi.nextOption(options, 0) { false })
        assertNull(TvControlUi.nextOption(emptyList<StreamOption>(), 0))
    }

    @Test
    fun optionButtonLabel_showsCurrentChoice() {
        assertEquals(
            "帧率：跟随预设 ▾",
            TvControlUi.optionButtonLabel("帧率", StreamOptions.FPS, StreamOptions.FOLLOW_PRESET),
        )
        assertEquals("帧率：60 fps ▾", TvControlUi.optionButtonLabel("帧率", StreamOptions.FPS, 60))
        assertEquals("画质：高清 65 ▾", TvControlUi.optionButtonLabel("画质", StreamOptions.QUALITY, 65))
        assertEquals("码率：12 Mbps ▾", TvControlUi.optionButtonLabel("码率", StreamOptions.BITRATE, 12000))
    }

    @Test
    fun streamSummary_includesResolutionFpsAndKbps() {
        assertNull(TvControlUi.streamSummary(null, 0.0, 0))
        val s = TvControlUi.streamSummary(StreamSpec("balanced", 960, 60, 60, 12000), 58.2, 8420)!!
        assertTrue(s.contains("均衡"))
        assertTrue(s.contains("960px"))
        assertTrue(s.contains("60fps"))
        assertTrue(s.contains("58.2"))
        assertTrue(s.contains("8420kbps"))
        val idle = TvControlUi.streamSummary(StreamSpec("custom", 1280, 120, 75, 0), 0.0, 0)!!
        assertTrue(idle.startsWith("custom"))
        assertTrue(idle.contains("120fps"))
        assertFalse(idle.contains("kbps"))
    }

    @Test
    fun screenHint_reflectsSessionAndCapabilities() {
        assertTrue(TvControlUi.screenHint(false, allKeys).contains("连接主机后"))
        assertTrue(TvControlUi.screenHint(true, caps()).contains("仅观看"))
        val full = TvControlUi.screenHint(true, allKeys)
        assertTrue(full.contains("方向键=遥控"))
        assertTrue(full.contains("OK=确认"))
        assertTrue(full.contains("返回键=Back"))
        val clickOnly = TvControlUi.screenHint(true, pointerOnly)
        assertTrue(clickOnly.contains("点击画面中心"))
        assertFalse(clickOnly.contains("方向键=遥控"))
    }
}
