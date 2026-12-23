# RD 控制端 iOS 壳（`clients/ios/`，t7）

SwiftUI 应用 + `WKWebView`，只承载 `clients/web/` 的 PWA 并暴露最小原生桥。**壳内没有协议逻辑**：配对、WebSocket、帧渲染、输入映射、会话状态机全部在 PWA 里；iOS 只做控制端（第三方 App 不能被远程控制）。

> **未验证声明（必读）**：本目录的工程与代码是在 Windows 机器上写的，**没有 macOS / Xcode / iOS 模拟器 / 真机**，因此**未编译、未运行、未单测**。代码按 iOS 16+ / Swift 5.9 的公开 API 编写并做了静态检查（XML/JSON 合法、plist 键、资源引用、`project.yml` 文件清单），但首次在 Mac 上打开时可能需要修正少量编译问题。首次构建请按下面的「首次构建清单」逐项确认。PWA 本身（`clients/web/`）已在桌面 Chrome 无头 + 真实中继上端到端验证，见根目录 [docs/spikes/ios.md](../../docs/spikes/ios.md) 与 [clients/web/README.md](../web/README.md)。

## 目录

```
clients/ios/
  project.yml                     XcodeGen 工程描述（→ RDController.xcodeproj）
  RDController/
    RDControllerApp.swift         @main SwiftUI App
    RootView.swift                全屏 WKWebView + 加载中/离线覆盖层（「无法连接中继 · 重试」）
    WebShellView.swift            UIViewRepresentable + Coordinator（导航策略、外链 SFSafariViewController、离线状态）
    ShellConfig.swift             从 Info.plist 读 RelayPublicURL / RelayDebugURL（Release 只认 https）
    URLPolicy.swift               纯逻辑导航白名单（有单测）
    ShellBridge.swift             window.webkit.messageHandlers.rd（wake / haptic / token.* / device.info / pair.scan）
    KeychainStore.swift           Keychain 读写 controller token
    Info.plist                    Release：只有 https 中继，无 ATS 放行；ITSAppUsesNonExemptEncryption=false
    Info-Debug.plist              Debug：额外 RelayDebugURL + NSAllowsLocalNetworking=true（仅局域网明文）
    Assets.xcassets/              AppIcon（1024，由 clients/web/icons/icon-512.png 放大）+ AccentColor
  RDControllerTests/URLPolicyTests.swift   URLPolicy 单测（7 个用例）
```

## 首次构建（需要 macOS + Xcode 15+）

方式 A：XcodeGen（推荐，工程文件可完全由 `project.yml` 重建）

```bash
brew install xcodegen
cd clients/ios
xcodegen generate            # 生成 RDController.xcodeproj
open RDController.xcodeproj
# 选 RDController scheme → 设置 DEVELOPMENT_TEAM 与唯一 Bundle ID → 真机/模拟器运行
# 单测：⌘U（RDControllerTests）
```

方式 B：不用 XcodeGen —— Xcode → File → New → Project → App（Interface: SwiftUI，Language: Swift，Deployment: iOS 16.0）→ 删除模板生成的 `*App.swift` / `ContentView.swift`，把 `RDController/` 下的 `.swift`、`Assets.xcassets` 拖进工程，并在 Build Settings 里设置：

- `INFOPLIST_FILE = RDController/Info.plist`（Debug 配置设 `RDController/Info-Debug.plist`），`GENERATE_INFOPLIST_FILE = NO`
- `PRODUCT_BUNDLE_IDENTIFIER = <你的反向域名>.rdcontroller`
- `TARGETED_DEVICE_FAMILY = 1,2`，`IPHONEOS_DEPLOYMENT_TARGET = 16.0`
- `INFOPLIST_KEY_...` 不需要 —— Info.plist 里已写好 `RelayPublicURL`

**首次构建清单（未验证项，按顺序）**

1. 改 `Info.plist`（和 Debug 的 `Info-Debug.plist`）里的 `RelayPublicURL` 为中继的 **https** 地址（例如 `https://rd.example.com/`）；中继静态目录指向 `clients/web`（`RELAY_STATIC_DIR`，默认解析同仓库 `clients/web`，见 `relay/src/config.rs`）。
2. 设为真机运行所需的 `DEVELOPMENT_TEAM` / 签名。
3. Xcode 是否接受 `Assets.xcassets/AppIcon.appiconset`（`universal` + `platform: ios` 的 1024 单图写法是 Xcode 14+ 的新格式）。
4. 编译 `ShellBridge.bootstrapScript` 中 `String(arrayLiteral.dropFirst().dropLast())`、`URLPolicy.decideResponse` 等；若有 Swift 版本差异按编译器提示修（不影响设计）。
5. 模拟器运行（`http://` 局域网调试用 Debug 配置，地址写在 `Info-Debug.plist` 的 `RelayDebugURL`；**真机走 `RelayPublicURL` 的 https** —— 非安全上下文下 `crypto.subtle`/Service Worker 不可用）。
6. 按 [docs/spikes/ios.md](../../docs/spikes/ios.md) §10.3 真机验收清单逐项打勾（安全区、软键盘、后台断线、全屏、WKWebView 内 WS 二进制帧等）。

## 配置项（Info.plist）

| 键 | 配置 | 说明 |
|---|---|---|
| `RelayPublicURL` | 全部 | 中继地址，**必须 `https://`**。`http://` 只在 Debug 且私有地址时接受（`ShellConfig.sanitizedURL`） |
| `RelayDebugURL` | 仅 Debug | 局域网调试地址，如 `http://192.168.1.10:27183/`（只允许私网/`.local`/loopback） |
| `NSAppTransportSecurity` → `NSAllowsLocalNetworking` | 仅 Debug | **不是** `NSAllowsArbitraryLoads`；只放开局域网明文。Release 的 `Info.plist` 没有 ATS 键，公网/自签明文一律被 ATS 拒绝 |
| `ITSAppUsesNonExemptEncryption` | 全部 | `false`（只用系统 TLS，无自研加密） |

## ATS / HTTPS 说明

- **Release**：`https/wss` + 公共 CA 证书 + TLS ≥ 1.2；不设置 `NSExceptionDomains`，不为自签证书开口子。中继侧在反向代理（Caddy/Nginx）终止 TLS，带 HSTS、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、CSP 与 `frame-ancestors 'none'`。
- **Debug**：`NSAllowsLocalNetworking=true` 允许访问 `http://<局域网 IP>:<port>`（先决条件：中继监听在同一局域网；开发机上用 `http://127.0.0.1` 时，模拟器可直接访问，真机用局域网 IP）。
- 自签证书 / 内网 IP 证书在 iOS 需要手动装描述文件并信任，**不进入 MVP 验收**。
- App 内 WebView 与 `URLSession` 同受 ATS 约束；页面里的 `ws://`/`wss://` 走 WebSocket 连接，同样受 TLS 约束（`wss` 对应 `https`）。

## 原生桥（`window.webkit.messageHandlers.rd`）

PWA 侧（`clients/web/app.js` 的 `hasNativeBridge()` / `postNative()`）检测到 `window.webkit.messageHandlers.rd` 即启用：

| PWA 发送 | 原生动作 | 回执（`window.__rdShellReply(msg)` → `rd-shell-reply` 事件） |
|---|---|---|
| `{op:'ready', platform, version}` | 无（记录） | — |
| `{op:'wake', value:true\|false}` | `UIApplication.shared.isIdleTimerDisabled = value` | — |
| `{op:'haptic', style:'light'\|'medium'\|'heavy'}` | `UIImpactFeedbackGenerator` | — |
| `{op:'token.set', value}` | 写 Keychain；`value:''` 删除 | `{op:'token.set', ok:true}` |
| `{op:'token.get'}` | 读 Keychain | `{op:'token.get', value:string\|null}` |
| `{op:'device.info'}` | `UIDevice.current` | `{op:'device.info', name, model, systemVersion}` |
| `{op:'pair.scan'}` | **未实现**（可选、后置） | `{op:'pair.scan', ok:false, error:'not_implemented'}` |

引导脚本（`WKUserScript` atDocumentStart，仅主帧）：

1. 设 `window.__rdShell = 'ios'`；
2. 若 Keychain 里有 token 且 `localStorage['rd.controller.token']` 为空，则回填（app.js 启动即读到，无需改流程）；
3. 安装 `window.__rdShellReply(msg)`（派发 `rd-shell-reply` CustomEvent）。

配对成功 / 清除身份时 `app.js` 会 `postNative({op:'token.set', value})` 镜像到 Keychain。**无桥环境（Safari、桌面）完全不发这些消息，行为不变。**

> 为什么 token 走 Keychain：iOS ITP 会在 7 天不活跃后清除脚本可写存储，`localStorage` 里的 token 会丢；Keychain 不会。

## 导航策略（`URLPolicy` + `Coordinator`）

| 目标 | 行为 |
|---|---|
| `https://<RelayPublicURL 的 host>` 同源导航 | 留在 WebView |
| 其它 `https://` host | `SFSafariViewController` |
| `http://`（仅 Debug 且 host 与 relay 相同） | 留在 WebView（经 `decideResponse` 二次确认） |
| `http://` 其它 | 取消 |
| `target="_blank"` / `window.open` | 取消新建，外部打开 |
| `about:` / `blob:` | 放行（blob 用于 SW 生成的 URL） |
| `mailto:` / `tel:` / `sms:` / `facetime:` | `UIApplication.open` |
| `file:` / `data:` / 未知 scheme | 取消 |
| 长按链接预览 | 禁用（`contextMenuConfigurationForElement` 返回 nil + 页面 `-webkit-touch-callout:none`） |

WebView 配置：`allowsContentJavaScript=true`、`mediaTypesRequiringUserActionForPlayback=[]`、`allowsBackForwardNavigationGestures=false`、`scrollView.isScrollEnabled=false` + `bounces=false`、`contentInsetAdjustmentBehavior=.never`（安全区交给 CSS `env()`）、`isOpaque=false` + 背景 `#0b1220`（启动不白闪）、Debug 且 iOS 16.4+ 时 `isInspectable=true`。

## 状态与恢复

- `ShellLoadState`：`idle → loading → loaded` / `offline(message)`；`didFailProvisionalNavigation` / `didFail`（忽略 `NSURLErrorCancelled` 与 `WKError.frameLoadInterruptedByPolicyChange`）与 `webViewWebContentProcessDidTerminate` 进入 `offline`，覆盖层显示「无法连接中继 · 重试」，重试调用 `webView.load`。
- 切后台/锁屏：WebView 内 WebSocket 可能被挂起；PWA 已有 `visibilitychange`/`pagehide` 处理 + 退避重连（见 docs/spikes/ios.md §7）。壳不做额外后台任务（MVP）。
- 壳内不实现 `WKUIDelegate` 的 alert/confirm（页面不使用 `alert/confirm/prompt`）；若后续要用，先补 delegate。

## App Store 注意

- Guideline 4.2（Minimum Functionality）：纯网页壳可能被拒。MVP 走 TestFlight / Ad Hoc；若要上架，补原生价值点（Keychain、触觉、扫码配对、推送通知）或改原生 SwiftUI 控制器（见 docs/spikes/ios.md §9）。
- 若实现 `pair.scan`（相机扫码），需在 Info.plist 加 `NSCameraUsageDescription`；当前 **未实现、未加**。
- 未声明任何出口合规加密：`ITSAppUsesNonExemptEncryption=false`（只用系统 TLS）。

## 复跑 / 静态检查（在 Windows 上也能跑）

```powershell
# 1) PWA 单测 + 静态守卫（含 icon、manifest、SW 清单）
cd clients/web; npm test

# 2) PWA 端到端（真实中继 + 无头 Chrome，22 项）
node clients/web/scripts/smoke-browser.mjs

# 3) 壳的静态检查（plist/JSON 合法性、桥 op 与 app.js 对齐、文件清单）——本仓库脚本
node clients/ios/scripts/check-static.mjs
```

`scripts/check-static.mjs` 只做**静态**校验（不是编译）：XML/JSON 可解析、Release plist 无 ATS 放行、Debug plist 仅有 `NSAllowsLocalNetworking`、`RelayPublicURL` 是 https、`project.yml` 列出的文件都存在、PWA 侧 `postNative` 的 op 都在 `ShellBridge` 中有分支。
