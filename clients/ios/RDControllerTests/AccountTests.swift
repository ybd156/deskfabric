import XCTest
@testable import RDController

/// 中继账号纯逻辑单测：会话/资料解码、用户名与密码校验（镜像服务端规则）、
/// 账号鉴权拒绝判定、账号会话存储与 Keychain 键名。不涉及网络。
final class AccountTests: XCTestCase {

    private let validToken = "rdu_" + String(repeating: "A", count: 43)

    // MARK: - AccountSession / AccountProfile

    func testAccountModeTitles() {
        XCTAssertEqual(AccountMode.allCases, [.login, .register])
        XCTAssertEqual(AccountMode.login.title, "登录")
        XCTAssertEqual(AccountMode.register.title, "注册")
    }

    func testAccountSessionFrom() {
        guard let session = AccountSession.from([
            "user_id": "usr_0123456789abcdef",
            "username": "alice",
            "user_token": validToken,
            "expires_at": 1_800_000_000,
            "proto": 1,
        ]) else {
            return XCTFail("valid session JSON must decode")
        }
        XCTAssertEqual(session.userId, "usr_0123456789abcdef")
        XCTAssertEqual(session.username, "alice")
        XCTAssertEqual(session.userToken, validToken)
        XCTAssertEqual(session.expiresAt, 1_800_000_000)
        XCTAssertEqual(session.proto, 1)
        XCTAssertTrue(session.isValid)
    }

    func testAccountSessionFromDefaultsMissingNumbers() {
        guard let session = AccountSession.from([
            "user_id": "usr_0123456789abcdef",
            "username": "alice",
            "user_token": validToken,
        ]) else {
            return XCTFail("session without proto/expires_at must still decode")
        }
        XCTAssertEqual(session.expiresAt, 0)
        XCTAssertEqual(session.proto, 0)
    }

    func testAccountSessionFromRejectsInvalid() {
        XCTAssertNil(AccountSession.from([
            "username": "alice", "user_token": validToken, "proto": 1,
        ]))
        XCTAssertNil(AccountSession.from([
            "user_id": "usr_0123456789abcdef", "user_token": validToken, "proto": 1,
        ]))
        XCTAssertNil(AccountSession.from([
            "user_id": "usr_0123456789abcdef", "username": "alice", "proto": 1,
        ]))
        XCTAssertNil(AccountSession.from([
            "user_id": "usr_0123456789abcdef",
            "username": "alice",
            "user_token": "rdt_" + String(repeating: "A", count: 43),
            "proto": 1,
        ]))
        XCTAssertNil(AccountSession.from([
            "user_id": "", "username": "alice", "user_token": validToken, "proto": 1,
        ]))
    }

    func testAccountProfileFrom() {
        guard let profile = AccountProfile.from([
            "user_id": "usr_0123456789abcdef", "username": "alice", "proto": 1,
        ]) else {
            return XCTFail("valid profile JSON must decode")
        }
        XCTAssertEqual(profile.userId, "usr_0123456789abcdef")
        XCTAssertEqual(profile.username, "alice")
        XCTAssertEqual(profile.proto, 1)
        XCTAssertNil(AccountProfile.from(["username": "alice", "proto": 1]))
        XCTAssertNil(AccountProfile.from(["user_id": "usr_0123456789abcdef", "proto": 1]))
    }

    // MARK: - AccountRules (mirror relay/src/auth.rs)

    func testNormalizeUsernameMirrorsServerRules() {
        XCTAssertEqual(AccountRules.normalizeUsername("  Alice  "), "alice")
        XCTAssertEqual(AccountRules.normalizeUsername("abc"), "abc")
        XCTAssertEqual(AccountRules.normalizeUsername("a_b-c.d"), "a_b-c.d")
        XCTAssertEqual(AccountRules.normalizeUsername("1user"), "1user")
        XCTAssertNil(AccountRules.normalizeUsername("ab"))
        XCTAssertNil(AccountRules.normalizeUsername("_user"))
        XCTAssertNil(AccountRules.normalizeUsername("-user"))
        XCTAssertNil(AccountRules.normalizeUsername(".user"))
        XCTAssertNil(AccountRules.normalizeUsername("bad name"))
        XCTAssertNil(AccountRules.normalizeUsername("user@example"))
        XCTAssertNil(AccountRules.normalizeUsername("用户abc"))
        XCTAssertNil(AccountRules.normalizeUsername(""))
        let maxName = String(repeating: "a", count: AccountRules.usernameMaxLength)
        XCTAssertEqual(AccountRules.normalizeUsername(maxName), maxName)
        XCTAssertNil(AccountRules.normalizeUsername(maxName + "a"))
    }

    func testPasswordValidation() {
        XCTAssertFalse(AccountRules.isValidPassword(""))
        XCTAssertFalse(AccountRules.isValidPassword("1234567"))
        XCTAssertTrue(AccountRules.isValidPassword("12345678"))
        let maxPassword = String(repeating: "x", count: AccountRules.passwordMaxLength)
        XCTAssertTrue(AccountRules.isValidPassword(maxPassword))
        XCTAssertFalse(AccountRules.isValidPassword(maxPassword + "x"))
        XCTAssertFalse(AccountRules.isValidPassword("pass word\n"))
        XCTAssertFalse(AccountRules.isValidPassword("pass\tword"))
        XCTAssertTrue(AccountRules.isValidPassword("密码密码密码密码"))
    }

    func testAccountTokenValidation() {
        XCTAssertTrue(AccountRules.isValidToken(validToken))
        XCTAssertFalse(AccountRules.isValidToken("rdu_" + String(repeating: "A", count: 42)))
        XCTAssertFalse(AccountRules.isValidToken("rdu_" + String(repeating: "A", count: 44)))
        XCTAssertFalse(AccountRules.isValidToken("rdu_" + String(repeating: "A", count: 42) + "+"))
        XCTAssertFalse(AccountRules.isValidToken("rdt_" + String(repeating: "A", count: 43)))
        XCTAssertFalse(AccountRules.isValidToken(""))
    }

    // MARK: - Auth rejection classification

    func testIsAccountAuthRejection() {
        XCTAssertTrue(ControllerApiError.http(status: 401, code: "AUTH_REQUIRED", message: "x").isAccountAuthRejection)
        XCTAssertTrue(ControllerApiError.http(status: 401, code: "AUTH_FAILED", message: "x").isAccountAuthRejection)
        XCTAssertFalse(ControllerApiError.http(status: 403, code: "FORBIDDEN", message: "x").isAccountAuthRejection)
        XCTAssertFalse(ControllerApiError.http(status: 409, code: "INVALID_REQUEST", message: "x").isAccountAuthRejection)
        XCTAssertFalse(ControllerApiError.http(status: 401, code: "INTERNAL", message: "x").isAccountAuthRejection)
        XCTAssertFalse(ControllerApiError.network("offline").isAccountAuthRejection)
        XCTAssertFalse(ControllerApiError.invalidInput("bad").isAccountAuthRejection)
    }

    // MARK: - Account session storage

    func testStoredAccountSessionValidity() {
        XCTAssertTrue(StoredAccountSession(token: validToken, username: "alice").isValid)
        XCTAssertFalse(StoredAccountSession(token: "rdu_short", username: "alice").isValid)
        XCTAssertFalse(StoredAccountSession(token: validToken, username: "").isValid)
    }

    func testInMemoryAccountStore() {
        let store = InMemoryAccountSessionStore()
        XCTAssertNil(store.load())
        XCTAssertFalse(store.save(token: "rdu_short", username: "alice"))
        XCTAssertNil(store.load())
        XCTAssertFalse(store.save(token: validToken, username: ""))
        XCTAssertNil(store.load())
        XCTAssertTrue(store.save(token: validToken, username: "alice"))
        XCTAssertEqual(store.load(), StoredAccountSession(token: validToken, username: "alice"))
        store.clear()
        XCTAssertNil(store.load())
    }

    func testKeychainAccountKeysAreDistinctFromControllerKeys() {
        XCTAssertEqual(KeychainAccountSessionStore.tokenAccount, "rd.account.token")
        XCTAssertEqual(KeychainAccountSessionStore.usernameAccount, "rd.account.username")
        XCTAssertNotEqual(KeychainAccountSessionStore.tokenAccount, KeychainAccountSessionStore.usernameAccount)
        for controllerKey in ["rd.controller.token", "rd.controller.credentials"] {
            XCTAssertNotEqual(KeychainAccountSessionStore.tokenAccount, controllerKey)
            XCTAssertNotEqual(KeychainAccountSessionStore.usernameAccount, controllerKey)
        }
    }
}
