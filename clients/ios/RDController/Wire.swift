import Foundation

/// JSON object alias used for every wire payload (PROTOCOL v1).
typealias JSONDict = [String: Any]

/// Wire constants, JSON helpers and protocol payload models (PROTOCOL.md §2–§11).
/// Mirrors `agents/android/core/.../protocol` so all controller clients stay on the same wire.
enum Wire {
    static let proto = 1
    static let wsPath = "/ws"
    static let maxControlBytes = 65_536
    static let helloTimeoutMs: Int64 = 5_000
    static let heartbeatIntervalMs: Int64 = 10_000
    static let heartbeatTimeoutMs: Int64 = 30_000

    static let tokenPattern = "^rdt_[A-Za-z0-9_-]{43}$"
    static let controllerIdPattern = "^ctl_[0-9a-f]{16}$"
    static let deviceIdPattern = "^dev_[0-9a-f]{16}$"
    static let pairCodePattern = "^[0-9]{6}$"
    static let platformPattern = "^[a-z][a-z0-9_]{0,31}$"

    static func matches(_ pattern: String, _ value: String) -> Bool {
        value.range(of: pattern, options: .regularExpression) != nil
    }

    // MARK: JSON coercion (lenient on read, matches the Go/Kotlin relay writers)

    private static func isJSONBool(_ any: Any) -> Bool {
        if let n = any as? NSNumber {
            return CFGetTypeID(n) == CFBooleanGetTypeID()
        }
        return any is Bool
    }

    static func intValue(_ any: Any?) -> Int? {
        guard let any = any, !(any is NSNull), !isJSONBool(any) else { return nil }
        if let n = any as? NSNumber { return n.intValue }
        if let i = any as? Int { return i }
        return nil
    }

    static func int64Value(_ any: Any?) -> Int64? {
        guard let any = any, !(any is NSNull), !isJSONBool(any) else { return nil }
        if let n = any as? NSNumber { return n.int64Value }
        if let i = any as? Int64 { return i }
        if let i = any as? Int { return Int64(i) }
        return nil
    }

    static func doubleValue(_ any: Any?) -> Double? {
        guard let any = any, !(any is NSNull), !isJSONBool(any) else { return nil }
        if let n = any as? NSNumber { return n.doubleValue }
        if let d = any as? Double { return d }
        if let i = any as? Int { return Double(i) }
        return nil
    }

    static func boolValue(_ any: Any?) -> Bool? {
        guard let any = any, !(any is NSNull) else { return nil }
        guard isJSONBool(any), let n = any as? NSNumber else { return nil }
        return n.boolValue
    }

    static func parseObject(_ text: String) -> JSONDict? {
        guard let data = text.data(using: .utf8) else { return nil }
        return parseObject(data)
    }

    static func parseObject(_ data: Data) -> JSONDict? {
        guard let raw = try? JSONSerialization.jsonObject(with: data, options: []) else { return nil }
        return raw as? JSONDict
    }

    static func encodeJSON(_ obj: JSONDict) -> String? {
        guard JSONSerialization.isValidJSONObject(obj),
              let data = try? JSONSerialization.data(withJSONObject: obj, options: [])
        else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func encodeJSONData(_ obj: JSONDict) -> Data? {
        guard JSONSerialization.isValidJSONObject(obj) else { return nil }
        return try? JSONSerialization.data(withJSONObject: obj, options: [])
    }
}

extension Dictionary where Key == String, Value == Any {
    func str(_ key: String) -> String? { self[key] as? String }

    func int(_ key: String) -> Int? { Wire.intValue(self[key]) }

    func int64(_ key: String) -> Int64? { Wire.int64Value(self[key]) }

    func double(_ key: String) -> Double? { Wire.doubleValue(self[key]) }

    func bool(_ key: String) -> Bool? { Wire.boolValue(self[key]) }

    func dict(_ key: String) -> JSONDict? { self[key] as? JSONDict }

    func arr(_ key: String) -> [Any]? { self[key] as? [Any] }

    func isAbsentOrNull(_ key: String) -> Bool {
        guard let v = self[key] else { return true }
        return v is NSNull
    }
}

/// Message `type` strings (PROTOCOL §5.3).
enum MessageType {
    static let hello = "hello"
    static let helloOk = "hello.ok"
    static let ping = "ping"
    static let pong = "pong"
    static let error = "error"
    static let sessionRequest = "session.request"
    static let sessionInvite = "session.invite"
    static let sessionAccept = "session.accept"
    static let sessionReject = "session.reject"
    static let sessionOpened = "session.opened"
    static let sessionClose = "session.close"
    static let sessionClosed = "session.closed"
    static let input = "input"
    static let modeGet = "mode.get"
    static let modeSet = "mode.set"
    static let modeState = "mode.state"
    static let streamConfigure = "stream.configure"
    static let streamState = "stream.state"
}

/// Message envelope `{type, id?, session_id?, ts?, payload}` (PROTOCOL §5.2).
struct Envelope {
    let type: String
    let id: String?
    let sessionId: String?
    let ts: Int64?
    let payload: JSONDict

    init(type: String, id: String? = nil, sessionId: String? = nil, ts: Int64? = nil, payload: JSONDict = [:]) {
        self.type = type
        self.id = id
        self.sessionId = sessionId
        self.ts = ts
        self.payload = payload
    }

    func encode() -> String? {
        var m: JSONDict = ["type": type]
        if let id = id { m["id"] = id }
        if let sessionId = sessionId { m["session_id"] = sessionId }
        if let ts = ts { m["ts"] = ts }
        m["payload"] = payload
        return Wire.encodeJSON(m)
    }

    /// Parse and structurally validate an inbound text frame (64 KiB cap, envelope rules).
    static func parse(_ text: String) -> Envelope? {
        guard let data = text.data(using: .utf8), data.count <= Wire.maxControlBytes else { return nil }
        guard let o = Wire.parseObject(data) else { return nil }
        guard let type = o.str("type"), !type.isEmpty else { return nil }

        var id: String?
        if !o.isAbsentOrNull("id") {
            guard let s = o.str("id"), !s.isEmpty, s.count <= 32 else { return nil }
            id = s
        }
        var sessionId: String?
        if !o.isAbsentOrNull("session_id") {
            guard let s = o.str("session_id"), !s.isEmpty else { return nil }
            sessionId = s
        }
        var ts: Int64?
        if !o.isAbsentOrNull("ts") {
            guard let t = o.int64("ts") else { return nil }
            ts = t
        }
        var payload: JSONDict = [:]
        if !o.isAbsentOrNull("payload") {
            guard let p = o.dict("payload") else { return nil }
            payload = p
        }
        return Envelope(type: type, id: id, sessionId: sessionId, ts: ts, payload: payload)
    }
}

// MARK: - Stream spec / state (PROTOCOL §9)

struct StreamSpec: Equatable {
    let preset: String
    let longEdge: Int
    let fps: Int
    let quality: Int
    let maxBitrateKbps: Int

    static let fpsMin = 1
    static let fpsMax = 240
    static let longEdgeMin = 320
    static let longEdgeMax = 1920
    static let qualityMin = 40
    static let qualityMax = 85
    static let maxBitrateKbpsMin = 0
    static let maxBitrateKbpsMax = 200_000

    static let low = StreamSpec(preset: "low", longEdge: 640, fps: 30, quality: 50, maxBitrateKbps: 4000)
    static let balanced = StreamSpec(preset: "balanced", longEdge: 960, fps: 60, quality: 60, maxBitrateKbps: 12000)
    static let high = StreamSpec(preset: "high", longEdge: 1280, fps: 60, quality: 70, maxBitrateKbps: 25000)

    static func presetSpec(_ name: String) -> StreamSpec? {
        switch name {
        case "low": return .low
        case "balanced": return .balanced
        case "high": return .high
        default: return nil
        }
    }

    var dict: JSONDict {
        [
            "preset": preset,
            "fps": fps,
            "long_edge": longEdge,
            "quality": quality,
            "max_bitrate_kbps": maxBitrateKbps,
        ]
    }

    static func from(_ d: JSONDict) -> StreamSpec? {
        guard let fps = d.int("fps"), let longEdge = d.int("long_edge"), let quality = d.int("quality") else {
            return nil
        }
        let bitrate = min(
            max(d.int("max_bitrate_kbps") ?? 0, maxBitrateKbpsMin),
            maxBitrateKbpsMax
        )
        return StreamSpec(
            preset: d.str("preset") ?? "custom",
            longEdge: longEdge,
            fps: fps,
            quality: quality,
            maxBitrateKbps: bitrate
        )
    }

    /// Resolve a `stream.configure` payload: preset first, then explicit overrides, then clamp.
    /// Returns nil when an explicit preset name is unknown.
    /// When `preset` is nil the optional `base` spec is used as the starting point (default balanced).
    static func applyConfigure(
        preset: String?,
        fps: Int?,
        longEdge: Int?,
        quality: Int?,
        maxBitrateKbps: Int? = nil,
        base: StreamSpec? = nil
    ) -> StreamSpec? {
        var baseSpec = StreamSpec.balanced
        if let preset = preset {
            guard let spec = presetSpec(preset) else { return nil }
            baseSpec = spec
        } else if let base = base {
            baseSpec = base
        }
        let f = min(max(fps ?? baseSpec.fps, fpsMin), fpsMax)
        let le = min(max(longEdge ?? baseSpec.longEdge, longEdgeMin), longEdgeMax)
        let q = min(max(quality ?? baseSpec.quality, qualityMin), qualityMax)
        let br = min(max(maxBitrateKbps ?? baseSpec.maxBitrateKbps, maxBitrateKbpsMin), maxBitrateKbpsMax)
        let name: String
        if let preset = preset, let spec = presetSpec(preset),
           spec.fps == f, spec.longEdge == le, spec.quality == q, spec.maxBitrateKbps == br {
            name = preset
        } else {
            name = "custom"
        }
        return StreamSpec(preset: name, longEdge: le, fps: f, quality: q, maxBitrateKbps: br)
    }
}

struct StreamState: Equatable {
    let spec: StreamSpec
    let actualFps: Double
    let frameSeq: Int64
    let dropped: Int64
    let adaptive: String
    let maxBitrateKbps: Int
    let actualKbps: Int

    static func parse(_ payload: JSONDict) -> StreamState {
        let bitrate = min(
            max(payload.int("max_bitrate_kbps") ?? 0, StreamSpec.maxBitrateKbpsMin),
            StreamSpec.maxBitrateKbpsMax
        )
        let spec = StreamSpec(
            preset: payload.str("preset") ?? "custom",
            longEdge: payload.int("long_edge") ?? 0,
            fps: payload.int("fps") ?? 0,
            quality: payload.int("quality") ?? 0,
            maxBitrateKbps: bitrate
        )
        return StreamState(
            spec: spec,
            actualFps: payload.double("actual_fps") ?? 0.0,
            frameSeq: payload.int64("frame_seq") ?? 0,
            dropped: payload.int64("dropped") ?? 0,
            adaptive: payload.str("adaptive") ?? "none",
            maxBitrateKbps: bitrate,
            actualKbps: max(payload.int("actual_kbps") ?? 0, 0)
        )
    }
}

// MARK: - Capabilities (PROTOCOL §5.5)

struct Capabilities: Equatable {
    struct Backend: Equatable {
        let requested: String
        let active: String
        let rootAvailable: Bool
        let fallbackReason: String?
        let remoteSwitchAllowed: Bool
    }

    struct Capture: Equatable {
        let backend: String
        let maxFps: Int
        let maxLongEdge: Int
        let secureContentBlack: Bool
    }

    struct Input: Equatable {
        let pointer: [String]
        let keys: [String]
        let keyInjection: String
        let text: String
    }

    let backend: Backend
    let capture: Capture
    let input: Input

    var hasCaptureBackend: Bool {
        backend.active != "none" && capture.backend != "none"
    }

    static func from(_ v: JSONDict) -> Capabilities? {
        guard let b = v.dict("backend"), let c = v.dict("capture"), let i = v.dict("input") else {
            return nil
        }
        guard let requested = b.str("requested"),
              let active = b.str("active"),
              let rootAvailable = b.bool("root_available"),
              let remoteSwitchAllowed = b.bool("remote_switch_allowed"),
              let captureBackend = c.str("backend"),
              let maxFps = c.int("max_fps"),
              let maxLongEdge = c.int("max_long_edge"),
              let secureContentBlack = c.bool("secure_content_black"),
              let pointer = i.arr("pointer") as? [String],
              let keys = i.arr("keys") as? [String],
              let keyInjection = i.str("key_injection"),
              let text = i.str("text")
        else { return nil }
        var fallbackReason: String?
        if !b.isAbsentOrNull("fallback_reason") {
            guard let fr = b.str("fallback_reason") else { return nil }
            fallbackReason = fr
        }
        return Capabilities(
            backend: Backend(
                requested: requested,
                active: active,
                rootAvailable: rootAvailable,
                fallbackReason: fallbackReason,
                remoteSwitchAllowed: remoteSwitchAllowed
            ),
            capture: Capture(
                backend: captureBackend,
                maxFps: maxFps,
                maxLongEdge: maxLongEdge,
                secureContentBlack: secureContentBlack
            ),
            input: Input(pointer: pointer, keys: keys, keyInjection: keyInjection, text: text)
        )
    }
}

// MARK: - Controller-side models

/// Controller credentials issued by `POST /api/v1/pairing/claim`.
struct ControllerCredentials: Codable, Equatable {
    let controllerId: String
    let controllerToken: String

    static func isValid(controllerId: String, controllerToken: String) -> Bool {
        Wire.matches(Wire.controllerIdPattern, controllerId) && Wire.matches(Wire.tokenPattern, controllerToken)
    }

    var isValid: Bool {
        ControllerCredentials.isValid(controllerId: controllerId, controllerToken: controllerToken)
    }
}

/// Host list entry source (v1.7): explicitly paired with this controller, or a host that belongs
/// to the same relay account and is therefore visible without a pairing code.
enum HostSource {
    static let pairing = "pairing"
    static let account = "account"

    static func normalize(_ raw: String?) -> String {
        raw == account ? account : pairing
    }

    static func label(_ source: String) -> String {
        source == account ? "同账号" : "已配对"
    }
}

/// One host as listed by `GET /api/v1/controller/pairings` (PROTOCOL §4.6, API v1.7).
/// `pairedAt` is nil for same-account hosts that were never paired with this controller.
struct HostInfo: Equatable, Identifiable {
    let deviceId: String
    let name: String
    let platform: String
    let pairedAt: Int64?
    let online: Bool
    let source: String

    var id: String { deviceId }

    var sourceLabel: String { HostSource.label(source) }

    var isAccountSource: Bool { source == HostSource.account }

    /// Online hosts first, then by lowercased name, then by device id (stable, mirrors Android).
    static func sort(_ hosts: [HostInfo]) -> [HostInfo] {
        hosts.sorted { lhs, rhs in
            if lhs.online != rhs.online { return lhs.online }
            let cmp = lhs.name.lowercased().compare(rhs.name.lowercased())
            if cmp != .orderedSame { return cmp == .orderedAscending }
            return lhs.deviceId < rhs.deviceId
        }
    }
}

/// Result of `POST /api/v1/pairing/claim`.
struct ClaimResult: Equatable {
    let credentials: ControllerCredentials
    let host: HostInfo
}

struct HelloOk: Equatable {
    struct Limits: Equatable {
        let helloTimeoutMs: Int64
        let heartbeatIntervalMs: Int64
        let heartbeatTimeoutMs: Int64
        let inviteTimeoutMs: Int64
        let maxControlBytes: Int64
        let maxFrameBytes: Int64
        let maxInputMsgPerSec: Int64
    }

    let proto: Int
    let role: String
    let deviceId: String?
    let controllerId: String?
    let serverTime: Int64
    let limits: Limits

    enum ParseError: Error {
        case invalid(String)
        case unsupportedVersion(Int)
    }

    static func parse(_ p: JSONDict) -> Result<HelloOk, ParseError> {
        guard let proto = p.int("proto") else { return .failure(.invalid("hello.ok.proto missing")) }
        if proto != Wire.proto {
            return .failure(.unsupportedVersion(proto))
        }
        guard let role = p.str("role") else { return .failure(.invalid("hello.ok.role missing")) }
        guard let lim = p.dict("limits") else { return .failure(.invalid("hello.ok.limits missing")) }
        guard let serverTime = p.int64("server_time") else {
            return .failure(.invalid("hello.ok.server_time missing"))
        }
        func req(_ key: String) -> Int64? { lim.int64(key) }
        guard let helloTimeout = req("hello_timeout_ms"),
              let heartbeatInterval = req("heartbeat_interval_ms"),
              let heartbeatTimeout = req("heartbeat_timeout_ms"),
              let inviteTimeout = req("invite_timeout_ms"),
              let maxControl = req("max_control_bytes"),
              let maxFrame = req("max_frame_bytes"),
              let maxInput = req("max_input_msg_per_sec")
        else { return .failure(.invalid("hello.ok.limits incomplete")) }
        return .success(HelloOk(
            proto: proto,
            role: role,
            deviceId: p.str("device_id"),
            controllerId: p.str("controller_id"),
            serverTime: serverTime,
            limits: Limits(
                helloTimeoutMs: helloTimeout,
                heartbeatIntervalMs: heartbeatInterval,
                heartbeatTimeoutMs: heartbeatTimeout,
                inviteTimeoutMs: inviteTimeout,
                maxControlBytes: maxControl,
                maxFrameBytes: maxFrame,
                maxInputMsgPerSec: maxInput
            )
        ))
    }
}

struct SessionOpened: Equatable {
    let sessionId: String
    let hostName: String
    let hostPlatform: String
    let controllerName: String
    let controllerPlatform: String
    let capabilities: Capabilities?
    let stream: StreamSpec?
    let maxStreamFps: Int
    let maxBitrateKbps: Int?

    static func from(_ env: Envelope) -> SessionOpened? {
        guard env.type == MessageType.sessionOpened, let sid = env.sessionId else { return nil }
        let p = env.payload
        let host = p.dict("host")
        let controller = p.dict("controller")
        var caps: Capabilities?
        if let rawCaps = p.dict("capabilities") {
            guard let parsed = Capabilities.from(rawCaps) else { return nil }
            caps = parsed
        }
        var stream: StreamSpec?
        if let rawStream = p.dict("stream") {
            guard let parsed = StreamSpec.from(rawStream) else { return nil }
            stream = parsed
        }
        let limits = p.dict("limits")
        let maxStreamFps = limits?.int("max_stream_fps") ?? StreamSpec.fpsMax
        let maxBitrateKbps = limits?.int("max_bitrate_kbps")
        return SessionOpened(
            sessionId: sid,
            hostName: host?.str("name") ?? "",
            hostPlatform: host?.str("platform") ?? "",
            controllerName: controller?.str("name") ?? "",
            controllerPlatform: controller?.str("platform") ?? "",
            capabilities: caps,
            stream: stream,
            maxStreamFps: maxStreamFps,
            maxBitrateKbps: maxBitrateKbps
        )
    }
}

struct SessionClosed: Equatable {
    let sessionId: String
    let reason: String
    let detail: String?

    static func from(_ env: Envelope) -> SessionClosed? {
        guard env.type == MessageType.sessionClosed, let sid = env.sessionId,
              let reason = env.payload.str("reason") else { return nil }
        return SessionClosed(sessionId: sid, reason: reason, detail: env.payload.str("detail"))
    }
}

struct WireErrorPayload: Equatable {
    let code: String
    let message: String
    let retryable: Bool
    let ref: String?

    static func parse(_ p: JSONDict) -> WireErrorPayload {
        WireErrorPayload(
            code: p.str("code") ?? "INTERNAL",
            message: p.str("message") ?? "",
            retryable: p.bool("retryable") ?? false,
            ref: p.str("ref")
        )
    }
}

/// Outbound controller message builders (PROTOCOL §5).
enum ControllerMessages {
    static func hello(
        controllerId: String,
        token: String,
        clientName: String,
        platform: String,
        version: String? = nil,
        id: String = "h-1"
    ) -> Envelope {
        var client: JSONDict = ["name": clientName, "platform": platform]
        if let version = version { client["version"] = version }
        return Envelope(
            type: MessageType.hello,
            id: id,
            payload: [
                "proto": Wire.proto,
                "role": "controller",
                "controller_id": controllerId,
                "token": token,
                "client": client,
            ]
        )
    }

    static func sessionRequest(hostDeviceId: String, preset: String, id: String) -> Envelope {
        Envelope(
            type: MessageType.sessionRequest,
            id: id,
            payload: [
                "host_device_id": hostDeviceId,
                "stream": ["preset": preset],
            ]
        )
    }

    static func sessionClose(sessionId: String, reason: String = "user_closed", id: String) -> Envelope {
        Envelope(
            type: MessageType.sessionClose,
            id: id,
            sessionId: sessionId,
            payload: ["reason": reason]
        )
    }

    static func input(sessionId: String, id: String, action: InputAction) -> Envelope {
        Envelope(
            type: MessageType.input,
            id: id,
            sessionId: sessionId,
            payload: ["action": action.toWire()]
        )
    }

    static func streamConfigure(
        sessionId: String,
        id: String,
        preset: String? = nil,
        fps: Int? = nil,
        longEdge: Int? = nil,
        quality: Int? = nil,
        maxBitrateKbps: Int? = nil
    ) -> Envelope? {
        var fields: JSONDict = [:]
        if let preset = preset { fields["preset"] = preset }
        if let fps = fps { fields["fps"] = min(max(fps, StreamSpec.fpsMin), StreamSpec.fpsMax) }
        if let longEdge = longEdge {
            fields["long_edge"] = min(max(longEdge, StreamSpec.longEdgeMin), StreamSpec.longEdgeMax)
        }
        if let quality = quality {
            fields["quality"] = min(max(quality, StreamSpec.qualityMin), StreamSpec.qualityMax)
        }
        if let maxBitrateKbps = maxBitrateKbps {
            fields["max_bitrate_kbps"] = min(
                max(maxBitrateKbps, StreamSpec.maxBitrateKbpsMin),
                StreamSpec.maxBitrateKbpsMax
            )
        }
        guard !fields.isEmpty else { return nil }
        return Envelope(
            type: MessageType.streamConfigure,
            id: id,
            sessionId: sessionId,
            payload: fields
        )
    }

    static func ping(nowMs: Int64) -> Envelope {
        Envelope(type: MessageType.ping, payload: ["echo": nowMs])
    }

    static func pong(echo: Any?) -> Envelope {
        Envelope(type: MessageType.pong, payload: ["echo": echo ?? NSNull()])
    }
}
