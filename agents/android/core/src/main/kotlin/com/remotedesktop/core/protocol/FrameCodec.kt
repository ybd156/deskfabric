package com.remotedesktop.core.protocol

/**
 * Binary screen frame codec (PROTOCOL.md §7, wire format v1.1).
 *
 * 24-byte big-endian header + JPEG payload:
 * ```
 * 0..1   magic 0x52 0x44 ("RD")
 * 2      version 0x01
 * 3      flags (bit0 KEYFRAME; bits 1..7 must be 0)
 * 4..7   seq u32 BE (per session, starts at 1)
 * 8..15  capture_ts_ms u64 BE (Unix ms)
 * 16..17 width u16 BE (1..7680)
 * 18..19 height u16 BE (1..7680)
 * 20..23 jpeg_bytes u32 BE (== total - 24, 4..524264)
 * 24..   JPEG: starts FF D8, ends FF D9
 * ```
 */
data class FrameHeader(
    val version: Int = FrameCodec.FRAME_VERSION,
    val flags: Int = FrameCodec.FRAME_FLAG_KEYFRAME,
    val seq: Long,
    val captureTsMs: Long,
    val width: Int,
    val height: Int,
    val jpegBytes: Int,
) {
    val isKeyframe: Boolean get() = (flags and FrameCodec.FRAME_FLAG_KEYFRAME) != 0

    fun encode(): ByteArray {
        val out = ByteArray(FrameCodec.FRAME_HEADER_LEN)
        out[0] = 0x52
        out[1] = 0x44
        out[2] = (version and 0xFF).toByte()
        out[3] = (flags and 0xFF).toByte()
        putU32(out, 4, seq and 0xFFFFFFFFL)
        putU64(out, 8, captureTsMs)
        putU16(out, 16, width)
        putU16(out, 18, height)
        putU32(out, 20, jpegBytes.toLong() and 0xFFFFFFFFL)
        return out
    }

    companion object {
        fun decode(data: ByteArray): FrameHeader {
            require(data.size >= FrameCodec.FRAME_HEADER_LEN) { "header needs ${FrameCodec.FRAME_HEADER_LEN} bytes" }
            return FrameHeader(
                version = data[2].toInt() and 0xFF,
                flags = data[3].toInt() and 0xFF,
                seq = getU32(data, 4),
                captureTsMs = getU64(data, 8),
                width = getU16(data, 16),
                height = getU16(data, 18),
                jpegBytes = getU32(data, 20).toInt(),
            )
        }

        private fun putU16(b: ByteArray, off: Int, v: Int) {
            b[off] = ((v ushr 8) and 0xFF).toByte()
            b[off + 1] = (v and 0xFF).toByte()
        }

        private fun putU32(b: ByteArray, off: Int, v: Long) {
            b[off] = ((v ushr 24) and 0xFF).toByte()
            b[off + 1] = ((v ushr 16) and 0xFF).toByte()
            b[off + 2] = ((v ushr 8) and 0xFF).toByte()
            b[off + 3] = (v and 0xFF).toByte()
        }

        private fun putU64(b: ByteArray, off: Int, v: Long) {
            for (i in 0 until 8) b[off + i] = ((v ushr (56 - 8 * i)) and 0xFF).toByte()
        }

        private fun getU16(b: ByteArray, off: Int): Int =
            ((b[off].toInt() and 0xFF) shl 8) or (b[off + 1].toInt() and 0xFF)

        private fun getU32(b: ByteArray, off: Int): Long {
            var v = 0L
            for (i in 0 until 4) v = (v shl 8) or (b[off + i].toLong() and 0xFF)
            return v
        }

        private fun getU64(b: ByteArray, off: Int): Long {
            var v = 0L
            for (i in 0 until 8) v = (v shl 8) or (b[off + i].toLong() and 0xFF)
            return v
        }
    }
}

/** Why a binary frame was rejected. [fatal] frames must close the WS with 4009. */
class FrameException(
    val errorCode: ErrorCode,
    val fatal: Boolean,
    val reason: String,
) : Exception(reason)

object FrameCodec {
    const val FRAME_HEADER_LEN = 24
    const val MIN_FRAME_BYTES = 28
    const val MAX_FRAME_BYTES = 524_288
    const val MAX_JPEG_BYTES = MAX_FRAME_BYTES - FRAME_HEADER_LEN
    const val MAX_FRAME_DIMENSION = 7_680
    const val FRAME_MAGIC_0 = 0x52
    const val FRAME_MAGIC_1 = 0x44
    const val FRAME_VERSION = 0x01
    const val FRAME_FLAG_KEYFRAME = 0x01

    private fun invalid(reason: String): Nothing =
        throw FrameException(ErrorCode.INVALID_FRAME, false, reason)

    /**
     * Validate a complete frame (rules 1–3 of §7). Oversized input always maps
     * to FRAME_TOO_LARGE / fatal (close 4009); everything else is INVALID_FRAME.
     */
    fun validate(data: ByteArray): FrameHeader {
        val len = data.size
        if (len > MAX_FRAME_BYTES) throw FrameException(ErrorCode.FRAME_TOO_LARGE, true, "frame too large: $len > $MAX_FRAME_BYTES")
        if (len < MIN_FRAME_BYTES) invalid("frame too short: $len < $MIN_FRAME_BYTES")
        if ((data[0].toInt() and 0xFF) != FRAME_MAGIC_0 || (data[1].toInt() and 0xFF) != FRAME_MAGIC_1) {
            invalid("bad magic")
        }
        val version = data[2].toInt() and 0xFF
        if (version != FRAME_VERSION) invalid("unsupported frame version $version")
        val flags = data[3].toInt() and 0xFF
        if (flags and FRAME_FLAG_KEYFRAME.inv() != 0) invalid("reserved flags set: $flags")
        val header = FrameHeader.decode(data)
        if (header.jpegBytes < 4) invalid("jpeg_bytes ${header.jpegBytes} < 4")
        if (header.jpegBytes.toLong() != (len - FRAME_HEADER_LEN).toLong()) {
            invalid("length mismatch: total $len != 24 + jpeg_bytes ${header.jpegBytes}")
        }
        if (header.width !in 1..MAX_FRAME_DIMENSION || header.height !in 1..MAX_FRAME_DIMENSION) {
            invalid("bad dimensions ${header.width}x${header.height}")
        }
        if ((data[24].toInt() and 0xFF) != 0xFF || (data[25].toInt() and 0xFF) != 0xD8) {
            invalid("JPEG payload does not start with FF D8")
        }
        if ((data[len - 2].toInt() and 0xFF) != 0xFF || (data[len - 1].toInt() and 0xFF) != 0xD9) {
            invalid("JPEG payload does not end with FF D9")
        }
        return header
    }

    /** Build a complete wire frame. Does not validate [jpeg] (callers may build negative vectors). */
    fun build(seq: Long, captureTsMs: Long, width: Int, height: Int, jpeg: ByteArray): ByteArray {
        val header = FrameHeader(
            version = FRAME_VERSION,
            flags = FRAME_FLAG_KEYFRAME,
            seq = seq,
            captureTsMs = captureTsMs,
            width = width,
            height = height,
            jpegBytes = jpeg.size,
        ).encode()
        val out = ByteArray(FRAME_HEADER_LEN + jpeg.size)
        System.arraycopy(header, 0, out, 0, FRAME_HEADER_LEN)
        System.arraycopy(jpeg, 0, out, FRAME_HEADER_LEN, jpeg.size)
        return out
    }

    /** Golden frame from PROTOCOL.md §7 (36 bytes, wire v1.1). */
    val GOLDEN_FRAME: ByteArray = hex(
        "5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9"
    )

    val GOLDEN_FRAME_JPEG: ByteArray = hex("FFD8FFE000104A464946FFD9")

    val GOLDEN_FRAME_HEADER = FrameHeader(
        version = 1,
        flags = 1,
        seq = 1,
        captureTsMs = 1_798_000_000_000L,
        width = 960,
        height = 540,
        jpegBytes = 12,
    )

    fun hex(s: String): ByteArray {
        require(s.length % 2 == 0) { "odd hex length" }
        return ByteArray(s.length / 2) { i ->
            s.substring(i * 2, i * 2 + 2).toInt(16).toByte()
        }
    }

    fun toHex(b: ByteArray): String = b.joinToString("") { "%02x".format(it.toInt() and 0xFF) }
}
