# rd-pc-agent — Windows PC Host Agent（MVP）

Windows 10/11 的远程桌面 **host** 端：采集主显示器，P2P WebRTC 视频轨道优先使用 Windows Media Foundation GPU H.264（不可用时回退 OpenH264；`DESKFABRIC_ENCODER=software` 强制软件），并保留 PROTOCOL §7 JPEG 回退；通过 WebSocket 连接 relay；接收并执行白名单校验后的 `input` 动作（SendInput 鼠标/键盘/文本）；提供配对码、配对管理、token 轮换与本地自检。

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

## 9. Windows 原生客户端 `rd-pc-client`（eframe/egui，非 WebView）

`agents/pc` 的第二个可执行文件：纯 Rust 原生 Win32 桌面 GUI（`eframe 0.31` / `egui 0.31`，`glow` 后端，`default-features=false, features=["glow","default_fonts"]`；**不内嵌浏览器/WebView**，不使用 Python），同一窗口内同时提供「远程控制」（controller）与「本机被控」（host）两个页面。代码位于 `src/bin/rd-pc-client/`（`main.rs`、`app.rs`、`controller.rs`、`host_view.rs`、`host_child.rs`、`theme.rs`）；可复用的库模块为 `src/client_local.rs`（本地配置/配对校验）、`src/client_actions.rs`（输入动作与能力门控）、`src/ws_client.rs`（后台线程 WS 控制端会话）以及 `src/rest.rs` 中的配对/主机 REST 封装（均为客户端服务，不改变原有 `rd-pc-agent` CLI/被控行为）。`Cargo.toml` 已加入 `eframe`、`url`，`Cargo.lock` 已同步。

### 9.1 构建

```powershell
cd agents\pc
$env:Path = "D:\AItool\rust\cargo\bin;" + $env:Path
$env:CARGO_TARGET_DIR = "D:\AItool\rust-target"   # 可选；默认 agents\pc\target

cargo build --locked --release --bin rd-pc-client  # 新客户端
cargo build --locked --release                     # 同时构建 rd-pc-agent（原有二进制）
cargo test  --locked --bin rd-pc-client            # 11 个客户端单测（无需显示器/网络）
```

产物：

- `D:\AItool\rust-target\release\rd-pc-client.exe`（约 8.4 MB）
- `D:\AItool\rust-target\release\rd-pc-agent.exe`（约 3.7 MB，原有被控端）

命令行：`rd-pc-client.exe [--data-dir <目录>]`；`--help` 显示用法并返回 0，未知参数返回 2。不传 `--data-dir` 时数据根目录为 `%LOCALAPPDATA%\rd-pc-agent`，其中控制端配置在 `<目录>\client\controller.json`，被控端数据在 `<目录>\host\`（`config.json`、`token.dpapi`、日志）。

### 9.2 打包与运行

客户端默认从**自身 exe 所在目录**查找 `rd-pc-agent.exe`，推荐把两个文件放在同一发布目录：

```text
dist\
  rd-pc-client\
    rd-pc-client.exe     # 原生 GUI（控制端 + 本机被控面板）
    rd-pc-agent.exe      # 随包的被控端独立进程
```

双击 `rd-pc-client.exe` 即可。`rd-pc-agent.exe` 缺失时客户端仍能启动并在「本机被控」页给出明确错误（也可以在页面里填写其他 exe 路径）；此时「远程控制」页仍可正常使用。首次使用需先有可达的 relay（默认 `http://127.0.0.1:27183`，可用环境变量 `RDPC_RELAY_URL` 或页面输入框覆盖）。

> **Windows SmartScreen**：当前未对可执行文件做 Authenticode 代码签名。从网络/压缩包分发后首次运行时可能出现「Windows 已保护你的电脑」蓝色提示，需点「更多信息」→「仍要运行」；企业分发可先用 `signtool` 对 `rd-pc-client.exe` 与 `rd-pc-agent.exe` 签名。仅从可信来源复制二进制，不要为绕过提示而关闭 SmartScreen。

### 9.3 功能说明

**「远程控制」页（controller）**

- 中继地址（默认取 `RDPC_RELAY_URL` / `http://127.0.0.1:27183`）与 6 位配对码输入，调用 `POST /api/v1/pairing/claim`（`platform="windows"`，默认控制端名「Windows 控制端」）完成配对；`controller_id` 与 token 持久化到 `<目录>\client\controller.json`，重启后自动恢复。
- `GET /api/v1/controller/pairings` 展示已配对主机及在线状态；支持刷新、解除配对（二次确认，解除当前连接中的主机会先断开）。
- 连接使用 `tokio-tungstenite`（后台线程 + 独立 tokio runtime）：发送 `hello`（role=controller）→ `session.request(preset)` → 处理 `session.opened` / `session.capabilities` / `stream.state` / `error` / `session.closed`；按 24 字节 `RD` 帧头解析二进制帧，`image` crate 解码 JPEG，上传为 egui 纹理并按比例居中显示。界面显示连接状态、实测显示 FPS、主机上报 FPS、RTT、画面分辨率，以及会话 ID / 协议版本 / 后端。
- 画质档位 `low / balanced / high`，连接后切换会发送 `stream.configure`；输入按 `session.capabilities` 做门控（不支持时按钮禁用/不发送）。
- 鼠标：在画面上左键单击/双击、右键/中键单击（`pointer.click`，`button` + `count`）、按住左键拖动（`pointer.down` → 节流 `pointer.move` → `pointer.up`，归一化坐标）、悬停移动（`pointer.move`）与滚轮（`pointer.scroll`，整数档位 `[-20,20]`）；坐标归一到 `[0,1]`。
- 键盘：点击画面聚焦后捕获按键，映射 `Enter/Escape/Tab/Backspace/Delete/Insert/Home/End/PageUp/PageDown/方向键/Space/F1..F12` 等协议键，以及带修饰键的方向键/功能键等；文本输入框通过 `text` 发送任意 Unicode 文本（含中文）。画面上另有屏幕按钮：返回（Back/Escape）、Home、Escape、Enter、Backspace、Tab、D-pad 与中心确认；这些按钮不依赖物理键盘焦点，方便触摸屏/远程点击场景。

**「本机被控」页（host）**

- 本机被控端作为**独立随包进程**运行：点击「启动本机被控」会以 `rd-pc-agent.exe run --relay <中继地址> --name <主机名> --data-dir <目录>\host` 启动子进程（Windows 下 `CREATE_NO_WINDOW`，不弹额外控制台），「停止」结束该进程；关闭客户端窗口时自动结束后台被控进程。若需要让本机长期被控，可改用 `rd-pc-agent.exe` 自带的 CLI 或服务化方式单独运行，客户端只是启停与观测面板。
- 界面可编辑中继地址、主机名与 `rd-pc-agent.exe` 路径（留空用同目录默认值），显示实际使用的数据目录与可执行文件路径。
- 右侧实时显示被控进程 stdout/stderr 日志尾部（最多保留 400 行，可勾选自动滚动）；启动参数或可执行文件错误会显示在状态框中。
- 「生成配对码」：读取 `<目录>\host\config.json` 与 `token.dpapi` 中的主机凭据，调用 relay `POST /api/v1/pairing/codes`（`Authorization: Bearer <device_token>`）生成一次性 6 位配对码，显示为 `123 456` 并本地倒计时（复用库 `rest::RestClient`、`config`、`secrets` 与 `client_local::normalize_relay_url`，无需解析子进程输出）；主机尚未注册到中继时会给出明确失败原因。生成成功的配对码可立即在另一台电脑的「远程控制」页输入。

### 9.4 客户端已知限制

- 仅 Windows 桌面；`eframe` 使用 `glow`（OpenGL）后端，极老显卡/远程桌面无 OpenGL 时可能无法创建窗口（可改用 `wgpu` 后端，但需增加依赖与体积）。
- 与 agent 相同的边界：不采集/点击 UAC 安全桌面、锁屏、Ctrl+Alt+Del，只采集主显示器；详见 §7。被控进程以当前用户权限运行，操作管理员窗口需以管理员身份启动 `rd-pc-agent.exe`。
- 物理键盘快捷键受 egui/系统焦点影响：字母/数字与普通符号、空格、编辑键、方向键、F1–F12 已支持；`Ctrl+C/V/X/A` 等组合键默认被系统/egui 拦截或用于界面操作，不保证透传到被控端（可在远程画面中使用屏幕按钮或远端文本框粘贴/输入；`text` 输入框可用于批量发送文本）。`Win` 键、输入法组合键/死键未映射。
- 控制端 token 以明文 JSON 保存在当前用户数据目录 `<目录>\client\controller.json`，依赖 Windows 用户目录 ACL 保护；请勿分享该文件。被控端 token 仍使用 DPAPI 加密（`token.dpapi`）。
- 仅支持单主机单会话（协议限制）；未实现剪贴板同步、文件传输、音频、多显示器选择；连接中断自动重连由 `ws_client` 负责（客户端显示重连状态）。
- 未签名 exe 的 SmartScreen 提示见 §9.2；当前无自动更新与安装程序，按目录复制分发即可。
