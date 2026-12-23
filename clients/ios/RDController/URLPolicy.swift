import Foundation

/// 导航结果（纯值，可在任意平台做单元测试）。
enum NavigationDecision: Equatable {
    /// 留在 WKWebView 内加载。
    case allow
    /// 交给外部（SFSafariViewController / 系统打开）。
    case openExternally
    /// 拒绝。
    case cancel
}

/// 壳的导航策略（见 docs/spikes/ios.md §8.3）。
///
/// 规则：
/// - `https://<relay host>` 同源导航 → 留在 WebView；其它 host 的 https → 外部浏览器。
/// - `http://` 仅在 `allowLocalHTTP` 且 host 等于 relay host 时放行（仅 Debug 局域网调试）。
/// - `about:` / `blob:` 放行；`file:`、`data:` 及其它未知 scheme 拒绝。
/// - `mailto:` / `tel:` / `sms:` / `facetime:` → 系统打开。
enum URLPolicy {
    static func decide(url: URL, relayHost: String?, allowLocalHTTP: Bool) -> NavigationDecision {
        let scheme = url.scheme?.lowercased() ?? ""
        let host = url.host?.lowercased() ?? ""

        switch scheme {
        case "https":
            guard !host.isEmpty else { return .cancel }
            if let allowed = relayHost?.lowercased(), host == allowed { return .allow }
            return .openExternally
        case "http":
            if allowLocalHTTP, let allowed = relayHost?.lowercased(), host == allowed { return .allow }
            return .cancel
        case "about", "blob":
            return .allow
        case "file", "data", "":
            return .cancel
        case "mailto", "tel", "sms", "facetime":
            return .openExternally
        default:
            return .cancel
        }
    }

    /// 响应策略：只允许 https（Debug 局域网调试时允许与 relay 同源的 http）。
    static func decideResponse(url: URL?, allowLocalHTTP: Bool) -> NavigationDecision {
        guard let url = url else { return .cancel }
        switch url.scheme?.lowercased() ?? "" {
        case "https":
            return .allow
        case "http":
            return allowLocalHTTP ? .allow : .cancel
        case "about", "blob":
            return .allow
        default:
            return .cancel
        }
    }

    /// 私有/本地主机判断（不依赖构建配置，便于单测）。
    static func isPrivateHost(_ host: String) -> Bool {
        let h = host.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
        if h.isEmpty { return false }
        if h == "localhost" || h == "127.0.0.1" || h == "::1" || h == "0.0.0.0" { return true }
        if h.hasSuffix(".local") || h.hasSuffix(".localhost") { return true }
        let parts = h.split(separator: ".").compactMap { Int($0) }
        guard parts.count == 4, parts.allSatisfy({ (0...255).contains($0) }) else { return false }
        switch parts[0] {
        case 10: return true
        case 172: return (16...31).contains(parts[1])
        case 192: return parts[1] == 168
        case 169: return parts[1] == 254
        default: return false
        }
    }

    /// 明文 http 仅 Debug 构建且为私有地址时允许。
    static func isLocalHTTPAllowed(_ url: URL) -> Bool {
        #if DEBUG
        guard url.scheme?.lowercased() == "http", let host = url.host else { return false }
        return isPrivateHost(host)
        #else
        return false
        #endif
    }
}
