import Foundation

/// Errors surfaced by the controller REST API (`/api/v1/...`).
enum ControllerApiError: Error, Equatable {
    case invalidInput(String)
    case network(String)
    case http(status: Int, code: String, message: String)
    case invalidResponse(String)

    var code: String {
        switch self {
        case .invalidInput: return "INVALID_REQUEST"
        case .network: return "NETWORK_ERROR"
        case .http(_, let code, _): return code
        case .invalidResponse: return "INVALID_RESPONSE"
        }
    }

    var message: String {
        switch self {
        case .invalidInput(let m): return m
        case .network(let m): return m
        case .http(_, _, let message): return message
        case .invalidResponse(let m): return m
        }
    }

    var isAuthFailure: Bool {
        switch self {
        case .http(let status, let code, _):
            return status == 401 || status == 403 || code == "AUTH_FAILED" || code == "AUTH_REQUIRED"
        default:
            return false
        }
    }

    /// 中继账号会话被拒绝（`claim` / `auth/me` 返回 401 AUTH_REQUIRED / AUTH_FAILED）：
    /// 需要清除本机账号 token 并回到账号登录界面。403 FORBIDDEN（如邀请码错误、
    /// 注册关闭）不代表账号会话失效，不在此列。
    var isAccountAuthRejection: Bool {
        switch self {
        case .http(let status, let code, _):
            return status == 401 && (code == "AUTH_REQUIRED" || code == "AUTH_FAILED")
        default:
            return false
        }
    }

    static func fromStatus(_ status: Int, code: String?, message: String?) -> ControllerApiError {
        let fallback: String
        switch status {
        case 400: fallback = "INVALID_REQUEST"
        case 401: fallback = "AUTH_FAILED"
        case 403: fallback = "FORBIDDEN"
        case 404: fallback = "NOT_FOUND"
        case 409: fallback = "SESSION_BUSY"
        case 413: fallback = "PAYLOAD_TOO_LARGE"
        case 429: fallback = "RATE_LIMITED"
        default: fallback = status >= 500 ? "INTERNAL" : "INVALID_REQUEST"
        }
        return .http(status: status, code: code ?? fallback, message: message ?? "HTTP \(status)")
    }
}

/// Relay base URL helpers shared by REST + WebSocket paths.
enum RelayEndpoint {
    /// Trim, default scheme `http://`, accept only http/https, strip query/fragment/trailing slashes.
    /// Plain `http` is accepted only for private hosts in Debug builds (ATS alignment with URLPolicy).
    static func normalize(_ raw: String) -> URL? {
        var s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.isEmpty { return nil }
        if !s.contains("://") { s = "http://" + s }
        guard var comps = URLComponents(string: s),
              let scheme = comps.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              let host = comps.host, !host.isEmpty
        else { return nil }
        comps.query = nil
        comps.fragment = nil
        var path = comps.path
        while path.hasSuffix("/") { path.removeLast() }
        comps.path = path
        guard let url = comps.url else { return nil }
        if scheme == "http", !URLPolicy.isLocalHTTPAllowed(url) { return nil }
        return url
    }

    /// Origin string (`scheme://host[:port]`) used for display and trust checks.
    static func origin(_ url: URL) -> String {
        var s = "\(url.scheme ?? "https")://\(url.host ?? "")"
        if let port = url.port {
            let isDefault = (url.scheme == "https" && port == 443) || (url.scheme == "http" && port == 80)
            if !isDefault { s += ":\(port)" }
        }
        return s
    }

    /// `/ws` WebSocket URL derived from the relay base URL (default ports omitted).
    static func wsURL(for base: URL) -> URL? {
        guard let scheme = base.scheme?.lowercased(), scheme == "http" || scheme == "https",
              var comps = URLComponents(url: base, resolvingAgainstBaseURL: false),
              let host = comps.host, !host.isEmpty
        else { return nil }
        comps.scheme = scheme == "https" ? "wss" : "ws"
        comps.query = nil
        comps.fragment = nil
        var path = comps.path
        while path.hasSuffix("/") { path.removeLast() }
        comps.path = path + Wire.wsPath
        if let port = comps.port,
           (comps.scheme == "wss" && port == 443) || (comps.scheme == "ws" && port == 80) {
            comps.port = nil
        }
        return comps.url
    }
}

/// Thin async REST client for relay accounts, pairing + controller pairings.
///
/// Endpoints (PROTOCOL §4):
/// - `POST /api/v1/auth/register` → `{user_id, username, user_token, expires_at, proto}`
/// - `POST /api/v1/auth/login` → same shape
/// - `GET  /api/v1/auth/me` (Bearer account token `rdu_...`) → `{user_id, username, proto}`
/// - `POST /api/v1/auth/logout` (Bearer account token) → `{ok:true}`
/// - `POST /api/v1/pairing/claim` → `{controller_id, controller_token, host{device_id,name,platform}, proto}`
/// - `POST /api/v1/controller/session` (Bearer account token) → `{controller_id, controller_token, proto}`
/// - `GET  /api/v1/controller/pairings` (Bearer controller token)
///   → `{hosts:[{device_id,name,platform,paired_at:number|null,online,source:"pairing"|"account"}]}`
/// - `DELETE /api/v1/controller/pairings/{device_id}` → 204
final class ControllerRestClient {
    let baseURL: URL
    private let session: URLSession

    init(baseURL: URL, session: URLSession = .shared) {
        self.baseURL = baseURL
        self.session = session
    }

    /// Claim a pairing code. The relay account session token is sent only here
    /// (`Authorization: Bearer rdu_...`), never to WebSocket hello or controller-token endpoints.
    func claim(code rawCode: String, name: String, accountToken: String, platform: String = "ios") async throws -> ClaimResult {
        let code = rawCode.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Wire.matches(Wire.pairCodePattern, code) else {
            throw ControllerApiError.invalidInput("请输入 6 位数字配对码")
        }
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let finalName = trimmedName.isEmpty ? "iOS" : String(trimmedName.prefix(64))
        guard Wire.matches(Wire.platformPattern, platform) else {
            throw ControllerApiError.invalidInput("platform 非法: \(platform)")
        }
        guard AccountRules.isValidToken(accountToken) else {
            throw ControllerApiError.http(status: 401, code: "AUTH_REQUIRED", message: "请先登录中继账号")
        }
        guard let url = endpoint("api/v1/pairing/claim") else {
            throw ControllerApiError.invalidInput("中继地址无效")
        }
        let body: JSONDict = [
            "code": code,
            "controller": ["name": finalName, "platform": platform],
        ]
        let data = try await request(method: "POST", url: url, body: body, token: accountToken)
        guard let obj = Wire.parseObject(data),
              let controllerId = obj.str("controller_id"),
              let token = obj.str("controller_token"),
              let host = obj.dict("host"),
              let hostId = host.str("device_id")
        else { throw ControllerApiError.invalidResponse("配对响应格式错误") }
        let creds = ControllerCredentials(controllerId: controllerId, controllerToken: token)
        guard creds.isValid else {
            throw ControllerApiError.invalidResponse("配对响应凭据格式错误")
        }
        let proto = obj.int("proto") ?? 0
        guard proto == Wire.proto else {
            throw ControllerApiError.http(status: 426, code: "UNSUPPORTED_VERSION", message: "中继协议版本不兼容 (proto=\(proto))")
        }
        let info = HostInfo(
            deviceId: hostId,
            name: host.str("name") ?? "",
            platform: host.str("platform") ?? "",
            pairedAt: 0,
            online: true,
            source: HostSource.pairing
        )
        return ClaimResult(credentials: creds, host: info)
    }

    /// `POST /api/v1/controller/session` (Bearer account token `rdu_...`) → controller credentials.
    /// Pass `controllerId` (the generated `ctl_…` id saved from an earlier call) to rotate
    /// that same controller's token; identity is the id, never the display name.
    func createControllerSession(
        accountToken: String,
        name: String = "iPhone 控制端",
        platform: String = "ios",
        controllerId: String? = nil
    ) async throws -> ControllerCredentials {
        guard Wire.matches(Wire.platformPattern, platform) else {
            throw ControllerApiError.invalidInput("platform 非法: \(platform)")
        }
        guard AccountRules.isValidToken(accountToken) else {
            throw ControllerApiError.http(status: 401, code: "AUTH_REQUIRED", message: "请先登录中继账号")
        }
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let finalName = String((trimmed.isEmpty ? "iPhone 控制端" : trimmed).prefix(64))
        guard let url = endpoint("api/v1/controller/session") else {
            throw ControllerApiError.invalidInput("中继地址无效")
        }
        var body: JSONDict = ["name": finalName, "platform": platform]
        if let cid = controllerId, cid.hasPrefix("ctl_") {
            body["controller_id"] = cid
        }
        let data = try await request(method: "POST", url: url, body: body, token: accountToken)
        guard let obj = Wire.parseObject(data),
              let controllerId = obj.str("controller_id"),
              let token = obj.str("controller_token")
        else { throw ControllerApiError.invalidResponse("控制器会话响应格式错误") }
        let creds = ControllerCredentials(controllerId: controllerId, controllerToken: token)
        guard creds.isValid else {
            throw ControllerApiError.invalidResponse("控制器会话凭据格式错误")
        }
        let proto = obj.int("proto") ?? 0
        guard proto == Wire.proto else {
            throw ControllerApiError.http(status: 426, code: "UNSUPPORTED_VERSION", message: "中继协议版本不兼容 (proto=\(proto))")
        }
        return creds
    }

    func listPairings(credentials: ControllerCredentials) async throws -> [HostInfo] {
        guard credentials.isValid else {
            throw ControllerApiError.invalidInput("控制器凭据无效")
        }
        guard let url = endpoint("api/v1/controller/pairings") else {
            throw ControllerApiError.invalidInput("中继地址无效")
        }
        let data = try await request(method: "GET", url: url, body: nil, token: credentials.controllerToken)
        guard let obj = Wire.parseObject(data), let arr = obj.arr("hosts") else {
            throw ControllerApiError.invalidResponse("主机列表格式错误")
        }
        var out: [HostInfo] = []
        for item in arr {
            guard let d = item as? JSONDict,
                  let id = d.str("device_id"), !id.isEmpty
            else { continue }
            out.append(HostInfo(
                deviceId: id,
                name: d.str("name") ?? "",
                platform: d.str("platform") ?? "",
                pairedAt: d.int64("paired_at"),
                online: d.bool("online") ?? false,
                source: HostSource.normalize(d.str("source"))
            ))
        }
        return HostInfo.sort(out)
    }

    /// Returns `true` when the pairing existed and was removed (204), `false` on 404.
    func unpair(credentials: ControllerCredentials, deviceId: String) async throws -> Bool {
        guard credentials.isValid else {
            throw ControllerApiError.invalidInput("控制器凭据无效")
        }
        let encoded = deviceId.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? deviceId
        guard let url = endpoint("api/v1/controller/pairings/\(encoded)") else {
            throw ControllerApiError.invalidInput("中继地址无效")
        }
        do {
            _ = try await request(method: "DELETE", url: url, body: nil, token: credentials.controllerToken)
            return true
        } catch let err as ControllerApiError {
            if case .http(let status, _, _) = err, status == 404 { return false }
            throw err
        }
    }

    // MARK: - Relay accounts

    /// `POST /api/v1/auth/register` → account session (201).
    func register(username: String, password: String, signupCode: String = "") async throws -> AccountSession {
        guard let normalized = AccountRules.normalizeUsername(username) else {
            throw ControllerApiError.invalidInput("用户名须为 3-32 位小写字母、数字、_、.、-，且以字母或数字开头")
        }
        guard AccountRules.isValidPassword(password) else {
            throw ControllerApiError.invalidInput("密码须为 8-128 个字符，且不含控制字符")
        }
        guard let url = endpoint("api/v1/auth/register") else {
            throw ControllerApiError.invalidInput("中继地址无效")
        }
        var body: JSONDict = ["username": normalized, "password": password]
        let code = signupCode.trimmingCharacters(in: .whitespacesAndNewlines)
        if !code.isEmpty { body["signup_code"] = code }
        let data = try await request(method: "POST", url: url, body: body, token: nil)
        return try parseAccountSession(data)
    }

    /// `POST /api/v1/auth/login` → account session (200).
    func login(username: String, password: String) async throws -> AccountSession {
        let trimmed = username.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            throw ControllerApiError.invalidInput("请输入用户名")
        }
        guard !password.isEmpty else {
            throw ControllerApiError.invalidInput("请输入密码")
        }
        guard let url = endpoint("api/v1/auth/login") else {
            throw ControllerApiError.invalidInput("中继地址无效")
        }
        let body: JSONDict = ["username": trimmed, "password": password]
        let data = try await request(method: "POST", url: url, body: body, token: nil)
        return try parseAccountSession(data)
    }

    /// `GET /api/v1/auth/me` (Bearer account token) → account profile.
    func me(accountToken: String) async throws -> AccountProfile {
        guard AccountRules.isValidToken(accountToken) else {
            throw ControllerApiError.http(status: 401, code: "AUTH_REQUIRED", message: "请先登录中继账号")
        }
        guard let url = endpoint("api/v1/auth/me") else {
            throw ControllerApiError.invalidInput("中继地址无效")
        }
        let data = try await request(method: "GET", url: url, body: nil, token: accountToken)
        guard let obj = Wire.parseObject(data), let profile = AccountProfile.from(obj) else {
            throw ControllerApiError.invalidResponse("账号信息格式错误")
        }
        guard profile.proto == Wire.proto else {
            throw ControllerApiError.http(status: 426, code: "UNSUPPORTED_VERSION", message: "中继协议版本不兼容 (proto=\(profile.proto))")
        }
        return profile
    }

    /// `POST /api/v1/auth/logout` (Bearer account token) → `{ok:true}`.
    func logout(accountToken: String) async throws {
        guard AccountRules.isValidToken(accountToken) else { return }
        guard let url = endpoint("api/v1/auth/logout") else {
            throw ControllerApiError.invalidInput("中继地址无效")
        }
        _ = try await request(method: "POST", url: url, body: nil, token: accountToken)
    }

    private func parseAccountSession(_ data: Data) throws -> AccountSession {
        guard let obj = Wire.parseObject(data), let session = AccountSession.from(obj) else {
            throw ControllerApiError.invalidResponse("登录响应格式错误")
        }
        guard session.proto == Wire.proto else {
            throw ControllerApiError.http(status: 426, code: "UNSUPPORTED_VERSION", message: "中继协议版本不兼容 (proto=\(session.proto))")
        }
        return session
    }

    private func endpoint(_ path: String) -> URL? {
        let basePath = (URLComponents(url: baseURL, resolvingAgainstBaseURL: false)?.path ?? "")
        let prefix = basePath.hasSuffix("/") ? String(basePath.dropLast()) : basePath
        let full = prefix + "/" + path
        var comps = URLComponents(url: baseURL, resolvingAgainstBaseURL: false)
        comps?.path = full
        comps?.query = nil
        comps?.fragment = nil
        return comps?.url
    }

    private func request(method: String, url: URL, body: JSONDict?, token: String?) async throws -> Data {
        var req = URLRequest(url: url)
        req.httpMethod = method
        req.timeoutInterval = 15
        req.setValue("application/json", forHTTPHeaderField: "Accept")
        if let token = token {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        if let body = body {
            guard let payload = Wire.encodeJSONData(body) else {
                throw ControllerApiError.invalidInput("请求体编码失败")
            }
            req.httpBody = payload
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: req)
        } catch let urlError as URLError {
            throw ControllerApiError.network(urlError.localizedDescription)
        } catch {
            throw ControllerApiError.network(error.localizedDescription)
        }
        guard let http = response as? HTTPURLResponse else {
            throw ControllerApiError.invalidResponse("非 HTTP 响应")
        }
        if (200..<300).contains(http.statusCode) {
            return data
        }
        var code: String?
        var message: String?
        if let obj = Wire.parseObject(data), let err = obj.dict("error") {
            code = err.str("code")
            message = err.str("message")
        }
        throw ControllerApiError.fromStatus(http.statusCode, code: code, message: message)
    }
}
