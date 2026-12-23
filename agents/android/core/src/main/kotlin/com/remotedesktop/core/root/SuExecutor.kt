package com.remotedesktop.core.root

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.InputStream

/** Result of one `su` invocation. */
data class ExecResult(
    /** Process exit code; -1 when the process could not be launched or timed out. */
    val exitCode: Int,
    val stdout: ByteArray,
    val stderr: String,
    val timedOut: Boolean,
    val launchError: String? = null,
    val durationMs: Long = 0L,
) {
    val ok: Boolean get() = launchError == null && !timedOut && exitCode == 0

    fun stdoutText(): String = String(stdout, Charsets.UTF_8)

    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is ExecResult) return false
        return exitCode == other.exitCode && stdout.contentEquals(other.stdout) &&
            stderr == other.stderr && timedOut == other.timedOut &&
            launchError == other.launchError && durationMs == other.durationMs
    }

    override fun hashCode(): Int {
        var r = exitCode
        r = 31 * r + stdout.contentHashCode()
        r = 31 * r + stderr.hashCode()
        r = 31 * r + timedOut.hashCode()
        r = 31 * r + (launchError?.hashCode() ?: 0)
        r = 31 * r + durationMs.hashCode()
        return r
    }
}

/** Seam over `ProcessBuilder` so the root backend is unit-testable without a device. */
interface SuExecutor {
    fun exec(argv: List<String>, timeoutMs: Long): ExecResult

    /** True when a `su` binary is installed (used only to classify a failed probe). */
    fun suBinaryPresent(): Boolean
}

/** Real executor: launches `argv` directly (no shell), drains stdout/stderr concurrently. */
class ProcessSuExecutor : SuExecutor {
    override fun exec(argv: List<String>, timeoutMs: Long): ExecResult {
        val started = System.nanoTime()
        val process: Process = try {
            ProcessBuilder(argv).start()
        } catch (e: Exception) {
            return ExecResult(-1, ByteArray(0), "", false, launchError = e.message ?: e.javaClass.simpleName, durationMs = elapsedMs(started))
        }
        val outBuf = ByteArrayOutputStream()
        val errBuf = ByteArrayOutputStream()
        val outThread = drain(process.inputStream, outBuf)
        val errThread = drain(process.errorStream, errBuf)
        val finished: Boolean = try {
            process.waitFor(timeoutMs, java.util.concurrent.TimeUnit.MILLISECONDS)
        } catch (e: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
        if (!finished) {
            process.destroyForcibly()
            try {
                process.waitFor(500, java.util.concurrent.TimeUnit.MILLISECONDS)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
            joinQuietly(outThread)
            joinQuietly(errThread)
            return ExecResult(-1, outBuf.toByteArray(), String(errBuf.toByteArray(), Charsets.UTF_8), true, durationMs = elapsedMs(started))
        }
        joinQuietly(outThread)
        joinQuietly(errThread)
        val code = try {
            process.exitValue()
        } catch (e: IllegalThreadStateException) {
            -1
        }
        return ExecResult(code, outBuf.toByteArray(), String(errBuf.toByteArray(), Charsets.UTF_8), false, durationMs = elapsedMs(started))
    }

    override fun suBinaryPresent(): Boolean {
        val candidates = listOf(
            "/system/bin/su", "/system/xbin/su", "/sbin/su", "/su/bin/su",
            "/data/adb/magisk/su", "/system/sbin/su", "/vendor/bin/su",
        )
        if (candidates.any { File(it).exists() }) return true
        val res = exec(listOf("which", "su"), 2_000L)
        return res.ok && res.stdoutText().trim().isNotEmpty()
    }

    private fun elapsedMs(startedNanos: Long): Long = (System.nanoTime() - startedNanos) / 1_000_000L

    private fun drain(input: InputStream, sink: ByteArrayOutputStream): Thread {
        val t = Thread {
            try {
                input.use { stream ->
                    val buf = ByteArray(16 * 1024)
                    while (true) {
                        val n = stream.read(buf)
                        if (n < 0) break
                        synchronized(sink) { sink.write(buf, 0, n) }
                    }
                }
            } catch (_: Exception) {
                // Stream closed after destroyForcibly; partial output is kept.
            }
        }
        t.isDaemon = true
        t.start()
        return t
    }

    private fun joinQuietly(t: Thread) {
        try {
            t.join(1_000L)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
    }
}
