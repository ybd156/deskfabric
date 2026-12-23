# Spike：Android TV / Google TV 作为 host 的采集与控制路径及 root 边界（t5）

- 状态：**定稿（桌面研究 + 设计结论），全部运行时行为未真机验证**
- 适用版本：Android TV 9（API 28）及以上、Google TV（Android 11/12/13/14）。Fire TV / Tizen / webOS 不在范围内（Tizen/webOS 不可作为被控端；Fire OS 属 Amazon 私有体系）。
- 关联：`docs/ARCHITECTURE.md` §5.4/§5.5、`docs/PROTOCOL.md` §5.5/§6.2/§7/§9/§11.3、`docs/SECURITY.md` §7.2/§7.3、`docs/spikes/android.md`；后续实现任务 t11（`agents/android/tv/`）。
- 本文所有能力名、键名、字段/枚举值与 `docs/PROTOCOL.md`（proto=1，含 §7 勘误 v1.1）和 `docs/ARCHITECTURE.md`（v1）对齐；与冻结文档的差异集中在 §0.2 的修订建议。

## 0. 结论速览（TL;DR）

1. **MVP 推荐：TV Agent 采用「非 root 优先、root 可选加速」的双后端**，与手机端共用 `agents/android/core/` 的 `BackendManager`（`requested ∈ {auto, root, nonroot}`、`active ∈ {root, nonroot, none}`）。
   - **采集**：`MediaProjection`（`VirtualDisplay` + `ImageReader` → 缩放 → JPEG）为首选，对应 `capabilities.capture.backend = "media_projection"`；用户在 TV 上用遥控器点一次系统授权弹窗。**未授权时**按 PROTOCOL §5.2/§5.5 与 ARCHITECTURE §5.5：`capture.backend = "none"`，若在会话建立阶段则必须 `session.reject{reason:"unsupported"}`（控制器仍可 `mode.get` / 本地授权后重试）。root 后端未获投屏授权时降级 `capture.backend = "root_screencap"`（`screencap -p`，1–3 fps 量级）。
   - **非 root 的 active 判定（R9，Lead 裁定）**：`requested=nonroot` 只要 **MediaProjection 已授权** 即 `active=nonroot`、`fallback_reason=null`；**Accessibility 未启用只影响输入能力**（`capabilities.input` 的 `pointer/keys` 为空、`key_injection="none"`、`text="none"`，即「仅观看」），**不得**置 `active=none` 或设 `nonroot_permission_missing`；仅当 MediaProjection 未授权才 `active=none` + `fallback_reason="nonroot_permission_missing"`。
   - **控制（D-pad）**：
     - **Android 12+（API 31+）非 root**：`AccessibilityService.performGlobalAction(GLOBAL_ACTION_DPAD_UP / DOWN / LEFT / RIGHT / CENTER)` + `GLOBAL_ACTION_BACK / HOME`（为 TV 无障碍新增的公开 API，见 §0.2）。系统级注入，覆盖 D-pad 应用面最广。能力上报仍为 `input.key_injection = "accessibility_nodes"`，`input.keys` 声明 `DpadUp/DpadDown/DpadLeft/DpadRight/DpadCenter/Enter/Back/Home`。
     - **Android 9–11（API 28–30）非 root**：**没有方向键注入的公开 API**。按 ARCHITECTURE §5.4 优先级 1 基线：`GLOBAL_ACTION_BACK/HOME` + 节点 `ACTION_CLICK / ACTION_FOCUS / ACTION_ACCESSIBILITY_FOCUS` 启发式方向导航（依赖应用暴露节点，覆盖有限）。**建议 `input.keys` 只声明 `DpadCenter/Enter/Back/Home`**，不虚报 `Dpad*`（见 §0.2 提案 R1）；UI 明确显示「受限：仅节点点击/返回主页」。
     - **root 模式**：`su -c input keyevent <NAME>`（NAME 仅来自 PROTOCOL §6.2 映射表，见 §5），`key_injection = "root_input"`，`input.text = "root_input"`（仅 ASCII 0x20–0x7E）；采集仍优先 `MediaProjection`，未授权时退化为 `root_screencap`。完整 D-pad 支持，但**不含媒体键/音量键/Recents**（PROTOCOL v1 `key.code` 枚举无这些键，见 §3.4）。
   - **root 定位**：仅作为可选加速/兜底（已解锁 bootloader、Magisk、AOSP/开发板、Shield 等），零售 TV 大多不可 root，不得作为默认依赖。
2. **不纳入 MVP**：Android TV Remote v2 协议（私有 TLS+protobuf，仅按键无画面，固件兼容性风险，作为未来「无 Agent 基础遥控」备选）；用户自开的无线 ADB 仅写入部署文档作为人工救急通道，**不进 App 代码**（t5 评估结论：`network_adb` 在 MVP 时间盒内不推荐实现，见 §0.2 提案 R2）。
3. **明确降级边界**：`FLAG_SECURE` / DRM（Widevine L1）播放画面在 MediaProjection、`screencap`、`takeScreenshot` 下均为黑屏/缺失，**无 root 侧不绕过**；此时仍可发送按键，控制端需提示「受保护内容不可见」（`capabilities.capture.secure_content_black = true`）。TV 待机/屏保时采集停止、按键可能唤醒设备但不保证点亮，UI 需呈现「设备休眠」。
4. **Leanback 入口与安装**：Manifest 声明 `android.software.leanback`、`LEANBACK_LAUNCHER`、`android:banner`、`Theme.Leanback`；DPAD 焦点用可聚焦控件链 + 焦点高亮；首启用大字号配对码与三步引导（无障碍、投屏授权、开始托管）。安装以 `adb connect <TV_IP>:5555` + `adb install -r` 侧载为主，Play Store 上架不在 MVP。

### 0.1 证据等级图例

| 标记 | 含义 |
|---|---|
| `[A]` | Android 公开 API/官方文档层面的事实（无需设备即可确认） |
| `[B]` | 社区逆向/工程经验，版本相关，可能随固件变化 |
| `[待真机]` | 本机无 TV 设备，结论为设计预期，必须按 §10 清单实测后回填 |
| `[未验证]` | 本机缺 JDK/Android SDK，未编译、未运行 |

**本机环境自检（2026-12-23，Windows）**：`java`/`javac`/`adb`/`gradle`/`kotlinc`/`sdkmanager` 均不存在，`ANDROID_HOME`/`ANDROID_SDK_ROOT`/`JAVA_HOME` 均为空；无 Android TV 真机或模拟器。因此本 spike **无编译产物、无真机数据**，性能数字均为预算目标而非实测值。

### 0.2 对冻结文档的反馈与修订建议（t5 反证，Lead 已裁定）

ARCHITECTURE §5.4 写明「AccessibilityService 没有注入方向键事件的公开 API；本决策部分依赖 t5，若 t5 提供反证则按变更条件修订并在 `docs/spikes/tv.md` 记录」。**t5 提供如下反证与落地建议**；Lead 已对六条逐条裁定（2026-12-23），状态如下表：

| 编号 | 发现 | 建议 | 裁定 |
|---|---|---|---|
| **F1** | **Android 12（API 31）起 `AccessibilityService` 新增 `GLOBAL_ACTION_DPAD_UP / DOWN / LEFT / RIGHT / CENTER`**（`AccessibilityService.GLOBAL_ACTION_DPAD_*`，为 TV/无障碍场景提供方向键全局动作）`[A]`（常量名以编译 SDK 为准，实现时引用符号，不写裸数值） | **R1（修订 §5.4 优先级 1）**：API ≥ 31 时非 root 首选全局 D-pad 动作；API 28–30 才退回节点启发式。`key_injection` 仍为 `accessibility_nodes`（协议枚举无需新增），`input.keys` 按 API 分级声明（见 §7）。验证门槛：Android TV AVD API 31+ 跑通「打开设置→移动焦点→点击应用→返回」+ 至少一台真机 `[待真机]`。 | **采纳**：API 31+ 非 root 首选 `GLOBAL_ACTION_DPAD_*`；`key_injection` 仍 `accessibility_nodes`；`keys` 按 API 分级。 |
| **F2** | `PROTOCOL` v1 `capabilities.capture.backend` 枚举为 `media_projection|root_screencap|gdi|dxgi|none`，**没有 `accessibility_screenshot`**。而 ARCHITECTURE §5.3 提及 `takeScreenshot`（API 30+）低帧率兜底 | **R3**：`takeScreenshot` 在 v1 中**不作为可上报采集后端**（不上报、不虚报）；未获 MediaProjection 时按 `capture.backend="none"` 处理 → `session.reject{reason:"unsupported"}`。如需作为正式后端，v1.1 协议扩展枚举值（需架构/协议修订）。TV 实现可保留其内部实验代码但不接入会话。 | **采纳**：`takeScreenshot` 不接会话、不作 `capture.backend`；无 MediaProjection → `capture.backend="none"` → `session.reject{reason:"unsupported"}`。 |
| **F3** | ARCHITECTURE §5.4 优先级 2 把 `network_adb` 列为「仅当 t5 证明时间盒内可行才交付」 | **R2**：t5 结论 = **MVP 内不交付**（需 App 内实现 ADB host + RSA/配对码授权 + 端口发现，安全等价 shell 全权，TV 固件端口/配对差异大；时间盒与安全成本均不划算）。保留 §5.4 优先级 3 及 root 路径；`key_injection` 不出现 `network_adb`。人工 `adb` 仅写入部署文档。 | **采纳**：`network_adb` 不进 MVP，仅文档化人工 adb。 |
| **F4** | PROTOCOL v1 `key.code` 枚举无媒体键/音量键/Recents/`Power` | 不新增；TV 场景只声明枚举内键（§3.2）。媒体/音量作为 v1.1 提案，不在 MVP。 | **采纳**：不新增、不声明媒体/音量/Recents/Power。 |
| **F5** | ARCHITECTURE §5.5 的「非 root 权限就绪（MediaProjection 授权且 Accessibility 已启用，至少其一可采集）」表述存在歧义 | ~~TV 实现取严格口径：两者缺一 → `active=none`、`fallback_reason="nonroot_permission_missing"`~~ | **驳回**：按 ARCHITECTURE §5.5 规则 2 与 §10 R9——`requested=nonroot` 只要 MediaProjection 已授权即 `active=nonroot`、`fallback_reason=null`；Accessibility 未启用只影响输入能力（`input.*` 为空/`none`，仅观看），**不得**置 `none` 或设 `nonroot_permission_missing`；仅 MediaProjection 未授权才 `active=none` + `nonroot_permission_missing`。 |
| **F6** | 非 root `Enter` 在协议中是独立键码，但全局动作只有 `GLOBAL_ACTION_DPAD_CENTER` | 非 root 下 `Enter` 与 `DpadCenter` 同义映射到 `GLOBAL_ACTION_DPAD_CENTER`；root 下分别映射 `KEYCODE_ENTER` / `KEYCODE_DPAD_CENTER`。两者在非 root `keys` 中可同时声明（语义相同），文档注明。 | **采纳**：非 root `Enter` 与 `DpadCenter` 同映射 `GLOBAL_ACTION_DPAD_CENTER`；root 分别 `ENTER`/`DPAD_CENTER`。 |

## 1. 范围与方法

- 目标：验证 Android TV/Google TV 作为 **host（被控端）** 的采集与控制路径，给出 t11（`agents/android/tv/`）可实现的后端边界与降级规则。
- 非目标：TV 作为控制端（ARCHITECTURE §1.2：TV 仅 host）；绕过 DRM/FLAG_SECURE；TV Remote v2 实现；Play Store 上架。
- 方法：因本机无 JDK/SDK/真机/外网，本 spike 基于 Android 公开 API 文档与既有开源实现（scrcpy、Android TV Remote 逆向、ADB 协议、MediaProjection 文档）做桌面研究；所有运行时结论均标 `[待真机]` / `[未验证]`，并在 §10 给出可执行的验证清单，t11/QA 真机阶段必须逐项回填。

## 2. 非 root 方案对比

| 方案 | 原理 | 画面 | 按键/控制 | 覆盖范围 | 授权/前提 | 结论 |
|---|---|---|---|---|---|---|
| **A. AccessibilityService（全局动作 + 节点）** | 系统绑定无障碍服务；API 31+ `performGlobalAction(GLOBAL_ACTION_DPAD_*)`；`GLOBAL_ACTION_BACK/HOME`；`getRootInActiveWindow()/getWindows()` 节点 `ACTION_CLICK/ACTION_FOCUS/ACTION_ACCESSIBILITY_FOCUS`；`ACTION_SET_TEXT`；`dispatchGesture` | 无（采集另走 MediaProjection） | API 31+：D-pad 方向/确认 + Back + Home `[A]`；API 28–30：仅 Back/Home + 节点点击/启发式焦点 `[B]`；文本 `ACTION_SET_TEXT` | 系统设置、Leanback 标准应用（有节点）✅；自绘/GL/游戏/部分播放器 ❌ 或 ⚠️ | 用户 TV 设置里启用无障碍服务（`BIND_ACCESSIBILITY_SERVICE`，`exported=true`） | **MVP 基线，必选** |
| **B. Android TV Remote v2（配对+按键）** | mDNS `_androidtvremote2._tcp`；配对端口 6467（TLS + protobuf，TV 显示 6 位码）；命令端口 6466（TLS，`RemoteMessage` 的 `remote_key_inject` 携带 `RemoteDirection` 与 key code）`[B]` | 无 | 完整遥控键（D-pad/Back/Home/音量/媒体）`[B]` | 官方遥控器等价；对系统/应用都有效 | 需与 TV 配对（6 位码）；需逆向 protobuf 定义；固件版本差异 `[待真机]` | **不纳入 MVP**；列 ROADMAP「无 Agent 基础遥控」；非本团队协议，无文本/画面，维护风险高 |
| **C. 用户自开的无线 ADB（`adb connect`/`input`/`screencap`）** | 用户在开发者选项开启网络调试（5555）或 Android 11+ 无线调试（配对码）；PC/手机端以 ADB client 协议连接并发送 `input keyevent` / `exec-out screencap -p` / `screenrecord` | 单帧 PNG（数百 ms–1 s+）或 `screenrecord` H.264 流（待真机） | `input keyevent KEYCODE_DPAD_*` 等完整键；`input text` 仅 ASCII | 等价 ADB shell 全权（锁屏/安全键盘除外） | 需 RSA 授权或配对码；TV 端口/开关因厂商而异；等价完全 shell 权限 | **不进 App**；仅部署文档人工救急；见 §0.2 F3 |
| D. root（`su`） | 见 §5 | MediaProjection 或 `screencap -p` | `input keyevent` 全量协议键、`input tap/swipe/roll`、`input text` | 所有响应输入事件的应用/系统界面（安全键盘/锁屏除外） | 设备已 root + 用户启用「允许 root 模式」 | **可选加速/兜底**，非默认依赖 |

### 2.1 结论

- **默认 `auto`**：有 root 且用户启用 → root 优先（`active=root`）；否则非 root（`active=nonroot`）；非 root 未授权 → `active=none` + `fallback_reason` 按 §5.5 规则。
- 非 root 的 D-pad 能力**按 API 分级**（§3），而不是一刀切「仅节点」。

## 3. D-pad 键注入限制与可覆盖应用范围

### 3.1 API 分级能力（非 root）

| 能力 | API 31+（Android 12+） | API 28–30（Android 9–11） |
|---|---|---|
| `DpadUp/Down/Left/Right` | `performGlobalAction(GLOBAL_ACTION_DPAD_*)` `[A]` | ❌ 无公开注入 API；仅 §5.4 节点启发式（best-effort）`[B]` |
| `DpadCenter` / `Enter` | `GLOBAL_ACTION_DPAD_CENTER` `[A]` | 焦点节点 `ACTION_CLICK`（`findFocus(FOCUS_INPUT|FOCUS_ACCESSIBILITY)` 或遍历选焦点）`[B]` |
| `Back` | `GLOBAL_ACTION_BACK` `[A]` | `GLOBAL_ACTION_BACK` `[A]` |
| `Home` | `GLOBAL_ACTION_HOME` `[A]` | `GLOBAL_ACTION_HOME` `[A]` |
| `Menu` | ❌ `UNSUPPORTED_ACTION`（不声明） | ❌（不声明） |
| 文本 | 节点 `ACTION_SET_TEXT`（需节点可编辑；安全键盘/密码框拒绝） | 同左 |
| 指针/触摸 | `dispatchGesture` 可发触摸手势，但 TV 应用多不响应触摸；`pointer.move` 不支持 | 同左 |
| 长按 | `GLOBAL_ACTION_DPAD_*` 为单次按下语义，**无 hold 语义** `[待真机]`；`key.action=down/up` 非 root 不支持 → `UNSUPPORTED_ACTION` | 不支持 |

### 3.2 PROTOCOL §6.2 键名映射（TV）

| 协议 `key.code` | Android KeyEvent | root `input keyevent <NAME>`（白名单内） | 非 root API 31+ | 非 root API 28–30 |
|---|---|---|---|---|
| `DpadUp` | `KEYCODE_DPAD_UP` | `DPAD_UP` | `GLOBAL_ACTION_DPAD_UP` | 启发式节点焦点（建议不声明） |
| `DpadDown` | `KEYCODE_DPAD_DOWN` | `DPAD_DOWN` | `GLOBAL_ACTION_DPAD_DOWN` | 同上 |
| `DpadLeft` | `KEYCODE_DPAD_LEFT` | `DPAD_LEFT` | `GLOBAL_ACTION_DPAD_LEFT` | 同上 |
| `DpadRight` | `KEYCODE_DPAD_RIGHT` | `DPAD_RIGHT` | `GLOBAL_ACTION_DPAD_RIGHT` | 同上 |
| `DpadCenter` | `KEYCODE_DPAD_CENTER` | `DPAD_CENTER` | `GLOBAL_ACTION_DPAD_CENTER` | 焦点节点 `ACTION_CLICK` |
| `Enter` | `KEYCODE_ENTER` | `ENTER` | 同 `DpadCenter`（§0.2 F6） | 同 `DpadCenter` |
| `Back` | `KEYCODE_BACK` | `BACK` | `GLOBAL_ACTION_BACK` | `GLOBAL_ACTION_BACK` |
| `Home` | `KEYCODE_HOME` | `HOME` | `GLOBAL_ACTION_HOME` | `GLOBAL_ACTION_HOME` |
| `Menu` | `KEYCODE_MENU` | `MENU` | ❌ `UNSUPPORTED_ACTION` | ❌ |
| `Escape` | `KEYCODE_ESCAPE` | `ESCAPE` | ❌ | ❌ |
| `Space` | `KEYCODE_SPACE` | `SPACE` | ❌（或节点 `ACTION_SET_TEXT` 追加空格，不可靠） | ❌ |
| `Tab` / `Backspace` / `Delete` | `KEYCODE_TAB/BACKSPACE/DEL` | `TAB` / `DEL`（`Backspace`→`DEL`） | ❌ | ❌ |
| `ArrowUp/Down/Left/Right` | `KEYCODE_DPAD_*` | 同 D-pad | 不单独声明（避免与 Dpad* 重复） | 不声明 |
| `PageUp/PageDown/Insert/End/F1–F12` | 同名 `KEYCODE_*` | `PAGE_UP`/`PAGE_DOWN`/… | ❌ | ❌ |

> 注：root 白名单只接受 PROTOCOL §6.2 映射表内的 `<NAME>` 字符串（ARCHITECTURE §5.2），实现侧用 `Map<KeyCode, String>` 常量表生成，**禁止**从控制器输入拼装 keyevent 参数；`Backspace` 对应 Android 的 `DEL`（`input keyevent DEL`），需在 core 映射表统一。

### 3.3 可覆盖应用范围（TV）

| 应用类型 | 非 root API 31+ 全局 D-pad | 非 root API 28–30 节点 | root |
|---|---|---|---|
| 系统设置 / Leanback 标准 UI | ✅ `[A]`（系统接收 D-pad 键） | ⚠️ 节点存在时可用，遍历成本高 | ✅ |
| YouTube / Netflix / Disney+ 等标准播放器 | ✅ 导航；播放器内控件为系统焦点 | ⚠️ 部分节点可见 | ✅ |
| 自绘/游戏/部分跨平台播放器（Flutter/Unity/WebView 全屏） | ✅ 若响应系统 D-pad（多数 TV 应用会） | ❌ 无节点 | ✅ |
| 输入法/搜索框 | ✅ D-pad 移动焦点；文本走 `ACTION_SET_TEXT`（受节点可编辑性限制） | ⚠️ | ✅ `input text`（仅 ASCII） |
| 锁屏 / 安全键盘 / 支付确认 / 系统权限弹窗 | ❌ 不注入（SECURITY §7.2） | ❌ | ❌（白名单不绕过） |
| DRM（Widevine L1）播放画面 | 采集黑屏（`secure_content_black=true`），控制仍可用 | 同左 | 同左 |

### 3.4 限制清单

1. 非 root 无「按键按住」语义（长按快进/连续滚动）——`key.action=down/up` 回 `UNSUPPORTED_ACTION`；连续方向键靠多次 `press` 近似（限速按协议 `input` 限速）。
2. 非 root 无法注入媒体键/音量键/电源键（协议枚举也不含）。
3. `performGlobalAction` 的返回值为 boolean（是否执行），不等于应用已响应；host 以成功返回值 + 帧变化/无错误上报，不承诺 UI 变化。
4. API 28–30 节点启发式只适用于暴露无障碍节点的应用；TV 上大量应用节点树不完整 `[B]`。
5. 文本注入：非 root 仅 `ACTION_SET_TEXT`（节点需 `isEditable` 且非密码）；root 仅 ASCII 0x20–0x7E（`input text` 空格转 `%s`）；非 ASCII → `UNSUPPORTED_ACTION`。

## 4. 采集：MediaProjection 在 TV 上

### 4.1 授权流程（TV 特性）

- `MediaProjectionManager.createScreenCaptureIntent()` 启动系统同意 Activity。**TV 上该弹窗只能用遥控器 D-pad 操作**（不能由 Agent 自动点击；非 root 也无法绕过）——首启引导必须提示「请用遥控器选择『立即开始』」`[A]`。
- 授权为**一次性会话 token**：进程被杀/重启/`MediaProjection.Callback.onStop` 后需重新弹窗。Android 14+ 每次 `createScreenCaptureIntent()` 都需用户重新同意（不能复用旧 token）`[A]`。
- Android 10+ 必须前台服务且类型为 `mediaProjection`，**先 `startForeground()` 再 `getMediaProjection()`**；Android 14+ 需 `FOREGROUND_SERVICE_MEDIA_PROJECTION` 权限并在 Manifest 声明 `android:foregroundServiceType="mediaProjection"`；Android 13+ 需 `POST_NOTIFICATIONS` 才能显示 FGS 通知 `[A]`。
- 必须注册 `MediaProjection.Callback`：`onStop()` 时上报 `nonroot_permission_missing` 并停止采集；按 ARCHITECTURE §5.5，若在会话中则 `active=none` → `mode.state` → `session.close{reason:"backend_lost"}`。
- 无「静默授权」路径；TV 上用户拒绝/未操作 → MediaProjection 未授权 → `active=none`、`fallback_reason="nonroot_permission_missing"`（`requested=auto` 且无 root 时）。注意：**Accessibility 未启用不等于未授权投屏**——只要 MediaProjection 已授权，`active` 仍为 `nonroot`，仅 `input.*` 为空/`none`（仅观看，见 §7.1 R9）。

### 4.2 采集管线与协议字段

- 管线（core 共用）：`MediaProjection → VirtualDisplay → ImageReader(RGBA_8888) → Bitmap → 缩放（长边 ≤ 流参数 long_edge）→ JPEG 编码 → 24 字节帧头 + JPEG`。
- 帧头按 PROTOCOL §7（含勘误 v1.1）：24 字节大端；偏移 20..23 为 `jpeg_bytes`（**u32 BE**，非 u16）；TV 编码走 core 的 `FrameHeader` 实现，§13 向量测试使用 golden `5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9`。
- 流预设（PROTOCOL §9）：`low` 640/8fps/q55、`balanced`（默认）960/12fps/q65、`high` 1280/15fps/q72。硬上限 `fps∈[1,20]`、`long_edge∈[320,1920]`、`quality∈[40,85]`；仅主屏/默认显示。TV 建议默认请求 `high`（大屏、通常局域网 Wi-Fi 5/6），控制器可按实测带宽经 `stream.configure` 降到 `balanced`/`low`；host 不得虚报，`stream.state` 回报实际 `actual_fps/frame_seq/dropped/adaptive`。
- `capabilities.capture`（TV）：
  - `backend`: `"media_projection"`（已授权）| `"root_screencap"`（root 且未授权投屏）| `"none"`（未授权且无 root）。
  - `max_fps`: 15（`high` 预设；root_screencap 时 3 量级）。
  - `max_long_edge`: 1280（`high` 预设；受硬上限 1920 约束）。
  - `secure_content_black`: **`true`**（TV 恒为 true：DRM/FLAG_SECURE 内容不可见）。
- `takeScreenshot`（AccessibilityService，API 30+，`canTakeScreenshot="true"`）：约 1–3 fps（系统限频，间隔 ~333 ms 量级，`[待真机]`），且 **PROTOCOL v1 的 `capture.backend` 枚举无 `accessibility_screenshot`** → 不上报、不接入会话（§0.2 F2 / R3）。

### 4.3 性能预算（目标值，非实测）

| 场景 | 采集分辨率（VirtualDisplay 源） | 编码/缩放目标 | 目标帧率 | 码率量级（JPEG q72 估算） |
|---|---|---|---|---|
| 1080p TV（1920×1080）`high` | 1920×1080 | 长边 1280 → 1280×720 | 15 fps | ~80–200 KB/帧 → 1–3 MB/s（Wi-Fi 5 可承受）`[待真机]` |
| 1080p TV `balanced` | 1920×1080 | 960×540 | 12 fps | ~50–120 KB/帧 → 0.6–1.4 MB/s |
| 720p TV（1280×720）`high` | 1280×720 | 1280×720（不放大） | 15 fps | ~80–180 KB/帧 |
| 4K TV（3840×2160）`high` | 可先由 VirtualDisplay 直接按目标比例创建（降低 Surface 开销）或全分辨率缩放 | 1280×720 | 15 fps | 同 1080p 行；4K 直接采集开销高，推荐 VirtualDisplay 目标尺寸 = 长边 1280 的等比尺寸 `[待真机]` |

> 优化建议（t11 实现）：`ImageReader` 用 `maxImages=2` + 丢旧帧；编码用 `Bitmap.compress(JPEG, quality)` 于独立线程；用 `VirtualDisplay` 的 `VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR`；避免每帧新建 Bitmap（复用/ByteBuffer 拷贝）。实测数据在 §10 回填。

### 4.4 DRM / FLAG_SECURE

- `WindowManager.LayoutParams.FLAG_SECURE` 窗口、Widevine L1 受保护视频（Netflix/Disney+/Prime Video 等）在 MediaProjection 中为黑屏/受保护层被剔除；`screencap`/`takeScreenshot` 同样拿不到；**不在本 MVP 绕过**（SECURITY 威胁模型排除）。
- 表现：帧仍可编码（黑屏或 UI 叠加层），`secure_content_black=true` 告知控制器「当前画面可能含受保护内容」；控制（D-pad）仍可用，播放进度等状态不可见。
- 部分应用在播放 DRM 内容时会阻止截图/录屏（返回黑帧或抛异常）`[B]`；采集侧需吞掉异常并保持帧循环不崩。

## 5. root 方案（与 ARCHITECTURE §5.2 / SECURITY §7.3 对齐）

### 5.1 探测与执行

- 探测：`su -c id`（超时 5 s）→ 输出含 `uid=0(root)` → `root_available=true`。`su` 不存在/拒绝/超时 → `false`，`fallback_reason` 取 `root_not_granted` 或 `root_unsupported`（按失败类型：`SecurityException`/权限拒绝 → `root_not_granted`；无 su 二进制/不支持 → `root_unsupported`）。
- 执行：`su -c <argv>` 经白名单表拼接（**禁止 `sh -c` 拼接控制器输入**）；命令 3 s 超时；连续 3 次失败或 su 失效 → 回退非 root（`fallback_reason="root_command_failed"`；回退条件仅看 MediaProjection 是否已授权——已授权即 `active=nonroot`，Accessibility 未启用则仅观看；未授权则 `active=none`）。
- 审计（SECURITY §7.3）：每次 root 命令记录 `{ts, cmd, arg_len/summary}`；`text` 仅记长度不记内容；不记录屏幕内容。

### 5.2 冻结白名单（ARCHITECTURE §5.2 / SECURITY §7.3，TV 侧不扩充）

| 能力 | 命令 | 参数校验 |
|---|---|---|
| 探测 | `id` | 无参 |
| 截图 | `screencap -p` | 无参；输出 PNG → 解码 → 缩放 → JPEG（走 `root_screencap` 采集后端） |
| 点击 | `input tap x y` | `x,y` 整数且在当前屏幕尺寸内 |
| 滑动 | `input swipe x1 y1 x2 y2 ms` | 坐标合法；`ms∈[50,3000]` |
| 滚轮 | `input roll dx dy` | `dx,dy∈[-20,20]` |
| 按键 | `input keyevent <NAME>` | `<NAME>` 仅来自 §3.2 映射表（不接受数字/任意串） |
| 文本 | `input text <arg>` | 仅 ASCII 0x20–0x7E；空格 → `%s`；`^[A-Za-z0-9_.%-]+$` 词法校验（空格转换后）；拒绝空白/引号/`;|&$` |
| 屏幕尺寸 | `wm size` | 无参；解析 `Physical size: WxH`（`Override size` 时取覆盖值） |

> **不在白名单**（v1 不实现；如需扩展必须走 ADR）：`input keyevent --longpress`、`input -d`（API 13+ 的 `-d` 注入）、`screenrecord`、`dumpsys`、`settings`、`pm`、`am`、`sh`、任意重定向。故 root 模式也**不支持 `key.action=down/up` 长按**；`pointer.move` 不支持（`input roll` 不等价绝对指针）。

### 5.3 TV 上的 root 现实性

- 零售 Android TV/Google TV 多数锁 bootloader、无 su；可 root 的常见于开发板（AOSP TV）、NVIDIA Shield（历史版本）、部分外贸盒子（Magisk/KernelSU 修补 boot）`[B]`。不得把 root 作为默认假设；`requested=auto` 时 `root_available=false` 自然走非 root。
- root 采集与投屏：优先 MediaProjection（若已授权）；未授权时 `root_screencap`（`screencap -p` 单帧，1–3 fps 目标，`[待真机]`）；`screenrecord` 不在白名单。
- 安全：root 仅当用户在 host UI 启用「允许 root 模式」；`remote_switch_allowed=false` 时拒绝控制器 `mode.set`（回 `FORBIDDEN`），本地 UI 仍可切换（ARCHITECTURE §5.5）。演示后建议恢复 `auto`/`nonroot`。

## 6. Leanback / DPAD 焦点与安装

### 6.1 Manifest 要点

- `<uses-feature android:name="android.software.leanback" android:required="true"/>`、`<uses-feature android:name="android.hardware.touchscreen" android:required="false"/>`、`<uses-feature android:name="android.hardware.type.television" android:required="false"/>`。
- `<application android:banner="@drawable/tv_banner">`（320×180 xhdpi）；Activity `Theme.Leanback`，`android:screenOrientation="landscape"`（或 `sensorLandscape`），`android:exported="true"`；`<intent-filter>`：`MAIN` + `LEANBACK_LAUNCHER`（同时保留 `LAUNCHER` 便于手机/模拟器启动）。
- 服务：`TvHostService`（前台服务，`android:exported="false"`，`foregroundServiceType="mediaProjection"`）；`TvAccessibilityService`（`android:exported="true"` + `android:permission="android.permission.BIND_ACCESSIBILITY_SERVICE"`，`<intent-filter><action android:name="android.accessibilityservice.AccessibilityService"/></intent-filter>`，`res/xml/accessibility_service_config.xml`：`canRetrieveWindowContent="true"`、`canPerformGestures="true"`、`canTakeScreenshot="true"`、`accessibilityEventTypes` 至少 `typeWindowStateChanged|typeWindowContentChanged|typeViewFocused`、`accessibilityFeedbackType="feedbackGeneric"`、`notificationTimeout="100"`）。
- 权限：`INTERNET`、`ACCESS_NETWORK_STATE`、`FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_MEDIA_PROJECTION`（API 34+）、`POST_NOTIFICATIONS`（API 33+，可选）。
- 网络安全：`networkSecurityConfig` 仅允许局域网/中继域名（MVP 明文 ws 仅限局域网调试，生产 TLS，SECURITY §3）。

### 6.2 DPAD 焦点与 UI

- 所有可交互控件 `focusable=true`，显式 `nextFocusUp/Down/Left/Right` 链；禁止依赖默认焦点顺序导致「焦点丢失」。
- 焦点高亮：`android:background` 选择器（`state_focused`）+ 缩放/描边，对比度满足 WCAG（≥3:1）。
- TV 安全边距：overscan 48dp 水平 / 27dp 垂直；标题字号 ≥ 28sp，配对码/状态码 ≥ 72sp。
- 首启三步引导：① 启用无障碍服务（跳 `Settings.ACTION_ACCESSIBILITY_SETTINGS`）；② 投屏授权（`createScreenCaptureIntent`，提示用遥控器点同意）；③ 显示配对码（controller 用 claim 流程绑定，SECURITY §5）。
- 状态栏/主页：主界面显示 `active` 后端（root/nonroot/none）、`fallback_reason` 中文说明、当前 `capture.backend`、连接状态；提供「切换模式」本地按钮（auto/root/nonroot）与「重新授权投屏」。
- 休眠/屏保：采集暂停、保持前台服务与无障碍；控制器侧显示「设备休眠」，按键不保证唤醒。

### 6.3 安装与构建

- 构建（未验证）：`:agents:android:tv` Gradle 模块（`com.android.application`），`compileSdk=34`、`minSdk=28`、`targetSdk=34`，Kotlin；依赖 `:agents:android:core`（协议帧/BackendManager/Accessibility 基类/MediaProjection 基类）。需 JDK 17 + Android SDK 34 + 构建机网络（本机均无，**未编译**）。
- 侧载：TV 开启开发者选项 + 网络调试（部分机型需 `adb tcpip 5555`）；`adb connect <TV_IP>:5555`；`adb install -r agents/android/tv/build/outputs/apk/debug/tv-debug.apk`；`adb shell am start -n <pkg>/.TvMainActivity`；`adb shell settings put secure enabled_accessibility_services <pkg>/.TvAccessibilityService` 仅作开发验证（正式由用户 UI 启用，且需 `accessibility_enabled=1`）。
- Play Store / Google TV 上架不在 MVP；签名用 debug keystore，README 注明生产需正式签名与隐私政策。

## 7. 与 BackendManager / 能力上报对齐（TV 实现口径）

### 7.1 状态机（ARCHITECTURE §5.5 / PROTOCOL §11.3）

| `requested` | 条件（按序判断） | `active` | `fallback_reason` |
|---|---|---|---|
| `root` | `su -c id` 成功且用户允许 root | `root` | `null` |
| `root` | root 不可用；MediaProjection 已授权（非 root 就绪） | `nonroot` | `root_not_granted` 或 `root_unsupported` |
| `root` | root 不可用且 MediaProjection 未授权 | `none` | `root_not_granted`/`root_unsupported`（root 原因；或 `nonroot_permission_missing`，按 core 实现统一） |
| `nonroot` | MediaProjection 已授权（**不要求 Accessibility**；Accessibility 未启用时仅观看，见下） | `nonroot` | `null` |
| `nonroot` | MediaProjection 未授权 | `none` | `nonroot_permission_missing` |
| `auto` | root 可用且允许 | `root` | `null` |
| `auto` | root 不可用/失败；MediaProjection 已授权（非 root 就绪） | `nonroot` | `root_not_granted`/`root_unsupported`/`root_command_failed`（若因 root 失败触发） |
| `auto` | root 不可用且 MediaProjection 未授权 | `none` | `nonroot_permission_missing`（或 root 原因） |

- **仅观看（R9，Lead 裁定）**：`active=nonroot` 且 Accessibility 未启用（或被系统关闭）时，`capabilities.input = {"pointer": [], "keys": [], "key_injection": "none", "text": "none"}`——可采集/观看但不可控制；**不改变 `active`、不设 `fallback_reason`**。用户启用无障碍后重新生成 capabilities 并发送 `mode.state`（`input.*` 恢复为 §7.2 对应示例）；关闭无障碍同理降为仅观看并 `mode.state`。TV UI 显示「仅观看：未启用无障碍」与开启引导。
- 运行期：root 连续 3 次命令失败/su 失效 → 回退 `nonroot`（MediaProjection 已授权时；Accessibility 未启用则仅观看）+ `root_command_failed`，若 MediaProjection 未授权则 `none`；非 root `MediaProjection.Callback.onStop`（投屏被撤销）→ `active=none` + `nonroot_permission_missing` → 发 `mode.state` → 若在会话中 `session.close{reason:"backend_lost"}`。
- `remote_switch_allowed=false`：controller `mode.set` → `error{code:"FORBIDDEN"}`；本地 UI 切换始终允许；默认 `true`。
- `mode.set` 限速 1 条/2 秒（PROTOCOL §11.3）；无论成功/回退均回 `mode.state`；`since` 为单调毫秒时间戳。

### 7.2 TV 能力对象示例（协议字段，非新增）

非 root、API 31+、MediaProjection 已授权、无障碍已启用：

```json
{
  "backend": {
    "requested": "auto",
    "active": "nonroot",
    "root_available": false,
    "fallback_reason": null,
    "remote_switch_allowed": true
  },
  "capture": {
    "backend": "media_projection",
    "max_fps": 15,
    "max_long_edge": 1280,
    "secure_content_black": true
  },
  "input": {
    "pointer": [],
    "keys": ["DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Enter", "Back", "Home"],
    "key_injection": "accessibility_nodes",
    "text": "accessibility"
  }
}
```

非 root、API 28–30、MediaProjection 已授权（R1 已采纳：不虚报方向键）：

```json
{
  "backend": {"requested": "nonroot", "active": "nonroot", "root_available": false, "fallback_reason": null, "remote_switch_allowed": true},
  "capture": {"backend": "media_projection", "max_fps": 15, "max_long_edge": 1280, "secure_content_black": true},
  "input": {"pointer": [], "keys": ["DpadCenter", "Enter", "Back", "Home"], "key_injection": "accessibility_nodes", "text": "accessibility"}
}
```

非 root、MediaProjection 已授权、**Accessibility 未启用（仅观看，R9）**：

```json
{
  "backend": {"requested": "nonroot", "active": "nonroot", "root_available": false, "fallback_reason": null, "remote_switch_allowed": true},
  "capture": {"backend": "media_projection", "max_fps": 15, "max_long_edge": 1280, "secure_content_black": true},
  "input": {"pointer": [], "keys": [], "key_injection": "none", "text": "none"}
}
```

root、未授权投屏（`root_screencap`）：

```json
{
  "backend": {"requested": "root", "active": "root", "root_available": true, "fallback_reason": null, "remote_switch_allowed": true},
  "capture": {"backend": "root_screencap", "max_fps": 3, "max_long_edge": 1280, "secure_content_black": true},
  "input": {"pointer": ["click", "scroll"], "keys": ["DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Enter", "Escape", "Back", "Home", "Menu", "Space", "Tab", "Backspace", "Delete", "PageUp", "PageDown"], "key_injection": "root_input", "text": "root_input"}
}
```

> 说明：`pointer.move` 在两种 TV 后端都不支持（root 的 `input roll` 不等价绝对指针；非 root 无绝对指针 API）；root 的 `pointer` 只声明确定可执行的 `click`（`input tap`）与 `scroll`（`input roll`）；`drag` 是否用 `input swipe` 近似、`down/up` 是否支持，由 t11 实现与协议 §6 裁定，未确定前不声明。`keys` 必须与实际可执行的映射一致，未声明键收到后回 `UNSUPPORTED_ACTION`。

## 8. 明确推荐与降级边界

### 8.1 推荐

1. **实现顺序**：非 root（MediaProjection + Accessibility）→ root（`su` 白名单）→ 不做 TV Remote v2 / network_adb。
2. **非 root 按键策略**：运行时检测 `Build.VERSION.SDK_INT >= 31` 且 `GLOBAL_ACTION_DPAD_*` 常量可用（编译 SDK 34 下恒可用；用 `performGlobalAction` 返回 boolean 判定）→ 启用全局 D-pad；否则仅 Back/Home/节点点击，并在 `capabilities.input.keys` 如实反映。
3. **采集策略**：始终先请求 MediaProjection；`secure_content_black=true`；`stream.configure` 仅接受协议硬上限内参数，TV 默认 `high` 并可自适应降级。
4. **能力诚实**：`capabilities` 由 `BackendManager` 统一生成，禁止静态写死；任何降级必须体现为 `active`/`fallback_reason`/`keys` 变化并发 `mode.state`。
5. **验证门槛（t11 验收）**：Android TV AVD（API 31+ 与 API 28/30 各一）跑通 §10 的 P0 清单；无真机时以 AVD 结果 + 真机待验项写入 TEST_REPORT。

### 8.2 降级边界表（按 §5.4 变更条件）

| 情形 | 行为 |
|---|---|
| 无 root + API 31+ + 已授权 + 无障碍已启用 | 全量：`media_projection` + 全局 D-pad/Back/Home + 节点文本；`secure_content_black` 提示 DRM 黑屏 |
| 无 root + API 28–30 + 已授权 + 无障碍已启用 | 受限：`media_projection` + Back/Home/节点点击 + 节点文本；**方向键不声明**；UI 显示「方向导航受限」 |
| 无 root + 已授权投屏 + **无障碍未启用** | `active=nonroot`、`fallback_reason=null`；`capture.backend=media_projection`；`input.*` 为空/`none`（仅观看）；**不置 `none`、不设 `nonroot_permission_missing`**；会话可建立观看，UI 提示启用无障碍；启用后更新 capabilities + `mode.state` |
| 无 root + **未授权投屏** | `active=none`、`fallback_reason="nonroot_permission_missing"`；`capture.backend="none"`；会话 `session.reject{reason:"unsupported"}`；UI 引导授权投屏 |
| 无 root + 会话中投屏被撤销 | `active=none` → `mode.state` → `session.close{reason:"backend_lost"}`；UI 提示重新授权 |
| root 可用且允许 | 全量协议键 + tap/swipe/roll/text(ASCII)；采集优先 `media_projection`，否则 `root_screencap` |
| root 运行期失败 | 连续 3 次/ su 失效 → `nonroot` + `root_command_failed`；仍不可用 → `none` |
| root 不可用（`auto`） | 自动走非 root，`fallback_reason` 记 `root_not_granted`/`root_unsupported` |
| DRM/FLAG_SECURE 内容 | 画面黑屏/缺失，控制可用；`secure_content_black=true`；不绕过 |
| TV 待机/屏保 | 采集停、会话保持或按 core 策略关闭；UI 显示「设备休眠」；不保证唤醒 |
| API 31+ 全局 D-pad 在某个 OEM 固件失效 `[待真机]` | 按键回 `UNSUPPORTED_ACTION`（`performGlobalAction` 返回 false）；`mode.state` 不变，UI 提示降级；不静默回退到节点启发式（可配置开关） |

> **变更条件复核**（ARCHITECTURE §5.4）：t5 认为不需要触发「非 root 降级为只读观看 + Back/Home/点击」的最终降级——因为 API 31+ 全局 D-pad 已在框架层提供方向键注入（F1）；若 t11 在 Android TV AVD API 31+ 上实测 `GLOBAL_ACTION_DPAD_*` 不生效或闭环失败，则按 §5.4 变更条件执行降级并记录 TEST_REPORT。

## 9. 风险

| 风险 | 影响 | 缓解 |
|---|---|---|
| 无真机，所有 TV 行为未实测 `[待真机]` | 全局 D-pad/MediaProjection 弹窗/DRM 表现可能与预期不符 | t11 先跑 Android TV AVD（API 31+ / 30）；§10 清单逐项回填；能力动态探测而非静态假设 |
| API 31+ 常量/行为在编译 SDK 或 OEM 上差异 | 编译失败或运行无效 | 编译 SDK 34 引用 `AccessibilityService.GLOBAL_ACTION_DPAD_*` 符号；`performGlobalAction` 返回值判定；保留节点启发式代码路径 |
| TV 上 MediaProjection 同意弹窗难以自动化/误触 | 首启授权失败 | 大字号引导 + 状态检测（`active`/`capture.backend`）+ 「重新授权」按钮 |
| 投屏授权一次性/被系统撤销 | 会话中断 | `MediaProjection.Callback.onStop` 处理，按 §5.5 `backend_lost` 收尾并提示 |
| DRM 黑屏被误判为故障 | 用户困惑 | `secure_content_black=true` + 控制器提示；文档明示不绕过 |
| 非 root API 28–30 覆盖不足 | 旧 TV 体验差 | 如实声明 keys；文档/UI 提示受限；root 作为可选完整路径 |
| Accessibility 未启用/被系统关闭被误判为 `active=none` | 违反 R9，导致已授权投屏却无法观看 | 严格按 §7.1：`active` 只看 MediaProjection；无障碍缺失仅使 `input.*` 为空/`none`（仅观看）+ `mode.state` 更新 + UI 引导 |
| root 白名单与审计被绕过 | 安全风险（SECURITY §7.3、S-18） | core 统一白名单常量表 + 词法校验 + 3 s 超时 + 连续失败回退 + 审计日志；静态审查 |
| `network_adb` 被临时加入 | 安全面扩大（等价 shell） | 本 spike 明确不交付；如需，走 ADR + 安全评审 |
| 构建环境缺失（无 JDK/SDK） | 未编译 | 在交付说明与 TEST_REPORT 标注「未编译、未真机」；有 SDK 后补 `:agents:android:tv:assembleDebug` 与 AVD 验证 |

## 10. 真机验证清单与结果回填表

> 当前状态：**全部未执行（无真机/无 SDK）**。t11/QA 完成后在此表回填「实测值/结论/日期/设备型号+固件」。

| 编号 | 验证项 | 方法 | 预期（设计值） | 结果 |
|---|---|---|---|---|
| P0-1 | TV 上安装与启动 | `adb connect` + `adb install -r` + `am start` | 启动进 Leanback 主界面，banner 正常 | 待真机 |
| P0-2 | 无障碍服务启用与节点可见性 | 系统设置启用；`getWindows()` 打印节点树 | 系统设置/YouTube 可见节点 | 待真机 |
| P0-3 | API 31+ `GLOBAL_ACTION_DPAD_*` 闭环 | AVD/真机执行「打开设置→移动焦点→点击应用→返回」 | 方向/确认/返回全部生效 | 待真机 |
| P0-4 | API 28–30 非 root 降级 | 同上 AVD API 30 | 仅 Back/Home/节点点击生效，方向键 `UNSUPPORTED_ACTION` | 待真机 |
| P0-5 | MediaProjection 授权弹窗与首帧 | TV 遥控器点同意；`stream.state` | 授权成功、`backend=media_projection`、首帧 < 2 s | 待真机 |
| P0-6 | 采集帧率/带宽/丢帧 | `high`/`balanced`/`low` 各 60 s，记录 `actual_fps/dropped` 与码率 | 1080p `high` ≥ 12 fps 实测、CPU/内存可接受 | 待真机 |
| P0-7 | DRM/FLAG_SECURE | 播放 Netflix/受保护视频并采集 | 黑屏/无画面；`secure_content_black=true`；控制仍可用 | 待真机 |
| P0-8 | 投屏撤销/重启 | 系统停止投屏/杀进程 | `active=none`、`session.close backend_lost`、可重新授权 | 待真机 |
| P0-9 | root 探测与键注入 | `su -c id`；`input keyevent DPAD_UP`；延迟 | `root_available=true`；单键延迟 < 200 ms（预算） | 待真机 |
| P0-10 | root 失败回退 | 模拟 su 拒绝/连续失败 | 回退 `nonroot` + `root_command_failed`；`mode.state` 正确 | 待真机 |
| P0-11 | 模式切换与 `remote_switch_allowed` | controller `mode.set` / 本地 UI；`false` 策略 | 正常切换；`false` 时回 `FORBIDDEN`；限速 1/2 s | 待真机 |
| P0-13 | 仅观看（R9）：已授权投屏、关闭无障碍 | 关闭无障碍后查 `capabilities` 与 `mode.state`；再启用 | `active=nonroot`、`fallback_reason=null`、`capture=media_projection`、`input.*` 为空/`none`；启用后恢复 keys 并 `mode.state` | 待真机 |
| P0-14 | 未授权投屏（无 root） | 拒绝/取消 MediaProjection 弹窗 | `active=none`、`fallback_reason="nonroot_permission_missing"`、`capture.backend="none"`；`session.reject{reason:"unsupported"}` | 待真机 |
| P0-12 | 待机/屏保/唤醒 | 静置至待机，发 `DpadCenter`/`Home` | 采集停、UI 显示休眠；按键行为记录 | 待真机 |
| P1-1 | `takeScreenshot` 限频实测 | 内部实验（不上报） | 1–3 fps 量级；仅记录，不接入会话 | 待真机 |
| P1-2 | `ACTION_SET_TEXT` 文本输入 | 搜索框输入 ASCII/中文 | ASCII 成功；安全键盘/密码框拒绝 | 待真机 |
| P1-3 | 节点遍历性能 | 100 节点树遍历耗时 | < 100 ms/次 | 待真机 |
| P1-4 | 多厂商固件差异 | 至少 2 个品牌 TV/盒子 | 记录 D-pad/投屏/DRM 差异 | 待真机 |

## 11. 参考

- Android 开发者文档：`AccessibilityService`（`performGlobalAction`、`GLOBAL_ACTION_*`）、`MediaProjection` / `MediaProjectionManager`、`VirtualDisplay`、`ImageReader`、`AccessibilityNodeInfo`（`ACTION_CLICK`/`ACTION_FOCUS`/`ACTION_ACCESSIBILITY_FOCUS`/`ACTION_SET_TEXT`）、`MediaProjection.Callback`、前台服务类型 `mediaProjection`、Android TV Leanback 清单要求。`[A]`
- 开源工程经验：scrcpy（ADB 采集/注入、`screenrecord` 流）、Android TV Remote v2 逆向实现（mDNS/6467/6466、protobuf `RemoteMessage`、`remote_key_inject`）、ADB 协议与 `input` 命令行为。`[B]`
- 团队冻结文档：`docs/PROTOCOL.md`（§5.5、§6.2、§7 含勘误 v1.1、§9、§11.3、§13）、`docs/ARCHITECTURE.md`（§5.1–§5.5）、`docs/SECURITY.md`（§7.2、§7.3、§10 S-18）、`docs/spikes/android.md`。
