package com.remotedesktop.core.protocol

/** Stream preset (`low` / `balanced` / `high`), PROTOCOL §9 (v1.5 values). */
enum class Preset(val wire: String) {
    LOW("low"), BALANCED("balanced"), HIGH("high");

    val spec: StreamSpec
        get() = when (this) {
            LOW -> StreamSpec("low", longEdge = 640, fps = 30, quality = 50, maxBitrateKbps = 4000)
            BALANCED -> StreamSpec("balanced", longEdge = 960, fps = 60, quality = 60, maxBitrateKbps = 12000)
            HIGH -> StreamSpec("high", longEdge = 1280, fps = 60, quality = 70, maxBitrateKbps = 25000)
        }

    companion object {
        fun fromWire(w: String?): Preset? = values().firstOrNull { it.wire == w }
    }
}

/**
 * Concrete stream parameters. `preset` is `low` / `balanced` / `high`, or
 * `custom` once any explicit override differs from the preset.
 * `maxBitrateKbps` is the host-side send budget in kbps (0 = unlimited).
 */
data class StreamSpec(
    val preset: String,
    val longEdge: Int,
    val fps: Int,
    val quality: Int,
    val maxBitrateKbps: Int = 0,
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "preset" to Json.str(preset),
        "fps" to Json.num(fps),
        "long_edge" to Json.num(longEdge),
        "quality" to Json.num(quality),
        "max_bitrate_kbps" to Json.num(maxBitrateKbps),
    )

    companion object {
        const val FPS_MIN = 1
        const val FPS_MAX = 240
        const val LONG_EDGE_MIN = 320
        const val LONG_EDGE_MAX = 1920
        const val QUALITY_MIN = 40
        const val QUALITY_MAX = 85
        const val MAX_BITRATE_KBPS_MIN = 0
        const val MAX_BITRATE_KBPS_MAX = 200000

        fun clamp(fps: Long, longEdge: Long, quality: Long): Triple<Int, Int, Int> {
            val f = fps.coerceIn(FPS_MIN.toLong(), FPS_MAX.toLong()).toInt()
            val le = longEdge.coerceIn(LONG_EDGE_MIN.toLong(), LONG_EDGE_MAX.toLong()).toInt()
            val q = quality.coerceIn(QUALITY_MIN.toLong(), QUALITY_MAX.toLong()).toInt()
            return Triple(f, le, q)
        }

        fun clampBitrate(maxBitrateKbps: Long): Int =
            maxBitrateKbps.coerceIn(MAX_BITRATE_KBPS_MIN.toLong(), MAX_BITRATE_KBPS_MAX.toLong()).toInt()

        /**
         * Resolve a `stream.configure` payload: optional preset first, then
         * explicit overrides (missing fields fall back to the preset base),
         * then clamp to hard limits. Preset alone always yields that preset.
         */
        fun applyConfigure(
            preset: Preset?,
            fps: Long?,
            longEdge: Long?,
            quality: Long?,
            maxBitrateKbps: Long? = null,
        ): StreamSpec {
            // No preset → the balanced preset is the base (and keeps its name when untouched).
            val effective = preset ?: Preset.BALANCED
            val base = effective.spec
            val (f, le, q) = clamp(
                fps ?: base.fps.toLong(),
                longEdge ?: base.longEdge.toLong(),
                quality ?: base.quality.toLong(),
            )
            val b = clampBitrate(maxBitrateKbps ?: base.maxBitrateKbps.toLong())
            val presetName = if (effective.spec.fps == f && effective.spec.longEdge == le &&
                effective.spec.quality == q && effective.spec.maxBitrateKbps == b
            ) {
                effective.wire
            } else {
                "custom"
            }
            return StreamSpec(presetName, le, f, q, b)
        }

        /**
         * Parse a `stream.configure` payload object. Fields are optional;
         * wrong types → [ProtocolException] INVALID_REQUEST.
         */
        fun fromConfigurePayload(payload: JsonValue.Obj): StreamSpec {
            val preset: Preset? = payload.stringOrNull("preset")?.let {
                Preset.fromWire(it) ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "unknown stream preset: $it")
            }
            fun intOrNull(key: String): Long? {
                if (!payload.has(key) || payload.isNull(key)) return null
                return payload.long(key) ?: throw ProtocolException(ErrorCode.INVALID_REQUEST, "stream.$key must be an integer")
            }
            return applyConfigure(
                preset,
                intOrNull("fps"),
                intOrNull("long_edge"),
                intOrNull("quality"),
                intOrNull("max_bitrate_kbps"),
            )
        }
    }
}

/** `stream.state` payload (PROTOCOL §9). `actualKbps` is the measured recent send rate. */
data class StreamState(
    val spec: StreamSpec,
    val actualFps: Double = 0.0,
    val frameSeq: Long = 0,
    val dropped: Long = 0,
    val adaptive: String = "none",
    val maxBitrateKbps: Int = spec.maxBitrateKbps,
    val actualKbps: Int = 0,
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "preset" to Json.str(spec.preset),
        "fps" to Json.num(spec.fps),
        "long_edge" to Json.num(spec.longEdge),
        "quality" to Json.num(spec.quality),
        "max_bitrate_kbps" to Json.num(maxBitrateKbps),
        "actual_kbps" to Json.num(actualKbps),
        "actual_fps" to Json.num(Math.round(actualFps * 10.0) / 10.0),
        "frame_seq" to Json.num(frameSeq),
        "dropped" to Json.num(dropped),
        "adaptive" to Json.str(adaptive),
    )
}

/**
 * Adaptive step-down rules (PROTOCOL §9):
 * - last 3 s actual_fps < 0.6 × target fps → step down one preset (high→balanced→low)
 * - at `low`, step fps 6→4 (never below 4)
 * - only down, never auto-up; an explicit `stream.configure` resets.
 */
object AdaptivePolicy {
    fun shouldStepDown(actualFps: Double, spec: StreamSpec): Boolean =
        actualFps > 0.0 && actualFps < 0.6 * spec.fps

    /** Next lower spec, or `null` when already at the floor (low / 4 fps). */
    fun stepDown(spec: StreamSpec): StreamSpec? {
        return when {
            spec.preset == "high" -> Preset.BALANCED.spec
            spec.preset == "balanced" -> Preset.LOW.spec
            spec.fps > 4 -> {
                val next = when {
                    spec.fps > 6 -> 6
                    else -> 4
                }
                StreamSpec(
                    "low",
                    longEdge = spec.longEdge,
                    fps = next,
                    quality = spec.quality,
                    maxBitrateKbps = spec.maxBitrateKbps,
                )
            }
            else -> null
        }
    }
}

/** One selectable value in a controller stream-settings list (`id` is stable for UI + tests). */
data class StreamOption(val id: String, val label: String, val value: Int)

/** Controller-side stream settings choices (phone + TV share these lists). */
object StreamOptions {
    /** `value` meaning "follow the selected preset". */
    const val FOLLOW_PRESET = 0

    val FPS: List<StreamOption> = listOf(
        StreamOption("fps_auto", "跟随预设", FOLLOW_PRESET),
        StreamOption("fps_30", "30 fps", 30),
        StreamOption("fps_60", "60 fps", 60),
        StreamOption("fps_120", "120 fps", 120),
        StreamOption("fps_144", "144 fps", 144),
        StreamOption("fps_165", "165 fps", 165),
    )

    val QUALITY: List<StreamOption> = listOf(
        StreamOption("quality_auto", "跟随预设", FOLLOW_PRESET),
        StreamOption("quality_45", "流畅 45", 45),
        StreamOption("quality_55", "标准 55", 55),
        StreamOption("quality_65", "高清 65", 65),
        StreamOption("quality_75", "超清 75", 75),
        StreamOption("quality_85", "原画 85", 85),
    )

    val BITRATE: List<StreamOption> = listOf(
        StreamOption("bitrate_auto", "跟随预设", FOLLOW_PRESET),
        StreamOption("bitrate_2m", "2 Mbps", 2000),
        StreamOption("bitrate_4m", "4 Mbps", 4000),
        StreamOption("bitrate_8m", "8 Mbps", 8000),
        StreamOption("bitrate_12m", "12 Mbps", 12000),
        StreamOption("bitrate_20m", "20 Mbps", 20000),
        StreamOption("bitrate_30m", "30 Mbps", 30000),
        StreamOption("bitrate_50m", "50 Mbps", 50000),
    )

    /**
     * Highest fps the UI should offer: protocol cap bounded by the relay limit
     * (`limits.max_stream_fps`) and the host capture capability (`caps.capture.max_fps`).
     */
    fun effectiveMaxFps(caps: Capabilities?, limitsMaxFps: Int = StreamSpec.FPS_MAX): Int {
        val cap = caps?.capture?.maxFps ?: 0
        val hostCap = if (cap > 0) minOf(StreamSpec.FPS_MAX, cap) else StreamSpec.FPS_MAX
        val limitCap = if (limitsMaxFps > 0) minOf(StreamSpec.FPS_MAX, limitsMaxFps) else StreamSpec.FPS_MAX
        return minOf(hostCap, limitCap)
    }

    /** Whether an fps option is selectable under [caps]; "follow preset" is always allowed. */
    fun fpsEnabled(option: StreamOption, caps: Capabilities?, limitsMaxFps: Int = StreamSpec.FPS_MAX): Boolean =
        option.value <= FOLLOW_PRESET || option.value <= effectiveMaxFps(caps, limitsMaxFps)

    /**
     * Full spec for `stream.configure`: preset base + explicit choices (0 = follow preset).
     * The resulting fps is bounded by [maxFps] (use [effectiveMaxFps]) so the controller never
     * asks a slow host (e.g. root screencap at 15 fps) for more than it can capture.
     */
    fun resolveSpec(
        preset: Preset,
        fpsValue: Int,
        qualityValue: Int,
        bitrateKbps: Int,
        maxFps: Int = StreamSpec.FPS_MAX,
    ): StreamSpec {
        val base = preset.spec
        val fpsCap = maxFps.coerceIn(StreamSpec.FPS_MIN, StreamSpec.FPS_MAX)
        val f = (if (fpsValue > 0) fpsValue else base.fps).coerceIn(StreamSpec.FPS_MIN, fpsCap)
        val q = (if (qualityValue > 0) qualityValue else base.quality).coerceIn(StreamSpec.QUALITY_MIN, StreamSpec.QUALITY_MAX)
        val b = (if (bitrateKbps > 0) bitrateKbps else base.maxBitrateKbps).coerceIn(
            StreamSpec.MAX_BITRATE_KBPS_MIN,
            StreamSpec.MAX_BITRATE_KBPS_MAX,
        )
        val name = if (f == base.fps && q == base.quality && b == base.maxBitrateKbps) preset.wire else "custom"
        return StreamSpec(name, base.longEdge, f, q, b)
    }
}
