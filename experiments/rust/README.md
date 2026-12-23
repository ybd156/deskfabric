# experiments/rust — t14 Rust 技术栈 PoC（实验件，不进入发布构建）

> 结论与完整数据见 `docs/spikes/rust.md`。本目录只放可复跑的 PoC 与探针，**不是** `relay/`、`agents/pc/` 的生产实现。

## 目录

| crate | 作用 | 测试/运行 |
|---|---|---|
| `echo-poc`（包名 `relay-echo-poc`） | 最小 axum+tokio WebSocket 二进制帧 echo 服务（G2 第 1 步） | `cargo test -p relay-echo-poc`（6 个集成测试） |
| `relay-poc` | 中继核心 PoC：REST 注册/token 轮换/配对码 + WS `hello` 鉴权 + 会话生命周期 + 二进制帧校验/转发/背压 + `input` 校验转发 + 心跳 + SQLite 持久化（依赖 `crates/rd-protocol`） | `cargo test -p relay-poc -- --test-threads=1`（4 个集成测试）；`cargo run --release -p relay-poc` |
| `winprobe` | Windows 采集/输入 crate 编译与运行自检（`xcap 0.11` / `enigo 0.6` / `scrap 0.5` / `windows 0.101`） | `cargo run -p winprobe`（只读；不注入输入） |
| `mobile-probe` | JNI cdylib 编译探针（`jni 0.22`，导出 `Java_..._NativeBridge_echo`） | `cargo build --release -p mobile-probe` |

## 运行环境（本机实测）

Rust 工具链不在默认 PATH，需要显式设置：

```powershell
$env:PATH = "D:\AItool\rust\cargo\bin;$env:PATH"
$env:CARGO_HOME = "D:\AItool\rust\cargo"
$env:RUSTUP_HOME = "D:\AItool\rust\rustup"
Set-Location "D:\Documents\远程桌面\experiments\rust"
```

- rustc / cargo `1.100.1`，rustup `1.29.3`，host `x86_64-pc-windows-msvc`
- 已安装 target：`x86_64-pc-windows-msvc`、`wasm32-unknown-unknown`（**无** Android/iOS target）

## 复跑命令

```powershell
# G2：echo + relay 集成测试
cargo test -p relay-echo-poc
cargo test -p relay-poc -- --test-threads=1

# 共享协议 crate 向量（独立 crate，自带 Cargo.lock）
cargo test --manifest-path ..\..\crates\rd-protocol\Cargo.toml

# 手工冒烟：启动 relay-poc（默认 127.0.0.1:8787，RELAY_DB 指定 SQLite 文件）
$env:RELAY_DB = "relay-poc.db"; cargo run --release -p relay-poc
# 另开终端（同样设置 PATH）后可用 curl 探活：
#   curl.exe http://127.0.0.1:8787/healthz

# G3 探针：Windows 采集/输入 crate 自检（只读，不动鼠标键盘）
cargo run -p winprobe

# JNI cdylib 编译探针
cargo build --release -p mobile-probe
```

## 实测输出摘要（2026-12-23）

```
cargo test -p relay-echo-poc            -> 6 passed; 0 failed
cargo test -p relay-poc                 -> 4 passed; 0 failed (2.38s)
  g2_100_frames_100kb_forwarded:
    G2 OK: 100 frames × 102400 B (total 10242400 B) forwarded through relay in 179.2041ms
    (~457.2 Mbit/s incl. client validation); forwarded=100 dropped=0
  drop_oldest_backpressure:
    drop-oldest: sent=20 delivered=8 forwarded=8 dropped=12 seqs=[13..20]
rd-protocol vectors                     -> 13 passed; 0 failed

winprobe (2560x1600, scale=1.5):
  [windows 0.101] screen=2560x1600 cursor_pos=(191,1083) GetCursorPos_ok=true
  [xcap 0.11] Monitor::all -> 1 monitor in 0.03 ms; capture_image 2560x1600 rgba 16384000 B in 263.70 ms
  [xcap 0.11] warm capture ms: 250.7, 240.2, 237.9, 241.7
  [enigo 0.6] Enigo::new ok; main_display=Ok((2560, 1600)) location=Ok((430, 1124))
  [scrap 0.5] Display::all -> 1 display; frame ok on attempt 0: 16384000 B (bgra) in 31.10 ms (502.4 MiB/s)
  [scrap 0.5] next 10 immediate frame() calls on a static desktop: ok=0 would_block=10 other=0

release 产物：relay-poc.exe 3,605,504 B；relay-echo-poc.exe 1,317,376 B；mobile_probe.dll 352,256 B
release 启动（spawn → listening 行）：131/89/90/86/100 ms（中位 90 ms）；进程内 startup_ms 24–28 ms
clean-target release 构建（relay-poc + echo-poc + mobile-probe，registry 已缓存）：68.1 s
```

## 注意

- `target/`、`Cargo.lock` 之外的构建产物不入库；`Cargo.lock` 提交用于固定版本（G3 第 1 条）。
- `winprobe` 的 `SendInput` 与 `enigo` 注入调用**只编译不执行**；真实输入注入与 UIPI/UAC 边界由 PC Agent 任务在安全区域验证。
- `relay-poc.db`、`*.db-journal` 等运行期文件不入库（如生成请删除）。
