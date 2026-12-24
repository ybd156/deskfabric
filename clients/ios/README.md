# RD 控制端 iOS 原生客户端（`clients/ios/`）

SwiftUI 原生控制端（仅控制端；iOS 不能作为被控端）。配对、WebSocket、帧解码、输入映射、会话状态机全部在 Swift 内实现，不再使用 `WKWebView` 壳。

> **验证状态**：本机为 Windows（无 Xcode），本地只跑 `scripts/check-static.mjs` 静态检查；编译、单测与模拟器构建由 GitHub Actions `native-build.yml` 的 `ios` job 在 macOS 上执行（`xcodegen generate` → `xcodebuild build` → `xcodebuild test` → 未签名 Release 构建）。未在真机上做运行验收。

## 目录

```
clients/ios/
  project.yml                       XcodeGen 工程描述（→ RDController.xcodeproj）
  RDController/
    RDControllerApp.swift           @main SwiftUI App
    RootView.swift                  根视图：未登录显示账号界面；已登录显示中继地址 / 配对码配对 / 已配对主机列表（Form）
    AccountView.swift               中继账号登录 / 注册界面（登录/注册分段、用户名、密码、邀请码、错误提示）
    Account.swift                   账号模型与纯逻辑：AccountSession/AccountProfile 解码、用户名/密码/token 校验
    SessionView.swift               原生会话界面：远端 JPEG 帧 + 手势(tap/drag/swipeScroll) + 按键/文字/画质
    ControllerAppModel.swift        视图模型：账号会话与凭据(Keychain)、登录/注册/退出、主机列表、ControllerClient 回调、输入转发
    ControllerClient.swift          控制端状态机 + WebSocket(URLSessionWebSocketTask) + 心跳/重连/限流
    ControllerRestClient.swift      REST：register / login / me / logout / claim / listPairings / unpair + RelayEndpoint(URL 规范化、/ws 推导)
    Wire.swift                      线协议：Envelope、MessageType、StreamSpec/StreamState、Capabilities、消息构造
    InputAction.swift               input.action 构造与校验、ControllerInput 能力门控、ControllerInputLimiter
    FrameCodec.swift                24 字节大端帧头 + JPEG 校验（golden frame 单测）
    ShellConfig.swift               从 Info.plist 读 RelayPublicURL / RelayDebugURL（Release 只认 https）
    URLPolicy.swift                 导航白名单纯逻辑（有单测；也用于 RelayEndpoint 的明文放行判定）
    KeychainStore.swift             Keychain 读写：控制器凭据（rd.controller.credentials）+ 账号会话（rd.account.token / rd.account.username）
    Info.plist                      Release：只有 https 中继，无 ATS 放行；ITSAppUsesNonExemptEncryption=false
    Info-Debug.plist                Debug：额外 RelayDebugURL + NSAllowsLocalNetworking=true（仅局域网明文）
    Assets.xcassets/                AppIcon（1024）+ AccentColor
  RDControllerTests/
    URLPolicyTests.swift            URLPolicy 单测（7 个用例）
    ControllerLogicTests.swift      协议/帧/输入/限流/端点单测（10 个用例）
    AccountTests.swift              账号解码/校验/鉴权拒绝判定/Keychain 键名单测（不联网）
  scripts/check-static.mjs          静态检查（plist/ATS/资源/Swift 清单/无 WebKit 残留/测试清单/README）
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

**使用步骤**

1. 首次打开先登录 / 注册中继账号（登录/注册分段、用户名、密码，注册时可填邀请码）。账号会话 token（`rdu_...`）与用户名存入 Keychain；启动时用 `GET /api/v1/auth/me` 校验，被 401 拒绝则清除并回到账号界面。
2. 在被控端（Windows PC / Android 手机 / Android TV）的 RD Agent 里生成 6 位配对码。
3. 在 iOS 端填写中继地址（Release 只接受 `https://`，Debug 可填局域网 `http://`）、输入配对码与控制器名称，点「配对」。`POST /api/v1/pairing/claim` 会带 `Authorization: Bearer <账号 token>`；若返回 401 `AUTH_REQUIRED` / `AUTH_FAILED`，清除账号会话并回到账号界面。账号 token 只发给 `auth/*` 与 `pairing/claim`，不会发给 WebSocket `hello` 或控制器 token 接口。
4. 在「已配对主机」列表里点「连接」，进入会话界面：单击=点击，竖向滑动=滚轮，其余拖动=拖拽，底部按键区发送 Back/Home/Enter/Dpad 等按键，输入框发送文字，右上角菜单切换画质（流畅/均衡/高清）。
5. 「结束」断开并返回列表；左滑主机行可「解除」配对；「忘记配对」删除本机 Keychain 控制器凭据；「退出登录」调用 `POST /api/v1/auth/logout` 并清除账号会话与控制器凭据，回到账号界面。

## 配置项（Info.plist）

| 键 | 配置 | 说明 |
|---|---|---|
| `RelayPublicURL` | 全部 | 中继地址，**必须 `https://`**。`http://` 只在 Debug 且私有地址时接受（`ShellConfig.sanitizedURL` / `RelayEndpoint.normalize`） |
| `RelayDebugURL` | 仅 Debug | 局域网调试地址，如 `http://192.168.1.10:27183/`（只允许私网/`.local`/loopback） |
| `NSAppTransportSecurity` → `NSAllowsLocalNetworking` | 仅 Debug | **不是** `NSAllowsArbitraryLoads`；只放开局域网明文。Release 的 `Info.plist` 没有 ATS 键，公网/自签明文一律被 ATS 拒绝 |
| `ITSAppUsesNonExemptEncryption` | 全部 | `false`（只用系统 TLS，无自研加密） |

## 协议要点（与 Kotlin / Rust 端一致）

- WebSocket 端点 `<relay>/ws`（`https`→`wss`，默认端口省略）；`hello`（`role: "controller"`、`proto: 1`、`controller_id`、`token`）→ `hello.ok`；5s hello 超时。
- 中继账号（`/api/v1/auth/*`，JSON）：`register {username,password,signup_code?}` / `login {username,password}` → `{user_id,username,user_token,expires_at,proto}`；`me`（Bearer `rdu_...`）→ `{user_id,username,proto}`；`logout`（Bearer）→ `{ok:true}`。错误体 `{"error":{"code","message","retryable"}}`，客户端直接展示 `message`。
- `session.request {host_device_id, stream:{preset}}` → `session.opened`（携带 `capabilities`、`stream`）或 `error`；`session.closed` 回到 `READY`。
- 二进制帧：24 字节大端头（`magic "RD"`、version 1、flags bit0=keyframe、seq u32、capture_ts_ms u64、width u16、height u16、jpeg_bytes u32）+ JPEG；最大 524288 字节，首尾 `FFD8`/`FFD9`。
- 输入：`pointer.click` / `pointer.drag` / `pointer.scroll` / `key` / `text`，按 `capabilities.input` 门控，60/s burst 120 限流。
- 心跳：`ping{echo}` / `pong`，间隔 ≥1000ms（取 `hello.ok.limits.heartbeat_interval_ms`），超时 `heartbeat_timeout_ms` 断线；断线按 500ms·2^n（上限 10s）退避重连；`4001/4002/4005/4006/4011` 为致命关闭码。
- 流控（协议 v1.5）：`stream.configure {preset|fps|long_edge|quality|max_bitrate_kbps}`，控制器每次发送完整 spec；preset 与计算值一致才保留 preset 名，否则 `custom`；预设 low 640/30/50/4000、balanced 960/60/60/12000、high 1280/60/70/25000；fps 1..240、long_edge 320..1920、quality 40..85、max_bitrate_kbps 0..200000（0=不限）；`stream.state` 带 `max_bitrate_kbps` 与 `actual_kbps`。

## ATS / HTTPS 说明

- **Release**：`https/wss` + 公共 CA 证书 + TLS ≥ 1.2；不设置 `NSExceptionDomains`，不为自签证书开口子。中继侧在反向代理（Caddy/Nginx）终止 TLS。
- **Debug**：`NSAllowsLocalNetworking=true` 允许访问 `http://<局域网 IP>:<port>`。
- `URLSessionWebSocketTask` 与 REST 同受 ATS 约束。

## 已知限制

- 未在真机/模拟器上运行验收（Windows 本机无 Xcode）；CI 只验证编译与单测。
- 帧在 `onFrame` 主线程 `UIImage(data:)` 解码，15fps 下 CPU 占用偏高；后续可换 VideoToolbox 或后台解码。
- 按键仅 `press`（无长按连发），无物理键盘映射与鼠标右键/中键。
- 无推送通知、无相机扫码配对；App Store 上架仍需补原生价值点与审核材料。

## 静态检查（在 Windows 上也能跑）

```powershell
node clients/ios/scripts/check-static.mjs
```

`scripts/check-static.mjs` 只做**静态**校验（不是编译）：XML/JSON 可解析、Release plist 无 ATS 放行、Debug plist 仅有 `NSAllowsLocalNetworking`、`RelayPublicURL` 是 https、`project.yml` 列出的文件都存在、Swift 源清单齐全、无 WebKit 残留、测试文件包含关键用例、README 文件树与实际一致。
