import Foundation

/// 中继账号（`/api/v1/auth/*`）模型与纯逻辑校验，镜像 `relay/src/auth.rs` 的规则。
enum AccountMode: String, CaseIterable, Identifiable, Hashable {
    case login
    case register

    var id: String { rawValue }

    var title: String {
        switch self {
        case .login: return "登录"
        case .register: return "注册"
        }
    }
}

/// `POST /api/v1/auth/register` / `login` 返回的账号会话。
struct AccountSession: Equatable {
    let userId: String
    let username: String
    let userToken: String
    let expiresAt: Int64
    let proto: Int

    var isValid: Bool {
        !userId.isEmpty && !username.isEmpty && AccountRules.isValidToken(userToken)
    }

    static func from(_ obj: JSONDict) -> AccountSession? {
        guard let userId = obj.str("user_id"), !userId.isEmpty,
              let username = obj.str("username"), !username.isEmpty,
              let token = obj.str("user_token"), AccountRules.isValidToken(token)
        else { return nil }
        return AccountSession(
            userId: userId,
            username: username,
            userToken: token,
            expiresAt: obj.int64("expires_at") ?? 0,
            proto: obj.int("proto") ?? 0
        )
    }
}

/// `GET /api/v1/auth/me` 返回的账号信息。
struct AccountProfile: Equatable {
    let userId: String
    let username: String
    let proto: Int

    static func from(_ obj: JSONDict) -> AccountProfile? {
        guard let userId = obj.str("user_id"), !userId.isEmpty,
              let username = obj.str("username"), !username.isEmpty
        else { return nil }
        return AccountProfile(
            userId: userId,
            username: username,
            proto: obj.int("proto") ?? 0
        )
    }
}

/// 客户端侧账号校验规则（与中继端保持一致，失败时先本地提示再发请求）。
enum AccountRules {
    static let usernameMinLength = 3
    static let usernameMaxLength = 32
    static let passwordMinLength = 8
    static let passwordMaxLength = 128

    /// trim + 小写后 3..32 字符，首字符 `[a-z0-9]`，其余 `[a-z0-9_.-]`。
    static let usernamePattern = "^[a-z0-9][a-z0-9_.-]{2,31}$"
    /// 中继账号会话 token：`rdu_` + 32 字节 base64url（43 字符）。
    static let tokenPattern = "^rdu_[A-Za-z0-9_-]{43}$"

    static func normalizeUsername(_ raw: String) -> String? {
        let u = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let n = u.unicodeScalars.count
        guard n >= usernameMinLength, n <= usernameMaxLength,
              Wire.matches(usernamePattern, u)
        else { return nil }
        return u
    }

    /// 8..128 个字符，且不含控制字符。
    static func isValidPassword(_ password: String) -> Bool {
        let n = password.unicodeScalars.count
        guard n >= passwordMinLength, n <= passwordMaxLength else { return false }
        return !password.unicodeScalars.contains { CharacterSet.controlCharacters.contains($0) }
    }

    static func isValidToken(_ token: String) -> Bool {
        Wire.matches(tokenPattern, token)
    }
}
