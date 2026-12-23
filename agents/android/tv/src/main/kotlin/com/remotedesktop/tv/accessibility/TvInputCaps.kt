package com.remotedesktop.tv.accessibility

import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.KeyInjection
import com.remotedesktop.core.protocol.TextInjection

/**
 * TV non-root capability table (ARCHITECTURE §5.4, docs/spikes/tv.md §7.2).
 *
 * Android TV has no touch input, so the TV table never advertises pointer actions — even when
 * the accessibility service is enabled. Keys depend on the API level:
 *  - API 31+ (Android 12, where `GLOBAL_ACTION_DPAD_*` was added for TV accessibility):
 *      DpadUp, DpadDown, DpadLeft, DpadRight, DpadCenter, Enter, Back, Home
 *  - API 28–30: only DpadCenter, Enter, Back, Home (D-pad directions are NOT declared; the
 *      focused-node ENTER heuristic is the only activation path).
 *  - accessibility disabled: [InputCapabilities.NONE] → session is watch-only.
 *
 * Pure Kotlin on purpose: unit tests pin the table and the BackendManager wiring on the JVM.
 */
object TvInputCaps {
    /** API ≥ 31 key set (8 keys, frozen by ARCH §5.4 1a). */
    val KEYS_API31: List<String> = listOf(
        "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Enter", "Back", "Home",
    )

    /** API 28–30 key set (ARCH §5.4 1b: no Dpad* directions). */
    val KEYS_LEGACY: List<String> = listOf("DpadCenter", "Enter", "Back", "Home")

    fun keys(apiLevel: Int): List<String> = if (apiLevel >= 31) KEYS_API31 else KEYS_LEGACY

    fun input(apiLevel: Int, a11yEnabled: Boolean): InputCapabilities {
        if (!a11yEnabled) return InputCapabilities.NONE
        return InputCapabilities(
            pointer = emptyList(),
            keys = keys(apiLevel),
            keyInjection = KeyInjection.ACCESSIBILITY_NODES,
            text = TextInjection.ACCESSIBILITY,
        )
    }
}
