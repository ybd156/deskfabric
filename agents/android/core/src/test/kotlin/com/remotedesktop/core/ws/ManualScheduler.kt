package com.remotedesktop.core.ws

/**
 * Deterministic [Scheduler] plus virtual clock for unit tests.
 *
 * Call [advance] to move time forward; every task that becomes due runs synchronously in
 * (time, registration) order. Use [now] as the `clock` lambda of [ProtocolClient].
 */
class ManualScheduler(startMs: Long = 0L) : Scheduler {

    private class Entry(
        var at: Long,
        val period: Long?,
        val seq: Long,
        var cancelled: Boolean,
        val body: () -> Unit,
    )

    private val entries = ArrayList<Entry>()
    private var seq = 0L

    var now: Long = startMs
        private set

    override fun schedule(delayMs: Long, task: () -> Unit): Cancellable {
        val e = Entry(now + delayMs.coerceAtLeast(0), null, seq++, false, task)
        entries.add(e)
        return Cancellable { e.cancelled = true }
    }

    override fun scheduleAtFixedRate(periodMs: Long, task: () -> Unit): Cancellable {
        val period = periodMs.coerceAtLeast(1)
        val e = Entry(now + period, period, seq++, false, task)
        entries.add(e)
        return Cancellable { e.cancelled = true }
    }

    val pendingCount: Int get() = entries.count { !it.cancelled }

    /** Advance virtual time by [ms], running every due task. */
    fun advance(ms: Long) {
        val target = now + ms
        while (true) {
            val next = entries
                .filter { !it.cancelled && it.at <= target }
                .minWithOrNull(compareBy<Entry>({ it.at }, { it.seq }))
                ?: break
            now = maxOf(now, next.at)
            if (next.period == null) {
                entries.remove(next)
            } else {
                next.at += next.period
            }
            if (!next.cancelled) next.body()
            entries.removeAll { it.cancelled }
        }
        now = target
    }
}
