package com.remotedesktop.tv.accessibility

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityNodeInfo
import com.remotedesktop.core.nonroot.AccessibilityBridge
import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.KeyAction

/**
 * Android TV accessibility input service (docs/spikes/tv.md §6.1).
 *
 * Unlike the shared core's [com.remotedesktop.core.nonroot.RdAccessibilityService] this service:
 *  - is declared `exported=true` in the TV app manifest (the system must be able to bind it);
 *  - advertises the TV-only capability table from [TvInputCaps] (pointer = [], D-pad keys only
 *    where the platform can actually inject them);
 *  - never advertises or performs pointer gestures (TV has no touch input).
 *
 * Supported actions (non-root, D-pad/keyboard focus only):
 *  - `key` press: Back → GLOBAL_ACTION_BACK, Home → GLOBAL_ACTION_HOME;
 *    DpadUp/Down/Left/Right and DpadCenter/Enter → GLOBAL_ACTION_DPAD_* on API 31+;
 *    on API 28–30 Enter/DpadCenter fall back to clicking the focused node (or its clickable
 *    ancestor) via ACTION_CLICK — the only activation path on those releases;
 *  - `text` → ACTION_SET_TEXT on the focused editable node (bounded BFS fallback).
 * Not supported: pointer actions, key chords, key down/up, and any key not in [TvInputCaps.keys]
 * for the current API level. A global action that returns false surfaces UNSUPPORTED_ACTION /
 * ACTION_FAILED to the controller — it is never silently re-routed to the node heuristic.
 */
class TvAccessibilityService : AccessibilityService() {

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // No event stream is needed for input injection; focus events keep rootInActiveWindow fresh.
    }

    override fun onInterrupt() {
        // Nothing to interrupt.
    }

    override fun onUnbind(intent: Intent?): Boolean {
        if (instance === this) instance = null
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    /** Entry point used by the [bridge]. Throws [ActionError]. */
    fun performAction(action: InputAction) {
        when (action) {
            is InputAction.Key -> key(action)
            is InputAction.Text -> text(action.text)
            else -> throw ActionError(
                ErrorCode.UNSUPPORTED_ACTION,
                "${action::class.simpleName} is not supported: TV non-root input injects D-pad/keys/text only",
            )
        }
    }

    // ----- keys -----

    private fun key(action: InputAction.Key) {
        if (action.action != KeyAction.PRESS) {
            throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "non-root backend only injects key action 'press'")
        }
        if (action.modifiers.isNotEmpty()) {
            throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "non-root backend cannot chord modifiers")
        }
        val code = action.code
        val api = Build.VERSION.SDK_INT
        if (code !in TvInputCaps.keys(api)) {
            throw ActionError(
                ErrorCode.UNSUPPORTED_ACTION,
                "key '$code' is not declared by the TV non-root capability table at API $api",
            )
        }
        when (code) {
            "Back" -> global(GLOBAL_ACTION_BACK, code)
            "Home" -> global(GLOBAL_ACTION_HOME, code)
            "DpadUp" -> dpadGlobal(12, code) // GLOBAL_ACTION_DPAD_UP (API 31)
            "DpadDown" -> dpadGlobal(13, code) // GLOBAL_ACTION_DPAD_DOWN (API 31)
            "DpadLeft" -> dpadGlobal(14, code) // GLOBAL_ACTION_DPAD_LEFT (API 31)
            "DpadRight" -> dpadGlobal(15, code) // GLOBAL_ACTION_DPAD_RIGHT (API 31)
            "DpadCenter", "Enter" ->
                if (api >= Build.VERSION_CODES.S) {
                    global(16, code) // GLOBAL_ACTION_DPAD_CENTER (API 31)
                } else {
                    clickFocusedNode(code)
                }
            else -> throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "key '$code' is not injectable without root")
        }
    }

    private fun dpadGlobal(globalAction: Int, code: String) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            throw ActionError(ErrorCode.UNSUPPORTED_ACTION, "key '$code' requires Android 12 (API 31) without root")
        }
        global(globalAction, code)
    }

    private fun global(globalAction: Int, code: String) {
        if (!performGlobalAction(globalAction)) {
            // No silent fallback to the node heuristic: the controller sees the failure.
            throw ActionError(ErrorCode.ACTION_FAILED, "global action for '$code' was rejected")
        }
    }

    /** API 28–30 fallback for Enter/DpadCenter: click the focused node or its clickable ancestor. */
    private fun clickFocusedNode(code: String) {
        val root = rootInActiveWindow
            ?: throw ActionError(ErrorCode.ACTION_FAILED, "no active window for '$code'")
        val focused = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
            ?: root.findFocus(AccessibilityNodeInfo.FOCUS_ACCESSIBILITY)
            ?: throw ActionError(ErrorCode.ACTION_FAILED, "no focused node for '$code'")
        var target: AccessibilityNodeInfo? = focused
        var depth = 0
        while (target != null && !target.isClickable && depth < 6) {
            target = target.parent
            depth++
        }
        if (target == null || !target.performAction(AccessibilityNodeInfo.ACTION_CLICK)) {
            throw ActionError(ErrorCode.ACTION_FAILED, "focused-node click failed for '$code'")
        }
    }

    // ----- text -----

    private fun text(value: String) {
        val root = rootInActiveWindow
            ?: throw ActionError(ErrorCode.ACTION_FAILED, "no active window for text input")
        var target: AccessibilityNodeInfo? = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        if (target == null || !target.isEditable) {
            target = findEditable(root)
        }
        val node = target ?: throw ActionError(ErrorCode.ACTION_FAILED, "no focused editable field")
        val args = Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, value)
        }
        if (!node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)) {
            throw ActionError(ErrorCode.ACTION_FAILED, "ACTION_SET_TEXT failed")
        }
    }

    /** Bounded BFS for the first editable node (fallback when nothing has input focus). */
    private fun findEditable(root: AccessibilityNodeInfo): AccessibilityNodeInfo? {
        val queue = ArrayDeque<AccessibilityNodeInfo>()
        queue.add(root)
        var visited = 0
        while (queue.isNotEmpty() && visited < 400) {
            val node = queue.removeFirst()
            visited++
            if (node.isEditable) return node
            val count = node.childCount
            for (i in 0 until count) {
                val child = node.getChild(i) ?: continue
                queue.add(child)
            }
        }
        return null
    }

    companion object {
        @Volatile
        private var instance: TvAccessibilityService? = null

        /** True while the system has bound this service in the current process. */
        fun isConnected(): Boolean = instance != null

        /** True when this app's TV service appears in the system's enabled accessibility list. */
        fun isEnabledInSettings(context: Context): Boolean {
            return try {
                val am = context.getSystemService(Context.ACCESSIBILITY_SERVICE) as AccessibilityManager
                val pkg = context.packageName
                val cls = TvAccessibilityService::class.java.name
                am.getEnabledAccessibilityServiceList(AccessibilityServiceInfo.FEEDBACK_ALL_MASK).any { info ->
                    val si = info.resolveInfo?.serviceInfo ?: return@any false
                    si.packageName == pkg && si.name == cls
                }
            } catch (_: Exception) {
                false
            }
        }

        /** Bridge handed to the core's NonRootBackend; safe to call before the service is bound. */
        fun bridge(context: Context): AccessibilityBridge = object : AccessibilityBridge {
            override fun isEnabled(): Boolean = instance != null || isEnabledInSettings(context)

            override fun capabilities(platform: HostPlatform, apiLevel: Int): InputCapabilities =
                TvInputCaps.input(apiLevel, isEnabled())

            override fun dispatch(action: InputAction) {
                val svc = instance
                    ?: throw ActionError(ErrorCode.ACTION_FAILED, "TV accessibility service is not connected")
                svc.performAction(action)
            }
        }
    }
}
