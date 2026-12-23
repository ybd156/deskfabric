import XCTest
@testable import RDController

/// URLPolicy 单测：壳的导航白名单是安全边界，必须可回归。
/// 运行：Xcode → RDController scheme → Test（本机未执行，见 README「未验证声明」）。
final class URLPolicyTests: XCTestCase {
    private let relay = "relay.example.com"

    private func url(_ s: String) -> URL { URL(string: s)! }

    func testSameOriginHTTPSStaysInWebView() {
        XCTAssertEqual(URLPolicy.decide(url: url("https://relay.example.com/"), relayHost: relay, allowLocalHTTP: false), .allow)
        XCTAssertEqual(URLPolicy.decide(url: url("https://RELAY.example.com/index.html?x=1"), relayHost: relay, allowLocalHTTP: false), .allow)
        XCTAssertEqual(URLPolicy.decide(url: url("https://relay.example.com:443/"), relayHost: relay, allowLocalHTTP: false), .allow)
    }

    func testOtherHTTPSHostOpensExternally() {
        XCTAssertEqual(URLPolicy.decide(url: url("https://example.org/"), relayHost: relay, allowLocalHTTP: false), .openExternally)
        XCTAssertEqual(URLPolicy.decide(url: url("https://relay.example.com.evil.test/"), relayHost: relay, allowLocalHTTP: false), .openExternally)
        XCTAssertEqual(URLPolicy.decide(url: url("https://sub.relay.example.com/"), relayHost: relay, allowLocalHTTP: false), .openExternally)
    }

    func testCleartextHTTPOnlyForSameRelayHostWhenLocalAllowed() {
        let local = "192.168.1.10"
        XCTAssertEqual(URLPolicy.decide(url: url("http://192.168.1.10:27183/"), relayHost: local, allowLocalHTTP: true), .allow)
        XCTAssertEqual(URLPolicy.decide(url: url("http://192.168.1.10:27183/"), relayHost: local, allowLocalHTTP: false), .cancel)
        XCTAssertEqual(URLPolicy.decide(url: url("http://192.168.1.11:27183/"), relayHost: local, allowLocalHTTP: true), .cancel)
        XCTAssertEqual(URLPolicy.decide(url: url("http://relay.example.com/"), relayHost: relay, allowLocalHTTP: true), .allow)
    }

    func testForbiddenAndExternalSchemes() {
        XCTAssertEqual(URLPolicy.decide(url: url("file:///etc/passwd"), relayHost: relay, allowLocalHTTP: false), .cancel)
        XCTAssertEqual(URLPolicy.decide(url: url("data:text/html,<h1>x</h1>"), relayHost: relay, allowLocalHTTP: false), .cancel)
        XCTAssertEqual(URLPolicy.decide(url: url("javascript:alert(1)"), relayHost: relay, allowLocalHTTP: false), .cancel)
        XCTAssertEqual(URLPolicy.decide(url: url("about:blank"), relayHost: relay, allowLocalHTTP: false), .allow)
        XCTAssertEqual(URLPolicy.decide(url: url("blob:https://relay.example.com/abc"), relayHost: relay, allowLocalHTTP: false), .allow)
        XCTAssertEqual(URLPolicy.decide(url: url("mailto:ops@example.com"), relayHost: relay, allowLocalHTTP: false), .openExternally)
        XCTAssertEqual(URLPolicy.decide(url: url("tel:+10000000000"), relayHost: relay, allowLocalHTTP: false), .openExternally)
    }

    func testResponsePolicyRejectsNonHTTPS() {
        XCTAssertEqual(URLPolicy.decideResponse(url: url("https://relay.example.com/app.js"), allowLocalHTTP: false), .allow)
        XCTAssertEqual(URLPolicy.decideResponse(url: url("http://192.168.1.10:27183/app.js"), allowLocalHTTP: false), .cancel)
        XCTAssertEqual(URLPolicy.decideResponse(url: url("http://192.168.1.10:27183/app.js"), allowLocalHTTP: true), .allow)
        XCTAssertEqual(URLPolicy.decideResponse(url: url("file:///tmp/x"), allowLocalHTTP: true), .cancel)
        XCTAssertEqual(URLPolicy.decideResponse(url: nil, allowLocalHTTP: true), .cancel)
    }

    func testPrivateHostClassification() {
        for h in ["localhost", "127.0.0.1", "::1", "[::1]", "10.0.0.5", "172.16.0.1", "172.31.255.254", "192.168.1.10", "169.254.1.1", "tv.local"] {
            XCTAssertTrue(URLPolicy.isPrivateHost(h), "expected private: \(h)")
        }
        for h in ["", "8.8.8.8", "172.32.0.1", "172.15.0.1", "192.169.1.1", "relay.example.com", "11.0.0.1"] {
            XCTAssertFalse(URLPolicy.isPrivateHost(h), "expected public: \(h)")
        }
    }

    func testDebugBuildAllowsLocalHTTPOnly() {
        #if DEBUG
        XCTAssertTrue(URLPolicy.isLocalHTTPAllowed(url("http://192.168.1.10:27183/")))
        XCTAssertTrue(URLPolicy.isLocalHTTPAllowed(url("http://localhost:27183/")))
        XCTAssertFalse(URLPolicy.isLocalHTTPAllowed(url("http://relay.example.com/")))
        XCTAssertFalse(URLPolicy.isLocalHTTPAllowed(url("https://relay.example.com/")))
        #else
        XCTAssertFalse(URLPolicy.isLocalHTTPAllowed(url("http://192.168.1.10:27183/")))
        #endif
    }
}
