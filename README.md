# 远程桌面 MVP（Remote Desktop MVP）

跨平台远程桌面 MVP：**iOS 作为控制端**，远程观看并控制 **Android 手机、Android TV / Google TV 与 Windows PC**；
PC 与 Android 手机互控；PC / Android 手机可控制 TV。Android 手机与 Android TV 支持 **root / 非 root 双后端**并可切换（`auto` / `root` / `nonroot`，失败自动回退）。所有连接经 **中继（relay，默认端口 27183）** 转发，协议 v1 已冻结；公网/跨网通过 **Cloudflare Tunnel**（`cloudflared` 反向隧道，免公网 IP/端口映射，非 P2P）暴露 relay，见 [docs/DEPLOY.md](docs/DEPLOY.md) 与 [ADR-002](docs/ADR-002-public-access-cloudflare-tunnel.md)。

> 文档状态：**基线冻结 v1（2026-12-23）**。本 README 为骨架，一键启动命令、部署与演示步骤由整合里程碑（t13）补全。

---

## 1. 硬约束（先读）

| # | 约束 |
|---|---|
| 1 | **iOS 只做控制端**：第三方 iOS App 无法被远程控制，因此不提供 iOS host；iOS 端以 PWA + WKWebView 壳实现控制端 |
| 2 | **TV host 仅 Android TV / Google TV**；Tizen（三星）、webOS（LG）等非 Android TV 不在范围 |
| 3 | **PC host 仅 Windows 10 / 11**（不支持 macOS / Linux） |
| 4 | **MVP 只走中继（relay）**：双端 CGNAT 下纯 P2P 不可行；公网接入用 Cloudflare Tunnel（反向隧道，不是 P2P；relay 仍是唯一数据面）；WebRTC/P2P 列入路线图（post-MVP） |
| 5 | **root 后端只执行白名单命令**（`screencap`/`input`/`wm size`/`id`）；root 失败回退非 root；非 root = `MediaProjection` + `AccessibilityService` |
| 6 | 非回环网络必须 `https://` + `wss://`（iOS WKWebView 的 ATS 要求 TLS）；`ws://` 仅限 `localhost` 开发。公网用 Cloudflare Tunnel（或自托管 Caddy/Nginx 反代，SECURITY §4.2） |

## 2. 控制矩阵（MVP 范围）

| controller ↓ / host → | Windows PC | Android 手机 | Android TV / Google TV |
|---|---|---|---|
| iOS（PWA / WKWebView 壳） | ✅ | ✅ | ✅ |
| PC（浏览器 PWA） | — | ✅ | ✅ |
| Android 手机（浏览器 PWA） | ✅（互控） | — | ✅ |
| Android TV | ❌ | ❌ | — |

**非目标**：音频、文件传输、剪贴板、iOS host、公网 P2P/WebRTC 直连（post-MVP，见 [docs/ROADMAP.md](docs/ROADMAP.md)）、多显示器、多 controller 同控、会话恢复、录制、账号体系、MVP 内端到端加密（见 [docs/SECURITY.md](docs/SECURITY.md) §11）。

## 3. 架构一图流

```
   controller (PWA / iOS WKWebView 壳 / 浏览器)
        │  HTTPS(REST 配对) + WSS(/ws：JSON 控制 + 二进制 JPEG 帧)
        ▼
   [公网默认] Cloudflare 边缘（HTTPS/WSS，https://<tunnel-host>）⇄ cloudflared 反向隧道（出站，本机）→ 127.0.0.1:27183
   [自托管备选] Caddy/Nginx 终止 TLS → 127.0.0.1:27183
        ▼
   relay (Rust，默认 127.0.0.1:27183)：注册 · 6 位配对码 · token 鉴权 · 会话授权 · 帧/输入转发 · 心跳 · 限流 · 托管 PWA
        ▲  WSS
        ├── host: Windows PC Agent        (agents/pc)
        ├── host: Android 手机 Agent       (agents/android/phone)
        └── host: Android TV Agent         (agents/android/tv)
```

- 角色、模块边界、后端抽象（root/非 root 状态机）、目录结构：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 协议 v1（REST/WS 消息、24 字节帧头、错误码、流参数、测试向量）：[docs/PROTOCOL.md](docs/PROTOCOL.md)
- 安全模型与安全验收清单：[docs/SECURITY.md](docs/SECURITY.md)
- 技术栈 ADR（Rust / Kotlin / PWA+WKWebView，含 PoC 门禁与回退）：[docs/ADR-001-stack.md](docs/ADR-001-stack.md)
- 公网接入 ADR（Cloudflare Tunnel vs 自托管反代；P2P 边界）：[docs/ADR-002-public-access-cloudflare-tunnel.md](docs/ADR-002-public-access-cloudflare-tunnel.md)

## 4. 目录结构

```
relay/                  Rust 中继服务（设备注册、配对、会话、转发、静态托管 PWA）
crates/rd-protocol/     共享 Rust 协议库（relay 与 PC Agent 共用）
clients/web/            PWA 控制端（零构建 vanilla JS/CSS，含 node --test 测试）
clients/ios/            SwiftUI WKWebView 壳 + Xcode 工程（无 macOS 不编译，标注）
agents/pc/              Windows PC Agent（Rust 优先；Python 回退，见 ADR）
agents/android/core/    Android 共享核心库（Kotlin：协议客户端、RootBackend、NonRootBackend、BackendManager）
agents/android/phone/   Android 手机 Agent App
agents/android/tv/      Android TV Agent App（Leanback）
tests/e2e/              回环端到端与安全验收测试
experiments/            spike 最小实验（不进入发布构建）
deploy/cloudflared/     公网接入：config.yml（named ingress，占位符）· relay.env.example · start/stop-tunnel.ps1|sh · smoke/（stub + WS echo + smoke.ps1）
docs/                   架构 / 协议 / 安全 / ADR / spikes / 测试报告 / 部署
docs/spikes/            ios.md · android.md · pc.md · tv.md · rust.md
```

## 5. 快速开始（t13 完善）

> 以下为占位骨架；整合阶段（t13）填入经实测的一键命令、环境变量与 Docker 步骤。

- 启动 relay：`# TODO(t13): relay 启动命令（Rust 或 Python 回退，见 docs/ADR-001-stack.md）`
- 打开控制端：浏览器访问 `# TODO(t13): RELAY_PUBLIC_URL`
- 配对：host 启动 → 屏幕显示 6 位配对码 → controller 输入 → 会话列表点击连接
- 模式切换：controller 内选择 `auto / root / nonroot` → host 切换并回报 `mode.state`（失败回退非 root）
- 部署与公网接入：`docs/DEPLOY.md`（§2–§7 Cloudflare Tunnel：quick 演示 / named 稳定；§10 为 t13 待补）与 `docs/ADR-002-public-access-cloudflare-tunnel.md`
- 公网接入最小步骤：`deploy\cloudflared\start-tunnel.ps1 -Mode quick`（或 named）→ 设 `RELAY_PUBLIC_URL=https://<tunnel-host>`、`RELAY_BIND=127.0.0.1`、`RELAY_PORT=27183`、`RELAY_TRUST_PROXY=1` 启动 relay → 浏览器打开 `https://<tunnel-host>`；冒烟 `deploy\cloudflared\smoke\smoke.ps1 -Port 27183`（见 DEPLOY §7）
- 验证报告：`docs/TEST_REPORT.md`（t12）

### 最小使用流程（协议已冻结，t13 用真实命令替换）

1. PC / Android 手机 / Android TV 启动 host Agent → 自动 `POST /api/v1/devices/register` 获取 `device_id` + `device_token`，连接 `wss://<relay>/ws`。
2. host 点「配对新设备」→ 调 `POST /api/v1/pairing/codes` 得 6 位码（300 秒有效）→ 显示在大屏/窗口。
3. 控制端（iOS Safari/WKWebView、PC 或手机浏览器）打开 relay 首页 → 输入 6 位码 → `POST /api/v1/pairing/claim` 得 `controller_token` → 设备列表出现该 host。
4. 点击 host 连接 → `session.request` → host 接受 → 屏幕画面以 JPEG 帧推送（默认 12 fps / 长边 960）→ 触摸/鼠标/键盘/D-pad 映射为白名单输入动作。
5. TV D-pad：非 root 走 `AccessibilityService` 节点导航（可选网络 ADB 增强）；root 走 `su + input keyevent`；能力与边界见 ARCHITECTURE §5.4。
6. 控制端可发 `mode.set` 切换后端（受 host 的 `remote_switch_allowed` 约束），host 以 `mode.state` 回报生效后端与回退原因。

## 6. 安全要点（完整见 docs/SECURITY.md）

- 6 位配对码：CSPRNG、TTL 300 s、单次使用、5 次错误作废、IP 限流；配对成功即形成持久配对，可随时撤销。
- token：256-bit 随机（`rdt_` 前缀），relay 只存 SHA-256；只经 HTTPS 响应与 WS `hello` 传输，不进 URL/日志。
- 授权：relay 按配对关系 + 会话表强制路由；未配对 `FORBIDDEN`；controller 不能发帧、host 不能发输入。
- 输入：协议级白名单（坐标 `[0,1]`、枚举键码、文本上限），relay 与 host 双重校验；root 后端无通用 shell。
- 传输：生产必须 TLS（`wss://`）；WS 校验 `Origin`；PWA 有 CSP，无第三方脚本；帧不落盘。
- **MVP 不含端到端加密**：relay 可见明文帧与输入；默认公网接入（Cloudflare Tunnel）下 Cloudflare 边缘也可见明文（TLS 在边缘终止）。请仅在可信网络/自持 relay 上使用，或等 ADR-004 E2E。

## 7. 文档索引

| 文档 | 内容 |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 角色/拓扑/模块边界/root·非root 后端抽象与状态机/TV 非 root D-pad 决策/数据模型/部署/验收边界/E2E 场景/风险/Git 约定 |
| [docs/PROTOCOL.md](docs/PROTOCOL.md) | 协议 v1：REST、WS 握手与消息目录、输入白名单与键码映射、24 字节二进制帧头、状态机、心跳、流策略、错误码、限流、一致性向量 |
| [docs/SECURITY.md](docs/SECURITY.md) | 资产/威胁模型/凭据/配对/传输（含 §4.5 Cloudflare Tunnel）/授权矩阵/注入安全/数据与日志/实现卫生/安全验收清单 S-01..S-21/已知限制 |
| [docs/ADR-001-stack.md](docs/ADR-001-stack.md) | 技术栈决策与备选对比、PoC 门禁 G1–G6、回退方案 |
| [docs/ADR-002-public-access-cloudflare-tunnel.md](docs/ADR-002-public-access-cloudflare-tunnel.md) | 公网接入：Cloudflare Tunnel（quick/named）为 MVP 默认；relay 绑 127.0.0.1:27183；P2P 边界与 post-MVP；备选/回退 |
| `docs/spikes/*.md` | iOS / Android / PC / TV / Rust spike 结论（由各 spike 任务产出） |
| `docs/TEST_REPORT.md` | 端到端与安全验收报告（QA，t12） |
| [docs/DEPLOY.md](docs/DEPLOY.md) | 部署与公网接入手册（§1–§9：形态/cloudflared 安装/relay 环境变量/quick 与 named 启动/安全运维/验证/排障/本机验证记录；§10 由 t13 补一键命令与容器） |
| [docs/ROADMAP.md](docs/ROADMAP.md) | MVP 里程碑与 post-MVP 候选（P1 WebRTC P2P/ADR-003、P2 E2E/ADR-004 等） |
| `docs/GITHUB.md` | GitHub 推送与凭据规则（t13） |

## 8. 状态与里程碑

| 里程碑 | 产出 | 状态 |
|---|---|---|
| M0 架构与协议冻结 | 本基线 4 篇文档 + README | ✅ 冻结 v1（t1） |
| M0+ 集成文档 | ADR-002 公网接入、DEPLOY v1、ROADMAP v1、安全 §4.5/S-21 | ✅ v1（t15，2026-12-23）；默认端口统一 27183 |
| M1 Spikes | iOS / Android / PC / TV / Rust 验证报告与实验 | ⏳ t2–t5, t14 |
| M2 实现 | relay、PWA+iOS 壳、PC Agent、Android core/phone/tv | ⏳ t6–t11 |
| M3 验收 | E2E + 安全验收 + `docs/TEST_REPORT.md` | ⏳ t12 |
| M4 整合交付 | README 完善、DEPLOY/ROADMAP/GITHUB、CI、docker-compose、清理 | ⏳ t13 |

## 9. Git 约定

- 主分支 `main`；每个里程碑形成清晰 commit。
- **禁止提交**：`.agent-teams/`、密钥与本地配置（`.env`、`*.pem`、`*.key`、`*.p12`、`*.keystore`、`*.jks`）、`target/`、构建产物（`build/`、`dist/`、`out/`、`*.apk`、`*.aab`、`DerivedData/`）、运行时数据（`data/`、`runtime/`、`logs/`、`*.db*`）、`node_modules/`、`.gradle/`、`local.properties`。
- `.env.example` 只放占位值；提交前 `git status --short` 自查。
- 远端仓库 URL 与推送凭据由用户后续提供，**不得写入仓库或脚本**；步骤与 Secrets 规则见 `docs/GITHUB.md`（t13）。
