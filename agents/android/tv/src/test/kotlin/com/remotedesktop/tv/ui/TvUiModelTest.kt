package com.remotedesktop.tv.ui

import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.Mode
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pure state/text helpers of the TV screen (docs/spikes/tv.md §6.2). */
class TvUiModelTest {

    @Test
    fun nextMode_cyclesAutoRootNonRoot() {
        assertEquals(Mode.ROOT, TvUiModel.nextMode(Mode.AUTO))
        assertEquals(Mode.NONROOT, TvUiModel.nextMode(Mode.ROOT))
        assertEquals(Mode.AUTO, TvUiModel.nextMode(Mode.NONROOT))
    }

    @Test
    fun formatRemaining_formatsMinutesAndSeconds() {
        assertEquals("已过期", TvUiModel.formatRemaining(0))
        assertEquals("已过期", TvUiModel.formatRemaining(-3))
        assertEquals("0:01", TvUiModel.formatRemaining(1))
        assertEquals("0:59", TvUiModel.formatRemaining(59))
        assertEquals("1:00", TvUiModel.formatRemaining(60))
        assertEquals("5:00", TvUiModel.formatRemaining(300))
    }

    @Test
    fun normalizeRelayUrl_acceptsHostPortWithAndWithoutScheme() {
        assertEquals("http://192.168.1.20:27183", TvUiModel.normalizeRelayUrl("192.168.1.20:27183"))
        assertEquals("http://192.168.1.20:27183", TvUiModel.normalizeRelayUrl("  http://192.168.1.20:27183/  "))
        assertEquals("http://relay.local", TvUiModel.normalizeRelayUrl("relay.local"))
        assertEquals("https://relay.example.com", TvUiModel.normalizeRelayUrl("https://relay.example.com/path?x=1#frag"))
        assertEquals("http://10.0.0.2:27183", TvUiModel.normalizeRelayUrl("ws://10.0.0.2:27183/ws"))
        assertEquals("https://relay.example.com", TvUiModel.normalizeRelayUrl("wss://relay.example.com/ws"))
    }

    @Test
    fun normalizeRelayUrl_rejectsInvalidInput() {
        assertNull(TvUiModel.normalizeRelayUrl(""))
        assertNull(TvUiModel.normalizeRelayUrl("   "))
        assertNull(TvUiModel.normalizeRelayUrl("http://"))
        assertNull(TvUiModel.normalizeRelayUrl("http:///path"))
        assertNull(TvUiModel.normalizeRelayUrl("http://host:0"))
        assertNull(TvUiModel.normalizeRelayUrl("http://host:99999"))
        assertNull(TvUiModel.normalizeRelayUrl("http://host:abc"))
        assertNull(TvUiModel.normalizeRelayUrl("http://ho st:1234"))
    }

    @Test
    fun guideStep_walksThroughSetupInOrder() {
        // Not hosting → connect relay first.
        assertEquals(GuideStep.CONNECT_RELAY, TvUiModel.guideStep(TvUiState()))
        assertEquals(GuideStep.CONNECT_RELAY, TvUiModel.guideStep(TvUiState(phase = HostPhase.ERROR)))

        // Hosting but no capture backend yet → projection consent.
        assertEquals(
            GuideStep.GRANT_PROJECTION,
            TvUiModel.guideStep(TvUiState(phase = HostPhase.HOSTING, active = BackendKind.NONE)),
        )
        // Projection granted, accessibility off → enable accessibility (else watch-only).
        assertEquals(
            GuideStep.ENABLE_ACCESSIBILITY,
            TvUiModel.guideStep(
                TvUiState(phase = HostPhase.HOSTING, active = BackendKind.NONROOT, projectionAuthorized = true, a11yEnabled = false),
            ),
        )
        // Both permissions ready, no code → generate code.
        assertEquals(
            GuideStep.GENERATE_CODE,
            TvUiModel.guideStep(
                TvUiState(
                    phase = HostPhase.HOSTING, active = BackendKind.NONROOT,
                    projectionAuthorized = true, a11yEnabled = true,
                ),
            ),
        )
        // Code shown, no controller → wait.
        assertEquals(
            GuideStep.WAIT_CONTROLLER,
            TvUiModel.guideStep(
                TvUiState(
                    phase = HostPhase.HOSTING, active = BackendKind.NONROOT,
                    projectionAuthorized = true, a11yEnabled = true, pairingCode = "123456",
                ),
            ),
        )
        // Controller connected → done.
        assertEquals(
            GuideStep.CONNECTED,
            TvUiModel.guideStep(
                TvUiState(
                    phase = HostPhase.HOSTING, active = BackendKind.NONROOT,
                    projectionAuthorized = true, a11yEnabled = true, pairingCode = "123456", sessionActive = true,
                ),
            ),
        )
    }

    @Test
    fun guideStep_rootActiveSkipsPermissionSteps() {
        val rooted = TvUiState(
            phase = HostPhase.HOSTING, active = BackendKind.ROOT,
            projectionAuthorized = false, a11yEnabled = false, pairingCode = "123456",
        )
        assertEquals(GuideStep.WAIT_CONTROLLER, TvUiModel.guideStep(rooted))
        assertEquals(GuideStep.CONNECTED, TvUiModel.guideStep(rooted.copy(sessionActive = true)))
    }

    @Test
    fun watchOnly_isNonRootWithoutAnyKey() {
        assertTrue(TvUiModel.isWatchOnly(BackendKind.NONROOT, emptyList()))
        assertFalse(TvUiModel.isWatchOnly(BackendKind.NONROOT, listOf("Back")))
        assertFalse("root always injects keys", TvUiModel.isWatchOnly(BackendKind.ROOT, emptyList()))
        assertFalse(TvUiModel.isWatchOnly(BackendKind.NONE, emptyList()))
    }

    @Test
    fun inputSummary_reportsWatchOnlyAndControllable() {
        val watch = TvUiState(active = BackendKind.NONROOT, keys = emptyList(), keyInjection = "none")
        assertTrue(TvUiModel.inputSummary(watch).contains("仅观看"))

        val controllable = TvUiState(
            active = BackendKind.NONROOT,
            keys = listOf("DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Enter", "Back", "Home"),
            keyInjection = "accessibility_nodes",
            textInjection = "accessibility",
        )
        val text = TvUiModel.inputSummary(controllable)
        assertTrue(text.contains("8 个按键"))
        assertTrue(text.contains("accessibility_nodes"))

        assertTrue(TvUiModel.inputSummary(TvUiState(active = BackendKind.NONE)).startsWith("无"))
    }

    @Test
    fun fallbackLabel_coversEveryProtocolReason() {
        for (r in FallbackReason.entries) {
            val label = TvUiModel.fallbackLabel(r)
            assertTrue("empty label for $r", label.isNotEmpty())
            assertTrue(label != "无")
        }
        assertEquals("无", TvUiModel.fallbackLabel(null))
        assertEquals(
            listOf(
                FallbackReason.ROOT_NOT_GRANTED, FallbackReason.ROOT_UNSUPPORTED,
                FallbackReason.ROOT_COMMAND_FAILED, FallbackReason.NONROOT_PERMISSION_MISSING,
                FallbackReason.POLICY_DISABLED,
            ).map { TvUiModel.fallbackLabel(it) }.toSet().size,
            5,
        )
    }

    @Test
    fun captureAndKeyLabels() {
        assertEquals("MediaProjection 投屏", TvUiModel.captureLabel("media_projection"))
        assertEquals("root screencap", TvUiModel.captureLabel("root_screencap"))
        assertEquals("无", TvUiModel.captureLabel("none"))
        assertEquals("—", TvUiModel.keysLabel(emptyList()))
        assertEquals("Back、Home", TvUiModel.keysLabel(listOf("Back", "Home")))
    }
}
