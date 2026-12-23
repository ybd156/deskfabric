package com.remotedesktop.tv.accessibility

import com.remotedesktop.core.backend.NonRootCapabilities
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.KeyInjection
import com.remotedesktop.core.protocol.TextInjection
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pins the TV non-root capability table (ARCHITECTURE §5.4, docs/spikes/tv.md §7.2). */
class TvInputCapsTest {

    @Test
    fun api31AndAbove_advertiseTheFrozenEightKeySet_withoutPointer() {
        for (api in intArrayOf(31, 32, 33, 34, 35)) {
            val caps = TvInputCaps.input(api, a11yEnabled = true)
            assertEquals(
                listOf("DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Enter", "Back", "Home"),
                caps.keys,
            )
            assertTrue("TV non-root must never advertise pointer actions at API $api", caps.pointer.isEmpty())
            assertEquals(KeyInjection.ACCESSIBILITY_NODES, caps.keyInjection)
            assertEquals(TextInjection.ACCESSIBILITY, caps.text)
        }
    }

    @Test
    fun api28to30_advertiseOnlyLegacyKeys_andNeverDpadDirections() {
        for (api in intArrayOf(28, 29, 30)) {
            val caps = TvInputCaps.input(api, a11yEnabled = true)
            assertEquals(listOf("DpadCenter", "Enter", "Back", "Home"), caps.keys)
            assertFalse("DpadUp must not be declared below API 31", caps.keys.contains("DpadUp"))
            assertFalse(caps.keys.contains("DpadDown"))
            assertFalse(caps.keys.contains("DpadLeft"))
            assertFalse(caps.keys.contains("DpadRight"))
            assertTrue(caps.pointer.isEmpty())
        }
    }

    @Test
    fun accessibilityDisabled_meansNoInputAtAll() {
        val caps = TvInputCaps.input(34, a11yEnabled = false)
        assertTrue(caps.pointer.isEmpty())
        assertTrue(caps.keys.isEmpty())
        assertEquals(KeyInjection.NONE, caps.keyInjection)
        assertEquals(TextInjection.NONE, caps.text)
        assertEquals(com.remotedesktop.core.protocol.InputCapabilities.NONE, caps)
    }

    @Test
    fun keySet_matchesTheSharedCoreTvTableAtEveryApiLevel() {
        for (api in 28..35) {
            assertEquals(
                "TvInputCaps.keys($api) must match NonRootCapabilities.keys(ANDROID_TV, $api)",
                NonRootCapabilities.keys(HostPlatform.ANDROID_TV, api),
                TvInputCaps.keys(api),
            )
            assertEquals(
                TvInputCaps.keys(api),
                TvInputCaps.input(api, a11yEnabled = true).keys,
            )
        }
    }

    @Test
    fun menuAndEscape_areNotDeclaredOnTv() {
        val keys = TvInputCaps.input(34, a11yEnabled = true).keys
        assertFalse(keys.contains("Menu"))
        assertFalse(keys.contains("Escape"))
    }
}
