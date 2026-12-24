package com.remotedesktop.core.root

import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.PointerButton

/**
 * Frozen Android root whitelist (ARCHITECTURE §5.2, PROTOCOL §6).
 *
 * Kotlin implementation of the t3 root-whitelist contract (the historical
 * Python reference model was removed per the no-Python policy).
 * Every command that goes through `su` is built here from an explicit
 * argument list; no general shell, no string concatenation from user input.
 * Every token placed inside the `su -c` string must match [SAFE_TOKEN_RE].
 *
 * Whitelisted binaries: `id`, `screencap -p`, `input tap|swipe|roll|keyevent|text`,
 * `wm size`. Nothing else.
 */
class WhitelistException(
    val code: String,
    message: String,
    val protocol: ErrorCode = ErrorCode.INVALID_ACTION,
) : Exception("$code: $message") {
    fun toActionError(): ActionError = ActionError(protocol, message ?: code)
}

/** Launch shapes for the su binary (device compatibility variants). */
enum class SuFlavor { SU_C, SU_0_SH_C, SU_0_ARGV }

/** Validated, shell-safe root command. */
data class CommandPlan(
    val action: String,
    /** argv of the whitelisted binary itself (without su). */
    val argv: List<String>,
    /** What ProcessBuilder actually launches (default frozen flavor: `su -c <string>`). */
    val suArgv: List<String>,
    /** The single `-c` argument. */
    val suString: String,
)

object RootWhitelist {
    const val PROBE_TIMEOUT_MS = 5_000L
    const val COMMAND_TIMEOUT_MS = 3_000L
    const val ROOT_FAILURE_THRESHOLD = 3

    val SAFE_TOKEN_RE = Regex("^[A-Za-z0-9_.%-]+$")
    val INT_RE = Regex("^(0|[1-9][0-9]*)$")

    const val SWIPE_MS_MIN = 50
    const val SWIPE_MS_MAX = 3000
    const val SWIPE_MS_DEFAULT = 300
    const val ROLL_MIN = -20
    const val ROLL_MAX = 20
    const val TEXT_MAX_CHARS = 1024
    const val TEXT_MAX_BYTES = 4096
    const val SCREEN_MIN = 1
    const val SCREEN_MAX = 7680

    /** PROTOCOL §6.2 code → (Android KEYCODE_* name, numeric keycode). 81 entries. */
    val KEYCODE_MAP: Map<String, Pair<String, Int>> = linkedMapOf(
        "Enter" to ("KEYCODE_ENTER" to 66),
        "Escape" to ("KEYCODE_ESCAPE" to 111),
        "Tab" to ("KEYCODE_TAB" to 61),
        "Backspace" to ("KEYCODE_DEL" to 67),
        "Delete" to ("KEYCODE_FORWARD_DEL" to 112),
        "Insert" to ("KEYCODE_INSERT" to 124),
        "Home" to ("KEYCODE_HOME" to 3),
        "End" to ("KEYCODE_MOVE_END" to 123),
        "PageUp" to ("KEYCODE_PAGE_UP" to 92),
        "PageDown" to ("KEYCODE_PAGE_DOWN" to 93),
        "ArrowUp" to ("KEYCODE_DPAD_UP" to 19),
        "ArrowDown" to ("KEYCODE_DPAD_DOWN" to 20),
        "ArrowLeft" to ("KEYCODE_DPAD_LEFT" to 21),
        "ArrowRight" to ("KEYCODE_DPAD_RIGHT" to 22),
        "DpadUp" to ("KEYCODE_DPAD_UP" to 19),
        "DpadDown" to ("KEYCODE_DPAD_DOWN" to 20),
        "DpadLeft" to ("KEYCODE_DPAD_LEFT" to 21),
        "DpadRight" to ("KEYCODE_DPAD_RIGHT" to 22),
        "DpadCenter" to ("KEYCODE_DPAD_CENTER" to 23),
        "Back" to ("KEYCODE_BACK" to 4),
        "Menu" to ("KEYCODE_MENU" to 82),
        "Space" to ("KEYCODE_SPACE" to 62),
        "F1" to ("KEYCODE_F1" to 131),
        "F2" to ("KEYCODE_F2" to 132),
        "F3" to ("KEYCODE_F3" to 133),
        "F4" to ("KEYCODE_F4" to 134),
        "F5" to ("KEYCODE_F5" to 135),
        "F6" to ("KEYCODE_F6" to 136),
        "F7" to ("KEYCODE_F7" to 137),
        "F8" to ("KEYCODE_F8" to 138),
        "F9" to ("KEYCODE_F9" to 139),
        "F10" to ("KEYCODE_F10" to 140),
        "F11" to ("KEYCODE_F11" to 141),
        "F12" to ("KEYCODE_F12" to 142),
        "KeyA" to ("KEYCODE_A" to 29),
        "KeyB" to ("KEYCODE_B" to 30),
        "KeyC" to ("KEYCODE_C" to 31),
        "KeyD" to ("KEYCODE_D" to 32),
        "KeyE" to ("KEYCODE_E" to 33),
        "KeyF" to ("KEYCODE_F" to 34),
        "KeyG" to ("KEYCODE_G" to 35),
        "KeyH" to ("KEYCODE_H" to 36),
        "KeyI" to ("KEYCODE_I" to 37),
        "KeyJ" to ("KEYCODE_J" to 38),
        "KeyK" to ("KEYCODE_K" to 39),
        "KeyL" to ("KEYCODE_L" to 40),
        "KeyM" to ("KEYCODE_M" to 41),
        "KeyN" to ("KEYCODE_N" to 42),
        "KeyO" to ("KEYCODE_O" to 43),
        "KeyP" to ("KEYCODE_P" to 44),
        "KeyQ" to ("KEYCODE_Q" to 45),
        "KeyR" to ("KEYCODE_R" to 46),
        "KeyS" to ("KEYCODE_S" to 47),
        "KeyT" to ("KEYCODE_T" to 48),
        "KeyU" to ("KEYCODE_U" to 49),
        "KeyV" to ("KEYCODE_V" to 50),
        "KeyW" to ("KEYCODE_W" to 51),
        "KeyX" to ("KEYCODE_X" to 52),
        "KeyY" to ("KEYCODE_Y" to 53),
        "KeyZ" to ("KEYCODE_Z" to 54),
        "Digit0" to ("KEYCODE_0" to 7),
        "Digit1" to ("KEYCODE_1" to 8),
        "Digit2" to ("KEYCODE_2" to 9),
        "Digit3" to ("KEYCODE_3" to 10),
        "Digit4" to ("KEYCODE_4" to 11),
        "Digit5" to ("KEYCODE_5" to 12),
        "Digit6" to ("KEYCODE_6" to 13),
        "Digit7" to ("KEYCODE_7" to 14),
        "Digit8" to ("KEYCODE_8" to 15),
        "Digit9" to ("KEYCODE_9" to 16),
        "Minus" to ("KEYCODE_MINUS" to 69),
        "Equal" to ("KEYCODE_EQUALS" to 70),
        "BracketLeft" to ("KEYCODE_LEFT_BRACKET" to 71),
        "BracketRight" to ("KEYCODE_RIGHT_BRACKET" to 72),
        "Backslash" to ("KEYCODE_BACKSLASH" to 73),
        "Semicolon" to ("KEYCODE_SEMICOLON" to 74),
        "Quote" to ("KEYCODE_APOSTROPHE" to 75),
        "Backquote" to ("KEYCODE_GRAVE" to 68),
        "Comma" to ("KEYCODE_COMMA" to 55),
        "Period" to ("KEYCODE_PERIOD" to 56),
        "Slash" to ("KEYCODE_SLASH" to 76),
    )

    val SUPPORTED_PROTOCOL_KEYS: Set<String> = KEYCODE_MAP.keys

    /** Protocol-valid modifiers that `input keyevent` cannot express. */
    val MODIFIER_CODES: Set<String> = setOf(
        "ShiftLeft", "ShiftRight", "ControlLeft", "ControlRight",
        "AltLeft", "AltRight", "MetaLeft", "MetaRight",
    )

    private fun err(code: String, message: String, protocol: ErrorCode = ErrorCode.INVALID_ACTION): Nothing =
        throw WhitelistException(code, message, protocol)

    private fun intArg(value: Any?, name: String): Int {
        if (value is Boolean || value !is Int) err("E_ARG_TYPE", "$name must be an integer")
        return value
    }

    private fun bounded(value: Any?, name: String, lo: Int, hi: Int): Int {
        val iv = intArg(value, name)
        if (iv < lo || iv > hi) err("E_ARG_RANGE", "$name=$iv outside [$lo,$hi]")
        return iv
    }

    private fun coord(value: Any?, name: String, limit: Int): Int = bounded(value, name, 0, limit - 1)

    private fun screen(w: Any?, h: Any?): Pair<Int, Int> {
        val sw = bounded(w, "screen_w", SCREEN_MIN, SCREEN_MAX)
        val sh = bounded(h, "screen_h", SCREEN_MIN, SCREEN_MAX)
        return sw to sh
    }

    // ----- whitelisted commands (frozen table ARCH §5.2) -----

    fun planId(): CommandPlan = seal("id", listOf("id"), SuFlavor.SU_C)

    fun planWmSize(): CommandPlan = seal("wm_size", listOf("wm", "size"), SuFlavor.SU_C)

    /** `screencap -p` only: PNG on stdout. No -d, no file path. */
    fun planScreencap(): CommandPlan = seal("screencap", listOf("screencap", "-p"), SuFlavor.SU_C)

    fun planTap(x: Any?, y: Any?, screenW: Any?, screenH: Any?): CommandPlan {
        val (w, h) = screen(screenW, screenH)
        val px = coord(x, "x", w)
        val py = coord(y, "y", h)
        return seal("tap", listOf("input", "tap", px.toString(), py.toString()), SuFlavor.SU_C)
    }

    fun planSwipe(
        x1: Any?, y1: Any?, x2: Any?, y2: Any?,
        durationMs: Any? = SWIPE_MS_DEFAULT,
        screenW: Any?, screenH: Any?,
    ): CommandPlan {
        val (w, h) = screen(screenW, screenH)
        val a = coord(x1, "x1", w)
        val b = coord(y1, "y1", h)
        val c = coord(x2, "x2", w)
        val d = coord(y2, "y2", h)
        val ms = bounded(durationMs, "duration_ms", SWIPE_MS_MIN, SWIPE_MS_MAX)
        return seal("swipe", listOf("input", "swipe", a.toString(), b.toString(), c.toString(), d.toString(), ms.toString()), SuFlavor.SU_C)
    }

    /** `input roll dx dy`; protocol scroll deltas are already integers in [-20,20]. */
    fun planRoll(dx: Any?, dy: Any?): CommandPlan {
        val ix = bounded(dx, "dx", ROLL_MIN, ROLL_MAX)
        val iy = bounded(dy, "dy", ROLL_MIN, ROLL_MAX)
        if (ix == 0 && iy == 0) err("E_ARG_RANGE", "dx and dy must not both be 0")
        return seal("roll", listOf("input", "roll", ix.toString(), iy.toString()), SuFlavor.SU_C)
    }

    /** `input keyevent <KEYCODE_*>` from PROTOCOL §6.2 only (no raw numbers). */
    fun planKeyevent(code: Any?, keyAction: Any? = "press", modifiers: Any? = emptyList<String>()): CommandPlan {
        if (code !is String || !KEYCODE_MAP.containsKey(code)) {
            err("E_KEY_UNSUPPORTED", "key code $code is not mapped", ErrorCode.UNSUPPORTED_ACTION)
        }
        if (keyAction != "press" && keyAction != "down" && keyAction != "up") {
            err("E_ARG_TYPE", "key action must be press|down|up")
        }
        if (keyAction != "press") {
            err("E_KEY_ACTION_UNSUPPORTED", "root input can only inject press", ErrorCode.UNSUPPORTED_ACTION)
        }
        val mods: List<*> = when (modifiers) {
            null -> emptyList<String>()
            is List<*> -> {
                if (modifiers.size > 4) err("E_ARG_TYPE", "modifiers must be a list of <= 4 codes")
                modifiers
            }
            else -> err("E_ARG_TYPE", "modifiers must be a list of <= 4 codes")
        }
        if (mods.isNotEmpty()) {
            for (m in mods) {
                if (m !is String || m !in MODIFIER_CODES) err("E_ARG_TYPE", "unknown modifier $m")
            }
            err("E_MODIFIERS_UNSUPPORTED", "root input keyevent cannot chord modifiers", ErrorCode.UNSUPPORTED_ACTION)
        }
        val name = KEYCODE_MAP.getValue(code as String).first
        return seal("keyevent", listOf("input", "keyevent", name), SuFlavor.SU_C)
    }

    /**
     * Validate protocol `text` for the root backend and return the argv token.
     * Only ASCII 0x20..0x7E, no newline/tab; after replacing space with `%s`
     * the token must satisfy [SAFE_TOKEN_RE]; literal `%s` is rejected as
     * ambiguous. Everything else → UNSUPPORTED_ACTION.
     */
    fun encodeRootText(text: Any?): String {
        if (text !is String) err("E_ARG_TYPE", "text must be a string")
        if (text.length < 1 || text.length > TEXT_MAX_CHARS) err("E_ARG_RANGE", "text length outside [1,1024]")
        if (text.toByteArray(Charsets.UTF_8).size > TEXT_MAX_BYTES) err("E_ARG_RANGE", "text exceeds 4096 UTF-8 bytes")
        for (ch in text) {
            val o = ch.code
            if (o < 0x20 || o > 0x7E) {
                err("E_TEXT_NON_ASCII", "root input text supports ASCII 0x20..0x7E only", ErrorCode.UNSUPPORTED_ACTION)
            }
        }
        val token = text.replace(" ", "%s")
        if (!SAFE_TOKEN_RE.matches(token)) {
            err("E_TOKEN_UNSAFE", "text contains characters outside [A-Za-z0-9_.%-]", ErrorCode.UNSUPPORTED_ACTION)
        }
        if (text.contains("%s")) {
            err("E_TEXT_AMBIGUOUS", "literal %s cannot be represented by input text", ErrorCode.UNSUPPORTED_ACTION)
        }
        return token
    }

    fun planText(text: Any?): CommandPlan {
        val token = encodeRootText(text)
        return seal("text", listOf("input", "text", token), SuFlavor.SU_C)
    }

    // ----- protocol-level planner -----

    private val ALLOWED_FIELDS: Map<String, Set<String>> = mapOf(
        "tap" to setOf("action", "x", "y"),
        "swipe" to setOf("action", "x1", "y1", "x2", "y2", "duration_ms"),
        "roll" to setOf("action", "dx", "dy"),
        "keyevent" to setOf("action", "code", "key_action", "modifiers"),
        "text" to setOf("action", "text"),
        "screencap" to setOf("action"),
        "wm_size" to setOf("action"),
        "id" to setOf("action"),
    )

    /** Translate one validated protocol action into a whitelisted root command. */
    fun buildRootCommand(
        request: Map<String, Any?>,
        screenW: Any?,
        screenH: Any?,
        flavor: SuFlavor = SuFlavor.SU_C,
    ): CommandPlan {
        val action = request["action"]
        if (action !is String) err("E_ACTION_UNKNOWN", "action $action is not whitelisted")
        val allowed = ALLOWED_FIELDS[action]
            ?: err("E_ACTION_UNKNOWN", "action $action is not whitelisted")
        val extra = request.keys.filter { it !in allowed }.sorted()
        if (extra.isNotEmpty()) {
            err("E_ACTION_DISALLOWED", "unexpected field(s) for $action: $extra")
        }
        val plan = when (action) {
            "tap" -> planTap(request["x"], request["y"], screenW, screenH)
            "swipe" -> planSwipe(
                request["x1"], request["y1"], request["x2"], request["y2"],
                request["duration_ms"] ?: SWIPE_MS_DEFAULT, screenW, screenH,
            )
            "roll" -> planRoll(request["dx"], request["dy"])
            "keyevent" -> planKeyevent(
                request["code"],
                keyAction = request["key_action"] ?: "press",
                modifiers = request["modifiers"] ?: emptyList<String>(),
            )
            "text" -> planText(request["text"])
            "screencap" -> planScreencap()
            "wm_size" -> planWmSize()
            "id" -> planId()
            else -> err("E_ACTION_UNKNOWN", "action $action is not whitelisted")
        }
        return reflavor(plan, flavor)
    }

    /**
     * Map a validated protocol [InputAction] (normalized coordinates) onto
     * root whitelist commands. Returns one plan per `input` invocation (a
     * double click is two taps). Throws [WhitelistException] with
     * UNSUPPORTED_ACTION for actions the root backend cannot express.
     */
    fun planForInput(
        action: InputAction,
        screenW: Int,
        screenH: Int,
        flavor: SuFlavor = SuFlavor.SU_C,
    ): List<CommandPlan> {
        fun pxX(x: Double) = action.pixelX(x, screenW)
        fun pxY(y: Double) = action.pixelY(y, screenH)
        return when (action) {
            is InputAction.PointerClick -> {
                if (action.button != PointerButton.LEFT) {
                    err("E_BUTTON_UNSUPPORTED", "root backend supports left button only", ErrorCode.UNSUPPORTED_ACTION)
                }
                val plan = planTap(pxX(action.x), pxY(action.y), screenW, screenH)
                if (action.count == 2) listOf(reflavor(plan, flavor), reflavor(plan, flavor)) else listOf(reflavor(plan, flavor))
            }
            is InputAction.PointerDrag -> listOf(
                reflavor(
                    planSwipe(pxX(action.fromX), pxY(action.fromY), pxX(action.toX), pxY(action.toY), action.durationMs, screenW, screenH),
                    flavor,
                )
            )
            is InputAction.PointerScroll -> listOf(reflavor(planRoll(action.deltaX, action.deltaY), flavor))
            is InputAction.Key -> listOf(
                reflavor(planKeyevent(action.code, action.action.wire, action.modifiers), flavor)
            )
            is InputAction.Text -> listOf(reflavor(planText(action.text), flavor))
            is InputAction.PointerMove, is InputAction.PointerDown, is InputAction.PointerUp ->
                err("E_ACTION_DISALLOWED", "${action::class.simpleName} is not supported by the root backend", ErrorCode.UNSUPPORTED_ACTION)
        }
    }

    // ----- su plumbing and parsing -----

    private fun seal(action: String, argv: List<String>, flavor: SuFlavor): CommandPlan {
        for (tok in argv) {
            if (!SAFE_TOKEN_RE.matches(tok)) err("E_TOKEN_UNSAFE", "unsafe token '$tok'")
        }
        return withFlavor(CommandPlan(action, argv, emptyList(), ""), flavor)
    }

    private fun withFlavor(plan: CommandPlan, flavor: SuFlavor): CommandPlan {
        val suString = plan.argv.joinToString(" ")
        val suArgv: List<String> = when (flavor) {
            SuFlavor.SU_C -> listOf("su", "-c", suString)
            SuFlavor.SU_0_SH_C -> listOf("su", "0", "sh", "-c", suString)
            SuFlavor.SU_0_ARGV -> listOf("su", "0") + plan.argv
        }
        return CommandPlan(plan.action, plan.argv, suArgv, suString)
    }

    private fun reflavor(plan: CommandPlan, flavor: SuFlavor): CommandPlan = withFlavor(plan, flavor)

    /** True when `su -c id` output proves uid 0 (e.g. `uid=0(root) ...`). */
    fun parseSuIdOutput(stdout: String?): Boolean = Regex("\\buid=0\\b").containsMatchIn(stdout ?: "")

    /** Parse `Physical size: WxH` from `wm size`; null when absent or out of range. */
    fun parseWmSize(stdout: String?): Pair<Int, Int>? {
        val m = Regex("Physical size:\\s*(\\d+)x(\\d+)").find(stdout ?: "") ?: return null
        val w = m.groupValues[1].toIntOrNull() ?: return null
        val h = m.groupValues[2].toIntOrNull() ?: return null
        if (w !in SCREEN_MIN..SCREEN_MAX || h !in SCREEN_MIN..SCREEN_MAX) return null
        return w to h
    }

    /** Fallback reason when root detection fails (frozen enum values). */
    fun classifyProbeFailure(suBinaryPresent: Boolean): FallbackReason =
        if (suBinaryPresent) FallbackReason.ROOT_NOT_GRANTED else FallbackReason.ROOT_UNSUPPORTED
}
