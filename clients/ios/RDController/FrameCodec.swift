import Foundation

/// Decoded 24-byte RD binary frame header (PROTOCOL §7).
struct FrameHeader: Equatable {
    let flags: UInt8
    let seq: UInt32
    let captureTsMs: UInt64
    let width: Int
    let height: Int
    let jpegBytes: Int

    var isKeyframe: Bool { flags & 0x01 != 0 }
}

/// One validated RD binary frame: header + raw JPEG payload.
struct ControllerFrame: Equatable {
    let header: FrameHeader
    let jpeg: Data

    var seq: Int64 { Int64(header.seq) }
    var width: Int { header.width }
    var height: Int { header.height }
    var isKeyframe: Bool { header.isKeyframe }
}

enum FrameDecodeError: Error, Equatable {
    /// Fatal for the connection (PROTOCOL §7): close 4009.
    case frameTooLarge(Int)
    case invalid(String)

    var errorCode: String {
        switch self {
        case .frameTooLarge: return "FRAME_TOO_LARGE"
        case .invalid: return "INVALID_FRAME"
        }
    }

    var isFatal: Bool {
        if case .frameTooLarge = self { return true }
        return false
    }

    var message: String {
        switch self {
        case .frameTooLarge(let len): return "frame too large: \(len) > \(FrameCodec.maxFrameBytes)"
        case .invalid(let reason): return reason
        }
    }
}

/// RD binary frame codec: 24-byte big-endian header + JPEG (`FF D8 ... FF D9`),
/// byte-identical to `agents/android/core/.../protocol/FrameCodec.kt`.
enum FrameCodec {
    static let headerSize = 24
    static let minFrameBytes = 28
    static let maxFrameBytes = 524_288
    static let maxDimension = 7680
    static let version: UInt8 = 1
    static let magic0: UInt8 = 0x52 // 'R'
    static let magic1: UInt8 = 0x44 // 'D'
    static let flagKeyframe: UInt8 = 0x01

    /// Known-good frame from the shared protocol test vectors (seq=1, ts=1798000000000,
    /// 960x540, keyframe, 12-byte JPEG).
    static let goldenFrameHex =
        "5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9"
    static let goldenFrameJPEGHex = "FFD8FFE000104A464946FFD9"

    private static func u16(_ b: [UInt8], _ i: Int) -> Int {
        (Int(b[i]) << 8) | Int(b[i + 1])
    }

    private static func u32(_ b: [UInt8], _ i: Int) -> UInt32 {
        (UInt32(b[i]) << 24) | (UInt32(b[i + 1]) << 16) | (UInt32(b[i + 2]) << 8) | UInt32(b[i + 3])
    }

    private static func u64(_ b: [UInt8], _ i: Int) -> UInt64 {
        var v: UInt64 = 0
        for k in 0..<8 {
            v = (v << 8) | UInt64(b[i + k])
        }
        return v
    }

    /// Validate the header + JPEG framing.
    static func decode(_ data: Data) -> Result<ControllerFrame, FrameDecodeError> {
        let len = data.count
        if len > maxFrameBytes {
            return .failure(.frameTooLarge(len))
        }
        guard len >= minFrameBytes else {
            return .failure(.invalid("frame too short: \(len) < \(minFrameBytes)"))
        }
        let bytes = [UInt8](data)
        guard bytes[0] == magic0, bytes[1] == magic1 else {
            return .failure(.invalid("bad magic"))
        }
        guard bytes[2] == version else {
            return .failure(.invalid("unsupported frame version: \(bytes[2])"))
        }
        let flags = bytes[3]
        if flags & ~flagKeyframe != 0 {
            return .failure(.invalid("reserved flag bits set: 0x\(String(flags, radix: 16))"))
        }
        let seq = u32(bytes, 4)
        let ts = u64(bytes, 8)
        let width = u16(bytes, 16)
        let height = u16(bytes, 18)
        let jpegBytes = Int(u32(bytes, 20))

        guard width >= 1, width <= maxDimension, height >= 1, height <= maxDimension else {
            return .failure(.invalid("bad dimensions: \(width)x\(height)"))
        }
        guard jpegBytes == len - headerSize else {
            return .failure(.invalid("jpeg_bytes \(jpegBytes) != \(len - headerSize)"))
        }
        guard jpegBytes >= 4 else {
            return .failure(.invalid("jpeg payload too short: \(jpegBytes)"))
        }
        guard bytes[headerSize] == 0xFF, bytes[headerSize + 1] == 0xD8 else {
            return .failure(.invalid("jpeg payload must start with FF D8"))
        }
        guard bytes[len - 2] == 0xFF, bytes[len - 1] == 0xD9 else {
            return .failure(.invalid("jpeg payload must end with FF D9"))
        }
        let header = FrameHeader(
            flags: flags,
            seq: seq,
            captureTsMs: ts,
            width: width,
            height: height,
            jpegBytes: jpegBytes
        )
        return .success(ControllerFrame(header: header, jpeg: data.subdata(in: headerSize..<len)))
    }

    static func tryDecode(_ data: Data) -> ControllerFrame? {
        if case .success(let frame) = decode(data) { return frame }
        return nil
    }

    /// Build a header for `width x height` with an arbitrary JPEG body (used by tests/tools).
    static func encodeFrame(seq: UInt32, ts: UInt64, width: Int, height: Int, jpeg: Data, keyframe: Bool) -> Data? {
        guard width >= 1, width <= maxDimension, height >= 1, height <= maxDimension else { return nil }
        let total = headerSize + jpeg.count
        guard jpeg.count >= 4, total <= maxFrameBytes else { return nil }
        var out = Data()
        out.append(magic0)
        out.append(magic1)
        out.append(version)
        out.append(keyframe ? flagKeyframe : 0)
        var s = seq.bigEndian
        withUnsafeBytes(of: &s) { out.append(contentsOf: $0) }
        var t = ts.bigEndian
        withUnsafeBytes(of: &t) { out.append(contentsOf: $0) }
        var w = UInt16(width).bigEndian
        withUnsafeBytes(of: &w) { out.append(contentsOf: $0) }
        var h = UInt16(height).bigEndian
        withUnsafeBytes(of: &h) { out.append(contentsOf: $0) }
        var n = UInt32(jpeg.count).bigEndian
        withUnsafeBytes(of: &n) { out.append(contentsOf: $0) }
        out.append(jpeg)
        return out
    }

    static func dataFromHex(_ hex: String) -> Data? {
        let cleaned = hex.filter { !$0.isWhitespace }
        guard cleaned.count % 2 == 0 else { return nil }
        var bytes = [UInt8]()
        bytes.reserveCapacity(cleaned.count / 2)
        var index = cleaned.startIndex
        while index < cleaned.endIndex {
            let next = cleaned.index(index, offsetBy: 2)
            let pair = String(cleaned[index..<next])
            guard let byte = UInt8(pair, radix: 16) else { return nil }
            bytes.append(byte)
            index = next
        }
        return Data(bytes)
    }
}
