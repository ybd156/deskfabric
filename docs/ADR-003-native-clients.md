# ADR-003：四端原生客户端与双角色控制

> 状态：**Accepted**（2026-12-23）。补充 [ADR-001](ADR-001-stack.md) 与 [ARCHITECTURE.md](ARCHITECTURE.md)；
> 取代其中「iOS 仅 WKWebView 壳」「TV 端仅作为 host」「只有 PC/Android 原生 host + PWA 控制端」的 MVP 限制。
> 协议仍为 `proto=1`（见 [PROTOCOL.md](PROTOCOL.md) v1.3 的 controller `android_tv` 枚举扩展）。

## 背景

用户要求：Windows、Android 手机、Android TV、iOS 四端都有**原生 UI 客户端**，并且四端能够互相控制（控制端/被控端），
不再以浏览器 PWA 或 WKWebView 壳作为原生客户端。此前 MVP 已交付：

- Rust relay（`relay/`）与 `rd-protocol` 协议库；
- Windows PC Agent（`agents/pc/`，host-only）；
- Android core + phone/TV（`agents/android/`，host-only）；
- PWA 控制端（`clients/web/`）与 iOS WKWebView 壳（`clients/ios/`）。

## 决策

1. **每端一个原生客户端，控制端与被控端共享同一应用壳/工程**：
   | 平台 | 角色 | 技术 | 产物 |
   |---|---|---|---|
   | Windows 10/11 | host + controller | Rust `eframe`/`egui` | `rd-pc-client.exe`（控制 + 本机被控 UI）+ `rd-pc-agent.exe`（被控进程） |
   | Android 手机 | host + controller | Kotlin + Android View/XML | `phone-debug.apk` / release APK |
   | Android TV / Google TV | host + controller | Kotlin + Android View/XML（D-pad 可导航） | `tv-debug.apk` / release APK |
   | iOS 16+ | **仅 controller** | SwiftUI/UIKit + `URLSessionWebSocketTask` | 模拟器 `.app`；未签名真机 `.app`（需自备签名） |
   | Web（可选） | controller | PWA（保留） | 由 relay 静态托管，浏览器可直接使用 |

2. **控制矩阵**：除「自己控制自己」外，任一控制端可控制任一 host：
   - controller：Windows 原生、Android 手机原生、Android TV 原生、iOS 原生（以及 Web PWA）；
   - host：Windows、Android 手机、Android TV。
   - 即：Windows ⇄ Android 手机；Windows ⇄ Android TV；Android 手机 ⇄ Android TV；iOS → 以上三者。

3. **iOS 硬边界**：普通 App Store 应用无法被其他设备远程控制（无系统级采集/注入权限、后台与沙盒限制），
   因此 **iOS 只做控制端，不做 host**；在 UI 中不显示「本机被控」入口。越狱设备也不在 MVP 范围。

4. **协议复用**：原生控制端全部走既有 relay：
   - REST：`POST /api/v1/pairing/claim`、`GET /api/v1/controller/pairings`、`DELETE /api/v1/controller/pairings/{device_id}`；
   - WS：`/ws` → `hello(role=controller)` → `session.request` → `session.opened` → 二进制 JPEG 帧 + `input`/`stream.configure`/`session.close`。
   - controller `client.platform` 允许值：`web` | `ios` | `windows` | `android` | `android_tv`（v1.3 新增最后一项）。
   - 控制端 UI 按 `session.opened`/`session.accept` 的 `capabilities` 禁用不支持的输入，不假设 host 一定支持鼠标/键盘。

5. **原生 UI 结构（统一心智模型）**：
   - 配对：relay 地址 + 6 位配对码 + 本机名称 → claim → 安全存储 `controller_id` / `controller_token`；
   - 设备列表：已配对 host、在线状态、刷新、解除配对；
   - 远程会话：连接、画面（aspect-fit JPEG）、状态/FPS、指针/触摸/滚动/键盘/D-pad、预设切换、断开；
   - 本机被控（仅 Windows/Android 手机/Android TV）：生成配对码、已配对控制端、host 服务/采集状态、root/非 root 选择（Android）。

6. **Windows 客户端形态**：`rd-pc-client.exe` 为原生 GUI；「本机被控」页负责启动/停止同目录的 `rd-pc-agent.exe` 并展示状态/配对码，
   不把采集/注入线程塞进 GUI 进程。两者均随 Windows CI artifact 发布。

7. **构建与发布**：新增 `.github/workflows/native-build.yml`：
   - Android：JDK 17 + Android SDK 35，跑 core/phone/tv 单元测试，构建 phone/tv debug APK；
   - iOS：macOS + XcodeGen + `xcodebuild` 模拟器构建/测试 + 未签名 `iphoneos` Release `.app` 打包 ZIP；
   - Windows：Rust 测试 + release 构建，上传 `rd-pc-agent.exe`、`rd-pc-client.exe`、`relay.exe`。
   - 所有 artifact 均为未签名/未公证开发产物；上架/分发需另配签名与隐私声明。

8. **安全**：沿用 [SECURITY.md](SECURITY.md)——token 存 OS 安全存储（iOS Keychain、Android EncryptedSharedPreferences/Keystore、Windows 用户目录受限文件），
   非回环必须 `https://`/`wss://`，配对码一次性 + TTL 300 s，root 后端仍只跑白名单命令，relay 仍见明文帧（MVP 无 E2E 加密）。

## 后果

- 正面：四端统一原生体验；TV 可用遥控器直接控制 PC/手机；不依赖浏览器/WebView；协议与 relay 几乎不变。
- 成本：四套 UI 需跟协议演进同步；iOS 无法本地在 Windows 编译验证，只能依赖 GitHub macOS runner；
  未签名 Windows/Android 产物会触发 SmartScreen/「未知来源」提示；CI 增加 macOS 分钟消耗。
- 未做：WebRTC/P2P 直连、iOS host、端到端加密、文件/剪贴板/音频仍为 post-MVP（见 [ROADMAP.md](ROADMAP.md)）。
