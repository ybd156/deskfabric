# Spike：Android 手机作为 host 的采集与注入路径及 root 边界（t3）

> **历史记录（2026-12-23）**：用户已裁定项目不使用 Python。历史 Python 参考模型已移除，正式实现为 Kotlin（`agents/android/core/`）；文中的 Python 代码、`python` 命令与 `.py` 路径仅作设计记录，不再可执行。

- 状态：**定稿（桌面研究 + 可执行参考模型）；全部运行时行为未真机验证**
- 适用版本：Android 11（API 30）– Android 14（API 34）；`targetSdk = 34`。Android 8–10 仅作兼容参考（不在验收矩阵）。Android 15+ 不在范围。
- 关联：`docs/ARCHITECTURE.md` §5（后端抽象）、`docs/PROTOCOL.md` §5.5/§6/§7/§9/§11.3、`docs/SECURITY.md` §7、`docs/spikes/tv.md`（TV 侧结论）；实现任务 t9（`agents/android/core/`）与 t10（`agents/android/phone/`）。
- 本 spike 的代码与脚本（不进入发布构建）：
  - `experiments/android/model/backend_fsm.py` + `test_backend_fsm.py`：BackendManager 状态机参考模型（纯 Python，无 I/O）
  - `experiments/android/model/root_whitelist.py` + `test_root_whitelist.py`：root 命令白名单与参数校验参考模型
  - `experiments/android/scripts/device_spike.sh`：设备端只读能力探针（`SPIKE|section|key=value` 输出）
  - `experiments/android/scripts/run_spike.ps1`：主机侧 adb 包装（推送 → 运行 → 落盘 `experiments/android/out/spike-*.txt`）

## 0. 结论速览（TL;DR）

1. **非 root 主路径 = `MediaProjection`（前台服务 + `VirtualDisplay` + `ImageReader`）采集 + `AccessibilityService` 输入**。
   - 采集授权**每次采集会话都要用户点一次系统弹窗**（Android 10+ 即如此；Android 14 起授权令牌一次性、强制 `MediaProjection.Callback`）；用户拒绝/撤销 → `nonroot_permission_missing`，会话中撤销 → `session.close{reason:"backend_lost"}`。
   - **「非 root 就绪」的冻结定义 = `MediaProjection` 已授权**（t3 裁定，ARCHITECTURE §10 R9）：`AccessibilityService` 未启用时仍可 `active="nonroot"`（**仅观看**：`capabilities.input.pointer=[]`、`keys=[]`、`key_injection="none"`、`text="none"`）。已回写 ARCHITECTURE §5.5 规则 2 与 PROTOCOL §11.3。
2. **非 root 输入能力**：`dispatchGesture`（tap / 双击 / 拖拽 / 由滚轮量合成的滑动）、焦点节点 `ACTION_SET_TEXT`（文本）、`GLOBAL_ACTION_BACK/HOME`（API 16+）、`GLOBAL_ACTION_DPAD_*`（**API 31+**，手机与 TV 共用口径，见 `docs/spikes/tv.md` 与 ARCHITECTURE §5.4）。**不支持** `pointer.move`、`pointer.down/up`、`button≠left`、`key.action=down/up`、`modifiers` 组合键、`Menu` 等无注入通道的键。
3. **root 路径 = `su` + 白名单命令**（`id`、`screencap -p`、`input tap|swipe|roll|keyevent|text`、`wm size`）：探测严格为 `su -c id`（5 s 超时，stdout 含 `uid=0`）；每条命令 3 s 超时；连续 3 次失败或 `su` 失效 → 回退非 root（`fallback_reason=root_command_failed`）。所有 token 必须过 `^[A-Za-z0-9_.%-]+$`；`input text` 只接受 `[A-Za-z0-9_.%-]` + 空格（空格→`%s`），其余（非 ASCII、其它可打印标点、字面 `%s`）回 `UNSUPPORTED_ACTION`。**已同步 ARCHITECTURE §5.2 / SECURITY §7.3 / PROTOCOL §6.2 措辞**。
4. **root 采集的现实帧率低**：`screencap -p` 是「一次抓帧 → PNG → 解码 → 缩放 → JPEG」的串行路径，预期 **2–5 fps**（待真机）；`screenrecord --output-format=h264` 需 H.264 解码器，不进 MVP（列 ROADMAP）。**非 root 的 `MediaProjection` 是唯一能稳定达到 balanced 12 fps 的手机采集通道**，root 主要价值在**输入覆盖面**（完整 keyevent 键码、ASCII 文本经 `input text`）与无授权弹窗的采集兜底。
5. **Android 11–14 关键差异**（§2）：Android 12 起禁止后台启动前台服务；Android 13 需 `POST_NOTIFICATIONS` 才能显示常驻通知、且侧载 App 的无障碍开关受「受限设置」拦截；Android 14 需 `FOREGROUND_SERVICE_MEDIA_PROJECTION` 权限、强制注册 `MediaProjection.Callback`、每次采集都要重新授权、可选「仅共享单个应用」。这些直接决定「何时弹权限、何时回退、何时关会话」。
6. **参考模型即规范**：`backend_fsm.py` 编码 ARCHITECTURE §5.5 规则 1–6 与 `mode.set` 语义；`root_whitelist.py` 编码 ARCHITECTURE §5.2 + PROTOCOL §6.1/§6.2。`python -m unittest discover -s experiments/android/model -p "test_*.py"` → **82 tests OK**（本机实测，2026-12-23）。t9/t10 的 Kotlin 实现 MUST 与这两个模型逐条对齐（同一输入 → 同一动作/错误码）。
7. **未验证边界**：`FLAG_SECURE`/DRM 画面（两种后端均黑屏，无 root 侧不绕过）、锁屏/安全键盘/支付确认（不注入）、`input roll` 在部分 ROM 上可能无效（回退 `swipe` 合成）、各厂商 ROM 对无障碍/自启动的限制、`su` 管理器差异（Magisk / KernelSU / APatch）。

### 证据等级图例

| 标记 | 含义 |
|---|---|
| `[A]` | Android 公开 API / 官方文档层面的事实（无需设备即可确认） |
| `[B]` | 社区逆向/工程经验，版本相关，可能随 ROM 变化 |
| `[待真机]` | 本机无 Android 真机/模拟器，结论为设计预期，必须按 §11 清单实测后回填 |
| `[未验证]` | 本机无 JDK/Android SDK/adb，未编译、未运行 Kotlin |

**本机环境自检（2026-12-23，Windows）**：`python` 3.12 可用（参考模型测试 82/82 通过）；`adb` / `java` / `javac` / `gradle` / `kotlinc` 均不存在；`ANDROID_HOME` / `ANDROID_SDK_ROOT` / `JAVA_HOME` 均为空；无真机或模拟器。因此本 spike **无 Kotlin 编译产物、无真机数据**；性能数字为预算目标而非实测值。

---

## 1. 范围与角色

| 项 | 手机（`android_phone`） | 说明 |
|---|---|---|
| host 形态 | 前台 Android App（`agents/android/phone/`）+ 共享核心（`agents/android/core/`） | 不是 controller 以外的新角色 |
| controller 角色 | 手机**也可作为 controller**（PC/Android 浏览器 PWA；手机上的 PWA） | 本 spike 只覆盖 host 侧；controller 侧见 `docs/spikes/ios.md` |
| 采集 | 主屏（默认显示）；MVP 不采副屏/画中画/分屏另一窗 | PROTOCOL §9 |
| 输入 | 触摸（tap/双击/拖拽/滚动合成）、文本、Back/Home、API 31+ D-pad 5 键 | §4 / §5 |
| 后端 | `auto`（默认，root 可用则 root 优先）/ `root` / `nonroot` | ARCHITECTURE §5.5 |
| 会话 | 一台 host 同时最多 1 个会话；每次会话用户已授权采集 | PROTOCOL §11 |

---

## 2. 平台事实：Android 11–14 权限与行为差异

### 2.1 采集（MediaProjection）`[A]`

| 项 | Android 11 (30) | Android 12 (31) | Android 13 (33) | Android 14 (34) |
|---|---|---|---|---|
| 获取 | `MediaProjectionManager.createScreenCaptureIntent()` → 系统授权弹窗 → `getMediaProjection(resultCode, data)` | 同左；**App 必须在前台**才能启动采集前台服务（后台启动 FGS 抛 `ForegroundServiceStartNotAllowedException`） | 同左 | 同左；**每次采集会话都需重新授权**（令牌一次性，不能跨会话复用） |
| 前台服务 | `FOREGROUND_SERVICE` + `android:foregroundServiceType="mediaProjection"`；先 `startForeground` 再 `getMediaProjection` | 同左 | 同左 + **`POST_NOTIFICATIONS` 运行时权限**（不授予则通知不显示，FGS 仍运行，系统任务管理器可见） | 同左 + **`android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION`**（不声明 → `SecurityException`） |
| Callback | 建议注册 `MediaProjection.Callback` | 同左 | 同左 | **强制**：`createVirtualDisplay()` 之前未 `registerCallback` → 抛异常（`SecurityException`/`IllegalStateException`） |
| 共享范围 | 整屏 | 整屏 | 整屏 | 弹窗可选「单个应用 / 整个屏幕」；API 34+ 可用 `createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())` 请求整屏（`[待真机]` 确认 ROM 是否仍给选择） |
| 状态栏提示 | 无/厂商差异 | 状态栏「正在截屏/投屏」芯片，用户可一键停止 → `Callback.onStop` | 同左 | 同左 |
| 撤销路径 | `Callback.onStop`（用户停止、系统回收、权限变更） | 同左 | 同左 | 同左；`VirtualDisplay` 失效 |

**对实现的硬约束**
1. 采集只能在用户于 App 内主动操作后发起（Activity 前台 → 弹授权 → 授权成功 → `startForeground(type=mediaProjection)` → `getMediaProjection` → `registerCallback` → `createVirtualDisplay`）。
2. `MediaProjection.Callback.onStop` → 状态机事件 `PROJECTION_STOPPED`：若在会话中 → 先 `mode.state`，再 `session.close{reason:"backend_lost"}`；空闲时 → `active=none`、`fallback_reason=nonroot_permission_missing`（模型规则 5）。
3. 每次 `PROJECTION_DENIED`（用户取消）→ `nonroot_permission_missing`；host UI 显示「需要重新授权投屏」按钮。
4. 屏幕旋转/尺寸变化：重建 `VirtualDisplay` + `ImageReader`（或 API 34+ `VirtualDisplay.resize()` + `setSurface()`），更新帧头 `width/height`；重建期间可丢帧，但 `seq` 只增不减。
5. `targetSdk=34` 的 App 在 Android 14 上受上述全部新规约束；在 Android 11–13 设备上只受对应系统版本规则约束（行为以**设备 OS 版本**为准，`targetSdk` 只决定是否触发新规）。

### 2.2 无障碍（AccessibilityService）`[A]` + `[B]`

| 项 | 事实 |
|---|---|
| 声明 | `<service android:permission="android.permission.BIND_ACCESSIBILITY_SERVICE" android:exported="true">` + `<intent-filter><action android:name="android.accessibilityservice.AccessibilityService"/></intent-filter>` + `<meta-data android:name="android.accessibilityservice" android:resource="@xml/accessibility_service_config"/>` |
| 配置要点 | `android:canPerformGestures="true"`（`dispatchGesture` 必需）、`android:canRetrieveWindowContent="true"`（节点树）、`android:accessibilityFlags="flagRetrieveInteractiveWindows|flagReportViewIds"`、`android:accessibilityEventTypes` 仅订阅必要事件（`typeWindowStateChanged` 等，减少耗电） |
| 开启 | **只能由用户在系统设置中手动开启**，App 不能程序化开启。`Settings.ACTION_ACCESSIBILITY_SETTINGS` 跳列表；API 26+ 可尝试 `Settings.ACTION_ACCESSIBILITY_DETAILS_SETTINGS` + `Intent.EXTRA_COMPONENT_NAME` 直达本服务（部分厂商 ROM 忽略，回退列表页） |
| 检测 | `AccessibilityManager.getEnabledAccessibilityServiceList(FEEDBACK_ALL_MASK)` 或 `Settings.Secure.getString(ENABLED_ACCESSIBILITY_SERVICES)`；运行期以 `onServiceConnected` / `onUnbind` / `onInterrupt` 为准 |
| Android 13+ 侧载限制 `[B]` | 通过 `adb install` / 非应用商店安装的 App 受「受限设置（Restricted settings）」保护：系统设置里无障碍开关被禁用，需用户在「应用信息 → 右上角 ⋮ → 允许受限设置」后重试。MVP 安装以 adb 侧载为主，**必须写入 README/配对引导**；调试可先用 `adb shell settings put secure enabled_accessibility_services <pkg>/<cls>`（等价于完全控制权，仅测试用，不进 App 代码） |
| Android 14 `[B]` | 无障碍开启时系统会提示「无障碍数据共享」类告知；部分 ROM 对「自启动/后台保活」有额外限制，FGS + 常驻通知是必须的 |
| 手势 API | `dispatchGesture`（API 24+）：`GestureDescription.Builder` + `StrokeDescription(Path, startTimeMs, durationMs)`；系统上限约 10 笔画 / 单手势 ≤60 s `[A]`（以 `GestureDescription` 常量文档为准） |
| 全局动作 | `performGlobalAction`：`GLOBAL_ACTION_BACK`、`GLOBAL_ACTION_HOME`、`GLOBAL_ACTION_RECENTS`（API 16+）；`GLOBAL_ACTION_DPAD_UP/DOWN/LEFT/RIGHT/CENTER`（**API 31+**）；`GLOBAL_ACTION_NOTIFICATIONS` 等不在白名单 |
| 节点动作 | `AccessibilityNodeInfo.performAction(ACTION_CLICK / ACTION_FOCUS / ACTION_ACCESSIBILITY_FOCUS / ACTION_SET_TEXT)`；`ACTION_SET_TEXT` 配 `Bundle` 键 `ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE`（API 21+）；密码框/安全键盘节点系统会拒绝或返回 `false` → `ACTION_FAILED`，不重试 |

### 2.3 `input` / `screencap` 工具面（root 与 adb shell 可用）`[A]`+`[B]`

| 命令 | 事实 | 备注 |
|---|---|---|
| `su -c id` | 输出 `uid=0(root) gid=0(root) ...` | 唯一探测形式（5 s 超时）；`su` 不存在 → `root_unsupported`；存在但拒绝/超时 → `root_not_granted` |
| `input tap x y` | 需要 `INJECT_EVENTS`（shell/root 才有），App 普通 uid 直接调用会 `SecurityException` | 经 `su -c` 调用 |
| `input swipe x1 y1 x2 y2 [ms]` | 拖拽/滑动；默认 300 ms | 同左 |
| `input roll dx dy` | API 21+；部分 ROM/输入设备可能无效果 `[B]` | 白名单允许 `dx,dy∈[-20,20]`；host 执行失败时用 `swipe` 合成 |
| `input keyevent KEYCODE_*` | 只接受键码名/数字；白名单只允许 §6.2 映射出的 `KEYCODE_*` 名 | 无组合键、无独立 down/up（`input keyevent --longpress` 不在白名单） |
| `input text <arg>` | **仅 ASCII**；`%s` 表示空格；shell 元字符需转义 → 白名单直接拒绝（见 §5.3） | 不支持非 ASCII（输入法/剪贴板通道不进 MVP） |
| `screencap -p` | PNG 到 stdout；需 `READ_FRAME_BUFFER`（shell/root） | 白名单只允许 `-p`，无 `-d`/路径参数 |
| `screenrecord --output-format=h264` | 原始 H.264 流（Annex B）；需在 host 端用 `MediaCodec` 解码 `[B]` | 不进 MVP；`device_spike.sh` 只探测 `--help` 是否支持该选项 |
| `wm size` | 输出 `Physical size: WxH`（可能有 `Override size:`） | 只解析 `Physical size:` |

### 2.4 其他系统边界 `[A]`/`[B]`

- **`FLAG_SECURE`**：`MediaProjection`、`screencap`、`takeScreenshot` 对安全窗口均得到黑屏/缺失帧（银行、支付、DRM 视频、部分系统页）。无 root 侧**不绕过**；`capabilities.capture.secure_content_black=true` 提示 controller。
- **锁屏/安全键盘/支付确认/系统权限弹窗**：不注入（SECURITY §7.2）；非 root 的 `dispatchGesture` 在锁屏上通常被系统忽略，root 的 `input` 也不用于解锁。
- **Doze/省电**：FGS 常驻通知保活；厂商省电策略可能杀进程 → 重连后重新 `mode.state`。
- **多屏/折叠屏/画中画**：MVP 只采默认显示（主屏）；折叠屏展开/合上按旋转处理（重建 VirtualDisplay）。
- **输入法**：非 root 文本只走 `ACTION_SET_TEXT`（不依赖当前输入法）；root 文本走 `input text`（与输入法无关，但只 ASCII）。
- **`AccessibilityService.takeScreenshot()`（API 30+）**：需 `android:canTakeScreenshot="true"`，低帧率、无 MediaProjection 授权时可用 `[A]`；**MVP 不用、不上报**（`capture.backend` 枚举无此项；未授权 MediaProjection → `capture.backend="none"` → `session.reject{reason:"unsupported"}`，与 ARCHITECTURE §5.4「t5 结论回写」一致）。

---

## 3. 非 root 采集管线（MediaProjection）

```
Activity(前台) → createScreenCaptureIntent() → 系统弹窗
  → onActivityResult(RESULT_OK, data) → 启动 HostService(FGS, type=mediaProjection)
  → startForeground(id, notification, FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
  → getMediaProjection(resultCode, data) → registerCallback(callback, handler)
  → createVirtualDisplay(name, w, h, dpi, VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, imageReader.surface, null, handler)
  → ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, /*maxImages*/ 2)
  → 采集线程: acquireLatestImage() → Image → Bitmap → 缩放(长边) → compress(JPEG, quality) → 帧头 + JPEG
```

**参数与策略（对齐 PROTOCOL §9）**

| preset | long_edge | fps | quality | 手机适用 |
|---|---|---|---|---|
| `low` | 640 | 8 | 55 | 弱网/低端机 |
| `balanced`（默认） | 960 | 12 | 65 | 默认 |
| `high` | 1280 | 15 | 72 | 局域网大屏 |

- 硬上限：`fps∈[1,20]`、`long_edge∈[320,1920]`、`quality∈[40,85]`（relay 校验 + host 钳制）。
- 缩放：长边缩到 `long_edge`，短边按原宽高比向下取整（最小 1）；源更小不放大；`width/height` 写**编码后**实际尺寸。
- 帧头：`magic=52 44`、`version=01`、`flags=01(KEYFRAME)`、`seq` 会话内从 1 递增、`capture_ts_ms`=采集时刻 Unix ms、`jpeg_bytes`=载荷长度（u32 BE，PROTOCOL v1.1）；总长 ≤ 524288。
- 队列：**只保留最新帧**（`ImageReader` `maxImages=2` + `acquireLatestImage`，编码线程忙时丢弃旧帧并 `dropped++`），与 PROTOCOL §7 背压 drop-oldest 语义一致。
- `stream.state`：host 在 `session.opened` 后首次以及任何变化时发送（≤1 条/秒）；`actual_fps` 为最近 2 s 实测；`adaptive` 按 PROTOCOL §9 降级规则（`high→balanced→low`，`low` 仍不达标则 `fps 8→6→4`，只降不升）。

**生命周期与状态机衔接**
- `PROJECTION_GRANTED` → 状态机解析；`PROJECTION_DENIED` → `nonroot_permission_missing`；`PROJECTION_STOPPED` → 规则 5（见 §6）。
- 每次 `getMediaProjection` 只对应一次采集会话（Android 14 起令牌一次性）；会话结束后释放 `VirtualDisplay`/`ImageReader`/`MediaProjection`，下次会话重新弹授权。
- 采集线程与 `HostService` 同进程；进程被杀 = 会话断线，relay 以心跳超时关闭会话。

**编码实现要点**
- `Bitmap.compress(Bitmap.CompressFormat.JPEG, quality, out)`；`quality` 取 `stream.configure` 生效值。
- 缩放用 `Bitmap.createScaledBitmap`（或 `Canvas.drawBitmap` 带 `Matrix` + `Paint.FILTER_BITMAP_FLAG`）；避免每帧新建 `ByteArrayOutputStream` 以外的对象（复用缓冲）。
- 单帧目标耗时（`[待真机]`）：`acquireLatestImage`→Bitmap 5–15 ms，缩放 2–5 ms，JPEG 编码 8–20 ms（960 长边）→ 合计 15–40 ms，支撑 12–15 fps。

---

## 4. 非 root 输入（AccessibilityService）

### 4.1 动作映射（PROTOCOL §6.1 → 实现）

| 协议 `kind` | 非 root（a11y）实现 | 备注 |
|---|---|---|
| `pointer.click` `count=1` `button=left` | `dispatchGesture`：单笔画零位移 Path，`duration=50 ms` | `button≠left` → `UNSUPPORTED_ACTION` |
| `pointer.click` `count=2` | 一个 `GestureDescription` 内两条 stroke：`startTime=0` 与 `startTime≈120 ms`（各 50 ms） | 系统双击间隔阈值因设备而异；失败回退两次顺序 `dispatchGesture` |
| `pointer.drag` | `dispatchGesture`：单笔画 `(from_x,from_y)→(to_x,to_y)`，`duration=duration_ms`（默认 300，[50,3000]） | 长按 = drag 原地（from==to，duration≥500）不在协议显式表达内，按 drag 处理 |
| `pointer.scroll` | 由滚轮量**合成滑动**（见下） | 不依赖 `dispatchGesture` 以外通道 |
| `pointer.move` / `pointer.down` / `pointer.up` | `UNSUPPORTED_ACTION` | 能力声明不含 `move`；无悬停/分步按下-抬起语义 |
| `key` `code=Back`/`Escape` | `performGlobalAction(GLOBAL_ACTION_BACK)` | |
| `key` `code=Home` | `performGlobalAction(GLOBAL_ACTION_HOME)` | |
| `key` `code=DpadUp/Down/Left/Right` | **API 31+**：`GLOBAL_ACTION_DPAD_UP/DOWN/LEFT/RIGHT`；**API 28–30**：节点焦点启发式（仅 TV 路径启用，手机不声明 `Dpad*`） | 与 ARCHITECTURE §5.4 一致 |
| `key` `code=DpadCenter`/`Enter` | **API 31+**：`GLOBAL_ACTION_DPAD_CENTER`（返回 `false` 时回退焦点节点 `ACTION_CLICK`）；**API 28–30**：焦点节点 `ACTION_CLICK` | 手机 a11y 的 `keys` 基线见 §4.4 |
| `key` `code=Menu` / 其余 §6.2 键 | `UNSUPPORTED_ACTION`（不声明） | 无公开注入通道 |
| `key` `action=down|up` 或 `modifiers≠[]` | `UNSUPPORTED_ACTION` | `performGlobalAction` 无按下/抬起与组合键 |
| `text` | 焦点可编辑节点 `performAction(ACTION_SET_TEXT, Bundle(ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text))`；无焦点则遍历活动窗口找 `isEditable` 节点；仍无 → `ACTION_FAILED` | 密码框/安全键盘系统拒绝 → `ACTION_FAILED`，不重试 |

**滚动合成公式（host 内部约定，不进协议）**：对 `pointer.scroll(x, y, delta_x, delta_y)`（`delta∈[-20,20]` 整数，`delta_y>0`=向下）：
```
step   = max(24, round(0.08 * min(w, h)))          # 每 notch 的像素位移
d      = clamp(step * |delta|, 24, floor(0.5 * axis_len))
y 轴：delta_y>0（内容向下）→ 手指上滑：from=(px, py + d/2) → to=(px, py - d/2)
       delta_y<0           → 手指下滑：from=(px, py - d/2) → to=(px, py + d/2)
x 轴：delta_x>0（向右）    → 手指左滑：from=(px + d/2, py) → to=(px - d/2, py)
       delta_x<0           → 手指右滑
端点钳制到 [0, w-1] / [0, h-1]；duration = clamp(150 + 15*|delta|, 150, 600) ms
```
若同时给出 `delta_x` 与 `delta_y`，取绝对值较大的一轴（另一轴忽略），避免斜向手势歧义。

**坐标**：协议 `[0,1]` 归一化 → `px = floor(x * w)`、`py = floor(y * h)`，钳制到 `[0,w-1]`/`[0,h-1]`；`w/h` 为当前默认显示的实际像素尺寸（含旋转）。`dispatchGesture` 的坐标是**屏幕像素**（与 `MotionEvent` 同系）。

### 4.2 串行化与背压
- 手势用单线程队列串行下发（同一时刻最多 1 个 `dispatchGesture` 在途；队列上限 8，满则丢弃最旧的手势并回 `ACTION_FAILED` 或丢弃？**冻结口径**：丢弃最旧、对新手势回 `ACTION_FAILED{code:"busy"}` 不入队？—— 简化：队列满丢弃最旧手势（不逐条回错），与帧背压同哲学；`text`/`key` 不丢弃，排队等手势队列空）。
- 协议层限速 60 条/秒（relay 令牌桶）；a11y 实际可持续约 10–20 手势/秒 `[待真机]`。
- 每次手势结果回调（`GestureResultCallback.onCompleted/onCancelled`）→ 失败回 `ACTION_FAILED`；`onCancelled` 常见于用户触摸屏幕打断。

### 4.3 能力声明（`capabilities.input`，手机）

| 状态 | `pointer` | `keys` | `key_injection` | `text` |
|---|---|---|---|---|
| 非 root，a11y 已启用，API 31+ | `["click","scroll","drag"]` | `["DpadUp","DpadDown","DpadLeft","DpadRight","DpadCenter","Enter","Back","Home"]` | `accessibility_nodes` | `accessibility` |
| 非 root，a11y 已启用，API 30 | `["click","scroll","drag"]` | `["DpadCenter","Enter","Back","Home"]` | `accessibility_nodes` | `accessibility` |
| 非 root，a11y 未启用 | `[]` | `[]` | `none` | `none` |
| root | `["click","scroll","drag"]` | §6.2 全 34 键（`KEYCODE_*` 映射表覆盖） | `root_input` | `root_input` |
| `none` | `[]` | `[]` | `none` | `none` |

> 参考模型 `backend_fsm.py` 的 `_capabilities()` 输出的是 **API 31+ 基线**（`keys` 含 5 个 Dpad 键 + `Enter/Back/Home`）；API 30 的 phone/TV 壳在组装 `capabilities` 时 MUST 去掉 `DpadUp/Down/Left/Right`（不得虚报）。`capabilities.input.keys` 的语义是「声明即可执行、未声明必回 `UNSUPPORTED_ACTION`」。

### 4.4 已知限制（写入 README 与 controller UI）
- 无 hover；仅左键；`count=2` 依赖系统双击阈值；滚动是滑动合成（惯性/精确像素滚动不可控）。
- 游戏/自绘 OpenGL 界面、WebView 内 canvas 无节点 → 节点点击/文本不可用，只剩手势（tap/drag/scroll）。
- 安全键盘/密码框拒绝 `ACTION_SET_TEXT`；某些 App 自定义输入框 `isEditable=false` → `ACTION_FAILED`。
- 无障碍被系统关闭（用户手动关、ROM 清理）→ `PERMISSION_CHANGED{a11y_enabled:false}`：**不关闭会话**（采集仍在），只更新 `capabilities`（`input.*` 变空）并推 `mode.state`。
- `dispatchGesture` 在锁屏、系统权限弹窗、部分系统界面上被忽略或受限。

---

## 5. root 路径（su + 白名单命令）

### 5.1 探测与 su 形态
- 探测：`su -c id`，**5 s 超时**；stdout 含 `\buid=0\b` → `root_available=true`；否则 false。
- 失败原因：`su` 二进制不存在 → `root_unsupported`；存在但拒绝/超时/输出非 uid 0 → `root_not_granted`（`classify_probe_failure(su_binary_present)`）。
- 兼容形态（`SuFlavor`，仅当 `su -c` 被证明不可用后，按设备探测结果切换；默认冻结形态始终是 `su -c`）：
  | 形态 | argv | 典型来源 |
  |---|---|---|
  | `SU_C`（默认/冻结） | `su -c "<cmd>"` | Magisk、KernelSU（现代版本） |
  | `SU_0_SH_C` | `su 0 sh -c "<cmd>"` | SuperSU / 旧 KernelSU |
  | `SU_0_ARGV` | `su 0 <argv...>` | 旧 SuperSU（argv 风格） |
- `device_spike.sh` 依次探测三形态并输出 `SPIKE|root|su_flavor=su_c|su_0_sh_c|su_0_argv|none`，真机回填后决定该设备用哪种。
- 每次命令 **3 s 超时**；`Process.waitFor(timeout)` 超时 → 强杀进程 + 记一次失败。

### 5.2 白名单命令（与 ARCHITECTURE §5.2 一致）

| 用途 | argv（不含 su） | 校验（`root_whitelist.py`） |
|---|---|---|
| 探测 | `id` | 无参数 |
| 截图 | `screencap -p` | 仅 `-p`；禁止 `-d`/路径/重定向（stdout 读 PNG） |
| 点击 | `input tap x y` | `x∈[0,w-1]`、`y∈[0,h-1]` 整数（`screen_w/h∈[1,7680]`） |
| 滑动/拖拽 | `input swipe x1 y1 x2 y2 ms` | 坐标同上；`ms∈[50,3000]`，默认 300 |
| 滚动 | `input roll dx dy` | `dx,dy∈[-20,20]`，均非 0（`plan_roll` 拒绝 0） |
| 键 | `input keyevent KEYCODE_*` | 仅 §6.2 映射表的 34 键 → `KEYCODE_*` 名；不接受数字/任意字符串；`action≠press` 或 `modifiers≠[]` → `UNSUPPORTED_ACTION` |
| 文本 | `input text <token>` | ASCII 0x20–0x7E；空格→`%s`；编码后 token 必须匹配 `^[A-Za-z0-9_.%-]+$`（即仅字母数字与 `_ . % -` + 空格）；非 ASCII、其余可打印标点（`@ : / ! ? = + ( )` 等）、字面 `%s`、`\n`/`\t` → `UNSUPPORTED_ACTION` |
| 屏幕尺寸 | `wm size` | 无参数；解析 `Physical size: WxH`（`parse_wm_size`） |

**错误码映射（模型 `WhitelistError.protocol`）**
| 情况 | 内部 code | 线上 `error.code` |
|---|---|---|
| 参数类型/范围非法（非整数、越界、坐标超屏、字段多余） | `E_ARG_TYPE` / `E_ARG_RANGE` / `E_ACTION_DISALLOWED` / `E_ACTION_UNKNOWN` | `INVALID_ACTION` |
| 键码不在映射表 / `action≠press` / `modifiers` 非空 | `E_KEY_UNSUPPORTED` / `E_KEY_ACTION_UNSUPPORTED` / `E_MODIFIERS_UNSUPPORTED` | `UNSUPPORTED_ACTION` |
| 文本非 ASCII / 含不安全字符 / 字面 `%s` | `E_TEXT_NON_ASCII` / `E_TOKEN_UNSAFE` / `E_TEXT_AMBIGUOUS` | `UNSUPPORTED_ACTION` |
| 白名单 token 校验失败（实现兜底，理论上不应到达） | `E_TOKEN_UNSAFE` | `UNSUPPORTED_ACTION` |
| 命令执行失败/超时/非 0 退出 | —（host 执行层） | `ACTION_FAILED`（并计入连续失败） |

### 5.3 词法安全（`root_whitelist.py` 已编码）
- 每个进入 `su -c` 字符串的 token 必须匹配 `^[A-Za-z0-9_.%-]+$`（`SAFE_TOKEN_RE`）；整数单独做范围校验；拒绝空白、引号、`; | & $ > < \` ( ) { } * ! ~ #` 等任何元字符。
- 不接受来自 controller 的原始字符串拼命令：`build_root_command(request, screen_w, screen_h, flavor)` 只认 8 个白名单 `action`（`tap/swipe/roll/keyevent/text/screencap/wm_size/id`），多余字段 → `E_ACTION_DISALLOWED`；未知 `action` → `E_ACTION_UNKNOWN`。
- `su_argv` 用于 `ProcessBuilder`（参数数组，不经本地 shell）；`su_string` 为 `-c` 单字符串（逐 token 校验后空格拼接）。
- 审计日志：`{ts, action, argv(脱敏：text 仅长度), exitCode, durationMs}`；不记录屏幕内容、不记录文本明文（SECURITY §7.3）。

### 5.4 采集（root）
- `screencap -p` → stdout 读 PNG 字节 → `BitmapFactory.decodeByteArray` → 缩放（同 §3 规则）→ `Bitmap.compress(JPEG, quality)` → 帧头。
- 串行：同一时刻仅 1 条 `screencap` 在途；每帧间隔 ≥ 1 帧编码耗时；按 PROTOCOL §9 `actual_fps`/`adaptive` 如实上报（root 后端 `actual_fps` 通常 2–5）。
- 预期耗时（`[待真机]`）：`su -c screencap -p` 启动 su + 抓帧 + PNG 编码 ≈ 150–400 ms（1080×2400），PNG 约 1–3 MB 经 pipe 传输；解码 + 缩放 + JPEG 编码 20–40 ms。
- 设备端 `screenrecord --output-format=h264`（需 `MediaCodec` 解码）评估：复杂度高、需另写解码管线 → **不进 MVP**，列 ROADMAP；`device_spike.sh` 仅探测帮助选项是否可用。
- `FLAG_SECURE`：`screencap` 同样得到黑屏（系统级保护，root 也不保证绕过）→ `secure_content_black=true`。

### 5.5 输入（root）
| 协议 `kind` | root 命令 | 备注 |
|---|---|---|
| `pointer.click` `count=1` | `input tap px py` | |
| `pointer.click` `count=2` | 两次 `input tap`（间隔 80–150 ms，顺序执行） | 任一失败 → `ACTION_FAILED` |
| `pointer.drag` | `input swipe x1 y1 x2 y2 duration_ms` | |
| `pointer.scroll` | `input roll dx dy`（`dx,dy∈[-20,20]`，非 0） | 执行失败/无效果 `[B]` → 回退 `input swipe` 合成（同 §4.1 公式，坐标像素） |
| `pointer.move/down/up` | `UNSUPPORTED_ACTION` | 白名单无 `motionevent` |
| `key` `action=press` 且无 `modifiers` | `input keyevent KEYCODE_*`（§6.2 映射） | `action=down/up` 或 `modifiers≠[]` → `UNSUPPORTED_ACTION` |
| `text` | `input text <token>`（§5.2 规则） | 不满足 → `UNSUPPORTED_ACTION` |
| 坐标 | `px = floor(x*w)`、`py = floor(y*h)`，钳制 `[0,w-1]`/`[0,h-1]` | `w/h` 来自 `wm size` 的 `Physical size`（`parse_wm_size`）；会话开始时读取，旋转后重读 |

### 5.6 失败与回退
- 单条命令：超时（3 s）/非 0 退出/输出解析失败 → 记 1 次失败，向 controller 回 `ACTION_FAILED`。
- 连续 3 次失败（`ROOT_FAILURE_THRESHOLD`）→ 状态机规则 4：`active` 离开 `ROOT`（`STOP_ROOT_CAPTURE`）→ 尝试 `NONROOT`（就绪 → `NONROOT` + `fallback_reason=root_command_failed`；未就绪 → `NONE` + 同原因并请求授权）。
- `ROOT_LOST`（`su` 被撤销/管理器拒绝/权限丢失，`su -c id` 再次失败）→ 立即回退（不等待 3 次）。
- 成功执行一条命令 → `root_fail_count=0`。

---

## 6. BackendManager 状态机（参考模型 `backend_fsm.py`）

### 6.1 状态与事件

状态：`requested ∈ {AUTO, ROOT, NONROOT}`；`active ∈ {ROOT, NONROOT, NONE}`；`root_available ∈ {None, True, False}`（None=未探测）；`fallback_reason ∈ {None, root_not_granted, root_unsupported, root_command_failed, nonroot_permission_missing, policy_disabled}`；`root_fail_count`；`in_session`；`remote_switch_allowed`；`a11y_enabled`；`projection_authorized`。

| 事件 | 载荷 | 语义 |
|---|---|---|
| `STARTUP` | — | 启动解析 |
| `RESOLVE` | — | 重新解析（本地重试按钮） |
| `ROOT_PROBE_RESULT` | `ok`, `reason?` | 探测结果（仅 `_probe_pending` 时生效；过期结果忽略） |
| `ROOT_CMD_OK` | — | 重置失败计数 |
| `ROOT_CMD_FAILED` | — | 仅 `active=ROOT` 时计数，达 3 → 规则 4 |
| `ROOT_LOST` | — | 仅 `active=ROOT` 时立即规则 4 |
| `PROJECTION_GRANTED` | — | 授权成功 → 解析（root 生效中则仅记录） |
| `PROJECTION_DENIED` | — | `NONE` 时置 `nonroot_permission_missing` |
| `PROJECTION_STOPPED` | — | 规则 5：会话中 → `mode.state` + `session.close{backend_lost}` |
| `PERMISSION_CHANGED` | `projection_authorized?`, `a11y_enabled?` | 权限变化 → 重解析；`NONROOT` 且投影丢失 → 规则 5；`a11y` 变化只影响能力 |
| `MODE_SET` | `mode`, `remote` | `mode.set` 语义（见 §6.2） |
| `START_SESSION` | — | `in_session=true`；`NONE` 时触发解析 |
| `SESSION_ENDED` | — | `in_session=false` |

**动作词汇**（模型返回给 host 壳执行）：`probe_root`、`start_root_capture`、`stop_root_capture`、`request_capture_consent`、`start_media_projection`、`release_media_projection`、`prompt_enable_accessibility`、`emit_mode_state`、`session_close`。

**上报规则**：状态变化且 `in_session` → 发 1 条 `mode.state`（含 `capabilities`）；`mode.set` **无论成功/回退/无变化/被拒**都恰好回 1 条 `mode.state`（被拒时先回 `error FORBIDDEN` 再回 `mode.state`）。

### 6.2 规则 1–6（冻结，模型逐条编码）

1. `requested=ROOT`：`root_available=true`（且未运行期失败）→ `ROOT`；否则尝试 `NONROOT`：采集就绪 → `NONROOT` + `root_not_granted`/`root_unsupported`；未就绪 → `NONE` + 同一 root 原因（并请求授权/提示无障碍）。
2. `requested=NONROOT`：`MediaProjection` 已授权 → `NONROOT`；否则 `NONE` + `nonroot_permission_missing`。`a11y_enabled` 只影响 `capabilities.input`（未启用 → 仅观看），**不影响 `active`**（裁定 R9，见 §6.3）。
3. `requested=AUTO`：先探测 root；`root_available=true` → `ROOT`；否则/失败 → 规则 2 的非 root 分支（`fallback_reason` 取 root 失败原因）。
4. 运行期 `ROOT` 失败（连续 3 次 / `ROOT_LOST`）→ `STOP_ROOT_CAPTURE` → 采集就绪则 `NONROOT` + `root_command_failed`，否则 `NONE` + `root_command_failed`（请求授权）。
5. `NONROOT` 采集授权被撤销（`PROJECTION_STOPPED` / `PERMISSION_CHANGED{projection_authorized:false}`）→ `active=NONE`、`fallback_reason=nonroot_permission_missing`；会话中 → `mode.state` + `session.close{reason:"backend_lost"}`。
6. `remote_switch_allowed=false` 且 `mode.set` 来自 controller（`remote=true`）→ `error FORBIDDEN`，不改状态；本地 UI（`remote=false`）始终允许。

**`mode.set` 细节（模型 `MODE_SET` 分支）**
- `mode` 非法 → `error INVALID_ACTION`（仍发 1 条 `mode.state`）。
- `mode == requested` → 无副作用，仍发 1 条 `mode.state`。
- 切换到 `NONROOT`：`requested=NONROOT`，清运行期失败标记，重解析（就绪 → `NONROOT`；否则 `NONE` + `nonroot_permission_missing` + 请求授权）。
- 切换到 `ROOT`（或 `AUTO`）：若 `active=ROOT` 且 `root_available` → 留在 `ROOT`；否则先 `STOP` 当前后端（`STOP_ROOT_CAPTURE`/`RELEASE_MEDIA_PROJECTION`），重置 `root_available=None` 并重新 `probe_root`。
- 每次 `mode.set` 重置 `root_fail_count` 与运行期失败标记。

```mermaid
stateDiagram-v2
  [*] --> NONE: 初始
  NONE --> ROOT: probe ok 且 (auto|root)
  NONE --> NONROOT: 采集就绪 且 (nonroot 或 root 不可用回退)
  ROOT --> NONROOT: 3 次失败 / ROOT_LOST（就绪）
  ROOT --> NONE: 3 次失败 / ROOT_LOST（未就绪，请求授权）
  NONROOT --> NONE: PROJECTION_STOPPED / 投影丢失（会话中另发 session.close backend_lost）
  NONROOT --> ROOT: mode.set(root|auto) 且 probe ok
  ROOT --> NONROOT: mode.set(nonroot)（就绪）
  NONE --> NONROOT: PROJECTION_GRANTED 且 (auto|root|nonroot 的解析结果)
```

### 6.3 裁定 R9：「非 root 就绪」= MediaProjection 已授权（2026-12-23，architect）

- **问题**：ARCHITECTURE §5.5 规则 2 原文「非 root 权限就绪（MediaProjection 授权且 Accessibility 已启用，至少其一可采集）」自相矛盾——「且」与「至少其一」并存；且若要求 a11y 才能 `active=nonroot`，则「只看不控」（只授权投屏、不开无障碍）的合法场景无法建会话。
- **裁定**（已写入 ARCHITECTURE §5.5 规则 2、§10 R9、PROTOCOL §11.3 与变更记录；`backend_fsm.py` docstring 同步）：
  1. 「就绪」= `MediaProjection` 已授权（采集是远程桌面会话的定义能力）。
  2. `AccessibilityService` 已启用与否只决定 `capabilities.input.*`：未启用 → `pointer=[]`、`keys=[]`、`key_injection="none"`、`text="none"`（仅观看）；`active` 仍为 `nonroot`，不关会话、不设 `nonroot_permission_missing`。
  3. 运行期丢失 a11y（`PERMISSION_CHANGED{a11y_enabled:false}`）→ 仅更新能力并推 `mode.state`；运行期丢失投影 → 规则 5 关会话。
  4. 未授权 MediaProjection → `capture.backend="none"` → 无采集后端 → `session.reject{reason:"unsupported"}`（与 TV 侧 t5 结论一致）。
- 模型测试 `test_a11y_loss_keeps_capture_running`、`test_nonroot_starts_with_capture_only_then_a11y`、`test_nonroot_capabilities_with_and_without_a11y` 固化了该裁定。

---

## 7. 手机 vs TV 差异（摘要）

| 维度 | Android 手机（本 spike） | Android TV（`docs/spikes/tv.md`） |
|---|---|---|
| 主要输入 | 触摸（tap/双击/拖拽/滚动合成） | D-pad 焦点导航（多数无触摸屏） |
| 非 root 键注入 | `Back`/`Home` + API 31+ `GLOBAL_ACTION_DPAD_*`（5 键）；API 30 不声明 `Dpad*` | 同口径：API 31+ `GLOBAL_ACTION_DPAD_*` 首选；API 28–30 节点启发式且不声明 `Dpad*` |
| 非 root 文本 | 焦点节点 `ACTION_SET_TEXT`（支持 Unicode） | 同左 |
| root 文本 | `input text` 仅 `[A-Za-z0-9_.%-]` + 空格 | 同左 |
| 采集 | MediaProjection 主路径（12–15 fps）；root `screencap` 兜底（2–5 fps） | 同左（TV 上授权弹窗需遥控器操作） |
| `takeScreenshot` | 不用、不上报 | 不用、不上报 |
| `network_adb` | 不适用 | 不进 MVP（仅文档化人工 adb） |
| 额外边界 | 侧载 App「受限设置」拦截无障碍；输入法/密码框 | Leanback 入口、banner、焦点链 |

---

## 8. 安全边界（对照 SECURITY §7）

| 项 | 措施 | 验证点 |
|---|---|---|
| 命令注入（root） | 白名单 `action` + 逐 token `^[A-Za-z0-9_.%-]+$` + 整数范围 + 无通用 shell；`ProcessBuilder` argv；模型 `root_whitelist.py` 82 用例覆盖 `; | & $ ( ) { } * ! ~ #` 引号 反引号 等 | `test_shell_metacharacters_unsupported` 等 |
| 文本注入 | root：仅安全字符集 + 拒字面 `%s`；非 root：`ACTION_SET_TEXT` 只作用于可编辑节点 | `test_literal_percent_s_is_ambiguous` 等 |
| 键注入 | 只认 §6.2 映射表；无数字键码、无组合键 | `test_raw_numbers_and_names_are_rejected` 等 |
| 权限最小化 | 不申请 `INJECT_EVENTS`/`READ_FRAME_BUFFER`（root 路径走 su）；只申请 FGS/通知权限 | Manifest 审查 |
| 用户同意 | root 仅在设备已 root 且用户在 host 启用「允许 root 模式」后可用；`remote_switch_allowed=false` 拒 controller `mode.set`（`FORBIDDEN`） | 模型 `test_remote_rejected_when_policy_false` |
| 采集告知 | FGS 常驻通知 + 状态栏芯片；`onStop` 即停采并关会话 | 真机 |
| 不越界 | 不绕过锁屏/安全键盘/支付/系统弹窗；`FLAG_SECURE` 不绕过 | 真机 + UI 提示 |
| 审计 | 每次 root 命令记 `{ts, action, argv 脱敏, exit, ms}`；text 只记长度 | 单测/代码审查 |
| 本地存储 | `device_token` 存 `EncryptedSharedPreferences`（SECURITY §9.3） | 代码审查 |
| 受限设置 | README 写明 Android 13+ 侧载 App 需「允许受限设置」；不把 `settings put` 写进 App | 文档审查 |

---

## 9. 性能预算（目标值，非实测）

| 项 | 目标 | 说明 |
|---|---|---|
| MediaProjection 帧率 | balanced 12 fps（`high` 15） | 采集线程「只留最新帧」；编码耗时 < 1/12 s |
| 单帧大小（960 长边 q65） | 30–80 KB 典型，≤ 160 KB 上限估计 | 硬上限 524288 B（PROTOCOL §7） |
| 带宽（balanced） | ≈ 0.4–1.0 MB/s（3–8 Mbps） | 12 fps × 30–80 KB |
| 采集+编码耗时 | 15–40 ms/帧 | `[待真机]` |
| root `screencap` 帧率 | 2–5 fps | `[待真机]`；`actual_fps` 如实上报，触发 `adaptive` 降级到 `low` |
| 输入延迟（LAN） | 端到端 p95 ≤ 150 ms | `[待真机]`；回环只验证 relay 转发 |
| 手势吞吐 | 10–20 手势/秒 | 协议限速 60 条/秒；a11y 串行队列 |
| 自适应降级 | 3 s 内 `actual_fps < 0.6×fps` 或 10 帧均值 > 1.5×(1000/fps) ms → 降档 | PROTOCOL §9 |

---

## 10. 可复用命令与脚本

### 10.1 参考模型测试（本机实测）
```powershell
python -m unittest discover -s experiments/android/model -p "test_*.py"
# Ran 82 tests in 0.005s — OK   (2026-12-23, python 3.12, 无 pytest)
```

### 10.2 设备端能力探针（真机执行）
```powershell
# 方式 A：主机包装（推荐；自动 LF 化、推送、运行、落盘、摘要）
pwsh experiments/android/scripts/run_spike.ps1                    # 自动选唯一设备
pwsh experiments/android/scripts/run_spike.ps1 -Serial <serial>   # 多设备时指定
pwsh experiments/android/scripts/run_spike.ps1 -InjectTest        # 额外发一次无害 swipe（作用于当前屏幕）
# 输出：experiments/android/out/spike-<serial>-<yyyyMMdd-HHmmss>.txt（UTF-8，ASCII 记录）
# 退出码：0 完成；3 缺 adb/脚本；4 无设备或多设备；5 push 失败；6 超时；7 未 done=1

# 方式 B：手工 adb
adb push experiments/android/scripts/device_spike.sh /data/local/tmp/rd_device_spike.sh
adb shell sh /data/local/tmp/rd_device_spike.sh            # 只读；临时目录 /data/local/tmp/rd_spike.<pid>/ 自动清理
adb shell sh /data/local/tmp/rd_device_spike.sh --keep     # 保留临时目录
```
探针输出记录格式 `SPIKE|<section>|<key>=<value>`；section：`device`、`tools`、`display`、`nonroot`、`root`、`inject`、`meta`。关键字段：`root|su_flavor`、`root|screencap_png=rc..;bytes=..;magic=..`、`root|screenrecord_h264`、`root|input_has_*`、`nonroot|a11y_enabled`、`nonroot|a11y_services`、`nonroot|shell_screencap`。

> `run_spike.ps1` 已用假 adb shim 在主机侧验证流程（推送/运行/解析/落盘/退出码），**未在真机 adb 上运行**。

### 10.3 真机手工验证命令（按需）
```bash
adb shell getprop ro.build.version.sdk                 # API 级别（30/31/33/34）
adb shell wm size                                       # Physical size: 1080x2400
adb shell dumpsys media_projection | head -n 20         # 投影会话/授权状态
adb shell settings get secure enabled_accessibility_services
adb shell settings get secure accessibility_enabled
adb shell su -c id                                      # 仅已 root 设备；看 uid=0
adb shell su -c "screencap -p" | wc -c                  # 仅已 root：PNG 字节数（应 > 0）
adb shell su -c "input keyevent KEYCODE_HOME"
adb shell su -c "input text hello%sworld"               # 空格 = %s
adb shell su -c "input tap 540 1200"
adb shell su -c "input swipe 540 1800 540 600 300"
adb shell su -c "input roll 0 3"
adb shell su -c "wm size"
```

### 10.4 从参考模型生成命令（Python，自检/对照用）
```python
# python -c 示例（在仓库根目录运行）
from experiments.android.model.root_whitelist import build_root_command, SuFlavor
p = build_root_command({"action": "tap", "x": 540, "y": 1200}, screen_w=1080, screen_h=2400)
print(p.su_argv)   # ('su', '-c', 'input tap 540 1200')
p = build_root_command({"action": "text", "text": "hello world"}, screen_w=1080, screen_h=2400)
print(p.su_string) # input text hello%sworld
p = build_root_command({"action": "keyevent", "code": "Back"}, screen_w=1080, screen_h=2400)
print(p.su_string) # input keyevent KEYCODE_BACK
```
（`experiments/android/model` 目前无 `__init__.py`；作为包导入时按上例需从仓库根以命名空间包方式运行，或 `sys.path.insert(0, "experiments/android/model")` 后 `import root_whitelist`。）

### 10.5 状态机驱动示例（Python，伪代码级）
```python
import sys; sys.path.insert(0, "experiments/android/model")
from backend_fsm import BackendManager, Mode

m = BackendManager(requested=Mode.AUTO, remote_switch_allowed=True)
o = m.handle("STARTUP")                 # -> actions: ('probe_root',)
o = m.handle("ROOT_PROBE_RESULT", ok=False, reason="root_not_granted")
# -> actions: ('request_capture_consent','prompt_enable_accessibility')
o = m.handle("PROJECTION_GRANTED")      # -> active=NONROOT（a11y 未开 = 仅观看）
o = m.handle("START_SESSION")           # in_session=True
o = m.handle("PERMISSION_CHANGED", a11y_enabled=True)   # -> capabilities.input 变为可输入；推 mode.state
o = m.handle("PROJECTION_STOPPED")      # -> actions: ('emit_mode_state','session_close'), session_close_reason='backend_lost'
```

### 10.6 Kotlin 片段（t9/t10 实现参考，**未编译** `[未验证]`）

**A. MediaProjection 采集（API 30–34 兼容）**
```kotlin
// AndroidManifest.xml
// <uses-permission android:name="android.permission.FOREGROUND_SERVICE"/>
// <uses-permission android:name="android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION"/>
// <uses-permission android:name="android.permission.POST_NOTIFICATIONS"/>
// <service android:name=".HostService" android:exported="false"
//          android:foregroundServiceType="mediaProjection"/>

// 1) 授权（Activity 前台）
val mgr = getSystemService(MediaProjectionManager::class.java)
val intent = if (Build.VERSION.SDK_INT >= 34)
    mgr.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
else mgr.createScreenCaptureIntent()
startActivityForResult(intent, REQ_CAPTURE)

// 2) onActivityResult(RESULT_OK, data) 后启动 FGS 并把 resultCode/data 传给 HostService
// 3) HostService 内：
startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
val projection = mgr.getMediaProjection(resultCode, data)!!
projection.registerCallback(object : MediaProjection.Callback() {
    override fun onStop() { backendManager.handle("PROJECTION_STOPPED") }   // 规则 5
}, handler)
val reader = ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, /*maxImages*/ 2)
val vd = projection.createVirtualDisplay("rd", w, h, dpi,
    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, reader.surface, null, handler)
// 采集线程：
while (running) {
    val image = reader.acquireLatestImage() ?: continue
    try {
        val bmp = imageToBitmap(image)          // plane[0].buffer + rowStride
        val scaled = scaleLongEdge(bmp, longEdge)
        val jpeg = ByteArrayOutputStream().also { scaled.compress(Bitmap.CompressFormat.JPEG, quality, it) }.toByteArray()
        sendFrame(scaled.width, scaled.height, jpeg)   // 24B 头 + JPEG
    } finally { image.close() }
}
```

**B. AccessibilityService 手势/文本**
```kotlin
class RdAccessibilityService : AccessibilityService() {
    override fun onAccessibilityEvent(e: AccessibilityEvent?) {}
    override fun onInterrupt() {}
    override fun onServiceConnected() { bridge.onA11yEnabled(true) }
    override fun onUnbind(intent: Intent?): Boolean { bridge.onA11yEnabled(false); return super.onUnbind(intent) }

    fun tap(px: Float, py: Float) {
        val p = Path().apply { moveTo(px, py); lineTo(px, py) }
        val g = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(p, 0, 50)).build()
        dispatchGesture(g, null, null)
    }
    fun drag(x1: Float, y1: Float, x2: Float, y2: Float, ms: Long) {
        val p = Path().apply { moveTo(x1, y1); lineTo(x2, y2) }
        dispatchGesture(GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(p, 0, ms)).build(), null, null)
    }
    fun setText(text: String): Boolean {
        val node = findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return false
        if (!node.isEditable) return false
        val args = Bundle().apply { putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text) }
        return node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
    }
    fun global(action: Int) = performGlobalAction(action)   // GLOBAL_ACTION_BACK / HOME / DPAD_* (API 31+)
}
```

**C. RootBackend（`ProcessBuilder` + 超时 + 词法校验）**
```kotlin
fun runRoot(plan: CommandPlan, timeoutMs: Long = 3_000): RootResult {
    val pb = ProcessBuilder(plan.suArgv.toList())   // ("su","-c","input tap 1 2")
    pb.redirectErrorStream(true)
    val proc = pb.start()
    val out = proc.inputStream.readBytesAsync()      // 必须并发读，避免管道写满阻塞
    if (!proc.waitFor(timeoutMs, TimeUnit.MILLISECONDS)) { proc.destroyForcibly(); return RootResult.Timeout }
    return RootResult.Exit(proc.exitValue(), out.await())
}
// plan 只能由 root_whitelist 等价逻辑生成：action 白名单 + 逐 token ^[A-Za-z0-9_.%-]+$ + 整数范围
```

### 10.7 回填解析（PowerShell）
```powershell
$f = Get-ChildItem experiments/android/out/spike-*.txt | Sort-Object LastWriteTime | Select-Object -Last 1
Select-String -Path $f.FullName -Pattern '^SPIKE\|(device|root|nonroot)\|'
```

---

## 11. 真机验证清单（拿到设备后按序执行并回填）

> 设备要求：至少一台 Android 11–14 真机；root 项需一台已 root（Magisk/KernelSU/APatch 任一）设备或模拟器（AVD 无 root 时标 N/A）。每项记录 `结果 / 证据（spike 文件行或截图）`。

### P0（阻塞 t10 验收）
| ID | 验证项 | 预期 | 结果 |
|---|---|---|---|
| A-P0-1 | `run_spike.ps1` 在真机跑通，输出含 `SPIKE\|meta\|done=1` | 退出码 0 | 待回填 |
| A-P0-2 | 记录 `sdk`（30/31/33/34）、机型、ROM | 落在矩阵内 | 待回填 |
| A-P0-3 | MediaProjection 授权弹窗 → 授权 → FGS 通知常驻（Android 13+ 先授通知） | 无崩溃；`onStop` 可触发 | 待回填 |
| A-P0-4 | balanced（960/12/65）实测 `actual_fps` 与单帧字节数 | ≥ 8 fps；单帧 ≤ 160 KB | 待回填 |
| A-P0-5 | 开启无障碍后 tap / drag / 文本（`ACTION_SET_TEXT`）生效 | 三者在真实 App 生效 | 待回填 |
| A-P0-6 | 关闭无障碍（保持投屏）→ 仅观看：`capabilities.input.*` 为空，会话不关 | 与 §6.3 一致 | 待回填 |
| A-P0-7 | 会话中用户从状态栏停止投屏 → `mode.state` + `session.close{backend_lost}` | 顺序正确 | 待回填 |
| A-P0-8 | Android 13/14 侧载后无障碍「受限设置」路径可走通（README 步骤） | 用户能开启 | 待回填 |
| A-P0-9 | root 设备：`su -c id` → `uid=0`；`screencap -p` 字节数 > 0；`input tap/keyevent/text` 生效 | `su_flavor=su_c` 优先 | 待回填 |
| A-P0-10 | root 采集实测帧率（`actual_fps`）与单帧字节 | 2–5 fps；如实上报 | 待回填 |
| A-P0-11 | root 命令连续 3 次失败（可停掉 su 授权模拟）→ 回退 nonroot / none + `root_command_failed` | 状态机一致 | 待回填 |
| A-P0-12 | `FLAG_SECURE` 页面（如某银行/DRM 视频）→ 黑屏且 UI 提示 | 不崩溃 | 待回填 |

### P1（增强）
| ID | 验证项 | 预期 | 结果 |
|---|---|---|---|
| A-P1-1 | 双击（`count=2`）在桌面图标/列表项上触发双击语义 | 系统双击阈值内 | 待回填 |
| A-P1-2 | 滚动合成（`pointer.scroll`）在列表/设置页的滚动方向与距离可接受 | `delta_y>0` 内容向下 | 待回填 |
| A-P1-3 | `input roll dx dy` 在该 ROM 是否生效；无效则回退 `swipe` | 有回退日志 | 待回填 |
| A-P1-4 | 旋转屏幕后 `width/height` 更新、帧不撕裂 | 1 s 内恢复 | 待回填 |
| A-P1-5 | `su 0 sh -c` / `su 0 argv` 兼容形态（旧管理器设备） | `su_flavor` 正确 | 待回填 |
| A-P1-6 | `screenrecord --output-format=h264` 是否可用（仅记录，不进 MVP） | `sr_has_output_format=1/0` | 待回填 |
| A-P1-7 | API 31+ `GLOBAL_ACTION_DPAD_*` 在手机上触发方向焦点（外接键盘/桌面模式场景） | 焦点移动 | 待回填 |
| A-P1-8 | 密码框/安全键盘上 `ACTION_SET_TEXT` 被拒 → `ACTION_FAILED`，不重试 | 无异常 | 待回填 |

### 回填格式
在 §13「真机验证结果」表追加：`| A-P0-x | 设备/ROM/API | PASS/FAIL/N/A | 证据（文件:行 或 截图名）| 备注 |`，并把 FAIL 项的结论同步到 §12 风险。

---

## 12. 风险与待验证项

| # | 风险/未知 | 影响 | 缓解 |
|---|---|---|---|
| R1 | 无真机/无 JDK/Android SDK：Kotlin 零编译、性能数字全为预算 | t9/t10 只能在有 SDK 的机器上首次编译 | 参考模型（Python）+ 纯逻辑单测先行；Kotlin 逐条对齐模型；TEST_REPORT 单列「本环境不可验证」 |
| R2 | 厂商 ROM 差异（MIUI/ColorOS/EMUI 的后台清理、自启动、无障碍被杀、侧载限制） | 会话中途 `a11y` 被关 / FGS 被杀 | FGS 常驻通知 + `PERMISSION_CHANGED` 动态更新能力；README 列出厂商设置路径 |
| R3 | root 采集帧率低（`screencap` 串行） | root 模式下画面卡顿 | 如实上报 `actual_fps` + `adaptive` 降级；root 优先用于输入、采集优先 MediaProjection（`auto` 下可考虑「采集用投影 + 输入用 root」？**不做**：MVP 后端为整体切换，避免混合后端的 `capabilities` 语义复杂化；若真机证明必要，提 ADR） |
| R4 | `input roll` 部分 ROM 无效 | 滚动失效 | 回退 `swipe` 合成（§5.5） |
| R5 | `su -c` 在个别管理器不可用 | root 探测失败 | 兼容形态 `su 0 sh -c` / `su 0 argv`（§5.1，仅探测到后切换） |
| R6 | 文本输入受限（root 仅 `[A-Za-z0-9_.%-]` + 空格；非 root 仅焦点可编辑节点） | 中文/符号输入不可用 | 文档与 UI 明示；非 root 优先；ROADMAP：剪贴板/输入法通道（非 MVP） |
| R7 | Android 14 单应用共享导致只采到一个 App | 画面不含桌面/其他 App | API 34+ 请求 `createConfigForDefaultDisplay()`（整屏）；`[待真机]` 确认 ROM 行为；若不可控 → 提示用户选「整个屏幕」 |
| R8 | `dispatchGesture` 被用户触摸打断 / 系统拒绝 | 输入偶发失败 | 手势回调 `onCancelled` → `ACTION_FAILED`；串行队列 |
| R9 | 参考模型 `_capabilities()` 输出 API 31+ 基线 | API 30 设备若直接照搬会虚报 `Dpad*` | 文档与模型注释明确：phone/TV 壳按 `Build.VERSION.SDK_INT >= 31` 裁剪 `keys`（§4.3） |

---

## 13. 真机验证结果

> 尚无真机数据（2026-12-23）。回填见 §11 格式。

| ID | 设备 / ROM / API | 结果 | 证据 | 备注 |
|---|---|---|---|---|
| — | — | — | — | 待真机 |

---

## 14. 与冻结契约的对照 / 变更记录

| 日期 | 事项 | 处置 |
|---|---|---|
| 2026-12-23 | **R9 裁定**：§5.5 规则 2「非 root 就绪」歧义 | 回写 ARCHITECTURE §5.5 规则 2、§10 R9；PROTOCOL §11.3 + 变更记录；`backend_fsm.py` docstring。口径：就绪 = MediaProjection 已授权；a11y 只影响 `capabilities.input.*`（未启用 = 仅观看） |
| 2026-12-23 | **t5 反证回写**（TV 非 root D-pad，与手机共享口径） | ARCHITECTURE §5.4 重写（API 31+ `GLOBAL_ACTION_DPAD_*`；API 28–30 节点启发式且不声明 `Dpad*`；`network_adb` 不进 MVP；`takeScreenshot` 不上报 `capture.backend`；边界表；`Enter` 与 `DpadCenter` 同映射 `GLOBAL_ACTION_DPAD_CENTER`）；§5.3 降级采集说明；§9 t11 交付项；§10 R5；ADR-001 G6；PROTOCOL §6.2 映射表与 keys 精确子集原则 |
| 2026-12-23 | **root `input text` 口径收紧**（模型与冻结文档对齐） | ARCHITECTURE §5.2 文本行、SECURITY §7.3、PROTOCOL §6.2 注释：编码后 token 须过 `^[A-Za-z0-9_.%-]+$`；其余（非 ASCII、其它可打印标点、字面 `%s`）→ `UNSUPPORTED_ACTION` |
| 2026-12-23 | 新增参考模型与探针脚本 | `experiments/android/model/{backend_fsm,root_whitelist}.py` + 测试（82 用例 OK）；`experiments/android/scripts/{device_spike.sh,run_spike.ps1}` |
| 2026-12-23 | 未改动项（确认一致） | PROTOCOL §7 帧头（v1.1 u32 BE）与 §9 流策略、§5.5 capabilities 枚举、SECURITY §7.2 非 root 注入边界 |
| 2026-12-23 | **t9 核心库落地** | 新增 `agents/android/core/`（Kotlin，AGP 8.13.2 / Kotlin 2.0.20 / OkHttp 4.12.0）：协议/帧/配对/凭据存储、`RootWhitelist`+`RootBackend`+`SuExecutor`、`NonRootBackend`+`MediaProjectionCapture`+`ProjectionService`+`RdAccessibilityService`、`BackendStateMachine`+`BackendManager`、`HostAgent`；与参考模型语义对齐（§16）。JVM 单测 78 项全过；真机项未验证 |

---

## 15. 参考（离线未访问，链接供后续核对）`[A]`

- MediaProjection：<https://developer.android.com/media/grow/media-projection>（Android 14 变更：`FOREGROUND_SERVICE_MEDIA_PROJECTION`、`MediaProjection.Callback`、单次令牌、`MediaProjectionConfig`）
- 前台服务类型：<https://developer.android.com/develop/background-work/services/fgs/service-types>
- 通知运行时权限（Android 13）：<https://developer.android.com/develop/ui/views/notifications/notification-permission>
- AccessibilityService：<https://developer.android.com/reference/android/accessibilityservice/AccessibilityService>（`dispatchGesture`、`performGlobalAction`、`GLOBAL_ACTION_DPAD_*` API 31）
- GestureDescription：<https://developer.android.com/reference/android/accessibilityservice/GestureDescription>
- AccessibilityNodeInfo：<https://developer.android.com/reference/android/accessibilityservice/AccessibilityNodeInfo>（`ACTION_SET_TEXT`、`ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE`）
- `input` / `screencap` / `screenrecord` / `wm`：AOSP `frameworks/base/cmds/`（`input`、`screencap`、`screenrecord`）
- 受限设置（侧载 App 无障碍开关）：<https://developer.android.com/guide/topics/manifest/manifest-application> / Android 13 行为变更文档 `[B]`
- 本仓库：`docs/spikes/tv.md`（TV 侧结论 F1–F6）、`tests/e2e/vectors/`（帧向量，QA 提供）

---

## 16. t9 实现落地：`agents/android/core/`（Kotlin 共享核心）

> 参考模型 `experiments/android/model/*.py`（t3）→ Kotlin 正式实现（t9）。源码与 API 见 `agents/android/core/README.md`。

### 16.1 与参考模型对照

| 参考模型（t3） | Kotlin 实现（t9） | 一致性 |
|---|---|---|
| `root_whitelist.py`（白名单命令构建、文本编码、`KEYCODE_MAP` 34 项、探测失败分类） | `root/RootWhitelist.kt`（`planId/planWmSize/planScreencap/planTap/Swipe/Roll/Keyevent/Text`、`buildRootCommand`、`encodeRootText`、`parseSuIdOutput`、`parseWmSize`、`classifyProbeFailure`） | 语义逐条移植：同白名单二进制（`id`、`wm size`、`screencap -p`、`input tap|swipe|roll|keyevent|text`）、同 `SAFE_TOKEN_RE=^[A-Za-z0-9_.%-]+$`、同 ASCII 0x20–0x7E 文本约束（1–1024 字符 / ≤4096 B，非 ASCII 与字面 `%s` → `UNSUPPORTED_ACTION`）、同 drag 50–3000 ms、scroll ±20、同 `KEYCODE_MAP`；支持 3 种 su 启动形态（`SU_C`/`SU_0_SH_C`/`SU_0_ARGV`） |
| `backend_fsm.py`（模式/回退/3 次失败/权限事件/输出动作） | `backend/BackendStateMachine.kt` + `backend/BackendManager.kt` | 规则 1–7 与 §8 表一致：`AUTO` 探测→root/回退；`ROOT` 不可用即回退；`NONROOT` 不探测 root；root 运行期 3 次失败（采集或 `ACTION_FAILED`）→ `root_available=false` + `STOP_ROOT_CAPTURE` + 回退 `nonroot`（`root_command_failed`）；`ProjectionStopped` → 会话中 `SESSION_CLOSE(backend_lost)`；`ModeSet` 恒回 `mode.state`（远程禁切 `FORBIDDEN`、未知模式 `INVALID_ACTION`）；能力门禁在 `BackendManager.dispatch` 先行（不触达后端、不计失败） |
| `device_spike.sh` / `run_spike.ps1`（真机探针） | `nonroot/ProjectionService.kt`、`MediaProjectionCapture.kt`、`RdAccessibilityService.kt`、`root/RootBackend.kt`、`SuExecutor.kt` | 组件实现与探针假设一致；**真机行为仍未验证**（见 §13） |

### 16.2 新增实现范围（超出参考模型的工程件）

- 协议层：`protocol/{Protocol,Json,Errors,Envelope,Capabilities,StreamConfig,InputAction,FrameCodec}.kt`（零依赖 JSON、25 错误码、24 B 帧头 `"RD"` v1、3 档流策略 + 自适应降档）。
- 连接层：`ws/{Transport,OkHttpTransport,ProtocolClient}.kt`（hello 5 s 超时、ping 10 s/pong 30 s 超时、指数退避、不可重试 close code 4001/4002/4005/4006/4011）。
- 配对与凭据：`pairing/{RelayRestClient,PairingManager}.kt`、`store/{TokenStore,EncryptedTokenStore}.kt`（REST `/api/v1/*`，token 只走 `Authorization` 头与 `hello` payload）。
- 编排：`host/HostAgent.kt`（`session.invite→accept(h-reply)`、`session.opened→stream.state+mode.state`、`input` 路由与 `ref`、`mode.get/set`、`stream.configure`、采集循环/节流/降档、`Observer` 输出 `HostAction`）。
- Android 组件：`ProjectionService`（`foregroundServiceType="mediaProjection"`，Android 14 `MediaProjection.Callback`）、`RdAccessibilityService`（API 31+ `GLOBAL_ACTION_DPAD_*`；API 28–30 Enter/DpadCenter 走焦点节点 `ACTION_CLICK` 启发式）、`AndroidFrameEncoder`（PNG/Bitmap → JPEG）。

### 16.3 验证证据（2026-12-23，本机）

- 环境：JDK 17 `D:\AItool\jdk17`、Android SDK `D:\AItool\android-sdk`、Gradle 8.14.6、AGP 8.13.2、Kotlin 2.0.20、OkHttp 4.12.0。
- 工作区路径含非 ASCII（`D:\Documents\远程桌面`）导致 Gradle test worker `@argfile` 在 GBK 下乱码（`ClassNotFoundException`）；用目录联接 `C:\Users\Z\AppData\Local\Temp\rd-android → agents/android` 规避。
- `:core:testDebugUnitTest`：**78 tests, 0 failures**（`HostAgentTest` 36、`RelayRestClientTest` 22、`ProtocolClientTest` 20）。
- `:core:assembleDebug`：成功，`core-debug.aar` 340,785 B。
- 未验证：真机/模拟器上的 MediaProjection 像素路径、前台服务通知与 Android 10/13/14 权限、AccessibilityService 手势与 `ACTION_SET_TEXT`、Keystore 加密存储、真实 `su` 授权/SELinux、真实 WebSocket 断线重连。需按 §11 格式回填 §13 表。
