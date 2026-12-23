# experiments/pc — Windows PC 采集与输入注入实测（t4 / spike-pc）

> 历史 spike 目录。用户已裁定项目不使用 Python：原 Python 原型脚本已全部移除，正式实现为 Rust（[`agents/pc/`](../../agents/pc/README.md)）。本目录仅保留实测结果 JSON 作为设计证据。

结论与风险清单见 [`docs/spikes/pc.md`](../../docs/spikes/pc.md)。

## 保留的结果文件（`results/`）

| 文件 | 说明 |
|---|---|
| `env_probe.json` | 环境、DPI 提升前后、显示器/缩放、会话、完整性 |
| `capture_bench.json` | 全屏/区域抓取耗时、GDI vs ImageGrab、JPEG/WebP、缩放编码、管线、脏区变化 |
| `preset_bench.json` | low/balanced/high 端到端耗时与 fps、滤镜对比、StretchBlt、帧头自检 |
| `input_verify.json` | 16 项注入自检明细（延迟、误差、相对移动加速、emoji info） |
| `limits_probe.json` | 权限/桌面/会话/屏保/安全桌面快照 |
| `desktop_watch.json` | 输入桌面切换采样与事件 |
| `uipi_test.json` | UIPI 实验全量步骤与判定（Medium/High 完整性、事件计数、结论） |

> JSON 内的 `"python": "3.12.14"`、`"script": "*.py"` 等字段是当时运行元数据，不代表当前项目仍依赖 Python。

## 已移除的脚本

`common.py`、`sat_input.py`、`gdi_capture.py`、`target_window.py`、`probe_env.py`、`bench_capture.py`、`bench_presets.py`、`frame_header.py`、`verify_input.py`、`probe_limits.py`、`uipi_test.py`。

## 已知边界（摘要，详见 `docs/spikes/pc.md` §5/§10）

- **UIPI**：Medium 进程的 `SendInput` 对 High 前台窗口无效且不报错；PC Agent 默认以管理员运行，并在输入前检查前台窗口完整性级别。
- **安全桌面/锁屏**：Win+L / UAC / Ctrl+Alt+Del 时抓屏黑帧、注入无效；Agent 必须检测并暂停推流。
- **DPI**：必须 PMv2 且采集/注入同进程，否则 150% 缩放下坐标错位。
- **非 BMP 字符（emoji）**：`KEYEVENTF_UNICODE` 代理对不保证到达。
- **相对移动**：受系统指针加速影响，精确操作一律用绝对坐标。
- **多显示器/混合 DPI、运行中改分辨率、Windows 11、物理显示器**：未在本机实测。
- **Rust 侧**：真实注入/UIPI/DPI/JPEG 编码/多显示器由 t8 验证；采集 crate 只读实测见 `docs/spikes/rust.md` §3。
