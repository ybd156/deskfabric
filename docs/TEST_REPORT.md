# 测试报告 — 远程桌面 MVP 端到端与安全验收（t12）

- 版本基线：`docs/PROTOCOL.md` **v1.2**（proto 仍 1，无线上格式变化；commit `1acae30`）、`docs/SECURITY.md`
- 报告时间：2026-12-23
- 执行人：qa（测试与安全验收工程师，t12 委派任务）
- 被测物：`relay/`（Rust 中继，`relay/target/debug/relay.exe`，2026-12-23 **15:40:14** 自提交 `6149b62` 重建，见 §8 复测记录）、`clients/web`（PWA 静态壳 + 单元测试）、`agents/pc`（`rd-pc-agent.exe` release，2026-12-23 15:34:30 构建）、`agents/android`（`:core` / `:phone` / `:tv` Kotlin 单测，QA 复跑）、`clients/ios`（静态检查；未编译）
- 测试资产：`tests/e2e/`（黑盒假 host / 假 controller 客户端、帧向量、假中继、逐用例独立 relay 进程）

## 1. 结论摘要

| 测试面 | 结果 |
| --- | --- |
| `tests/e2e` 真 relay 端到端（22 个用例，含假 Android 手机 / TV 多平台 host） | **21 PASS / 0 FAIL / 1 SKIP**（2026-12-23 16:16 全量，`tests/e2e/reports/full-run-2026-12-23.json`） |
| `agents/pc` 真 `rd-pc-agent.exe` + 真 relay 端到端 | **22/22 检查 PASS**（16:14 复跑） |
| `clients/web` 单元测试（`node --test "clients/web/tests/*.test.mjs"`） | **49/49 PASS**（16:14 复跑） |
| `relay` 自带集成测试（`cargo test --offline`） | **29/29 PASS**（16:16 复跑） |
| `agents/pc` 库单元测试（`cargo test --offline --lib`） | **48/48 PASS**（16:14 复跑） |
| `agents/android` 单元测试（QA 用 ASCII junction 复跑 `:core` / `:phone` / `:tv`） | **125/125 PASS**（core 78、phone 18、tv 29；16:10） |
| `clients/ios` 静态检查（`node clients/ios/scripts/check-static.mjs`） | **15/15 PASS**（16:14；仅静态，未编译/未运行） |
| 缺少真机/模拟器而未验证 | Android 手机 / Android TV Agent 真机行为（MediaProjection、AccessibilityService、su、前台服务）、iOS 编译与运行、真实浏览器 UI 交互、配对码过期（E2E-07 SKIP） |

**准出判断**：协议冻结范围内、可由本机（Windows + Node + Rust + JDK/Gradle/Android SDK 工具链）验证的中继、PC Agent、Web 客户端与 Android 共享核心/手机/TV 的**单元与协议层**链路**全部实测通过**；发现并处置了 1 个中继缺陷（>1 MiB 帧未发 close 1009，已由 relay-dev 修复并复测通过），t12 终验未发现新的阻塞缺陷。Android/iOS/TV **真机链路**（采集、注入、root/非 root 实际切换、前台服务、iOS 构建）属于未验证项，不能以本报告作为已验收依据。

## 2. 环境与方法

- 主机：Windows（`win32 x64`），Node.js **v24.21.0**，cargo 1.100.1（`C:\Users\Z\.cargo\bin\cargo.exe`，不在默认 PATH，需自行加入）。Android 单测另用 `D:\AItool\jdk17`（OpenJDK 17.0.21.1）、`D:\AItool\android-sdk`、`D:\AItool\gradle-8.14.6`（均不在默认 PATH / 环境变量中，需显式指定）。
- 方法：**黑盒**。每个用例由 `tests/e2e/lib/relay.mjs` 启动一个**全新**的 `relay.exe` 子进程（临时目录、全新 SQLite、全新限流计数），用例通过 `tests/e2e/lib/wsraw.mjs`（原生 WebSocket 客户端，可精确控制帧/时序/非法输入）与 `tests/e2e/lib/api.mjs` 扮演 host 与 controller。**不 mock relay**。
- 帧向量：`tests/e2e/vectors/frames.json`（v1.1 勘误：`jpeg_bytes` 为 u32 BE 偏移 20..23；golden 完整帧 `5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9`；正向边界 65536 / 102400 / 524264；反例与 524289 超限见 §13）。
- 假中继 `tests/e2e/mock/mock-relay.mjs`：仅用于校验用例自身的判别力（在无 `relay.exe` 时验证用例能跑通并会变红），不作为验收证据。

### 2.1 运行命令

```powershell
# 全量（每个用例独立 relay）
node tests/e2e/run.mjs
# 只跑指定用例
node tests/e2e/run.mjs --only E2E-12,E2E-16,E2E-22
# 列出用例
node tests/e2e/run.mjs --list
# 报告输出
tests/e2e/reports/last-run.json            # 每次覆盖
tests/e2e/reports/full-run-2026-12-23.json # 本次归档
```

```powershell
# 重建 relay（cargo 不在默认 PATH）
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
cd relay; cargo build; cargo test

# PC Agent 端到端（会短暂移动鼠标指针，不注入点击/按键）
cd agents/pc; cargo build --release
cd ../..
$env:RDPC_AGENT_EXE = "$PWD\agents\pc\target\release\rd-pc-agent.exe"
node agents/pc/tests/e2e_with_relay.mjs

# Web 客户端单元测试
node --test "clients/web/tests/*.test.mjs"

# PC Agent 库单元测试
cd agents/pc; cargo test --offline --lib

# iOS 壳静态检查（不编译）
node clients/ios/scripts/check-static.mjs

# Android 单测（工作区路径含中文，需 ASCII 目录联接 + GBK jvmargs + --offline；每个模块单独 --rerun）
cmd /c mklink /J C:\Users\Z\AppData\Local\Temp\rd-android "D:\Documents\远程桌面\agents\android"
$env:JAVA_HOME = "D:\AItool\jdk17"; $env:ANDROID_HOME = "D:\AItool\android-sdk"; $env:ANDROID_SDK_ROOT = "D:\AItool\android-sdk"
D:\AItool\gradle-8.14.6\bin\gradle.bat -p C:\Users\Z\AppData\Local\Temp\rd-android :core:testDebugUnitTest --rerun --offline "-Dorg.gradle.jvmargs=-Xmx2g -Dfile.encoding=GBK"
# 对 :phone / :tv 重复（逐模块单独调用；一次调用多个模块时 --rerun 只作用于最后一个任务）
```

## 3. 用例清单与结果

| ID | 主题 | 结果 |
| --- | --- | --- |
| E2E-01 | 注册 → 配对码 → claim → 配对列表 online 状态 | PASS |
| E2E-01b | 配对码：创建限速 1/5s、新码作废旧码、旧码 claim 失败 | PASS |
| E2E-02 | 会话建立 + 6 帧转发（含 512 KiB 边界）+ 帧头字段正确 + 关闭 | PASS |
| E2E-03 | §6 全部合法动作（含边界值）原样转发到 host | PASS |
| E2E-04 | `mode.state` 转发 / `mode.get` / `mode.set` 应答 / `active=none` → `backend_lost` | PASS |
| E2E-05 | `stream.configure` 合法转发 / 越界 → `INVALID_REQUEST`（不转发）→ host `stream.state` 广播；第 6 次/秒 `RATE_LIMITED` | PASS |
| E2E-06 | 两端断线分别通知对方 + `HOST_OFFLINE` + 重连重开会话 | PASS |
| E2E-07 | 配对码过期 → `410 PAIR_CODE_EXPIRED` | **SKIP**（见 §4.1） |
| E2E-10 | 未配对 `session.request` → `FORBIDDEN` 且 host 无 invite；不存在的 host_device_id 同样 `FORBIDDEN` | PASS |
| E2E-11 | 两会话并行隔离：帧/输入/关闭均不可跨会话；非成员引用 session_id → `FORBIDDEN` / close 4006 | PASS |
| E2E-12 | REST/WS 鉴权失败路径 + 角色/身份/platform/proto 校验 + token 轮换失效（close 4002/4001/4005/4003） | PASS |
| E2E-13 | 5 次错误尝试后正确码也 `429 PAIR_ATTEMPTS_EXCEEDED`；新码冷却后可用 | PASS |
| E2E-14 | controller 发二进制帧 → error `FORBIDDEN` + close 4006（会话外/会话内） | PASS |
| E2E-15 | 非法帧向量逐个 → `INVALID_FRAME`（不转发）；累计 10 个/10s → close 4003；>512 KiB → `FRAME_TOO_LARGE` + close 4009 | PASS |
| E2E-16 | 文本 65536B 合法 / 65537B → `PAYLOAD_TOO_LARGE`；二进制 1 MiB+1 → 连接关闭（1009/1006）不转发；600000B 与恰好 1048576B → `FRAME_TOO_LARGE` + close 4009 | PASS |
| E2E-17 | 持续超速输入（~140/s 共 8s）→ `RATE_LIMITED` 错误 + close 4004 | PASS |
| E2E-18 | 同身份新连接顶替旧连接 → 旧 close 4011；新连接可开会话 | PASS |
| E2E-19 | host/controller 双向撤销配对：活跃会话关闭 `rejected`/`unpaired` + 后续 `FORBIDDEN` + 列表清空 + 404 | PASS |
| E2E-20 | 日志/响应/DB（除设计内的 pair_codes 明文码）不含完整 token、配对码明文、输入文本明文 | PASS |
| E2E-21 | `remote_switch_allowed=false` → `mode.set` `FORBIDDEN`；21 个非法动作 → `INVALID_ACTION` 不转发；合法 input 仍转发 | PASS |
| E2E-22 | relay 托管的 PWA 静态壳可加载 + 安全响应头（CSP/nosniff/X-Frame-Options 等）+ 路径穿越防护 + 未鉴权 401 | PASS |
| E2E-23 | 假 Android 手机 / 假 Android TV host：平台枚举与配对列表、跨平台越权 `FORBIDDEN`、root↔nonroot 状态机（`mode.get/set/state`、回退 `root_not_granted`、`backend_lost`）、仅观看能力（`pointer=[] keys=[] key_injection=none text=none`）、`remote_switch_allowed=false` 时 relay 拒绝 `mode.set` 且不转发、清理后可重开 | PASS |

最终全量运行时间 2026-12-23 **16:16**（`relay.exe` 15:40:14 自提交 `6149b62` 构建；15:45:25 的上一轮为 20 PASS / 0 FAIL / 1 SKIP，不含 E2E-23；本轮新增 E2E-23 后为 21 PASS / 0 FAIL / 1 SKIP）。

## 4. 已实测 PASS 项的证据要点

### 4.1 配对与凭据（E2E-01 / 01b / 13 / 19）
- 注册 → host 生成 6 位码 → controller `claim` → 配对列表 `online` 状态流转正确；`claim` 后 host 侧 token/identity 鉴权可用。
- 配对码生命周期：创建限速 1 次/5s；host 生成新码后旧码立即作废（旧码 claim 返回 4xx，未建立配对）。
- 错误尝试：连续 5 次错误后，**正确码**也返回 `429 PAIR_ATTEMPTS_EXCEEDED`；冷却后新码可用（E2E-13）。
- 撤销：host 与 controller 双向 `DELETE` 配对均生效；活跃会话收到 `session.closed`（`rejected` / `unpaired`），后续 `session.request` → `FORBIDDEN`，配对列表清空，重复撤销 → 404（E2E-19）。
- **未验证**：配对码 300s 过期（E2E-07 SKIP）。relay 固定 TTL 300s，无 `RELAY_PAIR_TTL_S` 之类的可注入测试开关（尝试设置无效），无法在合理时间内实测；过期逻辑由 relay 自带单测覆盖，**E2E 层未实测**。

### 4.2 鉴权与握手（E2E-12，按 PROTOCOL v1.2 §2.2/§5.1/§10.1 判定顺序）
- REST：无 token / 错误 token / 角色不符 → 401/403 且错误体为协议 `error.code`；host token 轮换后旧 token 立即失效。
- WS 首条消息判定顺序逐条实测：
  1. 首帧为**二进制** → close 4001；
  2. 首帧文本 > 64 KiB → close 4001；
  3. 信封非法（非法 JSON、`{}` 缺 `type`、字段类型错）→ close **4003** `PROTOCOL_ERROR`；
  4. 信封合法但 `type` ≠ `hello`（`{type:"register"}`）→ close 4001；
  5. 5 s 内未发 hello → close 4001。
- hello 字段校验：`proto` ≠ 1 → 4005；身份/角色不匹配 → 4002；同一 token 重复登录/被顶替 → 4011（E2E-18）。
- 连接内其余错误码：4001/4002/4003/4005 均已实测触发。

### 4.3 会话隔离（E2E-10 / 11 / 14 / 18）
- 未配对 controller 的 `session.request` → `FORBIDDEN`，host 端无 `session.invite` 下发（E2E-10）。
- 两个并行会话（A、B）：A 的帧/输入不会到达 B 的 host/controller；非成员引用对方 `session_id` 发消息 → error `FORBIDDEN` 并 close 4006；跨会话关闭被拒绝（E2E-11）。
- controller 发送二进制帧 → error `FORBIDDEN` + close 4006（会话外与会话内均如此）（E2E-14）。
- 同身份新连接顶替旧连接：旧连接 close 4011，新连接可正常开会话（E2E-18）。

### 4.4 断线清理与会话生命周期（E2E-06 / 19）
- host 断线：controller 收到 `session.closed`（`host_disconnected`），重连后重新 `session.request` 可开新会话；controller 断线同理通知 host。
- 配对撤销导致的会话关闭、`HOST_OFFLINE` 错误码均实测。

### 4.5 二进制帧格式与非法帧（E2E-02 / 15 / 16）
- golden 帧与边界帧（`jpeg_bytes` = 65536 / 102400 / 524264，总长 65560 / 102424 / 524288）全部原样转发到 controller，帧头字段（magic/version/flags/seq/ts/size/`jpeg_bytes`）逐字段校验通过（E2E-02）。
- 非法帧向量逐个注入 → error `INVALID_FRAME`（`retryable=true`），**不转发**；累计 10 个/10s → close 4003；>512 KiB → `FRAME_TOO_LARGE` + close 4009（E2E-15）。覆盖：magic 错误、version=02、flags=02、`jpeg_bytes=0`、`jpeg_bytes` 与长度不符（`0000000D` 而载荷 12B；`00010000` 而总长 36）、缺 FFD9、总长 24。
- 控制消息大小：65536B 合法（relay 重新序列化后转发，按字段断言）；65537B → error `PAYLOAD_TOO_LARGE` 且不转发；二进制 >1 MiB → 连接被关闭（close ∈ {1009, 1006} 或传输层重置）且不转发；512 KiB < len ≤ 1 MiB（600000B 与**恰好 1048576B**）→ error `FRAME_TOO_LARGE` + close 4009（E2E-16；1 MiB 边界归属 4009 区间见 PROTOCOL §7.6/§10.1）。
- 注：转发语义按 v1.2 —— relay 重新序列化并补 `ts`（relay 毫秒）与 `session_id`，`type/id/payload` 原样；转发后字节长度可大于入站（65536 → 65555），用例一律按解析后字段断言。

### 4.6 输入动作与 root / 非 root 模式（E2E-03 / 04 / 21）
- PROTOCOL §6 全部合法动作（含坐标/键码边界值）经 relay 原样转发到 host；21 个非法动作 → `INVALID_ACTION` 不转发（E2E-03 / 21）。
- `mode.get` → `mode.state`（`active` / `root_available` / `remote_switch_allowed`）转发；`mode.set` 合法 → relay 应答并转发；host 处于 `active=none` 时输入触发 `backend_lost`（E2E-04）。
- root/非 root 切换协议：`remote_switch_allowed=false` 时 `mode.set` → `FORBIDDEN`（不转发）；合法 `input` 仍转发（E2E-21）。PC Agent 侧实测 `mode.get` → `active=nonroot root_available=false`、`mode.set(root)` → `FORBIDDEN`（PC E2E `mode.get` / `mode.set_root_forbidden`）。
- 多平台假 host（E2E-23）：假 Android 手机 host 实测 `mode.set(root)` → host 收到转发 → 确认 `mode.state{active:"root",fallback_reason:null}` → root 态帧转发逐字节一致、`pointer.click` 转发 → `mode.set(auto)` 回退 `nonroot`（`fallback_reason:"root_not_granted"`）→ `active=none` 先 `mode.state` 再 `session.close{backend_lost}`；假 Android TV host 实测仅观看能力原样下发、`remote_switch_allowed=false` 时 relay 直接 `error FORBIDDEN`（带 `ref` 与当前 `mode_state`）且不向 host 转发 `mode.set`、清理后可重开新 `session_id`。均为**协议层假客户端**，不代表真机后端行为。
- **未验证**：Android 手机 / TV 的真实 root / 非 root 后端切换（`MediaProjection` ↔ `su` 采集、`AccessibilityService` 等）——无真机/模拟器，仅在协议与 PC Agent 非 root 路径上验证。

### 4.7 流参数、限流与配额（E2E-05 / 17）
- `stream.configure`：合法值转发；越界（fps 100、fps 0、long_edge 4000、quality 100、preset `ultra`）→ `INVALID_REQUEST`（带 `payload.ref`）且不转发；host 的 `stream.state` 广播到 controller；同一秒第 6 次 → `RATE_LIMITED`；等待后可恢复（E2E-05）。
- 输入限流：持续超速（~140/s，共 8 s）→ 期间收到 `RATE_LIMITED` 错误，随后 close 4004（E2E-17）。注：relay 仅在**有入站消息到达时**评估 5 s 持续超限（无独立定时器），因此用例以连续 8 s 洪泛触发，属实现细节、已与协议一致。
- 说明：`RATE_LIMITED` 错误体只含 `code`/`message`/`retryable`，无 `retry_after_ms`（协议未要求，用例已按此断言）。

### 4.8 凭据与日志脱敏（E2E-20）
- 检查面：REST 响应、WS 错误帧、relay 日志文件、`audit_log` 表（`node:sqlite` 只读查询）、SQLite 数据库原始字节。
- 结论：完整 host/controller token 不出现在响应/日志/DB 字节中；配对码明文不出现在 REST/WS 响应、日志、`audit_log` 中；controller 输入文本明文不出现在日志/DB 中。
- 已知设计内残余风险（`docs/SECURITY.md` §8/§11，v1.2 已记录）：relay SQLite `pair_codes` 表仅保存**活跃码**明文（TTL ≤ 300 s、单次使用、错 5 次作废、claim 需 token + 同 IP 限流）；post-MVP 改为 HMAC/加盐哈希。MVP 接受。

### 4.9 Web / PWA 托管（E2E-22）
- `GET /` → 200 静态壳；`manifest.webmanifest`（`display: standalone`，≥2 图标）；`/sw.js`、`/app.js`、`/styles.css` 200 且 content-type 正确，`sw.js` 不缓存。
- 安全响应头：`X-Content-Type-Options: nosniff`、`X-Frame-Options: DENY`、`Referrer-Policy: no-referrer`、`Permissions-Policy: camera=()`、`Content-Security-Policy`（`default-src 'self'`、`script-src 'self'`、`frame-ancestors 'none'` 等）。
- 未鉴权访问 `/api/v1/host/pairings` → 401 `AUTH_REQUIRED` JSON；未知 API → 404 JSON。
- 路径穿越尝试（`/..%2f..%2fREADME.md`、`/%2e%2e/%2e%2e/README.md`、`..%5c..`、`/%2e%2e/%2e%2e/relay/Cargo.toml`）均无法读出仓库根 `README.md` 或 `relay/Cargo.toml`。
- 说明：`clients/web/README.md`（8.4 KB，无敏感信息）位于静态目录内，会被公开读取（`tower-http ServeDir` 将 `..` 限制在 root 内）；建议后续把它移出 `static` 或拒绝 `*.md`（非阻塞，见 §5.6）。

### 4.10 Web 客户端单元测试
- `node --test "clients/web/tests/*.test.mjs"` → **49/49 PASS**（协议编解码、帧输入、状态机、静态资源等纯逻辑测试）。
- **未验证**：真实浏览器中的 UI 交互、PWA 安装、Service Worker 离线缓存、真实 WebSocket 画面渲染（无浏览器自动化执行，仅 HTTP 层与单测覆盖）。

### 4.11 PC Agent 端到端（`agents/pc/tests/e2e_with_relay.mjs`，22/22 PASS）
- 真实 `rd-pc-agent.exe`（release，15:34:30 构建）+ 真实 relay + 假 controller：
  - 注册 → 配对码 → claim → WS `hello.ok` → `session.request` → agent 自动 accept → `session.opened`（`stream=high/15fps/1280px/q72`）。
  - `capabilities`：`capture=gdi text=sendinput keys=34 pointer=move,click,down,up,scroll,drag`。
  - 帧：GDI 采集 1280x800 / 960x600 JPEG（21 帧，seq 1..21，平均 ~92 KB），~8.4 fps（目标 15，受本机采集耗时限制）；自适应降档 `high` → 实际 960x600；`stream.state` 推送；`stream.configure` 切 `low`（8fps/640px/q55）后帧尺寸 640x400。
  - `mode.get` → `active=nonroot root_available=false`；`mode.set(root)` → `FORBIDDEN`；非法 input → `INVALID_ACTION`。
  - `pointer.move`：目标 (640,400) 与 (1920,1200) 实际光标到达一致（屏幕 2560x1600）。
  - `session.close` 后帧停止（stray frames 0）、可重新开会话；CLI `pairings` 列出 controller，`unpair` 成功。
- 说明：该 E2E 会移动鼠标指针（仅 `pointer.move`，不注入点击/按键）；在无人值守机器上运行前需注意。

### 4.12 多平台假 host 与 root / 非 root 状态机（E2E-23，`cases/23-android-tv-modes.mjs`）
- 平台枚举：`POST /api/v1/devices/register` 接受 `android_phone` / `android_tv`，拒绝 host `platform:"android"`（400 `INVALID_REQUEST`）；controller `platform` 接受 `ios` / `android`；`GET /api/v1/controller/pairings` 与 `/host/pairings` 按平台正确回显。
- 跨平台越权：ios controller 向未配对的 TV host 发 `session.request`、android controller 向未配对的手机 host 发 `session.request` → 均 `error FORBIDDEN`（带 `payload.ref`），两个 host 均未收到 `session.invite`。
- 假 Android 手机会话（root ↔ nonroot）：host 推初始 `mode.state{requested:"auto",active:"nonroot",root_available:true,fallback_reason:"root_not_granted"}` → controller 收到同 payload；controller `mode.set{root}` → host 收到同 `session_id/id/payload` → host 回 `mode.state{requested:"root",active:"root",fallback_reason:null}` → controller 收到；root 态下二进制帧逐字节一致、`pointer.click` 动作对象原样转发；`mode.get` → host 收到并回 `mode.state`；限速 1/2 s 等待后 `mode.set{auto}` → host 回退 `active:"nonroot", fallback_reason:"root_not_granted"`，帧仍转发；`active:"none"` + `fallback_reason:"nonroot_permission_missing"` → 先 `mode.state` 再 `session.close{backend_lost}` → 两端收到 `session.closed{reason:"backend_lost"}` → 之后 controller `input` → `error SESSION_NOT_FOUND`（带 `ref`）。
- 假 Android TV 会话（仅观看 R9）：`session.opened` 中 `host.platform=android_tv`、`capabilities.input={pointer:[],keys:[],key_injection:"none",text:"none"}`；`remote_switch_allowed=false` 时 controller `mode.set{root}` → relay 直接 `error FORBIDDEN`（`ref` 回显、`retryable=false`、附带当前 `mode_state`），且 300 ms 内 host 未收到 `mode.set`；仅观看下帧转发仍逐字节一致；`backend_lost` 清理同上。
- 清理后同一 TV host 可重开新会话（`session_id` 不同），controller 主动 `session.close{user_closed}` 两端均收到 `session.closed`。

### 4.13 单元测试与静态检查复跑矩阵（QA 独立执行，2026-12-23 16:10–16:16）

| 套件 | 命令（要点） | 结果 |
| --- | --- | --- |
| relay 集成测试 | `cd relay; cargo test --offline` | **29 passed / 0 failed** |
| PC Agent 库单测 | `cd agents/pc; cargo test --offline --lib` | **48 passed / 0 failed** |
| PC Agent 端到端 | `RDPC_AGENT_EXE=...\rd-pc-agent.exe node agents/pc/tests/e2e_with_relay.mjs` | **22/22 checks** |
| Web 客户端单测 | `node --test "clients/web/tests/*.test.mjs"` | **49 pass / 0 fail** |
| Android `:core` 单测 | ASCII junction + `gradle :core:testDebugUnitTest --rerun --offline`（JDK17 / Android SDK / Gradle 8.14.6 位于 `D:\AItool`） | **78 tests / 0 fail / 0 err**（HostAgent 36、RelayRestClient 22、ProtocolClient 20） |
| Android `:phone` 单测 | 同上 `:phone:testDebugUnitTest --rerun` | **18 tests / 0 fail**（PhoneModelsTest） |
| Android `:tv` 单测 | 同上 `:tv:testDebugUnitTest --rerun` | **29 tests / 0 fail**（TvInputCaps 5、TvBackendManager 14、TvUiModel 10） |
| iOS 壳静态检查 | `node clients/ios/scripts/check-static.mjs` | **15/15 PASS**（仅静态；未编译、未运行） |

说明：Android 单测因工作区路径含中文，需 `mklink /J` 到 ASCII 目录并以 `-Dorg.gradle.jvmargs=-Xmx2g -Dfile.encoding=GBK` 运行（Gradle test worker 的 `@argfile` 编码问题）；`:phone` / `:tv` 的 APK 构建与 `aapt2` 核对结果来自 t10/t11 交付记录，本次 QA 复跑范围为单测（未重新打包 APK）。所有 Android 单测均为 **JVM 单元测试**，不包含 Instrumentation / 真机测试。

## 5. 发现与处置

| # | 发现 | 级别 | 处置 |
| --- | --- | --- | --- |
| F-1 | **>1 MiB 二进制帧未按协议发 close 1009**：旧版 relay 在 tungstenite `Capacity(MessageTooLong)` 后流已失败，close(1009) 无法写出，客户端观察到 `ECONNRESET`（close code `null`）。E2E-16 12 次运行 10 次失败、2 次通过。 | 中（协议行为不符） | 已报 relay-dev。relay-dev 修改 `relay/src/ws.rs`（提高 WS 库读上限 `WS_READ_HARD_LIMIT_BYTES`，由 relay 自行判定 >1 MiB → 优雅 close 1009）；同时 architect 在 PROTOCOL v1.2 冻结「1009 或 1006 均合规」。重建 `relay.exe`（15:29:31）后 E2E-16 连跑 5 次全 PASS、全量 PASS。**已关闭**。 |
| F-2 | `error` 帧不保证带 `ref`（`PAYLOAD_TOO_LARGE` 等无 `ref`/顶层 `id`） | 低（协议澄清） | 已报 architect；v1.2 明确 `ref` 非必填、客户端 MUST 容忍缺失。用例改为按 `code` 断言。**已关闭（协议澄清）**。 |
| F-3 | relay 转发时重新序列化并补 `ts`、`session_id`，转发字节长度 ≠ 入站长度（65536 → 65555） | 低（协议澄清） | 已报 architect；v1.2 写明转发语义，用例按解析后字段断言。**已关闭（协议澄清）**。 |
| F-4 | 4004（持续超速关闭）只在有入站消息时评估，无独立定时器；桶耗尽约 1.5 s，close 约 6.5 s | 低（实现细节） | 用例以 8 s 连续洪泛触发；relay-dev 在 `6149b62` 中补了定时驱动的 4004 关闭（行为不变、闭环更稳）。**记录，不阻塞**。 |
| F-5 | `pair_codes` 表活跃码明文 | 低（设计内残余风险） | `docs/SECURITY.md` §8/§11 已记录；MVP 接受，post-MVP 改哈希。**已关闭（接受风险）**。 |
| F-6 | 静态目录内 `clients/web/README.md` 可被公开读取（无敏感信息） | 低（加固建议） | 建议移出静态目录或对 `*.md` 返回 404；不阻塞。**建议**。 |
| F-7 | `cargo test` 首次运行出现 1 次偶发失败：`relay_api::input_rate_limit_and_sustained_overflow_close` panic `closed without frame`（`tests/relay_api.rs:1661`）；单独重跑与随后 2 次全量均 29/29 PASS | 低（测试时序抖动） | relay-dev 定位为 RST 吞 close 帧（洪水场景下对端有未读数据，drop socket 时内核发 RST），在 `6149b62` 中修复（发 close 帧后 drain 残留入站 ≤500 ms）；复测 `cargo test` 29/29 ×2 未再出现。**已闭环**。 |
| F-8 | relay 修复（`relay/src/ws.rs`）与 `relay/tests/relay_api.rs` 当时为未提交工作区改动；E2E 依赖 `relay/target/debug/relay.exe` 需先 `cargo build` | 流程 | 报告基于 15:29:31 重建的二进制；relay-dev 已于 15:39 提交为 **`6149b62`**（仅上述两文件，含 4 条回归测试），提交后 `cargo test` 29 passed ×3、`node tests/e2e/run.mjs` 20 passed/1 skipped、`--only E2E-16` PASS。**已闭环**。 |

## 6. 未验证项（明确列出）

1. **E2E-07 配对码过期**（SKIP）：relay 固定 TTL 300 s 且无可注入测试开关，无法实测 410 `PAIR_CODE_EXPIRED`；仅 relay 单测覆盖。
2. **Android 手机 Agent 真机行为**（MediaProjection 授权与像素采集、AccessibilityService 手势/文本/节点、真实 `su` 与 SELinux、前台服务保活、Keystore 加密存储、真实 WS 重连）：无真机/模拟器/Instrumentation 运行，未验证；仅 JVM 单测（78 + 18 项）与假 host 协议层用例（E2E-23）通过。
3. **Android TV Agent 真机行为**（MediaProjection 采集、API 31+ `performGlobalAction` D-pad、API 28–30 焦点回退、Leanback 焦点 UI、`su` 白名单）：无真机/模拟器，未验证；仅 JVM 单测（29 项）与假 host 协议层用例（E2E-23）通过。
4. **iOS 控制端**（仅控制端）：已改为原生 SwiftUI 控制端（`clients/ios`，v0.6.0）。本机无 macOS/Xcode，编译与单测由 GitHub Actions `native-build.yml` 的 iOS job（macOS 模拟器）验证；本机仅 `node clients/ios/scripts/check-static.mjs` 静态检查（13/13）。无 iOS 真机运行；协议层（Wire / FrameCodec / InputAction / ControllerClient 状态机）由 Swift 单测覆盖，同一协议已被 relay E2E 与 PWA 用例间接验证。
   - 补充：Android（core 125 / phone 35 / tv 46 JVM 单测）、PC（`cargo check --bins --tests` 通过，无 GUI 运行）、iOS 原生控制界面均**未在真机/模拟器上运行**；APK 与模拟器 App 产物见 `native-build.yml` artifacts。
5. **PC Agent 与 Android/TV 互控矩阵**：已实测「假 controller → relay → PC Agent」（22/22）与「假 controller → relay → 假 Android 手机 / 假 TV host」（E2E-23，协议层）；真实「Android 手机 ↔ PC」「PC → TV」端到端未验证。
6. **Web 客户端真实浏览器 UI**：未做浏览器自动化（点击/渲染/Service Worker/离线），仅静态托管 HTTP 层 + 49 项单测。
7. **公网部署链路**（Cloudflare Tunnel、`deploy/`）：未在本次验收范围内运行。
8. **性能/长时间稳定性**：未做长稳、内存/CPU 基线、弱网（高延迟/丢包）测试；PC Agent 帧率实测 ~8.4 fps（本机 GDI 采集能力），非性能验收结论。
9. **Android APK 安装/启动与真机联调**：t10/t11 交付记录中的 APK 构建（phone-debug.apk、tv-debug.apk）与 `aapt2` 清单核对未由 QA 复跑；APK 未安装到设备/模拟器。

## 7. 测试资产清单

```
tests/e2e/
  run.mjs                     # 运行器：--only / --base-url / --relay-cmd / --json / --list
  lib/wsraw.mjs               # 原生 WS 客户端（帧级控制、非法输入、close 捕获）
  lib/api.mjs                 # REST 客户端 + 注册/配对/连接/会话辅助
  lib/frames.mjs              # 帧编解码（u32 BE jpeg_bytes）
  lib/relay.mjs               # 每用例启动独立 relay 子进程（临时 DB/端口）
  lib/runner.mjs              # 用例执行/超时/报告
  vectors/frames.json         # §13 帧向量（v1.1）
  vectors/frame_vectors.mjs   # 向量生成/自检
  mock/mock-relay.mjs         # 假中继（仅自检用例判别力，非验收证据）
  cases/01..23-*.mjs          # 22 个用例（E2E-01, 01b, 02..07, 10..23；23 为假 Android 手机/TV 多平台与模式状态机）
  reports/last-run.json       # 最近一次运行
  reports/full-run-2026-12-23.json  # 本报告归档
agents/pc/tests/e2e_with_relay.mjs  # PC Agent 真进程 E2E（22 项）
clients/web/tests/*.test.mjs        # Web 客户端单测（49 项）
clients/ios/scripts/check-static.mjs # iOS 壳静态检查（15 项，不编译）
agents/android/{core,phone,tv}/src/test  # Android JVM 单测（core 78 / phone 18 / tv 29）
```

## 8. 复测记录（提交 `6149b62`，2026-12-23 15:40–15:45）

relay-dev 提交 `6149b62 fix(relay): graceful close 1009 for >1MiB WS messages, timer-based 4004 close and RST-safe shutdown`（仅 `relay/src/ws.rs` + `relay/tests/relay_api.rs`，含 4 条回归测试）后，按提交后的源码重建并复测：

| 复测项 | 结果 |
| --- | --- |
| `cargo build`（relay） | 成功，`relay/target/debug/relay.exe` 时间戳 **15:40:14** |
| `cargo test`（relay，连跑 2 次） | **29/29 PASS ×2**（F-7 的 `closed without frame` 未再出现） |
| `node tests/e2e/run.mjs --only E2E-16`（含新增「恰好 1048576B → FRAME_TOO_LARGE + 4009」断言） | **PASS ×3**（~1.15 s/次） |
| `node tests/e2e/run.mjs` 全量 | **20 PASS / 0 FAIL / 1 SKIP**（15:45:25；归档文件 `full-run-2026-12-23.json` 在 16:16 复跑时被 22 用例版本覆盖，见 §8.1） |
| `agents/pc/tests/e2e_with_relay.mjs`（真 `rd-pc-agent.exe` + 15:40:14 relay） | **22/22 PASS** |
| `node --test "clients/web/tests/*.test.mjs"` | 49/49 PASS（与 15:35 一致，客户端未改动） |

与 PROTOCOL 对齐：§7.6/§10.1 明确「恰好 `1048576` 字节 → `FRAME_TOO_LARGE` + 4009；> 1 MiB → 1009/1006」，E2E-16 已覆盖该边界（600000B、1048576B → 4009；1048577B → 连接关闭且不转发）。

### 8.1 t12 终验复跑（2026-12-23 16:08–16:17）

| 复跑项 | 结果 |
| --- | --- |
| `node tests/e2e/run.mjs` 全量（含新增 E2E-23，共 22 个用例） | **21 PASS / 0 FAIL / 1 SKIP**（16:16；归档 `tests/e2e/reports/full-run-2026-12-23.json`） |
| `node tests/e2e/run.mjs --only E2E-23` | PASS（~3.1 s；首次运行因用例内 `input.payload.action` 写成字符串被 relay 判 `INVALID_ACTION`，已按 §6 对象结构修正后通过——属用例笔误，非产品缺陷） |
| `relay`: `cargo test --offline` | **29 passed / 0 failed**（16:16） |
| `agents/pc`: `cargo test --offline --lib` | **48 passed / 0 failed**（16:14） |
| `agents/pc/tests/e2e_with_relay.mjs`（真 `rd-pc-agent.exe` + relay） | **22/22 checks**（16:14） |
| `clients/web`: `node --test "tests/*.test.mjs"` | **49 pass / 0 fail**（16:14） |
| `agents/android`: `:core` / `:phone` / `:tv` `testDebugUnitTest --rerun --offline` | **78 / 18 / 29 tests，全部 0 fail / 0 err / 0 skip**（16:10；ASCII junction + GBK jvmargs） |
| `clients/ios/scripts/check-static.mjs` | **15/15 PASS**（16:14；未编译） |

本轮未发现新的阻塞缺陷。E2E-07（配对码过期）仍为 SKIP，原因同 §4.1。

## 9. 复现与回归建议

1. `cargo build` 重建 relay（确认二进制时间戳晚于 `relay/src` 最新修改）→ `node tests/e2e/run.mjs`，预期 **21 PASS / 0 FAIL / 1 SKIP**（22 个用例，E2E-07 为设计内 SKIP）。
2. `agents/pc` 构建并运行 `agents/pc/tests/e2e_with_relay.mjs`，预期 22/22；`cargo test --offline --lib` 预期 48/48。
3. `node --test "clients/web/tests/*.test.mjs"`，预期 49/49；`node clients/ios/scripts/check-static.mjs` 预期 15/15。
4. Android 单测按 §2.1 的 ASCII junction + GBK jvmargs 方式逐模块 `--rerun` 运行，预期 core 78 / phone 18 / tv 29。
5. relay-dev 提交 `ws.rs` 修复后复跑全量；若 `cargo test` 再出现 `input_rate_limit_and_sustained_overflow_close` 失败，请转 relay-dev 定位（见 F-7）。
6. 有真机后，按 §6 清单补测 Android 手机 / TV / iOS，并在本报告追加「真机验证」章节。
