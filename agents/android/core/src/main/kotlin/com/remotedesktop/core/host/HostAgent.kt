package com.remotedesktop.core.host

import com.remotedesktop.core.backend.BackendEvent
import com.remotedesktop.core.backend.BackendManager
import com.remotedesktop.core.backend.EncodedFrame
import com.remotedesktop.core.backend.HostAction
import com.remotedesktop.core.backend.Outcome
import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.AdaptivePolicy
import com.remotedesktop.core.protocol.BackendError
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.Envelope
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FrameCodec
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.MessageType
import com.remotedesktop.core.protocol.Messages
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.SessionClosed
import com.remotedesktop.core.protocol.SessionInvite
import com.remotedesktop.core.protocol.SessionOpened
import com.remotedesktop.core.protocol.StreamSpec
import com.remotedesktop.core.protocol.StreamState
import com.remotedesktop.core.ws.ProtocolClient
import com.remotedesktop.core.ws.Scheduler
import com.remotedesktop.core.ws.Transport
import java.util.concurrent.Executor
import java.util.concurrent.Executors

/**
 * Host-side session orchestration for an Android phone (PROTOCOL §5.1, §5.4, §8, §9, §10, §11.3).
 *
 * Glue between [ProtocolClient] (transport + handshake + heartbeat) and [BackendManager]
 * (auto/root/nonroot state machine, capture and input backends):
 *
 *  - `session.invite`: reject `busy` when already in a session; reject `unsupported` when
 *    [com.remotedesktop.core.protocol.Capabilities.hasCaptureBackend] is false; otherwise
 *    clamp the requested preset, configure the backend and reply `session.accept`
 *    (capabilities + effective stream spec). The state machine gets `StartSession` so a
 *    later backend failure can emit `mode.state` + `session.close{backend_lost}`.
 *  - `session.opened`: mark ACTIVE, reset frame counters, push the first `stream.state` and
 *    `mode.state`, and start the capture loop.
 *  - `input`: validate → capability gate → backend dispatch; every failure is answered with
 *    `error{ref = triggering id}`. `ACTION_FAILED` on the root backend feeds the 3-strike
 *    fallback in the state machine.
 *  - `mode.get` / `mode.set`: answered with `mode.state`; remote switch obeys
 *    `remote_switch_allowed` (FORBIDDEN + `mode.state`).
 *  - `stream.configure`: apply, clamp, restart the capture cadence, reply `stream.state`.
 *  - capture loop: one frame per `1000 / fps` ms; JPEG → 24-byte header via [FrameCodec];
 *    frames are dropped (and counted) while a capture is still in flight; `stream.state` is
 *    pushed at most once per second; adaptive step-down (PROTOCOL §9) steps the spec down
 *    when the 3 s actual fps is below 60 % of target.
 *  - backend events: [handleBackendEvent] routes shell results (root probe, consent,
 *    permission changes, …) through the state machine and emits the resulting
 *    `mode.state` / `session.close`.
 *
 * Threading: all shared state is guarded by one lock; every outbound [ProtocolClient] call
 * happens *outside* that lock (the client invokes listeners while holding its own lock, so
 * calling back into it under ours would invert the lock order). Capture work runs on
 * [captureExecutor]; the loop ticker runs on [scheduler].
 */
class HostAgent(
    private val backend: BackendManager,
    transportFactory: () -> Transport,
    private val scheduler: Scheduler,
    private val clock: () -> Long = { System.currentTimeMillis() },
    private val captureExecutor: Executor = defaultCaptureExecutor(),
    private val observer: Observer? = null,
) : ProtocolClient.Listener {

    data class Config(
        val url: String,
        val deviceId: String,
        val token: String,
        val clientName: String,
        val platform: HostPlatform = HostPlatform.ANDROID_PHONE,
        val version: String? = null,
    )

    /** Optional shell-facing callbacks (UI / service). All calls happen outside the agent lock. */
    interface Observer {
        /** Shell-side state-machine actions the host must still perform (see [HostAgent] kdoc). */
        fun onHostAction(action: HostAction) {}

        /** A session became ACTIVE (`active = true`) or ended (`active = false`). */
        fun onSession(active: Boolean, sessionId: String?) {}

        /** `stream.state` was emitted (initial, reply, periodic or adaptive step-down). */
        fun onStreamState(state: StreamState) {}

        /** Fatal protocol error — the client stopped and will not reconnect. */
        fun onFatal(error: ProtocolException) {}

        /** Non-fatal protocol error (e.g. INVALID_FRAME, rate limit, malformed control message). */
        fun onProtocolError(error: ProtocolException) {}
    }

    private class Effects {
        val sends = ArrayList<Envelope>(4)
        val actions = ArrayList<HostAction>(4)
        var sessionEvent: Pair<Boolean, String?>? = null
        var streamState: StreamState? = null
        var fatal: ProtocolException? = null
        var protocolError: ProtocolException? = null
    }

    private val stateLock = Any()

    val client: ProtocolClient = ProtocolClient(transportFactory, this, scheduler, clock)

    @Volatile
    private var sessionId: String? = null

    @Volatile
    private var sessionActive: Boolean = false

    private var streamSpec: StreamSpec = Preset.BALANCED.spec
    private var frameSeq: Long = 0L
    private var dropped: Long = 0L
    private var adaptive: String = "none"
    private var actualFps: Double = 0.0
    private var actualKbps: Int = 0
    private val sentTimes = ArrayDeque<Long>()
    private val byteTimes = ArrayDeque<Long>()
    private val byteSizes = ArrayDeque<Long>()
    private var streamStartedAt: Long = 0L
    private var lastStreamStateAt: Long = 0L
    private var lastAdaptiveCheckAt: Long = 0L

    private var captureRunning = false
    private var captureGen = 0
    private var captureTask: com.remotedesktop.core.ws.Cancellable? = null
    private var frameInFlight = false

    // ---- public API ---------------------------------------------------------------------

    /** Start connecting (and keep reconnecting until [stop] or a fatal auth error). */
    fun start(config: Config) {
        // Kick off the first backend resolution (root probe in auto/root, consent request in
        // nonroot). No session exists yet, so only shell actions can come out of this.
        val effects = Effects()
        synchronized(stateLock) {
            applyOutcomeLocked(backend.handle(BackendEvent.Startup), effects)
        }
        flush(effects)
        client.connect(
            ProtocolClient.Config(
                url = config.url,
                deviceId = config.deviceId,
                token = config.token,
                clientName = config.clientName,
                platform = config.platform,
                version = config.version,
            ),
        )
    }

    /** Stop streaming, close the socket and drop the session. Idempotent. */
    fun stop() {
        synchronized(stateLock) { stopCaptureLocked() }
        client.close("host stopped")
    }

    fun sessionId(): String? = sessionId

    fun isSessionActive(): Boolean = sessionActive

    fun currentStreamSpec(): StreamSpec = synchronized(stateLock) { streamSpec }

    /**
     * Shell → state machine. Routes [BackendEvent]s produced by the Android shell (root probe
     * result, projection consent, permission changes, …) and sends the resulting
     * `mode.state` / `session.close` envelopes.
     */
    fun handleBackendEvent(event: BackendEvent): Outcome {
        val effects = Effects()
        val outcome: Outcome
        synchronized(stateLock) {
            outcome = backend.handle(event)
            applyOutcomeLocked(outcome, effects)
        }
        flush(effects)
        return outcome
    }

    /**
     * Shell helper for the `START_ROOT_CAPTURE` / `START_MEDIA_PROJECTION` actions: starts the
     * currently active backend with the effective stream spec. A [BackendError] is routed
     * back into the state machine (`RootCmdFailed` / `ProjectionStopped`) and its resulting
     * `mode.state` / `session.close` are sent.
     */
    fun startActiveCapture(): Outcome? {
        val effects = Effects()
        var outcome: Outcome? = null
        synchronized(stateLock) {
            val b = backend.activeBackend()
            if (b != null) {
                try {
                    b.start(streamSpec)
                    // The active backend may have changed (root → nonroot fallback, mode.set):
                    // its capture.max_fps cap differs, so reschedule the loop at the new cadence.
                    restartCaptureLoopLocked()
                } catch (e: BackendError) {
                    outcome = backend.onBackendError(e)
                    outcome?.let { applyOutcomeLocked(it, effects) }
                }
            }
        }
        flush(effects)
        return outcome
    }

    // ---- ProtocolClient.Listener --------------------------------------------------------

    override fun onReady(limits: com.remotedesktop.core.protocol.HelloOk.Limits) {
        val effects = Effects()
        synchronized(stateLock) {
            // A new connection never resumes a session (PROTOCOL §5.4).
            val old = sessionId
            endLocalSessionLocked()
            streamSpec = Preset.BALANCED.spec
            adaptive = "none"
            if (old != null) effects.sessionEvent = false to old
        }
        flush(effects)
    }

    override fun onEnvelope(env: Envelope) {
        val effects = Effects()
        synchronized(stateLock) { routeLocked(env, effects) }
        flush(effects)
    }

    override fun onProtocolError(error: ProtocolException, fatal: Boolean) {
        val effects = Effects()
        if (fatal) effects.fatal = error else effects.protocolError = error
        flush(effects)
    }

    override fun onDisconnected(code: Int?, reason: String, willReconnect: Boolean) {
        val effects = Effects()
        synchronized(stateLock) {
            val old = sessionId
            if (backend.inSession) {
                // The relay closes the session when the host disconnects; nothing to send.
                applyOutcomeLocked(backend.handle(BackendEvent.SessionEnded), effects)
                effects.sends.clear()
                effects.actions.clear()
            }
            endLocalSessionLocked()
            if (old != null) effects.sessionEvent = false to old
        }
        flush(effects)
    }

    // ---- inbound routing (all *Locked functions run under stateLock) --------------------

    private fun routeLocked(env: Envelope, effects: Effects) {
        when (env.type) {
            MessageType.SESSION_INVITE -> onInviteLocked(env, effects)
            MessageType.SESSION_OPENED -> onOpenedLocked(env, effects)
            MessageType.SESSION_CLOSED -> onClosedLocked(env, effects)
            MessageType.INPUT -> onInputLocked(env, effects)
            MessageType.MODE_GET -> onModeGetLocked(env, effects)
            MessageType.MODE_SET -> onModeSetLocked(env, effects)
            MessageType.STREAM_CONFIGURE -> onStreamConfigureLocked(env, effects)
            MessageType.SESSION_ACCEPT,
            MessageType.SESSION_REJECT,
            MessageType.SESSION_REQUEST,
            MessageType.SESSION_CLOSE,
            MessageType.MODE_STATE,
            MessageType.STREAM_STATE,
            -> {
                // Controller-bound messages are never routed to a host by a conforming relay.
            }
            else -> effects.sends += Messages.error(
                ErrorCode.UNSUPPORTED_TYPE,
                "message type '${env.type}' is not handled by a host",
                ref = env.id,
            )
        }
    }

    private fun onInviteLocked(env: Envelope, effects: Effects) {
        val invite = try {
            SessionInvite.fromEnvelope(env)
        } catch (e: ProtocolException) {
            effects.sends += Messages.error(e.code, e.message ?: "bad session.invite", ref = env.id)
            return
        }
        if (sessionId != null || backend.inSession) {
            effects.sends += Messages.sessionReject(invite.sessionId, "busy", detail = "host already in a session")
            return
        }
        if (!backend.capabilities().hasCaptureBackend) {
            effects.sends += Messages.sessionReject(invite.sessionId, "unsupported", detail = "no capture backend ready")
            return
        }
        val preset = Preset.fromWire(invite.requestedPreset)
        streamSpec = if (preset != null) StreamSpec.applyConfigure(preset, null, null, null) else Preset.BALANCED.spec
        adaptive = "none"
        backend.configureStream(streamSpec)
        val outcome = backend.handle(BackendEvent.StartSession)
        applyOutcomeLocked(outcome, effects)
        // Accept after StartSession so the accepted capabilities reflect the current backend.
        val caps = backend.capabilities()
        if (!caps.hasCaptureBackend) {
            // Roll the state machine back so the host is not left "in session" after a reject.
            if (backend.inSession) backend.handle(BackendEvent.SessionEnded)
            effects.sends += Messages.sessionReject(invite.sessionId, "unsupported", detail = "no capture backend ready")
            return
        }
        sessionId = invite.sessionId
        sessionActive = false
        effects.sends += Messages.sessionAccept(invite.sessionId, caps, streamSpec, id = "h-reply")
    }

    private fun onOpenedLocked(env: Envelope, effects: Effects) {
        val opened = try {
            SessionOpened.fromEnvelope(env)
        } catch (e: ProtocolException) {
            effects.sends += Messages.error(e.code, e.message ?: "bad session.opened", ref = env.id)
            return
        }
        val sid = sessionId ?: return
        if (opened.sessionId != sid || sessionActive) return
        sessionActive = true
        val now = clock()
        frameSeq = 0L
        dropped = 0L
        adaptive = "none"
        actualFps = 0.0
        actualKbps = 0
        sentTimes.clear()
        byteTimes.clear()
        byteSizes.clear()
        streamStartedAt = now
        lastStreamStateAt = 0L
        lastAdaptiveCheckAt = now
        backend.configureStream(streamSpec)
        val state = snapshotStreamStateLocked()
        effects.sends += Messages.streamState(sid, state)
        effects.streamState = state
        lastStreamStateAt = now
        effects.sends += Messages.modeState(sid, backend.modeStatePayload())
        startCaptureLoopLocked()
        effects.sessionEvent = true to sid
    }

    private fun onClosedLocked(env: Envelope, effects: Effects) {
        val closed = try {
            SessionClosed.fromEnvelope(env)
        } catch (e: ProtocolException) {
            effects.sends += Messages.error(e.code, e.message ?: "bad session.closed", ref = env.id)
            return
        }
        if (closed.sessionId != sessionId) return
        val old = closed.sessionId
        endLocalSessionLocked()
        if (backend.inSession) {
            applyOutcomeLocked(backend.handle(BackendEvent.SessionEnded), effects)
        }
        effects.sessionEvent = false to old
    }

    private fun onInputLocked(env: Envelope, effects: Effects) {
        val sid = sessionId
        if (!sessionActive || sid == null || env.sessionId != sid) {
            effects.sends += Messages.error(ErrorCode.SESSION_NOT_FOUND, "no active session", ref = env.id)
            return
        }
        val action = try {
            InputAction.parse(env.payload["action"])
        } catch (e: ActionError) {
            effects.sends += Messages.error(e.code, e.message ?: "invalid action", ref = env.id)
            return
        }
        try {
            backend.dispatch(action)
        } catch (e: ActionError) {
            effects.sends += Messages.error(e.code, e.message ?: e.code.wire, ref = env.id)
            backend.onActionError(e)?.let { applyOutcomeLocked(it, effects, ref = env.id) }
        } catch (e: BackendError) {
            effects.sends += Messages.error(ErrorCode.ACTION_FAILED, e.message ?: "action failed", ref = env.id)
            backend.onBackendError(e)?.let { applyOutcomeLocked(it, effects, ref = env.id) }
        }
    }

    private fun onModeGetLocked(env: Envelope, effects: Effects) {
        val sid = sessionId
        if (sid == null || !sessionActive) {
            effects.sends += Messages.error(ErrorCode.SESSION_NOT_FOUND, "no active session", ref = env.id)
            return
        }
        effects.sends += Messages.modeState(sid, backend.modeStatePayload(), id = "h-reply")
    }

    private fun onModeSetLocked(env: Envelope, effects: Effects) {
        val sid = sessionId
        if (sid == null || !sessionActive) {
            effects.sends += Messages.error(ErrorCode.SESSION_NOT_FOUND, "no active session", ref = env.id)
            return
        }
        val mode = env.payload.stringOrNull("mode")
        val outcome = backend.handle(BackendEvent.ModeSet(mode ?: "", remote = true))
        val errorMessage = when {
            outcome.error == ErrorCode.INVALID_ACTION ->
                if (mode == null) "mode.set requires 'mode' (auto|root|nonroot)" else "mode '$mode' is not accepted"
            outcome.error == ErrorCode.FORBIDDEN -> "remote mode switching is disabled on this host"
            else -> null
        }
        applyOutcomeLocked(outcome, effects, ref = env.id, errorMessage = errorMessage)
        if (outcome.error == null && effects.sends.none { it.type == MessageType.MODE_STATE }) {
            // PROTOCOL §11.3: a legal mode.set is always answered with exactly one mode.state.
            effects.sends += Messages.modeState(sid, backend.modeStatePayload(), id = "h-reply")
        }
    }

    private fun onStreamConfigureLocked(env: Envelope, effects: Effects) {
        val sid = sessionId
        if (sid == null || !sessionActive) {
            effects.sends += Messages.error(ErrorCode.SESSION_NOT_FOUND, "no active session", ref = env.id)
            return
        }
        val spec = try {
            StreamSpec.fromConfigurePayload(env.payload)
        } catch (e: ProtocolException) {
            effects.sends += Messages.error(e.code, e.message ?: "invalid stream.configure", ref = env.id)
            return
        }
        val now = clock()
        streamSpec = spec
        adaptive = "none"
        backend.configureStream(spec)
        restartCaptureLoopLocked()
        lastAdaptiveCheckAt = now
        val state = snapshotStreamStateLocked()
        effects.sends += Messages.streamState(sid, state, id = "h-reply")
        effects.streamState = state
        lastStreamStateAt = now
    }

    // ---- outcome processing -------------------------------------------------------------

    private fun applyOutcomeLocked(
        outcome: Outcome,
        effects: Effects,
        ref: String? = null,
        errorMessage: String? = null,
    ) {
        val actions = outcome.actions
        val sid = sessionId
        if (outcome.error != null) {
            effects.sends += Messages.error(outcome.error, errorMessage ?: outcome.error.wire, ref = ref)
        }
        if (HostAction.STOP_ROOT_CAPTURE in actions) backend.stopBackend(BackendKind.ROOT)
        if (HostAction.RELEASE_MEDIA_PROJECTION in actions) backend.stopBackend(BackendKind.NONROOT)
        if (HostAction.EMIT_MODE_STATE in actions && sid != null) {
            effects.sends += Messages.modeState(sid, backend.modeStatePayload(), id = if (ref != null) "h-reply" else null)
        }
        if (HostAction.SESSION_CLOSE in actions && sid != null) {
            effects.sends += Messages.sessionClose(sid, outcome.sessionCloseReason ?: "backend_lost")
            endLocalSessionLocked()
            effects.sessionEvent = false to sid
        }
        for (a in actions) {
            if (a == HostAction.EMIT_MODE_STATE || a == HostAction.SESSION_CLOSE) continue
            if (a !in effects.actions) effects.actions += a
        }
    }

    // ---- capture loop -------------------------------------------------------------------

    private fun startCaptureLoopLocked() {
        if (captureRunning) return
        captureRunning = true
        restartCaptureLoopLocked()
    }

    private fun restartCaptureLoopLocked() {
        captureTask?.cancel()
        captureTask = null
        captureGen++
        val gen = captureGen
        if (!captureRunning) return
        val period = (1000L / effectiveCaptureFpsLocked()).coerceAtLeast(MIN_TICK_MS)
        captureTask = scheduler.scheduleAtFixedRate(period) { captureTick(gen) }
    }

    /**
     * fps the active backend can actually sustain: the requested fps bounded by the
     * backend's `capture.max_fps` (e.g. root screencap stays at 15 even when the
     * controller asked for 60). Keeps the cadence and the adaptive threshold honest.
     */
    private fun effectiveCaptureFpsLocked(): Int {
        val requested = streamSpec.fps.coerceAtLeast(1)
        val cap = backend.capabilities().capture.maxFps
        return if (cap > 0) minOf(requested, cap) else requested
    }

    private fun stopCaptureLocked() {
        captureRunning = false
        captureGen++
        captureTask?.cancel()
        captureTask = null
    }

    private fun endLocalSessionLocked() {
        stopCaptureLocked()
        sessionId = null
        sessionActive = false
        sentTimes.clear()
        byteTimes.clear()
        byteSizes.clear()
        actualFps = 0.0
        actualKbps = 0
        frameInFlight = false
    }

    private fun captureTick(gen: Int) {
        synchronized(stateLock) {
            if (gen != captureGen || !captureRunning || !sessionActive) return
            if (frameInFlight) {
                dropped++
                return
            }
            if (!client.isReady) return
            frameInFlight = true
        }
        try {
            captureExecutor.execute { captureOnce(gen) }
        } catch (e: Throwable) {
            synchronized(stateLock) {
                frameInFlight = false
                dropped++
            }
        }
    }

    private fun captureOnce(gen: Int) {
        var bytes: ByteArray? = null
        var frameBytes: Int = 0
        var failure: BackendError? = null
        var budgetDropEffects: Effects? = null
        try {
            synchronized(stateLock) {
                if (gen != captureGen || !captureRunning || !sessionActive) return
                sessionId ?: return
                val raw: EncodedFrame? = try {
                    backend.captureFrame()
                } catch (e: BackendError) {
                    failure = e
                    null
                }
                val frame: EncodedFrame? = if (raw != null) fitToBudgetLocked(raw) else null
                if (raw != null && frame == null) {
                    // Over bitrate budget even after one re-encode: drop the frame, but keep
                    // stream.state flowing (throttled) so the controller sees dropped/actual_kbps.
                    dropped++
                    val dropFx = Effects()
                    emitStreamStateLocked(clock(), dropFx, force = false)
                    budgetDropEffects = dropFx
                }
                if (frame != null) {
                    val seq = ++frameSeq
                    frameBytes = frame.jpeg.size
                    bytes = FrameCodec.build(seq, frame.tsMs, frame.width, frame.height, frame.jpeg)
                }
            }
            budgetDropEffects?.let { flush(it) }
            val data = bytes
            val err = failure
            val sentBytes = frameBytes
            if (data != null) {
                val sent = client.sendFrame(data) // outside stateLock: never call the client under our lock
                val now = clock()
                val effects = Effects()
                synchronized(stateLock) {
                    if (sent) recordSentLocked(now, sentBytes, effects) else dropped++
                }
                flush(effects)
            } else if (err != null) {
                val effects = Effects()
                synchronized(stateLock) {
                    dropped++
                    backend.onBackendError(err)?.let { applyOutcomeLocked(it, effects) }
                }
                flush(effects)
            }
        } catch (e: Throwable) {
            synchronized(stateLock) { dropped++ }
        } finally {
            synchronized(stateLock) { frameInFlight = false }
        }
    }

    /**
     * Apply the host-side bitrate budget to a freshly captured frame.
     * Returns the frame to send, a re-encoded smaller frame, or null when it must be dropped.
     */
    private fun fitToBudgetLocked(frame: EncodedFrame): EncodedFrame? {
        val kbps = streamSpec.maxBitrateKbps
        if (kbps <= 0) return frame
        if (!BitrateBudget.overBudget(frame.jpeg.size, kbps, streamSpec.fps)) return frame
        val retryQuality = BitrateBudget.retryQuality(streamSpec.quality) ?: return null
        val smaller = try {
            backend.reencode(frame, retryQuality)
        } catch (_: Throwable) {
            null
        } ?: return null
        if (BitrateBudget.overBudget(smaller.jpeg.size, kbps, streamSpec.fps)) return null
        return smaller
    }

    private fun recordSentLocked(now: Long, bytesSent: Int, effects: Effects) {
        sentTimes.addLast(now)
        while (sentTimes.isNotEmpty() && now - sentTimes.first() > FPS_WINDOW_MS) sentTimes.removeFirst()
        byteTimes.addLast(now)
        byteSizes.addLast(bytesSent.toLong())
        while (byteTimes.isNotEmpty() && now - byteTimes.first() > BITRATE_WINDOW_MS) {
            byteTimes.removeFirst()
            byteSizes.removeFirst()
        }
        val elapsed = now - streamStartedAt
        val window = minOf(FPS_WINDOW_MS, elapsed.coerceAtLeast(1L))
        actualFps = sentTimes.size * 1000.0 / window
        val byteWindow = minOf(BITRATE_WINDOW_MS, elapsed.coerceAtLeast(1L))
        actualKbps = BitrateBudget.kbps(byteSizes.sum(), byteWindow)
        if (!sessionActive) return
        // Adaptive step-down (PROTOCOL §9): evaluated on a full 3 s window, down only.
        if (elapsed >= FPS_WINDOW_MS && now - lastAdaptiveCheckAt >= FPS_WINDOW_MS) {
            lastAdaptiveCheckAt = now
            if (AdaptivePolicy.shouldStepDown(actualFps, streamSpec.copy(fps = effectiveCaptureFpsLocked()))) {
                val next = AdaptivePolicy.stepDown(streamSpec)
                if (next != null) {
                    streamSpec = next
                    adaptive = "stepdown"
                    backend.configureStream(next)
                    restartCaptureLoopLocked()
                    emitStreamStateLocked(now, effects, force = true)
                    return
                }
            }
        }
        emitStreamStateLocked(now, effects, force = false)
    }

    private fun emitStreamStateLocked(now: Long, effects: Effects, force: Boolean) {
        val sid = sessionId ?: return
        if (!sessionActive) return
        if (!force && now - lastStreamStateAt < STREAM_STATE_MIN_INTERVAL_MS) return
        val state = snapshotStreamStateLocked()
        effects.sends += Messages.streamState(sid, state)
        effects.streamState = state
        lastStreamStateAt = now
    }

    private fun snapshotStreamStateLocked(): StreamState =
        StreamState(
            spec = streamSpec,
            actualFps = actualFps,
            frameSeq = frameSeq,
            dropped = dropped,
            adaptive = adaptive,
            maxBitrateKbps = streamSpec.maxBitrateKbps,
            actualKbps = actualKbps,
        )

    // ---- effect flushing (outside stateLock) --------------------------------------------

    private fun flush(e: Effects) {
        for (env in e.sends) client.send(env)
        for (a in e.actions) observer?.onHostAction(a)
        e.sessionEvent?.let { observer?.onSession(it.first, it.second) }
        e.streamState?.let { observer?.onStreamState(it) }
        e.fatal?.let { observer?.onFatal(it) }
        e.protocolError?.let { observer?.onProtocolError(it) }
    }

    companion object {
        /** Sliding window used for `actual_fps` and the adaptive step-down rule (PROTOCOL §9). */
        const val FPS_WINDOW_MS = 3_000L

        /** Sliding window used for the measured `actual_kbps` (protocol v1.5). */
        const val BITRATE_WINDOW_MS = 2_000L

        /** Minimum interval between pushed `stream.state` envelopes (PROTOCOL §9). */
        const val STREAM_STATE_MIN_INTERVAL_MS = 1_000L

        /** Smallest capture tick; allows 1000 / fps down to 240 fps without clamping the cadence. */
        const val MIN_TICK_MS = 4L

        private fun defaultCaptureExecutor(): Executor =
            Executors.newSingleThreadExecutor { r ->
                Thread(r, "rd-capture").apply { isDaemon = true }
            }
    }
}
