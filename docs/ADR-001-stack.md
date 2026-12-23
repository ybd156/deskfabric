# ADR-001 — MVP 技术栈：Rust（relay / PC Agent / 共享协议）+ Kotlin（Android）+ PWA+WKWebView（iOS 控制端）

| 项 | 值 |
|---|---|
| 编号 | ADR-001 |
| 状态 | **Accepted（MVP，2026-12-23）** — 适用于协议 v1（[PROTOCOL.md](PROTOCOL.md)）；Rust 模块的最终生效以 §6 的 PoC 门禁证据为准（门禁失败按 §7 回退，不阻断其余模块） |
| 决策人 | architect（t1）；证据来源见 §4（t14 / t2–t5 spikes） |
| 相关 | [ARCHITECTURE.md](ARCHITECTURE.md) · [SECURITY.md](SECURITY.md) · [PROTOCOL.md](PROTOCOL.md) |

---

## 1. 背景与既定边界

### 1.1 产品目标（MVP）

- iOS（控制端）控制 Android 手机、Android TV、Windows PC；
- PC ↔ Android 手机互控；PC/Android 手机控制 TV；
- Android 手机与 Android TV host 支持 root / 非 root 双后端，可切换、失败回退，由服务端（relay）/客户端（host 本地 + controller 请求）协同管理。

### 1.2 前序评估已确认的硬边界（本 ADR 接受，不再重开）

| # | 结论 | 技术原因 | 写入位置 |
|---|---|---|---|
| B1 | **iOS 只能做控制端**，不能做 host | 第三方 App 无法被远程注入输入/采集其它 App（WKWebView 壳与 PWA 只做控制） | ARCHITECTURE §1.1 H1、README |
| B2 | **Tizen / webOS 等非 Android TV 不能作为被控端** | 无公开的屏幕采集 + 全局输入注入 API，且不在本期投入范围 | ARCHITECTURE §1.1 H2 |
| B3 | **双端 CGNAT 下纯 P2P（WebRTC）不可行** | 无公网可达地址、无可用 STUN/TURN 中继时打洞成功率不可接受；TURN 本质仍是中继 | ARCHITECTURE §1.1 H4、ROADMAP |
| B4 | **TV host 范围 = Android TV / Google TV；PC host = Windows 10/11** | 平台 API 可得性（MediaProjection/AccessibilityService/Leanback；SendInput/GDI） | ARCHITECTURE §1.1 H2–H3 |
| B5 | **MVP 统一走中继（relay）**，WebRTC/P2P 进 ROADMAP | B3 | ARCHITECTURE §2 |

### 1.3 环境事实（影响技术选型与门禁）

| 事实 | 影响 |
|---|---|
| 本机为 Windows，工作目录含中文（`D:\Documents\远程桌面`） | Rust 的 `target/` 可能因中文路径在链接阶段出问题 → 用 ASCII 的 `CARGO_TARGET_DIR`（如 `D:\cargo-target\rd`）或 MSVC 兼容路径；CI 用 ASCII 路径 |
| 已实测可用 **Rust 1.100.1**，位于 `D:\AItool\rust\cargo\bin\cargo.exe`，**不在 PATH** | 脚本/README/CI 需显式路径或 `PATH` 前置；`.cargo/config.toml` 不写绝对路径（可移植），启动脚本可探测 |
| 无 macOS / Xcode | `clients/ios/` SwiftUI 壳不能编译验证 → 文档标注未验证项，不伪称通过 |
| 可能无 JDK / Android SDK / Android 真机（t3/t9–t11 确认） | Android 模块以静态校验 + 单测代码交付为主，缺少项在 `docs/TEST_REPORT.md` 列为未验证 |
| Windows 可实际运行采集/注入自检（t4） | PC Agent 原型与真机自检可行 |
| relay 与 PC Agent 均为长驻网络/系统进程，需稳定并发、低内存、单二进制部署 | 倾向 Rust |

---

## 2. 决策摘要

| 层 | 决策 | 备选（未选） | 关键理由 |
|---|---|---|---|
| **relay** | **Rust**：`axum`（0.7/0.8，以 t14 PoC 锁定版本为准）+ `tokio` + `tokio-tungstenite`/axum ws + `rusqlite`（bundled SQLite）或 `sqlx` + `tower-http`（静态托管）+ `tracing` | Go（gorilla/ws + sqlite）；Node.js（ws + better-sqlite3）；Python（FastAPI + uvicorn + websockets） | 与共享协议库同语言；单二进制、无运行时依赖；二进制帧转发/背压/并发连接性能与内存可预测；`cargo test` 内建集成测试；团队 PoC 已验证工具链（t14） |
| **共享协议库** | **Rust crate `crates/rd-protocol`**（无 async、无平台依赖）：消息常量、信封与动作校验、24 字节帧头编解码、错误码、测试向量 | 各语言各写一份 | relay 与 PC Agent 复用同一份校验逻辑，避免「两处白名单不一致」；Android/JS 按 PROTOCOL.md §13 向量对齐 |
| **PC Agent** | **Rust 优先**：`windows`/`windows-sys`（SendInput、DPI、GDI）、`xcap`（或 `scrap`/`windows-capture`）采集、`image`/`jpeg-encoder` 编码、`tokio-tungstenite` WS 客户端、`serde_json` | Python 3.12 + Pillow ImageGrab + ctypes SendInput + `websockets`（t4 原型已验证思路） | 与 relay 共用协议 crate；帧率/CPU 更优；单 exe 分发；风险是 Windows crate 编译时间与 MSVC 工具链，由门禁 G3 判定 |
| **Android 平台层** | **Kotlin**（core 库 + phone App + tv App）：OkHttp WebSocket、`MediaProjection`、`AccessibilityService`、`EncryptedSharedPreferences`、Leanback | Java；Flutter/RN（跨平台 UI）；Rust via JNI/UniFFI | 平台 API 全为 Java/Kotlin；协程处理采集循环与 WS；无跨语言桥成本；Android 端自成体系（JSON + 帧头仅 ~200 行） |
| **iOS 控制端** | **PWA（零构建 vanilla JS/CSS，relay 托管） + SwiftUI `WKWebView` 壳** | 原生 SwiftUI 控制器（URLSessionWebSocketTask + 自绘输入层）；Capacitor/Cordova | 一套控制器代码覆盖 iOS/PC 浏览器/Android 浏览器；无构建链、离线可用（SW 仅静态壳）；壳只负责全屏/安全区/键盘/ATS；原生方案列为 post-MVP 回退 |
| **Rust 复用到 Android/iOS** | **不纳入 MVP** | JNI / UniFFI 把协议/校验共享到 Android | Android 侧协议体量小、Kotlin 直接实现 + 向量测试成本低于引入 NDK/UniFFI 构建链 |
| **传输** | WSS（生产）/WS（loopback 开发）；relay 托管 PWA 实现同源 | 独立静态托管 + CORS | 同源简化 CSP/Origin 校验；iOS ATS 要求 TLS（§4.3） |

---

## 3. 方案评估

### 3.1 relay 语言

| 维度 | Rust (axum/tokio) | Go (net/http + gorilla/ws) | Node.js (ws) | Python (FastAPI/uvicorn) |
|---|---|---|---|---|
| 二进制帧转发吞吐/内存 | ★★★★★ 零拷贝切片、背压可控 | ★★★★☆ | ★★★☆☆（单线程事件循环 + Buffer 拷贝，需注意背压） | ★★☆☆☆（asyncio + uvicorn 可行但 CPU 密集校验弱） |
| 单二进制部署 | ★★★★★ | ★★★★★ | ★★☆☆☆（需 node 运行时） | ★★☆☆☆（需解释器 + venv） |
| 与 PC Agent 共享协议代码 | ★★★★★（同 crate） | ★★☆☆☆ | ★★★☆☆（可共享 JS，但 PC Agent 非 JS） | ★★★☆☆（PC 回退同语言） |
| 团队/环境可得性 | Rust 1.100.1 已安装但不在 PATH（t14 门禁验证构建） | 未验证（本机可能无 Go） | 需确认 Node 版本（PWA 测试用 Node `node:test`） | Python 3.12 可用（t4 原型环境） |
| 测试生态 | `cargo test` + `tokio::test` 内建 | `go test` | `node --test` | `unittest`/`pytest` |
| 长期演进（加密、P2P 信令、QUIC） | ★★★★★ | ★★★★☆ | ★★★☆☆ | ★★★☆☆ |

**结论**：首选 Rust；**Python 3.12 + FastAPI/uvicorn/websockets 作为 relay 回退**（与 PC Agent 回退同语言、t4 已验证环境可用）。Go/Node 不作为回退（与团队既有 PoC 证据不符）。

### 3.2 PC Agent 语言

| 维度 | Rust（windows/xcap/ image） | Python（Pillow ImageGrab + ctypes SendInput） | C#/.NET |
|---|---|---|---|
| 采集性能（JPEG 编码 12–15 fps @960/1280） | ★★★★★ | ★★★☆☆（Pillow JPEG 编码 + GIL，需限帧） | ★★★★★ |
| 输入注入实现 | `SendInput` 经 `windows` crate 直接调用 | `ctypes` 调 `user32.SendInput`（t4 已跑通原型思路） | P/Invoke |
| 分发 | 单 exe（~2–5 MB，视 crate） | 需 Python + 依赖或 PyInstaller | .NET 运行时/自包含 |
| 与 relay 共享协议 | 同 crate | 需 Python 副本 | 需另写 |
| 环境风险 | MSVC 链接器/Windows crate 编译时间；`xcap` API 变动 | 低（当前环境可跑） | 需 .NET SDK（未验证） |

**结论**：首选 Rust；**Python 回退**允许 PC 单独回退（门禁 G3 失败时），协议一致性靠 `tests/e2e/vectors` 与共享测试向量保证。

### 3.3 Android 平台层

- Kotlin 是唯一合理选择：`MediaProjection`、`AccessibilityService`、`ForegroundService`、`Leanback` 均以 Java/Kotlin API 提供；Android 构建（Gradle）天然支持 Kotlin。
- 不采用 Flutter/RN：UI 需求轻（引导、模式切换、状态、大屏配对码），原生 Kotlin + Leanback 更少依赖且 TV 支持直接。
- Rust 复用（JNI/UniFFI）：协议层在 Android 仅 JSON 编解码 + 帧头解析 + 校验，Kotlin 实现约 200–300 行，引入 NDK/UniFFI 的构建复杂度与 APK 体积收益不抵成本 → **MVP 排除**；若后续 Android 端也要实现复杂协议/加密（E2E），再评估 UniFFI（ROADMAP）。

### 3.4 iOS 控制端

| 维度 | PWA + WKWebView 壳 | 原生 SwiftUI 控制器 |
|---|---|---|
| 开发验证（本环境无 macOS） | 写 JS 可在桌面浏览器 + `node --test` 验证纯函数；壳代码静态交付 | 完全无法验证（无 Xcode） |
| 代码复用 | 同一 PWA 覆盖 iOS / PC 浏览器 / Android 浏览器（3 个控制场景） | 仅 iOS，另需为 PC/Android 浏览器再写控制器 |
| WS 能力 | 浏览器原生 WebSocket（二进制 `binaryType="arraybuffer"`）已足够 | `URLSessionWebSocketTask` 亦足够 |
| 输入/渲染 | Pointer/Touch Events、`createImageBitmap`、`<canvas>` 或 `<img>` Blob；全屏/安全区由壳的 `viewport-fit=cover` + `env(safe-area-inset-*)` 处理 | 更精细的手势与硬件键盘支持 |
| 风险 | WKWebView 的 ATS（非 localhost 必须 wss）、后台挂起断连、软键盘遮挡、PWA 存储被清理 | 需维护第二套实现；环境无法编译验证 |
| 分发 | WKWebView 壳可打包成 App（App Store 需说明仅 Web 容器；内测可 TestFlight/Ad Hoc） | 同左 |

**结论**：PWA + WKWebView 壳。**回退**：若 t2 或真机验证发现 WKWebView 在 WS/TLS/手势/键盘上存在阻塞（记录在 `docs/spikes/ios.md`），post-MVP 以原生 SwiftUI 控制器替换壳内业务（协议不变，仅换客户端实现）。

### 3.5 Rust 共享协议范围

- `crates/rd-protocol`：协议常量、`Envelope`/消息枚举或类型化视图、`InputAction` 白名单校验、帧头 `encode/decode/validate`、错误码、流参数钳制、测试向量。
- 不依赖 `tokio`/平台 API → relay 与 PC Agent 共同依赖；Android（Kotlin）与 Web（JS）各自实现同一向量。

---

## 4. 证据与 PoC 门禁（Pass Criteria）

> 所有门禁结果必须写入对应 `docs/spikes/*.md`（含命令、版本、输出摘要、耗时、失败项），不得只写结论。

### G1 — Rust 工具链（t14 / relay-dev）
- **通过条件**：能执行 `cargo --version`（显式路径或加入 PATH）并成功创建/构建最小 crate；`CARGO_TARGET_DIR` 设为 ASCII 路径可完成链接；记录 rustc/cargo 版本、依赖下载耗时。
- **已有证据**：Rust 1.100.1 存在于 `D:\AItool\rust\cargo\bin\cargo.exe`（不在 PATH）。
- **失败处置**：无法构建 → 启用 §7 回退（relay 与 PC 分别回退 Python）。

### G2 — relay PoC：axum + tokio WebSocket 二进制帧转发（t14 / relay-dev）
- **通过条件**：
  1. `cargo test` 在最小 PoC 中验证：两个 WS 客户端（host/controller 模拟）经中继转发 24 字节头 + JPEG 的二进制帧与 JSON 文本帧；
  2. 100 帧 × 100 KB 连续转发不丢、不乱序（或按背压策略可控丢弃），单帧延迟 < 50 ms（本机回环）；
  3. 非法帧头被拒；
  4. 记录 build 时间、二进制约大小、启动耗时。
- **失败处置**：构建/依赖不可用或性能不达标 → relay 回退 Python（FastAPI + uvicorn + websockets），`docs/spikes/rust.md` 记录确切报错。

### G3 — PC Agent crates：Windows 采集 + SendInput 编译与自检（t4 / t14 / pc-dev）
- **通过条件**：
  1. 候选 crate 版本固定（Cargo.lock 提交）；
  2. 本机 Windows 实际运行：截取主显示器一帧并编码 JPEG（记录尺寸/耗时）；通过 `SendInput` 在安全区域完成一次鼠标移动+点击与一次文本输入；
  3. 无管理员权限下的边界记录（UIPI/UAC 观察）；
  4. 若采用 `xcap`，记录其 DXGI/GDI 行为与失败回退选项。
- **失败处置**：Rust 采集/注入 crate 无法编译或运行不达标 → PC Agent 回退 Python（Pillow + ctypes SendInput + websockets），relay 与协议 crate 不受影响。

### G4 — Android 跨语言向量一致（t3 / t9）
- **通过条件**：Kotlin `rd-protocol` 副本通过 PROTOCOL §13 全部向量（帧头 golden vector、JSON 信封、坐标映射、非法动作反例）；`BackendManager` 状态机转移表单测覆盖 ARCHITECTURE §5.5 的 6 条规则。
- **无 JDK/SDK 时**：静态校验（代码审查 + 词法检查）+ 明确标注未编译；不伪称通过。

### G5 — iOS 控制端（t2 / t7）
- **通过条件**：
  1. `clients/web` 纯函数测试 `node --test clients/web/tests` 通过；
  2. PWA 在桌面浏览器经 relay 完成配对→会话→帧显示→输入→模式切换（可用假 host / loopback relay）；
  3. `clients/ios` 提供完整 SwiftUI WKWebView 壳与 Xcode 工程文件；ATS/HTTPS 要求写入 README 与 spike；无 Xcode 则标注未编译。
- **失败处置**：WKWebView 被证明阻塞（仅真机可证）→ 保留 PWA（Safari 直接可用）作为 iOS 过渡方案，ROADMAP 原生控制器。

### G6 — TV 非 root 路径（t5 / t11）
- 按 ARCHITECTURE §5.4（2026-12-23 依 t5 反证修订）：`key_injection` 仍为 `accessibility_nodes`，协议不变；API 31+ 首选 `GLOBAL_ACTION_DPAD_*` 系统注入，API 28–30 退回节点启发式且 `keys` 不虚报 `Dpad*`；`network_adb` 不进 MVP（仅文档化人工 adb）；`takeScreenshot` 不作 `capture.backend`。

---

## 5. 后果（Consequences）

**正向**
- relay 与 PC Agent 共享一份协议校验 → 白名单/帧头不漂移；
- 单二进制 relay 便于 Docker/反代部署；PWA 同源托管简化 CSP/Origin；
- 一套 PWA 覆盖三种 controller 场景，iOS 壳极薄；
- Android 侧无跨语言桥，构建链简单（Gradle 即可）。

**代价 / 风险**
- Rust 编译时间与 Windows MSVC 链接链要求（门禁 G1/G3 验证）；依赖下载在受限网络可能慢 → 记录镜像/离线 vendoring 方案（如需）；
- 无 macOS 环境 → iOS 壳无法编译；需在真机前补齐；
- Android 无 JDK/SDK 时只能静态校验；
- PWA 在 iOS 后台会被挂起导致会话断开（心跳超时 30 s 清理 + 自动重连解决）；
- 协议需在 Rust/Kotlin/JS 三处实现 → 靠 PROTOCOL §13 向量与 QA 的 `tests/e2e/vectors/` 兜底。

---

## 6. 生效与记录方式

- 本 ADR 随 t1 产出一并通过（MVP 默认决策）。
- t14（`docs/spikes/rust.md`）、t4（`docs/spikes/pc.md`）完成后，relay-dev / pc-dev 在各自模块 README 引用门禁证据；**若门禁失败，在 `docs/spikes/rust.md` 写明确切命令与报错并启用 §7 回退，同时在 `docs/TEST_REPORT.md` 标注**。
- 任何对语言/框架的偏离（例如用 Python 实现 relay）都必须在本 ADR 末尾「修订记录」追加一条，不得只在代码里默默切换。

---

## 7. 回退方案（触发即执行，不重新讨论）

| 模块 | 触发条件 | 回退 | 影响 |
|---|---|---|---|
| relay | G1/G2 失败（无法构建、依赖不可用、性能不达标） | **Python 3.12 + FastAPI + uvicorn + `websockets`（或 `starlette` WebSocket）+ sqlite3（内置）**；目录 `relay/` 内保持 REST/WS 路径、状态机、错误码与 PROTOCOL v1 完全一致；测试命令 `python -m unittest discover -s relay/tests -v` | 协议不变；部署需 Python 运行时；`crates/rd-protocol` 仅 PC Agent 使用或 PC 同回退 |
| PC Agent | G3 失败 | **Python 3.12 + Pillow（ImageGrab、JPEG 编码）+ ctypes（SendInput / DPI）+ `websockets`**；协议字段不变；测试 `python -m unittest discover -s agents/pc/tests -v` | 需 Python 运行时；性能目标降为 ≥8 fps @960（文档记录实测） |
| Android | 无 JDK/SDK（环境限制，非设计失败） | 不回退语言；交付源码 + Gradle 配置 + 静态校验 + 未验证清单 | 真机验证延后 |
| iOS 壳 | 无 macOS | 不回退；PWA 在 Safari 可直接使用；壳代码静态交付 | 真机验证延后 |
| 共享协议 | 任一 Rust 模块回退 | 回退语言实现自己的协议校验，并跑 `tests/e2e/vectors` 全部向量 | 需 QA 向量作为真源 |

**注意**：回退是「按模块独立」的——relay 用 Python 不强迫 PC 用 Python，反之亦然；两者之间的契约只有 PROTOCOL.md。

---

## 8. 修订记录

| 日期 | 版本 | 修订 |
|---|---|---|
| 2026-12-23 | 1.0 | 初版冻结：Rust（relay/PC/共享协议）+ Kotlin（Android）+ PWA/WKWebView（iOS 控制端）；门禁 G1–G6 与回退方案 |
| 2026-12-23 | 1.1 | t15：默认端口 8787→**27183**（用户新规；`RELAY_PORT` 可覆盖）；公网接入决策见 [ADR-002](ADR-002-public-access-cloudflare-tunnel.md)（Cloudflare Tunnel，不改技术栈）；后续 ADR 编号顺延（ADR-003 P2P、ADR-004 E2E、ADR-005 文件/剪贴板/音频、ADR-006 iOS 原生控制器） |
