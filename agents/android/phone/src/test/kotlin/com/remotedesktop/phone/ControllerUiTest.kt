package com.remotedesktop.phone

import com.remotedesktop.core.controller.ControllerStage
import com.remotedesktop.core.protocol.Preset
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pure-JVM tests for the phone controller touch mapping ([RemoteControlUi]) — no Android types. */
class RemoteControlUiTest {

    private val eps = 0.01f

    // ---- aspectFitRect ---------------------------------------------------------------------

    @Test
    fun aspectFitRect_wideFrameLetterboxesVertically() {
        val r = RemoteControlUi.aspectFitRect(400f, 400f, 1600, 800)!!
        assertEquals(0f, r.left, eps)
        assertEquals(100f, r.top, eps)
        assertEquals(400f, r.width, eps)
        assertEquals(200f, r.height, eps)
    }

    @Test
    fun aspectFitRect_tallFramePillarboxesHorizontally() {
        val r = RemoteControlUi.aspectFitRect(400f, 400f, 800, 1600)!!
        assertEquals(100f, r.left, eps)
        assertEquals(0f, r.top, eps)
        assertEquals(200f, r.width, eps)
        assertEquals(400f, r.height, eps)
    }

    @Test
    fun aspectFitRect_matchingAspectFillsView() {
        val r = RemoteControlUi.aspectFitRect(800f, 450f, 1280, 720)!!
        assertEquals(0f, r.left, eps)
        assertEquals(0f, r.top, eps)
        assertEquals(800f, r.width, eps)
        assertEquals(450f, r.height, eps)
    }

    @Test
    fun aspectFitRect_invalidInputsReturnNull() {
        assertNull(RemoteControlUi.aspectFitRect(0f, 100f, 100, 100))
        assertNull(RemoteControlUi.aspectFitRect(100f, -1f, 100, 100))
        assertNull(RemoteControlUi.aspectFitRect(100f, 100f, 0, 100))
        assertNull(RemoteControlUi.aspectFitRect(100f, 100f, 100, 0))
    }

    // ---- FitRect coordinate mapping --------------------------------------------------------

    @Test
    fun fitRect_mapsLetterboxedPointToFrameAndClamps() {
        // view 400x400, frame 1600x800 → rect top=100, height=200
        val r = RemoteControlUi.aspectFitRect(400f, 400f, 1600, 800)!!
        assertEquals(800f, r.toImageX(200f, 1600), eps)
        assertEquals(400f, r.toImageY(200f, 800), eps)
        assertEquals(0f, r.toImageY(50f, 800), eps) // above the image clamp to 0
        assertEquals(800f, r.toImageY(350f, 800), eps) // below the image clamp to max
        assertEquals(1600f, r.toImageX(999f, 1600), eps)
        assertEquals(0f, r.toImageX(-10f, 1600), eps)
    }

    // ---- classifyTouch ---------------------------------------------------------------------

    @Test
    fun classifyTouch_shortSmallMoveIsTapAtReleasePoint() {
        val g = RemoteControlUi.classifyTouch(190f, 190f, 200f, 200f, 120L, 400f, 400f, 1600, 800, slopPx = 20f)
        assertTrue(g is ControllerGesture.Tap)
        g as ControllerGesture.Tap
        assertEquals(800f, g.x, eps)
        assertEquals(400f, g.y, eps)
    }

    @Test
    fun classifyTouch_verticalSwipeIsScrollAtOriginWithRawFingerDelta() {
        // view 400x400, frame 1600x800 → rect 0,100,400x200 (vertical scale 4x, horizontal 4x).
        // Finger 100px up → frame dy = -400px. Origin (200,300) is near the image bottom.
        val g = RemoteControlUi.classifyTouch(200f, 300f, 200f, 200f, 250L, 400f, 400f, 1600, 800)
        assertTrue(g is ControllerGesture.Scroll)
        g as ControllerGesture.Scroll
        assertEquals(800f, g.x, eps)
        assertEquals(800f, g.y, eps) // origin y: (300-100)/200*800
        assertEquals(0f, g.dxPx, eps)
        assertEquals(-400f, g.dyPx, eps)
    }

    @Test
    fun classifyTouch_verticalSwipeDownHasPositiveDy() {
        val g = RemoteControlUi.classifyTouch(200f, 150f, 200f, 250f, 200L, 400f, 400f, 1600, 800)
        assertTrue(g is ControllerGesture.Scroll)
        assertEquals(200f, (g as ControllerGesture.Scroll).y, eps) // (150-100)/200*800
        assertEquals(400f, g.dyPx, eps)
    }

    @Test
    fun classifyTouch_diagonalMoveIsDragBetweenImagePoints() {
        val g = RemoteControlUi.classifyTouch(100f, 150f, 300f, 250f, 500L, 400f, 400f, 1600, 800)
        assertTrue(g is ControllerGesture.Drag)
        g as ControllerGesture.Drag
        assertEquals(400f, g.fromX, eps)
        assertEquals(200f, g.fromY, eps)
        assertEquals(1200f, g.toX, eps)
        assertEquals(600f, g.toY, eps)
        assertEquals(500, g.durationMs)
    }

    @Test
    fun classifyTouch_longPressWithoutMoveReturnsNull() {
        val g = RemoteControlUi.classifyTouch(200f, 200f, 201f, 200f, 900L, 400f, 400f, 1600, 800)
        assertNull(g)
    }

    @Test
    fun classifyTouch_largeHorizontalMoveIsDragNotScroll() {
        val g = RemoteControlUi.classifyTouch(50f, 200f, 350f, 205f, 180L, 400f, 400f, 1600, 800)
        assertTrue(g is ControllerGesture.Drag)
    }

    @Test
    fun classifyTouch_invalidFrameReturnsNull() {
        assertNull(RemoteControlUi.classifyTouch(10f, 10f, 10f, 10f, 50L, 400f, 400f, 0, 0))
        assertNull(RemoteControlUi.classifyTouch(10f, 10f, 10f, 10f, 50L, 0f, 400f, 1600, 800))
    }

    @Test
    fun classifyTouch_scrollBelowThresholdIsNotScroll() {
        // 20px vertical move with 24px threshold is under SCROLL_MIN_PX; long press → null, short → ...
        val g = RemoteControlUi.classifyTouch(200f, 200f, 200f, 180f, 500L, 400f, 400f, 1600, 800, slopPx = 10f)
        // distance 20 > slop 10, |dy| 20 < 24 → falls through to Drag
        assertTrue(g is ControllerGesture.Drag)
    }

    // ---- labels ----------------------------------------------------------------------------

    @Test
    fun stageLabel_coversAllStages() {
        for (stage in ControllerStage.values()) {
            assertTrue(RemoteControlUi.stageLabel(stage).isNotBlank())
        }
        assertEquals("控制中", RemoteControlUi.stageLabel(ControllerStage.IN_SESSION))
    }

    @Test
    fun presetLabelsRoundTrip() {
        for (p in Preset.values()) {
            val label = RemoteControlUi.presetLabel(p)
            assertTrue(label.isNotBlank())
            assertEquals(p, RemoteControlUi.presetFromLabel(label))
        }
        assertEquals(Preset.BALANCED, RemoteControlUi.presetFromLabel("unknown"))
    }

    @Test
    fun streamSummary_includesPresetResolutionAndFps() {
        val s = RemoteControlUi.streamSummary("balanced", 960, 12, 0.0)
        assertTrue(s.contains("均衡"))
        assertTrue(s.contains("960px"))
        assertTrue(s.contains("12fps"))
        val live = RemoteControlUi.streamSummary("low", 640, 10, 9.46)
        assertTrue(live.contains("9.5"))
        val custom = RemoteControlUi.streamSummary("custom", 800, 5, 0.0)
        assertTrue(custom.startsWith("custom"))
    }

    @Test
    fun onlineLabel_distinguishesOnline() {
        assertEquals("在线", RemoteControlUi.onlineLabel(true))
        assertEquals("离线", RemoteControlUi.onlineLabel(false))
    }
}
