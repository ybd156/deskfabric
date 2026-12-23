import Foundation
import Security

/// 极简 Keychain 封装：存控制器 token 与控制器凭据 JSON。
///
/// 目的：iOS ITP 会在 7 天不活跃后清理脚本可写存储，凭据一旦被清就需要重新配对；
/// 原生控制器把 `{controller_id, controller_token}` 以 JSON 存进 `rd.controller.credentials`。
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
