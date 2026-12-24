import Foundation
import Security

/// 极简 Keychain 封装：存控制器 token、控制器凭据 JSON 与中继账号会话（token + 用户名）。
///
/// 目的：iOS ITP 会在 7 天不活跃后清理脚本可写存储，凭据一旦被清就需要重新配对；
/// 原生控制器把 `{controller_id, controller_token}` 以 JSON 存进 `rd.controller.credentials`；
/// 中继账号会话分别存进 `rd.account.token` 与 `rd.account.username`（与控制器凭据分键）。
enum KeychainStore {
    private static let service = "com.example.rdcontroller.token"

    static func read(account: String = "rd.controller.token") -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        guard status == errSecSuccess, let data = item as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    @discardableResult
    static func write(_ value: String, account: String = "rd.controller.token") -> Bool {
        let data = Data(value.utf8)
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        let attrs: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let status = SecItemUpdate(query as CFDictionary, attrs as CFDictionary)
        if status == errSecItemNotFound {
            var add = query
            add[kSecValueData as String] = data
            add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            return SecItemAdd(add as CFDictionary, nil) == errSecSuccess
        }
        return status == errSecSuccess
    }

    static func delete(account: String = "rd.controller.token") {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
    }
}

/// Persistence boundary for controller credentials (injectable in tests).
protocol ControllerCredentialStoring {
    func load() -> ControllerCredentials?
    func save(_ credentials: ControllerCredentials) -> Bool
    func clear()
}

/// In-memory store for unit tests / previews.
final class InMemoryControllerCredentialStore: ControllerCredentialStoring {
    private var value: ControllerCredentials?
    init(_ initial: ControllerCredentials? = nil) { value = initial }
    func load() -> ControllerCredentials? { value }
    func save(_ credentials: ControllerCredentials) -> Bool { value = credentials; return true }
    func clear() { value = nil }
}

/// Keychain-backed store (`rd.controller.credentials`). Credentials are re-validated on load.
final class KeychainControllerCredentialStore: ControllerCredentialStoring {
    private static let account = "rd.controller.credentials"

    func load() -> ControllerCredentials? {
        guard let raw = KeychainStore.read(account: Self.account),
              let data = raw.data(using: .utf8),
              let creds = try? JSONDecoder().decode(ControllerCredentials.self, from: data),
              creds.isValid
        else { return nil }
        return creds
    }

    func save(_ credentials: ControllerCredentials) -> Bool {
        guard credentials.isValid,
              let data = try? JSONEncoder().encode(credentials),
              let raw = String(data: data, encoding: .utf8)
        else { return false }
        return KeychainStore.write(raw, account: Self.account)
    }

    func clear() {
        KeychainStore.delete(account: Self.account)
    }
}

/// 本机保存的中继账号会话（Keychain：`rd.account.token` + `rd.account.username`）。
struct StoredAccountSession: Equatable {
    let token: String
    let username: String

    var isValid: Bool {
        AccountRules.isValidToken(token) && !username.isEmpty
    }
}

/// Persistence boundary for the relay account session (injectable in tests).
protocol AccountSessionStoring {
    func load() -> StoredAccountSession?
    func save(token: String, username: String) -> Bool
    func clear()
}

/// In-memory store for unit tests / previews.
final class InMemoryAccountSessionStore: AccountSessionStoring {
    private var value: StoredAccountSession?

    init(_ initial: StoredAccountSession? = nil) { value = initial }

    func load() -> StoredAccountSession? { value }

    func save(token: String, username: String) -> Bool {
        let session = StoredAccountSession(token: token, username: username)
        guard session.isValid else { return false }
        value = session
        return true
    }

    func clear() { value = nil }
}

/// Keychain-backed account session store; token and username use keys distinct from the
/// controller token (`rd.controller.token`) and controller credentials (`rd.controller.credentials`).
final class KeychainAccountSessionStore: AccountSessionStoring {
    static let tokenAccount = "rd.account.token"
    static let usernameAccount = "rd.account.username"

    func load() -> StoredAccountSession? {
        guard let token = KeychainStore.read(account: Self.tokenAccount),
              let username = KeychainStore.read(account: Self.usernameAccount)
        else { return nil }
        let session = StoredAccountSession(token: token, username: username)
        return session.isValid ? session : nil
    }

    func save(token: String, username: String) -> Bool {
        let session = StoredAccountSession(token: token, username: username)
        guard session.isValid else { return false }
        let savedToken = KeychainStore.write(token, account: Self.tokenAccount)
        let savedUsername = KeychainStore.write(username, account: Self.usernameAccount)
        if !(savedToken && savedUsername) {
            // 避免只写入一半（有 token 无用户名或反之）。
            KeychainStore.delete(account: Self.tokenAccount)
            return false
        }
        return true
    }

    func clear() {
        KeychainStore.delete(account: Self.tokenAccount)
        KeychainStore.delete(account: Self.usernameAccount)
    }
}
