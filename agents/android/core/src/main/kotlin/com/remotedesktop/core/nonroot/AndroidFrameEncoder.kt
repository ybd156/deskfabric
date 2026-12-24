package com.remotedesktop.core.nonroot

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import com.remotedesktop.core.backend.EncodedFrame
import com.remotedesktop.core.backend.FrameEncoder
import java.io.ByteArrayOutputStream
import kotlin.math.roundToInt

/**
 * Android [FrameEncoder]: PNG (from `screencap -p`) or an ARGB_8888 [Bitmap]
 * (from MediaProjection's ImageReader) → scaled JPEG frame within the stream bounds.
 *
 * Takes ownership of the input [Bitmap]: it is recycled after encoding.
 */
class AndroidFrameEncoder : FrameEncoder {

    override fun transcodePng(png: ByteArray, maxLongEdge: Int, quality: Int): EncodedFrame {
        val src = BitmapFactory.decodeByteArray(png, 0, png.size)
            ?: throw IllegalArgumentException("PNG decode failed (${png.size} bytes)")
        return encode(src, maxLongEdge, quality)
    }

    /**
     * Encode [src] as JPEG, downscaling so the long edge ≤ [maxLongEdge].
     * Recycles [src] unless [recycleSrc] is false (session-owned reusable capture buffers).
     */
    fun encode(src: Bitmap, maxLongEdge: Int, quality: Int, recycleSrc: Boolean = true): EncodedFrame {
        val scaled = scaleToLongEdge(src, maxLongEdge)
        val out = ByteArrayOutputStream(64 * 1024)
        val ok = scaled.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(40, 85), out)
        val width = scaled.width
        val height = scaled.height
        if (scaled !== src) scaled.recycle()
        if (recycleSrc && !src.isRecycled) src.recycle()
        if (!ok) throw IllegalStateException("JPEG encode failed")
        return EncodedFrame(width, height, out.toByteArray())
    }

    private fun scaleToLongEdge(src: Bitmap, maxLongEdge: Int): Bitmap {
        val longEdge = maxOf(src.width, src.height)
        if (longEdge <= maxLongEdge || longEdge <= 0) return src
        val scale = maxLongEdge.toDouble() / longEdge
        val w = maxOf(1, (src.width * scale).roundToInt())
        val h = maxOf(1, (src.height * scale).roundToInt())
        return Bitmap.createScaledBitmap(src, w, h, true)
    }
}
