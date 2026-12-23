# Spike：Windows PC 采集与输入注入实测（t4 / spike-pc）

> **历史记录（2026-12-23）**：用户已裁定项目不使用 Python。本文件保留当时 Python 原型的实测数据作为设计证据；所有 Python 脚本已移除，正式实现为 Rust（`agents/pc/`）。文中的 `python ...` 命令与 `.py` 路径仅作历史记录，不再可执行。

- 状态：**已在本机 Windows 实测**（2026-12-23，真实桌面、单一 2560×1600 @150% 显示器、提权进程会话 1 console）。
- 适用版本：Windows 10 22H2（10.0.19045）/ Windows 11（API 相同，本机仅 Win10 实测）。
- 关联：`docs/PROTOCOL.md` §5.5/§5.6/§6/§7/§9、`docs/ARCHITECTURE.md` §5.5、`docs/ADR-001-stack.md` G3、后续实现 t14（`agents/pc/`）。
- 实验资产：`experiments/pc/`（脚本 + `results/*.json` 原始结果，见 §11）。

## 0. 结论速览（TL;DR）

1. **采集**：`GDI BitBlt`（ctypes 直调 `BitBlt` 到 DIB 段）与 Pillow `ImageGrab` 像素级一致（平均绝对差 0.0019/255，差异>8 的像素占 0.0017%），但 GDI 更快、可控。全屏 2560×1600 单帧：**GDI 57.7 ms 均值（17.3 fps 上限）**，ImageGrab 65.9 ms（15.2 fps）。固定底噪 ≈ 28–30 ms（640×400 区域也要 30.8 ms）。瓶颈在抓屏，JPEG 编码只占 0.7–2.4 ms。
2. **协议预设实测（2560×1600 → 缩放 → JPEG，GDI 全屏抓取 + Pillow 缩放编码）**：

   | preset | 目标（PROTOCOL §9） | 实测输出 | 单帧耗时 mean（抓取/缩放/编码） | 实测 fps | 达 8/12/15 fps? | JPEG 大小 |
   |---|---|---|---|---|---|---|
   | `low` | 640 长边 / 8 fps / q55 | 640×400 | 66.7 ms（43.5 / 22.6 / 0.67） | 15.0 | ✅ | 17.1 KiB |
   | `balanced` | 960 / 12 fps / q65 | 960×600 | 67.9 ms（40.4 / 26.1 / 1.34） | 14.7 | ✅ | 39.1 KiB |
   | `high` | 1280 / 15 fps / q72 | 1280×800 | 71.0 ms（39.4 / 29.2 / 2.38） | 14.1 | ❌（差 0.9） | 70.1 KiB |

   - Python 原型单线程流水线的**硬上限约 14–15 fps**；`high` 预设（15 fps）在 2560×1600 源上差一点达不到，协议自适应降级阈值是 `actual_fps < 0.6×fps`（9 fps），不会误触发，但 `stream.state.actual_fps` 会如实报 14 左右。
   - **StretchBlt 直接缩放抓取**可把 `balanced` 提到 18.8 fps（HALFTONE，画质 30.75 dB vs Pillow BILINEAR）或 27.9 fps（COLORONCOLOR，25.29 dB 画质明显差）；`high` HALFTONE 12.4 fps / COLORONCOLOR 23.3 fps。**推荐 Rust 版用「GDI 抓取 → 缩放 → JPEG」并考虑 StretchBlt HALFTONE 或 DXGI 降低抓屏开销**；Python 回退版保持 Pillow BILINEAR。
3. **DPI 感知**：进程不声明 DPI 感知时虚拟屏是 1707×1067（逻辑像素，150% 缩放），坐标与物理像素混用会错位（光标读回 [800,666] vs 物理 [1200,999]）。**必须在创建任何窗口前调用 `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)`**（实测成功，句柄 0x22 → awareness=2，虚拟屏 2560×1600，与物理一致）。Pillow `ImageGrab` 在 unaware 子进程里仍返回 2560×1600 物理像素，但子进程坐标仍为逻辑坐标 → 采集与注入必须同一进程、同一感知级别。
4. **多显示器**：本机仅 1 台（`\\.\DISPLAY1` 主屏，rect [0,0,2560,1600]，work [0,0,2560,1540]，144 DPI=150%）。代码用 `EnumDisplayMonitors` + `GetDpiForMonitor` 枚举，MVP 只采主屏（PROTOCOL §9）；混合 DPI 多屏未实测。
5. **输入注入（SendInput）**：16 项自检 15 pass + 1 info（emoji 代理对）。绝对移动 7/7 点误差 0 px（一次命中）；左键注入→目标收到事件延迟 3.8 ms（中位 ~0.7 ms，50 连点 p95 22.9 ms）；滚轮 ±120 正确；组合键（Shift+A）、扫描码、Backspace/方向键、Return 全通过；**Unicode 文本（含中文）整批 200 字符一次 `SendInput` 6.55 ms 且逐字一致**；**相对移动受系统指针加速影响（请求 +37,+23 → 实际 +98,+61），必须用绝对坐标**；**非 BMP 字符（emoji U+1F600）经 `KEYEVENTF_UNICODE` 代理对发送，目标 Tk 输入框未收到字符（info）→ 文本动作对非 BMP 不作保证，MVP 可按 BMP 处理并在文档注明**。
6. **UIPI（完整性级别）实测**：**Medium 完整性进程的 `SendInput` 对 High（提权）前台窗口完全无效**——`SendInput` 返回成功、前台确认为目标、光标在目标输入框上、点击+文本都发出，但目标窗口收到 0 个按键/鼠标事件（只有 Tk `focus_force` 的 2 个 focus 事件）；同一目标由 High 完整性协调者（提权）注入则点击+18 字符全部到达。Medium→Medium（计划任务自身起的目标窗口）注入也全部到达（对照组）。
   - **结论：PC Agent 必须提示用户「以管理员身份运行」，否则无法控制以管理员身份运行的应用/系统 UAC 窗口；非提权运行时 capabilities 或错误码需如实反映（对 High 前台窗口的输入会被静默丢弃，`SendInput` 不报错）。**
   - 附带观察：当光标被真实用户移开、High 窗口在前台时，medium 进程调用 `SetCursorPos` 返回 `False` 且光标未动（1 次观察；脚本只在确认光标在目标上时才点击，避免误点其他窗口）。
7. **安全桌面 / 锁屏 / 会话**：本机常态 `input desktop = Default`、`secure_desktop_active=false`、会话 1 console Active、非远程会话。**Win+L / UAC 安全桌面切换未在自动化中主动触发**（会锁住当前工作机），`probe_limits.py --watch` 已实现桌面名/安全桌面状态轮询与切换检测（实测 4 s 8 样本 1 次起始事件），人工验证步骤见 §7.3。预期：安全桌面激活时 `OpenInputDesktop("Default")` 失败或桌面名变为 `Winlogon`，`BitBlt` 抓屏为黑/失败、`SendInput` 无效 → Agent 必须检测并暂停推流 + 上报（不得把黑帧当正常画面）。
8. **Rust 等价实现（供 spike-rust / PC Agent）**：采集用 `windows`/`windows-sys` 直调 GDI（`GetDC(NULL)`/`BitBlt`/`CreateDIBSection`/`StretchBlt`）风险最低且与本次 Python 实测同路径；`xcap`/`windows-capture` 为候选但需 spike-rust 验证（API 变动、DXGI 在锁屏/安全桌面返回黑帧、Win10 19045 上 Desktop Duplication 需 DXGI 1.2+）。注入用 `windows` 的 `SendInput`（`INPUT`/`KEYBDINPUT`/`MOUSEINPUT`，`KEYEVENTF_UNICODE`、`MOUSEEVENTF_ABSOLUTE|VIRTUALDESK`）。风险清单见 §8。
   与 t14 的 Rust 实测合并结论（`docs/spikes/rust.md` §3）：`scrap 0.5`（DXGI）首帧 31.1 ms@2560×1600，但**静态桌面连续 10/10 返回 `WouldBlock`（变化驱动）**→ 主路径用 scrap 时必须把 `WouldBlock` 当作「无新帧」：复用上一帧按目标 fps 节奏发送或等待下一帧；`xcap 0.11` 本机走 GDI，**稳态 238–251 ms/帧（≈4 fps）**，只能作回退/单帧；`windows` 0.101 的 `SendInput` 与 `enigo 0.6` 仅编译通过、**注入未执行**；`SetProcessDpiAwarenessContext` 在 winprobe 里返回 `ok=false`（原因未展开）→ Rust Agent 须以 manifest `PerMonitorV2` 或进程最早处设置并校验返回值。**Rust 侧的真实注入/UIPI/DPI 验证留待 t8（或 t14 补充），本 spike 的实测结论来自 Python + ctypes 路径，两者调用同一 Win32 API。**

## 1. 测试环境

| 项 | 值 |
|---|---|
| OS | Windows 10 22H2（`Windows-10-10.0.19045-SP0`，`Multiprocessor Free`） |
| 机器 | LENOVO 82JQ，AMD Ryzen 7 5800H（16 逻辑核），NVIDIA RTX 3060 Laptop + **GameViewer Virtual Display Adapter**（2560×1600 虚拟显示器，驱动 15.6.5.199） |
| 显示 | 1 台显示器 `\\.\DISPLAY1` 主屏，rect `[0,0,2560,1600]`，work `[0,0,2560,1540]`，DPI 144（150% 缩放） |
| 会话 | session 1，`console`，Active，用户 `Z`，非远程会话（`remote_session=false`） |
| 进程 | 协调者/采集/注入进程为**提权**（High，`S-1-16-12288`），DPI 感知 PMv2（0x22） |
| 运行时 | Python 3.12.14，Pillow 12.3.0，numpy 2.3.5 |
| 桌面 | 真实交互桌面（测试期间用户在动鼠标/有 Chrome 窗口）——光标是共享资源，见 §7.1 |

> 说明：显示器是虚拟显示适配器（GameViewer），全屏 BitBlt 的 ~28–30 ms 固定开销可能与此有关；在物理 GPU 直连显示器或 RDP 会话中数值会不同。结论以「同一台机器上不同方案的相对比较」为主。

## 2. 实验脚本与复现命令

所有脚本在 `experiments/pc/`，在仓库根目录用 `python experiments\pc\<script>.py` 运行，结果写到 `experiments/pc/results/<name>.json`（UTF-8）。

| 脚本 | 作用 | 复现命令 |
|---|---|---|
| `probe_env.py` | 环境/DPI/显示器/会话/完整性/Pillow 子进程感知 | `python experiments\pc\probe_env.py` |
| `bench_capture.py` | 采集方式对比（ImageGrab/GDI/区域/编码/管线/脏区变化） | `python experiments\pc\bench_capture.py` |
| `bench_presets.py` | 按 PROTOCOL §9 三预设端到端（抓取→缩放→JPEG→帧头自检），含缩放滤镜与 StretchBlt 对比 | `python experiments\pc\bench_presets.py` |
| `verify_input.py` | SendInput 16 项自检（移动/点击/滚轮/键/文本/连发/批量） | `python experiments\pc\verify_input.py` |
| `probe_limits.py` | 权限/桌面/锁屏状态快照；`--watch N` 轮询检测桌面切换 | `python experiments\pc\probe_limits.py [--watch 30]` |
| `uipi_test.py` | UIPI 边界：Medium 计划任务进程 vs High 前台窗口；High 对照；Medium→Medium 对照 | `python experiments\pc\uipi_test.py` |
| `target_window.py` | 测试靶窗口（Tk：记录 focus/键/鼠标/输入框事件到 JSONL），被上面脚本启动 | 由测试脚本调用 |
| `sat_input.py` | SendInput 封装库（鼠标/键盘/文本/扫描码/组合键） | 库 |
| `gdi_capture.py` | GDI BitBlt 采集封装（全屏/区域/StretchBlt） | 库 |
| `common.py` | DPI 感知、显示器枚举、会话/完整性/桌面/前台查询、结果落盘 | 库 |
| `frame_header.py` | PROTOCOL §7 24 字节帧头编解码 + 校验 + 自检（18 项） | `python experiments\pc\frame_header.py` |

## 3. 屏幕采集

### 3.1 采集方式对比（`results/capture_bench.json`，全屏 2560×1600，60 次，warmup 5）

| 方式 | 单帧 mean | p50 | p95 | max | 折算 fps | 备注 |
|---|---|---|---|---|---|---|
| Pillow `ImageGrab.grab()`（全屏 PNG 路径） | 65.9 ms | 66.8 | 86.2 | 95.7 | 15.2 | 简单、无需 ctypes；每帧额外分配 |
| GDI `BitBlt` → 32bpp DIB（原始 BGRA 16.4 MB/帧） | 57.7 ms | 56.8 | 75.0 | 91.9 | 17.3 | 复用 DIB 段；与 ImageGrab 像素一致 |
| GDI 区域 1280×800 | 36.2 ms | 33.1 | 47.7 | 58.0 | — | 固定开销占大头 |
| GDI 区域 640×400 | 30.8 ms | 33.2 | 41.3 | 42.4 | — | 同上 |
| GDI 区域 256×256 | 30.0 ms | 33.1 | 41.9 | 42.8 | — | 固定底噪 ≈ 28–30 ms |

- **一致性**：GDI 与 ImageGrab 同帧比较 mean_abs_diff=0.0019（/255），diff>8 像素比 1.7e-5 → 两者内容等价（ImageGrab 在 Windows 上本身也走 GDI BitBlt）。
- **结论**：MVP 用 GDI BitBlt（可复用缓冲、可 StretchBlt 一步缩放、可限定主屏区域）。固定 30 ms 底噪意味着「只抓变化区域」收益巨大（见 §3.5），但 PROTOCOL §7 要求每帧完整 JPEG，MVP 不做局部帧，仅在 Rust 版可考虑 DXGI Desktop Duplication（脏矩形由系统给）。

### 3.2 编码（全屏 2560×1600 原始帧 → 单帧编码，15 次）

| 编码 | 质量 | 耗时 mean | 大小 | bpp | PSNR |
|---|---|---|---|---|---|
| JPEG (Pillow, 4:2:0) | q40 | 7.9 ms | 205.5 KiB | 0.411 | 32.13 dB |
| JPEG | q60 | 7.95 ms | 250.5 KiB | 0.501 | 33.34 dB |
| JPEG | q75 | 8.54 ms | 309.4 KiB | 0.619 | 34.53 dB |
| JPEG | q85 | 8.60 ms | 384.3 KiB | 0.769 | 35.62 dB |
| JPEG | q92 | 8.85 ms | 492.4 KiB | 0.985 | 36.41 dB |
| WebP method 0 | q75 | 106.5 ms | 202.4 KiB | — | — |
| WebP method 4 | q75 | 441.7 ms | 153.9 KiB | — | — |

- 全屏直接编码 JPEG 约 8–9 ms；WebP 慢 12–50 倍 → **协议选 JPEG 正确**。
- 缩放后编码几乎可忽略：960×600 约 1.3 ms（39 KiB），1280×800 约 2.4 ms（70 KiB）。

### 3.3 端到端预设（`results/preset_bench.json`，每预设 12 样本，源 2560×1600，Pillow BILINEAR，JPEG 4:2:0）

| preset | 输出尺寸 | 抓取 ms | 缩放+编码 ms | 合计 ms（p95） | fps（按均值） | 达标 | 大小 KiB |
|---|---|---|---|---|---|---|---|
| `low` (640/8/q55) | 640×400 | 43.5 | 22.6（缩放 22.6 + 编码 0.67） | 66.7（69.2） | 15.0 | ✅ 8 | 17.1 |
| `balanced` (960/12/q65) | 960×600 | 40.4 | 26.1（26.1 + 1.34） | 67.9（71.2） | 14.7 | ✅ 12 | 39.1 |
| `high` (1280/15/q72) | 1280×800 | 39.4 | 29.2（29.2 + 2.38） | 71.0（81.5） | 14.1 | ❌ 15（差 0.9） | 70.1 |

- 参考管线：GDI 全屏 → JPEG q75 = 60.1 ms（16.6 fps，242.5 KiB）；ImageGrab 全屏 → JPEG q75 = 68.9 ms（14.5 fps，261.2 KiB）。
- Pillow 缩放耗时偏高（22–29 ms）：`Image.resize(BILINEAR)` 在 numpy 之外走通用路径；Rust 用 `fast_image_resize` 或 StretchBlt 可省掉。
- `stream.state.actual_fps` 在 Python 原型上预计 14–15；自适应降级规则（PROTOCOL §9：3 s 内 actual_fps < 0.6×fps 或 10 帧平均耗时 > 1.5×帧预算）在 `high` 下不会触发（14.1 > 9；71.0 ms < 100 ms），仅当系统负载明显升高才降档。
- 帧头自检：`frame_header.py` 18 项全过（含 Golden vector、seq 回绕、越界/长度/魔数/EOI 校验）。

### 3.4 缩放滤镜与 StretchBlt（balanced 960×600）

Pillow 滤镜（resize+encode，6 样本；PSNR 相对 LANCZOS）：

| 滤镜 | 耗时 mean | JPEG KiB | PSNR vs LANCZOS |
|---|---|---|---|
| NEAREST | 2.83 ms | 50.0 | 25.26 dB（锯齿明显） |
| BOX | 13.69 ms | 43.7 | 33.32 dB |
| **BILINEAR（选型）** | 20.95 ms | 39.1 | 34.85 dB |
| HAMMING | 21.66 ms | 41.9 | 35.65 dB |
| BICUBIC | 32.96 ms | 42.1 | 39.20 dB |
| LANCZOS（参考） | 46.66 ms | 43.1 | — |

StretchBlt（GDI 从屏幕 DC 直接 HALFTONE/COLORONCOLOR 缩到目标尺寸后编码，6 样本）：

| 预设:模式 | 抓取+缩放 ms | 编码 ms | 合计 ms | fps | JPEG KiB | 画质 PSNR（vs Pillow BILINEAR q 结果） |
|---|---|---|---|---|---|---|
| balanced:HALFTONE | 51.0 | 1.2 | 53.2 | 18.8 | 47.7 | 30.75 dB |
| balanced:COLORONCOLOR | 33.8 | 1.3 | 35.9 | 27.9 | 50.0 | 25.29 dB |
| high:HALFTONE | 76.3 | 2.4 | 78.7 | 12.4 | 87.9 | — |
| high:COLORONCOLOR | 38.6 | 2.4 | 41.0 | 23.3 | 86.8 | — |

- 取舍：HALFTONE 画质可接受（30.75 dB）且 balanced 达 18.8 fps；COLORONCOLOR 快但画质差（文字/界面 25.3 dB 可见劣化）。`high` 用 HALFTONE 反而更慢（12.4 fps）。
- **建议**：Rust 版默认 `GDI BitBlt 全屏 → StretchBlt HALFTONE`（balanced/high 分别约 19/12 fps）或 `fast_image_resize`（如 Pillow BILINEAR 的 26–29 ms 降到数 ms），由 spike-rust 定；Python 回退版用 Pillow BILINEAR（实测 14–15 fps 满足 low/balanced）。

### 3.5 画面变化量（脏区线索）

300 ms 间隔两帧全屏比较：变化像素（>8）占比 0.00021，变化包围盒 `[1864,362,369,39]`（369×39）。说明桌面大部分静止——MVP 协议每帧完整 JPEG 下不利用，但可作为后续 v1.1「局部更新帧」的依据；`frame_churn_300ms` 已记录在 `results/capture_bench.json`。

### 3.6 DPI 感知与多显示器（`results/env_probe.json`）

| 项 | 未声明感知（unaware） | PMv2（`SetProcessDpiAwarenessContext(0x22)`） |
|---|---|---|
| 进程 awareness | 0（unaware，句柄 0x6010） | 2（per-monitor-aware，句柄 0x22） |
| 虚拟屏 | 1707×1067 | 2560×1600 |
| 光标读回（同一物理位置） | [800,666] | [1200,999] |
| 显示器 DPI | — | 144（150%），`GetDpiForMonitor` 有效 |

- 提升调用在创建任何窗口前执行返回成功（`last_error=0`）。
- Pillow 子进程：unaware 子进程 `ImageGrab` 抓到的仍是 2560×1600（物理像素），但该子进程的 awareness 仍为 0、坐标仍逻辑 → **采集与注入必须在同一进程内、且已声明 PMv2**；否则「按抓到的宽高归一化坐标 → SendInput 绝对坐标」会错位（150% 时偏差 1.5 倍）。
- 多显示器：`EnumDisplayMonitors` + `GetDpiForMonitor` 枚举到 1 台；MVP 采主屏（PROTOCOL §9）。`GetSystemMetrics(SM_XVIRTUALSCREEN…)` 用于 SendInput 绝对坐标的虚拟桌面归一化（`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`，0..65535 映射）。
- 混合 DPI 多屏、运行中改缩放/换分辨率未实测（`WM_DPICHANGED` 处理列入 Rust 版注意事项，见 §8）。

## 4. 输入注入（SendInput）实测（`results/input_verify.json`）

测试靶：Tk 窗口 `t4-input-target`（位于 [1660,980] 760×460，输入框中心物理像素 [2051,1063]），事件写 JSONL；注入进程 High + PMv2。16 项：15 pass，1 info，0 fail。

| # | 项 | 结果 | 实测数据 |
|---|---|---|---|
| 1 | 前台靶窗口 | pass | `GetForegroundWindow` 根窗口 = 靶 hwnd |
| 2 | 绝对移动精度（7 点：屏角/中心/右下/窗内/输入框） | pass | 全部 err=0 px，1 次命中（`MOUSEEVENTF_ABSOLUTE|VIRTUALDESK`，虚拟屏 2560×1600 → 0..65535 归一化） |
| 3 | 左键点击 | pass | 靶收到 btn-down/up，注入→事件延迟 3.77 ms，1 次命中 |
| 4 | 右键点击 | pass | 延迟 24.5 ms（含靶窗口右键处理） |
| 5 | 双击 | pass | 2 次 btn-down，间隔 116 ms（= 系统双击时间 500 ms 内） |
| 6 | 滚轮 | pass | delta +120 / −120 各收到 |
| 7 | 相对移动 | pass（有注意） | **受指针加速影响**：请求 (+37,+23) → 实际 (+98,+61)；(+10,0)→(+15,0)；分 10 步 (6,3)→(+86,+43)。**结论：不用相对移动做精确定位** |
| 8 | Unicode 文本 | pass | `KEYEVENTF_UNICODE` 逐 UTF-16 单元发送，中文+ASCII 混合逐字一致（"Hello, 世界! 123"） |
| 9 | 特殊键（Backspace / ←） | pass | 输入框回退与光标左移符合预期 |
| 10 | Return | pass | 输入框触发回车事件 |
| 11 | Shift+A 组合键 | pass | 得到 "A" |
| 12 | 扫描码注入（`KEYEVENTF_SCANCODE`） | pass | 得到 "b" |
| 13 | emoji 代理对（U+1F600） | **info** | 以两个 `KEYEVENTF_UNICODE` 代理单元发送；靶 Tk 输入框未收到任何字符（`got_codepoints=[]`）。**非 BMP 字符经 SendInput Unicode 不保证到达**；MVP `text` 动作可按 BMP 交付，非 BMP 建议客户端过滤或 host 降级 |
| 14 | 50 连击（点击突发） | pass | 50/50 到达；延迟 mean 2.85 ms，p50 0.67，p95 22.9，max 24.4 |
| 15 | 200 字符批量文本 | pass | 一次 `SendInput` 6.55 ms；目标 200/200 逐字一致 |
| 16 | 中键点击 | pass | 延迟 20.9 ms |

- 竞争/重试：`contention.cursor_retries=0, foreground_retries=0, test_retries=0`（真实桌面无其他输入干扰时一次通过）；结束后光标恢复到原始位置 [2000,1000]。
- **协议映射落地**（PROTOCOL §5.6/§6）：
  - 归一化 `(x,y)` → `px = min(max(floor(x*W),0),W-1)`、`py` 同理（W,H = 帧头宽高，即采集主屏物理像素）。
  - `pointer.move/click/down/up`：先绝对移动再按键（`mouse_button` down/up，click 含 20 ms hold）；`count=2` 用系统双击间隔内的两次 down/up。
  - `pointer.scroll`：`delta_y` 每 notch = `WHEEL_DELTA`=120（`delta_x` 用 `MOUSEEVENTF_HWHEEL`）。
  - `pointer.drag`：按下 → 按 `duration_ms` 线性插值绝对移动（≥8 步）→ 抬起。
  - `key`：VK 映射表见 PROTOCOL §6.2（`Dpad*`→方向键、`Back/Escape`→VK_ESCAPE、`Menu`→VK_APPS、`Enter/DpadCenter`→VK_RETURN、`Home`→VK_HOME、`Space`→VK_SPACE、`PageUp/PageDown`→VK_PRIOR/VK_NEXT、`Insert/Delete/End/Tab/Backspace`、`F1..F12`→VK_F1..F12）；`modifiers` 先按下再按键再释放（逆序）。
  - `text`：`KEYEVENTF_UNICODE` 每 UTF-16 单元 down/up（批量一次 SendInput）；BMP 内可靠；非 BMP 不保证。

## 5. 权限限制与失败边界

### 5.1 UIPI：完整性级别与前台窗口（`results/uipi_test.json`）

**机制**：Windows UIPI 按完整性级别（IL）隔离窗口消息与输入注入：低 IL 进程的 `SendInput` 对高 IL 前台窗口被系统丢弃（`SendInput` 仍返回成功）。

**验证方法**（`uipi_test.py`，需协调者提权运行）：
1. 协调者（High）用 `schtasks /create … /rl limited` + `/run` 启动 Medium 完整性的一次性计划任务（`--role self`），该任务起自己的靶窗口并用 SendInput 操作 → **对照组 Medium→Medium**。
2. 协调者起提权靶窗口（High，子进程），置前台。
3. 协调者预先把光标放到靶输入框中心，再启动 Medium 任务（`--role send`）：它先确认前台=目标、把光标（必要时 SendInput 绝对移动）放到目标输入框上、左键点击 + 输入 `uipi-medium-probe`。
4. 协调者统计靶窗口事件；再用 High 权限（协调者自己）对同一靶窗口点击+输入 `uipi-control-probe` → **对照组 High→High**。

**结果（2 次完整运行一致）**：

| 步骤 | 结果 |
|---|---|
| Medium 计划任务自身属性 | integrity=Medium（0x2000，非提权），session 1，input desktop Default；调度到出结果 0.64–0.83 s |
| Medium→Medium（对照） | ✅ 光标移动、点击、文本 `uipi-medium-selftest` 全部到达（btn-down 1、btn-up 1、key-down 40、key-up 40、entry 40） |
| Medium→High（前台确认为 High 靶，光标在输入框上，已点击+发送文本） | ❌ 靶窗口只收到 2 个 focus 事件（Tk `focus_force`），**0 个鼠标/键盘事件，entry 为空**；Medium 进程 `sent_mouse=true, sent_text=true`、无报错 |
| High→High（对照） | ✅ 点击 + `uipi-control-probe` 全部到达（btn-down 1、btn-up 1、key-down 36、key-up 36、entry 36） |

**结论与对 PC Agent 的要求**：
- **必须提示/检测提权**：非管理员运行时，用户能看见画面但**无法控制任何提权窗口（任务管理器、UAC 提示、以管理员运行的应用）**，且 `SendInput` 不报错 → Agent 只能「静默失败」。建议：
  - 启动时检测自身是否提权（`GetTokenInformation(TokenElevation)` / IL），在 `capabilities` 与日志中暴露；非提权时客户端 UI 明确警告。
  - 安装/启动脚本以「以管理员身份运行」为默认建议（`requireAdministrator` manifest 或用户手动右键）。
  - 若检测到前台窗口属于更高 IL 进程（`GetWindowThreadProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `GetTokenInformation(TokenIntegrityLevel)`，本脚本 `integrity_of_pid()` 已实现），可在执行输入前拒绝并回 `error ACTION_FAILED`（带原因 `elevated_foreground`），而不是静默丢弃——**这是本 spike 给 PC Agent 的落地建议（协议错误码不需要新增）**。
- 附带观察：当 High 窗口在前台、光标被真实用户移开时，Medium 进程 `SetCursorPos` 返回 `False` 且光标未移动（1 次观察）。脚本设计为「只有确认光标已在目标上才点击」，否则只走键盘通道并如实记录，避免误点桌面其他窗口。
- 计划任务的三个工程坑（脚本已规避，写入 Rust 版/部署文档）：
  1. `schtasks /tr` 经 ANSI/OEM 代码页存储 → 含中文的路径（`D:\Documents\远程桌面`）被破坏；须把脚本复制到 ASCII 临时目录执行。
  2. `schtasks /tr` 约 261 字符上限且**静默截断**：实测 260 字符命令行 → 退出码 0 但结果文件不写；234 字符可用；最终用 `--role self --job <短目录>` 压到 207 字符（脚本内 >240 字符即抛错）。
  3. `tempfile.mkdtemp()` 建的目录 ACL 只给 SYSTEM/Administrators/Owner → Medium 用户无法读写；改用 `%TEMP%` 下 `os.makedirs` 继承用户 ACL（`shared_dir()`）。

### 5.2 安全桌面（UAC 提示 / Ctrl+Alt+Del / 锁屏）

- **未在自动化中主动触发**（会锁住当前工作机，且需要用户交互）；以下为机制说明 + 检测手段，须在验收时人工按 §7.3 复测。
- 机制：Win+L 锁屏、Ctrl+Alt+Del、UAC 同意提示会把**输入桌面**切换到 `Winlogon` 安全桌面（`input desktop != "Default"`）。此时：
  - `OpenInputDesktop(0, FALSE, DESKTOP_READOBJECTS|DESKTOP_SWITCHDESKTOP)` 可能失败或打开的桌面名不是 `Default`；`GetUserObjectInformation(UOI_NAME)` 返回 `Winlogon`；
  - `BitBlt` 从屏幕 DC 抓取会得到黑帧或失败（不能把黑帧当正常画面推流）；
  - `SendInput` 注入被安全桌面隔离，无效；
  - 会话状态（`WTSRegisterSessionNotification`）会收到 `WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK`、`WTS_CONSOLE_DISCONNECT` 等。
- `probe_limits.py` 已实现：`input_desktop_info()`（`OpenInputDesktop` + `GetUserObjectInformation` 名称，失败记录 `open_input_desktop_ok=false`）、`secure_desktop_active`（桌面名非 Default 或打开失败）、`session_info()`（`ProcessIdToSessionId` + `WTSQuerySessionInformation` connect_state/protocol）、`screen_saver_running()`。`--watch N` 每 0.25 s 采样并记录 `input_desktop`/`secure_desktop_active`/`foreground`/`cursor` 变化；实测 4 s 8 样本、1 次起始事件（`Default`、Chrome 前台）。正常态快照：`input_desktop=Default, open_ok=true, secure_desktop_active=false, remote_session=false`。
- **对 PC Agent 的要求**：
  - 采集循环每次抓帧前检查输入桌面/会话状态；`OpenInputDesktop` 失败或桌面名非 `Default` → **暂停推流**，向 controller 发 `error`（如 `ACTION_FAILED`/`SESSION_LOCKED` 语义，按 PROTOCOL §10 现有错误码选择；若无合适码，按协议约定发 `error{code:"ACTION_FAILED", retryable:true}` 并说明 `locked`）或直接 `session.close` 原因由协议约定；恢复后重新开始推流。
  - 采集到全黑帧且桌面名异常时不得当作正常画面继续推送。
  - 锁屏期间输入动作一律回错误，不排队重放（避免解锁后误操作）。

### 5.3 会话与 RDP

- 本机：session 1 console、Active、非远程会话。Agent 必须跑在**用户交互会话**里（服务会话 0 抓不到用户桌面、也注入不了）。
- 通过 RDP 连接时，物理会话可能变为断开（`WTSDisconnected`），`BitBlt` 可能失败或黑帧；RDP 会话内运行 Agent 则操作的是 RDP 虚拟桌面（可用但分辨率随客户端变化）。`probe_limits` 的 `remote_session` 字段可用于检测（`GetSystemMetrics(SM_REMOTESESSION)`）。
- 用户切换/快速用户切换：会话断开，同上按「非活动会话」暂停推流。
- 屏幕保护：`screen_saver_running()` 已检测；屏保时桌面仍可抓但内容为屏保，输入可唤醒（与锁屏不同，不切安全桌面）。

### 5.4 其它边界

- **DPI/分辨率在运行中变化**（`WM_DPICHANGED`/`WM_DISPLAYCHANGE`）：需重新枚举主屏 rect 并重建 DIB；否则抓取区域错位或黑边。Python 原型未实现（`bench` 期间分辨率未变）；Rust 版须处理。
- **会话 0 / 无交互桌面**：服务方式运行会失败，部署须为当前用户登录后的启动项/计划任务（交互式）。
- **全屏独占游戏 / 受保护内容**：GDI BitBlt 抓到的可能是黑帧（与 TV 的 FLAG_SECURE 类似），DXGI 亦可能黑；属已知限制，UI 提示。
- **输入速率**：单次 `SendInput` 可一次提交 200 字符（6.5 ms）；协议限速 60 条/秒，host 端无需额外节流。
- **多显示器**：MVP 只主屏；若主屏与副屏坐标不同，`SendInput` 绝对坐标需按虚拟桌面（`SM_XVIRTUALSCREEN` 等）归一化——`sat_input._normalize_abs` 已按虚拟屏做，`verify_input` 在单屏下验证通过；多屏未实测。

## 6. 协议对齐核对

| 协议条目 | 实测/实现状态 |
|---|---|
| §5.6 归一化坐标 `[0,1]` → px | 已实现（`floor(x*W)` 钳制到 `[0,W-1]`）；`verify_input` 用物理像素直接验证等价 |
| §6.1 动作表（move/click/down/up/scroll/drag/key/text） | SendInput 原语全部验证；drag 线性插值未单独自检（由绝对移动+按下/抬起组合，风险低） |
| §6.2 键码枚举映射 | VK 映射表已在 `sat_input.py`/`verify_input.py` 覆盖 Enter/Escape/Tab/Backspace/Delete/Insert/Home/End/PageUp/PageDown/方向键/Space/F1–F12/修饰键；`Menu`→VK_APPS、`Dpad*`→方向键未逐键自检（同 VK 路径） |
| §7 帧头 24 字节 | `frame_header.py` 自检 18/18 通过（含 Golden vector） |
| §7 JPEG 载荷 | Pillow JPEG（SOI/EOI 完整）通过 `validate_frame`；大小 17–70 KiB（≤524264 上限） |
| §9 预设与硬上限 | 见 §3.3；`high` 15 fps 在本机 Python 原型差 0.9 fps |
| §9 自适应降级 | 未在真实 relay 会话中跑；`actual_fps` 采样逻辑归 PC Agent 实现（t14） |
| 错误码 `UNSUPPORTED_ACTION` / `ACTION_FAILED` | UIPI 静默失败 → 建议 host 执行前检测目标窗口 IL 并回 `ACTION_FAILED`（见 §5.1） |

## 7. 人工复测步骤（安全桌面/锁屏）

1. 终端 A（普通或提权均可）：`python experiments\pc\probe_limits.py --watch 60`，保持运行。
2. 终端 B：`python experiments\pc\uipi_test.py` 可先跑一遍确认正常态。
3. 在 60 s 内依次：按 `Win+L` 锁屏（等 3 s）→ 解锁登录；按 `Ctrl+Alt+Del`（等 2 s）→ 返回；触发一次 UAC（例如运行一个需要提权的程序，等 3 s）→ 取消。
4. 查看输出/`results/desktop_watch.json`：`input_desktop` 应出现 `Winlogon` 或 `open_input_desktop_ok=false`、`secure_desktop_active=true` 的采样段，随后回到 `Default`。
5. 若需验证「锁屏/安全桌面时抓屏黑帧、注入无效」，可在锁屏前后各运行一次 `python experiments\pc\verify_input.py` 观察失败表现（锁屏时脚本无法完成会超时/失败——属预期）。

## 8. Rust 等价实现：crate / API 风险清单（供 spike-rust 与 t14）

| 能力 | 推荐 crate/API（`windows` 或 `windows-sys`） | 风险与注意 |
|---|---|---|
| DPI 感知 | `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`（user32） | 必须在创建任何窗口/线程 UI 前调用；Win10 1703+ 才有 V2；失败回退 `SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE)`；**t14 winprobe 调用返回 `ok=false` 且未取错误码 → t8 须改用 app manifest 的 `dpiAwareness=PerMonitorV2` 或在进程最早处调用并检查 `GetLastError`** |
| 显示器枚举 | `EnumDisplayMonitors` + `GetMonitorInfoW` + `GetDpiForMonitor`（shcore） | 混合 DPI 多屏需每屏 DPI；MVP 只主屏，但坐标映射用虚拟桌面 rect |
| 抓屏 | `GetDC(NULL)` / `CreateCompatibleDC` / `CreateDIBSection`（top-down 32bpp BGRA）/ `BitBlt(SRCCOPY)`；或 `StretchBlt(HALFTONE)` 一步缩放 | ① 每帧 16.4 MB 拷贝（2560×1600），复用 DIB 段避免分配；② 固定 ~30 ms 开销，若需 >15 fps 需 `IDXGIOutputDuplication`（DXGI Desktop Duplication，Win8+）：需处理 `DXGI_ERROR_ACCESS_LOST`（锁屏/切分辨率/全屏切换）、安全桌面返回黑帧、无 GPU 的 RDP 会话回退 GDI；③ `BitBlt` 返回 FALSE 要当失败（锁屏/桌面切换） |
| 抓屏（t14 实测补充） | `scrap 0.5`（DXGI） vs `xcap 0.11`（GDI） | `scrap`：首帧 31.1 ms@2560×1600（502 MiB/s），静态桌面连续 `frame()` 10/10 `WouldBlock` → **变化驱动**，需把 `WouldBlock` 当「无新帧」处理（节拍重发上一帧或等待），不可当错误；`xcap`：首帧 263.7 ms、稳态 238–251 ms/帧（≈4 fps）→ **只作回退/单帧**；`scrap` 在 RDP/受保护内容下的失败回退到 GDI 需在 t8 验证；两者均返回 16.4 MB 原始帧，缩放/JPEG 编码耗时未由 winprobe 测量 |
| 缩放 | `StretchBlt` HALFTONE（实测 30.75 dB / balanced 18.8 fps）或 `fast_image_resize`（bilinear/lanczos） | `StretchBlt` HALFTONE 在 `high` 反而慢（76 ms）；需按目标尺寸选策略；`fast_image_resize` 需验证与 Pillow BILINEAR 的耗时/画质 |
| JPEG 编码 | `image` crate 的 `JpegEncoder`（`image::codecs::jpeg`）或 `jpeg-encoder`（`zune-jpeg`/`turbojpeg` 可选） | `image` 默认 JPEG 质量参数 1–100 与 Pillow 对应；4:2:0 采样需显式；编码耗时应 <3 ms（960×600）；`turbojpeg` 需系统 libjpeg-turbo（避免额外 DLL 依赖则用纯 Rust） |
| 帧头 | 纯 Rust 手写 24 字节大端序列化 | 与 `experiments/pc/frame_header.py` 的 Golden vector 对齐（18 项自检移植为 Rust 单测） |
| 鼠标/键盘注入 | `SendInput`（user32，`INPUT`/`MOUSEINPUT`/`KEYBDINPUT`） | ① 绝对坐标：`MOUSEEVENTF_ABSOLUTE|MOUSEEVENTF_VIRTUALDESK`，0..65535 归一化（含负坐标的虚拟屏）；② 相对移动受指针加速影响 → 不用；③ `KEYEVENTF_UNICODE` 逐 UTF-16 单元（非 BMP 不保证）；④ 扫描码 `MapVirtualKeyW`/`KEYEVENTF_SCANCODE`；⑤ `SendInput` 返回成功≠送达（UIPI 静默丢弃，见 §5.1）；⑥ `enigo 0.6` 在 t14 只做了类型检查/构造（未注入），建议 t8 直接用 `windows` crate 调 `SendInput`（与本次实测同一 API 路径）或先验证 enigo 的绝对坐标/Unicode 行为 |
| 完整性/前台检测 | `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `OpenProcessToken` + `GetTokenInformation(TokenIntegrityLevel)`；`GetForegroundWindow` + `GetWindowThreadProcessId` + `GetAncestor(GA_ROOT)` | 低权限进程可能打不开高权限进程 token（`ERROR_ACCESS_DENIED`）→ 视为「高于自身 IL」；需 `PROCESS_QUERY_LIMITED_INFORMATION`（Vista+） |
| 桌面/锁屏检测 | `OpenInputDesktop` + `GetUserObjectInformationW(UOI_NAME)`；`GetSystemMetrics(SM_REMOTESESSION)`；`WTSRegisterSessionNotification`（可选） | 打开失败即视为非 Default 桌面；桌面名 `Winlogon`/`Screen-saver` 等；恢复后重新抓帧 |
| 提权 | manifest `requireAdministrator`（或部署脚本以管理员启动） | 不强制提权时用户会看到「能看不能控」；建议安装器默认提权 + 启动时检测并告警 |
| WS/异步 | `tokio` + `tokio-tungstenite`（`rustls` 或 `native-tls`） | 与 ADR G1 一致；需 `tokio::sync::mpsc` 有界队列实现 drop-oldest（PROTOCOL §7 背压：容量 8 帧 / 4 MiB） |
| 路径/编译 | ASCII 的 `CARGO_TARGET_DIR`（ADR：中文工作目录可能影响链接） | 本机工作目录 `D:\Documents\远程桌面` 含中文，见 ADR 约束 |
| 采集失败回退 | GDI → DXGI 或 DXGI → GDI 降级开关 | `xcap`（依赖 `windows-capture`/DXGI）API 变动快、Win10 19045 行为需 spike-rust 实测；若 `xcap` 不可控，直接 `windows` crate 手写 GDI（与本次 Python 实测路径一致，风险最低） |

**Rust 版必做自检（spike-rust / t14 验收）**：
1. `cargo test`：帧头 Golden vector、坐标归一化/钳制、键码映射表、`INPUT` 结构体布局。
2. 真机：`SendInput` 绝对移动 7 点误差 0；点击/滚轮/组合键/Unicode 文本到达（复用 `experiments/pc/target_window.py` 作为靶窗口）；UIPI 对照（可复用 `uipi_test.py` 的 schtasks 机制）。
3. 真机：采集 2560×1600 → 三预设 fps/大小对比 Python 基准（low ≥ 8、balanced ≥ 12、high ≥ 15 目标；若用 DXGI 应显著高于 15）。
4. 提权/非提权两种运行模式下的行为记录。

## 9. 对 PC Agent（t14）的落地建议

- **语言选择**：按 ADR G3，Rust 优先（`windows` crate 直调 GDI + SendInput 风险最低，参照本 spike 的 Python 实测路径）；若 Rust 编译/运行不达标，回退 Python（本 spike 已证明 Python 3.12 + Pillow + ctypes SendInput 可在本机达到 low/balanced 目标 fps，`high` 差 0.9 fps）。
- **Rust 采集路径（合并 t14 结论）**：主路径 `scrap 0.5`（DXGI，首帧 31 ms）——采集循环把 `WouldBlock` 当「桌面无变化」：保持上一帧，按目标 fps 节拍重发（协议 MJPEG 每帧完整）或降频发送；`xcap 0.11` 仅在 scrap 不可用（RDP/DRM/初始化失败）时回退（238–251 ms/帧，≈4 fps，走 low/降 fps）；GDI 自写可作为第三条兜底（本 spike 实测 57.7 ms 全屏）。输入注入用 `windows` crate `SendInput`（不建议未经实测的 `enigo`）。
- **采集循环**：独立线程按目标 fps 节拍抓帧（抓取→缩放→编码→有界队列），发送线程从队列取帧写 WS；队列满 drop-oldest 并计 `dropped`；`actual_fps` 用最近 2 s 发送帧数计算；每帧前检查桌面状态。
- **坐标**：帧头 width/height = 实际输出尺寸（缩放后）；输入坐标映射到**采集源（主屏物理像素）**，注意输入坐标系与输出缩放比无关：`px = floor(x * screen_w)`，其中 `screen_w` = 主屏物理宽度（不是帧宽），协议 §5.6 写的是「被采集画面」——若帧是缩放后的画面，则 `px = floor(x * frame_w)` 后再按缩放比还原到屏幕坐标（`x_screen = px * screen_w / frame_w`）。**实现时须统一：以帧宽高归一化，再乘主屏物理宽高**（因 `x*W_frame` 与 `x*screen_w` 在连续值上等价，整数取整误差 ≤1 px）。
- **提权**：默认以管理员运行；启动自检 IL，并在 `capabilities`/日志暴露；执行输入前检查前台窗口 IL，若高于自身 → 回 `error{code:"ACTION_FAILED"}` 并带原因，不静默。
- **状态机**：桌面非 Default/会话断开/锁屏 → 暂停推流 + 上报；恢复后重抓帧、重建 DIB（分辨率可能变）；重连退避按 PROTOCOL §8。

## 10. 未验证项 / 已知限制

| 项 | 状态 |
|---|---|
| Win+L / UAC 安全桌面 / Ctrl+Alt+Del 切换时的采集与注入行为 | **未自动触发**（§7 人工复测步骤）；机制与检测代码已就绪 |
| 多显示器（含混合 DPI） | 本机仅 1 屏，未实测 |
| 运行中 DPI/分辨率变化 | 未实测 |
| 物理 GPU 直连显示器 vs 虚拟显示适配器（GameViewer）的帧率差异 | 仅虚拟显示适配器数据；绝对数值不可直接外推 |
| Windows 11 | 未实测（API 与 Win10 22H2 一致） |
| 非 BMP 字符（emoji） | `KEYEVENTF_UNICODE` 代理对在 Tk 靶未收到 → 不保证 |
| `pointer.drag` 手势 | 未单独自检（由已通过的绝对移动+按下/抬起组合） |
| `Menu`(VK_APPS)、`Dpad*` 键 | 映射表已写，未逐键自检（同 VK 路径） |
| Rust 采集/注入实现 | 采集 crate 只读实测见 `docs/spikes/rust.md` §3（scrap DXGI / xcap GDI）；**Rust 侧真实输入注入（`windows` SendInput、`enigo`）、Rust 侧 UIPI/UAC 观察、Rust 侧 DPI（winprobe `SetProcessDpiAwarenessContext` 返回 false）、Rust 侧 JPEG 编码耗时、多显示器/混合 DPI 均未验证 → 留给 t8（PC Agent 实现）**；本 spike 的注入/UIPI/DPI 结论来自 Python + ctypes 路径（同一 Win32 API） |
| 真实 relay 会话下的自适应降级与背压 | 属 t14 + relay 集成验收 |

## 11. 结果文件索引（`experiments/pc/results/`）

| 文件 | 内容 |
|---|---|
| `env_probe.json` | 环境、DPI 提升前后对比、显示器、会话、完整性、Pillow 子进程感知 |
| `capture_bench.json` | ImageGrab/GDI 全屏与区域耗时、一致性、JPEG/WebP 编码、缩放+编码、管线、脏区变化 |
| `preset_bench.json` | 三预设端到端耗时/大小/fps、缩放滤镜对比、StretchBlt 对比、帧头自检 |
| `input_verify.json` | SendInput 16 项自检明细（含延迟、精度、相对移动加速、emoji info） |
| `limits_probe.json` | 权限/桌面/会话/屏保/安全桌面状态快照 |
| `desktop_watch.json` | `probe_limits --watch` 采样与切换事件 |
| `uipi_test.json` | UIPI 对照实验全量步骤与判定（Medium/High 完整性、事件计数、结论） |
