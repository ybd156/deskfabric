package com.remotedesktop.core.nonroot

import android.content.Context
import com.remotedesktop.core.backend.CaptureBackend
import com.remotedesktop.core.protocol.CaptureCapabilities
import com.remotedesktop.core.backend.EncodedFrame
import com.remotedesktop.core.backend.JpegReencoder
import com.remotedesktop.core.backend.NonRootCapabilities
import com.remotedesktop.core.protocol.BackendError
import com.remotedesktop.core.protocol.CaptureBackendKind
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.StreamSpec

/**
 * MediaProjection capture backend (ARCHITECTURE §5.3).
 *
 * Readiness = a live [ProjectionSession] (user consent granted and not revoked).
 * `FLAG_SECURE` windows appear black in the captured frames; the host reports
 * `secure_content_black = true` so the controller can render a placeholder.
 */
class MediaProjectionCapture(
    private val context: Context,
    private val encoder: AndroidFrameEncoder,
) : CaptureBackend {

    override val kind: String = CaptureBackendKind.MEDIA_PROJECTION

    @Volatile private var spec: StreamSpec = Preset.BALANCED.spec

    override fun isReady(): Boolean = ProjectionService.session() != null

    override fun start(spec: StreamSpec) {
        this.spec = spec
        val session = ProjectionService.session() ?: throw BackendError(
            "nonroot_permission_missing",
            "MediaProjection is not authorized (consent missing or revoked)",
            FallbackReason.NONROOT_PERMISSION_MISSING.wire,
        )
        val (w, h) = targetSize(spec)
        session.ensureSize(w, h)
    }

    override fun configure(spec: StreamSpec) {
        this.spec = spec
        val session = ProjectionService.session() ?: return
        val (w, h) = targetSize(spec)
        session.ensureSize(w, h)
    }

    override fun stop() {
        ProjectionService.stop(context)
    }

    override fun captureFrame(): EncodedFrame {
        val session = ProjectionService.session() ?: throw BackendError(
            "nonroot_permission_missing",
            "MediaProjection session ended",
            FallbackReason.NONROOT_PERMISSION_MISSING.wire,
        )
        val bmp = session.grabBitmap()
            ?: throw BackendError("capture_failed", "no MediaProjection frame available", null)
        return try {
            // The session reuses its capture buffers across frames, so do not recycle them here.
            encoder.encode(bmp, spec.longEdge, spec.quality, recycleSrc = false)
        } catch (e: Exception) {
            throw BackendError("capture_failed", "JPEG encode failed: ${e.message}", null)
        }
    }

    override fun reencode(frame: EncodedFrame, quality: Int): EncodedFrame? = JpegReencoder.reencode(frame, quality)

    override fun capabilities(): CaptureCapabilities = NonRootCapabilities.CAPTURE

    /** VirtualDisplay size: display metrics scaled so the long edge ≤ spec.longEdge, both even. */
    private fun targetSize(spec: StreamSpec): Pair<Int, Int> {
        val dm = context.resources.displayMetrics
        val w = dm.widthPixels
        val h = dm.heightPixels
        val longEdge = maxOf(w, h)
        if (longEdge <= spec.longEdge || longEdge <= 0) return even(w) to even(h)
        val scale = spec.longEdge.toDouble() / longEdge
        return even((w * scale).toInt()) to even((h * scale).toInt())
    }

    private fun even(v: Int): Int = (v and 1.inv()).coerceAtLeast(2)
}
