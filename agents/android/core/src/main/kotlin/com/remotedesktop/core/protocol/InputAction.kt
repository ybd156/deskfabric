package com.remotedesktop.core.protocol

import kotlin.math.floor

/** Pointer button names (lowercase on the wire). */
enum class PointerButton(val wire: String) {
    LEFT("left"), RIGHT("right"), MIDDLE("middle");

    companion object {
        fun fromWire(w: String): PointerButton? = values().firstOrNull { it.wire == w }
    }
}

/** Key action kind. */
enum class KeyAction(val wire: String) {
    PRESS("press"), DOWN("down"), UP("up");

    companion object {
        fun fromWire(w: String): KeyAction? = values().firstOrNull { it.wire == w }
    }
}

/**
 * The eight whitelisted input actions (PROTOCOL.md §6.1), mirroring
 * `crates/rd-protocol/src/input.rs` exactly. Unknown extra fields are ignored
 * on parse; unknown `kind` / missing fields / wrong types / out-of-range
 * values are `INVALID_ACTION`.
 */
sealed class InputAction {
    data class PointerMove(val x: Double, val y: Double) : InputAction()
    data class PointerClick(val x: Double, val y: Double, val button: PointerButton = PointerButton.LEFT, val count: Int = 1) : InputAction()
    data class PointerDown(val x: Double, val y: Double, val button: PointerButton = PointerButton.LEFT) : InputAction()
    data class PointerUp(val x: Double, val y: Double, val button: PointerButton = PointerButton.LEFT) : InputAction()
    data class PointerScroll(val x: Double, val y: Double, val deltaX: Int = 0, val deltaY: Int) : InputAction()
    data class PointerDrag(val fromX: Double, val fromY: Double, val toX: Double, val toY: Double, val durationMs: Int = 300) : InputAction()
    data class Key(val code: String, val action: KeyAction = KeyAction.PRESS, val modifiers: List<String> = emptyList()) : InputAction()
    data class Text(val text: String) : InputAction()

    /** Normalized [0,1] coordinates → pixel coordinates (PROTOCOL §5.6): floor(x*w), clamped to [0,w-1]. */
    fun pixelX(x: Double, width: Int): Int = floor(x * width).toInt().coerceIn(0, width - 1)
    fun pixelY(y: Double, height: Int): Int = floor(y * height).toInt().coerceIn(0, height - 1)

    /** Serialize back to the wire form (used by tests and synthetic dispatch). */
    fun toJson(): JsonValue.Obj = when (this) {
        is PointerMove -> Json.obj("kind" to Json.str("pointer.move"), "x" to Json.num(x), "y" to Json.num(y))
        is PointerClick -> Json.obj(
            "kind" to Json.str("pointer.click"), "x" to Json.num(x), "y" to Json.num(y),
            "button" to Json.str(button.wire), "count" to Json.num(count),
        )
        is PointerDown -> Json.obj("kind" to Json.str("pointer.down"), "x" to Json.num(x), "y" to Json.num(y), "button" to Json.str(button.wire))
        is PointerUp -> Json.obj("kind" to Json.str("pointer.up"), "x" to Json.num(x), "y" to Json.num(y), "button" to Json.str(button.wire))
        is PointerScroll -> Json.obj("kind" to Json.str("pointer.scroll"), "x" to Json.num(x), "y" to Json.num(y), "delta_x" to Json.num(deltaX), "delta_y" to Json.num(deltaY))
        is PointerDrag -> Json.obj(
            "kind" to Json.str("pointer.drag"), "from_x" to Json.num(fromX), "from_y" to Json.num(fromY),
            "to_x" to Json.num(toX), "to_y" to Json.num(toY), "duration_ms" to Json.num(durationMs),
        )
        is Key -> Json.obj(
            "kind" to Json.str("key"), "code" to Json.str(code), "action" to Json.str(action.wire),
            "modifiers" to Json.arr(modifiers.map { Json.str(it) }),
        )
        is Text -> Json.obj("kind" to Json.str("text"), "text" to Json.str(text))
    }

    companion object {
        const val MAX_TEXT_SCALARS = 1024
        const val MAX_TEXT_UTF8_BYTES = 4096
        const val MAX_MODIFIERS = 4
        const val MAX_SCROLL_DELTA = 20
        const val DRAG_MIN_MS = 50
        const val DRAG_MAX_MS = 3000
        const val DRAG_DEFAULT_MS = 300

        /** Frozen key code enum (PROTOCOL §6.2), 81 entries (34 base + letters/digits/punctuation). */
        val KEY_CODES: List<String> = listOf(
            "Enter", "Escape", "Tab", "Backspace", "Delete", "Insert", "Home", "End", "PageUp", "PageDown",
            "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight",
            "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Back", "Menu",
            "Space", "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
            "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ",
            "KeyK", "KeyL", "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT",
            "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
            "Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9",
            "Minus", "Equal", "BracketLeft", "BracketRight", "Backslash", "Semicolon", "Quote",
            "Backquote", "Comma", "Period", "Slash",
        )

        /** Modifier codes allowed in `key.modifiers`. */
        val MODIFIER_CODES: List<String> = listOf(
            "ShiftLeft", "ShiftRight", "ControlLeft", "ControlRight",
            "AltLeft", "AltRight", "MetaLeft", "MetaRight",
        )

        private fun fail(message: String): Nothing = throw ActionError(ErrorCode.INVALID_ACTION, message)

        private fun requireUnit(x: Double, name: String) {
            if (!x.isFinite() || x < 0.0 || x > 1.0) fail("$name out of range [0,1]: $x")
        }

        private fun numberField(o: JsonValue.Obj, key: String): Double {
            val v = o[key] ?: fail("missing field '$key'")
            return (v as? JsonValue.Num)?.value ?: fail("field '$key' must be a number")
        }

        private fun optionalNumberField(o: JsonValue.Obj, key: String, default: Double): Double {
            if (!o.has(key) || o[key] is JsonValue.Null) return default
            val v = o[key]
            return (v as? JsonValue.Num)?.value ?: fail("field '$key' must be a number")
        }

        private fun intField(o: JsonValue.Obj, key: String): Long {
            val v = o[key] ?: fail("missing field '$key'")
            val n = v as? JsonValue.Num ?: fail("field '$key' must be an integer")
            return try {
                n.asLongExact()
            } catch (e: JsonException) {
                fail("field '$key' must be an integer")
            }
        }

        private fun optionalIntField(o: JsonValue.Obj, key: String, default: Long): Long {
            if (!o.has(key) || o[key] is JsonValue.Null) return default
            return intField(o, key)
        }

        private fun stringField(o: JsonValue.Obj, key: String): String {
            val v = o[key] ?: fail("missing field '$key'")
            return (v as? JsonValue.Str)?.value ?: fail("field '$key' must be a string")
        }

        private fun optionalStringField(o: JsonValue.Obj, key: String, default: String): String {
            if (!o.has(key) || o[key] is JsonValue.Null) return default
            return stringField(o, key)
        }

        /** Validate a `input.payload.action` JSON value (must be an object). */
        fun parse(value: JsonValue?): InputAction {
            val o = value as? JsonValue.Obj ?: fail("input.payload.action must be an object")
            val kind = stringField(o, "kind")
            val action: InputAction = when (kind) {
                "pointer.move" -> PointerMove(numberField(o, "x"), numberField(o, "y"))
                "pointer.click" -> PointerClick(
                    x = numberField(o, "x"),
                    y = numberField(o, "y"),
                    button = PointerButton.fromWire(optionalStringField(o, "button", "left")) ?: fail("unknown button: ${optionalStringField(o, "button", "left")}"),
                    count = optionalIntField(o, "count", 1).let {
                        if (it < 0 || it > 255) fail("count must be 1 or 2, got $it")
                        it.toInt()
                    },
                )
                "pointer.down" -> PointerDown(
                    numberField(o, "x"), numberField(o, "y"),
                    PointerButton.fromWire(optionalStringField(o, "button", "left")) ?: fail("unknown button"),
                )
                "pointer.up" -> PointerUp(
                    numberField(o, "x"), numberField(o, "y"),
                    PointerButton.fromWire(optionalStringField(o, "button", "left")) ?: fail("unknown button"),
                )
                "pointer.scroll" -> {
                    val dx = optionalIntField(o, "delta_x", 0)
                    val dy = intField(o, "delta_y")
                    if (dx < -20 || dx > 20 || dy < -20 || dy > 20) fail("delta_x/delta_y out of range [-20,20]")
                    PointerScroll(numberField(o, "x"), numberField(o, "y"), dx.toInt(), dy.toInt())
                }
                "pointer.drag" -> {
                    val duration = optionalIntField(o, "duration_ms", DRAG_DEFAULT_MS.toLong())
                    if (duration < 50 || duration > 3000) fail("duration_ms out of range [50,3000]: $duration")
                    PointerDrag(
                        numberField(o, "from_x"), numberField(o, "from_y"),
                        numberField(o, "to_x"), numberField(o, "to_y"),
                        duration.toInt(),
                    )
                }
                "key" -> {
                    val code = stringField(o, "code")
                    val keyAction = KeyAction.fromWire(optionalStringField(o, "action", "press")) ?: fail("unknown key action")
                    val mods: List<String> = if (!o.has("modifiers") || o["modifiers"] is JsonValue.Null) {
                        emptyList()
                    } else {
                        val arr = o["modifiers"] as? JsonValue.Arr ?: fail("field 'modifiers' must be an array of strings")
                        arr.items.map { (it as? JsonValue.Str)?.value ?: fail("field 'modifiers' must be an array of strings") }
                    }
                    Key(code, keyAction, mods)
                }
                "text" -> Text(stringField(o, "text"))
                else -> fail("unknown input action kind: $kind")
            }
            validate(action)
            return action
        }

        /** Range / enum-membership validation that structural parsing cannot express. */
        fun validate(action: InputAction) {
            when (action) {
                is PointerMove -> {
                    requireUnit(action.x, "x"); requireUnit(action.y, "y")
                }
                is PointerClick -> {
                    requireUnit(action.x, "x"); requireUnit(action.y, "y")
                    if (action.count !in 1..2) fail("count must be 1 or 2, got ${action.count}")
                }
                is PointerDown -> {
                    requireUnit(action.x, "x"); requireUnit(action.y, "y")
                }
                is PointerUp -> {
                    requireUnit(action.x, "x"); requireUnit(action.y, "y")
                }
                is PointerScroll -> {
                    requireUnit(action.x, "x"); requireUnit(action.y, "y")
                    if (action.deltaX !in -20..20 || action.deltaY !in -20..20) fail("delta_x/delta_y out of range [-20,20]")
                    if (action.deltaX == 0 && action.deltaY == 0) fail("delta_x and delta_y are both zero")
                }
                is PointerDrag -> {
                    requireUnit(action.fromX, "from_x"); requireUnit(action.fromY, "from_y")
                    requireUnit(action.toX, "to_x"); requireUnit(action.toY, "to_y")
                    if (action.durationMs !in 50..3000) fail("duration_ms out of range [50,3000]: ${action.durationMs}")
                }
                is Key -> {
                    if (action.code !in KEY_CODES) fail("unknown key code: ${action.code}")
                    if (action.modifiers.size > MAX_MODIFIERS) fail("too many modifiers (max $MAX_MODIFIERS)")
                    val seen = HashSet<String>()
                    for (m in action.modifiers) {
                        if (m !in MODIFIER_CODES) fail("unknown modifier: $m")
                        if (!seen.add(m)) fail("duplicate modifier: $m")
                    }
                }
                is Text -> validateText(action.text)
            }
        }

        fun validateText(text: String) {
            val scalars = text.codePointCount(0, text.length)
            if (scalars == 0 || scalars > MAX_TEXT_SCALARS) fail("text length must be 1..1024 scalars, got $scalars")
            val utf8 = text.toByteArray(Charsets.UTF_8).size
            if (utf8 > MAX_TEXT_UTF8_BYTES) fail("text UTF-8 length must be <= 4096 bytes, got $utf8")
            var i = 0
            while (i < text.length) {
                val cp = text.codePointAt(i)
                val c = Character.toChars(cp)[0]
                val allowed = c == '\n' || c == '\t' || !Character.isISOControl(c)
                if (!allowed) fail("text contains forbidden control character U+%04X".format(cp))
                i += Character.charCount(cp)
            }
        }
    }
}
