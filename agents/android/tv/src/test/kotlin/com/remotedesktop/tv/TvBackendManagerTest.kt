package com.remotedesktop.tv

import com.remotedesktop.core.backend.BackendEvent
import com.remotedesktop.core.backend.BackendManager
import com.remotedesktop.core.backend.BackendPolicy
import com.remotedesktop.core.backend.BackendProbe
import com.remotedesktop.core.backend.EncodedFrame
import com.remotedesktop.core.backend.HostAction
import com.remotedesktop.core.backend.HostBackend
import com.remotedesktop.core.backend.NonRootCapabilities
import com.remotedesktop.core.backend.RootCapabilities
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.CaptureBackendKind
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.KeyInjection
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.StreamSpec
import com.remotedesktop.tv.accessibility.TvInputCaps
import com.remotedesktop.tv.ui.TvUiModel
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Integration of the shared core [BackendManager] with the TV capability tables and the TV
 * root/non-root backend wiring (docs/spikes/tv.md §7). Runs on the JVM with fake backends that
 * mirror the real ones' capability getters.
 */
class TvBackendManagerTest {

    private class FakeBackend(
        override val kind: BackendKind,
        private val probe: BackendProbe,
        override val captureCapabilities: CaptureCapabilities,
        private val input: () -> InputCapabilities,
    ) : HostBackend {
        var starts = 0
        var stops = 0
        override val inputCapabilities: InputCapabilities get() = input()
        override fun probe(): BackendProbe = probe
        override fun start(spec: StreamSpec) {
            starts++
        }
        override fun stop() {
            stops++
        }
        override fun configure(spec: StreamSpec) {}
        override fun captureFrame(): EncodedFrame = EncodedFrame(2, 2, byteArrayOf(1, 2, 3))
        override fun dispatch(action: InputAction) {}
    }

    private fun rootBackend(available: Boolean, reason: FallbackReason? = null) = FakeBackend(
        kind = BackendKind.ROOT,
        probe = BackendProbe(available, if (available) null else (reason ?: FallbackReason.ROOT_NOT_GRANTED)),
        captureCapabilities = RootCapabilities.CAPTURE,
        input = { RootCapabilities.INPUT },
    )

    private fun tvNonRoot(api: Int, a11y: () -> Boolean) = FakeBackend(
        kind = BackendKind.NONROOT,
        probe = BackendProbe(true),
        captureCapabilities = NonRootCapabilities.CAPTURE,
        input = { TvInputCaps.input(api, a11y()) },
    )

    private fun manager(
        requested: Mode = Mode.AUTO,
        api: Int = 34,
        a11y: Boolean = true,
        projection: Boolean = true,
        root: HostBackend? = rootBackend(false, FallbackReason.ROOT_UNSUPPORTED),
        nonRoot: HostBackend = tvNonRoot(api) { a11y },
        remoteSwitchAllowed: Boolean = true,
    ): BackendManager = BackendManager(
        platform = HostPlatform.ANDROID_TV,
        apiLevel = api,
        requested = requested,
        policy = BackendPolicy(remoteSwitchAllowed = remoteSwitchAllowed),
        a11yEnabled = a11y,
        projectionAuthorized = projection,
        rootBackend = root,
        nonRootBackend = nonRoot,
    )

    // ----- AUTO: root first -----

    @Test
    fun autoOnRootedTv_usesRootBackend_withRootCapabilities() {
        val mgr = manager(root = rootBackend(true))
        val startup = mgr.handle(BackendEvent.Startup)
        assertTrue(startup.actions.contains(HostAction.PROBE_ROOT))
        assertEquals(BackendKind.NONE, mgr.active)

        val probe = mgr.handle(BackendEvent.RootProbeResult(true))
        assertEquals(BackendKind.ROOT, mgr.active)
        assertTrue(probe.actions.contains(HostAction.START_ROOT_CAPTURE))
        assertNull(mgr.fallbackReason)

        val caps = mgr.capabilities()
        assertEquals(BackendKind.ROOT, caps.backend.active)
        assertEquals(CaptureBackendKind.ROOT_SCREENCAP, caps.capture.backend)
        assertEquals(RootCapabilities.MAX_FPS, caps.capture.maxFps)
        assertEquals(RootCapabilities.MAX_LONG_EDGE, caps.capture.maxLongEdge)
        assertEquals(KeyInjection.ROOT_INPUT, caps.input.keyInjection)
        assertEquals(RootCapabilities.KEYS, caps.input.keys)

        val payload = mgr.modeStatePayload()
        assertEquals(Mode.AUTO, payload.requested)
        assertEquals(BackendKind.ROOT, payload.active)
        assertTrue(payload.rootAvailable)
        assertEquals(CaptureBackendKind.ROOT_SCREENCAP, payload.capabilities.capture.backend)
    }

    @Test
    fun autoOnNonRootedTv_fallsBackToNonRoot_withTvKeyTableAndNoPointer() {
        val mgr = manager(root = rootBackend(false, FallbackReason.ROOT_UNSUPPORTED))
        val startup = mgr.handle(BackendEvent.Startup)
        assertTrue(startup.actions.contains(HostAction.PROBE_ROOT))

        val probe = mgr.handle(BackendEvent.RootProbeResult(false, FallbackReason.ROOT_UNSUPPORTED))
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertEquals(FallbackReason.ROOT_UNSUPPORTED, mgr.fallbackReason)
        assertTrue(probe.actions.contains(HostAction.START_MEDIA_PROJECTION))
        assertFalse("projection is already authorized, no consent prompt needed", probe.actions.contains(HostAction.REQUEST_CAPTURE_CONSENT))

        val caps = mgr.capabilities()
        assertEquals(CaptureBackendKind.MEDIA_PROJECTION, caps.capture.backend)
        assertEquals(NonRootCapabilities.MAX_FPS, caps.capture.maxFps)
        assertEquals(NonRootCapabilities.MAX_LONG_EDGE, caps.capture.maxLongEdge)
        assertTrue("TV non-root advertises no pointer actions", caps.input.pointer.isEmpty())
        assertEquals(TvInputCaps.KEYS_API31, caps.input.keys)
        assertEquals(KeyInjection.ACCESSIBILITY_NODES, caps.input.keyInjection)
        assertFalse(TvUiModel.isWatchOnly(mgr.active, caps.input.keys))
    }

    @Test
    fun autoOnNonRootedTv_withoutProjectionOrAccessibility_requestsConsentAndPromptsA11y() {
        val mgr = manager(
            a11y = false,
            projection = false,
            root = rootBackend(false, FallbackReason.ROOT_NOT_GRANTED),
        )
        mgr.handle(BackendEvent.Startup)
        val probe = mgr.handle(BackendEvent.RootProbeResult(false, FallbackReason.ROOT_NOT_GRANTED))
        assertEquals(BackendKind.NONE, mgr.active)
        assertEquals(FallbackReason.ROOT_NOT_GRANTED, mgr.fallbackReason)
        assertTrue(probe.actions.contains(HostAction.REQUEST_CAPTURE_CONSENT))
        assertTrue(probe.actions.contains(HostAction.PROMPT_ENABLE_ACCESSIBILITY))
        assertFalse(mgr.capabilities().hasCaptureBackend)

        // User grants projection → non-root becomes active, still watch-only without a11y.
        val granted = mgr.handle(BackendEvent.ProjectionGranted)
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertTrue(granted.actions.contains(HostAction.START_MEDIA_PROJECTION))
        val watchCaps = mgr.capabilities()
        assertEquals(CaptureBackendKind.MEDIA_PROJECTION, watchCaps.capture.backend)
        assertTrue(watchCaps.input.keys.isEmpty())
        assertTrue(TvUiModel.isWatchOnly(mgr.active, watchCaps.input.keys))
    }

    // ----- NONROOT: R9 readiness = MediaProjection; accessibility only gates input -----

    @Test
    fun nonRootWithoutAccessibility_isWatchOnly_untilAccessibilityIsEnabled() {
        var a11y = false
        val nonRoot = tvNonRoot(34) { a11y }
        val mgr = BackendManager(
            platform = HostPlatform.ANDROID_TV,
            apiLevel = 34,
            requested = Mode.NONROOT,
            policy = BackendPolicy(),
            a11yEnabled = false,
            projectionAuthorized = true,
            rootBackend = null,
            nonRootBackend = nonRoot,
        )
        val startup = mgr.handle(BackendEvent.Startup)
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertTrue(startup.actions.contains(HostAction.START_MEDIA_PROJECTION))
        assertTrue(startup.actions.contains(HostAction.PROMPT_ENABLE_ACCESSIBILITY))
        assertEquals(InputCapabilities.NONE, mgr.capabilities().input)
        assertTrue(TvUiModel.isWatchOnly(mgr.active, mgr.capabilities().input.keys))

        a11y = true
        mgr.handle(BackendEvent.PermissionChanged(a11yEnabled = true))
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertEquals(TvInputCaps.KEYS_API31, mgr.capabilities().input.keys)
        assertFalse(TvUiModel.isWatchOnly(mgr.active, mgr.capabilities().input.keys))
    }

    @Test
    fun nonRootWithoutProjection_staysNone_untilConsentGranted() {
        val mgr = manager(requested = Mode.NONROOT, a11y = true, projection = false)
        val startup = mgr.handle(BackendEvent.Startup)
        assertEquals(BackendKind.NONE, mgr.active)
        assertEquals(FallbackReason.NONROOT_PERMISSION_MISSING, mgr.fallbackReason)
        assertTrue(startup.actions.contains(HostAction.REQUEST_CAPTURE_CONSENT))
        assertEquals(CaptureBackendKind.NONE, mgr.capabilities().capture.backend)

        val granted = mgr.handle(BackendEvent.ProjectionGranted)
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertNull(mgr.fallbackReason)
        assertTrue(granted.actions.contains(HostAction.START_MEDIA_PROJECTION))
    }

    @Test
    fun api30Tv_advertisesOnlyLegacyKeys() {
        val mgr = manager(requested = Mode.NONROOT, api = 30, a11y = true, projection = true)
        mgr.handle(BackendEvent.Startup)
        assertEquals(BackendKind.NONROOT, mgr.active)
        val keys = mgr.capabilities().input.keys
        assertEquals(listOf("DpadCenter", "Enter", "Back", "Home"), keys)
        assertFalse(keys.contains("DpadUp"))
        assertTrue(mgr.capabilities().input.pointer.isEmpty())
    }

    // ----- Root runtime failure → non-root fallback -----

    @Test
    fun rootFailingThreeTimes_fallsBackToNonRoot() {
        val mgr = manager(root = rootBackend(true), a11y = true, projection = true)
        mgr.handle(BackendEvent.Startup)
        mgr.handle(BackendEvent.RootProbeResult(true))
        assertEquals(BackendKind.ROOT, mgr.active)

        mgr.handle(BackendEvent.RootCmdFailed)
        mgr.handle(BackendEvent.RootCmdFailed)
        assertEquals(BackendKind.ROOT, mgr.active)
        assertEquals(2, mgr.rootFailCount)

        val third = mgr.handle(BackendEvent.RootCmdFailed)
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertEquals(FallbackReason.ROOT_COMMAND_FAILED, mgr.fallbackReason)
        assertTrue(third.actions.contains(HostAction.STOP_ROOT_CAPTURE))
        assertTrue(third.actions.contains(HostAction.START_MEDIA_PROJECTION))
        assertEquals(CaptureBackendKind.MEDIA_PROJECTION, mgr.capabilities().capture.backend)
    }

    @Test
    fun rootLost_fallsBackToNonRootImmediately() {
        val mgr = manager(root = rootBackend(true))
        mgr.handle(BackendEvent.Startup)
        mgr.handle(BackendEvent.RootProbeResult(true))
        val out = mgr.handle(BackendEvent.RootLost)
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertEquals(FallbackReason.ROOT_COMMAND_FAILED, mgr.fallbackReason)
        assertTrue(out.actions.contains(HostAction.STOP_ROOT_CAPTURE))
        assertTrue(out.actions.contains(HostAction.START_MEDIA_PROJECTION))
    }

    // ----- MediaProjection revoked while streaming -----

    @Test
    fun projectionStoppedDuringSession_closesSessionWithBackendLost() {
        val mgr = manager(requested = Mode.NONROOT, a11y = true, projection = true)
        mgr.handle(BackendEvent.Startup)
        assertEquals(BackendKind.NONROOT, mgr.active)
        mgr.handle(BackendEvent.StartSession)
        assertTrue(mgr.inSession)

        val out = mgr.handle(BackendEvent.ProjectionStopped)
        assertEquals(BackendKind.NONE, mgr.active)
        assertEquals(FallbackReason.NONROOT_PERMISSION_MISSING, mgr.fallbackReason)
        assertEquals("backend_lost", out.sessionCloseReason)
        assertTrue(out.actions.contains(HostAction.SESSION_CLOSE))
        assertFalse(mgr.inSession)
        assertEquals(CaptureBackendKind.NONE, mgr.capabilities().capture.backend)
    }

    // ----- Mode switching: local always allowed, remote gated by policy -----

    @Test
    fun localModeSwitch_cyclesAutoRootNonRoot() {
        val mgr = manager(root = rootBackend(true), a11y = true, projection = true)
        mgr.handle(BackendEvent.Startup)
        mgr.handle(BackendEvent.RootProbeResult(true))
        assertEquals(BackendKind.ROOT, mgr.active)

        // Local switch root → nonroot: teardown root, start projection.
        val toNonRoot = mgr.handle(BackendEvent.ModeSet(Mode.NONROOT.wire, remote = false))
        assertEquals(Mode.NONROOT, mgr.requested)
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertNull(toNonRoot.error)
        assertTrue(toNonRoot.actions.contains(HostAction.STOP_ROOT_CAPTURE))
        assertTrue(toNonRoot.actions.contains(HostAction.START_MEDIA_PROJECTION))
        assertTrue(toNonRoot.actions.contains(HostAction.EMIT_MODE_STATE))
        assertEquals(CaptureBackendKind.MEDIA_PROJECTION, mgr.capabilities().capture.backend)

        // Local switch nonroot → auto: re-probes root.
        val toAuto = mgr.handle(BackendEvent.ModeSet(Mode.AUTO.wire, remote = false))
        assertEquals(Mode.AUTO, mgr.requested)
        assertNull(toAuto.error)
        assertTrue(toAuto.actions.contains(HostAction.PROBE_ROOT))
        assertTrue(toAuto.actions.contains(HostAction.RELEASE_MEDIA_PROJECTION))
    }

    @Test
    fun remoteModeSwitch_isForbiddenWhenPolicyDisallows_butLocalStillWorks() {
        val mgr = manager(root = rootBackend(false, FallbackReason.ROOT_UNSUPPORTED), remoteSwitchAllowed = false)
        mgr.handle(BackendEvent.Startup)
        mgr.handle(BackendEvent.RootProbeResult(false, FallbackReason.ROOT_UNSUPPORTED))
        assertEquals(BackendKind.NONROOT, mgr.active)
        assertFalse(mgr.remoteSwitchAllowed)

        val remote = mgr.handle(BackendEvent.ModeSet(Mode.ROOT.wire, remote = true))
        assertEquals(ErrorCode.FORBIDDEN, remote.error)
        assertEquals(Mode.AUTO, mgr.requested)
        assertEquals(BackendKind.NONROOT, mgr.active)

        val local = mgr.handle(BackendEvent.ModeSet(Mode.ROOT.wire, remote = false))
        assertNull(local.error)
        assertEquals(Mode.ROOT, mgr.requested)
        assertTrue(local.actions.contains(HostAction.PROBE_ROOT))
    }

    @Test
    fun invalidModeString_isRejectedWithInvalidAction() {
        val mgr = manager()
        mgr.handle(BackendEvent.Startup)
        val out = mgr.handle(BackendEvent.ModeSet("turbo", remote = false))
        assertEquals(ErrorCode.INVALID_ACTION, out.error)
        assertEquals(Mode.AUTO, mgr.requested)
    }

    // ----- Capability gate for input routing -----

    @Test
    fun dispatch_unsupportedKey_isRejectedBeforeReachingTheBackend() {
        val mgr = manager(requested = Mode.NONROOT, a11y = false, projection = true)
        mgr.handle(BackendEvent.Startup)
        assertEquals(BackendKind.NONROOT, mgr.active)
        // Watch-only: the capability gate must reject any key (no backend call).
        val ex = runCatching { mgr.dispatch(InputAction.Key(code = "Back")) }.exceptionOrNull()
        assertNotNull(ex)
        assertTrue(ex is com.remotedesktop.core.protocol.ActionError)
        assertEquals(ErrorCode.UNSUPPORTED_ACTION, (ex as com.remotedesktop.core.protocol.ActionError).code)
    }

    @Test
    fun dispatch_rejectedWhenNoBackendIsActive() {
        val mgr = manager(requested = Mode.NONROOT, a11y = true, projection = false)
        mgr.handle(BackendEvent.Startup)
        assertEquals(BackendKind.NONE, mgr.active)
        val ex = runCatching { mgr.dispatch(InputAction.Key(code = "DpadUp")) }.exceptionOrNull()
        assertNotNull(ex)
        assertEquals(ErrorCode.UNSUPPORTED_ACTION, (ex as com.remotedesktop.core.protocol.ActionError).code)
    }
}
