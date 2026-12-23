# experiments/pc — Windows PC 采集与输入注入实测（t4 / spike-pc）

本目录是针对 Windows 10/11 host 的原型验证脚本与实测结果。结论与风险清单见 [`docs/spikes/pc.md`](../../docs/spikes/pc.md)。

- 运行环境：Windows 10 22H2（10.0.19045）、Python 3.12、Pillow 12.3、numpy；实测机为单显示器 2560×1600 @150%、会话 1 console、提权进程（High）。
- 所有脚本从仓库根目录运行：`python experiments\pc\<script>.py`；结果写入 `experiments\pc\results\<name>.json`（UTF-8，`_meta` 含时间戳/Python 版本）。
- 脚本只操作本地窗口/光标/键盘，不访问网络；`verify_input.py` / `uipi_test.py` 会在测试窗口上移动真实光标并注入按键，运行前请让目标窗口保持可见（脚本会尽量把光标恢复到原位）。
- `uipi_test.py` 需要**管理员（提权）终端**运行：它用 `schtasks /rl limited` 起一个 Medium 完整性子任务做对照，并在提权子进程窗口上做注入测试（详见脚本头部说明与 `docs/spikes/pc.md` §5.1）。

## 脚本

| 文件 | 作用 |
|---|---|
| `common.py` | 公共库：DPI 感知提升（PMv2）与查询、显示器枚举、DPI、会话信息、进程完整性级别（IL）、输入桌面、前台窗口、光标、结果落盘（`save_result`）、统计 |
| `sat_input.py` | `SendInput` 封装：绝对/相对移动、左/右/中键 down/up/click（含双击/长按）、滚轮/横滚、VK 键/扫描码/组合键、`KEYEVENTF_UNICODE` 文本（批量/延迟）、`SetCursorPos`/`GetCursorPos` |
| `gdi_capture.py` | GDI 采集封装：`BitBlt` 全屏/区域到复用 DIB、`StretchBlt` 直接缩放到目标尺寸（HALFTONE/COLORONCOLOR）、与 Pillow 互转 |
| `target_window.py` | 测试靶窗口（Tk）：`t4-input-target`，记录 focus/键按下抬起/鼠标按下抬起/滚轮/输入框内容到 JSONL，写 `ready.json`（hwnd、控件坐标、输入框物理像素中心）；由测试脚本启动，也可单独运行做手动试验 |
| `probe_env.py` | 环境探测：OS/CPU/显示器/DPI 提升前后对比、Pillow 子进程感知、会话、完整性 |
| `bench_capture.py` | 采集基准：ImageGrab vs GDI、区域抓取、全屏 JPEG 质量/大小/PSNR、WebP 对比、缩放+编码、管线、300 ms 帧变化 |
| `bench_presets.py` | 按 `docs/PROTOCOL.md` §9 的 `low/balanced/high` 预设做端到端基准（抓取→缩放→JPEG）、Pillow 滤镜对比、StretchBlt 对比、帧头自检 |
| `frame_header.py` | PROTOCOL §7 二进制帧 24 字节帧头编解码、校验（magic/version/seq/ts/width/height/jpeg_bytes/reserved）+ Golden vector 自检（`python experiments\pc\frame_header.py` 或直接运行） |
| `verify_input.py` | SendInput 16 项自检：绝对移动精度、左/右/中键点击延迟、双击、滚轮、相对移动（指针加速观察）、Unicode 文本、特殊键、Return、Shift 组合键、扫描码、emoji 代理对（info）、50 连击、200 字符批量文本 |
| `probe_limits.py` | 权限/桌面边界快照（落盘 `results/limits_probe.json`，`--out NAME` 可改结果名）；`--watch N [--interval S]` 轮询输入桌面/安全桌面/前台/光标变化（用于人工验证 Win+L、Ctrl+Alt+Del、UAC，见 `docs/spikes/pc.md` §7） |
| `uipi_test.py` | UIPI 对照实验（需提权，窗口约 5 s）：Medium 计划任务自测（对照）→ 提权靶窗口 → Medium 注入尝试 → 提权协调者注入（对照），输出判定与全量步骤 |
| `uipi_test.py --role self|send --job DIR` | 计划任务内部角色（由协调者通过 `schtasks /rl limited` 拉起，不直接手动调用） |

## 常用命令

```powershell
python experiments\pc\probe_env.py            # 环境/DPI 探测
python experiments\pc\frame_header.py          # 帧头自检（18 项）
python experiments\pc\bench_capture.py         # 采集/编码基准（约 20 s，屏幕会保持静态更准）
python experiments\pc\bench_presets.py         # 三预设端到端基准（约 30 s）
python experiments\pc\verify_input.py          # SendInput 自检（约 15 s，窗口在右下区域，会动光标）
python experiments\pc\probe_limits.py          # 边界状态快照
python experiments\pc\probe_limits.py --watch 60   # 人工验证锁屏/安全桌面切换（期间按 Win+L / Ctrl+Alt+Del / 触发 UAC）
# 管理员终端：
python experiments\pc\uipi_test.py             # UIPI 对照实验（会通过计划任务起 Medium 子进程）
```

## 结果文件（`results/`）

| 文件 | 说明 |
|---|---|
| `env_probe.json` | 环境、DPI 提升前后（unaware 1707×1067 → PMv2 2560×1600）、显示器/缩放、会话、完整性 |
| `capture_bench.json` | 全屏/区域抓取耗时、GDI vs ImageGrab 一致性、JPEG/WebP、缩放编码、管线、脏区变化 |
| `preset_bench.json` | low/balanced/high 端到端耗时与 fps、滤镜对比、StretchBlt、帧头自检 |
| `input_verify.json` | 16 项注入自检明细（延迟、误差、相对移动加速、emoji info） |
| `limits_probe.json` | 权限/桌面/会话/屏保/安全桌面快照 |
| `desktop_watch.json` | `probe_limits --watch` 的采样与切换事件 |
| `uipi_test.json` | UIPI 实验全量步骤与判定（Medium/High 完整性、事件计数、结论） |

## 已知边界（摘要，详见 `docs/spikes/pc.md` §5/§10）

- **UIPI**：Medium（非提权）进程的 `SendInput` 对 High（提权）前台窗口完全无效且不报错；PC Agent 须默认以管理员运行，并在执行输入前检查前台窗口完整性级别。
- **安全桌面/锁屏**：Win+L / UAC / Ctrl+Alt+Del 时输入桌面切到 `Winlogon`，抓屏黑帧、注入无效；`probe_limits.py` 可检测，Agent 须暂停推流。该切换**未在自动化中主动触发**，需按 `docs/spikes/pc.md` §7 人工复测。
- **DPI**：必须 PMv2 且采集/注入同进程；否则坐标按 150% 错位。
- **非 BMP 字符（emoji）**：`KEYEVENTF_UNICODE` 代理对不保证到达。
- **相对移动**：受系统指针加速影响，精确操作一律用绝对坐标。
- **多显示器/混合 DPI、运行中改分辨率、Windows 11、物理显示器**：未在本机实测。
- **Rust 侧**：真实注入/UIPI/DPI/JPEG 编码/多显示器留给 t8（采集 crate 只读实测见 `docs/spikes/rust.md` §3）。

## 清理

脚本运行产生的临时目录位于 `%TEMP%`（`t4j_*`、`t4a_*`、`t4s_*` 前缀），正常退出时自动删除；若被强杀可手动清理 `%TEMP%\t4*`。本目录不包含密钥或本地配置。
