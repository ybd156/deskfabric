package com.remotedesktop.core.backend

import android.graphics.BitmapFactory
import java.io.ByteArrayOutputStream

/**
 * Re-encodes an already captured JPEG frame at a lower quality (host-side bitrate budget).
 * Pure Android bitmap work; returns null on any decode/encode failure instead of throwing.
 */
object JpegReencoder {
    fun reencode(frame: EncodedFrame, quality: Int): EncodedFrame? {
        val bitmap = try {
            BitmapFactory.decodeByteArray(frame.jpeg, 0, frame.jpeg.size)
        } catch (_: Throwable) {
            null
        } ?: return null
        try {
            val out = ByteArrayOutputStream(64 * 1024)
            val ok = try {
                bitmap.compress(android.graphics.Bitmap.CompressFormat.JPEG, quality.coerceIn(40, 85), out)
            } catch (_: Throwable) {
                false
            }
            if (!ok) return null
            val jpeg = out.toByteArray()
            if (jpeg.isEmpty()) return null
            return EncodedFrame(frame.width, frame.height, jpeg, frame.tsMs)
        } finally {
            try {
                bitmap.recycle()
            } catch (_: Throwable) {
                // best effort
            }
        }
    }
}
