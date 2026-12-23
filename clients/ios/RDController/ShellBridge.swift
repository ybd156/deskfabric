import UIKit
import WebKit

/// 处理 PWA 通过 `window.webkit.messageHandlers.rd.postMessage({op, ...})` 发来的消息。
///
/// 桥故意保持很小（见 docs/spikes/ios.md §8.4）：
/// - `ready`                无动作（PWA 启动完成通知）
/// - `wake`   `{value: Bool}` 屏幕常亮（`isIdleTimerDisabled`），兜底 WKWebView 无 Wake Lock
/// - `haptic` `{style}`     轻触觉反馈
/// - `token.set` `{value}`  写/删 Keychain（value 为空串即删除）
/// - `token.get`            读 Keychain，通过 `window.__rdShellReply(msg)` 回调
/// - `device.info`          设备名/型号/系统版本，经 `__rdShellReply` 回调
/// - `pair.scan`            可选（MVP 未实现扫码），返回 `{ok:false, error:"not_implemented"}`
final class ShellBridge: NSObject, WKScriptMessageHandler {
    static let handlerName = "rd"

    weak var webView: WKWebView?

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let body = message.body as? [String: Any], let op = body["op"] as? String else { return }
        let replyId = body["id"]

        switch op {
        case "ready":
            break
        case "wake":
            applyWake(body["value"] as? Bool ?? false)
        case "haptic":
            let style = Self.feedbackStyle(body["style"] as? String ?? "light")
            UIImpactFeedbackGenerator(style: style).impactOccurred()
        case "token.set":
            let value = body["value"] as? String ?? ""
            if value.isEmpty {
                KeychainStore.delete()
            } else {
                KeychainStore.write(value)
            }
            reply(["op": "token.set", "id": replyId ?? NSNull(), "ok": true])
        case "token.get":
            reply(["op": "token.get", "id": replyId ?? NSNull(), "value": KeychainStore.read() ?? NSNull()])
        case "device.info":
            let device = UIDevice.current
            reply([
                "op": "device.info",
                "id": replyId ?? NSNull(),
                "name": device.name,
                "model": device.model,
                "systemVersion": device.systemVersion,
            ])
        case "pair.scan":
            reply(["op": "pair.scan", "id": replyId ?? NSNull(), "ok": false, "error": "not_implemented"])
        default:
            break
        }
    }

    private func applyWake(_ on: Bool) {
        if Thread.isMainThread {
            UIApplication.shared.isIdleTimerDisabled = on
        } else {
            DispatchQueue.main.async { UIApplication.shared.isIdleTimerDisabled = on }
        }
    }

    private static func feedbackStyle(_ name: String) -> UIImpactFeedbackGenerator.FeedbackStyle {
        switch name {
        case "medium": return .medium
        case "heavy": return .heavy
        case "soft": return .soft
        default: return .light
        }
    }

    /// 通过页面全局函数 `window.__rdShellReply(msg)` 回传结果；页面未安装该函数时静默忽略。
    private func reply(_ payload: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: payload, options: []),
              let json = String(data: data, encoding: .utf8)
        else { return }
        let js = "window.__rdShellReply && window.__rdShellReply(\(json));"
        DispatchQueue.main.async { [weak self] in
            self?.webView?.evaluateJavaScript(js, completionHandler: nil)
        }
    }

    /// 文档开始前注入的引导脚本：
    /// 1. 标记 `window.__rdShell = 'ios'`（与 UA 判断互为双保险）；
    /// 2. 若 Keychain 有 token 且 localStorage 里没有，则回填 `rd.controller.token`（app.js 启动即可用）；
    /// 3. 安装 `__rdShellReply`，把桥回调派发为 `rd-shell-reply` 自定义事件。
    static func bootstrapScript(token: String?) -> WKUserScript {
        let tokenLiteral = jsonStringLiteral(token)
        let source = """
        (function () {
          window.__rdShell = 'ios';
          try {
            var t = \(tokenLiteral);
            if (t && !localStorage.getItem('rd.controller.token')) {
              localStorage.setItem('rd.controller.token', t);
            }
          } catch (e) {}
          window.__rdShellReply = function (msg) {
            try {
              window.dispatchEvent(new CustomEvent('rd-shell-reply', { detail: msg }));
            } catch (e) {}
          };
        })();
        """
        return WKUserScript(source: source, injectionTime: .atDocumentStart, forMainFrameOnly: true)
    }

    private static func jsonStringLiteral(_ value: String?) -> String {
        guard let value = value, !value.isEmpty,
              let data = try? JSONSerialization.data(withJSONObject: [value], options: []),
              let arrayLiteral = String(data: data, encoding: .utf8)
        else { return "null" }
        // arrayLiteral 形如 ["..."]，去掉首尾方括号得到 JSON 字符串字面量。
        return String(arrayLiteral.dropFirst().dropLast())
    }
}
