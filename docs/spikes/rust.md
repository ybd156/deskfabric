# Rust 技术栈 spike（t14）：工具链、relay PoC、Windows crates、移动端复用

| 项 | 值 |
|---|---|
| 日期 | 2026-12-23 |
| 负责人 | relay-dev（t14） |
| 环境 | Windows 10/11 x64，`x86_64-pc-windows-msvc`，无管理员权限假设（探针以当前用户身份运行） |
| 对应门禁 | `docs/ADR-001-stack.md` G1（工具链）、G2（relay PoC）、G3（Windows crates，t14 只做编译与只读自检） |
| 实验件 | `experiments/rust/`（`echo-poc`、`relay-poc`、`winprobe`、`mobile-probe`）；复跑说明见 `experiments/rust/README.md` |
| 结论 | **G1 通过；G2 通过；G3 编译与只读自检通过（输入注入与 UIPI 边界留给 pc-dev 在安全区域验证）；relay/PC Agent 维持 Rust，不启用 ADR §7 的 Python 回退。Android/iOS 在 MVP 不复用 Rust 核心（JNI 编译探针通过，作为 post-MVP 选项）。** |

---

## 1. G1 — 工具链

### 1.1 现状与版本

工具链**已预装**在 `D:\AItool\rust`（rustup 布局），**不在默认 PATH** 中；本任务没有重新安装（无缺失项），只在每次命令前显式设置环境变量：

```powershell
$env:PATH = "D:\AItool\rust\cargo\bin;$env:PATH"
$env:CARGO_HOME = "D:\AItool\rust\cargo"
$env:RUSTUP_HOME = "D:\AItool\rust\rustup"
```

| 组件 | 版本 | 位置 |
|---|---|---|
| rustc | `1.100.1 (20ddd0171 2026-11-25)` | `D:\AItool\rust\cargo\bin\rustc.exe` |
| cargo | `1.100.1 (3acc79c0c 2026-11-05)` | `D:\AItool\rust\cargo\bin\cargo.exe` |
| rustup | `1.29.3 (edbc831ce 2026-11-02)` | `D:\AItool\rust\cargo\bin\rustup.exe` |
| 默认 toolchain | `stable-x86_64-pc-windows-msvc` | `RUSTUP_HOME=D:\AItool\rust\rustup` |
| 已装 target | `x86_64-pc-windows-msvc`、`wasm32-unknown-unknown` | **无** `aarch64-linux-android` / iOS target |

验证：`rustc --version --verbose`、`cargo --version`、`rustup show`、`rustup target list --installed` 均正常返回；在默认 shell 中 `Get-Command cargo` 为空（确认不在 PATH）。

> 结论：G1 的「能执行 `cargo --version`（显式路径或加入 PATH）」满足。CI/脚本/README 中必须显式写上述 PATH/CARGO_HOME，不要假设 `cargo` 已在 PATH。

### 1.2 路径与链接

- workspace 在 `experiments/rust/`（`Cargo.toml` 成员：`echo-poc`、`winprobe`、`mobile-probe`、`relay-poc`，`default-members = ["echo-poc"]`）。
- `target/` 位于 `experiments\rust\target`，**路径含中文（`远程桌面`）**，在 MSVC 链接器下 debug 与 release 均链接成功，无需 ASCII 路径 workaround。若其他主机/CI 出现链接器路径错误，按 ADR G1 设置 `CARGO_TARGET_DIR` 到 ASCII 路径。
- 共享协议 crate `crates/rd-protocol` 是独立 crate（自带 `Cargo.lock`），由 `relay-poc` 以 path 依赖 `../../../crates/rd-protocol` 引用。
- 本任务在 `docs/PROTOCOL.md` 提出并已裁定一条 v1.1 勘误：帧头 `jpeg_bytes` 由 u16 改为 **u32 BE（偏移 20..23）**、取消 `reserved`，头长仍 24 字节（原 u16 上限 65535 与 512 KiB 帧上限矛盾）。`rd-protocol` 已按 v1.1 实现，`relay-poc` 直接复用其 `validate_frame`。

### 1.3 依赖下载与构建耗时

- 依赖来自 crates.io；`D:\AItool\rust\cargo\registry` 缓存当前为 **515 个文件 / 56.0 MiB**（含本次 spike 新增的 axum/tokio/rusqlite/sha2/jni、以及 winprobe 的 windows/xcap/enigo/scrap 等）。**下载耗时未单独计时**（首次 fetch 发生在 spike 过程中，未做干净 registry 的冷下载测量；本机 registry 已热）。
- `experiments/rust/Cargo.lock` 共 **309 个 package**（含 winprobe 与 mobile-probe 的依赖）；`Cargo.lock` 入库以固定版本（满足 G3 第 1 条）。
- 构建耗时（实测，均在本机，registry 已缓存）：

| 场景 | 命令 | 耗时 |
|---|---|---|
| 干净 target 的 release 构建（relay-poc + relay-echo-poc + mobile-probe） | `CARGO_TARGET_DIR=…\target-clean-time cargo build --release -p relay-poc -p relay-echo-poc -p mobile-probe` | **68.1 s**（1m07s） |
| 增量 release 构建（改 mobile-probe + relay-poc 后） | `cargo build --release -p mobile-probe -p relay-poc` | 21.9 s |
| 增量 test 构建 + 运行（relay-poc） | `cargo test -p relay-poc -- --test-threads=1` | 2.56 s 编译 + 2.38 s 运行 |
| 增量 test 构建 + 运行（echo-poc） | `cargo test -p relay-echo-poc` | 6 passed，0.04 s 运行 |
| rd-protocol 向量测试 | `cargo test --manifest-path crates\rd-protocol\Cargo.toml` | 13 passed，0.00 s 运行 |

主要锁定版本（`Cargo.lock`）：`axum 0.8.9`、`tokio 1.55.0`、`tokio-tungstenite 0.29.0 / 0.30.0`、`tungstenite 0.29.0 / 0.30.0`、`rusqlite 0.32.1` + `libsqlite3-sys 0.30.1`（bundled）、`serde 1.0.230`、`serde_json 1.0.157`、`sha2 0.10.9`、`getrandom 0.2.17`、`futures-util 0.3.34`、`xcap 0.11.0`、`enigo 0.6.1`、`scrap 0.5.0`、`windows 0.61.3` 与 `windows 0.101.0`（两者共存）、`jni 0.22.5`、`image 0.25.10`（xcap 传递依赖）。

---

## 2. G2 — relay PoC（axum + tokio）

### 2.1 代码结构

`experiments/rust/` 下：

- `echo-poc`（`relay-echo-poc`）：最小 WebSocket echo 服务（`/healthz`、`/stats`、`/ws`；二进制帧按字节回显、文本帧回显、Ping→Pong、Close 终止、超限帧拒绝）。6 个集成测试：`binary_frame_roundtrip_preserves_all_byte_values`、`large_binary_frames_roundtrip`、`text_frame_ping_pong_and_ordering`、`concurrent_clients_get_their_own_frames_in_order`、`frame_above_limit_is_rejected_without_echo`、`healthz_and_stats_endpoints`。
- `relay-poc`：中继核心 PoC，模块 `http`（REST）/`ws`（WS 协议）/`hub`（连接与会话注册表、outbox）/`store`（SQLite）/`util`，并依赖 `crates/rd-protocol` 的 `Envelope`、`validate_frame`、`validate_action_value`、`ErrorCode`/`close_code`、常量。
  - REST：`GET /healthz`、`POST /api/v1/devices/register`、`POST /api/v1/devices/token/rotate`、`POST /api/v1/pairing/codes`、`POST /api/v1/pairing/claim`、`GET /api/v1/controller/pairings`、`DELETE /api/v1/controller/pairings/{device_id}`、`GET /ws`。
  - WS：首帧 `hello` 鉴权（5 s 超时；失败时先发 `error` 再按 `rd_protocol::errors::close_code` 关闭：4002 AUTH_FAILED、4005 UNSUPPORTED_VERSION、4001 AUTH_REQUIRED、4003 PROTOCOL_ERROR）、`pairing`/`session.request`/`session.invite`/`session.accept`/`session.reject`/`session.close`/`input`/`stream.configure`/`mode.get`/`mode.state`/`ping`/`pong` 等文本消息处理、24 字节头 + JPEG 的二进制帧校验（`rd_protocol::frame::validate_frame`）与转发、controller 不可发二进制（FORBIDDEN + 4006）、outbox 背压 drop-oldest（上限 8 帧 / 4 MiB）、`input` 限流（60/s，burst 120）、应用层心跳（10 s ping，30 s 超时，超时 close 4012 HEARTBEAT_TIMEOUT）、同身份新连接顶替旧连接（error `DEVICE_REPLACED` → `session.closed{detail:"device_replaced"}` → close 4011）、超 1 MiB WS 消息按传输层 1009 关闭。
  - 持久化：`rusqlite`（bundled SQLite）存设备、token（哈希）、配对码/配对关系；token 轮换后旧 token 立即失效。
- 测试 `relay-poc/tests/g2_relay.rs`：自包含（进程内 `TcpListener` 随机端口 + `axum::serve` + `tokio-tungstenite` 客户端），不依赖外部服务。

### 2.2 测试结果（`cargo test -p relay-poc -- --test-threads=1`）

```
running 4 tests
test drop_oldest_backpressure ... ok
test g2_100_frames_100kb_forwarded ... ok
test invalid_frames_and_limits ... ok
test rest_pairing_auth_and_session_errors ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.38s
```

**G2 逐条对照**

| G2 通过条件 | 结果 | 证据 |
|---|---|---|
| ① 两个 WS 客户端（host/controller 模拟）经中继转发 24 字节头 + JPEG 二进制帧与 JSON 文本帧 | **通过** | `g2_100_frames_100kb_forwarded`：host 发 100 帧（24 B 头 + 102,400 B 负载，帧头按 v1.1 编码，负载含 JPEG SOI/EOI 标记），controller 逐帧收到并校验头字段、`seq` 1..100 严格递增、首尾标记字节不变；随后验证 `input`（合法动作转发、非法动作不转发且回 `INVALID_ACTION`）、`stream.configure`、`mode.get`/`mode.state` 文本消息转发、`ping`→`pong`（含 `server_time`）、未知消息类型 → `UNSUPPORTED_TYPE`。 |
| ② 100 帧 × 100 KB 连续转发不丢、不乱序（或背压策略可控丢弃），单帧延迟 < 50 ms（本机回环） | **通过** | 100 帧 × 102,424 B（总 10,242,400 B）经中继端到端（含客户端侧校验与发送端每 8 帧 1 ms 节流，共约 12 ms）耗时 **179.2 ms**（≈ **457.2 Mbit/s**），平均 **≈1.8 ms/帧**（含节流），远低于 50 ms；中继计数 `frames_forwarded=100, frames_dropped=0`，`seq` 严格递增无丢序。背压策略由 `drop_oldest_backpressure` 验证：controller 停止读取时 host 连推 20 × 100 KiB，队列（8 帧 / 4 MiB）满后**丢弃最旧帧**；controller 恢复读取后收到 8 帧（`seq` 13..20，严格递增、最新帧保留），`forwarded=8, dropped=12, forwarded+dropped=20`，队列长度 ≤ 12。 |
| ③ 非法帧头被拒 | **通过** | `invalid_frames_and_limits`：坏 magic/长度不符 → 回 `INVALID_FRAME` 且**不转发**给 controller；10 s 内累计 10 次非法帧 → close **4003**；帧 > 512 KiB（`MAX_FRAME_BYTES=524,288`，含头）→ `FRAME_TOO_LARGE` + close **4009**；单条 WS 消息 > 1 MiB（`WS_MESSAGE_LIMIT_BYTES=1,048,576`）→ 传输层 close **1009**（tungstenite 只返回 `Message too long` 而不自动发 close，PoC 在 reader 中识别该错误并排队 1009 关闭帧；否则会错发 1000）；controller 发二进制帧 → `FORBIDDEN` + close **4006**；非会话成员 `session.close` → `SESSION_NOT_FOUND` 且不影响会话。 |
| ④ 记录 build 时间、二进制约大小、启动耗时 | **通过** | 见 §4。 |

`rest_pairing_auth_and_session_errors` 另覆盖：REST 参数校验/鉴权（400/401/404/409/429）、WS hello 失败 close 码（4002 AUTH_FAILED ×2、4005 UNSUPPORTED_VERSION、4001 AUTH_REQUIRED、4003 PROTOCOL_ERROR）、host 离线时 `session.request` → `HOST_OFFLINE`（`retryable=true`）、配对列表 `online` 字段、controller 越权操作 → `FORBIDDEN`、host 拒绝 → `session.closed{reason:"rejected", detail:"user_denied"}`、`SESSION_BUSY`、用户关闭 → `session.closed{reason:"user_closed"}`、同身份新连接顶替旧连接（旧连接收到 error `DEVICE_REPLACED` + `session.closed{reason:"host_disconnected", detail:"device_replaced"}` + close 4011；新连接正常 `hello.ok`；对端 controller 收到 `session.closed`）、token 轮换后旧 token 在 REST 得 401 且在 WS `hello` 得 `AUTH_FAILED`/close 4002、unpair（204/404）后 `session.request` → `FORBIDDEN`。

### 2.3 实现过程中发现并修正的点（供正式 relay 参考）

1. **致命关闭前必须先把 `error` 文本帧发出去**：outbox 的 `close()` 最初会清空队列，导致 `error` 帧被随后排队的 Close 吞掉。修正为：`close()` 只丢弃待发二进制帧，保留文本帧，再把 Close 追加到队尾。
2. **同身份顶替的顺序**：必须先给旧连接发 `error DEVICE_REPLACED`、再发它所属会话的 `session.closed`（直发旧连接，不能经 hub 查连接，因为 hub 已指向新连接）、最后才 `close(4011)`；对端（controller）同时收到 `session.closed`。
3. **超 1 MiB 消息的 1009**：axum/tungstenite 对超限消息只返回读错误，不自动发 1009；需要在 reader 中识别并排队 `close(1009, "MESSAGE_TOO_BIG")`。
4. **G2 吞吐测试中接收端需独立任务**：同一任务里 `join!(send, recv)` 时发送端连续 `send` 不让出，接收端排空不及时会触发 drop-oldest（正常 12 fps 采集不会出现），把接收端放到独立 `tokio::spawn` 后 0 丢弃。

---

## 3. Windows 采集/输入 crate 评估（G3 的 t14 部分）

探针：`experiments/rust/winprobe`（`windows 0.101` + `xcap 0.11` + `enigo 0.6` + `scrap 0.5`），**只做只读查询与单帧采集，不注入任何输入**（`SendInput` 与 `enigo` 注入调用仅编译通过、不执行）。

### 3.1 编译

- `cargo build -p winprobe` **成功**（debug 可执行文件 439,296 B）；release 未单独构建。
- 版本：`xcap 0.11.0`、`enigo 0.6.1`、`scrap 0.5.0`、`windows 0.101.0`（直接依赖）与 `windows 0.61.3`（xcap/enigo 传递依赖）在 lock 中共存，无冲突。

### 3.2 运行实测（2560×1600，`scale=1.5`，单显示器，当前用户会话）

```
== winprobe (t14) ==
[windows 0.101] screen=2560x1600 cursor_pos=(191,1083) GetCursorPos_ok=true
[xcap 0.11] Monitor::all -> 1 monitor(s) in 0.03 ms
[xcap 0.11]   #0 name="\\\\.\\DISPLAY1" 2560x1600 scale=1.5 primary=true capture_image -> 2560x1600 rgba_bytes=16384000 in 263.70 ms
[xcap 0.11]   #0 warm capture ms: 250.7, 240.2, 237.9, 241.7
[enigo 0.6] Enigo::new ok; main_display=Ok((2560, 1600)) location=Ok((430, 1124))
[scrap 0.5] Display::all -> 1 display(s)
[scrap 0.5] display#0 2560x1600 frame ok on attempt 0: 16384000 bytes (bgra) in 31.10 ms (502.4 MiB/s)
[scrap 0.5] display#0 next 10 immediate frame() calls on a static desktop: ok=0 would_block=10 other=0 in 0.1 ms
== winprobe done ==
```

`winprobe dpi` 变体（进程尝试 `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)`）：返回 `ok=false`（该调用在探针进程上下文中失败，具体错误码未展开记录），屏幕指标仍为 2560×1600；xcap 仍返回 2560×1600 物理帧、`scale=1.5`；scrap 首帧 50.44 ms、静态桌面同样 10/10 `WouldBlock`。

### 3.3 API 与风险结论

| crate | 实测行为 | 风险 / 给 PC Agent 的建议 |
|---|---|---|
| `xcap 0.11` | 枚举显示器正常（0.03 ms）；`capture_image()` 返回 RGBA `RgbaImage`（2560×1600 = 16,384,000 B）；本机走 GDI 路径，**首帧 263.7 ms，稳态 238–251 ms/帧（≈4 fps）** | 仅适合作为**兜底/单帧**采集；2560×1600 全分辨率 RGBA→缩放→JPEG 编码的开销未在本探针测量（`image 0.25.10` 已在 lock 中，可提供 JPEG 编码；未单独探针）。若以 xcap 为主采集，达不到 MVP 帧率目标，需配合降分辨率/缩放或改用 DXGI。 |
| `scrap 0.5` | DXGI Desktop Duplication 单帧成功：2560×1600 BGRA 16,384,000 B，**首帧 31.1 ms（502 MiB/s）**；**静态桌面下连续 `frame()` 10/10 返回 `WouldBlock`** | 高性能路径应基于 `scrap`/DXGI，但 API 是**变化驱动**：`frame()` 在无桌面变化时不产帧（0 ms 获取超时），采集循环需处理 `WouldBlock`（等待/超时/周期性强制刷新）而不能当作错误退出；另外需评估其长期维护状态与 RDP/DRM 场景失败回退到 xcap。 |
| `enigo 0.6` | `Enigo::new(&Settings::default())` 成功；`main_display()`、`location()` 可读；`move_mouse`/`key`/`button`/`text` 类型检查通过（**未执行**） | 注入路径真实可用性（含 UIPI/UAC）留给 pc-dev 在安全区域验证；`Enigo` 与 `SendInput` 二选一或并存，需统一坐标映射。 |
| `windows 0.101` | `GetSystemMetrics`/`GetCursorPos` 正常；`SendInput` + `INPUT`/`KEYBDINPUT` 结构类型检查通过（未执行） | 直接依赖 0.101 与传递依赖 0.61.3 共存（编译无碍）；正式 PC Agent 建议把 `windows` 固定到单一版本并只用需要的 feature（当前：Foundation、WindowsAndMessaging、Input_KeyboardAndMouse、Gdi、LibraryLoader、HiDpi）。 |
| DPI / 坐标 | 屏幕 2560×1600、`scale=1.5`（逻辑约 1707×1067）；`SetProcessDpiAwarenessContext` 在探针控制台进程返回 false | 正式 PC Agent 必须以 Per-Monitor-V2 DPI 感知启动（manifest 或启动最早处设置），统一「采集像素坐标 ↔ 输入注入坐标」映射；逻辑/物理坐标混用是控制点偏移的主要风险。 |
| UIPI / UAC | **未验证**（探针未注入输入、未提权） | 非管理员进程无法向提升权限的窗口注入输入；UAC 安全桌面/锁屏不可采集。需 pc-dev 记录边界并写进 README/验收。 |

**G3 结论（t14 范围）**：候选 crate 可编译、可运行、版本已固定于 `Cargo.lock`；采集（xcap 与 scrap 两条路径）与输入 API（enigo/windows SendInput）均可编译，`enigo` 构造成功。G3 的「实际截帧并编码 JPEG」「安全区域注入鼠标/文本」「UIPI/UAC 观察」「xcap DXGI/GDI 行为与回退」中，本 spike 已完成编译与只读自检部分，**其余由 pc-dev 的 t4/pc spike 补齐**（见 `docs/spikes/pc.md`）。`xcap` 本机实测为 GDI 路径（约 240 ms/帧），DXGI 路径由 `scrap` 验证（31 ms/帧）；若 PC Agent 需要 ≥8 fps，主路径应走 DXGI/scrap 并处理 `WouldBlock`，xcap 作回退。

---

## 4. 二进制大小、启动耗时、构建耗时

| 指标 | 数值 | 说明 |
|---|---|---|
| `relay-poc.exe` release | **3,605,504 B（3.44 MiB）** | `strip=true`、`lto="thin"`、`codegen-units=1`；含 axum/tokio/serde/sha2/getrandom + **bundled SQLite**（`libsqlite3-sys`） |
| `relay-poc.exe` debug | 5,703,680 B | 未 strip |
| `relay-echo-poc.exe` release | **1,317,376 B（1.26 MiB）** | 仅 axum+tokio+serde，无 SQLite |
| `mobile_probe.dll` release | **352,256 B** | JNI cdylib（`jni 0.22`） |
| `winprobe.exe` debug | 439,296 B | release 未构建 |
| 启动耗时（release `relay-poc.exe`，spawn → 输出 `listening` 行） | 5 次：131 / 89 / 90 / 86 / 100 ms，**中位 90 ms** | 含进程创建、打开并初始化新 SQLite 库、监听端口 |
| 进程内启动（`startup_ms`） | 24–28 ms；其中 `store_init_ms` 23–26 ms | 新库建表 DDL 的耗时；老库应更低 |
| 干净 target release 构建 | **68.1 s** | 3 个 crate（relay-poc、relay-echo-poc、mobile-probe），registry 已缓存（56 MiB） |
| 增量 release 构建 | 21.9 s | 修改 mobile-probe + relay-poc 后 |
| 增量 test 构建 + 运行 | 2.56 s + 2.38 s | relay-poc 4 个集成测试 |

启动输出样例：

```
relay-poc listening on http://127.0.0.1:18787 (store_init_ms=26, startup_ms=28)
```

---

## 5. 移动端复用评估：JNI / UniFFI 是否纳入 MVP

### 5.1 实测

- `experiments/rust/mobile-probe`：`crate-type = ["cdylib", "rlib"]`，依赖 `jni 0.22`，导出 `Java_com_example_remote_1desktop_NativeBridge_echo(JNIEnv, JClass, JString) -> jstring`。
- 首次用旧版 jni 0.19 风格 API（`JNIEnv` + `env.new_string`）编译**失败**：`error[E0599]: no method named new_string found for EnvUnowned<'_>`（jni 0.22 把 `JNIEnv` 拆成 `EnvUnowned`（FFI 安全参数）与 `Env`，需 `unowned_env.with_env(|env| -> Result<_, jni::errors::Error> { ... })` 再用 `outcome.resolve::<jni::errors::ThrowRuntimeExAndDefault>()` 返回）。按 0.22 API 改写后 `cargo build --release -p mobile-probe` **成功**，产出 `mobile_probe.dll` 352,256 B（Windows 主机目标，**不是** Android .so）。
- **未验证**：未安装 Android NDK / `aarch64-linux-android` target，未交叉编译为 `.so`，未在 JVM/Android 真机加载执行；iOS 侧无 macOS 环境，未做任何编译。

### 5.2 评估

| 路线 | 成本 | 结论 |
|---|---|---|
| **Kotlin 原生实现协议（当前 ADR 方案）** | Android 侧用 Kotlin 按 `PROTOCOL.md` §13 向量实现 `rd-protocol` 等价校验（G4 负责）；无跨语言桥、无 NDK 构建链 | **MVP 采用**。relay 与 PC Agent 共用 Rust `rd-protocol`；Android/Web 各自实现同一向量。 |
| **JNI cdylib（手写薄桥）** | 需 NDK + `cargo-ndk`（或手动 clang 链接）+ 每平台 ABI `.so` 打包进 APK + jni 版本/API 漂移维护（本次已见 0.22 破坏性变更）+ 跨 FFI 的线程/生命周期/异常边界 | **不纳入 MVP**；探针证明「可编译」，作为 post-MVP 选项（若协议校验/加密逻辑在 Kotlin 侧出现漂移再考虑）。 |
| **UniFFI** | 需引入 `uniffi` 宏/脚手架、`uniffi-bindgen` 生成 Kotlin/Swift 绑定、`cargo-ndk` 与 Xcode 构建集成；iOS 还需 macOS 构建环境 | **不纳入 MVP**。MVP 的 iOS 是 PWA/WKWebView 控制端，不需要 Rust 核心；Android 侧 Kotlin 实现成本低于引入 UniFFI 构建链。 |

**建议**：MVP 保持「Rust = relay + PC Agent + `crates/rd-protocol`；Android = Kotlin；iOS/Web = JS」；把 JNI/UniFFI 写入 post-MVP 备选（触发条件：协议校验在 Kotlin/JS 出现不一致或需要共享加密/编解码实现）。

---

## 6. 门禁结论与回退判断

| 门禁 | 结论 | 依据 |
|---|---|---|
| G1 工具链 | **通过** | rustc/cargo 1.100.1、rustup 1.29.3 可用（显式 PATH）；最小 crate 创建/构建/链接成功；中文路径 target 可链接；版本与耗时已记录。 |
| G2 relay PoC | **通过** | 4/4 集成测试通过；100×100 KB 帧 0 丢 0 乱序、179.2 ms（≈457 Mbit/s）、均值 ≈1.8 ms/帧（<50 ms）；非法帧/超限/背压/鉴权/会话/顶替/心跳覆盖；echo 6/6、rd-protocol 13/13。 |
| G3 Windows crates（t14 部分） | **编译与只读自检通过**；注入与 UIPI 待 pc-dev | xcap/enigo/scrap/windows 编译成功并运行；xcap ≈240 ms/帧（GDI）、scrap DXGI 31 ms/帧（静态桌面 WouldBlock）；注入 API 仅编译。 |
| 移动端复用 | **MVP 不纳入** | JNI 探针编译通过（jni 0.22 API 有破坏性变更）；无 NDK/target，未真机验证；UniFFI 未引入。 |

**回退结论**：不启用 ADR-001 §7 的 Python 回退。relay 与 PC Agent 继续 Rust；共享协议 crate 保持 Rust。Android 无 JDK/SDK 的环境限制仍按 ADR 处理（源码 + 静态校验 + 未验证清单），与本次结论不冲突。

---

## 7. 未验证 / 风险清单

1. **依赖下载耗时未单独计时**（registry 已热 56 MiB）；受限网络下的下载速度、镜像/离线 vendoring 未验证。
2. **Windows 输入注入未实际执行**：`SendInput` 与 `enigo` 的鼠标移动/点击/文本注入、UIPI（非管理员 → 提升窗口）、UAC 安全桌面、锁屏场景均未验证（探针刻意只读）；由 pc-dev 在安全区域验证并记录。
3. **JPEG 编码路径未探针**：xcap 输出 RGBA 16 MB，缩放到 960×540 并 JPEG 编码的耗时/画质未测（`image 0.25.10` 已在 lock）；PC Agent 的 ≥8 fps @960 目标需 pc-dev 实测。
4. **DPI**：`SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` 在探针进程返回 `ok=false`（原因未展开），坐标映射（物理 vs 逻辑）未做端到端验证。
5. **多显示器 / 负坐标 / 混合 DPI / 竖屏** 未测（本机单显示器 2560×1600 @1.5）。
6. **移动端**：无 Android NDK/target，JNI 库未交叉编译、未在 Android 加载；无 macOS/iOS 构建。
7. **非 Windows relay 构建/运行**（Linux/macOS）未验证；仅 Windows MSVC 实测。
8. **`scrap 0.5`** 为较旧的 DXGI 封装，维护活跃度与 RDP/多 GPU/DRM 场景行为未验证；需保留 xcap 回退。
9. **`relay-poc` 是 PoC**：未做 TLS、未托管 `clients/web` 静态资源、未做 `mode.get/state` 的真实模式协商（仅透传校验）、未做持久化的会话恢复；这些在正式 relay 任务实现。
10. **测试并发**：`cargo test` 默认多线程下各测试用独立随机端口，但 `--test-threads=1` 为稳妥运行方式；未做多连接压测（并发 100+ 客户端、内存/CPU 曲线）。

---

## 8. 复现命令

```powershell
$env:PATH = "D:\AItool\rust\cargo\bin;$env:PATH"
$env:CARGO_HOME = "D:\AItool\rust\cargo"
$env:RUSTUP_HOME = "D:\AItool\rust\rustup"
Set-Location "D:\Documents\远程桌面\experiments\rust"

rustc --version --verbose
cargo --version
rustup show

cargo test -p relay-echo-poc
cargo test -p relay-poc -- --test-threads=1
cargo test --manifest-path ..\..\crates\rd-protocol\Cargo.toml

cargo run -p winprobe          # 只读自检
cargo run -p winprobe -- dpi   # DPI 变体

cargo build --release -p relay-poc -p relay-echo-poc -p mobile-probe

# 启动耗时（release relay-poc，5 次取中位）
$env:RELAY_DB = "$env:TEMP\relay-poc-startup\r0.db"; $env:RELAY_PORT = "18787"
.\target\release\relay-poc.exe
```
