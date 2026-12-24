package com.remotedesktop.core.controller

import com.remotedesktop.core.protocol.Capabilities
import com.remotedesktop.core.protocol.CloseCode
import com.remotedesktop.core.protocol.Envelope
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.ErrorPayload
import com.remotedesktop.core.protocol.FrameException
import com.remotedesktop.core.protocol.HelloOk
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.MessageType
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.Protocol
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.SessionClosed
import com.remotedesktop.core.protocol.SessionOpened
import com.remotedesktop.core.protocol.StreamState
import com.remotedesktop.core.ws.ExecutorScheduler
import com.remotedesktop.core.ws.Cancellable
import com.remotedesktop.core.ws.OkHttpTransport
import com.remotedesktop.core.ws.Scheduler
import com.remotedesktop.core.ws.Transport
import com.remotedesktop.core.ws.TransportListener
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Native controller client (PROTOCOL §5): connects to the relay as `role=controller`,
 * requests a session with a paired host, receives JPEG frames and sends validated input.
 *
 * Threading: all state transitions are serialized on an internal lock. [Transport] callbacks
 * (OkHttp threads) and scheduler tasks (heartbeat/reconnect) enter that lock; listener
 * callbacks run on those threads, so Android UIs must post to the main thread.
 *
 * Flow:
 *   connect() → hello(role=controller) → hello.ok → READY
 *   requestSession(hostDeviceId, preset) → session.request → REQUESTING
 *   session.opened → IN_SESSION (capabilities / stream / frames)
 *   session.closed or closeSession() → READY
 *   transport drop → RECONNECT_WAIT → backoff (0.5,1,2,4,8,10 s) → re-hello → re-request
 * Fatal close codes (4001/4002/4005/4006/4011) end in [ControllerStage.FAILED] without retry.
 *
 * @param schedulerFactory creates the timer scheduler for a connection (tests inject ManualScheduler).
 * @param clock wall-clock milliseconds, used for ping echo and heartbeat timeout comparisons.
 * @param nanoClock monotonic nanoseconds for the input rate limiter.
 */
class ControllerClient(
    private val rest: ControllerRestClient,
    private val credentials: ControllerCredentials,
    private val clientName: String = "Android",
    private val platform: String = ControllerPlatform.ANDROID,
    private val version: String? = null,
    private val transportFactory: () -> Transport = { OkHttpTransport() },
    private val schedulerFactory: () -> Scheduler = { ExecutorScheduler("rd-controller-client") },
    private val clock: () -> Long = { System.currentTimeMillis() },
    private val nanoClock: () -> Long = { System.nanoTime() },
    private val backoffMs: (Int) -> Long = { attempt -> backoffBaseMs(attempt) },
) {
    init {
        credentials.validate()
    }

    /** Listener for high-frequency events; state snapshots are also available via [state]. */
    interface Listener {
        fun onState(state: ControllerSnapshot) {}
        fun onFrame(frame: ControllerFrame) {}
        fun onError(code: String?, message: String) {}
    }

    private val lock = Any()
    private val _state = MutableStateFlow(ControllerSnapshot())
    val state: StateFlow<ControllerSnapshot> = _state.asStateFlow()

    val currentState: ControllerSnapshot get() = _state.value

    /** Limits advertised by the relay in `hello.ok`, or null before the handshake completed. */
    fun helloLimits(): HelloOk.Limits? = synchronized(lock) { helloOkLimits }

    @Volatile
    var listener: Listener? = null

    private var transport: Transport? = null
    private var scheduler: Scheduler? = null
    private val timers = ArrayList<Cancellable>()
    private var connectionGen = 0
    private var closingByUser = false
    private var seqCounter = 0L
    private var lastPongMs = 0L
    private var reconnectAttempts = 0
    private var desiredHostDeviceId: String? = null
    private var desiredPreset: Preset = Preset.BALANCED
    private var helloOkLimits: HelloOk.Limits? = null
    private val limiter = ControllerInputLimiter(
        maxPerSec = Protocol.MAX_INPUT_MSG_PER_SEC,
        burst = Protocol.INPUT_BURST,
        nanoClock = nanoClock,
    )

    // ---- public lifecycle ------------------------------------------------------------------

    /** Open the WebSocket and perform the controller hello. No-op while already active. */
    fun connect() {
        synchronized(lock) {
            closingByUser = false
            val stage = _state.value.stage
            if (stage != ControllerStage.IDLE && stage != ControllerStage.CLOSED &&
                stage != ControllerStage.FAILED && stage != ControllerStage.RECONNECT_WAIT
            ) {
                return
            }
            reconnectAttempts = 0
            startConnectLocked()
        }
    }

    /**
     * Request a session with [hostDeviceId]. If the transport is not ready yet the request is
     * remembered and sent automatically after `hello.ok` / reconnect.
     * @return true when the request was queued or sent.
     */
    fun requestSession(hostDeviceId: String, preset: Preset = Preset.BALANCED): Boolean {
        if (!Protocol.DEVICE_ID_REGEX.matches(hostDeviceId)) {
            throw ProtocolException(ErrorCode.INVALID_REQUEST, "invalid host_device_id: $hostDeviceId")
        }
        synchronized(lock) {
            closingByUser = false
            desiredHostDeviceId = hostDeviceId
            desiredPreset = preset
            val stage = _state.value.stage
            return when (stage) {
                ControllerStage.READY -> {
                    requestSessionLocked(connectionGen, hostDeviceId, preset)
                    true
                }
                ControllerStage.IN_SESSION, ControllerStage.REQUESTING -> false
                ControllerStage.CONNECTING, ControllerStage.HANDSHAKING -> true
                else -> {
                    reconnectAttempts = 0
                    startConnectLocked()
                    true
                }
            }
        }
    }

    /** Close the current session but keep the controller connection (READY for another request). */
    fun closeSession(reason: String = "user_closed"): Boolean {
        synchronized(lock) {
            val cur = _state.value
            val sid = cur.sessionId ?: return false
            val env = ControllerMessages.sessionClose(sid, reason, nextId("c"))
            val sent = sendLocked(env)
            updateLocked {
                it.copy(
                    stage = ControllerStage.READY,
                    sessionId = null,
                    capabilities = null,
                    stream = null,
                    streamState = null,
                    frameSeq = 0,
                    dropped = 0,
                )
            }
            return sent
        }
    }

    /** Tear down the connection; the client ends in [ControllerStage.CLOSED] and does not reconnect. */
    fun disconnect() {
        synchronized(lock) {
            closingByUser = true
            desiredHostDeviceId = null
            connectionGen++
            cancelTimersLocked()
            runCatching { transport?.close(CloseCode.NORMAL, "controller closed") }
            transport = null
            shutdownSchedulerLocked()
            updateLocked {
                ControllerSnapshot(
                    stage = ControllerStage.CLOSED,
                    host = it.host,
                    lastErrorCode = it.lastErrorCode,
                    lastErrorMessage = it.lastErrorMessage,
                )
            }
        }
    }

    /** Release scheduler resources without changing the observable stage. */
    fun release() {
        synchronized(lock) {
            closingByUser = true
            connectionGen++
            cancelTimersLocked()
            runCatching { transport?.cancel() }
            transport = null
            shutdownSchedulerLocked()
        }
    }

    // ---- stream / input --------------------------------------------------------------------

    /**
     * `stream.configure` for the active session. Explicit overrides are clamped to protocol
     * hard limits; at least one argument must be non-null.
     */
    fun configureStream(
        preset: Preset? = null,
        fps: Int? = null,
        longEdge: Int? = null,
        quality: Int? = null,
        maxBitrateKbps: Int? = null,
    ): Boolean {
        synchronized(lock) {
            val cur = _state.value
            val sid = cur.sessionId
            if (!cur.inSession || sid == null) return false
            val env = try {
                ControllerMessages.streamConfigure(sid, nextId("c"), preset, fps, longEdge, quality, maxBitrateKbps)
            } catch (e: IllegalArgumentException) {
                return false
            }
            return sendLocked(env)
        }
    }

    /**
     * Send one validated input action for the active session. Returns false when not in a
     * session, the action is not supported by the host's declared capabilities, the input rate
     * limit is exceeded, or the socket send fails. Invalid actions throw [com.remotedesktop.core.protocol.ActionError].
     */
    fun sendInput(action: InputAction): Boolean {
        InputAction.validate(action)
        synchronized(lock) {
            val cur = _state.value
            val sid = cur.sessionId
            if (!cur.inSession || sid == null) return false
            if (!isActionSupported(action, cur.capabilities)) return false
            if (!limiter.tryAcquire()) return false
            val env = ControllerMessages.input(sid, nextId("in"), action)
            return sendLocked(env)
        }
    }

    /** Capability gate mirroring the host's declared input capabilities. */
    fun isActionSupported(action: InputAction, caps: Capabilities? = _state.value.capabilities): Boolean =
        when (action) {
            is InputAction.PointerMove -> ControllerInput.pointerEnabled(caps, ControllerInput.POINTER_MOVE)
            is InputAction.PointerClick -> ControllerInput.pointerEnabled(caps, ControllerInput.POINTER_CLICK)
            is InputAction.PointerDown -> ControllerInput.pointerEnabled(caps, ControllerInput.POINTER_DOWN)
            is InputAction.PointerUp -> ControllerInput.pointerEnabled(caps, ControllerInput.POINTER_UP)
            is InputAction.PointerScroll -> ControllerInput.pointerEnabled(caps, ControllerInput.POINTER_SCROLL)
            is InputAction.PointerDrag -> ControllerInput.pointerEnabled(caps, ControllerInput.POINTER_DRAG)
            is InputAction.Key -> ControllerInput.keyEnabled(caps, action.code)
            is InputAction.Text -> ControllerInput.textEnabled(caps)
        }

    /** Convenience: tap at view pixel coordinates (normalized + gated by capabilities). */
    fun sendTap(x: Double, y: Double, width: Int, height: Int): Boolean {
        val caps = _state.value.capabilities
        val action = ControllerInput.tap(x, y, width, height, caps) ?: return false
        return sendInput(action)
    }

    /** Convenience: drag between two view pixel positions. */
    fun sendDrag(
        fromX: Double,
        fromY: Double,
        toX: Double,
        toY: Double,
        width: Int,
        height: Int,
        durationMs: Int = InputAction.DRAG_DEFAULT_MS,
    ): Boolean {
        val caps = _state.value.capabilities
        val action = ControllerInput.drag(fromX, fromY, toX, toY, width, height, durationMs, caps) ?: return false
        return sendInput(action)
    }

    /** Convenience: touch swipe → scroll notches at the swipe origin. */
    fun sendSwipeScroll(x: Double, y: Double, width: Int, height: Int, dxPx: Double, dyPx: Double): Boolean {
        val caps = _state.value.capabilities
        val action = ControllerInput.swipeScroll(x, y, width, height, dxPx, dyPx, caps) ?: return false
        return sendInput(action)
    }

    /** Convenience: key press gated by `input.keys`. */
    fun sendKey(code: String): Boolean {
        val action = ControllerInput.key(code, _state.value.capabilities) ?: return false
        return sendInput(action)
    }

    /** Convenience: text injection gated by `input.text`. */
    fun sendText(text: String): Boolean {
        val action = ControllerInput.text(text, _state.value.capabilities) ?: return false
        return sendInput(action)
    }

    // ---- connection internals --------------------------------------------------------------

    private fun ensureSchedulerLocked(): Scheduler {
        scheduler?.let { return it }
        return schedulerFactory().also { scheduler = it }
    }

    private fun shutdownSchedulerLocked() {
        (scheduler as? ExecutorScheduler)?.shutdown()
        scheduler = null
    }

    private fun cancelTimersLocked() {
        for (t in timers) runCatching { t.cancel() }
        timers.clear()
    }

    private fun scheduleLocked(delayMs: Long, task: () -> Unit): Cancellable {
        val c = ensureSchedulerLocked().schedule(delayMs, task)
        timers += c
        return c
    }

    private fun startConnectLocked() {
        connectionGen++
        val gen = connectionGen
        cancelTimersLocked()
        runCatching { transport?.cancel() }
        val t = transportFactory()
        transport = t
        helloOkLimits = null
        desiredHostDeviceId?.let { /* remembered for auto request after hello.ok */ }
        val stage = _state.value.stage
        updateLocked {
            it.copy(
                stage = ControllerStage.CONNECTING,
                sessionId = null,
                capabilities = null,
                streamState = null,
                lastErrorCode = null,
                lastErrorMessage = null,
            )
        }
        if (stage == ControllerStage.CLOSED || stage == ControllerStage.IDLE) {
            // fresh connection: limiter starts full
            limiter.reset()
        }
        try {
            t.connect(rest.wsUrl(), listenerFor(gen))
        } catch (e: Exception) {
            onDownLocked(gen, null, e.message ?: "connect failed")
        }
    }

    private fun listenerFor(gen: Int): TransportListener = object : TransportListener {
        override fun onOpen() {
            synchronized(lock) {
                if (gen != connectionGen) return
                sendHelloLocked(gen)
            }
        }

        override fun onText(text: String) {
            synchronized(lock) {
                if (gen != connectionGen) return
                handleTextLocked(gen, text)
            }
        }

        override fun onBinary(bytes: ByteArray) {
            synchronized(lock) {
                if (gen != connectionGen) return
                handleBinaryLocked(bytes)
            }
        }

        override fun onClosed(code: Int, reason: String) {
            synchronized(lock) { onDownLocked(gen, code, reason.ifEmpty { null }) }
        }

        override fun onFailure(t: Throwable) {
            synchronized(lock) { onDownLocked(gen, null, t.message ?: t.javaClass.simpleName) }
        }
    }

    private fun sendLocked(env: Envelope): Boolean {
        val ok = transport?.sendText(env.encode()) ?: false
        return ok
    }

    private fun nextId(prefix: String): String {
        seqCounter++
        return "$prefix-$seqCounter"
    }

    private fun sendHelloLocked(gen: Int) {
        val env = ControllerMessages.hello(
            controllerId = credentials.controllerId,
            token = credentials.controllerToken,
            clientName = clientName,
            platform = platform,
            version = version,
            id = "h-1",
        )
        val sent = sendLocked(env)
        updateLocked {
            it.copy(
                stage = if (sent) ControllerStage.HANDSHAKING else it.stage,
                lastErrorCode = if (sent) null else ErrorCode.INTERNAL.wire,
                lastErrorMessage = if (sent) null else "failed to send hello",
            )
        }
        if (!sent) {
            onDownLocked(gen, null, "failed to send hello")
            return
        }
        scheduleLocked(Protocol.HELLO_TIMEOUT_MS) {
            synchronized(lock) {
                if (gen != connectionGen) return@scheduleLocked
                if (_state.value.stage != ControllerStage.HANDSHAKING) return@scheduleLocked
                runCatching { transport?.cancel() }
                onDownLocked(gen, null, "hello.ok timeout")
            }
        }
    }

    private fun startHeartbeatLocked(gen: Int, limits: HelloOk.Limits) {
        helloOkLimits = limits
        val interval = limits.heartbeatIntervalMs.coerceAtLeast(1_000L)
        val timeout = limits.heartbeatTimeoutMs.coerceAtLeast(interval)
        lastPongMs = clock()
        val period = ensureSchedulerLocked().scheduleAtFixedRate(interval) {
            synchronized(lock) {
                if (gen != connectionGen) return@scheduleAtFixedRate
                val stage = _state.value.stage
                if (stage != ControllerStage.READY && stage != ControllerStage.REQUESTING &&
                    stage != ControllerStage.IN_SESSION
                ) {
                    return@scheduleAtFixedRate
                }
                val now = clock()
                if (now - lastPongMs > timeout) {
                    runCatching { transport?.cancel() }
                    onDownLocked(gen, CloseCode.HEARTBEAT_TIMEOUT, "heartbeat timeout")
                    return@scheduleAtFixedRate
                }
                sendLocked(Envelope(MessageType.PING, payload = Json.obj("echo" to Json.num(now))))
            }
        }
        timers += period
    }

    private fun requestSessionLocked(gen: Int, hostDeviceId: String, preset: Preset) {
        if (gen != connectionGen) return
        val id = nextId("c")
        val env = ControllerMessages.sessionRequest(hostDeviceId, preset, id)
        val sent = sendLocked(env)
        updateLocked {
            it.copy(
                stage = ControllerStage.REQUESTING,
                stream = preset.spec,
                lastErrorCode = null,
                lastErrorMessage = null,
            )
        }
        if (!sent) {
            onDownLocked(gen, null, "failed to send session.request")
        }
    }

    private fun handleTextLocked(gen: Int, text: String) {
        val env: Envelope = try {
            Envelope.parse(text)
        } catch (e: ProtocolException) {
            reportErrorLocked(e.code.wire, e.message ?: "invalid message")
            return
        }
        when (env.type) {
            MessageType.HELLO_OK -> handleHelloOkLocked(gen, env)
            MessageType.PONG -> {
                lastPongMs = clock()
            }
            MessageType.PING -> {
                // Mirror the echo so relays that measure controller RTT can compute it.
                val echo = env.payload["echo"]
                sendLocked(Envelope(MessageType.PONG, payload = Json.obj("echo" to echo)))
            }
            MessageType.SESSION_OPENED -> handleSessionOpenedLocked(env)
            MessageType.SESSION_CLOSED -> handleSessionClosedLocked(env)
            MessageType.STREAM_STATE -> handleStreamStateLocked(env)
            MessageType.MODE_STATE -> handleModeStateLocked(env)
            MessageType.ERROR -> handleErrorMessageLocked(gen, env)
            else -> { /* unknown/irrelevant for controller */ }
        }
    }

    private fun handleHelloOkLocked(gen: Int, env: Envelope) {
        if (_state.value.stage != ControllerStage.HANDSHAKING) return
        val ok: HelloOk = try {
            HelloOk.fromPayload(env.payload)
        } catch (e: ProtocolException) {
            failFatalLocked(e.code.wire, e.message ?: "invalid hello.ok")
            return
        }
        if (ok.role != "controller") {
            failFatalLocked(ErrorCode.FORBIDDEN.wire, "hello.ok role mismatch: ${ok.role}")
            return
        }
        if (ok.controllerId != null && ok.controllerId != credentials.controllerId) {
            failFatalLocked(ErrorCode.FORBIDDEN.wire, "hello.ok controller_id mismatch")
            return
        }
        cancelTimersLocked()
        reconnectAttempts = 0
        startHeartbeatLocked(gen, ok.limits)
        updateLocked {
            it.copy(
                stage = ControllerStage.READY,
                host = if (it.host != null) it.host else null,
                lastErrorCode = null,
                lastErrorMessage = null,
                reconnectAttempt = 0,
            )
        }
        val hostId = desiredHostDeviceId
        if (hostId != null) requestSessionLocked(gen, hostId, desiredPreset)
    }

    private fun handleSessionOpenedLocked(env: Envelope) {
        val opened: SessionOpened = try {
            SessionOpened.fromEnvelope(env)
        } catch (e: ProtocolException) {
            reportErrorLocked(e.code.wire, e.message ?: "invalid session.opened")
            return
        }
        val prev = _state.value
        val knownHost = prev.host?.takeIf { it.deviceId == desiredHostDeviceId }
            ?: prev.host
            ?: desiredHostDeviceId?.let { id -> ControllerHost(id, opened.hostName, opened.hostPlatform, 0, true) }
        updateLocked {
            it.copy(
                stage = ControllerStage.IN_SESSION,
                sessionId = opened.sessionId,
                host = knownHost,
                hostName = opened.hostName.ifEmpty { knownHost?.name ?: "" },
                hostPlatform = opened.hostPlatform.ifEmpty { knownHost?.platform ?: "" },
                capabilities = opened.capabilities,
                stream = opened.stream ?: prev.stream ?: desiredPreset.spec,
                streamState = null,
                frameSeq = 0,
                dropped = 0,
                lastErrorCode = null,
                lastErrorMessage = null,
                reconnectAttempt = 0,
            )
        }
        reconnectAttempts = 0
    }

    private fun handleSessionClosedLocked(env: Envelope) {
        val closed: SessionClosed = try {
            SessionClosed.fromEnvelope(env)
        } catch (e: ProtocolException) {
            reportErrorLocked(e.code.wire, e.message ?: "invalid session.closed")
            return
        }
        val cur = _state.value
        if (cur.sessionId != null && cur.sessionId != closed.sessionId) return
        val detail = closed.detail?.let { ": $it" } ?: ""
        updateLocked {
            it.copy(
                stage = ControllerStage.READY,
                sessionId = null,
                capabilities = null,
                stream = null,
                streamState = null,
                frameSeq = 0,
                dropped = 0,
                lastErrorCode = closed.reason,
                lastErrorMessage = "会话已关闭 (${closed.reason})$detail",
            )
        }
        if (closed.reason != "user_closed") {
            notifyErrorLocked(closed.reason, "会话已关闭 (${closed.reason})$detail")
        }
    }

    private fun handleStreamStateLocked(env: Envelope) {
        val cur = _state.value
        if (env.sessionId != null && cur.sessionId != null && env.sessionId != cur.sessionId) return
        val st: StreamState = try {
            parseControllerStreamState(env.payload)
        } catch (e: Exception) {
            reportErrorLocked(ErrorCode.INVALID_REQUEST.wire, "invalid stream.state")
            return
        }
        updateLocked {
            it.copy(
                streamState = st,
                stream = if (cur.inSession) st.spec else it.stream,
                frameSeq = maxOf(it.frameSeq, st.frameSeq),
                dropped = maxOf(it.dropped, st.dropped),
            )
        }
    }

    private fun handleModeStateLocked(env: Envelope) {
        val caps = env.payload.obj("capabilities") ?: return
        val parsed: Capabilities = try {
            Capabilities.fromJson(caps)
        } catch (e: ProtocolException) {
            return
        }
        updateLocked { it.copy(capabilities = parsed) }
    }

    private fun handleErrorMessageLocked(gen: Int, env: Envelope) {
        val err = ErrorPayload.fromPayload(env.payload)
        val code = ErrorCode.fromWire(err.code)
        val cur = _state.value
        when {
            code != null && isFatalErrorCode(code) && cur.stage != ControllerStage.IN_SESSION -> {
                failFatalLocked(err.code, err.message)
            }
            cur.stage == ControllerStage.REQUESTING -> {
                // session.request rejected (HOST_OFFLINE / SESSION_BUSY / FORBIDDEN ...): back to READY.
                updateLocked {
                    it.copy(
                        stage = ControllerStage.READY,
                        lastErrorCode = err.code,
                        lastErrorMessage = err.message,
                    )
                }
                notifyErrorLocked(err.code, err.message)
            }
            code == ErrorCode.SESSION_NOT_FOUND -> {
                updateLocked {
                    it.copy(
                        stage = ControllerStage.READY,
                        sessionId = null,
                        capabilities = null,
                        streamState = null,
                        lastErrorCode = err.code,
                        lastErrorMessage = err.message,
                    )
                }
                notifyErrorLocked(err.code, err.message)
            }
            else -> reportErrorLocked(err.code, err.message)
        }
    }

    private fun handleBinaryLocked(bytes: ByteArray) {
        val frame: ControllerFrame = try {
            ControllerFrames.decode(bytes)
        } catch (e: FrameException) {
            reportErrorLocked(e.errorCode.wire, e.reason)
            if (e.fatal) {
                // Protocol §7: FRAME_TOO_LARGE is fatal for the connection (close 4009).
                connectionGen++
                cancelTimersLocked()
                runCatching { transport?.close(CloseCode.FRAME_TOO_LARGE, "frame too large") }
                transport = null
                shutdownSchedulerLocked()
                updateLocked {
                    it.copy(
                        stage = ControllerStage.FAILED,
                        sessionId = null,
                        capabilities = null,
                        streamState = null,
                        lastErrorCode = e.errorCode.wire,
                        lastErrorMessage = e.reason,
                    )
                }
                notifyErrorLocked(e.errorCode.wire, e.reason)
            }
            return
        }
        val cur = _state.value
        if (!cur.inSession) return
        val prevSeq = cur.frameSeq
        val gap = if (prevSeq > 0L && frame.seq > prevSeq) frame.seq - prevSeq - 1 else 0L
        val updated = cur.copy(
            frameSeq = maxOf(prevSeq, frame.seq),
            dropped = cur.dropped + gap.coerceAtLeast(0L),
        )
        _state.value = updated
        val l = listener
        runCatching { l?.onState(updated) }
        runCatching { l?.onFrame(frame) }
    }

    private fun isFatalErrorCode(code: ErrorCode): Boolean = when (code) {
        ErrorCode.AUTH_REQUIRED, ErrorCode.AUTH_FAILED, ErrorCode.FORBIDDEN, ErrorCode.UNSUPPORTED_VERSION -> true
        else -> false
    }

    private fun failFatalLocked(code: String, message: String) {
        connectionGen++
        cancelTimersLocked()
        runCatching { transport?.close(CloseCode.AUTH_FAILED, code) }
        transport = null
        shutdownSchedulerLocked()
        updateLocked {
            it.copy(
                stage = ControllerStage.FAILED,
                sessionId = null,
                capabilities = null,
                streamState = null,
                lastErrorCode = code,
                lastErrorMessage = message,
            )
        }
        notifyErrorLocked(code, message)
    }

    private fun reportErrorLocked(code: String?, message: String?) {
        val msg = message ?: ""
        updateLocked { it.copy(lastErrorCode = code, lastErrorMessage = msg) }
        notifyErrorLocked(code, msg)
    }

    private fun notifyErrorLocked(code: String?, message: String) {
        val l = listener
        runCatching { l?.onError(code, message) }
    }

    private fun onDownLocked(gen: Int, closeCode: Int?, reason: String?) {
        if (gen != connectionGen) return
        val cur = _state.value
        if (cur.stage == ControllerStage.RECONNECT_WAIT || cur.stage == ControllerStage.CLOSED ||
            cur.stage == ControllerStage.FAILED || cur.stage == ControllerStage.IDLE
        ) {
            return
        }
        cancelTimersLocked()
        val wasTransport = transport
        transport = null
        runCatching { wasTransport?.cancel() }
        if (closingByUser) {
            shutdownSchedulerLocked()
            updateLocked {
                it.copy(
                    stage = ControllerStage.CLOSED,
                    sessionId = null,
                    capabilities = null,
                    streamState = null,
                )
            }
            return
        }
        val mapped = mapCloseCode(closeCode)
        val message = reason ?: closeCode?.let { "connection closed ($it)" } ?: "connection lost"
        if (closeCode != null && isFatalCloseCode(closeCode)) {
            shutdownSchedulerLocked()
            updateLocked {
                it.copy(
                    stage = ControllerStage.FAILED,
                    sessionId = null,
                    capabilities = null,
                    streamState = null,
                    lastErrorCode = mapped,
                    lastErrorMessage = message,
                )
            }
            notifyErrorLocked(mapped, message)
            return
        }
        reconnectAttempts++
        val delay = backoffMs(reconnectAttempts).coerceAtLeast(0L)
        updateLocked {
            it.copy(
                stage = ControllerStage.RECONNECT_WAIT,
                sessionId = null,
                capabilities = null,
                streamState = null,
                lastErrorCode = mapped,
                lastErrorMessage = message,
                reconnectAttempt = reconnectAttempts,
            )
        }
        notifyErrorLocked(mapped, message)
        scheduleLocked(delay) {
            synchronized(lock) {
                if (gen != connectionGen) return@scheduleLocked
                if (closingByUser) return@scheduleLocked
                if (_state.value.stage != ControllerStage.RECONNECT_WAIT) return@scheduleLocked
                startConnectLocked()
            }
        }
    }

    private fun updateLocked(transform: (ControllerSnapshot) -> ControllerSnapshot) {
        val next = transform(_state.value)
        _state.value = next
        val l = listener
        runCatching { l?.onState(next) }
    }

    companion object {
        private val FATAL_CLOSE_CODES = setOf(
            CloseCode.AUTH_REQUIRED,
            CloseCode.AUTH_FAILED,
            CloseCode.UNSUPPORTED_VERSION,
            CloseCode.FORBIDDEN,
            CloseCode.DEVICE_REPLACED,
        )

        fun isFatalCloseCode(code: Int): Boolean = code in FATAL_CLOSE_CODES

        fun mapCloseCode(code: Int?): String = when (code) {
            null -> "DISCONNECTED"
            CloseCode.AUTH_REQUIRED -> ErrorCode.AUTH_REQUIRED.wire
            CloseCode.AUTH_FAILED -> ErrorCode.AUTH_FAILED.wire
            CloseCode.UNSUPPORTED_VERSION -> ErrorCode.UNSUPPORTED_VERSION.wire
            CloseCode.FORBIDDEN -> ErrorCode.FORBIDDEN.wire
            CloseCode.DEVICE_REPLACED -> ErrorCode.DEVICE_REPLACED.wire
            CloseCode.HEARTBEAT_TIMEOUT -> ErrorCode.HEARTBEAT_TIMEOUT.wire
            CloseCode.RATE_LIMITED -> ErrorCode.RATE_LIMITED.wire
            CloseCode.SHUTDOWN -> ErrorCode.SHUTDOWN.wire
            else -> "DISCONNECTED"
        }

        /** Reconnect backoff per PROTOCOL §8: 0.5, 1, 2, 4, 8, 10 (cap) seconds. */
        fun backoffBaseMs(attempt: Int): Long {
            val exp = (attempt - 1).coerceIn(0, 5)
            return minOf(500L shl exp, 10_000L)
        }
    }
}
