# ARCHITECTURE.md — 跨平台远程桌面 MVP 架构基线（冻结）

> 状态：**FROZEN v1**（2026-12-23，任务 t1，架构师 architect）。
> 协议字段与状态机见 [PROTOCOL.md](PROTOCOL.md)；威胁模型见 [SECURITY.md](SECURITY.md)；技术栈决策见 [ADR-001-stack.md](ADR-001-stack.md)。
> 所有实现成员以本文 + PROTOCOL.md 为契约；发现冲突写进 `docs/spikes/*.md` 并立即通知 lead 与 architect。

---

## 1. 范围与硬约束

### 1.1 硬约束（不可协商）

| # | 约束 | 影响 |
|---|---|---|
| H1 | **iOS 仅作控制端**。第三方 App 无法被远程控制（iOS 沙箱不允许注入输入/采集其它 App） | 不提供 iOS host；iOS 端只实现 controller（PWA 在 Safari/WKWebView 内运行） |
| H2 | **TV host 范围 = Android TV / Google TV** | Tizen（三星）、webOS（LG）等非 Android TV 平台**不纳入**，不得承诺 |
| H3 | **PC host 范围 = Windows 10 / Windows 11** | 不支持 macOS/Linux（post-MVP） |
| H4 | **MVP 走中继（relay）**，不支持公网 P2P 直连；**公网接入默认 Cloudflare Tunnel（cloudflared，反向隧道，不是 P2P）**，自托管 TLS 反代为同级备选 | 双端 CGNAT 下纯 P2P 不可行，已在前序评估否决；Tunnel 只解决 relay 可达性，relay 仍是唯一数据面；WebRTC/P2P 列入 ROADMAP M5 / ADR-003；见 [ADR-002](ADR-002-public-access-cloudflare-tunnel.md)、[DEPLOY.md](DEPLOY.md) |
| H5 | **Android 手机与 Android TV host 支持 root / 非 root 双后端**，可 `auto/root/nonroot` 切换；root 只执行白名单命令；root 失败回退非 root；非 root = `MediaProjection` + `AccessibilityService` | 见 §5 |
| H6 | 公网/跨网部署必须 WSS（TLS）；本地回环开发可用 `ws://`；iOS WKWebView 非 localhost 的 `ws://` 会被 ATS 拦截（见 ADR-001 §4） | 见 SECURITY §4 |

### 1.2 控制矩阵（MVP 验收范围）

| controller ↓ / host → | Windows PC | Android 手机 | Android TV / Google TV |
|---|---|---|---|
| **iOS（PWA / WKWebView 壳）** | ✅ 控制 | ✅ 控制 | ✅ 控制 |
| **PC（浏览器 PWA / 未来桌面端）** | —（不自控） | ✅ 控制（PC→手机，用 PWA 或未来控制器） | ✅ 控制（PC→TV） |
| **Android 手机（PWA in WebView/浏览器）** | ✅ 控制（手机→PC，互控） | —（不自控） | ✅ 控制（手机→TV） |
| **Android TV** | ❌ 不作 controller（非目标） | ❌ | — |

> 说明：PWA 控制端天然可在 PC 浏览器、Android 浏览器/WebView、iOS Safari/WKWebView 中运行，因此「PC/Android 手机控制 TV」「手机与 PC 互控」通过同一个 PWA 协议栈成立；`clients/web` 是唯一 controller 实现（`clients/ios` 只是 WKWebView 壳）。

### 1.3 MVP 非目标（明确不做）

音频传输、文件传输、剪贴板同步、iOS 作为 host、公网 P2P/WebRTC 直连（post-MVP，ROADMAP M5）、多显示器采集、多 controller 同时控制同一 host、会话恢复/断点续传、录制回放、账号体系/多租户、端到端加密（relay 可见明文帧，见 SECURITY §11）、TV 平台（Tizen/webOS）host、Android TV 作为 controller、macOS/Linux host、游戏手柄。

> 「公网接入」不是非目标：MVP 通过 **Cloudflare Tunnel** 把 relay（`127.0.0.1:27183`）以 `https://<host>` 暴露到公网（ADR-002）；这是反向隧道/托管 Ingress，与 P2P 无关。

---

## 2. 角色与拓扑

### 2.1 角色

| 角色 | 组件 | 职责 |
|---|---|---|
| **relay** | `relay/`（Rust axum，见 ADR） | 设备注册、6 位配对码、配对关系、host/controller token 鉴权、WS 会话授权、输入消息转发、JPEG 帧转发（drop-oldest）、心跳/清理、限流、审计日志、托管 PWA 静态资源 |
| **controller** | `clients/web/`（PWA）+ `clients/ios/`（WKWebView 壳） | 配对、设备列表、发起会话、显示 JPEG 帧、触摸/鼠标/键盘/方向键映射、`mode.*`/`stream.*` 控制、重连、统计 |
| **host** | `agents/pc/`、`agents/android/phone/`、`agents/android/tv/`（共享 `agents/android/core/`） | 注册、生成配对码、接受/拒绝会话、采集屏幕并编码 JPEG、执行白名单输入动作、维护后端模式、上报 `mode.state`/`stream.state` |
| **共享协议库** | `crates/rd-protocol/`（Rust，relay 与 PC Agent 共用） | 消息类型常量、JSON 信封校验、帧头编解码、白名单/范围校验、错误码、测试向量 |

### 2.2 拓扑

```
        ┌───────────────────────────── relay (Rust, :27183) ─────────────────────────────┐
        │  HTTPS: / (PWA 静态)  /healthz  /api/v1/{devices/register, pairing/*, ...}     │
        │  WSS  : /ws   ← host 连接池（device_id→conn） / controller 连接池（controller_id→conn） │
        │  SQLite: devices · pair_codes · controllers · pairings · audit_log            │
        └───────▲──────────────────────▲───────────────────────────▲────────────────────┘
                │ WSS (JSON+二进制帧)   │ WSS                       │ WSS
      ┌─────────┴────────┐     ┌───────┴────────┐          ┌───────┴─────────┐
      │ controller       │     │ host           │          │ host            │
      │ PWA (Safari/PC/  │────▶│ Windows PC     │  ...     │ Android 手机     │
      │ Android 浏览器)   │     │ agents/pc      │          │ agents/android/ │
      │ iOS WKWebView 壳  │     │                │          │ phone           │
      └──────────────────┘     └────────────────┘          ├─────────────────┤
                                                           │ Android TV host │
                                                           │ agents/android/tv│
                                                           └─────────────────┘
```

- **数据平面**：二进制 JPEG 帧 host → relay → controller；输入 JSON controller → relay → host。中继不解析 JPEG 载荷（仅校验 24 字节帧头）。
- **控制平面**：REST（注册/配对/配对管理）+ WS 会话消息。
- relay 单进程、单 SQLite 文件（WAL）；MVP 不做集群（多实例需共享存储，见 ROADMAP）。

---

## 3. 模块边界

| 目录 | 语言（ADR） | 负责 task | 必须做 | 明确不做 |
|---|---|---|---|---|
| `relay/` | Rust（axum + tokio + SQLite）；不使用 Python | t6 relay-dev | PROTOCOL §2–§12 的服务端全部：注册、配对、鉴权、会话状态机、转发、帧校验、drop-oldest、心跳、限流、审计、静态托管 | 不解析 JPEG 内容；不做转码；不持久化帧 |
| `crates/rd-protocol/` | Rust 库（无 async） | t6（relay-dev，pc-dev 消费） | 消息常量、信封/动作校验、帧头编解码、错误码；单元测试向量 | 不做网络 IO、不做平台 API |
| `clients/web/` | 零构建 vanilla JS/CSS（ES modules）+ PWA（manifest + service worker 仅缓存静态壳） | t7 ios-dev | 配对/设备列表/会话/帧渲染/输入映射/模式与流控制/重连/统计；`node --test clients/web/tests` 纯函数测试 | 不直接连 host；不保存帧到持久存储；不实现 host 功能 |
| `clients/ios/` | SwiftUI + WKWebView 壳（Xcode 工程，本机无 macOS 不编译，标注） | t7 ios-dev | 全屏 WKWebView 加载 PWA（relay URL 可配置）、安全区、禁止休眠、软键盘、TB 级 ATS 配置说明 | 不重写业务逻辑（全部复用 PWA） |
| `agents/pc/` | Rust（windows/xcap/SendInput 等）；不使用 Python | t8 pc-dev | 注册/配对码/WS 客户端/会话/采集（主显示器→JPEG）/SendInput 输入/模式固定 `nonroot`（PC 无 root，`backend.active="native"` 映射见 §5.5）/日志 | 不控制锁屏/UAC 安全桌面；不支持多显示器 |
| `agents/android/core/` | Kotlin 库（OkHttp WebSocket） | t9 android-dev | 协议客户端、JSON/帧编解码（与 Rust/JS 同向量）、token 持久化（EncryptedSharedPreferences）、配对流程、`RootBackend`、`NonRootBackend`、`BackendManager`（状态机 §5）、错误模型 | 不含 UI；不执行任意 shell |
| `agents/android/phone/` | Kotlin Android App | t10 android-dev | 首启引导（配对码显示、MediaProjection 授权、无障碍开启引导、root 检测）、前台服务、模式切换 UI、作为 host 的完整链路 | 不作为 controller 的独立 App（用 PWA） |
| `agents/android/tv/` | Kotlin Android TV App（Leanback） | t11 tv-dev | Leanback 入口、大屏配对码、DPAD 焦点导航、TV 采集/注入后端（§5.4）、adb 安装说明 | 不作为 controller |
| `tests/e2e/` | Node 测试脚本 + 假 controller/host | t12 qa | 回环 E2E、协议负向用例、安全验收、`docs/TEST_REPORT.md` | 不改产品代码（缺陷回报 lead） |
| `docs/` | Markdown | t1（基线）+ 各 spike | 本基线 4 篇 + `docs/spikes/*.md` + `docs/TEST_REPORT.md` + `docs/DEPLOY.md` + `docs/ROADMAP.md` + `docs/GITHUB.md`（t13） | — |
| `.github/workflows/ci.yml` | GitHub Actions | t13 architect | 按实际工具链跑 Rust/Node 测试与静态检查 | 不提交密钥 |

**依赖方向（禁止反向）**：
`clients/*` → 协议（按 PROTOCOL.md 实现）；`agents/pc` → `crates/rd-protocol`；`relay` → `crates/rd-protocol`；`agents/android/*` → `agents/android/core`；`tests/e2e` → 只通过 HTTP/WS 黑盒访问 relay 与进程；任何模块不得 import 另一个模块的内部实现；协议常量只从 PROTOCOL.md 同步。

---

## 4. 关键流程时序

### 4.1 首次配对

```mermaid
sequenceDiagram
  participant H as host (PC/手机/TV)
  participant R as relay
  participant C as controller (PWA/iOS)
  H->>R: POST /api/v1/devices/register {name, platform}
  R-->>H: device_id + device_token
  H->>R: WSS /ws → hello(role=host) → hello.ok
  H->>R: POST /api/v1/pairing/codes (Bearer host token)
  R-->>H: {code:"042917", ttl_s:300}
  Note over H: 屏幕显示 6 位码（TV 大屏 / PC 窗口 / 手机界面）
  C->>R: POST /api/v1/pairing/claim {code, controller:{name,platform}}
  R-->>C: controller_id + controller_token + host 信息
  C->>R: WSS /ws → hello(role=controller, controller_id, token) → hello.ok
  C->>R: GET /api/v1/controller/pairings → hosts[online=true]
```

### 4.2 建立会话与串流

```mermaid
sequenceDiagram
  participant C as controller
  participant R as relay
  participant H as host
  C->>R: session.request {host_device_id}
  R->>H: session.invite {session_id, controller}
  H-->>R: session.accept {capabilities, stream}
  R-->>C: session.opened {host, capabilities, stream, limits}
  R-->>H: session.opened
  loop 直到 fps 上限
    H->>R: 二进制帧 (24B 头 + JPEG)
    R->>C: 二进制帧 (校验通过, 队列满 drop-oldest)
  end
  C->>R: input {action}
  R->>H: input（校验后转发）
  H-->>R: error{code, ref}（仅失败时）
  R-->>C: error
  C->>R: mode.set / mode.get / stream.configure
  R->>H: 转发
  H-->>R: mode.state / stream.state
  R-->>C: 转发
  C->>R: session.close
  R-->>C: session.closed
  R-->>H: session.closed
```

---

## 5. Host 后端抽象（root / 非 root / auto）

### 5.1 统一接口（Kotlin 核心；PC 为单一 native 实现，语义对齐）

```kotlin
enum class Mode { AUTO, ROOT, NONROOT }          // 请求意图（线上 requested）
enum class BackendKind { ROOT, NONROOT, NONE }   // 实际生效（线上 active）

interface CaptureBackend {
  fun start(config: StreamConfig): Result<Unit, BackendError>
  fun stop()
  fun captureFrame(): Result<RawFrame, BackendError>   // 原始像素/PNG → 统一编码器输出 JPEG
  fun capabilities(): CaptureCapabilities
}
interface InputBackend {
  fun dispatch(action: InputAction): Result<Unit, ActionError>
  fun capabilities(): InputCapabilities
}
interface HostBackend { val kind: BackendKind; fun probe(): BackendProbe; fun start(): Result<Unit, BackendError>; fun stop(); ... }

class RootBackend(private val su: SuExecutor) : HostBackend        // 仅白名单命令（§5.2）
class NonRootBackend(private val projection: CaptureBackend,
                     private val a11y: AccessibilityBridge) : HostBackend  // §5.3
class BackendManager(private val policy: BackendPolicy)             // 状态机 §5.5
```

- **统一输入动作模型**：`PointerMove/Click/Down/Up/Scroll/Drag`、`Key(code, action, modifiers)`、`Text(text)`，与 PROTOCOL §6 一一对应；`BackendManager.dispatch` 只接受通过协议白名单校验的动作。
- **能力上报**：`BackendManager.capabilities()` 生成 PROTOCOL §5.5 的 `capabilities` 对象，经 `session.accept` / `mode.state` 上报。
- **屏幕采集输出统一为 JPEG**（960/1280 长边，quality 65/72，见 PROTOCOL §9）。root 路径 `screencap -p` 输出 PNG → 设备端解码缩放后编码 JPEG。

### 5.2 RootBackend（仅白名单命令，冻结）

**检测**：执行 `su -c id`（5 s 超时），stdout 含 `uid=0` → `root_available=true`；否则 false（`fallback_reason=root_not_granted` / 设备无 su 二进制为 `root_unsupported`）。

**命令白名单（除此之外一律不得执行；无通用 shell、禁止拼接字符串）**

| 用途 | 可执行文件（经 su） | 参数与校验 |
|---|---|---|
| 探测 | `id` | 无参数 |
| 截图 | `screencap -p`（stdout 读 PNG） | 仅允许 `-p`；禁止 `-d`/文件路径参数 |
| 点击 | `input tap x y` | `x∈[0,w)` `y∈[0,h)` 十进制整数 |
| 滑动/拖拽 | `input swipe x1 y1 x2 y2 ms` | 坐标同上；`ms∈[50,3000]` |
| 滚动 | `input roll dx dy`（API 21+，不支持则用 `swipe` 合成） | `dx,dy∈[-20,20]` 映射为像素增量并钳制 |
| 键 | `input keyevent <NAME>` | `NAME` 仅来自 §6.2 映射表（枚举 → Android KEYCODE 名），不接受任意数字/字符串 |
| 文本 | `input text <arg>` | 仅 ASCII 0x20–0x7E；空格转 `%s`；且编码后 token 必须通过词法校验 `^[A-Za-z0-9_.%-]+$`（即仅字母数字与 `_ . % -` + 空格）；非 ASCII、其余标点、字面 `%s` 一律回 `UNSUPPORTED_ACTION`（建议切非 root 后端） |
| 屏幕尺寸 | `wm size` | 无参数；解析 `Physical size: WxH` |

**实现约束**
- 参数以 **argv 数组**传递（Kotlin `ProcessBuilder("su","-c",...)` 仍需对 `-c` 字符串做**逐参数词法校验**：仅允许 `^[A-Za-z0-9_.%-]+$` 的 token，整数范围显式校验；拒绝任何空白、引号、`;|&$` 等元字符）。
- 禁止的命令（非白名单）：`sh`、`screencap` 到文件、`pm`、`am`（除文本输入不引入）、`settings`、`rm`、`dd`、`cat /data`、任意重定向。
- 每次命令 3 s 超时；连续 **3 次**失败或 `su` 失效 → 通知 `BackendManager` 触发回退（§5.5）。
- 所有命令与结果写入本地审计日志（不含屏幕内容；参数脱敏：`text` 只记长度）。

### 5.3 NonRootBackend（MediaProjection + AccessibilityService，冻结）

**采集**：`MediaProjection`（用户弹窗授权）→ `VirtualDisplay` → `ImageReader` → `Bitmap` → 缩放 + JPEG。
- Android 10+：前台服务类型 `mediaProjection`（`FOREGROUND_SERVICE_MEDIA_PROJECTION`），通知常驻；先 `startForeground` 再 `getMediaProjection`。
- Android 14+：每次采集会话需用户重新授权 + 强制注册 `MediaProjection.Callback`（`onStop` 时上报 `nonroot_permission_missing` 并停止采集）。
- 屏幕旋转/尺寸变化：重配 VirtualDisplay，更新帧头 `width/height`。
- 边界：`FLAG_SECURE` 窗口（银行、DRM 视频、部分设置页）采集为黑屏 → `capabilities.capture.secure_content_black=true`，UI 提示。
- 降级采集通道 `AccessibilityService.takeScreenshot()`（API 30+，需 `canTakeScreenshot`）**不纳入 MVP，也不上报为 `capture.backend`**（无此枚举值）；未授权 MediaProjection 即 `capture.backend="none"` → 无采集后端（`session.reject{reason:"unsupported"}`）。见 §5.4「t5 结论回写」与 §5.5 规则 2（R9）。

**输入**：`AccessibilityService`（用户在系统设置中手动开启）
- `dispatchGesture`：tap / long-press / swipe / drag / double-tap（`pointer.click`/`drag`/`scroll` 映射）；坐标按屏幕像素。
- 文本：对焦点可编辑节点 `ACTION_SET_TEXT`（`AccessibilityNodeInfo.ACTION_SET_TEXT` + `Bundle(ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE)`）；不行再回退节点粘贴（MVP 无剪贴板 → 返回 `ACTION_FAILED`）。
- 全局动作：`GLOBAL_ACTION_BACK`（`Back`/`Escape`）、`GLOBAL_ACTION_HOME`（`Home`）。
- 节点点击：`findFocus(FOCUS_INPUT|FOCUS_ACCESSIBILITY)` → `performAction(ACTION_CLICK)`；可按几何位置查找最近可点击节点（见 §5.4 TV）。
- 边界：`pointer.move`（hover）不支持；右键/中键不支持（`button` 仅 `left`）；安全键盘/密码框拒绝文本注入；游戏/自绘 OpenGL 界面无节点可点（仅触摸手势可用）。

### 5.4 Android TV 非 root D-pad 路径（冻结选择与边界）

> TV 与手机的关键差异：TV 应用以 **D-pad 焦点导航**为主，且多数 TV 设备无触摸屏。
> **2026-12-23 修订（依据 t5 反证，见 `docs/spikes/tv.md` §0.2 / F1–F6）**：Android 12（API 31）起 `AccessibilityService.performGlobalAction` 新增 `GLOBAL_ACTION_DPAD_UP/DOWN/LEFT/RIGHT/CENTER`，非 root 可系统级注入方向键与确认。原文「AccessibilityService 没有注入方向键事件的公开 API」仅对 API 28–30 成立；冻结选择按下述 1a/1b 分版本修订，`key_injection` 仍报 `accessibility_nodes`（不新增协议枚举，`proto` 不变，`network_adb` 保留为预留值）。`network_adb` 经 t5 评估**不纳入 MVP 交付**（仅文档化人工 adb 救急）。

**冻结选择（按优先级）**
1. **必选非 root 基线 = `AccessibilityService`（`key_injection="accessibility_nodes"`）**：
   - **1a. API 31+（Android 12+）首选（系统级注入，不依赖节点）**：`DpadUp/Down/Left/Right` → `performGlobalAction(GLOBAL_ACTION_DPAD_UP/DOWN/LEFT/RIGHT)`；`DpadCenter` 与 `Enter` **同映射** `GLOBAL_ACTION_DPAD_CENTER`（返回 false 时可回退焦点节点 `ACTION_CLICK`）；`Back`/`Escape` → `GLOBAL_ACTION_BACK`；`Home` → `GLOBAL_ACTION_HOME`。`keys` 声明 `["DpadUp","DpadDown","DpadLeft","DpadRight","DpadCenter","Enter","Back","Home"]`。
   - **1b. API 28–30**：无法注入方向键 → 退回节点启发式（`DpadCenter`/`Enter`：焦点节点 `ACTION_CLICK`，无焦点时按屏幕中心命中最近可点击节点；`DpadUp/Down/Left/Right` 启发式 `ACTION_FOCUS`）；**不得虚报**：`keys` 只声明 `["DpadCenter","Enter","Back","Home"]`。
   - `Menu`：无公开注入通道 → 返回 `UNSUPPORTED_ACTION`（`keys` 列表不含 `Menu`）。
   - 文本：焦点节点 `ACTION_SET_TEXT`（`capabilities.input.text="accessibility"`）。
   - 边界：自绘/游戏界面无节点时，API 31+ 仍可用 `GLOBAL_ACTION_DPAD_*`；API 28–30 无解（见下表）。
2. **不纳入 MVP（t5 评估后作废）**：局域网 ADB 注入（`network_adb`，App 内最小 ADB host + RSA 配对，成本与安全面不划算）。仅写入部署文档作为**人工救急通道**（`adb connect <TV_IP>:5555` + `adb shell input keyevent ...`），不进 App 代码；`capabilities.input.key_injection` 不得上报 `network_adb`。
3. **不纳入 MVP**：Android TV Remote Service v2 逆向协议（复杂度/稳定性风险，列 ROADMAP）；root 路径照常通过 `su + input keyevent`（`key_injection="root_input"`，完整 D-pad）。

**边界声明（必须写入 TV README 与控制器 UI）**
| 场景 | 非 root API 31+（`GLOBAL_ACTION_DPAD_*`） | 非 root API 28–30（节点启发式） | root |
|---|---|---|---|
| 标准 Leanback/Android View 应用的方向导航 | ✅ 系统级 D-pad 注入 | ⚠️ 启发式，可能丢焦点/选错节点 | ✅ |
| 自绘界面 / 游戏 / 部分视频 App 播放器控件 | ✅（系统注入，不依赖节点） | ❌ 仅能点击可访问节点 | ✅ |
| 系统设置/厂商桌面 | ✅（个别界面受系统限制） | ⚠️ 取决于节点暴露 | ✅ |
| DRM/FLAG_SECURE 画面 | 黑屏 | 黑屏 | 通常仍黑屏（硬件保护） |
| 文本输入 | ✅ 焦点 EditText（`ACTION_SET_TEXT`） | ✅ 焦点 EditText | ⚠️ `input text` 仅 ASCII |

**t5 结论回写（2026-12-23，替代原「变更条件」）**：
- API 31+ 方向键注入成立 → 原「降级为只读观看」的变更条件不再适用；API 28–30 的降级口径 = `keys` 仅 `DpadCenter/Enter/Back/Home` + 节点启发式，并在 TV UI 标注「受限：仅节点导航」。
- `AccessibilityService.takeScreenshot()`（API 30+）**不作为 `capture.backend` 上报**：`capture.backend` 枚举（`media_projection`|`root_screencap`|`gdi`|`dxgi`|`none`）无此项；未授权 MediaProjection 即 `capture.backend="none"` → 无采集后端 → `session.reject{reason:"unsupported"}`（与 §5.5 规则 2 裁定 R9 一致）。

### 5.5 BackendManager 状态机（冻结）

状态：`requested ∈ {AUTO, ROOT, NONROOT}`；`active ∈ {ROOT, NONROOT, NONE}`；`fallback_reason ∈ {null, root_not_granted, root_unsupported, root_command_failed, nonroot_permission_missing, policy_disabled}`。

**解析规则（`resolve()`，启动时、`mode.set` 时、权限变化时执行）**
1. `requested=ROOT`：`root_available` → `ROOT`；否则尝试 `NONROOT`（权限就绪→`NONROOT`+`root_not_granted`/`root_unsupported`；否则 `NONE`）。
2. `requested=NONROOT`：非 root **采集**就绪（`MediaProjection` 已授权）→ `NONROOT`；否则 `NONE` + `nonroot_permission_missing`。`AccessibilityService` 已启用只决定**输入能力**（`capabilities.input.*`），不影响 `active`：未启用时仍为 `active=NONROOT`（仅观看），`input.pointer=[]`、`input.keys=[]`、`input.key_injection="none"`、`input.text="none"`，host 提示用户开启无障碍（见下方裁定 R9）。
3. `requested=AUTO`：`root_available` → 先 `ROOT`；否则/失败 → `NONROOT`。
4. 任何 `ROOT` 运行期失败（白名单命令连续 3 次失败 / `su` 失效 / 权限丢失）→ 尝试 `NONROOT`：成功 → `NONROOT` + `fallback_reason=root_command_failed`；失败 → `NONE`。
5. `NONROOT` 采集授权被撤销（`MediaProjection.Callback.onStop`）→ 尝试保持仅输入能力？**冻结**：`active` 变为 `NONE`，发 `mode.state`，若在会话中则 `session.close{reason:"backend_lost"}`。
6. `remote_switch_allowed=false` 且切换来自 controller（`mode.set`）→ 拒绝 `FORBIDDEN`（不改状态）。本地 UI 切换始终允许。默认 `remote_switch_allowed=true`（可由 host 配置关闭）。

**上报**：每次状态变化 → 生成 PROTOCOL §5.5 `capabilities` → 若在活动会话内发送 `mode.state`；`mode.set` 无论成功/回退都回一次 `mode.state`。

### 5.6 Windows PC 的「后端」语义（无 root）

PC Agent 无 root/nonroot 之分：`backend.requested="nonroot"`（固定）、`backend.active="nonroot"`、`root_available=false`、`fallback_reason=null`、`remote_switch_allowed=false`（拒绝 `mode.set` → `FORBIDDEN`）。`capabilities.capture.backend` ∈ `gdi` | `dxgi`；`input.key_injection="sendinput"`、`input.text="sendinput"`。

- 采集：GDI `BitBlt`（主显示器）或 DXGI Desktop Duplication（优先尝试，失败回退 GDI）；每进程声明 Per-Monitor V2 DPI 感知，按物理像素坐标映射。
- 输入：`SendInput`。鼠标：`MOUSEEVENTF_ABSOLUTE` + `MOUSEEVENTF_VIRTUALDESK`，归一化 `[0,1]` → 虚拟桌面像素再折算 0..65535；键盘：`KEYEVENTF_SCANCODE`（命名键）+ `KEYEVENTF_UNICODE`（`text`，按 UTF-16 code unit 发送，前后代理对成对发）。
- 已知边界（写入 PC README）：**无法控制 UAC 安全桌面/锁屏/登录界面**；目标窗口以管理员运行而 Agent 非管理员时受 UIPI 限制（需以管理员运行 Agent）；DRM 播放器可能黑屏；MVP 仅主显示器。

---

## 6. 目录结构（冻结，成员按此落盘）

```
远程桌面/
├─ README.md                     # 项目总览与一键启动（t1 骨架，t13 完善）
├─ .gitignore                    # 已存在（禁止 .agent-teams/、密钥、target/、构建产物）
├─ .env.example                  # 环境变量示例（无真实密钥）           [t6]
├─ docs/
│  ├─ ARCHITECTURE.md            # 本文                                   [t1]
│  ├─ PROTOCOL.md                # 协议冻结 v1                            [t1]
│  ├─ SECURITY.md                # 安全模型与验收清单                     [t1]
│  ├─ ADR-001-stack.md           # 技术栈 ADR                             [t1]
│  ├─ spikes/{ios,android,pc,tv,rust}.md                                  # [t2–t5,t14]
│  ├─ TEST_REPORT.md             # 验收报告                               [t12 qa]
│  ├─ DEPLOY.md / ROADMAP.md / GITHUB.md                                  # [t13]
├─ relay/                        # Rust relay 服务                        [t6 relay-dev]
│  ├─ Cargo.toml  src/  tests/  README.md  .env.example
├─ crates/rd-protocol/           # 共享 Rust 协议库（relay、pc 共用）      [t6]
├─ clients/
│  ├─ web/                       # PWA 控制端（零构建）                   [t7 ios-dev]
│  │  ├─ index.html  app.js  styles.css  manifest.webmanifest  sw.js  src/(protocol, input, ui)  tests/
│  └─ ios/                       # SwiftUI WKWebView 壳 + Xcode 工程      [t7 ios-dev]
├─ agents/
│  ├─ pc/                        # Windows PC Agent（Rust） [t8 pc-dev]
│  └─ android/
│     ├─ core/                   # Kotlin 共享核心库                      [t9 android-dev]
│     ├─ phone/                  # 手机 Agent App                          [t10 android-dev]
│     └─ tv/                     # Android TV Agent App                   [t11 tv-dev]
├─ tests/e2e/                    # 回环 E2E 与安全验收测试（假 controller/host） [t12 qa]
├─ experiments/                  # 各 spike 的最小实验代码（不进入发布构建）[t2–t5,t14]
├─ scripts/                      # 启动/自检脚本（run-relay.* 等）          [t13]
├─ .github/workflows/ci.yml      # CI                                     [t13]
└─ docker-compose.yml            # 本地/演示部署                           [t13]
```

> 新增顶层目录需 architect 同意；spike 代码放 `experiments/`，不要把实验脚手架遗留到 `relay/`、`agents/`。

---

## 7. Relay 数据模型（SQLite，冻结最小 schema）

```sql
CREATE TABLE devices (                -- host 设备
  device_id      TEXT PRIMARY KEY,    -- dev_<16hex>
  name           TEXT NOT NULL,
  platform       TEXT NOT NULL CHECK (platform IN ('windows','android_phone','android_tv')),
  token_hash     TEXT NOT NULL,       -- SHA-256(device_token) 十六进制
  client_version TEXT,
  created_at     INTEGER NOT NULL,
  last_seen_at   INTEGER,
  revoked_at     INTEGER              -- 非空=已撤销（token rotate 旧值/管理员撤销）
);
CREATE TABLE controllers (
  controller_id  TEXT PRIMARY KEY,    -- ctl_<16hex>
  name           TEXT NOT NULL,
  platform       TEXT NOT NULL CHECK (platform IN ('web','ios','windows','android','android_tv')),
  token_hash     TEXT NOT NULL,
  created_at     INTEGER NOT NULL,
  last_seen_at   INTEGER,
  revoked_at     INTEGER
);
CREATE TABLE pair_codes (
  code_id        INTEGER PRIMARY KEY AUTOINCREMENT,
  device_id      TEXT NOT NULL REFERENCES devices(device_id),
  code           TEXT NOT NULL,       -- 6 位数字；仅存活跃码，明文用于比对（短 TTL）或 HMAC，见 SECURITY §3
  expires_at     INTEGER NOT NULL,    -- ms
  attempts       INTEGER NOT NULL DEFAULT 0,
  used_at        INTEGER,
  invalidated_at INTEGER
);
CREATE TABLE pairings (
  controller_id  TEXT NOT NULL REFERENCES controllers(controller_id),
  device_id      TEXT NOT NULL REFERENCES devices(device_id),
  created_at     INTEGER NOT NULL,
  PRIMARY KEY (controller_id, device_id)
);
CREATE TABLE audit_log (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  ts         INTEGER NOT NULL,
  event      TEXT NOT NULL,           -- 见 SECURITY §8（register/pair/claim/session_open/session_close/auth_fail/rate_limit/...）
  actor_type TEXT,                    -- host|controller|anonymous|ip
  actor_id   TEXT,
  peer_id    TEXT,
  ip         TEXT,
  detail     TEXT                     -- JSON，已脱敏（无 token/配对码/帧内容）
);
```

- token 只存 SHA-256 哈希（不可逆），配对码按 SECURITY §3 策略存储。
- 会话/在线状态仅存内存；进程重启后会话失效（controller 自动重连重建）。

---

## 8. 部署与配置

### 8.1 参考部署（MVP）

- **默认端口 27183**（用户新规，2026-12-23；原 8787）。`RELAY_PORT` 可覆盖，改端口时同步 `RELAY_PUBLIC_URL` 与隧道目标。
- 单机/局域网：relay 默认监听 `127.0.0.1:27183`；受信局域网演示可 `RELAY_BIND=0.0.0.0`（明文，`RELAY_TRUST_PROXY` 必须为 0）。PWA 由 relay 托管（静态文件 + `/api/v1` + `/ws` 同源）。
- **公网/跨网（MVP 默认）= Cloudflare Tunnel（ADR-002）**：`cloudflared` 主动出站连 Cloudflare 边缘（QUIC/UDP 7844，受阻用 `--protocol http2`），边缘把 `https://<tunnel-host>`（PWA、`/api/v1`、`/healthz`、`/ws`）经隧道转到 `http://127.0.0.1:27183`。**无需公网 IP / 端口映射 / 入站端口**。relay 设 `RELAY_BIND=127.0.0.1`（默认）、`RELAY_PUBLIC_URL=https://<tunnel-host>`、`RELAY_TRUST_PROXY=1`（仅回环绑定时）。quick tunnel（`trycloudflare.com`，免账号，URL 随机，演示/冒烟）与 named tunnel（自有域名，稳定）两种入口；配置/脚本在 `deploy/cloudflared/`，步骤与排障见 [DEPLOY.md](DEPLOY.md) §2–§9。
- 同级备选：Caddy/Nginx 终止 TLS 反代到 `127.0.0.1:27183`（SECURITY §4.2；Caddyfile 示例见 DEPLOY §10，t13）。
- **iOS WKWebView 必须 `https://`/`wss://`**（ATS）：公网用 Tunnel 或受信证书反代；本地调试用 `localhost`。
- 明文边界：Cloudflare 边缘 → cloudflared → relay 为回环明文；relay 仍见明文帧（MVP 无 E2E）；信任链额外包含 Cloudflare 边缘（ADR-002 §5、SECURITY §4.5/§11）。
- 容器：`docker-compose.yml`（relay 单服务 + 数据卷），见 t13。

### 8.2 环境变量（relay）

| 变量 | 默认 | 说明 |
|---|---|---|
| `RELAY_BIND` | `127.0.0.1` | 监听地址。**公网部署必须回环**（前面放 cloudflared 或 TLS 反代）；`0.0.0.0` 仅受信局域网且必须 `RELAY_TRUST_PROXY=0` |
| `RELAY_PORT` | `27183` | 端口 |
| `RELAY_DB_PATH` | `./data/relay.db` | SQLite 路径（`data/` 已 gitignore） |
| `RELAY_PUBLIC_URL` | `http://127.0.0.1:27183` | 对外 URL；公网部署填 `https://<tunnel-host>`（无尾斜杠）；Origin 校验真源（另接受 Origin 主机 == 请求 Host） |
| `RELAY_TRUST_PROXY` | `0` | `1` = 信任 `X-Forwarded-For` 首跳为客户端 IP（用于限流/审计）。**仅当 relay 绑定回环、前面是 cloudflared/反代时开启**；`0.0.0.0` 直连时禁止开启 |
| `RELAY_ENROLL_SECRET` | 空 | 非空时 `register` 必须携带 `X-Enroll-Secret` |
| `RELAY_ALLOWED_ORIGINS` | 空 | 额外允许的浏览器 Origin（逗号分隔）；默认同源 |
| `RELAY_STATIC_DIR` | `clients/web`（自动探测） | PWA 静态目录 |
| `RELAY_MAX_CONTROL_BYTES` | `65536` | 协议常量，不建议改 |
| `RELAY_MAX_FRAME_BYTES` | `524288` | 协议常量，不建议改 |
| `RELAY_LOG_LEVEL` | `info` | `error|warn|info|debug` |
| `RELAY_SESSION_QUEUE_FRAMES` | `8` | controller 发送队列帧数上限 |

`.env.example`（及 `deploy/cloudflared/relay.env.example`）只放占位值；任何真实密钥/凭据不入库。`deploy/cloudflared/run/`（PID、日志、quick URL、冒烟结果）为运行时产物，已 gitignore。

---

## 9. 验收边界（MVP Definition of Done）

### 9.1 模块验收门槛（下游 task 据此判定）

| 模块 | 验收门槛（必须可复跑） |
|---|---|
| relay（t6） | `cargo test --manifest-path relay/Cargo.toml` 通过：注册、配对码生成/领取/过期/重用/错 5 次锁定、token 鉴权、配对隔离（未配对 `FORBIDDEN`）、会话 invite/accept/reject/timeout、`SESSION_BUSY`、`HOST_OFFLINE`、二进制帧校验与转发、非法帧/超大帧拒绝、drop-oldest、断线清理（`session.closed` + 队列释放）、重连后重新建会话、限流、`/healthz`、静态托管；`RELAY_BIND` 默认 `127.0.0.1`、`RELAY_PORT` 默认 `27183`、`RELAY_TRUST_PROXY` 语义（XFF 首跳）；`.env.example` + 启动命令；审计日志脱敏。**公网隧道冒烟**（t13，DEPLOY §7.3）：经 Cloudflare Tunnel 的 `/healthz`、`/ws` 配对与会话、512 KiB 帧、Origin 403、XFF 限流；不可达时记 `TUNNEL_UNAVAILABLE` 不判产品失败 |
| rd-protocol（t6） | 帧头 golden vector 与 §13 正反例单测通过；被 relay 与 pc-agent 引用 |
| PWA（t7） | `node --test clients/web/tests` 通过（协议信封、输入枚举校验、坐标归一化、重连退避、状态机纯函数）；桌面浏览器手工走通配对→观看→点击→文本→D-pad→模式切换（可用假 host）；无构建步骤；SW 不缓存 `/api`/`/ws` |
| iOS 壳（t7） | Xcode 工程与代码齐备；本环境无 macOS **不编译**，在 `docs/spikes/ios.md` 与 `TEST_REPORT.md` 标注未验证；Info.plist ATS 说明齐全 |
| PC Agent（t8） | 实际通过的单测（协议校验、输入白名单、配置）+ 本机 Windows 真采一帧 JPEG 并完成一次安全区内的鼠标点击自检（记录尺寸、耗时）；配对码→relay→PWA 可观看（假/真 relay 均可） |
| Android core（t9） | Gradle 配置 + 单测（无 JDK/SDK 时静态校验并标注）：探测器/白名单解析/帧编解码/BackendManager 状态转移表（含 12 条转移用例）/错误映射 |
| Android phone（t10） | Manifest 权限（MediaProjection 前台服务、Accessibility、INTERNET）、资源、引导流程代码、README；缺失工具链项标明 |
| Android TV（t11） | Leanback Manifest/banner、DPAD 焦点、`accessibility_nodes` 后端实现（API 31+ `GLOBAL_ACTION_DPAD_*` 首选；API 28–30 节点启发式且 `keys` 不声明 `Dpad*`；`network_adb` 不交付）、接口/无障碍服务声明、能力声明与 UI 边界提示、adb 安装说明 |
| E2E（t12） | `tests/e2e/` 全绿（见 §9.2），产出 `docs/TEST_REPORT.md`：逐项 PASS/FAIL + 命令 + 证据；不可验证项（macOS/Xcode、Android SDK、真机）单列矩阵 |

### 9.2 E2E 场景清单（QA 必测，编号冻结）

**正向**
- E2E-01 注册 → 生成配对码 → claim → 配对列表可见（host online=true）
- E2E-02 会话：request → invite → accept → opened → 假 host 发 N 帧 → 假 controller 收到 N 帧且帧头字段正确
- E2E-03 输入转发：controller 发 §6 每类动作（合法边界值）→ host 收到原样动作
- E2E-04 模式切换：假 host `mode.state` 上报 `auto→nonroot(root_not_granted)`；`mode.set nonroot` 应答；`active=none` 时 `backend_lost` 关会话
- E2E-05 `stream.configure` → `stream.state` 钳制（fps=100 → 20；long_edge=4000 → 1920）
- E2E-06 断线清理：controller 断开 → host 收 `session.closed{controller_disconnected}`；host 断开 → controller 收 `session.closed{host_disconnected}`；重连后可重新建会话
- E2E-07 过期配对码：TTL 300 s（测试用可注入时钟或允许测试构造过期）→ `PAIR_CODE_EXPIRED`

**负向 / 安全（必须在 TEST_REPORT 各列 PASS）**
- E2E-10 未配对 controller `session.request` → `FORBIDDEN`
- E2E-11 另一对（B controller）无法收到 A→host 的帧或输入；伪造 `session_id` → `SESSION_NOT_FOUND`/`FORBIDDEN`
- E2E-12 无 token / 错 token / 已轮换 token 的 WS `hello` → close `4002`；5 s 不发 hello → 4001；`proto=2` → 4005
- E2E-13 配对码错 5 次 → 第 6 次 `PAIR_ATTEMPTS_EXCEEDED`（即使之后输入正确码也失败，需重新生成）
- E2E-14 controller 发送二进制帧 → `FORBIDDEN` + close 4006
- E2E-15 非法二进制帧（坏 magic / 截断 / 超 512 KiB / 非 JPEG）→ `INVALID_FRAME`/`FRAME_TOO_LARGE`/close 4009
- E2E-16 控制消息 > 64 KiB → `PAYLOAD_TOO_LARGE` 且连接保持；二进制 > 1 MiB → 1009
- E2E-17 输入限速：> 60 条/s 持续 5 s → `RATE_LIMITED` 并最终 close 4004
- E2E-18 同身份重复连接 → 旧连接 close 4011
- E2E-19 撤销配对 → 进行中会话被关闭（`session.closed{reason:"rejected",detail:"unpaired"}`），后续请求 `FORBIDDEN`
- E2E-20 登录/注册/配对响应与日志中不出现完整 token 或配对码明文（日志抽检）
- E2E-21 `remote_switch_allowed=false` 时 `mode.set` → `FORBIDDEN`；input 非法坐标/动作 → `INVALID_ACTION` 且不转发

### 9.3 已知无法在本环境验证的项（需在 TEST_REPORT 单列）

macOS/Xcode 编译 WKWebView 壳与 iOS 真机；Android 真机 MediaProjection/Accessibility/root；Android TV 真机/模拟器 D-pad；Windows UAC 安全桌面/DRM 黑屏；公网 TLS 反代与多网络 CGNAT 实网。

---

## 10. 风险与范围冲突记录

| # | 事项 | 处置 |
|---|---|---|
| R1 | 前序评估已确认：**iOS 不能作为被控端**（第三方 App 无法被远控） | 写入本文件 H1、ADR-001、README；不提供 iOS host；需求侧不得复提 |
| R2 | **Tizen/webOS 电视不能作为被控端**；Android TV 是唯一 TV 平台 | 写入 H2、ADR-001；TV host 仅 `android_tv` |
| R3 | **双端 CGNAT 下纯 P2P 不可行** | H4：MVP 统一走 relay；WebRTC/P2P 进 ROADMAP M5 / ADR-003。**公网接入（ADR-002，t15）**：默认 Cloudflare Tunnel（cloudflared 出站，非 P2P，穿透 CGNAT），relay 绑 `127.0.0.1:27183`；quick 免账号（本机实测 429）/ named 稳定；备选自托管 TLS 反代 |
| R4 | 本机无 macOS/Xcode、可能无 JDK/Android SDK；Rust 1.100.1 位于 `D:\AItool\rust\cargo\bin\cargo.exe`（不在 PATH）；建议 cargo `target` 用 ASCII 路径（如 `CARGO_TARGET_DIR=D:\cargo-target\rd`，避免中文路径链接问题） | 各 spike 明确标注未验证项；CI 以实际工具链为准；ADR §5 记录回退 |
| R5 | Android TV 非 root 方向键注入（原判断「无公开 API」） | **t5 反证后修订（2026-12-23）**：API 31+ 用 `GLOBAL_ACTION_DPAD_*` 系统注入（`key_injection` 仍 `accessibility_nodes`）；API 28–30 退回节点启发式且不虚报 `Dpad*`；`network_adb` 不进 MVP（仅文档化人工 adb）；`takeScreenshot` 不上报 `capture.backend`。已回写 §5.4，详见 `docs/spikes/tv.md` §0.2 |
| R6 | iOS WKWebView 对非 localhost 的 `ws://` 受 ATS 限制 | SECURITY §4 + ADR §4：生产必须 TLS 反代（`wss://`） |
| R7 | 各成员并行 spike 可能产出与协议不同的字段命名 | 以 PROTOCOL.md 为准；spike 文档只记录平台事实与风险；发现冲突通知 architect 而不是私改字段 |
| R8 | 团队无真机（Telegram/测试设备）导致部分验收仅能回环/模拟 | TEST_REPORT 分「已验证 / 本环境不可验证」两栏；不伪称通过 |
| R9 | §5.5 规则 2 原文「MediaProjection 授权且 Accessibility 已启用，至少其一可采集」措辞歧义（t3 模型实现时提出） | **t3 裁定（2026-12-23）**：「非 root 就绪」= `MediaProjection` 已授权（采集是会话定义能力）；Accessibility 仅决定输入能力，未启用 → 仅观看（`capabilities.input.*` 为空/`none`）。已回写 §5.5 规则 2、PROTOCOL §11.3 与 Kotlin `BackendStateMachine.kt`；详见 `docs/spikes/android.md` §6.3 |
| R10 | **公网接入与 P2P 被混为一谈**（用户说法「p2p 打洞 / cloudflare 打洞隧道」） | **t15 裁定（2026-12-23）**：Cloudflare Tunnel = 反向隧道/托管 Ingress，不是打洞；MVP 用它把 relay 暴露到公网（HTTP/WSS 同源，免公网 IP/端口映射/证书）；relay 仍是唯一数据面；TLS 终止在 Cloudflare 边缘，relay 见明文（MVP 无 E2E）。真正 WebRTC P2P 不进 MVP（双端 CGNAT 打洞失败需 TURN），列 ROADMAP M5。见 ADR-002 |
| R11 | **默认端口 8787 与常见端口冲突**（用户新规，2026-12-23） | 全仓默认改 **27183**（`RELAY_PORT` 可覆盖）；代码默认由 relay-dev 改（t6），e2e 默认由 qa 改，文档/部署脚本由 architect 改；本机冒烟见 DEPLOY §9 |

---

## 11. Git 约定（冻结）

- **主分支**：`main`。每个里程碑形成清晰 commit（`feat(relay): ...`、`docs(arch): ...`、`test(e2e): ...`）。
- **禁止提交**：`.agent-teams/`（团队状态）、任何密钥/令牌（`.env`、`*.pem`、`*.key`、`*.p12`、`*.keystore`、`*.jks`）、`target/`、`**/target/`、构建产物（`build/`、`dist/`、`out/`、`*.apk`、`*.aab`、`DerivedData/`）、运行时数据（`runtime/`、`data/`、`logs/`、`*.db*`）、`node_modules/`、`.gradle/`、`local.properties`。`.gitignore` 已覆盖，提交前 `git status` 自查。
- **提交前自检**：`git status --short` 中不得出现上述路径；`.env.example` 只能含占位值；提交信息不含凭据。
- **远端与凭据**：仓库 URL 与推送凭据由用户后续提供；禁止把 PAT/SSH 私钥写入仓库或脚本；推送步骤、Secrets 规则写入 `docs/GITHUB.md`（t13）。
- **README.md** 只保留项目入口与文档索引；实现细节留在 `docs/` 与各模块 README。

---

## 12. 决策记录索引

| 编号 | 标题 | 文件 |
|---|---|---|
| ADR-001 | 技术栈：Rust（relay / PC Agent / 共享协议）、Kotlin（Android）、PWA+WKWebView（iOS 控制端） | [ADR-001-stack.md](ADR-001-stack.md) |
| ADR-002 | 公网接入：Cloudflare Tunnel（MVP 默认）与 P2P 边界；relay 绑 127.0.0.1:27183；WebRTC P2P 列 post-MVP | [ADR-002-public-access-cloudflare-tunnel.md](ADR-002-public-access-cloudflare-tunnel.md) |
| ADR-003 | 四端原生客户端（Windows/Android 手机/Android TV/iOS）与双角色互控；iOS 仅 controller；controller 平台新增 `android_tv` | [ADR-003-native-clients.md](ADR-003-native-clients.md) |
| 架构基线 v1 | 本文 | ARCHITECTURE.md |
| 协议冻结 v1 | 消息、帧、状态机、错误码 | PROTOCOL.md |
| 安全基线 v1 | 威胁模型与验收清单 | SECURITY.md |
| 后续 ADR（post-MVP，未建） | ADR-004 WebRTC/P2P 数据面；ADR-005 端到端加密；ADR-006 文件/剪贴板/音频 | [ROADMAP.md](ROADMAP.md) |
