package com.remotedesktop.core.root

/**
 * Local audit trail for every root command (ARCHITECTURE §5.2: "所有命令与结果写入
 * 本地审计日志（不含屏幕内容；参数脱敏：text 只记长度）").
 */
data class AuditEntry(
    val tsMs: Long,
    val action: String,
    val argv: List<String>,
    val exitCode: Int?,
    val durationMs: Long,
    val ok: Boolean,
)

interface AuditSink {
    fun record(entry: AuditEntry)
}

/** Bounded in-memory ring; the phone shell can forward entries to a log file/Logcat. */
class InMemoryAuditLog(private val capacity: Int = 256) : AuditSink {
    private val deque = ArrayDeque<AuditEntry>()

    override fun record(entry: AuditEntry) {
        if (capacity <= 0) return
        if (deque.size >= capacity) deque.removeFirst()
        deque.addLast(entry)
    }

    fun entries(): List<AuditEntry> = deque.toList()

    fun clear() = deque.clear()
}

/** Redacts sensitive argument payloads before they reach the audit log. */
object AuditRedactor {
    private const val TEXT_PLACEHOLDER_PREFIX = "<text:"

    /**
     * `["input", "text", "<payload>"]` → `["input", "text", "<text:N chars>"]`.
     * Everything else (id, wm size, screencap, tap/swipe/roll coordinates,
     * keyevent names) is safe to keep verbatim.
     */
    fun redact(argv: List<String>): List<String> {
        if (argv.size >= 3 && argv[0] == "input" && argv[1] == "text") {
            val payload = argv[2]
            val rest = if (argv.size > 3) argv.subList(3, argv.size) else emptyList()
            return listOf(argv[0], argv[1], "$TEXT_PLACEHOLDER_PREFIX${payload.length} chars>") + rest
        }
        return argv
    }
}
