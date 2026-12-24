import SwiftUI
import UIKit

/// 原生 iOS 控制端视图模型：保管中继账号会话与配对凭据（Keychain）、主机列表、活动会话 ControllerClient 与最新帧。
@MainActor
final class ControllerAppModel: ObservableObject {
    @Published var relayURLText: String
    @Published var accountMode: AccountMode = .login
    @Published var accountUsername: String = ""
    @Published var accountToken: String?
    @Published var accountUsernameInput: String = ""
    @Published var accountPassword: String = ""
    @Published var accountSignupCode: String = ""
    @Published var accountBusy: Bool = false
    @Published var accountErrorText: String?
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
    private let accountStore: AccountSessionStoring = KeychainAccountSessionStore()
    private var client: ControllerClient?
    private var refreshingHosts = false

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
        let storedAccount = accountStore.load()
        accountToken = storedAccount?.token
        accountUsername = storedAccount?.username ?? ""
        if storedAccount != nil {
            statusText = "已登录账号，正在加载设备…"
            Task { await validateAccount() }
        } else if credentials != nil {
            statusText = "已配对，正在加载设备…"
            Task { await refreshHosts() }
        }
    }

    var relayURL: URL? {
        RelayEndpoint.normalize(relayURLText)
    }

    // MARK: - Pairing

    func pair() {
        guard !busy else { return }
        guard let accountToken = accountToken else {
            accountErrorText = "请先登录中继账号"
            return
        }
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
                let result = try await rest.claim(code: code, name: name, accountToken: accountToken, platform: "ios")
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
                if let api = error as? ControllerApiError, api.isAccountAuthRejection {
                    // 账号会话被中继拒绝：清除账号 token 并回到账号界面。
                    clearAccountSession(message: Self.describe(api))
                    return
                }
                statusText = "配对失败"
                errorText = Self.describe(error)
            }
        }
    }

    // MARK: - Relay account

    /// 启动时用 `/api/v1/auth/me` 校验本机保存的账号会话；被拒绝（401）则清除并回到账号界面。
    func validateAccount() async {
        guard let token = accountToken, let url = relayURL else { return }
        let rest = ControllerRestClient(baseURL: url)
        do {
            let profile = try await rest.me(accountToken: token)
            guard accountToken == token else { return }
            if profile.username != accountUsername {
                accountUsername = profile.username
                _ = accountStore.save(token: token, username: profile.username)
            }
            statusText = "已登录账号，正在加载设备…"
            await refreshHosts()
        } catch let api as ControllerApiError {
            guard accountToken == token else { return }
            if api.isAccountAuthRejection {
                clearAccountSession(message: Self.describe(api))
            } else {
                errorText = Self.describe(api)
            }
        } catch {
            guard accountToken == token else { return }
            errorText = error.localizedDescription
        }
    }

    /// 登录 / 注册中继账号：成功后保存 token + 用户名并进入配对流程。
    func submitAccount() {
        guard !accountBusy else { return }
        guard let url = relayURL else {
            accountErrorText = "中继地址无效：请输入 https:// 地址（Debug 构建可填局域网 http://）"
            return
        }
        let mode = accountMode
        let usernameInput = accountUsernameInput.trimmingCharacters(in: .whitespacesAndNewlines)
        let password = accountPassword
        let signupCode = accountSignupCode.trimmingCharacters(in: .whitespacesAndNewlines)
        switch mode {
        case .login:
            guard !usernameInput.isEmpty else {
                accountErrorText = "请输入用户名"
                return
            }
            guard !password.isEmpty else {
                accountErrorText = "请输入密码"
                return
            }
        case .register:
            guard AccountRules.normalizeUsername(usernameInput) != nil else {
                accountErrorText = "用户名须为 3-32 位小写字母、数字、_、.、-，且以字母或数字开头"
                return
            }
            guard AccountRules.isValidPassword(password) else {
                accountErrorText = "密码须为 8-128 个字符，且不含控制字符"
                return
            }
        }
        accountBusy = true
        accountErrorText = nil
        Task {
            do {
                let rest = ControllerRestClient(baseURL: url)
                let session: AccountSession
                switch mode {
                case .login:
                    session = try await rest.login(username: usernameInput, password: password)
                case .register:
                    session = try await rest.register(username: usernameInput, password: password, signupCode: signupCode)
                }
                applyAccountSession(session, relayURL: url)
            } catch {
                accountBusy = false
                accountErrorText = Self.describe(error)
            }
        }
    }

    private func applyAccountSession(_ session: AccountSession, relayURL: URL) {
        UserDefaults.standard.set(relayURL.absoluteString, forKey: Self.relayKey)
        let saved = accountStore.save(token: session.userToken, username: session.username)
        accountToken = session.userToken
        accountUsername = session.username
        accountUsernameInput = ""
        accountPassword = ""
        accountSignupCode = ""
        accountErrorText = nil
        accountBusy = false
        errorText = saved ? nil : "账号已登录（凭据仅保存在内存）"
        statusText = "已登录：\(session.username)，正在加载设备…"
        Task { await refreshHosts() }
    }

    /// 退出登录：清除本机账号会话 + 控制器凭据并回到账号界面，再尽力调用 `/auth/logout` 吊销服务端会话。
    func logout() {
        guard !accountBusy else { return }
        let token = accountToken
        let url = relayURL
        clearAccountSession()
        guard let token = token, let url = url else { return }
        Task {
            let rest = ControllerRestClient(baseURL: url)
            _ = try? await rest.logout(accountToken: token)
        }
    }

    private func clearAccountSession(message: String? = nil) {
        client?.disconnect()
        client = nil
        showSession = false
        frameImage = nil
        snapshot = ControllerSnapshot()
        store.clear()
        credentials = nil
        hosts = []
        accountStore.clear()
        accountToken = nil
        accountUsername = ""
        accountUsernameInput = ""
        accountPassword = ""
        accountSignupCode = ""
        accountErrorText = message
        busy = false
        accountBusy = false
        statusText = "未配对"
        errorText = nil
    }

    func refreshHosts() async {
        guard !refreshingHosts else { return }
        guard let token = accountToken, let url = relayURL else { return }
        refreshingHosts = true
        defer { refreshingHosts = false }
        do {
            let rest = ControllerRestClient(baseURL: url)
            let resolved = try await resolveHosts(rest: rest, accountToken: token)
            guard accountToken == token else { return }
            credentials = resolved.credentials
            hosts = resolved.hosts
            let online = resolved.hosts.filter { $0.online }.count
            statusText = resolved.hosts.isEmpty
                ? "暂无设备：登录同一账号的主机会自动出现在这里"
                : "我的设备 \(resolved.hosts.count) 台（在线 \(online) 台）"
            errorText = nil
        } catch let api as ControllerApiError {
            guard accountToken == token else { return }
            if api.isAccountAuthRejection {
                clearAccountSession(message: Self.describe(api))
            } else {
                errorText = Self.describe(api)
                statusText = "刷新设备失败"
            }
        } catch {
            guard accountToken == token else { return }
            errorText = error.localizedDescription
        }
    }

    /// Account-scoped controller token resolution (API v1.7):
    /// 1. reuse a locally persisted controller token and try `GET /controller/pairings`;
    /// 2. when missing or rejected with 401/403, call `POST /controller/session` (rotates the
    ///    account controller token), persist it, then list again.
    private func resolveHosts(
        rest: ControllerRestClient,
        accountToken: String
    ) async throws -> (credentials: ControllerCredentials, hosts: [HostInfo]) {
        let name = controllerSessionName()
        if let existing = credentials, existing.isValid {
            do {
                let list = try await rest.listPairings(credentials: existing)
                return (existing, list)
            } catch let api as ControllerApiError where Self.isControllerAuthRejection(api) {
                // Token missing/rotated on the relay: recreate below.
            }
        }
        let fresh = try await rest.createControllerSession(
            accountToken: accountToken,
            name: name,
            platform: "ios",
            controllerId: credentials?.controllerId
        )
        _ = store.save(fresh)
        let list = try await rest.listPairings(credentials: fresh)
        return (fresh, list)
    }

    private func controllerSessionName() -> String {
        let name = controllerName.trimmingCharacters(in: .whitespacesAndNewlines)
        return name.isEmpty ? "iPhone 控制端" : String(name.prefix(64))
    }

    /// `pairings` rejected the controller token (401/403): rebuild via account session.
    nonisolated static func isControllerAuthRejection(_ error: ControllerApiError) -> Bool {
        if case .http(let status, _, _) = error {
            return status == 401 || status == 403
        }
        return false
    }

    func unpair(_ host: HostInfo) {
        guard host.source == HostSource.pairing else { return }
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
        statusText = "已清除控制端凭据，刷新后将按账号重新绑定"
        errorText = nil
    }

    // MARK: - Session

    func connect(_ host: HostInfo, preset: StreamPreset = .balanced) {
        guard host.online else {
            errorText = "\(host.name.isEmpty ? host.deviceId : host.name) 当前离线，无法连接"
            return
        }
        guard let creds = credentials, let url = relayURL else {
            errorText = "中继地址无效或尚未绑定控制端，请刷新我的设备"
            Task { await refreshHosts() }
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

    /// 发送完整流配置：未指定的字段回落到所选预设的默认值（协议 v1.5：每次 configure 都以预设为 base）。
    func configureStream(
        _ preset: StreamPreset,
        fps: Int? = nil,
        quality: Int? = nil,
        maxBitrateKbps: Int? = nil
    ) {
        let base = preset.spec
        client?.configureStream(
            preset: preset,
            fps: fps ?? base.fps,
            longEdge: base.longEdge,
            quality: quality ?? base.quality,
            maxBitrateKbps: maxBitrateKbps ?? base.maxBitrateKbps
        )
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
