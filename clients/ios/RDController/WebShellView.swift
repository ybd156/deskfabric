import SwiftUI
import WebKit
import SafariServices

/// 壳的加载状态（驱动 SwiftUI 覆盖层）。
enum ShellLoadState: Equatable {
    case idle
    case loading
    case loaded
    case offline(String)
}

/// 壳的视图模型：加载状态 + 重试计数（`reloadToken` 递增即触发 `webView.load`）。
final class ShellModel: ObservableObject {
    @Published var state: ShellLoadState = .idle
    @Published var reloadToken: Int = 0

    var launchURL: URL? { ShellConfig.launchURL }

    func retry() {
        state = .loading
        reloadToken &+= 1
    }
}

/// `WKWebView` 的 SwiftUI 包装（见 docs/spikes/ios.md §8.2/§8.3）。
struct WebShellView: UIViewRepresentable {
    @ObservedObject var model: ShellModel

    func makeCoordinator() -> Coordinator { Coordinator(model: model) }

    func makeUIView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.defaultWebpagePreferences.allowsContentJavaScript = true
        config.mediaTypesRequiringUserActionForPlayback = []
        config.websiteDataStore = .default()
        config.userContentController.addUserScript(
            ShellBridge.bootstrapScript(token: KeychainStore.read())
        )
        let bridge = ShellBridge()
        config.userContentController.add(bridge, name: ShellBridge.handlerName)

        let webView = WKWebView(frame: .zero, configuration: config)
        bridge.webView = webView
        context.coordinator.bridge = bridge
        context.coordinator.webView = webView

        webView.navigationDelegate = context.coordinator
        webView.uiDelegate = context.coordinator
        webView.allowsBackForwardNavigationGestures = false
        webView.scrollView.isScrollEnabled = false
        webView.scrollView.bounces = false
        webView.scrollView.contentInsetAdjustmentBehavior = .never

        // 启动不白闪：与页面背景色一致（#0b1220）。
        let bg = UIColor(red: 0x0b / 255.0, green: 0x12 / 255.0, blue: 0x20 / 255.0, alpha: 1)
        webView.isOpaque = false
        webView.backgroundColor = bg
        webView.scrollView.backgroundColor = bg

        if #available(iOS 16.4, *) {
            #if DEBUG
            webView.isInspectable = true
            #endif
        }

        context.coordinator.loadIfNeeded()
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        context.coordinator.loadIfNeeded()
    }

    // MARK: - Coordinator

    final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate {
        private let model: ShellModel
        weak var webView: WKWebView?
        var bridge: ShellBridge?
        private var lastReloadToken = -1

        init(model: ShellModel) {
            self.model = model
        }

        private var relayHost: String? { model.launchURL?.host }
        private var allowLocalHTTP: Bool { model.launchURL.map { URLPolicy.isLocalHTTPAllowed($0) } ?? false }

        func loadIfNeeded() {
            guard lastReloadToken != model.reloadToken else { return }
            lastReloadToken = model.reloadToken
            guard let url = model.launchURL else {
                setState(.offline("未配置中继地址（Info.plist: RelayPublicURL，必须 https）"))
                return
            }
            setState(.loading)
            webView?.load(URLRequest(url: url))
        }

        private func setState(_ state: ShellLoadState) {
            if Thread.isMainThread {
                model.state = state
            } else {
                DispatchQueue.main.async { [weak self] in self?.model.state = state }
            }
        }

        // MARK: WKNavigationDelegate

        func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            guard let url = navigationAction.request.url else {
                decisionHandler(.cancel)
                return
            }
            // target="_blank" / window.open：一律走外链策略（同源也不在壳内新开）。
            if navigationAction.targetFrame == nil {
                decisionHandler(.cancel)
                openExternally(url)
                return
            }
            switch URLPolicy.decide(url: url, relayHost: relayHost, allowLocalHTTP: allowLocalHTTP) {
            case .allow:
                decisionHandler(.allow)
            case .openExternally:
                decisionHandler(.cancel)
                openExternally(url)
            case .cancel:
                decisionHandler(.cancel)
            }
        }

        func webView(_ webView: WKWebView, decidePolicyFor navigationResponse: WKNavigationResponse, decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
            let url = (navigationResponse.response as? HTTPURLResponse)?.url ?? navigationResponse.response.url
            switch URLPolicy.decideResponse(url: url, allowLocalHTTP: allowLocalHTTP) {
            case .allow:
                decisionHandler(.allow)
            case .cancel, .openExternally:
                decisionHandler(.cancel)
            }
        }

        func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
            setState(.loading)
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            setState(.loaded)
        }

        func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
            handleFailure(error)
        }

        func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
            handleFailure(error)
        }

        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            setState(.offline("Web 内容进程已终止，请重试"))
        }

        private func handleFailure(_ error: Error) {
            let ns = error as NSError
            // 被策略取消的导航（外链、target=_blank）不是故障。
            if ns.domain == NSURLErrorDomain && ns.code == NSURLErrorCancelled { return }
            // WKErrorFrameLoadInterruptedByPolicyChange (102) 在 iOS Swift SDK 中不暴露枚举名。
            if ns.domain == WKErrorDomain && ns.code == 102 { return }
            setState(.offline(ns.localizedDescription))
        }

        // MARK: WKUIDelegate

        func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
            if let url = navigationAction.request.url { openExternally(url) }
            return nil
        }

        func webView(_ webView: WKWebView, contextMenuConfigurationForElement elementInfo: WKContextMenuElementInfo, completionHandler: @escaping (UIContextMenuConfiguration?) -> Void) {
            // 禁长按预览，防误触（页面侧另有 -webkit-touch-callout: none）。
            completionHandler(nil)
        }

        // MARK: External links

        private func openExternally(_ url: URL) {
            let scheme = url.scheme?.lowercased() ?? ""
            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                if scheme == "https" || scheme == "http" {
                    guard let top = Self.topViewController() else { return }
                    let vc = SFSafariViewController(url: url)
                    vc.modalPresentationStyle = .pageSheet
                    top.present(vc, animated: true)
                } else if scheme == "mailto" || scheme == "tel" || scheme == "sms" || scheme == "facetime" {
                    UIApplication.shared.open(url, options: [:], completionHandler: nil)
                }
            }
        }

        private static func topViewController() -> UIViewController? {
            let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            let scene = scenes.first(where: { $0.activationState == .foregroundActive }) ?? scenes.first
            var top = scene?.windows.first(where: { $0.isKeyWindow })?.rootViewController
            while let presented = top?.presentedViewController {
                top = presented
            }
            return top
        }
    }
}
