import SwiftUI
import UIKit

/// 原生 iOS 控制端视图模型：保管配对凭据（Keychain）、主机列表、活动会话 ControllerClient 与最新帧。
@MainActor
final class ControllerAppModel: ObservableObject {
    @Published var relayURLText: String
    @Published var pairCode: String = ""
    @Published var controllerName: String
    @Published var credentials: ControllerCredentials?
    @Published var hosts: [HostInfo] = []
    @Published var busy: Bool = false
    @Published var errorText: String?
    @Published var statusText: String = "未配对"
    @Published var snapshot = ControllerSnapshot()
    @Published var frameImage: UIImage?
    @Published var showSession: Bool = false

    private let store = KeychainControllerCredentialStore()
    private var client: ControllerClient?

    private static let relayKey = "rd.controller.relay"
    private static let nameKey = "rd.controller.name"

    init() {
        let defaults = UserDefaults.standard
        let saved = defaults.string(forKey: Self.relayKey) ?? ""
        // 默认用内置公网中继（RelayPublicURL）；RelayDebugURL 只是局域网调试时的可选覆盖，
        // 不再作为首次启动的默认值，保证「装完就用」。
        let fallback = ShellConfig.relayURL?.absoluteString ?? ""
        relayURLText = saved.isEmpty ? fallback : saved
        controllerName = defaults.string(forKey: Self.nameKey) ?? "iOS"
        credentials = store.load()
        if credentials != nil {
            statusText = "已配对，正在加载主机…"
            Task { await refreshHosts() }
        }
    }

    var relayURL: URL? {
        RelayEndpoint.normalize(relayURLText)
    }

    // MARK: - Pairing

    func pair() {
        guard !busy else { return }
        guard let url = relayURL else {
            errorText = "中继地址无效：请输入 https:// 地址（Debug 构建可填局域网 http://）"
            return
        }
        let name = controllerName.trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty {
            errorText = "请输入控制器名称"
            return
        }
        let code = pairCode.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Wire.matches(Wire.pairCodePattern, code) else {
            errorText = "请输入 6 位数字配对码"
            return
        }
        busy = true
        errorText = nil
        statusText = "正在配对…"
        Task {
            do {
                let rest = ControllerRestClient(baseURL: url)
                let result = try await rest.claim(code: code, name: name, platform: "ios")
                UserDefaults.standard.set(url.absoluteString, forKey: Self.relayKey)
                UserDefaults.standard.set(name, forKey: Self.nameKey)
                credentials = result.credentials
                let saved = store.save(result.credentials)
                pairCode = ""
                statusText = saved ? "配对成功：\(result.host.name)" : "配对成功（凭据仅保存在内存）"
                busy = false
                await refreshHosts()
            } catch {
                busy = false
                statusText = "配对失败"
                errorText = Self.describe(error)
            }
        }
    }

    func refreshHosts() async {
        guard let creds = credentials, let url = relayURL else { return }
        let rest = ControllerRestClient(baseURL: url)
        do {
            let list = try await rest.listPairings(credentials: creds)
            hosts = list
            statusText = list.isEmpty ? "暂无已配对主机" : "已配对 \(list.count) 台主机"
        } catch {
            errorText = Self.describe(error)
            if case ControllerApiError.http(let status, _, _) = error, status == 401 || status == 403 {
                statusText = "凭据已失效，请重新配对"
            }
        }
    }

    func unpair(_ host: HostInfo) {
        guard !busy, let creds = credentials, let url = relayURL else { return }
        busy = true
        Task {
            do {
                let rest = ControllerRestClient(baseURL: url)
                _ = try await rest.unpair(credentials: creds, deviceId: host.deviceId)
                busy = false
                await refreshHosts()
            } catch {
                busy = false
                errorText = Self.describe(error)
            }
        }
    }

    func forgetPairing() {
        client?.disconnect()
        client = nil
        store.clear()
        credentials = nil
        hosts = []
        frameImage = nil
        snapshot = ControllerSnapshot()
        statusText = "已忘记配对"
        errorText = nil
    }

    // MARK: - Session

    func connect(_ host: HostInfo, preset: StreamPreset = .balanced) {
        guard let creds = credentials, let url = relayURL else {
            errorText = "中继地址无效或尚未配对"
            return
        }
        client?.disconnect()
        let name = controllerName.trimmingCharacters(in: .whitespacesAndNewlines)
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        let c = ControllerClient(
            endpoint: url,
            credentials: creds,
            clientName: name.isEmpty ? "iOS" : name,
            platform: "ios",
            version: version
        )
        c.onSnapshot = { [weak self] snap in
            guard let self = self else { return }
            self.snapshot = snap
        }
        c.onFrame = { [weak self] frame in
            guard let self = self else { return }
            if let image = UIImage(data: frame.jpeg) {
                self.frameImage = image
            }
        }
        c.onError = { [weak self] code, message in
            guard let self = self else { return }
            self.errorText = "[\(code)] \(message)"
        }
        client = c
        frameImage = nil
        snapshot = ControllerSnapshot()
        errorText = nil
        showSession = true
        c.connect(hostDeviceId: host.deviceId, preset: preset)
    }

    func endSession() {
        client?.disconnect()
        showSession = false
        frameImage = nil
        snapshot = ControllerSnapshot()
    }

    func clearError() {
        errorText = nil
    }

    // MARK: - Input forwarding

    func sendTap(x: Double, y: Double) {
        client?.sendTap(x: x, y: y)
    }

    func sendDrag(fromX: Double, fromY: Double, toX: Double, toY: Double, durationMs: Int) {
        client?.sendDrag(fromX: fromX, fromY: fromY, toX: toX, toY: toY, durationMs: durationMs)
    }

    func sendSwipeScroll(x: Double, y: Double, dxPx: Double, dyPx: Double) {
        client?.sendSwipeScroll(x: x, y: y, dxPx: dxPx, dyPx: dyPx)
    }

    func sendKey(_ code: String) {
        client?.sendKey(code: code)
    }

    func sendText(_ value: String) {
        client?.sendText(value)
    }

    func configureStream(_ preset: StreamPreset) {
        client?.configureStream(preset: preset)
    }

    static func describe(_ error: Error) -> String {
        if let api = error as? ControllerApiError {
            switch api {
            case .network(let message):
                return "网络错误：\(message)"
            case .http(_, let code, let message):
                return "[\(code)] \(message)"
            case .invalidInput(let message):
                return message
            case .invalidResponse(let message):
                return "中继响应异常：\(message)"
            }
        }
        return error.localizedDescription
    }
}
