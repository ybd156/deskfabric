# rd-pc-agent — Windows PC Host Agent（MVP）

Windows 10/11 的远程桌面 **host** 端：采集主显示器、JPEG 编码并按 PROTOCOL §7 二进制帧发送；通过 WebSocket 连接 relay；接收并执行白名单校验后的 `input` 动作（SendInput 鼠标/键盘/文本）；提供配对码、配对管理、token 轮换与本地自检。

- 协议契约：`docs/PROTOCOL.md`（v1，帧头 v1.1：`jpeg_bytes` 为 u32 BE，无 `reserved`）
- 架构契约：`docs/ARCHITECTURE.md` §5.6；技术栈：`docs/ADR-001-stack.md` / `docs/spikes/rust.md`
- 实测依据：`docs/spikes/pc.md`、`experiments/pc/results/`（历史原型结果；帧率、DPI、UIPI 边界；Python 脚本已按用户要求移除）
- 不涉及 root/nonroot 切换：`capabilities.backend.requested/active="nonroot"`、`root_available=false`、`remote_switch_allowed=false`；`mode.set root` 会被 relay 以 `FORBIDDEN` 拒绝，host 侧也只回 `mode.state`，永不切模式。

## 1. 构建

要求：Windows 10/11 x64、Rust 1.8x+（本机实测 1.100.1，MSVC `link.exe` 可用）。工作区是中文路径，`CARGO_TARGET_DIR` 建议指到纯 ASCII 路径（如 `D:\cargo-target`）。

```powershell
$env:PATH = "C:\Users\Z\.cargo\bin;$env:PATH"      # 或 <rustup>\cargo\bin
$env:CARGO_TARGET_DIR = "D:\cargo-target"           # 规避中文路径下链接器的偶发问题
cd agents\pc
cargo build --release --offline
cargo test  --offline --lib                          # 48 个单测
```

产物：`$env:CARGO_TARGET_DIR\rd-pc-agent\release\rd-pc-agent.exe`。

依赖（`Cargo.toml`）：`windows 0.101`（GDI / HiDpi / SendInput / Cryptography）、`tokio`、`tokio-tungstenite 0.30`（rustls）、`ureq 3`（rustls + json）、`image 0.25`（jpeg）、`serde(_json)`、`getrandom`，以及本仓库 `crates/rd-protocol`（帧头编解码、preset 钳制、输入动作校验、错误码、时间/随机数工具）。

## 2. 快速开始

```powershell
# 0) 启动 relay（默认只绑 127.0.0.1:27183，见 docs/DEPLOY.md）
$env:RELAY_PORT = "27183"      # 或 relay 自己的配置
cargo run --manifest-path relay\Cargo.toml --release

# 1) 启动 PC host（自动注册设备；data dir 默认 %LOCALAPPDATA%\rd-pc-agent）
rd-pc-agent run --relay http://127.0.0.1:27183 --name "My PC"

# 2) 生成 6 位配对码（300 s 有效、单次使用；也可在 run 控制台输入 pair）
rd-pc-agent pair code

# 3) 控制端用配对码 claim 后出现在下方列表；可解绑
rd-pc-agent pairings
rd-pc-agent unpair ctl_xxxxxxxxxxxx

# 其它
rd-pc-agent register            # 强制重新注册（覆盖保存的 device_id/token）
rd-pc-agent token-rotate        # 轮换 device token（旧 token 立即失效，relay 断开旧 WS）
rd-pc-agent version | help
```

`run` 期间的控制台命令：`pair | pairings | unpair <controller_id> | token-rotate | quit`。

### 全局参数 / 环境变量

| 参数 | 环境变量 | 默认 | 说明 |
|---|---|---|---|
| `--relay <url>` | `RDPC_AGENT_RELAY` | `http://127.0.0.1:27183` | relay HTTP base；WS 自动派生为 `ws(s)://…/ws` |
| `--data-dir <dir>` | `RDPC_AGENT_DATA_DIR` | `%LOCALAPPDATA%\rd-pc-agent` | `config.json`、`secrets.json`、`logs/agent.log` |
| `--config <path>` | — | `<data-dir>\config.json` | 配置文件路径 |
| `--name <name>` | `RDPC_AGENT_NAME` | `Windows PC` | 设备显示名（控制端可见） |
| `--preset <p>` | `RDPC_AGENT_PRESET` | `balanced` | 新会话默认流预设 `low｜balanced｜high` |
| `--log-level <l>` | `RDPC_AGENT_LOG_LEVEL` | `info` | `error｜warn｜info｜debug` |
| `--no-log-file` | — | 关 | 不写 `<data-dir>\logs\agent.log` |
| `--enroll-secret <s>` | `RDPC_AGENT_ENROLL_SECRET` | 空 | relay 配置了 `RELAY_ENROLL_SECRET` 时注册需要（建议用环境变量，勿写入命令行历史） |

退出码：`0` 成功；`1` 运行失败 / 自检失败；`2` 用法错误。

## 3. 数据与安全

- `<data-dir>\secrets.json`：`RDPCDP01` 魔数 + **Windows DPAPI**（`CryptProtectData`，CurrentUser 作用域）密文，仅同一 Windows 用户在同一台机器上可解密；首次 `register` 写入；**不提交**。
- `<data-dir>\config.json`：`relay_url/device_id/name/platform/client_version/preset/log_level/log_file`，不含密钥；`device_id` 注册后自动持久化。
- `<data-dir>\logs\agent.log`：单文件超过 2 MiB 时轮转为 `agent.log.1`（只保留一代）；日志写入前经 `redact()` 脱敏（`rdt_…` token、`Bearer …`、JSON `"token":"…"`），不记录配对码明文。
- token 仅出现在 `hello`（WS 建立后的首条消息，TLS 由 rustls 提供）与 HTTP 的 `Authorization: Bearer <token>`；注册时 `X-Enroll-Secret` 仅当 relay 配置了 `RELAY_ENROLL_SECRET` 才需要。
- `input` 动作先经 `rd_protocol::input::validate_action`（白名单 + 字段范围），再在 host 侧二次校验；非法 → 回 `error INVALID_ACTION`，不支持（如无 `right` 能力时）→ `UNSUPPORTED_ACTION`，执行失败 → `ACTION_FAILED`（`ref` 为 `input.id`）。
- relay 对每会话输入限速 60 条/秒（突发 120），超限由 relay 回 `RATE_LIMITED`，host 无感。
- 日志与错误信息不包含屏幕像素内容；自检截图只在内存中编码，不落盘。

## 4. 命令：`selftest`（真机硬件自检）

```powershell
rd-pc-agent selftest                 # 8 项只读/低干扰检查（鼠标移动后恢复原位）
rd-pc-agent selftest --invasive      # 追加 左键单击 / 滚轮(+1,-1) / 文本 "rd"（会作用到当前焦点窗口）
rd-pc-agent selftest --frames 60 --long-edge 1280 --quality 72
```

检查项：`dpi_per_monitor_v2`、`display_metrics`、`capture_open`、`capture_frames`、`capture_dims`、`coord_mapping`、`sendinput_mouse_move`、`sendinput_key`，以及（`--invasive`）`sendinput_click/wheel/text`。末行 `SELFTEST_JSON {…}` 可机器解析。

本机实测（2560×1600 @100%，单显示器；release exe）：

```
[PASS] dpi_per_monitor_v2       awareness=2 per_monitor=true method=already_set
[PASS] display_metrics          primary=2560x1600 virtual=(0,0 2560x1600)
[PASS] capture_open             backend=gdi source=2560x1600 output=960x600
[PASS] capture_frames           30/30 frames built+validated, dims=960x600, jpeg avg=66285 bytes
[PASS] capture_dims             got 960x600, expected fit_long_edge(960)=960x600
[PASS] coord_mapping            target_px(0.5,0.5)=(1280,800) of 2560x1600
[PASS] sendinput_mouse_move     target1=(640,400) got=(640,400) err=0px; target2=(1920,1200) got=(1920,1200) err=0px
[PASS] sendinput_key            VK_F24 down+up accepted by SendInput
capture: 960x600  capture avg 65.01 ms  pipeline avg 82.83 ms  ~15.38 fps  jpeg avg 66285 B
encode: quality=65 best 17.46 ms  66222 bytes
```

`--invasive` 追加项（先把光标移到任务栏空白处再运行，结束后恢复原光标位置）：

```
[PASS] sendinput_invasive       left click=None wheel(+1,-1)=None text("rd")=None
```

## 5. 模块结构

| 文件 | 职责 |
|---|---|
| `src/main.rs` | CLI 解析（`run/register/selftest/pair…`）、控制台线程、退出码 |
| `src/session.rs` | host 引擎：WS 主循环（重连退避）、`hello/session.invite→accept/session.opened/closed/input/stream.configure/mode.get/mode.set/ping`、采集线程、输入执行线程、`stream.state` 推送、自适应降级、`session.close` |
| `src/capture.rs` | GDI 主屏采集（`GetDC(NULL)`→兼容 DC→top-down DIB→`BitBlt`→`StretchBlt(HALFTONE)` 缩放到目标长边）；`capture_frame` 单帧接口与吞吐基准辅助 |
| `src/encode.rs` | BGRA→RGB→JPEG（`image` jpeg 编码器，4:2:0），返回字节与尺寸 |
| `src/input.rs` | SendInput 后端：绝对移动（虚拟桌面 0..65535 归一化）、点击/按下/抬起、拖拽（分段插值 + 定时）、滚轮（`MOUSEEVENTF_WHEEL/HWHEEL`）、键（`KEY_CODES` → VK 表 + 扩展键标志）、文本（`KEYEVENTF_UNICODE` 逐 UTF-16 码元，支持非 ASCII/换行/制表符）；`ExecuteError` 区分 Invalid/Unsupported/Failed |
| `src/display.rs` | 物理像素 ↔ 协议归一化坐标（`px = floor(x·w)` 钳制 `[0,w-1]`；`to_absolute` 按虚拟桌面映射） |
| `src/dpi.rs` | `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)`（必须在任何窗口/度量前调用） |
| `src/caps.rs` | `capabilities`（PROTOCOL §5.5）与 `mode.state` payload |
| `src/stream.rs` | 流参数状态机：preset 预设、`configure` 合并与硬上限钳制（fps 1..20、long_edge 320..1920、quality 40..85）、`actual_fps/dropped/frame_seq` 统计、§9 自适应降级（3 s 窗口 fps < 0.6×目标 或 10 帧均耗时 > 1.5×预算 → 降一档；`low` 再降 fps 8→6→4） |
| `src/rest.rs` | relay HTTP 客户端（ureq）：register / token rotate / pair code / claim 配套、pairings 列表与解绑、错误体映射（`INVALID_REQUEST/FORBIDDEN/RATE_LIMITED/UNAUTHORIZED/NOT_FOUND`） |
| `src/secrets.rs` | `secrets.json` 读写（受限权限） |
| `src/config.rs` | `config.json` 模型、载荷校验、合并环境变量/参数 |
| `src/backoff.rs` | 0.5,1,2,4,8,10 s 退避 + ±20% 抖动（PROTOCOL §8；本机以确定性时钟单测） |
| `src/timeutil.rs` / `src/logger.rs` | Unix 毫秒/时间格式化；分级日志与滚动文件 |
| `src/testing.rs` | 单测用假后端（FakeCapture / FakeInput / 脚本化 WS 帧） |
| `src/selftest.rs` | 真机自检实现与 JSON 报告 |
| `tests/e2e_with_relay.mjs` | 黑盒 E2E：真 relay + 真 agent 进程 + Node 模拟控制端（22 项检查） |

### 协议实现要点

- **帧**：`rd_protocol::frame::FrameHeader`（24 B 大端：magic `RD`、version 1、flags=1 KEYFRAME、seq 自 1 递增、capture_ts_ms、width、height、jpeg_bytes u32 BE）。seq 在会话内递增，`session.opened` 之后首帧 seq=1。
- **采集**：仅主显示器（`SM_CXSCREEN×SM_CYSCREEN`，物理像素）；`long_edge` 向下取整缩放、不放大；每帧为完整 JPEG。
- **stream**：`session.opened` 后立即推一条 `stream.state`，之后参数或 `actual_fps` 变化时推送（≤1 条/秒）；`stream.configure` 只接受 `preset∈{low,balanced,high}` + 可选 `fps/long_edge/quality`（范围由 relay 校验），host 应用后回 `stream.state`。
- **input**：`pointer.move/click/down/up/scroll/drag`、`key{code,action,modifiers}`、`text{text}`；坐标是相对**采集画面**的归一化 `[0,1]`，host 映射到主屏物理像素再转虚拟桌面绝对坐标。`drag` 步数 = `clamp(duration_ms/15, 2, 60)`（默认 300 ms → 20 步 × 15 ms），按下左键→插值移动→落到终点像素→抬起。
- **键映射**：`Enter/Escape/Tab/Backspace/Delete/Insert/Home/End/PageUp/PageDown/Arrow*`、`Space`、`F1..F12`、`Dpad*→方向键/Enter`、`Back→Escape`、`Menu→VK_APPS`、`DpadCenter→VK_RETURN`；修饰键 `ShiftLeft/Right, ControlLeft/Right, AltLeft/Right, MetaLeft/Right`；扩展键（方向键/Insert/Delete/Home/End/PageUp/PageDown/右 Ctrl/右 Alt 等）带 `KEYEVENTF_EXTENDEDKEY`。
- **错误**：host 向控制端回 `{"type":"error","id":…,"session_id":…,"payload":{"code":"…","message":"…","ref":"<input.id>","retryable":false}}`（`ref` 仅在针对具体输入消息时附带）；relay 会把活动会话内 host 的 `error` 原样转发给 controller（`relay/src/ws.rs` 的 `"error"` 分支）。由于 relay 已先做输入校验且本 host 支持全部 `KEY_CODES` 与 `pointer` 动作，host 侧 `INVALID_ACTION/UNSUPPORTED_ACTION/ACTION_FAILED` 属于纵深防御路径，E2E 无天然触发点、未覆盖。
- **mode**：`mode.get` → `mode.state{requested:"nonroot",active:"nonroot",root_available:false,switchable:false,fallback_reason:null}`；`mode.set` 若不等于 `nonroot` 回 `mode.state`（relay 在转发前已按 `capabilities.backend.remote_switch_allowed=false` 回 `FORBIDDEN`）。

## 6. 构建与运行测试

```powershell
cd agents\pc
cargo test --offline --lib                         # 48 单测全部通过（无需显示器/网络）
$env:RDPC_AGENT_EXE = "D:\cargo-target\rd-pc-agent\release\rd-pc-agent.exe"
node tests\e2e_with_relay.mjs                      # 黑盒 E2E：22/22 通过（需已构建 relay 或设置 RELAY_CMD）
```

E2E 脚本会自动：选空闲端口起 relay（`RELAY_PORT`/`RELAY_BIND=127.0.0.1`，临时 data dir 随进程退出删除）→ 起 `rd-pc-agent run` → CLI `pair code` → 模拟控制端 `POST /api/v1/pairing/claim` + WS `hello` → `session.request(high)` → 收二进制帧并用 `rd-protocol` 等价规则校验头/JPEG → `stream.configure(low)` → `mode.get/mode.set` → `input`（非法、`pointer.move` 实际校验光标物理像素）→ `session.close` → 确认停帧 → 重新打开 → `pairings/unpair`。

本机最近一次 E2E 结果（摘录）：

```
[PASS] session.opened              sid=ses_… stream=high/15fps/1280px/q72
[PASS] session.capabilities        capture=gdi text=sendinput keys=34 pointer=move,click,down,up,scroll,drag
[PASS] frames.valid_high           23 frames 1280x800/960x600 avg 88374 B jpeg, seq 1..23
[PASS] frames.fps_high             ~9.2 fps in 2.5 s (target 15)
[PASS] adaptive.stepdown           logged=true dims=1280x800/960x600
[PASS] stream.configure_low        fps=8 long_edge=640 q=55
[PASS] frames.valid_low            12 frames 640x400 seq 27..38
[PASS] mode.get                    active=nonroot root_available=false
[PASS] mode.set_root_forbidden     code=FORBIDDEN active=nonroot
[PASS] input.invalid_rejected      code=INVALID_ACTION
[PASS] input.pointer_move          screen=2560x1600 target1=(640,400) got=(640,400); target2=(1920,1200) got=(1920,1200)
[PASS] session.close_ack           reason=user_closed
[PASS] session.frames_stop_after_close  stray frames after close: 0
[PASS] session.reopen_after_close  sid=ses_…
[PASS] cli.pairings_lists_controller / cli.unpair
22/22 checks passed
```

说明：`high`（15 fps @1280 长边）在本机实测约 9 fps（GDI 采集 + HALFTONE 缩放 ~66 ms/帧 + 编码 ~17 ms），§9 的自适应降级在 3 s 内自动 `high→balanced`（960 长边），`stream.state.adaptive="stepdown"` 并写日志；`balanced`/`low` 可稳定达目标帧率（见 `docs/spikes/pc.md` 与自检数据）。

## 7. 已知限制与权限边界（真机实测）

| 场景 | 现象 | 原因 / 处理 |
|---|---|---|
| UAC 提示框 / 安全桌面（`Secure Desktop`） | `BitBlt` 采集返回黑帧或失败；`SendInput` 无法点击 UAC 对话框；进程被 UIPI 挡在 Medium 完整性级别 | Windows 安全隔离设计，**MVP 不支持**；`capabilities.capture.secure_content_black=true` 已向控制端声明。需管理员操作时由本机用户完成 |
| 锁屏 / 断开 / 切换用户 | 采集为黑帧或 `BitBlt` 失败（错误码 5），输入无效 | 会话不可用属预期；agent 运行在用户交互会话，**不能作为 Windows 服务跑在 Session 0** |
| Ctrl+Alt+Del | 无法注入 | Windows 内核保留组合键（SAS），任何 SendInput 均无效 |
| 管理员窗口（提升的进程） | 普通权限的 agent 的 SendInput 会被 UIPI 丢弃 | 以管理员身份运行 agent 才可操作提升窗口（README 不做提权自启） |
| DRM / 硬件覆盖（部分播放器、全屏独占游戏） | 采集面为黑色 | 受保护内容；`secure_content_black` 已声明 |
| 多显示器 / 混合 DPI | MVP 仅采集并操作主显示器；`selftest` 会显示 virtual desktop 范围 | 非主屏坐标不映射；跨屏拖拽只落在主屏。多屏/混合 DPI 属 post-MVP |
| 远程桌面（RDP）会话内 | 注入的绝对移动偶尔被 RDP 客户端的本地光标同步覆盖（首次移动被拉回） | E2E 用“重试 + 轮询 GetCursorPos”确认；日常操作无影响 |
| 显示器分辨率/DPI 运行期变化 | 采集面尺寸在 agent 启动时按 `SM_CXSCREEN×SM_CYSCREEN` 固定（`GdiCapture::new`），运行期变化**不会**自动重建 | 需重启 agent；未在本机实测该场景（单显示器 2560×1600 100% 下验证） |
| 并发会话 | 同一时刻只接受 1 个会话（第二个 `session.invite` 回 `session.reject{reason:"busy"}`） | MVP 设计（ARCHITECTURE） |
| 端口 | 默认 relay `http://127.0.0.1:27183`（不用 8787/8080） | 可用 `--relay`/`RDPC_AGENT_RELAY` 覆盖；公网接入见 `docs/DEPLOY.md` |

## 8. Rust 依赖与风险（承接 `docs/spikes/pc.md`、`docs/spikes/rust.md`）

- `windows` crate 的 `SendInput`、`GetDC(NULL)`/`BitBlt`/`StretchBlt`、`SetProcessDpiAwarenessContext`、`GetCursorPos` 已在 release 真机验证；GDI 采集不需要 `xcap`/`scraper`（后者已在 spike 中评估为不必要依赖并移除）。
- `tokio-tungstenite 0.30` + `rustls-tls-webpki-roots` 与 relay 的 WS 互操作已由 E2E 验证（`/ws` 路由、文本 ≤64 KiB、二进制帧 ≤512 KiB）。
- `ureq 3` 仅用于 REST（无异步）；其 `Transfer-Encoding: chunked` 响应与 JSON 错误体已做适配单测。
- 输入注入部分与 `enigo` 相比自实现约 400 行（VK 映射 + 扩展键 + Unicode 文本 + 拖拽插值），避免了 enigo 对输入法的不可控行为；若后续要支持输入法组合/死键，可再评估 `enigo`。
- 采集侧 1280 长边 @15 fps 在 2560×1600 主屏上不足（~9 fps）；后续可用 DXGI Desktop Duplication / Windows Graphics Capture 降低采集开销（`caps.rs` 预留 `capture.backend` 字段语义）。
