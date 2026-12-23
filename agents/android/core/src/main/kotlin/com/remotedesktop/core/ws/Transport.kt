package com.remotedesktop.core.ws

import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit

/** Callback surface of a WebSocket transport (text/binary frames + lifecycle). */
interface TransportListener {
    fun onOpen()
    fun onText(text: String)
    fun onBinary(bytes: ByteArray)
    fun onClosed(code: Int, reason: String)
    fun onFailure(error: Throwable)
}

/**
 * Minimal WebSocket transport abstraction so [ProtocolClient] can be unit-tested without a
 * relay: production uses [OkHttpTransport], tests use an in-memory fake.
 */
interface Transport {
    fun connect(url: String, listener: TransportListener)
    fun sendText(text: String): Boolean
    fun sendBinary(bytes: ByteArray): Boolean
    fun close(code: Int, reason: String)
    fun cancel()
}

/** Cancellable scheduled task handle. */
fun interface Cancellable {
    fun cancel()
}

/** Timer abstraction (reconnect backoff, heartbeat ticker, hello timeout) — injectable for tests. */
interface Scheduler {
    fun schedule(delayMs: Long, task: () -> Unit): Cancellable
    fun scheduleAtFixedRate(periodMs: Long, task: () -> Unit): Cancellable
}

/** Default [Scheduler] backed by a single daemon thread. */
class ExecutorScheduler(threadName: String = "rd-protocol-client") : Scheduler {
    private val executor: ScheduledExecutorService =
        Executors.newSingleThreadScheduledExecutor { r -> Thread(r, threadName).apply { isDaemon = true } }

    override fun schedule(delayMs: Long, task: () -> Unit): Cancellable {
        val future = executor.schedule({ task() }, delayMs.coerceAtLeast(0), TimeUnit.MILLISECONDS)
        return Cancellable { future.cancel(false) }
    }

    override fun scheduleAtFixedRate(periodMs: Long, task: () -> Unit): Cancellable {
        val period = periodMs.coerceAtLeast(1)
        val future = executor.scheduleAtFixedRate({ task() }, period, period, TimeUnit.MILLISECONDS)
        return Cancellable { future.cancel(false) }
    }

    fun shutdown() {
        executor.shutdownNow()
    }
}
