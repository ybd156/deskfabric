import Foundation

/// 壳的启动配置，全部来自 Info.plist，不在代码里硬编码地址。
enum ShellConfig {
    /// 生产/发布中继地址，Info.plist 键 `RelayPublicURL`，**必须 https**。
    static var relayURL: URL? { sanitizedURL(forKey: "RelayPublicURL") }

    /// 仅 Debug 生效的局域网调试地址，Info.plist 键 `RelayDebugURL`（仅 Info-Debug.plist 提供）。
    static var debugRelayURL: URL? { sanitizedURL(forKey: "RelayDebugURL") }

    /// 壳实际加载的地址：Debug 优先局域网调试地址，Release 只认 https。
    static var launchURL: URL? {
        #if DEBUG
        if let dbg = debugRelayURL, URLPolicy.isLocalHTTPAllowed(dbg) { return dbg }
        #endif
        return relayURL
    }

    private static func sanitizedURL(forKey key: String) -> URL? {
        guard let raw = Bundle.main.object(forInfoDictionaryKey: key) as? String else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let url = URL(string: trimmed),
              let scheme = url.scheme?.lowercased(),
              let host = url.host,
              !host.isEmpty
        else { return nil }
        switch scheme {
        case "https":
            return url
        case "http":
            // 明文只在 Debug + 私有地址时放行（与 ATS NSAllowsLocalNetworking 对齐）。
            return URLPolicy.isLocalHTTPAllowed(url) ? url : nil
        default:
            return nil
        }
    }
}
