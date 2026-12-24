package com.remotedesktop.core.host

import com.remotedesktop.core.backend.BackendEvent
import com.remotedesktop.core.backend.BackendManager
import com.remotedesktop.core.backend.BackendPolicy
import com.remotedesktop.core.backend.BackendProbe
import com.remotedesktop.core.backend.EncodedFrame
import com.remotedesktop.core.backend.HostAction
import com.remotedesktop.core.backend.HostBackend
import com.remotedesktop.core.backend.NonRootCapabilities
import com.remotedesktop.core.backend.Outcome
import com.remotedesktop.core.backend.RootCapabilities
import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.BackendError
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.Capabilities
import com.remotedesktop.core.protocol.CaptureBackendKind
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.protocol.CloseCode
import com.remotedesktop.core.protocol.Envelope
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.FrameCodec
import com.remotedesktop.core.protocol.FrameHeader
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.JsonValue
import com.remotedesktop.core.protocol.KeyInjection
import com.remotedesktop.core.protocol.MessageType
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.Protocol
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.StreamSpec
import com.remotedesktop.core.protocol.StreamState
import com.remotedesktop.core.protocol.TextInjection
import com.remotedesktop.core.ws.FakeTransport
import com.remotedesktop.core.ws.ManualScheduler
import com.remotedesktop.core.ws.ProtocolClient
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.Executor

/**
 * End-to-end unit tests for [HostAgent]: invite/accept/opened/closed lifecycle, input
 * dispatch and capability gate, mode.get/mode.set, stream.configure, the capture loop
 * (frames, drop counting, adaptive step-down) and root → non-root fallback.
 *
 * Everything is deterministic: [ManualScheduler] drives time, a direct or manual executor
 * drives capture, and [FakeBackend] stands in for the real root/non-root backends.
 */
class HostAgentTest {

    // ---- harness -------------------------------------------------------------------------

    private class RecordingObserver : HostAgent.Observer {
        val actions = ArrayList<HostAction>()
        val sessions = ArrayList<Pair<Boolean, String?>>()
        val streamStates = ArrayList<StreamState>()
        val fatals = ArrayList<ProtocolException>()
        val protocolErrors = ArrayList<ProtocolException>()

        override fun onHostAction(action: HostAction) {
            actions += action
        }

        override fun onSession(active: Boolean, sessionId: String?) {
            sessions += active to sessionId
        }

        override fun onStreamState(state: StreamState) {
            streamStates += state
        }

        override fun onFatal(error: ProtocolException) {
            fatals += error
        }

        override fun onProtocolError(error: ProtocolException) {
            protocolErrors += error
        }
    }

    private class FakeBackend(
        override val kind: BackendKind,
        override val captureCapabilities: CaptureCapabilities,
        override val inputCapabilities: InputCapabilities,
    ) : HostBackend {
        var probeResult: BackendProbe = BackendProbe(false, FallbackReason.ROOT_NOT_GRANTED)
        var startError: BackendError? = null
        var captureError: BackendError? = null
        var dispatchError: Exception? = null
        var frame: EncodedFrame = EncodedFrame(64, 32, JPEG)
        /** Result of [reencode]; null simulates a re-encode that still cannot meet the budget. */
        var reencodeResult: EncodedFrame? = null
        /** `quality to originalFrameBytes` for every re-encode request. */
        val reencodeCalls = ArrayList<Pair<Int, Int>>()

        val probed = ArrayList<Unit>()
        val starts = ArrayList<StreamSpec>()
        val configures = ArrayList<StreamSpec>()
        val stops = ArrayList<Unit>()
        val dispatched = ArrayList<InputAction>()

        override fun probe(): BackendProbe {
            probed += Unit
            return probeResult
        }

        override fun start(spec: StreamSpec) {
            starts += spec
            startError?.let { throw it }
        }

        override fun stop() {
            stops += Unit
        }

        override fun configure(spec: StreamSpec) {
            configures += spec
        }

        override fun captureFrame(): EncodedFrame {
            captureError?.let { throw it }
            return frame
        }

        override fun reencode(frame: EncodedFrame, quality: Int): EncodedFrame? {
            reencodeCalls += quality to frame.jpeg.size
            return reencodeResult
        }

        override fun dispatch(action: InputAction) {
            dispatchError?.let { throw it }
            dispatched += action
        }
    }

    /** Executor that only runs work when the test drains it (simulates a slow capture thread). */
    private class ManualExecutor : Executor {
        private val queue = ArrayDeque<Runnable>()

        override fun execute(command: Runnable) {
            queue.addLast(command)
        }

        fun runNext(): Boolean {
            val r = queue.removeFirstOrNull() ?: return false
            r.run()
            return true
        }

        val size: Int get() = queue.size
    }

    /**
     * Wires [HostAgent] + [BackendManager] + two [FakeBackend]s on a virtual clock.
     *
     * [connect] performs the happy path: `start()` (→ `Startup` → root probe action),
     * `hello.ok`, then plays the shell: answers `PROBE_ROOT` with [rootProbe] and runs
     * `startActiveCapture()` for the resulting `START_*` action.
     */
    private class Harness(
        requested: Mode = Mode.AUTO,
        rootProbeAnswer: BackendProbe = BackendProbe(false, FallbackReason.ROOT_NOT_GRANTED),
        projectionAuthorized: Boolean = true,
        a11yEnabled: Boolean = true,
        remoteSwitchAllowed: Boolean = true,
        platform: HostPlatform = HostPlatform.ANDROID_PHONE,
        apiLevel: Int = 34,
        executor: Executor = Executor { it.run() },
    ) {
        val sched = ManualScheduler(1_000L)
        val transports = ArrayList<FakeTransport>()
        val observer = RecordingObserver()
        val root = FakeBackend(BackendKind.ROOT, RootCapabilities.CAPTURE, RootCapabilities.INPUT)
        val nonRoot = FakeBackend(
            BackendKind.NONROOT,
            NonRootCapabilities.CAPTURE,
            NonRootCapabilities.input(platform, apiLevel, a11yEnabled),
        )
        val manager = BackendManager(
            platform = platform,
            apiLevel = apiLevel,
            requested = requested,
            policy = BackendPolicy(remoteSwitchAllowed = remoteSwitchAllowed),
            a11yEnabled = a11yEnabled,
            projectionAuthorized = projectionAuthorized,
            rootBackend = root,
            nonRootBackend = nonRoot,
            clock = { sched.now },
        )
        val agent = HostAgent(
            backend = manager,
            transportFactory = { FakeTransport().also { transports += it } },
            scheduler = sched,
            clock = { sched.now },
            captureExecutor = executor,
            observer = observer,
        )

        var rootProbe: BackendProbe = rootProbeAnswer

        private var handledActions = 0

        val transport: FakeTransport get() = transports.last()

        fun start() {
            agent.start(HostAgent.Config(URL, DEVICE_ID, TOKEN, "Test Phone"))
        }

        fun helloOk() {
            transport.receiveText(HELLO_OK)
        }

        fun connect() {
            start()
            helloOk()
            runPendingShell()
        }

        fun send(env: Envelope) {
            transport.receiveText(env.encode())
        }

        /** Test shell: answers a pending PROBE_ROOT, then starts capture for START_* actions. */
        fun runPendingShell() {
            var guard = 0
            while (guard++ < 8) {
                val pending = observer.actions.drop(handledActions)
                handledActions = observer.actions.size
                var progressed = false
                if (HostAction.PROBE_ROOT in pending) {
                    agent.handleBackendEvent(BackendEvent.RootProbeResult(rootProbe.available, rootProbe.reason))
                    progressed = true
                }
                if (HostAction.START_MEDIA_PROJECTION in pending || HostAction.START_ROOT_CAPTURE in pending) {
                    agent.startActiveCapture()
                    progressed = true
                }
                if (!progressed) return
            }
        }
    }

    // ---- helpers -------------------------------------------------------------------------

    private fun FakeTransport.envelopes(): List<Envelope> = sentTexts.map { Envelope.parse(it) }

    private fun FakeTransport.envelopes(type: String): List<Envelope> = envelopes().filter { it.type == type }

    private fun FakeTransport.lastOf(type: String): Envelope = envelopes(type).last()

    private fun FakeTransport.countOf(type: String): Int = envelopes(type).size

    private fun inviteEnvelope(
        sessionId: String = SESSION_ID,
        preset: String? = "balanced",
        controllerId: String? = CONTROLLER_ID,
    ): Envelope {
        val controller = LinkedHashMap<String, JsonValue>()
        if (controllerId != null) {
            controller["controller_id"] = Json.str(controllerId)
            controller["name"] = Json.str("iPhone")
            controller["platform"] = Json.str("ios")
        }
        val requested = LinkedHashMap<String, JsonValue>()
        if (preset != null) requested["preset"] = Json.str(preset)
        return Envelope(
            type = MessageType.SESSION_INVITE,
            id = "e-inv",
            sessionId = sessionId,
            payload = Json.obj(
                "controller" to JsonValue.Obj(controller),
                "requested" to JsonValue.Obj(requested),
            ),
        )
    }

    private fun openedEnvelope(sessionId: String = SESSION_ID): Envelope = Envelope(
        type = MessageType.SESSION_OPENED,
        id = "e-opened",
        sessionId = sessionId,
        payload = Json.obj(
            "host" to Json.obj("name" to Json.str("Test Phone"), "platform" to Json.str("android_phone")),
            "controller" to Json.obj("name" to Json.str("iPhone"), "platform" to Json.str("ios")),
            "stream" to Json.obj(
                "preset" to Json.str("balanced"),
                "long_edge" to Json.num(960),
                "fps" to Json.num(60),
                "quality" to Json.num(60),
                "max_bitrate_kbps" to Json.num(12000),
            ),
        ),
    )

    private fun closedEnvelope(sessionId: String = SESSION_ID, reason: String = "user_closed"): Envelope =
        Envelope(
            type = MessageType.SESSION_CLOSED,
            id = "e-closed",
            sessionId = sessionId,
            payload = Json.obj("reason" to Json.str(reason)),
        )

    private fun inputEnvelope(
        action: JsonValue,
        sessionId: String? = SESSION_ID,
        id: String = "e-in1",
    ): Envelope = Envelope(
        type = MessageType.INPUT,
        id = id,
        sessionId = sessionId,
        payload = Json.obj("action" to action),
    )

    private fun modeGetEnvelope(id: String = "e-mget"): Envelope =
        Envelope(type = MessageType.MODE_GET, id = id, sessionId = SESSION_ID)

    private fun modeSetEnvelope(mode: String?, id: String = "e-mode"): Envelope {
        val payload = if (mode != null) Json.obj("mode" to Json.str(mode)) else Json.obj()
        return Envelope(type = MessageType.MODE_SET, id = id, sessionId = SESSION_ID, payload = payload)
    }

    private fun streamConfigureEnvelope(payload: JsonValue.Obj, id: String = "e-stream"): Envelope =
        Envelope(type = MessageType.STREAM_CONFIGURE, id = id, sessionId = SESSION_ID, payload = payload)

    private fun click(x: Double = 0.5, y: Double = 0.25): JsonValue =
        Json.obj("kind" to Json.str("pointer.click"), "x" to Json.num(x), "y" to Json.num(y))

    private fun text(value: String = "hello"): JsonValue =
        Json.obj("kind" to Json.str("text"), "text" to Json.str(value))

    private fun key(code: String): JsonValue =
        Json.obj("kind" to Json.str("key"), "code" to Json.str(code))

    // ---- tests ---------------------------------------------------------------------------

    @Test
    fun t01_startSendsHelloAndResolvesBackend() {
        val h = Harness()
        h.start()
        assertEquals(URL, h.transport.connectedUrl)
        val hello = h.transport.lastOf(MessageType.HELLO)
        assertEquals(Protocol.VERSION, hello.payload.int("proto"))
        assertEquals("host", hello.payload.string("role"))
        assertEquals(DEVICE_ID, hello.payload.string("device_id"))
        assertEquals(TOKEN, hello.payload.string("token"))
        assertEquals("Test Phone", hello.payload.obj("client")?.string("name"))
        assertEquals("android_phone", hello.payload.obj("client")?.string("platform"))
        assertEquals(listOf(HostAction.PROBE_ROOT), h.observer.actions)
        assertEquals(BackendKind.NONE, h.manager.active)
        assertFalse(h.agent.client.isReady)
        h.helloOk()
        assertTrue(h.agent.client.isReady)
    }

    @Test
    fun t02_inviteAcceptedWithCapabilitiesAndStream() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        val accept = h.transport.lastOf(MessageType.SESSION_ACCEPT)
        assertEquals(SESSION_ID, accept.sessionId)
        assertEquals("h-reply", accept.id)
        val caps = Capabilities.fromJson(accept.payload.obj("capabilities")!!)
        assertEquals(Mode.AUTO, caps.backend.requested)
        assertEquals(BackendKind.NONROOT, caps.backend.active)
        assertFalse(caps.backend.rootAvailable)
        assertEquals(FallbackReason.ROOT_NOT_GRANTED, caps.backend.fallbackReason)
        assertTrue(caps.backend.remoteSwitchAllowed)
        assertEquals(CaptureBackendKind.MEDIA_PROJECTION, caps.capture.backend)
        assertEquals(60, caps.capture.maxFps)
        assertEquals(1280, caps.capture.maxLongEdge)
        assertTrue(caps.capture.secureContentBlack)
        assertEquals(listOf("click", "scroll", "drag"), caps.input.pointer)
        assertEquals(
            listOf("DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Enter", "Back", "Home", "Escape"),
            caps.input.keys,
        )
        assertEquals(KeyInjection.ACCESSIBILITY_NODES, caps.input.keyInjection)
        assertEquals(TextInjection.ACCESSIBILITY, caps.input.text)
        val stream = accept.payload.obj("stream")!!
        assertEquals("balanced", stream.string("preset"))
        assertEquals(60, stream.int("fps"))
        assertEquals(960, stream.int("long_edge"))
        assertEquals(60, stream.int("quality"))
        assertEquals(12000, stream.int("max_bitrate_kbps"))
        assertEquals(SESSION_ID, h.agent.sessionId())
        assertFalse(h.agent.isSessionActive())
        assertTrue(h.manager.inSession)
        assertTrue(h.observer.sessions.isEmpty())
        assertEquals(0, h.transport.countOf(MessageType.SESSION_REJECT))
        assertEquals(0, h.transport.countOf(MessageType.ERROR))
    }

    @Test
    fun t03_inviteUsesRequestedPresetOrDefaultsToBalanced() {
        val h1 = Harness()
        h1.connect()
        h1.send(inviteEnvelope(preset = null))
        assertEquals(
            "balanced",
            h1.transport.lastOf(MessageType.SESSION_ACCEPT).payload.obj("stream")!!.string("preset"),
        )

        val h2 = Harness()
        h2.connect()
        h2.send(inviteEnvelope(preset = "high"))
        val stream = h2.transport.lastOf(MessageType.SESSION_ACCEPT).payload.obj("stream")!!
        assertEquals("high", stream.string("preset"))
        assertEquals(60, stream.int("fps"))
        assertEquals(1280, stream.int("long_edge"))
        assertEquals(70, stream.int("quality"))
        assertEquals(25000, stream.int("max_bitrate_kbps"))
        assertEquals(Preset.HIGH.spec, h2.nonRoot.configures.last())
    }

    @Test
    fun t04_inviteWithUnknownPresetIsInvalidRequest() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope(preset = "ultra"))
        val err = h.transport.lastOf(MessageType.ERROR)
        assertEquals("INVALID_REQUEST", err.payload.string("code"))
        assertEquals("e-inv", err.payload.string("ref"))
        assertEquals("unknown requested preset: ultra", err.payload.string("message"))
        assertEquals(0, h.transport.countOf(MessageType.SESSION_ACCEPT))
        assertNull(h.agent.sessionId())
        assertFalse(h.manager.inSession)
    }

    @Test
    fun t05_inviteWithoutControllerIsInvalidRequest() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope(controllerId = null))
        val err = h.transport.lastOf(MessageType.ERROR)
        assertEquals("INVALID_REQUEST", err.payload.string("code"))
        assertEquals("controller.controller_id missing", err.payload.string("message"))
        assertEquals("e-inv", err.payload.string("ref"))
        assertEquals(0, h.transport.countOf(MessageType.SESSION_ACCEPT))
        assertNull(h.agent.sessionId())
    }

    @Test
    fun t06_secondInviteIsRejectedBusy() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(inviteEnvelope(sessionId = "ses_ffffffffffffffff"))
        val rej = h.transport.lastOf(MessageType.SESSION_REJECT)
        assertEquals("ses_ffffffffffffffff", rej.sessionId)
        assertEquals("busy", rej.payload.string("reason"))
        assertEquals("host already in a session", rej.payload.string("detail"))
        assertEquals(1, h.transport.countOf(MessageType.SESSION_ACCEPT))
        assertEquals(SESSION_ID, h.agent.sessionId())
    }

    @Test
    fun t07_inviteRejectedUnsupportedWithoutCaptureBackend() {
        val h = Harness(projectionAuthorized = false, a11yEnabled = false)
        h.connect()
        assertEquals(BackendKind.NONE, h.manager.active)
        assertEquals(
            listOf(
                HostAction.PROBE_ROOT,
                HostAction.REQUEST_CAPTURE_CONSENT,
                HostAction.PROMPT_ENABLE_ACCESSIBILITY,
            ),
            h.observer.actions,
        )
        h.send(inviteEnvelope())
        val rej = h.transport.lastOf(MessageType.SESSION_REJECT)
        assertEquals("unsupported", rej.payload.string("reason"))
        assertEquals("no capture backend ready", rej.payload.string("detail"))
        assertNull(h.agent.sessionId())
        assertFalse(h.manager.inSession)
        assertEquals(0, h.transport.countOf(MessageType.SESSION_ACCEPT))
    }

    @Test
    fun t08_openedEmitsInitialStateAndStreamsFrames() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        val before = h.transport.sentTexts.size
        h.send(openedEnvelope())
        val types = h.transport.envelopes().drop(before).map { it.type }
        assertEquals(listOf(MessageType.STREAM_STATE, MessageType.MODE_STATE), types)

        val ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals(SESSION_ID, ss.sessionId)
        assertNull(ss.id)
        assertEquals("balanced", ss.payload.string("preset"))
        assertEquals(60, ss.payload.int("fps"))
        assertEquals(960, ss.payload.int("long_edge"))
        assertEquals(60, ss.payload.int("quality"))
        assertEquals(12000, ss.payload.int("max_bitrate_kbps"))
        assertEquals(0, ss.payload.int("actual_kbps"))
        assertEquals(0.0, ss.payload.double("actual_fps")!!, 1e-9)
        assertEquals(0L, ss.payload.long("frame_seq")!!)
        assertEquals(0L, ss.payload.long("dropped")!!)
        assertEquals("none", ss.payload.string("adaptive"))

        val ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals(SESSION_ID, ms.sessionId)
        assertNull(ms.id)
        assertEquals("auto", ms.payload.string("requested"))
        assertEquals("nonroot", ms.payload.string("active"))
        assertEquals(false, ms.payload.bool("root_available")!!)
        assertEquals("root_not_granted", ms.payload.string("fallback_reason"))
        assertEquals(true, ms.payload.bool("remote_switch_allowed")!!)
        assertEquals(1_000L, ms.payload.long("since")!!)

        assertEquals(listOf(true to SESSION_ID), h.observer.sessions)
        assertTrue(h.agent.isSessionActive())
        assertEquals(Preset.BALANCED.spec, h.nonRoot.configures.last())
        assertEquals(1, h.nonRoot.starts.size)
        assertTrue(h.transport.sentBinary.isEmpty())

        // cadence: 1000 / 12 = 83 ms per frame
        h.sched.advance(16)
        assertEquals(1, h.transport.sentBinary.size)
        val bytes = h.transport.sentBinary[0]
        FrameCodec.validate(bytes)
        val header = FrameHeader.decode(bytes)
        assertEquals(1L, header.seq)
        assertEquals(64, header.width)
        assertEquals(32, header.height)
        assertEquals(JPEG.size, header.jpegBytes)
        assertTrue(header.isKeyframe)
        assertTrue(bytes.copyOfRange(24, bytes.size).contentEquals(JPEG))
        assertEquals(h.nonRoot.frame.tsMs, header.captureTsMs)

        h.sched.advance(16)
        assertEquals(2, h.transport.sentBinary.size)
        assertEquals(2L, FrameHeader.decode(h.transport.sentBinary[1]).seq)
        assertEquals(1, h.observer.streamStates.size) // opened only; next periodic stream.state is at t=2083
    }

    @Test
    fun t09_openedIgnoredWithoutInviteOrForAnotherSession() {
        val h = Harness()
        h.connect()
        val before = h.transport.sentTexts.size
        h.send(openedEnvelope())
        assertEquals(before, h.transport.sentTexts.size)
        assertFalse(h.agent.isSessionActive())

        h.send(inviteEnvelope())
        val afterInvite = h.transport.sentTexts.size
        h.send(openedEnvelope(sessionId = "ses_other"))
        assertEquals(afterInvite, h.transport.sentTexts.size)
        assertFalse(h.agent.isSessionActive())

        h.send(openedEnvelope())
        assertTrue(h.agent.isSessionActive())
        // a duplicate session.opened is ignored
        val afterOpened = h.transport.sentTexts.size
        h.send(openedEnvelope())
        assertEquals(afterOpened, h.transport.sentTexts.size)
    }

    @Test
    fun t10_inputDispatchedToActiveBackend() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.send(inputEnvelope(click(0.5, 0.25)))
        h.send(inputEnvelope(key("DpadUp"), id = "e-in2"))
        h.send(inputEnvelope(text("hello"), id = "e-in3"))
        assertEquals(
            listOf<InputAction>(
                InputAction.PointerClick(0.5, 0.25),
                InputAction.Key("DpadUp"),
                InputAction.Text("hello"),
            ),
            h.nonRoot.dispatched,
        )
        assertEquals(0, h.transport.countOf(MessageType.ERROR))
    }

    @Test
    fun t11_commandsBeforeOpenedOrWithWrongSessionAreSessionNotFound() {
        val h = Harness()
        h.connect()
        // before any invite
        h.send(inputEnvelope(text("x"), id = "e-0"))
        h.send(inviteEnvelope())
        // invited but not opened yet
        h.send(inputEnvelope(text("x"), id = "e-a"))
        h.send(modeGetEnvelope(id = "e-b"))
        h.send(modeSetEnvelope("nonroot", id = "e-c"))
        h.send(streamConfigureEnvelope(Json.obj("preset" to Json.str("low")), id = "e-d"))
        val errs = h.transport.envelopes(MessageType.ERROR)
        assertEquals(listOf("e-0", "e-a", "e-b", "e-c", "e-d"), errs.map { it.payload.string("ref") })
        assertTrue(errs.all { it.payload.string("code") == "SESSION_NOT_FOUND" })
        assertTrue(errs.all { it.payload.string("message") == "no active session" })
        assertTrue(h.nonRoot.dispatched.isEmpty())

        // opened, then a wrong-session input
        h.send(openedEnvelope())
        h.send(inputEnvelope(text("x"), sessionId = "ses_other", id = "e-e"))
        val last = h.transport.lastOf(MessageType.ERROR)
        assertEquals("SESSION_NOT_FOUND", last.payload.string("code"))
        assertEquals("e-e", last.payload.string("ref"))
        assertTrue(h.nonRoot.dispatched.isEmpty())
    }

    @Test
    fun t12_inputInvalidActionIsInvalidActionError() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.send(inputEnvelope(click(2.0, 0.5), id = "e-bad"))
        h.send(inputEnvelope(Json.obj("kind" to Json.str("nope")), id = "e-bad2"))
        val errs = h.transport.envelopes(MessageType.ERROR)
        assertEquals(listOf("e-bad", "e-bad2"), errs.map { it.payload.string("ref") })
        assertTrue(errs.all { it.payload.string("code") == "INVALID_ACTION" })
        assertTrue(h.nonRoot.dispatched.isEmpty())
    }

    @Test
    fun t13_inputCapabilityGateWithoutAccessibility() {
        val h = Harness(a11yEnabled = false)
        h.connect()
        assertEquals(BackendKind.NONROOT, h.manager.active)
        assertEquals(
            listOf(
                HostAction.PROBE_ROOT,
                HostAction.START_MEDIA_PROJECTION,
                HostAction.PROMPT_ENABLE_ACCESSIBILITY,
            ),
            h.observer.actions,
        )
        h.send(inviteEnvelope())
        val caps = Capabilities.fromJson(h.transport.lastOf(MessageType.SESSION_ACCEPT).payload.obj("capabilities")!!)
        assertTrue(caps.input.pointer.isEmpty())
        assertTrue(caps.input.keys.isEmpty())
        assertEquals(KeyInjection.NONE, caps.input.keyInjection)
        assertEquals(TextInjection.NONE, caps.input.text)

        h.send(openedEnvelope())
        h.send(inputEnvelope(text("hi"), id = "e-t"))
        h.send(inputEnvelope(key("Back"), id = "e-k"))
        h.send(inputEnvelope(click(), id = "e-p"))
        val errs = h.transport.envelopes(MessageType.ERROR)
        assertEquals(listOf("e-t", "e-k", "e-p"), errs.map { it.payload.string("ref") })
        assertEquals(
            listOf(
                "text injection is not supported by the active backend",
                "key 'Back' is not injectable by the active backend",
                "pointer 'click' is not supported by the active backend",
            ),
            errs.map { it.payload.string("message") },
        )
        assertTrue(errs.all { it.payload.string("code") == "UNSUPPORTED_ACTION" })
        assertTrue(h.nonRoot.dispatched.isEmpty())
    }

    @Test
    fun t14_inputCapabilityGateRejectsUnsupportedKeyFormsAndMove() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.send(
            inputEnvelope(
                Json.obj(
                    "kind" to Json.str("key"),
                    "code" to Json.str("DpadUp"),
                    "modifiers" to Json.arr(listOf(Json.str("ControlLeft"))),
                ),
                id = "e-m",
            ),
        )
        h.send(
            inputEnvelope(
                Json.obj("kind" to Json.str("key"), "code" to Json.str("DpadUp"), "action" to Json.str("down")),
                id = "e-d",
            ),
        )
        h.send(inputEnvelope(key("Menu"), id = "e-k"))
        h.send(
            inputEnvelope(
                Json.obj("kind" to Json.str("pointer.move"), "x" to Json.num(0.5), "y" to Json.num(0.5)),
                id = "e-p",
            ),
        )
        val errs = h.transport.envelopes(MessageType.ERROR)
        assertEquals(
            listOf(
                "key modifiers are not supported by the active backend",
                "only key action 'press' is supported by the active backend",
                "key 'Menu' is not injectable by the active backend",
                "pointer 'move' is not supported by the active backend",
            ),
            errs.map { it.payload.string("message") },
        )
        assertTrue(errs.all { it.payload.string("code") == "UNSUPPORTED_ACTION" })
        assertTrue(h.nonRoot.dispatched.isEmpty())
    }

    @Test
    fun t15_inputDispatchErrorIsReportedWithoutModeState() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        val modesBefore = h.transport.countOf(MessageType.MODE_STATE)
        h.nonRoot.dispatchError = ActionError(ErrorCode.ACTION_FAILED, "gesture rejected")
        h.send(inputEnvelope(text("x"), id = "e-f"))
        val err = h.transport.lastOf(MessageType.ERROR)
        assertEquals("ACTION_FAILED", err.payload.string("code"))
        assertEquals("gesture rejected", err.payload.string("message"))
        assertEquals("e-f", err.payload.string("ref"))
        assertEquals(modesBefore, h.transport.countOf(MessageType.MODE_STATE))
        assertEquals(BackendKind.NONROOT, h.manager.active)
    }

    @Test
    fun t16_rootThreeStrikesOnInputFailuresFallBackToNonroot() {
        val h = Harness(requested = Mode.ROOT, rootProbeAnswer = BackendProbe(true))
        h.connect()
        assertEquals(BackendKind.ROOT, h.manager.active)
        assertNull(h.manager.fallbackReason)
        assertEquals(listOf(Preset.BALANCED.spec), h.root.starts)
        assertTrue(h.nonRoot.starts.isEmpty())
        assertEquals(listOf(HostAction.PROBE_ROOT, HostAction.START_ROOT_CAPTURE), h.observer.actions)

        h.send(inviteEnvelope())
        val caps = Capabilities.fromJson(h.transport.lastOf(MessageType.SESSION_ACCEPT).payload.obj("capabilities")!!)
        assertEquals(BackendKind.ROOT, caps.backend.active)
        assertEquals(Mode.ROOT, caps.backend.requested)
        assertTrue(caps.backend.rootAvailable)
        assertNull(caps.backend.fallbackReason)
        assertEquals(CaptureBackendKind.ROOT_SCREENCAP, caps.capture.backend)
        assertEquals(15, caps.capture.maxFps)
        assertEquals(1280, caps.capture.maxLongEdge)
        assertEquals(InputAction.KEY_CODES.size, caps.input.keys.size)
        assertEquals(81, caps.input.keys.size)
        assertEquals(KeyInjection.ROOT_INPUT, caps.input.keyInjection)
        assertEquals(TextInjection.ROOT_INPUT, caps.input.text)

        h.send(openedEnvelope())
        val modesAtOpened = h.transport.countOf(MessageType.MODE_STATE)
        assertEquals(1, modesAtOpened)
        h.root.dispatchError = ActionError(ErrorCode.ACTION_FAILED, "input keyevent failed")

        h.send(inputEnvelope(key("Home"), id = "e-1"))
        assertEquals(1, h.manager.rootFailCount)
        assertEquals(1, h.transport.countOf(MessageType.ERROR))
        assertEquals(modesAtOpened, h.transport.countOf(MessageType.MODE_STATE))

        h.send(inputEnvelope(key("Home"), id = "e-2"))
        assertEquals(2, h.manager.rootFailCount)
        assertEquals(2, h.transport.countOf(MessageType.ERROR))
        assertEquals(modesAtOpened, h.transport.countOf(MessageType.MODE_STATE))

        val sendsBefore = h.transport.sentTexts.size
        h.send(inputEnvelope(key("Home"), id = "e-3"))
        assertEquals(BackendKind.NONROOT, h.manager.active)
        assertEquals(FallbackReason.ROOT_COMMAND_FAILED, h.manager.fallbackReason)
        assertEquals(0, h.manager.rootFailCount)
        val tail = h.transport.envelopes().drop(sendsBefore).map { it.type }
        assertEquals(listOf(MessageType.ERROR, MessageType.MODE_STATE), tail)
        val ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("h-reply", ms.id)
        assertEquals("root", ms.payload.string("requested"))
        assertEquals("nonroot", ms.payload.string("active"))
        assertEquals(false, ms.payload.bool("root_available")!!)
        assertEquals("root_command_failed", ms.payload.string("fallback_reason"))
        assertEquals(1, h.root.stops.size)
        assertTrue(h.observer.actions.contains(HostAction.STOP_ROOT_CAPTURE))
        assertTrue(h.observer.actions.contains(HostAction.START_MEDIA_PROJECTION))

        // the shell starts the non-root capture; frames now come from the non-root backend
        h.runPendingShell()
        assertEquals(listOf(Preset.BALANCED.spec), h.nonRoot.starts)
        h.sched.advance(16)
        assertEquals(1, h.transport.sentBinary.size)
        assertEquals(64, FrameHeader.decode(h.transport.sentBinary[0]).width)
    }

    @Test
    fun t17_rootThreeStrikesOnCaptureFailuresFallBackToNonroot() {
        val h = Harness(requested = Mode.ROOT, rootProbeAnswer = BackendProbe(true))
        h.connect()
        h.root.captureError =
            BackendError("root_command_failed", "screencap failed", FallbackReason.ROOT_COMMAND_FAILED.wire)
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        val modesAtOpened = h.transport.countOf(MessageType.MODE_STATE)
        assertEquals(1, modesAtOpened)

        h.sched.advance(83) // root capture cadence is 1000 / 15 = 66 ms
        assertEquals(1, h.manager.rootFailCount)
        assertTrue(h.transport.sentBinary.isEmpty())
        assertEquals(modesAtOpened, h.transport.countOf(MessageType.MODE_STATE))

        h.sched.advance(83)
        assertEquals(2, h.manager.rootFailCount)
        assertEquals(modesAtOpened, h.transport.countOf(MessageType.MODE_STATE))

        h.sched.advance(83)
        assertEquals(BackendKind.NONROOT, h.manager.active)
        assertEquals(FallbackReason.ROOT_COMMAND_FAILED, h.manager.fallbackReason)
        assertEquals(0, h.manager.rootFailCount)
        assertEquals(modesAtOpened + 1, h.transport.countOf(MessageType.MODE_STATE))
        val ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertNull(ms.id)
        assertEquals("root", ms.payload.string("requested"))
        assertEquals("nonroot", ms.payload.string("active"))
        assertEquals(false, ms.payload.bool("root_available")!!)
        assertEquals("root_command_failed", ms.payload.string("fallback_reason"))
        assertTrue(h.observer.actions.contains(HostAction.STOP_ROOT_CAPTURE))
        assertTrue(h.observer.actions.contains(HostAction.START_MEDIA_PROJECTION))
        assertEquals(1, h.root.stops.size)
        assertEquals(0, h.transport.countOf(MessageType.ERROR))
        assertTrue(h.transport.sentBinary.isEmpty())

        h.runPendingShell()
        assertEquals(listOf(Preset.BALANCED.spec), h.nonRoot.starts)
        h.sched.advance(16)
        assertEquals(1, h.transport.sentBinary.size)
        val header = FrameHeader.decode(h.transport.sentBinary[0])
        assertEquals(1L, header.seq)
        assertEquals(64, header.width)
        assertEquals(1, h.observer.streamStates.size)
    }

    @Test
    fun t18_autoFallsBackToNonrootWhenRootNotGranted() {
        val h = Harness(rootProbeAnswer = BackendProbe(false, FallbackReason.ROOT_NOT_GRANTED))
        h.connect()
        assertEquals(0, h.root.probed.size) // probing is a shell HostAction (PROBE_ROOT); core never calls root.probe()
        assertEquals(BackendKind.NONROOT, h.manager.active)
        assertEquals(FallbackReason.ROOT_NOT_GRANTED, h.manager.fallbackReason)
        assertEquals(false, h.manager.rootAvailable)
        assertEquals(listOf(HostAction.PROBE_ROOT, HostAction.START_MEDIA_PROJECTION), h.observer.actions)
        assertEquals(listOf(Preset.BALANCED.spec), h.nonRoot.starts)
        assertTrue(h.observer.streamStates.isEmpty())
        assertTrue(h.observer.sessions.isEmpty())
    }

    @Test
    fun t19_autoKeepsProbeReasonRootUnsupported() {
        val h = Harness(rootProbeAnswer = BackendProbe(false, FallbackReason.ROOT_UNSUPPORTED))
        h.connect()
        assertEquals(BackendKind.NONROOT, h.manager.active)
        assertEquals(FallbackReason.ROOT_UNSUPPORTED, h.manager.fallbackReason)
        h.send(inviteEnvelope())
        val caps = Capabilities.fromJson(h.transport.lastOf(MessageType.SESSION_ACCEPT).payload.obj("capabilities")!!)
        assertEquals(FallbackReason.ROOT_UNSUPPORTED, caps.backend.fallbackReason)
    }

    @Test
    fun t20_probePendingBlocksSessionUntilResolved() {
        val h = Harness()
        h.start()
        h.helloOk()
        assertEquals(BackendKind.NONE, h.manager.active)
        assertNull(h.manager.rootAvailable)
        assertEquals(listOf(HostAction.PROBE_ROOT), h.observer.actions)
        h.send(inviteEnvelope())
        assertEquals("unsupported", h.transport.lastOf(MessageType.SESSION_REJECT).payload.string("reason"))
        assertFalse(h.manager.inSession)
        assertNull(h.agent.sessionId())

        h.runPendingShell()
        assertEquals(BackendKind.NONROOT, h.manager.active)
        h.send(inviteEnvelope())
        assertEquals(SESSION_ID, h.agent.sessionId())
        assertEquals(1, h.transport.countOf(MessageType.SESSION_ACCEPT))
    }

    @Test
    fun t21_nonrootWithoutProjectionStaysNoneAndRequestsConsent() {
        val h = Harness(requested = Mode.NONROOT, projectionAuthorized = false)
        h.connect()
        assertEquals(BackendKind.NONE, h.manager.active)
        assertEquals(FallbackReason.NONROOT_PERMISSION_MISSING, h.manager.fallbackReason)
        assertEquals(listOf(HostAction.REQUEST_CAPTURE_CONSENT), h.observer.actions)
        h.send(inviteEnvelope())
        assertEquals("unsupported", h.transport.lastOf(MessageType.SESSION_REJECT).payload.string("reason"))

        h.agent.handleBackendEvent(BackendEvent.ProjectionGranted)
        assertEquals(BackendKind.NONROOT, h.manager.active)
        assertNull(h.manager.fallbackReason)
        assertTrue(h.observer.actions.contains(HostAction.START_MEDIA_PROJECTION))
        h.send(inviteEnvelope())
        val caps = Capabilities.fromJson(h.transport.lastOf(MessageType.SESSION_ACCEPT).payload.obj("capabilities")!!)
        assertEquals(BackendKind.NONROOT, caps.backend.active)
        assertEquals(Mode.NONROOT, caps.backend.requested)
        assertNull(caps.backend.fallbackReason)
    }

    @Test
    fun t22_modeGetAndModeSetNoopAnswerWithModeState() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        val base = h.transport.countOf(MessageType.MODE_STATE)
        h.send(modeGetEnvelope())
        assertEquals(base + 1, h.transport.countOf(MessageType.MODE_STATE))
        var ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("h-reply", ms.id)
        assertEquals("auto", ms.payload.string("requested"))
        assertEquals("nonroot", ms.payload.string("active"))

        h.send(modeSetEnvelope("auto"))
        assertEquals(base + 2, h.transport.countOf(MessageType.MODE_STATE))
        ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("h-reply", ms.id)
        assertEquals("auto", ms.payload.string("requested"))
        assertEquals(0, h.transport.countOf(MessageType.ERROR))
    }

    @Test
    fun t23_modeSetInvalidOrForbidden() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        val base = h.transport.countOf(MessageType.MODE_STATE)

        h.send(modeSetEnvelope("turbo", id = "e-1"))
        val err1 = h.transport.lastOf(MessageType.ERROR)
        assertEquals("INVALID_ACTION", err1.payload.string("code"))
        assertEquals("mode 'turbo' is not accepted", err1.payload.string("message"))
        assertEquals("e-1", err1.payload.string("ref"))
        assertEquals(base + 1, h.transport.countOf(MessageType.MODE_STATE))

        h.send(modeSetEnvelope(null, id = "e-2"))
        val err2 = h.transport.lastOf(MessageType.ERROR)
        assertEquals("INVALID_ACTION", err2.payload.string("code"))
        assertEquals("mode.set requires 'mode' (auto|root|nonroot)", err2.payload.string("message"))
        assertEquals("e-2", err2.payload.string("ref"))
        assertEquals(base + 2, h.transport.countOf(MessageType.MODE_STATE))
        assertEquals("nonroot", h.transport.lastOf(MessageType.MODE_STATE).payload.string("active"))

        val h2 = Harness(remoteSwitchAllowed = false)
        h2.connect()
        h2.send(inviteEnvelope())
        h2.send(openedEnvelope())
        h2.send(modeSetEnvelope("nonroot", id = "e-3"))
        val err3 = h2.transport.lastOf(MessageType.ERROR)
        assertEquals("FORBIDDEN", err3.payload.string("code"))
        assertEquals("remote mode switching is disabled on this host", err3.payload.string("message"))
        assertEquals("e-3", err3.payload.string("ref"))
        val ms = h2.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("h-reply", ms.id)
        assertEquals(false, ms.payload.bool("remote_switch_allowed")!!)
        assertEquals("auto", ms.payload.string("requested"))
        assertEquals("nonroot", ms.payload.string("active"))
    }

    @Test
    fun t24_modeSetSwitchesBetweenRootAndNonroot() {
        val h = Harness(requested = Mode.AUTO, rootProbeAnswer = BackendProbe(true))
        h.connect()
        assertEquals(BackendKind.ROOT, h.manager.active)
        h.send(inviteEnvelope())
        h.send(openedEnvelope())

        // AUTO(root) → ROOT: stays on root, no probe, no restart
        h.send(modeSetEnvelope("root", id = "e-1"))
        var ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("h-reply", ms.id)
        assertEquals("root", ms.payload.string("requested"))
        assertEquals("root", ms.payload.string("active"))
        assertEquals(1, h.root.starts.size)

        // ROOT → NONROOT: root capture stops, MediaProjection starts
        h.send(modeSetEnvelope("nonroot", id = "e-2"))
        ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("h-reply", ms.id)
        assertEquals("nonroot", ms.payload.string("requested"))
        assertEquals("nonroot", ms.payload.string("active"))
        assertEquals(true, ms.payload.bool("root_available")!!)
        assertNull(ms.payload.string("fallback_reason"))
        assertEquals(1, h.root.stops.size)
        assertTrue(h.observer.actions.contains(HostAction.STOP_ROOT_CAPTURE))
        assertTrue(h.observer.actions.contains(HostAction.START_MEDIA_PROJECTION))
        assertEquals(0, h.transport.countOf(MessageType.ERROR))

        h.runPendingShell()
        assertEquals(listOf(Preset.BALANCED.spec), h.nonRoot.starts)
        h.sched.advance(16)
        assertEquals(1, h.transport.sentBinary.size)
        assertEquals(64, FrameHeader.decode(h.transport.sentBinary[0]).width)
    }

    @Test
    fun t25_modeSetRootFromNonrootReprobesAndFallsBack() {
        val h = Harness(rootProbeAnswer = BackendProbe(false, FallbackReason.ROOT_NOT_GRANTED))
        h.connect()
        assertEquals(BackendKind.NONROOT, h.manager.active)
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        val actionsBefore = h.observer.actions.size
        h.send(modeSetEnvelope("root", id = "e-r"))
        var ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("h-reply", ms.id)
        assertEquals("root", ms.payload.string("requested"))
        assertEquals("none", ms.payload.string("active"))
        assertEquals(false, ms.payload.bool("root_available")!!)
        assertNull(ms.payload.string("fallback_reason"))
        val pending = h.observer.actions.drop(actionsBefore)
        assertEquals(listOf(HostAction.RELEASE_MEDIA_PROJECTION, HostAction.PROBE_ROOT), pending)
        assertEquals(1, h.nonRoot.stops.size)

        // the shell probes again and fails: consent is requested again, requested stays root
        h.runPendingShell()
        ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("root", ms.payload.string("requested"))
        assertEquals("none", ms.payload.string("active"))
        assertEquals("root_not_granted", ms.payload.string("fallback_reason"))
        assertEquals(false, ms.payload.bool("root_available")!!)
        assertTrue(h.observer.actions.contains(HostAction.REQUEST_CAPTURE_CONSENT))
        assertEquals(0, h.transport.countOf(MessageType.ERROR))
    }

    @Test
    fun t26_sessionClosedStopsCaptureAndAllowsNewInvite() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.sched.advance(16)
        assertEquals(1, h.transport.sentBinary.size)

        h.send(closedEnvelope())
        assertNull(h.agent.sessionId())
        assertFalse(h.agent.isSessionActive())
        assertFalse(h.manager.inSession)
        assertEquals(listOf(true to SESSION_ID, false to SESSION_ID), h.observer.sessions)
        h.sched.advance(1_000)
        assertEquals(1, h.transport.sentBinary.size)

        // a new invite is accepted again
        h.send(inviteEnvelope(sessionId = "ses_2222222222222222"))
        assertEquals("ses_2222222222222222", h.agent.sessionId())
        assertEquals("ses_2222222222222222", h.transport.lastOf(MessageType.SESSION_ACCEPT).sessionId)

        // session.closed for another session is ignored
        val textsBefore = h.transport.sentTexts.size
        h.send(closedEnvelope(sessionId = "ses_other"))
        assertEquals(textsBefore, h.transport.sentTexts.size)
        assertEquals("ses_2222222222222222", h.agent.sessionId())
        assertTrue(h.manager.inSession)
    }

    @Test
    fun t27_disconnectEndsSessionAndReconnectDoesNotResume() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.sched.advance(16)
        assertEquals(1, h.transport.sentBinary.size)

        h.transport.serverClose(1011, "relay restart")
        assertNull(h.agent.sessionId())
        assertFalse(h.agent.isSessionActive())
        assertFalse(h.manager.inSession)
        assertEquals(listOf(true to SESSION_ID, false to SESSION_ID), h.observer.sessions)
        assertEquals(ProtocolClient.State.RECONNECT_WAIT, h.agent.client.state)

        // backoff for attempt 0 is 0.5 s ±20 % → 400..600 ms
        h.sched.advance(1_000)
        assertEquals(2, h.transports.size)
        val t2 = h.transports[1]
        assertEquals(URL, t2.connectedUrl)
        assertEquals(1, t2.envelopes(MessageType.HELLO).size)
        t2.receiveText(HELLO_OK)
        assertTrue(h.agent.client.isReady)
        assertNull(h.agent.sessionId())
        assertFalse(h.agent.isSessionActive())
        h.sched.advance(2_000)
        assertTrue(t2.sentBinary.isEmpty())
        assertEquals(0, t2.countOf(MessageType.STREAM_STATE))
    }

    @Test
    fun t28_fatalCloseReportsFatalAndStopsReconnecting() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.transport.serverClose(CloseCode.AUTH_FAILED, "auth failed")
        assertEquals(ProtocolClient.State.CLOSED, h.agent.client.state)
        assertEquals(listOf(ErrorCode.AUTH_FAILED), h.observer.fatals.map { it.code })
        assertNull(h.agent.sessionId())
        assertFalse(h.manager.inSession)
        h.sched.advance(30_000)
        assertEquals(1, h.transports.size)
        assertEquals(ProtocolClient.State.CLOSED, h.agent.client.state)
    }

    @Test
    fun t29_stopClosesSocketAndIsIdempotent() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.sched.advance(16)
        h.agent.stop()
        assertEquals(CloseCode.NORMAL, h.transport.closedWith!!.first)
        assertEquals(ProtocolClient.State.CLOSED, h.agent.client.state)
        assertNull(h.agent.sessionId())
        assertFalse(h.agent.isSessionActive())
        assertFalse(h.manager.inSession)
        assertEquals(listOf(true to SESSION_ID, false to SESSION_ID), h.observer.sessions)

        val sentBefore = h.transport.sentTexts.size
        val framesBefore = h.transport.sentBinary.size
        h.agent.stop()
        h.sched.advance(10_000)
        assertEquals(sentBefore, h.transport.sentTexts.size)
        assertEquals(framesBefore, h.transport.sentBinary.size)
        assertEquals(1, h.transports.size)
    }

    @Test
    fun t30_unknownTypeIsUnsupportedAndControllerBoundIgnored() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        val before = h.transport.sentTexts.size
        h.send(Envelope(type = MessageType.MODE_STATE, id = "e-c", sessionId = SESSION_ID))
        h.send(Envelope(type = MessageType.SESSION_ACCEPT, id = "e-c2", sessionId = SESSION_ID))
        h.send(Envelope(type = MessageType.STREAM_STATE, id = "e-c3", sessionId = SESSION_ID))
        h.send(Envelope(type = MessageType.SESSION_REQUEST, id = "e-c4"))
        h.send(Envelope(type = MessageType.SESSION_CLOSE, id = "e-c5", sessionId = SESSION_ID))
        h.send(Envelope(type = MessageType.SESSION_REJECT, id = "e-c6", sessionId = SESSION_ID))
        assertEquals(before, h.transport.sentTexts.size)

        h.send(Envelope(type = "session.ping", id = "e-u", sessionId = SESSION_ID))
        val err = h.transport.lastOf(MessageType.ERROR)
        assertEquals("UNSUPPORTED_TYPE", err.payload.string("code"))
        assertEquals("message type 'session.ping' is not handled by a host", err.payload.string("message"))
        assertEquals("e-u", err.payload.string("ref"))
    }

    @Test
    fun t31_projectionStoppedInSessionClosesSession() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.sched.advance(16)
        val sendsBefore = h.transport.sentTexts.size
        val outcome = h.agent.handleBackendEvent(BackendEvent.ProjectionStopped)
        assertEquals("backend_lost", outcome.sessionCloseReason)
        val types = h.transport.envelopes().drop(sendsBefore).map { it.type }
        assertEquals(listOf(MessageType.MODE_STATE, MessageType.SESSION_CLOSE), types)

        val ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertNull(ms.id)
        assertEquals("auto", ms.payload.string("requested"))
        assertEquals("none", ms.payload.string("active"))
        assertEquals("nonroot_permission_missing", ms.payload.string("fallback_reason"))
        assertEquals(false, ms.payload.bool("root_available")!!)

        val close = h.transport.lastOf(MessageType.SESSION_CLOSE)
        assertEquals(SESSION_ID, close.sessionId)
        assertEquals("backend_lost", close.payload.string("reason"))
        assertNull(h.agent.sessionId())
        assertFalse(h.agent.isSessionActive())
        assertFalse(h.manager.inSession)
        assertEquals(listOf(true to SESSION_ID, false to SESSION_ID), h.observer.sessions)
        assertEquals(BackendKind.NONE, h.manager.active)
        assertEquals(FallbackReason.NONROOT_PERMISSION_MISSING, h.manager.fallbackReason)

        val frames = h.transport.sentBinary.size
        h.sched.advance(1_000)
        assertEquals(frames, h.transport.sentBinary.size)
    }

    @Test
    fun t32_startCaptureFailureInSessionClosesSession() {
        val h = Harness(requested = Mode.NONROOT)
        h.connect()
        assertEquals(BackendKind.NONROOT, h.manager.active)
        assertEquals(listOf(Preset.BALANCED.spec), h.nonRoot.starts)
        h.send(inviteEnvelope())
        assertEquals(SESSION_ID, h.agent.sessionId())

        h.nonRoot.startError =
            BackendError("nonroot_permission_missing", "projection revoked", FallbackReason.NONROOT_PERMISSION_MISSING.wire)
        val outcome = h.agent.startActiveCapture()
        assertEquals("backend_lost", outcome?.sessionCloseReason)
        val close = h.transport.lastOf(MessageType.SESSION_CLOSE)
        assertEquals("backend_lost", close.payload.string("reason"))
        assertEquals(SESSION_ID, close.sessionId)
        val ms = h.transport.lastOf(MessageType.MODE_STATE)
        assertEquals("nonroot", ms.payload.string("requested"))
        assertEquals("none", ms.payload.string("active"))
        assertEquals("nonroot_permission_missing", ms.payload.string("fallback_reason"))
        assertNull(h.agent.sessionId())
        assertFalse(h.manager.inSession)
        assertEquals(BackendKind.NONE, h.manager.active)
        assertEquals(FallbackReason.NONROOT_PERMISSION_MISSING, h.manager.fallbackReason)
    }

    @Test
    fun t33_adaptiveStepDownBalancedToLowAndFloor() {
        val exec = ManualExecutor()
        val h = Harness(executor = exec)
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        // opened at t=1000, balanced = 60 fps → tick every 16 ms.
        // One frame every 250 ms: the ticks in between are dropped, 1 frame is sent.
        repeat(12) { h.sched.advance(250); exec.runNext() }
        assertEquals(12, h.transport.sentBinary.size)
        var ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals("low", ss.payload.string("preset"))
        assertEquals(30, ss.payload.int("fps"))
        assertEquals(640, ss.payload.int("long_edge"))
        assertEquals(50, ss.payload.int("quality"))
        assertEquals(4.0, ss.payload.double("actual_fps")!!, 1e-9)
        assertEquals("stepdown", ss.payload.string("adaptive"))
        assertEquals(12L, ss.payload.long("frame_seq")!!)
        assertTrue(ss.payload.long("dropped")!! >= 12L)

        // at low (30 fps): 30 → 6 → 4 (floor)
        repeat(6) { h.sched.advance(500); exec.runNext() }
        ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals("low", ss.payload.string("preset"))
        assertEquals(6, ss.payload.int("fps"))
        assertEquals(640, ss.payload.int("long_edge"))
        assertEquals("stepdown", ss.payload.string("adaptive"))

        repeat(6) { h.sched.advance(500); exec.runNext() }
        ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals("low", ss.payload.string("preset"))
        assertEquals(4, ss.payload.int("fps"))
        assertEquals("stepdown", ss.payload.string("adaptive"))

        // at the floor (low / 4 fps) the spec stays put
        repeat(6) { h.sched.advance(500); exec.runNext() }
        ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals("low", ss.payload.string("preset"))
        assertEquals(4, ss.payload.int("fps"))
        assertEquals(640, ss.payload.int("long_edge"))
        assertEquals(50, ss.payload.int("quality"))
        assertEquals("stepdown", ss.payload.string("adaptive"))
        assertEquals(30, h.transport.sentBinary.size)
        assertTrue(h.transport.countOf(MessageType.STREAM_STATE) >= 8)
        assertEquals(0, h.transport.countOf(MessageType.ERROR))
    }

    @Test
    fun t34_framesDroppedWhileCaptureInFlight() {
        val exec = ManualExecutor()
        val h = Harness(executor = exec)
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        h.sched.advance(300) // ticks every 16 ms → one enqueued, the rest dropped
        assertEquals(1, exec.size)
        assertTrue(h.transport.sentBinary.isEmpty())
        assertTrue(exec.runNext())
        assertEquals(1, h.transport.sentBinary.size)
        assertEquals(1L, FrameHeader.decode(h.transport.sentBinary[0]).seq)

        h.sched.advance(100) // next ticks → enqueued again
        assertEquals(1, exec.size)
        assertTrue(exec.runNext())
        assertEquals(2, h.transport.sentBinary.size)
        assertEquals(2L, FrameHeader.decode(h.transport.sentBinary[1]).seq)
        assertEquals(0, exec.size)
    }

    @Test
    fun t35_streamConfigureClampsAndRestartsCadence() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())

        h.send(
            streamConfigureEnvelope(
                Json.obj(
                    "preset" to Json.str("high"),
                    "fps" to Json.num(60),
                    "long_edge" to Json.num(5000),
                    "quality" to Json.num(99),
                ),
                id = "e-sc",
            ),
        )
        var ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals("h-reply", ss.id)
        assertEquals("custom", ss.payload.string("preset"))
        assertEquals(60, ss.payload.int("fps"))
        assertEquals(1920, ss.payload.int("long_edge"))
        assertEquals(85, ss.payload.int("quality"))
        assertEquals(25000, ss.payload.int("max_bitrate_kbps"))
        assertEquals("none", ss.payload.string("adaptive"))
        assertEquals(StreamSpec("custom", 1920, 60, 85, 25000), h.agent.currentStreamSpec())
        assertEquals(StreamSpec("custom", 1920, 60, 85, 25000), h.nonRoot.configures.last())

        // cadence is now 1000 / 60 = 16 ms
        h.sched.advance(16)
        assertEquals(1, h.transport.sentBinary.size)

        // preset-only configure keeps the preset name
        h.send(streamConfigureEnvelope(Json.obj("preset" to Json.str("low")), id = "e-sc2"))
        ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals("h-reply", ss.id)
        assertEquals("low", ss.payload.string("preset"))
        assertEquals(30, ss.payload.int("fps"))
        assertEquals(640, ss.payload.int("long_edge"))
        assertEquals(50, ss.payload.int("quality"))
        assertEquals(4000, ss.payload.int("max_bitrate_kbps"))
        assertEquals(Preset.LOW.spec, h.agent.currentStreamSpec())

        // unknown preset → INVALID_REQUEST
        h.send(streamConfigureEnvelope(Json.obj("preset" to Json.str("ultra")), id = "e-sc3"))
        var err = h.transport.lastOf(MessageType.ERROR)
        assertEquals("INVALID_REQUEST", err.payload.string("code"))
        assertEquals("unknown stream preset: ultra", err.payload.string("message"))
        assertEquals("e-sc3", err.payload.string("ref"))

        // wrong field type → INVALID_REQUEST
        h.send(streamConfigureEnvelope(Json.obj("fps" to Json.str("fast")), id = "e-sc4"))
        err = h.transport.lastOf(MessageType.ERROR)
        assertEquals("INVALID_REQUEST", err.payload.string("code"))
        assertEquals("stream.fps must be an integer", err.payload.string("message"))
        assertEquals("e-sc4", err.payload.string("ref"))
        assertEquals(Preset.LOW.spec, h.agent.currentStreamSpec())
    }

    @Test
    fun t37_bitrateBudgetReencodesOnceThenDropsOversizeFrames() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        // balanced @ 60 fps with a 1 kbps budget → 1*1000/8/60 = 2 bytes per frame
        h.send(streamConfigureEnvelope(Json.obj("fps" to Json.num(60), "max_bitrate_kbps" to Json.num(1)), id = "e-br"))
        assertEquals(1, h.agent.currentStreamSpec().maxBitrateKbps)
        assertEquals("custom", h.agent.currentStreamSpec().preset)

        // re-encode returns nothing usable → the 7-byte frame is dropped, one retry per frame at quality 45
        h.nonRoot.reencodeResult = null
        h.sched.advance(1_016)
        assertEquals(0, h.transport.sentBinary.size)
        assertTrue(h.nonRoot.reencodeCalls.isNotEmpty())
        assertTrue(h.nonRoot.reencodeCalls.all { it == (45 to JPEG.size) })
        var ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals(1, ss.payload.int("max_bitrate_kbps"))
        assertTrue(ss.payload.long("dropped")!! >= 60L)
        assertEquals(0L, ss.payload.long("frame_seq")!!)

        // a re-encoded frame within the 1.5x allowance (2 bytes * 1.5 = 3) is sent
        h.nonRoot.reencodeResult = EncodedFrame(64, 32, byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0xD9.toByte()))
        h.nonRoot.reencodeCalls.clear()
        h.sched.advance(16)
        assertEquals(1, h.transport.sentBinary.size)
        assertEquals(listOf(45 to JPEG.size), h.nonRoot.reencodeCalls)
    }

    @Test
    fun t38_actualKbpsReportsRecentSendRate() {
        val h = Harness()
        h.connect()
        h.send(inviteEnvelope())
        h.send(openedEnvelope())
        // balanced: 12000 kbps @ 60 fps → 25000 bytes per frame; the 7-byte fake frame is never trimmed
        // 1 016 ms: one tick past the 1 s stream.state push interval (ticks land at 16 ms cadence)
        h.sched.advance(1_016)
        assertTrue(h.nonRoot.reencodeCalls.isEmpty())
        assertTrue(h.transport.sentBinary.size >= 60)
        val ss = h.transport.lastOf(MessageType.STREAM_STATE)
        assertEquals(12000, ss.payload.int("max_bitrate_kbps"))
        assertTrue(ss.payload.int("actual_kbps")!! > 0)
        assertEquals(0L, ss.payload.long("dropped")!!)
    }

    @Test
    fun t36_rootCapabilityCoversAllProtocolKeys() {
        val h = Harness(requested = Mode.ROOT, rootProbeAnswer = BackendProbe(true))
        h.connect()
        h.send(inviteEnvelope())
        val caps = Capabilities.fromJson(h.transport.lastOf(MessageType.SESSION_ACCEPT).payload.obj("capabilities")!!)
        assertEquals(InputAction.KEY_CODES, caps.input.keys)
        h.send(openedEnvelope())
        h.send(inputEnvelope(key("Insert"), id = "e-1"))
        h.send(inputEnvelope(key("F12"), id = "e-2"))
        h.send(inputEnvelope(key("KeyA"), id = "e-2b"))
        h.send(inputEnvelope(click(), id = "e-3"))
        assertEquals(
            listOf<InputAction>(
                InputAction.Key("Insert"),
                InputAction.Key("F12"),
                InputAction.Key("KeyA"),
                InputAction.PointerClick(0.5, 0.25),
            ),
            h.root.dispatched,
        )
        assertEquals(0, h.transport.countOf(MessageType.ERROR))
    }

    companion object {
        private const val URL = "ws://relay.test:27183/ws"
        private const val DEVICE_ID = "dev_0123456789abcdef"
        private const val TOKEN = "tok_test"
        private const val SESSION_ID = "ses_0123456789abcdef"
        private const val CONTROLLER_ID = "ctl_0123456789abcdef"

        private val JPEG = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 1, 2, 3, 0xFF.toByte(), 0xD9.toByte())

        private const val HELLO_OK =
            "{\"type\":\"hello.ok\",\"ts\":1700000000000,\"payload\":{\"proto\":1,\"role\":\"host\"," +
                "\"device_id\":\"dev_0123456789abcdef\",\"server_time\":1700000000000,\"limits\":{" +
                "\"hello_timeout_ms\":5000,\"heartbeat_interval_ms\":10000,\"heartbeat_timeout_ms\":30000," +
                "\"invite_timeout_ms\":30000,\"max_control_bytes\":65536,\"max_frame_bytes\":524288," +
                "\"max_input_msg_per_sec\":60}}}"
    }
}
