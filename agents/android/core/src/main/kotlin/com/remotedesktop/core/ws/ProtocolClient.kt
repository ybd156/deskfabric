package com.remotedesktop.core.ws

import com.remotedesktop.core.protocol.CloseCode
import com.remotedesktop.core.protocol.Envelope
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.ErrorPayload
import com.remotedesktop.core.protocol.FrameCodec
import com.remotedesktop.core.protocol.FrameException
import com.remotedesktop.core.protocol.HelloOk
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.Json
import com.remotedesktop.core.protocol.JsonValue
import com.remotedesktop.core.protocol.MessageType
import com.remotedesktop.core.protocol.Messages
import com.remotedesktop.core.protocol.Protocol
import com.remotedesktop.core.protocol.ProtocolException

/**
 * Host-side WebSocket protocol client (PROTOCOL §5.1, §8, §10).
 *
 * Lifecycle: `connect()` → WS open → send `hello` → `hello.ok` → READY → frames/envelopes.
 *
 * - Heartbeat: every `heartbeat_interval_ms` clamped to [5 s, 15 s] (PROTOCOL §8) an
 *   application-level `ping{echo:now}` is sent; any inbound text/binary frame proves liveness.
 *   A ping unanswered for `heartbeat_timeout_ms` forces a reconnect.
 * - Reconnect: 0.5, 1, 2, 4, 8 s, capped at 10 s, ±20 % jitter; a fresh `hello` is sent on
 *   every new connection (no session resumption — PROTOCOL §5.4).
 * - Non-retryable closes (`AUTH_REQUIRED 4001`, `AUTH_FAILED 4002`, `UNSUPPORTED_VERSION 4005`,
 *   `FORBIDDEN 4006`, `DEVICE_REPLACED 4011`) stop the client and report a fatal
 *   [ProtocolException]; everything else (network errors, heartbeat timeout 4012, relay
 *   shutdown 4014, rate limit 4004, …) reconnects with backoff.
 * - Inbound binary frames are validated with [FrameCodec.validate] before being forwarded;
 *   malformed frames raise a non-fatal INVALID_FRAME error and are dropped.
 *
 * Thread-safe: transport and scheduler callbacks may arrive on any thread.
 */
class ProtocolClient(
    private val transportFactory: () -> Transport,
    private val listener: Listener,
    private val scheduler: Scheduler = ExecutorScheduler(),
    private val clock: () -> Long = { System.currentTimeMillis() },
    private val jitter: () -> Double = { 0.8 + Math.random() * 0.4 },
) {
    data class Config(
        val url: String,
        val deviceId: String,
        val token: String,
        val clientName: String,
        val platform: HostPlatform,
        val version: String? = null,
    )

    interface Listener {
        /** `hello.ok` received: limits are authoritative for heartbeat timing. */
        fun onReady(limits: HelloOk.Limits)

        /** Any post-handshake envelope other than internal ping/pong. */
        fun onEnvelope(env: Envelope)

        /** A structurally valid inbound binary frame (hosts normally never receive these). */
        fun onFrame(frame: ByteArray) {}

        /** Application-level `pong` received; RTT = local receive time − echo. */
        fun onPong(rttMs: Long) {}

        /** Protocol/validation error. [fatal] means the client stopped (no reconnect). */
        fun onProtocolError(error: ProtocolException, fatal: Boolean) {}

        /** Connection lost or closed. [willReconnect] tells whether a retry is scheduled. */
        fun onDisconnected(code: Int?, reason: String, willReconnect: Boolean) {}
    }

    enum class State { IDLE, CONNECTING, HANDSHAKING, READY, RECONNECT_WAIT, CLOSED }

    private val lock = Any()

    @Volatile
    var state: State = State.IDLE
        private set

    private var config: Config? = null
    private var transport: Transport? = null
    private var generation = 0
    private var attempt = 0
    private var limits: HelloOk.Limits? = null
    private var helloTimeout: Cancellable? = null
    private var ticker: Cancellable? = null
    private var reconnectTask: Cancellable? = null
    private var pendingPingSince: Long? = null
    private var lastPingSentAt = 0L
    private var pingCounter = 0

    val isReady: Boolean get() = state == State.READY

    /** Start (or restart) the connection loop. No-op while already connecting/ready. */
    fun connect(config: Config) {
        synchronized(lock) {
            this.config = config
            if (state == State.CONNECTING || state == State.HANDSHAKING || state == State.READY) return
            if (state == State.RECONNECT_WAIT) return
            attempt = 0
            openOnce()
        }
    }

    /** Send a control envelope. Returns false when the socket is not READY or the send failed. */
    fun send(env: Envelope): Boolean = synchronized(lock) {
        if (state != State.READY) return false
        transport?.sendText(env.encode()) ?: false
    }

    /** Send a binary frame (already encoded with [FrameCodec.build]). */
    fun sendFrame(frame: ByteArray): Boolean = synchronized(lock) {
        if (state != State.READY) return false
        transport?.sendBinary(frame) ?: false
    }

    /** Explicit shutdown: no reconnect, normal close 1000. Idempotent. */
    fun close(reason: String = "client closed") {
        synchronized(lock) {
            val t = transport
            generation++
            cancelTasks()
            transport = null
            state = State.CLOSED
            t?.close(CloseCode.NORMAL, reason)
            listener.onDisconnected(CloseCode.NORMAL, reason, false)
        }
    }

    // ---- internals -----------------------------------------------------------------------

    private fun openOnce() {
        val cfg = config ?: return
        cancelTasks()
        state = State.CONNECTING
        val gen = ++generation
        val t = transportFactory()
        transport = t
        t.connect(cfg.url, adapterFor(gen))
    }

    private fun adapterFor(gen: Int) = object : TransportListener {
        override fun onOpen() = handleOpen(gen)
        override fun onText(text: String) = handleText(gen, text)
        override fun onBinary(bytes: ByteArray) = handleBinary(gen, bytes)
        override fun onClosed(code: Int, reason: String) = handleDisconnect(gen, code, reason)
        override fun onFailure(error: Throwable) = handleDisconnect(gen, null, error.message ?: "transport failure")
    }

    private fun handleOpen(gen: Int) {
        synchronized(lock) {
            if (gen != generation) return
            val cfg = config ?: return
            val t = transport ?: return
            state = State.HANDSHAKING
            val hello = Messages.helloHost(
                deviceId = cfg.deviceId,
                token = cfg.token,
                clientName = cfg.clientName,
                platform = cfg.platform,
                version = cfg.version,
            )
            if (!t.sendText(hello.encode())) {
                handleDisconnect(gen, null, "failed to send hello")
                return
            }
            helloTimeout?.cancel()
            helloTimeout = scheduler.schedule(Protocol.HELLO_TIMEOUT_MS) {
                synchronized(lock) {
                    if (gen == generation && state == State.HANDSHAKING) {
                        forceReconnect(gen, "hello timeout")
                    }
                }
            }
        }
    }

    private fun handleText(gen: Int, text: String) {
        synchronized(lock) {
            if (gen != generation) return
            if (state != State.HANDSHAKING && state != State.READY) return
            val now = clock()
            pendingPingSince = null
            val env = try {
                Envelope.parse(text)
            } catch (e: ProtocolException) {
                listener.onProtocolError(e, false)
                return
            }
            if (state == State.HANDSHAKING) {
                when (env.type) {
                    MessageType.HELLO_OK -> {
                        val ok = try {
                            HelloOk.fromPayload(env.payload)
                        } catch (e: ProtocolException) {
                            failFatal(e)
                            return
                        }
                        onReady(gen, ok, now)
                    }
                    MessageType.ERROR -> {
                        val payload = ErrorPayload.fromPayload(env.payload)
                        val code = ErrorCode.fromWire(payload.code) ?: ErrorCode.INTERNAL
                        val error = ProtocolException(code, payload.message, payload.ref)
                        if (fatalConnectError(code)) failFatal(error) else listener.onProtocolError(error, false)
                    }
                    else -> listener.onProtocolError(
                        ProtocolException(ErrorCode.INVALID_REQUEST, "unexpected '${env.type}' before hello.ok"),
                        false,
                    )
                }
                return
            }
            // READY
            when (env.type) {
                MessageType.PING -> {
                    val echo: JsonValue = env.payload["echo"] ?: Json.num(now)
                    sendRaw(Envelope(MessageType.PONG, id = env.id, payload = Json.obj("echo" to echo)))
                }
                MessageType.PONG -> {
                    val echo = env.payload.long("echo")
                    listener.onPong(if (echo != null) (now - echo).coerceAtLeast(0) else 0)
                }
                MessageType.ERROR -> {
                    val payload = ErrorPayload.fromPayload(env.payload)
                    val code = ErrorCode.fromWire(payload.code) ?: ErrorCode.INTERNAL
                    listener.onProtocolError(ProtocolException(code, payload.message, payload.ref), false)
                }
                else -> listener.onEnvelope(env)
            }
        }
    }

    private fun onReady(gen: Int, ok: HelloOk, now: Long) {
        helloTimeout?.cancel()
        helloTimeout = null
        reconnectTask?.cancel()
        reconnectTask = null
        limits = ok.limits
        state = State.READY
        attempt = 0
        pendingPingSince = null
        lastPingSentAt = now
        val period = minOf(1_000L, ok.limits.heartbeatIntervalMs.coerceAtLeast(100L))
        ticker?.cancel()
        ticker = scheduler.scheduleAtFixedRate(period) { tick(gen) }
        listener.onReady(ok.limits)
    }

    private fun handleBinary(gen: Int, bytes: ByteArray) {
        synchronized(lock) {
            if (gen != generation || state != State.READY) return
            pendingPingSince = null
            try {
                FrameCodec.validate(bytes)
            } catch (e: FrameException) {
                listener.onProtocolError(ProtocolException(e.errorCode, e.reason), e.fatal)
                return
            }
            listener.onFrame(bytes)
        }
    }

    /** Heartbeat tick: send `ping` when due; reconnect when a ping stays unanswered. */
    private fun tick(gen: Int) {
        synchronized(lock) {
            if (gen != generation || state != State.READY) return
            val now = clock()
            val lim = limits ?: return
            val pending = pendingPingSince
            if (pending != null && now - pending > lim.heartbeatTimeoutMs) {
                forceReconnect(gen, "heartbeat timeout")
                return
            }
            if (pending == null && now - lastPingSentAt >= pingIntervalMs(lim)) {
                pendingPingSince = now
                lastPingSentAt = now
                val id = "h-p${++pingCounter}"
                sendRaw(Messages.ping(now, id))
            }
        }
    }

    private fun pingIntervalMs(lim: HelloOk.Limits): Long =
        lim.heartbeatIntervalMs.coerceIn(MIN_PING_INTERVAL_MS, MAX_PING_INTERVAL_MS)

    private fun forceReconnect(gen: Int, reason: String) {
        val t = transport
        generation++
        cancelTasks()
        transport = null
        t?.cancel()
        scheduleReconnect(reason)
    }

    private fun handleDisconnect(gen: Int, code: Int?, reason: String) {
        synchronized(lock) {
            if (gen != generation) return
            transport = null
            cancelTasks()
            if (!retryableClose(code)) {
                state = State.CLOSED
                listener.onDisconnected(code, reason, false)
                val error = ProtocolException(closeCodeToError(code), reason.ifEmpty { "connection closed ($code)" })
                listener.onProtocolError(error, true)
                return
            }
            scheduleReconnect(reason, code)
        }
    }

    private fun failFatal(error: ProtocolException) {
        val t = transport
        generation++
        cancelTasks()
        transport = null
        state = State.CLOSED
        val closeCode = if (error.code == ErrorCode.UNSUPPORTED_VERSION) CloseCode.UNSUPPORTED_VERSION else CloseCode.NORMAL
        t?.close(closeCode, (error.message ?: error.code.wire).take(120))
        listener.onDisconnected(null, error.message ?: error.code.wire, false)
        listener.onProtocolError(error, true)
    }

    private fun scheduleReconnect(reason: String, code: Int? = null) {
        state = State.RECONNECT_WAIT
        val delay = backoffDelay(attempt)
        attempt++
        reconnectTask?.cancel()
        reconnectTask = scheduler.schedule(delay) {
            synchronized(lock) {
                if (state == State.RECONNECT_WAIT) openOnce()
            }
        }
        listener.onDisconnected(code, reason, true)
    }

    private fun sendRaw(env: Envelope): Boolean = transport?.sendText(env.encode()) ?: false

    private fun cancelTasks() {
        helloTimeout?.cancel()
        helloTimeout = null
        ticker?.cancel()
        ticker = null
        reconnectTask?.cancel()
        reconnectTask = null
    }

    /** Backoff sequence 0.5, 1, 2, 4, 8 s → cap 10 s, scaled by ±20 % jitter. */
    internal fun backoffDelay(attemptIndex: Int): Long {
        val base = minOf(MAX_BACKOFF_MS, BASE_BACKOFF_MS shl attemptIndex.coerceIn(0, 5))
        return (base * jitter()).toLong().coerceAtLeast(1L)
    }

    companion object {
        const val BASE_BACKOFF_MS = 500L
        const val MAX_BACKOFF_MS = 10_000L
        const val MIN_PING_INTERVAL_MS = 5_000L
        const val MAX_PING_INTERVAL_MS = 15_000L

        private val NON_RETRYABLE_CLOSE = setOf(
            CloseCode.AUTH_REQUIRED,
            CloseCode.AUTH_FAILED,
            CloseCode.UNSUPPORTED_VERSION,
            CloseCode.FORBIDDEN,
            CloseCode.DEVICE_REPLACED,
        )

        internal fun retryableClose(code: Int?): Boolean = code == null || code !in NON_RETRYABLE_CLOSE

        private fun fatalConnectError(code: ErrorCode): Boolean =
            code == ErrorCode.AUTH_REQUIRED ||
                code == ErrorCode.AUTH_FAILED ||
                code == ErrorCode.UNSUPPORTED_VERSION ||
                code == ErrorCode.FORBIDDEN ||
                code == ErrorCode.DEVICE_REPLACED

        internal fun closeCodeToError(code: Int?): ErrorCode = when (code) {
            CloseCode.AUTH_REQUIRED -> ErrorCode.AUTH_REQUIRED
            CloseCode.AUTH_FAILED -> ErrorCode.AUTH_FAILED
            CloseCode.RATE_LIMITED -> ErrorCode.RATE_LIMITED
            CloseCode.UNSUPPORTED_VERSION -> ErrorCode.UNSUPPORTED_VERSION
            CloseCode.FORBIDDEN -> ErrorCode.FORBIDDEN
            CloseCode.SESSION_BUSY -> ErrorCode.SESSION_BUSY
            CloseCode.HOST_OFFLINE -> ErrorCode.HOST_OFFLINE
            CloseCode.FRAME_TOO_LARGE -> ErrorCode.FRAME_TOO_LARGE
            CloseCode.PAYLOAD_TOO_LARGE -> ErrorCode.PAYLOAD_TOO_LARGE
            CloseCode.DEVICE_REPLACED -> ErrorCode.DEVICE_REPLACED
            CloseCode.HEARTBEAT_TIMEOUT -> ErrorCode.HEARTBEAT_TIMEOUT
            CloseCode.SESSION_NOT_FOUND -> ErrorCode.SESSION_NOT_FOUND
            CloseCode.SHUTDOWN -> ErrorCode.SHUTDOWN
            CloseCode.INTERNAL_ERROR -> ErrorCode.INTERNAL
            else -> ErrorCode.INTERNAL
        }
    }
}
