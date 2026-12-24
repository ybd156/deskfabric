# 远程桌面 MVP（Remote Desktop MVP）

跨平台远程桌面 MVP：**iOS 作为控制端**，远程观看并控制 **Android 手机、Android TV / Google TV 与 Windows PC**；
PC 与 Android 手机互控；PC / Android 手机可控制 TV。Android 手机与 Android TV 支持 **root / 非 root 双后端**并可切换（`auto` / `root` / `nonroot`，失败自动回退）。所有连接经 **中继（relay，默认端口 27183）** 转发，协议 v1 已冻结；**四端客户端默认内置公网中继 `https://relay.683868.xyz`（装机即用，无需填写地址，自建可在 App「高级设置」里改）**；也可用 **Cloudflare Tunnel**（`cloudflared` 反向隧道，免公网 IP/端口映射，非 P2P）或自托管反代暴露自己的 relay，见 [docs/DEPLOY.md](docs/DEPLOY.md) 与 [ADR-002](docs/ADR-002-public-access-cloudflare-tunnel.md)。

**四端原生客户端（2026-12-23 晚）**：除 PWA 外，iOS、Android 手机、Android TV、Windows PC 均提供原生控制端——iOS SwiftUI、Android Kotlin（core/phone/tv）、Windows Rust + egui（`rd-pc-client`，同时可作本机被控端）。设计见 [ADR-003](docs/ADR-003-native-clients.md)。

> 文档状态：**v0.6.0 · 四端原生客户端（2026-12-23）**。本 README 的命令均已在本机实测（Windows 10/11 + Node 24 + Rust 1.100）；未在本机实测的项（Android 真机、iOS 真机、Docker 镜像构建、Cloudflare named tunnel）在对应位置明确标注。

---

## 1. 硬约束（先读）

| # | 约束 |
|---|---|
| 1 | **iOS 只做控制端**：第三方 iOS App 无法被远程控制，因此不提供 iOS host；iOS 控制端为原生 SwiftUI App（`clients/ios`，替代旧 WKWebView 壳），PWA 仍可在 Safari 使用 |
| 2 | **TV host 仅 Android TV / Google TV**；Tizen（三星）、webOS（LG）等非 Android TV 不在范围 |
| 3 | **PC host 仅 Windows 10 / 11**（不支持 macOS / Linux） |
| 4 | **MVP 只走中继（relay）**：双端 CGNAT 下纯 P2P 不可行；公网接入用 Cloudflare Tunnel（反向隧道，不是 P2P；relay 仍是唯一数据面）；WebRTC/P2P 列入路线图（post-MVP） |
| 5 | **root 后端只执行白名单命令**（`screencap`/`input`/`wm size`/`id`）；root 失败回退非 root；非 root = `MediaProjection` + `AccessibilityService` |
| 6 | 非回环网络必须 `https://` + `wss://`（iOS ATS 要求 TLS，Debug 下允许本机/局域网 http）；`ws://` 仅限本机开发。公网用 Cloudflare Tunnel（或自托管 Caddy/Nginx 反代，SECURITY §4.2） |

## 2. 控制矩阵（MVP 范围）

| controller ↓ / host → | Windows PC | Android 手机 | Android TV / Google TV |
|---|---|---|---|
| iOS（原生 SwiftUI / PWA） | ✅ | ✅ | ✅ |
| PC（原生 rd-pc-client / 浏览器 PWA） | — | ✅ | ✅ |
| Android 手机（原生 / 浏览器 PWA） | ✅（互控） | — | ✅ |
| Android TV | ❌ | ❌ | — |

**非目标**：音频、文件传输、剪贴板、iOS host、公网 P2P/WebRTC 直连（post-MVP，见 [docs/ROADMAP.md](docs/ROADMAP.md)）、多显示器、多 controller 同控、会话恢复、录制、账号体系、MVP 内端到端加密（见 [docs/SECURITY.md](docs/SECURITY.md) §11）。

## 3. 架构一图流

```
   controller (iOS SwiftUI · Android 原生 · PC rd-pc-client · PWA/浏览器)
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
- 技术栈 ADR（Rust / Kotlin / SwiftUI / PWA；不使用 Python）：[docs/ADR-001-stack.md](docs/ADR-001-stack.md)
- 公网接入 ADR（Cloudflare Tunnel vs 自托管反代；P2P 边界）：[docs/ADR-002-public-access-cloudflare-tunnel.md](docs/ADR-002-public-access-cloudflare-tunnel.md)
- 原生客户端 ADR（四端原生控制端、统一协议层、PWA 保留）：[docs/ADR-003-native-clients.md](docs/ADR-003-native-clients.md)

## 4. 目录结构

```
relay/                  Rust 中继服务（设备注册、配对、会话、转发、静态托管 PWA）
crates/rd-protocol/     共享 Rust 协议库（relay 与 PC Agent 共用）
clients/web/            PWA 控制端（零构建 vanilla JS/CSS，含 node --test 测试）
clients/ios/            iOS 原生 SwiftUI 控制端（XcodeGen 工程 + 单测量测 + check-static）
agents/pc/              Windows PC Agent + rd-pc-client egui GUI（本机被控 + 远程控制）
agents/android/core/    Android 共享核心库（Kotlin：协议客户端、RootBackend、NonRootBackend、BackendManager）
agents/android/core/controller/  Android 原生控制端核心（ControllerClient / Rest / 凭据 / 输入限流）
agents/android/phone/   Android 手机 Agent App + 原生控制界面（ControllerActivity）
agents/android/tv/      Android TV Agent App（Leanback）+ TV 控制界面（control/TvControlActivity）
tests/e2e/              回环端到端与安全验收测试
experiments/            spike 最小实验（不进入发布构建）
scripts/                一键启动与验证：start-relay.ps1|sh · demo.ps1 · verify.ps1|sh
deploy/cloudflared/     公网接入：config.yml（named ingress，占位符）· relay.env.example · start/stop-tunnel.ps1|sh · smoke/（stub + WS echo + smoke.ps1）
deploy/docker/          relay 容器镜像 Dockerfile（docker-compose.yml 在仓库根）
.github/workflows/      CI：ci.yml（rust / node+e2e / windows pc agent / docker）· native-build.yml（Android APK / iOS 模拟器构建+单测 / Windows release）
docs/                   架构 / 协议 / 安全 / ADR / spikes / 测试报告 / 部署
docs/spikes/            ios.md · android.md · pc.md · tv.md · rust.md
```

## 5. 快速开始

### 5.1 环境要求

| 组件 | 需要 | 说明 |
|---|---|---|
| OS | Windows 10 / 11 | PC host 与 `scripts/*.ps1` 在 Windows 上实测；relay 为跨平台 Rust，可在 Linux/macOS 构建运行（`scripts/start-relay.sh`、`scripts/verify.sh` 已提供，未在本机实测） |
| Node.js | ≥ 22 | web 单测与 E2E 使用内置 `WebSocket` / `node --test`（本机 v24.21.0）；零 npm 依赖，无需 `npm install` |
| Rust | stable | 本机 rustc/cargo 1.100.1；cargo 不在 PATH 时脚本会自动查找 `%USERPROFILE%\.cargo\bin\cargo.exe` |
| PowerShell | 7+ | `scripts/*.ps1` 需 `#requires -Version 7.0` |
| 可选 | Docker（compose v2）、cloudflared、JDK 17 + Android SDK、macOS + Xcode | 分别用于容器、公网隧道、Android 构建、iOS 壳编译（见对应 README） |

### 5.2 一键本机演示（Windows，实测）

```powershell
pwsh -NoProfile -File scripts/demo.ps1 -WithPcAgent
```

依次完成：后台启动 relay（`http://127.0.0.1:27183`，托管 PWA + `/api/v1` + `/ws`）→ 启动 Windows PC Agent 并打印 6 位配对码（300 秒有效）→ 打开浏览器 PWA。`-NoBrowser` 不弹浏览器，`-DebugBuild` 用 debug 版 relay，`-Stop` 停止 relay 与 PC Agent。

实测输出（本机，2026-12-23）：relay `started pid=... (health http://127.0.0.1:27183/healthz OK)`；PC Agent `pid=...`；`配对码: 618931`；relay 审计日志出现 `register` / `ws_auth_ok` / `pair_code_create`（`data/relay.log`）。

### 5.3 分步启动（每步可独立运行）

**relay**（默认 `127.0.0.1:27183`；首次启动会 `cargo build --release`，约 1–2 分钟）：

```powershell
pwsh -NoProfile -File scripts/start-relay.ps1 -Background      # 后台；前台去掉 -Background
Invoke-WebRequest http://127.0.0.1:27183/healthz -UseBasicParsing   # → {"status":"ok","proto":1,...}
pwsh -NoProfile -File scripts/start-relay.ps1 -Stop            # 停止
# 等价手工命令：cargo run --manifest-path relay/Cargo.toml --release
# Linux/macOS：scripts/start-relay.sh --background / --stop
```

常用参数：`-Port 27183`、`-Bind 127.0.0.1`、`-PublicUrl https://relay.example.com`、`-EnvFile relay\.env`、`-DebugBuild`、`-NoBuild`。环境变量优先级：进程 env > `relay/.env`（其次 `deploy/cloudflared/.env`）> 脚本默认值；全部变量见 [docs/DEPLOY.md §4](docs/DEPLOY.md)。

**Windows PC host**（默认中继已是 `https://relay.683868.xyz`，可省略 `--relay`；本地开发再显式指定）：

```powershell
cargo build --release --manifest-path agents/pc/Cargo.toml
agents\pc\target\release\rd-pc-agent.exe run --name "My PC"
agents\pc\target\release\rd-pc-agent.exe run --relay http://127.0.0.1:27183 --name "My PC"   # 本地开发
agents\pc\target\release\rd-pc-agent.exe pair code      # 打印 6 位配对码
agents\pc\target\release\rd-pc-agent.exe pairings       # 已配对控制端；unpair <ctl_id> 撤销
```

**Android 手机 host**：构建 `agents/android/phone` → `adb install -r phone-debug.apk` → 打开 App（中继地址已预填 `https://relay.683868.xyz`，无需修改）→ 注册 → 授予 MediaProjection / 无障碍 / 通知权限 → 「配对新设备」显示 6 位码或二维码。详见 [agents/android/phone/README.md](agents/android/phone/README.md)（需 JDK 17 + Android SDK；中文路径下 Gradle 需 ASCII junction 或 `-Dfile.encoding=GBK`）。

**Android TV host**：同构建 `agents/android/tv`（Leanback）→ `adb install` → 遥控器/DPAD 完成配对与权限。详见 [agents/android/tv/README.md](agents/android/tv/README.md)。

**控制端（iOS / PC / Android / 浏览器）**：原生客户端装好即用，默认连 `https://relay.683868.xyz`，输入 host 屏幕上显示的 6 位配对码即可；浏览器打开 `https://relay.683868.xyz` 即 PWA。本地开发才需要 `http://127.0.0.1:27183`。iOS 见 [clients/ios/README.md](clients/ios/README.md)。

### 5.4 配对与会话（所有 host 通用）

1. host 生成 6 位配对码（`POST /api/v1/pairing/codes`，TTL 300 s，一次性）并显示在窗口/屏幕。
2. 控制端在 PWA 输入配对码（`POST /api/v1/pairing/claim`）→ 设备列表出现该 host；配对关系持久化，可在两端撤销。
3. 点击 host 连接 → `session.request` → host 接受 → JPEG 帧推送（默认 12 fps / 长边 960；可选 low / balanced / high）。
4. 输入：触摸/鼠标/滚轮/软键盘/修饰键/方向键 → 白名单 `input` 动作；只观看会话由 host 能力决定。
5. 模式切换：控制端选 `auto / root / nonroot` → host 以 `mode.state` 回报生效后端与回退原因（非 root 为 MediaProjection + AccessibilityService；root 仅白名单命令；失败自动回退非 root）。TV D-pad：非 root 在 API 31+ 走 `AccessibilityService.performGlobalAction`，API 28–30 仅焦点节点点击回退，root 走 `su + input keyevent`（见 ARCHITECTURE §5.4）。

### 5.5 公网接入（Cloudflare Tunnel，非 P2P）

```powershell
# 1) 起 quick tunnel（免账号；记下输出的 PUBLIC_URL；本网络可能 429，见 DEPLOY §9）
deploy\cloudflared\start-tunnel.ps1 -Mode quick -RelayPort 27183
# 2) 以该 URL 启动 relay（RELAY_TRUST_PROXY=1 只在绑定 127.0.0.1 时使用）
$env:RELAY_TRUST_PROXY = '1'
pwsh -NoProfile -File scripts/start-relay.ps1 -Background -PublicUrl https://<随机>.trycloudflare.com
# 3) 验证：GET https://<tunnel-host>/healthz → 200；浏览器打开该 URL
# 4) 停止：pwsh -File scripts/start-relay.ps1 -Stop ; deploy\cloudflared\stop-tunnel.ps1
```

稳定演示用 named tunnel（需 Cloudflare 账号 + 域名，见 [docs/DEPLOY.md §5.2](docs/DEPLOY.md)）；自托管 Caddy/Nginx 反代示例见 [docs/DEPLOY.md §10.2](docs/DEPLOY.md)。

### 5.6 Docker（relay 容器）

```bash
docker compose up -d --build      # 构建 deploy/docker/relay.Dockerfile 并启动；宿主端口仅 127.0.0.1:27183
docker compose ps                 # healthy = /healthz 200
docker compose logs -f relay
docker compose down               # 数据保留在命名卷 rd-relay-data
```

根目录 `.env`（可选，compose 自动读取）覆盖 `RELAY_PUBLIC_URL` / `RELAY_TRUST_PROXY` / `RELAY_ENROLL_SECRET` 等；compose 文件已通过 `docker compose config -q` 校验（`name: remote-desktop` 显式指定，避免中文目录名导致项目名为空）。**本机 Docker daemon 未运行，镜像构建未实测**；CI 的 `docker` job 会构建镜像并做 `/healthz` + 首页冒烟。

### 5.7 一键验证（与 CI 对齐）

```powershell
pwsh -NoProfile -File scripts/verify.ps1          # 可加 -SkipE2E / -SkipPc / -SkipCargo
```

依次运行：`rd-protocol` 测试 → `relay` 测试 → PC Agent 单测（Windows）→ web 单测 → iOS 静态检查 → Android 静态检查 → relay debug 构建 → E2E（真实 relay + Node 控制端/host 模拟）。CI（[.github/workflows/ci.yml](.github/workflows/ci.yml)）按同一矩阵分 4 个 job 运行。验收结果见 [docs/TEST_REPORT.md](docs/TEST_REPORT.md)。

### 5.8 默认公网中继 relay.683868.xyz（装机即用，推荐）

不想自己部署：**只装 App，其它都在 App 里完成**——不装 Tailscale/cloudflared，不用填地址。

| 端 | 安装 | 默认中继 |
|---|---|---|
| Android 手机 host（被控 + 控制） | `phone-debug.apk`（CI 产物） | `https://relay.683868.xyz`（`BuildConfig.RD_RELAY_URL`） |
| Android TV host（被控） | `tv-debug.apk`（CI 产物） | `https://relay.683868.xyz` |
| Windows PC（被控 + 控制） | `rd-pc-client.exe` + `rd-pc-agent.exe` | `https://relay.683868.xyz`（`RDPC_RELAY_URL` 可覆盖） |
| iOS 控制端 | 自行编译 `clients/ios`（Xcode，免费账号 7 天签名） | `https://relay.683868.xyz`（`Info.plist` `RelayPublicURL`） |
| 浏览器 PWA | 直接打开 `https://relay.683868.xyz` | 同源 |

步骤：**每个端都先登录同一个中继账号**（在 App 内注册/登录，用户名 + 密码；如果服务器设了邀请码就再填邀请码）→ host 装好 App → 授予录屏/无障碍权限 → 点「配对新设备」得到 6 位码（或二维码）→ 控制端 App 输入这 6 位码 → 选中主机 → 连接。
中继账号（2026-12-24 起默认开启）：电脑/手机/电视注册到同一账号名下，配对码只能被该账号的其它设备领取；退出登录不影响已配对关系，但未登录不能注册设备或领取配对码。详见 [docs/PROTOCOL.md §4.7](docs/PROTOCOL.md)。
自建/局域网调试：在 App 的「高级设置（自建中继）」里改地址即可（iOS/PC 高级区、Android 的 relay 输入框）。
中继部署与运维（systemd + OpenResty 反代、证书、升级）见 [docs/DEPLOY.md §11](docs/DEPLOY.md)。

## 6. 安全要点（完整见 docs/SECURITY.md）

- 中继账号：密码 Argon2id 哈希；会话令牌 `rdu_...` 只存 SHA-256、默认 30 天；注册/登录每 IP 20 次/分钟；建议公网部署设置 `RELAY_SIGNUP_CODE` 邀请码（或 `RELAY_ALLOW_REGISTRATION=0` 关闭自助注册）。
- 6 位配对码：CSPRNG、TTL 300 s、单次使用、5 次错误作废、IP 限流；仅本账号名下 host 的码可被领取；配对成功即形成持久配对，可随时撤销。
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
| [docs/DEPLOY.md](docs/DEPLOY.md) | 部署与公网接入手册（§1–§9：形态/cloudflared 安装/relay 环境变量/quick 与 named 启动/安全运维/验证/排障/本机验证记录；§10 一键启动脚本、Docker、Caddy/Nginx 反代、端口与防火墙） |
| [docs/ROADMAP.md](docs/ROADMAP.md) | MVP 里程碑与 post-MVP 候选（P1 WebRTC P2P/ADR-003、P2 E2E/ADR-004 等） |
| [docs/GITHUB.md](docs/GITHUB.md) | 仓库 URL、创建/关联/推送步骤、凭据与 Secrets 规则、禁止提交项、CI 对应关系 |

## 8. 状态与里程碑

| 里程碑 | 产出 | 状态 |
|---|---|---|
| M0 架构与协议冻结 | 本基线 4 篇文档 + README | ✅ 冻结 v1（t1） |
| M0+ 集成文档 | ADR-002 公网接入、DEPLOY v1、ROADMAP v1、安全 §4.5/S-21 | ✅ v1（t15，2026-12-23）；默认端口统一 27183 |
| M1 Spikes | iOS / Android / PC / TV / Rust 验证报告与实验 | ✅ 完成（t2–t5, t14）；未验证项见 `docs/spikes/*.md` 与 TEST_REPORT §6 |
| M2 实现 | relay、PWA+iOS 壳、PC Agent、Android core/phone/tv | ✅ 完成（t6–t11）；iOS 壳未编译（无 macOS）、Android 未真机验证 |
| M3 验收 | E2E + 安全验收 + `docs/TEST_REPORT.md` | ✅ 完成（t12）：22 用例 21 PASS / 0 FAIL / 1 SKIP（E2E-07 配对码过期） |
| M4 整合交付 | README、DEPLOY/ROADMAP/GITHUB、CI、docker-compose、脚本、清理 | ✅ 完成（t13）；Docker 镜像构建、named tunnel、真机/编译项未在本机实测（见 §5、TEST_REPORT §6） |

## 9. Git 约定

- 主分支 `main`；每个里程碑形成清晰 commit。
- **禁止提交**：`.agent-teams/`、密钥与本地配置（`.env`、`*.pem`、`*.key`、`*.p12`、`*.keystore`、`*.jks`）、`target/`、构建产物（`build/`、`dist/`、`out/`、`*.apk`、`*.aab`、`DerivedData/`）、运行时数据（`data/`、`runtime/`、`logs/`、`*.db*`）、`node_modules/`、`.gradle/`、`local.properties`。
- `.env.example` 只放占位值；提交前 `git status --short` 自查。
- 当前 `origin` = `https://github.com/ybd156/deskfabric.git`（主分支 `main`）；推送凭据只在本地，**不得写入仓库或脚本**。推送步骤、Secrets 规则、禁止提交项与 CI 对应关系见 [docs/GITHUB.md](docs/GITHUB.md)。
