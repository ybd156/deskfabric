package com.remotedesktop.core.protocol

/** Stream preset (`low` / `balanced` / `high`), PROTOCOL §9. */
enum class Preset(val wire: String) {
    LOW("low"), BALANCED("balanced"), HIGH("high");

    val spec: StreamSpec
        get() = when (this) {
            LOW -> StreamSpec("low", longEdge = 640, fps = 8, quality = 55)
            BALANCED -> StreamSpec("balanced", longEdge = 960, fps = 12, quality = 65)
            HIGH -> StreamSpec("high", longEdge = 1280, fps = 15, quality = 72)
        }

    companion object {
        fun fromWire(w: String?): Preset? = values().firstOrNull { it.wire == w }
    }
}

/**
 * Concrete stream parameters. `preset` is `low` / `balanced` / `high`, or
 * `custom` once any explicit override differs from the preset.
 */
data class StreamSpec(
    val preset: String,
    val longEdge: Int,
    val fps: Int,
    val quality: Int,
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "preset" to Json.str(preset),
        "fps" to Json.num(fps),
        "long_edge" to Json.num(longEdge),
        "quality" to Json.num(quality),
    )

    companion object {
        const val FPS_MIN = 1
        const val FPS_MAX = 20
        const val LONG_EDGE_MIN = 320
        const val LONG_EDGE_MAX = 1920
        const val QUALITY_MIN = 40
        const val QUALITY_MAX = 85

        fun clamp(fps: Long, longEdge: Long, quality: Long): Triple<Int, Int, Int> {
            val f = fps.coerceIn(FPS_MIN.toLong(), FPS_MAX.toLong()).toInt()
            val le = longEdge.coerceIn(LONG_EDGE_MIN.toLong(), LONG_EDGE_MAX.toLong()).toInt()
            val q = quality.coerceIn(QUALITY_MIN.toLong(), QUALITY_MAX.toLong()).toInt()
            return Triple(f, le, q)
        }

        /**
         * Resolve a `stream.configure` payload: optional preset first, then
         * explicit overrides, then clamp to hard limits. Preset alone always
         * yields that preset.
         */
        fun applyConfigure(preset: Preset?, fps: Long?, longEdge: Long?, quality: Long?): StreamSpec {
            val base = (preset ?: Preset.BALANCED).spec
            val (f, le, q) = clamp(
                fps ?: base.fps.toLong(),
                longEdge ?: base.longEdge.toLong(),
                quality ?: base.quality.toLong(),
            )
            val presetName = if (preset != null && preset.spec.fps == f && preset.spec.longEdge == le && preset.spec.quality == q) {
                preset.wire
            } else {
                "custom"
            }
            return StreamSpec(presetName, le, f, q)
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
            return applyConfigure(preset, intOrNull("fps"), intOrNull("long_edge"), intOrNull("quality"))
        }
    }
}

/** `stream.state` payload (PROTOCOL §9). */
data class StreamState(
    val spec: StreamSpec,
    val actualFps: Double = 0.0,
    val frameSeq: Long = 0,
    val dropped: Long = 0,
    val adaptive: String = "none",
) {
    fun toJson(): JsonValue.Obj = Json.obj(
        "preset" to Json.str(spec.preset),
        "fps" to Json.num(spec.fps),
        "long_edge" to Json.num(spec.longEdge),
        "quality" to Json.num(spec.quality),
        "actual_fps" to Json.num(Math.round(actualFps * 10.0) / 10.0),
        "frame_seq" to Json.num(frameSeq),
        "dropped" to Json.num(dropped),
        "adaptive" to Json.str(adaptive),
    )
}

/**
 * Adaptive step-down rules (PROTOCOL §9):
 * - last 3 s actual_fps < 0.6 × target fps → step down one preset (high→balanced→low)
 * - at `low`, step fps 8→6→4 (never below 4)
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
                StreamSpec("low", longEdge = spec.longEdge, fps = next, quality = spec.quality)
            }
            else -> null
        }
    }
}
