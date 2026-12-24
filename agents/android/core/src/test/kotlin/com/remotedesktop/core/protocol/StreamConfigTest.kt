package com.remotedesktop.core.protocol

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pure-JVM tests for protocol v1.5 stream presets, clamping, state JSON and controller options. */
class StreamConfigTest {

    @Test
    fun presets_matchProtocolV15() {
        assertEquals(StreamSpec("low", 640, 30, 50, 4000), Preset.LOW.spec)
        assertEquals(StreamSpec("balanced", 960, 60, 60, 12000), Preset.BALANCED.spec)
        assertEquals(StreamSpec("high", 1280, 60, 70, 25000), Preset.HIGH.spec)
        assertEquals(Preset.LOW, Preset.fromWire("low"))
        assertEquals(Preset.HIGH, Preset.fromWire("high"))
        assertNull(Preset.fromWire("ultra"))
    }

    @Test
    fun hardLimits_allowHighRefreshAndBitrate() {
        assertEquals(240, StreamSpec.FPS_MAX)
        assertEquals(1, StreamSpec.FPS_MIN)
        assertEquals(0, StreamSpec.MAX_BITRATE_KBPS_MIN)
        assertEquals(200000, StreamSpec.MAX_BITRATE_KBPS_MAX)
        assertEquals(Triple(240, 320, 40), StreamSpec.clamp(10_000L, 1L, -5L))
        assertEquals(Triple(1, 1920, 85), StreamSpec.clamp(-1L, 99_999L, 999L))
        assertEquals(0, StreamSpec.clampBitrate(-100L))
        assertEquals(200000, StreamSpec.clampBitrate(9_999_999L))
    }

    @Test
    fun applyConfigure_usesPresetAsBaseAndResetsMissingFields() {
        assertEquals(Preset.BALANCED.spec, StreamSpec.applyConfigure(null, null, null, null, null))
        assertEquals(Preset.HIGH.spec, StreamSpec.applyConfigure(Preset.HIGH, null, null, null, null))
        // explicit fps on a preset → custom, other fields stay at the preset base
        val tuned = StreamSpec.applyConfigure(Preset.BALANCED, 144L, null, null, null)
        assertEquals("custom", tuned.preset)
        assertEquals(144, tuned.fps)
        assertEquals(960, tuned.longEdge)
        assertEquals(60, tuned.quality)
        assertEquals(12000, tuned.maxBitrateKbps)
        // explicit bitrate only
        val capped = StreamSpec.applyConfigure(Preset.HIGH, null, null, null, 8000L)
        assertEquals("custom", capped.preset)
        assertEquals(1280, capped.longEdge)
        assertEquals(60, capped.fps)
        assertEquals(8000, capped.maxBitrateKbps)
        // explicit values that equal the preset keep the preset name
        val same = StreamSpec.applyConfigure(Preset.LOW, 30L, 640L, 50L, 4000L)
        assertEquals("low", same.preset)
        // 0 kbps means unlimited
        val unlimited = StreamSpec.applyConfigure(Preset.BALANCED, null, null, null, 0L)
        assertEquals("custom", unlimited.preset)
        assertEquals(0, unlimited.maxBitrateKbps)
        // over-limit values are clamped
        val clamped = StreamSpec.applyConfigure(Preset.BALANCED, 1000L, null, null, 999_999L)
        assertEquals(240, clamped.fps)
        assertEquals(200000, clamped.maxBitrateKbps)
    }

    @Test
    fun fromConfigurePayload_readsBitrateAndRejectsWrongTypes() {
        val spec = StreamSpec.fromConfigurePayload(
            Json.obj(
                "preset" to Json.str("high"),
                "fps" to Json.num(165),
                "max_bitrate_kbps" to Json.num(30000),
            ),
        )
        assertEquals("custom", spec.preset)
        assertEquals(165, spec.fps)
        assertEquals(1280, spec.longEdge)
        assertEquals(70, spec.quality)
        assertEquals(30000, spec.maxBitrateKbps)

        // payload without max_bitrate_kbps falls back to the preset base
        val presetOnly = StreamSpec.fromConfigurePayload(Json.obj("preset" to Json.str("low")))
        assertEquals(Preset.LOW.spec, presetOnly)

        val bad = assertThrows(ProtocolException::class.java) {
            StreamSpec.fromConfigurePayload(Json.obj("max_bitrate_kbps" to Json.str("fast")))
        }
        assertEquals(ErrorCode.INVALID_REQUEST, bad.code)
        assertEquals("stream.max_bitrate_kbps must be an integer", bad.message)

        val unknown = assertThrows(ProtocolException::class.java) {
            StreamSpec.fromConfigurePayload(Json.obj("preset" to Json.str("ultra")))
        }
        assertEquals(ErrorCode.INVALID_REQUEST, unknown.code)
    }

    @Test
    fun streamSpecAndStateJson_includeV15Fields() {
        val spec = StreamSpec("balanced", 960, 60, 60, 12000)
        val specJson = spec.toJson()
        assertEquals("balanced", specJson.string("preset"))
        assertEquals(60, specJson.int("fps"))
        assertEquals(960, specJson.int("long_edge"))
        assertEquals(60, specJson.int("quality"))
        assertEquals(12000, specJson.int("max_bitrate_kbps"))

        val state = StreamState(
            spec = spec,
            actualFps = 58.24,
            frameSeq = 7,
            dropped = 2,
            adaptive = "none",
            maxBitrateKbps = 12000,
            actualKbps = 8420,
        )
        val json = state.toJson()
        assertEquals(12000, json.int("max_bitrate_kbps"))
        assertEquals(8420, json.int("actual_kbps"))
        assertEquals(58.2, json.double("actual_fps")!!, 1e-9)
        assertEquals(7L, json.long("frame_seq"))
        assertEquals(2L, json.long("dropped"))
        // max_bitrate_kbps defaults to the spec value
        assertEquals(12000, StreamState(spec = spec).toJson().int("max_bitrate_kbps"))
    }

    @Test
    fun adaptivePolicy_thresholdIsSixtyPercentOfTarget() {
        val balanced = Preset.BALANCED.spec
        // 0.6 x 60 = 36 fps
        assertTrue(AdaptivePolicy.shouldStepDown(35.0, balanced))
        assertFalse(AdaptivePolicy.shouldStepDown(37.0, balanced))
        assertFalse(AdaptivePolicy.shouldStepDown(0.0, balanced))
        assertTrue(AdaptivePolicy.shouldStepDown(17.0, Preset.LOW.spec))
        assertFalse(AdaptivePolicy.shouldStepDown(19.0, Preset.LOW.spec))
    }

    @Test
    fun adaptivePolicy_stepsDownHighToBalancedToLowThenToFloor() {
        assertEquals(Preset.BALANCED.spec, AdaptivePolicy.stepDown(Preset.HIGH.spec))
        assertEquals(Preset.LOW.spec, AdaptivePolicy.stepDown(Preset.BALANCED.spec))

        val low30 = Preset.LOW.spec
        val low6 = AdaptivePolicy.stepDown(low30)!!
        assertEquals("low", low6.preset)
        assertEquals(6, low6.fps)
        assertEquals(640, low6.longEdge)
        assertEquals(50, low6.quality)
        assertEquals(4000, low6.maxBitrateKbps)

        val low4 = AdaptivePolicy.stepDown(low6)!!
        assertEquals("low", low4.preset)
        assertEquals(4, low4.fps)

        assertNull(AdaptivePolicy.stepDown(low4))
    }

    @Test
    fun options_listsExposeStandardFpsQualityAndBitrateChoices() {
        assertEquals(0, StreamOptions.FOLLOW_PRESET)
        assertEquals(listOf("fps_auto", "fps_30", "fps_60", "fps_120", "fps_144", "fps_165"), StreamOptions.FPS.map { it.id })
        assertEquals(listOf(0, 30, 60, 120, 144, 165), StreamOptions.FPS.map { it.value })
        assertEquals(
            listOf("quality_auto", "quality_45", "quality_55", "quality_65", "quality_75", "quality_85"),
            StreamOptions.QUALITY.map { it.id },
        )
        assertEquals(listOf(0, 45, 55, 65, 75, 85), StreamOptions.QUALITY.map { it.value })
        assertEquals(
            listOf(
                "bitrate_auto", "bitrate_2m", "bitrate_4m", "bitrate_8m",
                "bitrate_12m", "bitrate_20m", "bitrate_30m", "bitrate_50m",
            ),
            StreamOptions.BITRATE.map { it.id },
        )
        assertEquals(listOf(0, 2000, 4000, 8000, 12000, 20000, 30000, 50000), StreamOptions.BITRATE.map { it.value })
        for (option in StreamOptions.FPS + StreamOptions.QUALITY + StreamOptions.BITRATE) {
            assertTrue(option.label.isNotBlank())
        }
    }

    @Test
    fun options_effectiveMaxFpsHonoursHostCaptureAndRelayLimits() {
        assertEquals(StreamSpec.FPS_MAX, StreamOptions.effectiveMaxFps(null))
        assertEquals(15, StreamOptions.effectiveMaxFps(null, 15))
        assertEquals(120, StreamOptions.effectiveMaxFps(capsWithMaxFps(240), 120))
        assertEquals(60, StreamOptions.effectiveMaxFps(capsWithMaxFps(60), 240))
        assertEquals(15, StreamOptions.effectiveMaxFps(capsWithMaxFps(15), 240))
        assertEquals(StreamSpec.FPS_MAX, StreamOptions.effectiveMaxFps(capsWithMaxFps(0), 0))
    }

    @Test
    fun options_fpsEnabledDisablesOptionsAboveTheCap() {
        val fps = StreamOptions.FPS
        val nonRoot = capsWithMaxFps(60)
        assertTrue(StreamOptions.fpsEnabled(fps[0], nonRoot))
        assertTrue(StreamOptions.fpsEnabled(fps[2], nonRoot)) // 60
        assertFalse(StreamOptions.fpsEnabled(fps[3], nonRoot)) // 120
        assertFalse(StreamOptions.fpsEnabled(fps[5], nonRoot)) // 165
        assertFalse(StreamOptions.fpsEnabled(fps[1], capsWithMaxFps(15))) // 30 on a root host
        assertTrue(StreamOptions.fpsEnabled(fps[5], capsWithMaxFps(240)))
        assertFalse(StreamOptions.fpsEnabled(fps[4], capsWithMaxFps(240), 120)) // relay limit 120
        assertTrue(StreamOptions.fpsEnabled(fps[3], capsWithMaxFps(240), 120))
    }

    @Test
    fun options_resolveSpecBuildsACompleteConfigureSpec() {
        val base = StreamOptions.resolveSpec(Preset.BALANCED, 0, 0, 0)
        assertEquals(Preset.BALANCED.spec, base)
        assertEquals("balanced", base.preset)

        val tuned = StreamOptions.resolveSpec(Preset.BALANCED, 144, 75, 30000)
        assertEquals(StreamSpec("custom", 960, 144, 75, 30000), tuned)

        val low = StreamOptions.resolveSpec(Preset.LOW, 0, 0, 0)
        assertEquals(StreamSpec("low", 640, 30, 50, 4000), low)

        // fps is capped by the host capture capability (root screencap = 15)
        val capped = StreamOptions.resolveSpec(Preset.BALANCED, 165, 0, 0, maxFps = 15)
        assertEquals(15, capped.fps)
        assertEquals("custom", capped.preset)
        assertEquals(60, capped.quality)
        assertEquals(12000, capped.maxBitrateKbps)

        // out-of-range choices are clamped
        val clamped = StreamOptions.resolveSpec(Preset.HIGH, 999, 999, 999_999)
        assertEquals(240, clamped.fps)
        assertEquals(85, clamped.quality)
        assertEquals(200000, clamped.maxBitrateKbps)
    }

    private fun capsWithMaxFps(maxFps: Int): Capabilities = Capabilities(
        backend = BackendCapabilities(Mode.AUTO, BackendKind.NONROOT, false, null, true),
        capture = CaptureCapabilities(CaptureBackendKind.MEDIA_PROJECTION, maxFps, 1920, false),
        input = InputCapabilities.NONE,
    )
}
