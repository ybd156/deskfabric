package com.remotedesktop.core.root

import com.remotedesktop.core.backend.BackendProbe
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.backend.EncodedFrame
import com.remotedesktop.core.backend.FrameEncoder
import com.remotedesktop.core.backend.HostBackend
import com.remotedesktop.core.backend.JpegReencoder
import com.remotedesktop.core.protocol.InputCapabilities
import com.remotedesktop.core.backend.RootCapabilities
import com.remotedesktop.core.protocol.ActionError
import com.remotedesktop.core.protocol.BackendError
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.InputAction
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.StreamSpec

/**
 * Root host backend (ARCHITECTURE §5.2):
 *  - detection: `su -c id` (5 s), stdout must contain `uid=0`;
 *  - capture: `su -c "screencap -p"` (3 s) → PNG on stdout → JPEG via [FrameEncoder];
 *  - input: `input tap|swipe|roll|keyevent|text` built exclusively through
 *    [RootWhitelist.planForInput] (no free-form shell);
 *  - every command and its result is recorded to [audit] (text payload redacted).
 *
 * All failures throw [BackendError] with `fallbackReason = "root_command_failed"` so the
 * host shell can feed `BackendEvent.RootCmdFailed` / `RootLost` to the state machine.
 */
class RootBackend(
    private val su: SuExecutor,
    private val encoder: FrameEncoder,
    private val audit: AuditSink = InMemoryAuditLog(),
    private val clock: () -> Long = { System.currentTimeMillis() },
    @Volatile var flavor: SuFlavor = SuFlavor.SU_C,
) : HostBackend {

    override val kind: BackendKind = BackendKind.ROOT

    @Volatile private var screenW: Int = 0
    @Volatile private var screenH: Int = 0
    @Volatile private var spec: StreamSpec = Preset.BALANCED.spec

    val screenWidth: Int get() = screenW
    val screenHeight: Int get() = screenH

    override val captureCapabilities: CaptureCapabilities get() = RootCapabilities.CAPTURE
    override val inputCapabilities: InputCapabilities get() = RootCapabilities.INPUT

    /** `su -c id` with a 5 s timeout. Never throws. */
    override fun probe(): BackendProbe {
        val plan = RootWhitelist.planId()
        val res = su.exec(plan.suArgv, RootWhitelist.PROBE_TIMEOUT_MS)
        val uid0 = res.ok && RootWhitelist.parseSuIdOutput(res.stdoutText())
        record(plan, res, uid0)
        if (uid0) return BackendProbe(true, null)
        // A launched process means su exists (the daemon answered); only ENOENT means "unsupported".
        val present = res.launchError == null || su.suBinaryPresent()
        return BackendProbe(false, RootWhitelist.classifyProbeFailure(present))
    }

    /**
     * Resolve screen size (`wm size`, 3 s) and store [spec]. Throws [BackendError] with
     * `root_command_failed` when the size cannot be determined.
     */
    override fun start(spec: StreamSpec) {
        this.spec = spec
        val plan = RootWhitelist.planWmSize()
        val res = su.exec(plan.suArgv, RootWhitelist.COMMAND_TIMEOUT_MS)
        val size = if (res.ok) RootWhitelist.parseWmSize(res.stdoutText()) else null
        record(plan, res, size != null)
        if (size == null) {
            throw BackendError(
                "root_command_failed",
                "wm size failed (exit=${res.exitCode}${if (res.timedOut) ",timeout" else ""})",
                FallbackReason.ROOT_COMMAND_FAILED.wire,
            )
        }
        screenW = size.first
        screenH = size.second
    }

    override fun stop() {
        // Nothing persistent to release: every capture is a one-shot `screencap -p`.
    }

    override fun configure(spec: StreamSpec) {
        this.spec = spec
    }

    /** One `screencap -p` frame. Throws [BackendError] with `root_command_failed` on failure. */
    override fun captureFrame(): EncodedFrame {
        val plan = RootWhitelist.planScreencap()
        val res = su.exec(plan.suArgv, RootWhitelist.COMMAND_TIMEOUT_MS)
        val ok = res.ok && isPng(res.stdout)
        record(plan, res, ok)
        if (!res.ok) {
            throw BackendError(
                "root_command_failed",
                "screencap failed (exit=${res.exitCode}${if (res.timedOut) ",timeout" else ""})",
                FallbackReason.ROOT_COMMAND_FAILED.wire,
            )
        }
        if (!ok) {
            throw BackendError("root_command_failed", "screencap returned no PNG data", FallbackReason.ROOT_COMMAND_FAILED.wire)
        }
        val s = spec
        return try {
            encoder.transcodePng(res.stdout, s.longEdge, s.quality)
        } catch (e: Exception) {
            throw BackendError("capture_failed", "transcode failed: ${e.message}", null)
        }
    }

    override fun reencode(frame: EncodedFrame, quality: Int): EncodedFrame? =
        JpegReencoder.reencode(frame, quality)

    /**
     * Build and run the whitelisted command(s) for [action]. Validation errors are
     * [ActionError]s from [RootWhitelist] (`UNSUPPORTED_ACTION` / `INVALID_ACTION`);
     * a failed `su` run is `ACTION_FAILED` so the host can count it for fallback.
     */
    override fun dispatch(action: InputAction) {
        val w = screenW
        val h = screenH
        if (w <= 0 || h <= 0) {
            throw ActionError(ErrorCode.ACTION_FAILED, "root backend not started (screen size unknown)")
        }
        val plans: List<CommandPlan> = try {
            RootWhitelist.planForInput(action, w, h, flavor)
        } catch (e: WhitelistException) {
            throw e.toActionError()
        }
        for (plan in plans) {
            val res = su.exec(plan.suArgv, RootWhitelist.COMMAND_TIMEOUT_MS)
            record(plan, res, res.ok)
            if (!res.ok) {
                throw ActionError(
                    ErrorCode.ACTION_FAILED,
                    "root command '${plan.action}' failed (exit=${res.exitCode}${if (res.timedOut) ",timeout" else ""})",
                )
            }
        }
    }

    private fun record(plan: CommandPlan, res: ExecResult, ok: Boolean) {
        audit.record(
            AuditEntry(
                tsMs = clock(),
                action = plan.action,
                argv = AuditRedactor.redact(plan.argv),
                exitCode = if (res.launchError != null) null else res.exitCode,
                durationMs = res.durationMs,
                ok = ok,
            )
        )
    }

    private fun isPng(bytes: ByteArray): Boolean =
        bytes.size >= 8 &&
            bytes[0] == 0x89.toByte() && bytes[1] == 0x50.toByte() &&
            bytes[2] == 0x4E.toByte() && bytes[3] == 0x47.toByte()
}
