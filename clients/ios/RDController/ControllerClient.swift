import Foundation

/// Controller-side session stages, mirroring Kotlin `ControllerStage`.
enum ControllerStage: String, Equatable {
    case idle = "IDLE"
    case connecting = "CONNECTING"
    case handshaking = "HANDSHAKING"
    case ready = "READY"
    case requesting = "REQUESTING"
    case inSession = "IN_SESSION"
    case reconnectWait = "RECONNECT_WAIT"
    case closed = "CLOSED"
    case failed = "FAILED"
}

/// UI-facing stream presets (PROTOCOL §9.1).
enum StreamPreset: String, CaseIterable, Identifiable {
    case low
    case balanced
    case high

    var id: String { rawValue }

    var spec: StreamSpec {
        switch self {
        case .low: return .low
        case .balanced: return .balanced
        case .high: return .high
        }
    }

    var title: String {
        switch self {
        case .low: return "流畅"
        case .balanced: return "均衡"
        case .high: return "高清"
        }
    }
}

/// Point-in-time view of the controller client (main-thread friendly copy).
struct ControllerSnapshot: Equatable {
    var stage: ControllerStage = .idle
    var sessionId: String?
    var capabilities: Capabilities?
    var stream: StreamSpec?
    var streamState: StreamState?
    var frameSeq: Int64 = 0
    var dropped: Int64 = 0
    var lastErrorCode: String?
    var lastErrorMessage: String?
    var reconnectAttempt: Int = 0
    var hostName: String?
    var hostPlatform: String?
    var desiredHostId: String?
    var maxStreamFps: Int = StreamSpec.fpsMax
    var maxBitrateKbps: Int?

    var inSession: Bool { stage == .inSession && sessionId != nil }
    var canSendInput: Bool { inSession }
    var watchOnly: Bool {
        guard inSession, let caps = capabilities else { return false }
        return !caps.hasCaptureBackend
    }
}

/// Native iOS controller: REST pairing + WebSocket session, frame decode, input gating.
///
/// Mirrors Kotlin `ControllerClient.kt` state machine (PROTOCOL §5/§7/§8):
/// `hello` → `hello.ok` → `session.request` → `session.opened` → frames + `input` → `session.closed`.
/// All mutable state is confined to a private serial queue; callbacks are delivered on the main queue.
final class ControllerClient: NSObject {
    // MARK: Configuration

    let endpoint: URL
    private let credentials: ControllerCredentials
    private let clientName: String
    private let platform: String
    private let version: String?
    private let queue = DispatchQueue(label: "rd.controller.client")
    private var session: URLSession!

    // MARK: Callbacks (main queue)

    var onSnapshot: ((ControllerSnapshot) -> Void)?
    var onFrame: ((ControllerFrame) -> Void)?
    var onError: ((String, String) -> Void)?

    // MARK: State (queue-confined)

    private var stage: ControllerStage = .idle
    private var wsTask: URLSessionWebSocketTask?
    private var desiredHostId: String?
    private var requestedPreset: StreamPreset = .balanced
    private var sessionId: String?
    private var capabilities: Capabilities?
    private var streamSpec: StreamSpec?
    private var streamState: StreamState?
    private var frameSeq: Int64 = 0
    private var dropped: Int64 = 0
    private var lastErrorCode: String?
    private var lastErrorMessage: String?
    private var reconnectAttempt = 0
    private var closingByUser = false
    private var helloOk: HelloOk?
    private var msgCounter = 0
    private var lastPongMs: Int64 = 0
    private var hostName: String?
    private var hostPlatform: String?
    private var maxStreamFps: Int = StreamSpec.fpsMax
    private var maxBitrateKbps: Int?
    private var framesSinceSnapshot = 0
    private let limiter = ControllerInputLimiter()
    private var helloTimer: DispatchSourceTimer?
    private var heartbeatTimer: DispatchSourceTimer?
    private var connectTimer: DispatchSourceTimer?

    static let fatalCloseCodes: [Int: String] = [
        4001: "AUTH_REQUIRED",
        4002: "AUTH_FAILED",
        4005: "UNSUPPORTED_VERSION",
        4006: "FORBIDDEN",
        4011: "DEVICE_REPLACED",
    ]

    init(
        endpoint: URL,
        credentials: ControllerCredentials,
        clientName: String = "iOS",
        platform: String = "ios",
        version: String? = nil
    ) {
        self.endpoint = endpoint
        self.credentials = credentials
        self.clientName = clientName
        self.platform = platform
        self.version = version
        super.init()
        let op = OperationQueue()
        op.underlyingQueue = queue
        op.maxConcurrentOperationCount = 1
        let cfg = URLSessionConfiguration.default
        cfg.timeoutIntervalForRequest = 15
        cfg.waitsForConnectivity = false
        cfg.requestCachePolicy = .reloadIgnoringLocalCacheData
        self.session = URLSession(configuration: cfg, delegate: self, delegateQueue: op)
    }

    deinit {
        helloTimer?.cancel()
        heartbeatTimer?.cancel()
        connectTimer?.cancel()
        wsTask?.cancel(with: .goingAway, reason: nil)
        session?.invalidateAndCancel()
    }

    // MARK: Public API

    /// Open a WebSocket connection and hello. Optionally remembers a host to auto-request
    /// once `hello.ok` arrives.
    func connect(hostDeviceId: String? = nil, preset: StreamPreset = .balanced) {
        queue.async { [weak self] in
            guard let self = self else { return }
            guard self.credentials.isValid else {
                self.fail(code: "AUTH_FAILED", message: "控制器凭据无效")
                return
            }
            self.cancelTimers()
            let old = self.wsTask
            self.wsTask = nil
            old?.cancel(with: .goingAway, reason: nil)
            self.closingByUser = false
            self.reconnectAttempt = 0
            self.frameSeq = 0
            self.dropped = 0
            self.sessionId = nil
            self.capabilities = nil
            self.streamSpec = nil
            self.streamState = nil
            self.helloOk = nil
            self.lastErrorCode = nil
            self.lastErrorMessage = nil
            self.hostName = nil
            self.hostPlatform = nil
            self.maxStreamFps = StreamSpec.fpsMax
            self.maxBitrateKbps = nil
            if let hostDeviceId = hostDeviceId { self.desiredHostId = hostDeviceId }
            self.requestedPreset = preset
            self.openSocket()
        }
    }

    /// Request a session with a paired host. Only takes effect in `READY`; while connecting
    /// the request is remembered and sent automatically after `hello.ok`.
    func requestSession(hostDeviceId: String, preset: StreamPreset? = nil) {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.desiredHostId = hostDeviceId
            if let preset = preset { self.requestedPreset = preset }
            if self.stage == .ready {
                self.sendSessionRequest(hostDeviceId: hostDeviceId)
            }
        }
    }

    func closeSession(reason: String = "user_closed") {
        queue.async { [weak self] in
            guard let self = self else { return }
            guard let sid = self.sessionId, self.wsTask != nil else { return }
            let env = ControllerMessages.sessionClose(sessionId: sid, reason: reason, id: self.nextId("c"))
            self.send(env)
        }
    }

    /// Send a complete `stream.configure` spec. Every configure resets omitted fields to the
    /// preset base on the host, so the controller always resolves and sends all fields.
    func configureStream(
        preset: StreamPreset? = nil,
        fps: Int? = nil,
        longEdge: Int? = nil,
        quality: Int? = nil,
        maxBitrateKbps: Int? = nil
    ) {
        queue.async { [weak self] in
            guard let self = self else { return }
            if let preset = preset { self.requestedPreset = preset }
            guard self.stage == .inSession, let sid = self.sessionId else { return }
            let basePreset = preset ?? self.requestedPreset
            // Without an explicit preset, keep the current active spec as the base for omitted fields.
            let base = preset != nil ? basePreset.spec : (self.streamSpec ?? basePreset.spec)
            guard let resolved = StreamSpec.applyConfigure(
                preset: nil,
                fps: fps ?? base.fps,
                longEdge: longEdge ?? base.longEdge,
                quality: quality ?? base.quality,
                maxBitrateKbps: maxBitrateKbps ?? base.maxBitrateKbps
            ) else { return }
            guard let env = ControllerMessages.streamConfigure(
                sessionId: sid,
                id: self.nextId("s"),
                preset: basePreset.rawValue,
                fps: resolved.fps,
                longEdge: resolved.longEdge,
                quality: resolved.quality,
                maxBitrateKbps: resolved.maxBitrateKbps
            ) else { return }
            self.streamSpec = resolved
            self.emitSnapshot()
            self.send(env)
        }
    }

    /// Close the connection and stop reconnecting (user intent).
    func disconnect() {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.closingByUser = true
            self.cancelTimers()
            let sid = self.sessionId
            let task = self.wsTask
            self.wsTask = nil
            self.sessionId = nil
            self.capabilities = nil
            self.streamSpec = nil
            self.streamState = nil
            self.stage = .closed
            if let task = task {
                if let sid = sid {
                    let env = ControllerMessages.sessionClose(sessionId: sid, reason: "user_closed", id: self.nextId("c"))
                    if let text = env.encode() {
                        task.send(.string(text)) { _ in
                            task.cancel(with: .normalClosure, reason: nil)
                        }
                    } else {
                        task.cancel(with: .normalClosure, reason: nil)
                    }
                } else {
                    task.cancel(with: .normalClosure, reason: nil)
                }
            }
            self.emitSnapshot()
        }
    }

    // MARK: Input

    func sendTap(x: Double, y: Double) {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.sendAction(ControllerInput.tap(x: x, y: y, caps: self.capabilities))
        }
    }

    func sendDrag(fromX: Double, fromY: Double, toX: Double, toY: Double, durationMs: Int = InputAction.dragDefaultMs) {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.sendAction(ControllerInput.drag(
                fromX: fromX, fromY: fromY, toX: toX, toY: toY,
                durationMs: durationMs, caps: self.capabilities
            ))
        }
    }

    func sendSwipeScroll(x: Double, y: Double, dxPx: Double, dyPx: Double) {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.sendAction(ControllerInput.swipeScroll(
                x: x, y: y, dxPx: dxPx, dyPx: dyPx, caps: self.capabilities
            ))
        }
    }

    func sendKey(code: String, action: String = "press", modifiers: [String] = []) {
        queue.async { [weak self] in
            guard let self = self else { return }
            guard ControllerInput.keyEnabled(caps: self.capabilities, code: code) else { return }
            self.sendAction(InputAction.key(code: code, action: action, modifiers: modifiers))
        }
    }

    func sendText(_ value: String) {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.sendAction(ControllerInput.text(value, caps: self.capabilities))
        }
    }

    /// Current snapshot copy (synchronous read for SwiftUI on main; safe due to snapshot lock).
    private let snapshotLock = NSLock()
    private var lastSnapshot = ControllerSnapshot()
    var snapshot: ControllerSnapshot {
        snapshotLock.lock()
        defer { snapshotLock.unlock() }
        return lastSnapshot
    }

    // MARK: - Socket lifecycle (queue-confined)

    private func openSocket() {
        guard let wsURL = RelayEndpoint.wsURL(for: endpoint) else {
            fail(code: "INVALID_URL", message: "无效的中继地址")
            return
        }
        stage = .connecting
        closingByUser = false
        let task = session.webSocketTask(with: wsURL)
        wsTask = task
        task.resume()
        scheduleOneShot(ms: 10_000, kind: .connect) { [weak self] in
            guard let self = self, self.stage == .connecting else { return }
            self.handleDown(closeCode: nil, reason: "connect timeout")
        }
        receiveNext(task)
        emitSnapshot()
    }

    private func receiveNext(_ task: URLSessionWebSocketTask) {
        task.receive { [weak self, weak task] result in
            guard let self = self, let task = task, task === self.wsTask else { return }
            switch result {
            case .success(let message):
                switch message {
                case .string(let text):
                    self.handleControl(text)
                case .data(let data):
                    self.handleBinary(data)
                @unknown default:
                    break
                }
                self.receiveNext(task)
            case .failure(let error):
                let raw = task.closeCode.rawValue
                let code: Int? = raw == 0 ? nil : raw
                let reason = task.closeReason.flatMap { String(data: $0, encoding: .utf8) }
                    ?? error.localizedDescription
                self.handleDown(closeCode: code, reason: reason)
            }
        }
    }

    private func socketOpened(_ task: URLSessionWebSocketTask) {
        guard task === wsTask else { return }
        cancelTimer(.connect)
        stage = .handshaking
        let env = ControllerMessages.hello(
            controllerId: credentials.controllerId,
            token: credentials.controllerToken,
            clientName: clientName,
            platform: platform,
            version: version,
            id: "h-1"
        )
        send(env)
        let timeoutMs = helloOk?.limits.helloTimeoutMs ?? Wire.helloTimeoutMs
        scheduleOneShot(ms: Int(timeoutMs), kind: .hello) { [weak self] in
            guard let self = self, self.stage == .handshaking else { return }
            self.handleDown(closeCode: nil, reason: "hello timeout")
        }
        emitSnapshot()
    }

    private func handleDown(closeCode: Int?, reason: String) {
        switch stage {
        case .idle, .reconnectWait, .closed, .failed:
            return
        default:
            break
        }
        cancelTimers()
        let task = wsTask
        wsTask = nil
        task?.cancel(with: .normalClosure, reason: nil)

        if closingByUser {
            stage = .closed
            emitSnapshot()
            return
        }
        if let code = closeCode, let mapped = Self.fatalCloseCodes[code] {
            fail(code: mapped, message: reason.isEmpty ? mapped : reason, alreadyDetached: true)
            return
        }
        // Transient loss → reconnect with backoff 500ms,1s,2s,4s,8s,10s…
        stage = .reconnectWait
        sessionId = nil
        capabilities = nil
        streamSpec = nil
        streamState = nil
        maxStreamFps = StreamSpec.fpsMax
        maxBitrateKbps = nil
        reconnectAttempt += 1
        let shift = min(max(reconnectAttempt - 1, 0), 5)
        let delayMs = min(500 << shift, 10_000)
        emitSnapshot()
        queue.asyncAfter(deadline: .now() + .milliseconds(delayMs)) { [weak self] in
            guard let self = self else { return }
            guard self.stage == .reconnectWait, !self.closingByUser else { return }
            self.openSocket()
        }
    }

    private func fail(code: String, message: String, alreadyDetached: Bool = false) {
        cancelTimers()
        lastErrorCode = code
        lastErrorMessage = message
        stage = .failed
        sessionId = nil
        capabilities = nil
        streamSpec = nil
        streamState = nil
        maxStreamFps = StreamSpec.fpsMax
        maxBitrateKbps = nil
        if !alreadyDetached {
            let task = wsTask
            wsTask = nil
            task?.cancel(with: .normalClosure, reason: nil)
        }
        emitSnapshot()
        DispatchQueue.main.async { [weak self] in
            self?.onError?(code, message)
        }
    }

    // MARK: - Control message handling

    private func handleControl(_ text: String) {
        guard text.utf8.count <= Wire.maxControlBytes else {
            reportError(code: "CONTROL_TOO_LARGE", message: "控制消息超过上限")
            return
        }
        guard let env = Envelope.parse(text) else { return }
        switch env.type {
        case MessageType.helloOk:
            handleHelloOk(env)
        case MessageType.ping:
            send(ControllerMessages.pong(echo: env.payload["echo"]))
        case MessageType.pong:
            lastPongMs = Self.nowMs()
        case MessageType.sessionOpened:
            handleSessionOpened(env)
        case MessageType.sessionClosed:
            handleSessionClosed(env)
        case MessageType.streamState:
            let st = StreamState.parse(env.payload)
            streamState = st
            if stage == .inSession { streamSpec = st.spec }
            frameSeq = max(frameSeq, st.frameSeq)
            dropped = max(dropped, st.dropped)
            emitSnapshot()
        case MessageType.modeState:
            let raw = env.payload.dict("capabilities") ?? env.payload
            if let caps = Capabilities.from(raw) {
                capabilities = caps
                emitSnapshot()
            }
        case MessageType.error:
            handleError(env)
        default:
            break
        }
    }

    private func handleHelloOk(_ env: Envelope) {
        switch HelloOk.parse(env.payload) {
        case .failure(.unsupportedVersion):
            fail(code: "UNSUPPORTED_VERSION", message: "中继协议版本不兼容")
        case .failure(.invalid(let m)):
            fail(code: "PROTOCOL_ERROR", message: m)
        case .success(let ok):
            guard ok.role == "controller" else {
                fail(code: "FORBIDDEN", message: "hello.ok 角色不匹配")
                return
            }
            if let cid = ok.controllerId, cid != credentials.controllerId {
                fail(code: "FORBIDDEN", message: "hello.ok 控制器 ID 不匹配")
                return
            }
            cancelTimer(.hello)
            helloOk = ok
            stage = .ready
            lastErrorCode = nil
            lastErrorMessage = nil
            lastPongMs = Self.nowMs()
            startHeartbeat()
            emitSnapshot()
            if let host = desiredHostId {
                sendSessionRequest(hostDeviceId: host)
            }
        }
    }

    private func sendSessionRequest(hostDeviceId: String) {
        guard stage == .ready else { return }
        desiredHostId = hostDeviceId
        sessionId = nil
        capabilities = nil
        streamState = nil
        streamSpec = requestedPreset.spec
        frameSeq = 0
        dropped = 0
        lastErrorCode = nil
        lastErrorMessage = nil
        stage = .requesting
        let spec = requestedPreset.spec
        let env = ControllerMessages.sessionRequest(
            hostDeviceId: hostDeviceId,
            preset: spec.preset,
            id: nextId("c")
        )
        send(env)
        emitSnapshot()
    }

    private func handleSessionOpened(_ env: Envelope) {
        guard let opened = SessionOpened.from(env) else {
            reportError(code: "PROTOCOL_ERROR", message: "session.opened 载荷无效")
            return
        }
        guard stage == .requesting || stage == .inSession else { return }
        sessionId = opened.sessionId
        capabilities = opened.capabilities
        streamSpec = opened.stream ?? streamSpec ?? requestedPreset.spec
        streamState = nil
        maxStreamFps = opened.maxStreamFps
        maxBitrateKbps = opened.maxBitrateKbps
        frameSeq = 0
        dropped = 0
        framesSinceSnapshot = 0
        hostName = opened.hostName
        hostPlatform = opened.hostPlatform
        lastErrorCode = nil
        lastErrorMessage = nil
        stage = .inSession
        emitSnapshot()
    }

    private func handleSessionClosed(_ env: Envelope) {
        guard let closed = SessionClosed.from(env) else { return }
        guard closed.sessionId == sessionId else { return }
        sessionId = nil
        capabilities = nil
        streamSpec = nil
        streamState = nil
        maxStreamFps = StreamSpec.fpsMax
        maxBitrateKbps = nil
        stage = .ready
        lastErrorCode = closed.reason
        var msg = "会话已关闭 (\(closed.reason))"
        if let detail = closed.detail, !detail.isEmpty { msg += ": \(detail)" }
        lastErrorMessage = msg
        emitSnapshot()
        if closed.reason != "user_closed" {
            DispatchQueue.main.async { [weak self] in
                self?.onError?(closed.reason, msg)
            }
        }
    }

    private func handleError(_ env: Envelope) {
        let err = WireErrorPayload.parse(env.payload)
        lastErrorCode = err.code
        lastErrorMessage = err.message
        let fatalCodes: Set<String> = ["UNSUPPORTED_VERSION", "AUTH_REQUIRED", "AUTH_FAILED", "FORBIDDEN"]
        if fatalCodes.contains(err.code), stage != .inSession {
            fail(code: err.code, message: err.message)
            return
        }
        if stage == .requesting {
            stage = .ready
            sessionId = nil
            capabilities = nil
            streamState = nil
            maxStreamFps = StreamSpec.fpsMax
            maxBitrateKbps = nil
        }
        if err.code == "SESSION_NOT_FOUND" {
            stage = .ready
            sessionId = nil
            capabilities = nil
            streamSpec = nil
            streamState = nil
            maxStreamFps = StreamSpec.fpsMax
            maxBitrateKbps = nil
        }
        emitSnapshot()
        DispatchQueue.main.async { [weak self] in
            self?.onError?(err.code, err.message)
        }
    }

    private func handleBinary(_ data: Data) {
        guard stage == .inSession else { return }
        switch FrameCodec.decode(data) {
        case .failure(let err):
            if err.isFatal {
                fail(code: err.errorCode, message: err.message)
            } else {
                reportError(code: err.errorCode, message: err.message)
            }
        case .success(let frame):
            let seq = Int64(frame.header.seq)
            let gap: Int64 = (seq > frameSeq && frameSeq > 0) ? seq - frameSeq - 1 : 0
            frameSeq = max(frameSeq, seq)
            dropped += gap
            if gap > 0 {
                emitSnapshot()
            } else {
                framesSinceSnapshot += 1
                if framesSinceSnapshot >= 12 {
                    framesSinceSnapshot = 0
                    emitSnapshot()
                }
            }
            DispatchQueue.main.async { [weak self] in
                self?.onFrame?(frame)
            }
        }
    }

    // MARK: - Sending

    private func nextId(_ prefix: String) -> String {
        msgCounter += 1
        return "\(prefix)-\(msgCounter)"
    }

    private func send(_ env: Envelope) {
        guard let text = env.encode() else { return }
        guard text.utf8.count <= Wire.maxControlBytes else {
            reportError(code: "CONTROL_TOO_LARGE", message: "控制消息超过上限")
            return
        }
        guard let task = wsTask else { return }
        task.send(.string(text)) { [weak self] error in
            guard let error = error else { return }
            self?.queue.async {
                guard let self = self else { return }
                guard self.wsTask != nil else { return }
                self.reportError(code: "SEND_FAILED", message: error.localizedDescription)
            }
        }
    }

    private func sendAction(_ action: InputAction?) {
        guard stage == .inSession, let sid = sessionId, let action = action else { return }
        guard limiter.tryAcquire() else { return }
        let env = ControllerMessages.input(sessionId: sid, id: nextId("i"), action: action)
        send(env)
    }

    private func reportError(code: String, message: String) {
        lastErrorCode = code
        lastErrorMessage = message
        emitSnapshot()
        DispatchQueue.main.async { [weak self] in
            self?.onError?(code, message)
        }
    }

    // MARK: - Heartbeat & timers

    private func startHeartbeat() {
        cancelTimer(.heartbeat)
        let intervalMs = max(helloOk?.limits.heartbeatIntervalMs ?? Wire.heartbeatIntervalMs, 1_000)
        let timeoutMs = max(helloOk?.limits.heartbeatTimeoutMs ?? Wire.heartbeatTimeoutMs, intervalMs)
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .milliseconds(Int(intervalMs)), repeating: .milliseconds(Int(intervalMs)))
        timer.setEventHandler { [weak self] in
            guard let self = self else { return }
            guard self.stage == .handshaking || self.stage == .ready
                || self.stage == .requesting || self.stage == .inSession
            else { return }
            let now = Self.nowMs()
            if now - self.lastPongMs > timeoutMs {
                self.handleDown(closeCode: 4012, reason: "heartbeat timeout")
                return
            }
            self.send(ControllerMessages.ping(nowMs: now))
        }
        heartbeatTimer = timer
        timer.resume()
    }

    private enum TimerKind { case hello, heartbeat, connect }

    private func scheduleOneShot(ms: Int, kind: TimerKind, _ body: @escaping () -> Void) {
        cancelTimer(kind)
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .milliseconds(max(ms, 1)))
        timer.setEventHandler { [weak self, weak timer] in
            timer?.cancel()
            if let self = self { self.clearTimerRef(kind) }
            body()
        }
        timer.resume()
        storeTimer(timer, kind: kind)
    }

    private func storeTimer(_ timer: DispatchSourceTimer, kind: TimerKind) {
        switch kind {
        case .hello: helloTimer = timer
        case .heartbeat: heartbeatTimer = timer
        case .connect: connectTimer = timer
        }
    }

    private func clearTimerRef(_ kind: TimerKind) {
        switch kind {
        case .hello: helloTimer = nil
        case .heartbeat: heartbeatTimer = nil
        case .connect: connectTimer = nil
        }
    }

    private func cancelTimer(_ kind: TimerKind) {
        switch kind {
        case .hello: helloTimer?.cancel(); helloTimer = nil
        case .heartbeat: heartbeatTimer?.cancel(); heartbeatTimer = nil
        case .connect: connectTimer?.cancel(); connectTimer = nil
        }
    }

    private func cancelTimers() {
        cancelTimer(.hello)
        cancelTimer(.heartbeat)
        cancelTimer(.connect)
    }

    // MARK: - Snapshot

    private func snapshotNow() -> ControllerSnapshot {
        ControllerSnapshot(
            stage: stage,
            sessionId: sessionId,
            capabilities: capabilities,
            stream: streamSpec,
            streamState: streamState,
            frameSeq: frameSeq,
            dropped: dropped,
            lastErrorCode: lastErrorCode,
            lastErrorMessage: lastErrorMessage,
            reconnectAttempt: reconnectAttempt,
            hostName: hostName,
            hostPlatform: hostPlatform,
            desiredHostId: desiredHostId,
            maxStreamFps: maxStreamFps,
            maxBitrateKbps: maxBitrateKbps
        )
    }

    private func emitSnapshot() {
        let snap = snapshotNow()
        snapshotLock.lock()
        lastSnapshot = snap
        snapshotLock.unlock()
        DispatchQueue.main.async { [weak self] in
            self?.onSnapshot?(snap)
        }
    }

    static func nowMs() -> Int64 {
        Int64(Date().timeIntervalSince1970 * 1000)
    }

    static func mapCloseCode(_ code: Int?) -> String {
        switch code {
        case 4001: return "AUTH_REQUIRED"
        case 4002: return "AUTH_FAILED"
        case 4005: return "UNSUPPORTED_VERSION"
        case 4006: return "FORBIDDEN"
        case 4011: return "DEVICE_REPLACED"
        case 4012: return "HEARTBEAT_TIMEOUT"
        case 4004: return "RATE_LIMITED"
        case 4014: return "SHUTDOWN"
        default: return "DISCONNECTED"
        }
    }
}

// MARK: - URLSessionWebSocketDelegate

extension ControllerClient: URLSessionWebSocketDelegate {
    func urlSession(
        _ session: URLSession,
        webSocketTask: URLSessionWebSocketTask,
        didOpenWithProtocol `protocol`: String?
    ) {
        socketOpened(webSocketTask)
    }

    func urlSession(
        _ session: URLSession,
        webSocketTask: URLSessionWebSocketTask,
        didCloseWith closeCode: URLSessionWebSocketTask.CloseCode,
        reason: Data?
    ) {
        guard webSocketTask === wsTask else { return }
        let raw = closeCode.rawValue
        let code: Int? = raw == 0 ? nil : raw
        let text = reason.flatMap { String(data: $0, encoding: .utf8) } ?? ""
        handleDown(closeCode: code, reason: text)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let ws = task as? URLSessionWebSocketTask, ws === wsTask else { return }
        let raw = ws.closeCode.rawValue
        let code: Int? = raw == 0 ? nil : raw
        let reason = ws.closeReason.flatMap { String(data: $0, encoding: .utf8) }
            ?? error?.localizedDescription ?? ""
        handleDown(closeCode: code, reason: reason)
    }
}
