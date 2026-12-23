# Android TV Agent (`agents/android/tv`)

Android TV / Google TV 主机端（host）应用：把电视画面采集并推给中继，同时把控制端的
D-pad / 按键 / 文本注入到当前前台应用。基于共享核心 `:core`（`agents/android/core`），
支持 **root / 非 root** 双后端与自动回退，可在 TV 本机随时切换模式。

> 方案验证与边界结论见 [docs/spikes/tv.md](../../../docs/spikes/tv.md)；协议与架构冻结见
> `docs/PROTOCOL.md`（v1，含 v1.1 勘误）与 `docs/ARCHITECTURE.md` §5.4。

---

## 1. 模块结构

```
agents/android/tv/
├── build.gradle.kts                     # com.android.application，namespace com.remotedesktop.tv
└── src/
    ├── main/
    │   ├── AndroidManifest.xml          # leanback 必需、touchscreen=false、TV 输入服务、前台服务
    │   ├── res/
    │   │   ├── drawable/                # panel_background / button_background / ic_launcher
    │   │   ├── drawable-xhdpi/tv_banner.png   # 640×360 Leanback banner
    │   │   ├── color/button_text.xml    # 按钮文字状态色（聚焦/禁用/默认）
    │   │   ├── values/                  # strings / colors / themes（Theme.RdTv，平台 Material 深色主题）
    │   │   └── xml/                     # tv_accessibility_service.xml、network_security_config.xml
    │   └── kotlin/com/remotedesktop/tv/
    │       ├── TvMainActivity.kt        # Leanback 主屏（全程序化 UI，DPAD 焦点链）
    │       ├── TvHostService.kt         # 前台服务，托管 TvHostRuntime 生命周期
    │       ├── accessibility/
    │       │   ├── TvInputCaps.kt       # TV 非 root 能力表（纯 Kotlin，可单测）
    │       │   └── TvAccessibilityService.kt  # 非 root 按键/文本注入（GLOBAL_ACTION_DPAD_* / 节点点击）
    │       ├── ui/TvUiModel.kt          # TvUiState / HostPhase / GuideStep + 文案与状态推导（纯 Kotlin）
    │       └── runtime/TvHostRuntime.kt # 组装 core：BackendManager + HostAgent + PairingManager
    └── test/kotlin/com/remotedesktop/tv/
        ├── TvBackendManagerTest.kt      # core 状态机 × TV 能力表 × root/nonroot 回退/切换
        ├── ui/TvUiModelTest.kt          # 引导步骤、仅观看判定、地址归一化、文案
        └── accessibility/TvInputCapsTest.kt
```

---

## 2. 运行时数据流

```
TvMainActivity (Leanback UI, DPAD)
   │ 按钮：开始托管 / 模式切换 / 投屏授权 / 无障碍设置 / 生成配对码 / 撤销全部配对 / 修改中继地址
   ▼
TvHostService (startForeground mediaProjection；Android 14+ 未授权前退化为普通 Service)
   │ start(applicationContext, relayUrl, "Android TV · <MODEL>", versionName)
   ▼
TvHostRuntime (单例)
   ├─ EncryptedTokenStore ── 首次 register(platform=android_tv) → device_id/device_token 持久化
   ├─ RelayRestClient(token) ── wsUrl() / 配对 REST（PairingManager）
   ├─ HostAgent ── 中继 WebSocket（role=host）：session.accept / mode.set / input.* / stream.* / 帧发送
   │     observer.onHostAction ──▶ 单线程 rd-tv-actions 执行
   └─ BackendManager(platform=ANDROID_TV, requested=AUTO, remoteSwitchAllowed=true)
         ├─ RootBackend(ProcessSuExecutor, AndroidFrameEncoder)      # kind=root
         │     su -c 白名单：id / screencap -p / input tap|swipe|roll / input keyevent <NAME> / input text <arg> / wm size
         └─ NonRootBackend(ANDROID_TV, SDK_INT, MediaProjectionCapture, TvAccessibilityService.bridge)
               ├─ 采集：core MediaProjectionCapture（经 core ProjectionService 前台服务持有 MediaProjection）
               └─ 输入：TvAccessibilityService（GLOBAL_ACTION_DPAD_* / BACK / HOME；文本 ACTION_SET_TEXT）
```

- **模式与回退**（core `BackendStateMachine`，ARCHITECTURE §5.5）：
  - `AUTO`（默认）：先探测 root（`su -c id`，5 s 超时）→ 可用则 `root`；不可用则回退 `nonroot`，
    `fallback_reason` 为 `root_not_granted` / `root_unsupported` / `root_command_failed`。
  - `ROOT`：同上，但控制端可远程 `mode.set` 切回；本地始终可切。
  - `NONROOT`：就绪条件 = MediaProjection 已授权（R9 裁定）；未授权时 `active=none` +
    `fallback_reason=nonroot_permission_missing` 并请求授权；无障碍只影响输入能力。
  - root 运行期连续失败 3 次或 `su` 丢失 → 自动回退 `nonroot`（`root_command_failed`）。
  - 采集过程中 MediaProjection 被系统收回 → `active=none`、`mode.state`、`session.close{reason:"backend_lost"}`。
- **HostAction 落点**（`TvHostRuntime.handleHostAction`）：
  - `PROBE_ROOT` → 在 `rd-tv-io` 线程执行 `RootBackend.probe()` → 回投 `RootProbeResult`
  - `START_ROOT_CAPTURE` → `HostAgent.startActiveCapture()`
  - `REQUEST_CAPTURE_CONSENT` → 广播 `ACTION_REQUEST_CONSENT` → Activity 打开系统录屏授权框
  - `START_MEDIA_PROJECTION` → 若 `ProjectionService.session()==null` 先请求授权，否则 `startActiveCapture()`
  - `PROMPT_ENABLE_ACCESSIBILITY` → 广播 `ACTION_SHOW_A11Y_HINT` → Activity 在界面提示（不强制跳设置）
  - `STOP_ROOT_CAPTURE` / `RELEASE_MEDIA_PROJECTION` 由 core `HostAgent.applyOutcomeLocked` 已执行；
    `EMIT_MODE_STATE` / `SESSION_CLOSE` 为协议侧效果
- **权限轮询**：`rd-tv-actions` 每秒 `tick()` 一次，检测无障碍/投屏授权变化 → 发
  `PermissionChanged(projectionAuthorized, a11yEnabled)`；同时刷新配对码倒计时。
- **线程模型**：`rd-tv-actions`（单线程，所有 HostAgent/BackendManager 调用与状态投影）、
  `rd-tv-io`（注册/配对/root 探测/投屏启动等阻塞操作）、`rd-tv-capture`（HostAgent 帧采集）、
  `rd-tv-client`（OkHttp 回调）；UI 更新经 main Handler 投递。

---

## 3. TV 能力表与「仅观看」边界

`TvInputCaps`（非 root；纯 Kotlin，与 core `NonRootCapabilities.keys(ANDROID_TV, api)` 逐项一致）：

| API | 声明的 `input.keys` | `input.pointer` | `key_injection` | `text` |
|---|---|---|---|---|
| ≥ 31 且无障碍已启用 | `DpadUp, DpadDown, DpadLeft, DpadRight, DpadCenter, Enter, Back, Home`（8 个） | `[]` | `accessibility_nodes` | `accessibility` |
| 28–30 且无障碍已启用 | `DpadCenter, Enter, Back, Home`（4 个，**不声明 Dpad 方向**） | `[]` | `accessibility_nodes` | `accessibility` |
| 无障碍未启用 | `[]` | `[]` | `none` | `none` |

- **TV 非 root 永不声明 pointer**（电视无触摸屏）；`Menu` / `Escape` 不在 TV 键表。
- 实现：API 31+ `Back`/`Home`/`Dpad*`/`Enter` 走 `performGlobalAction(1/2/12..16)`；API 28–30 的
  `Enter`/`DpadCenter` 走「焦点节点或可点击祖先 ACTION_CLICK」启发式；文本走 `ACTION_SET_TEXT`
  （焦点可编辑节点，否则有界 BFS ≤ 400 节点）。全局动作返回 false 时抛 `ACTION_FAILED`，
  **不静默回退**到节点启发式。
- **仅观看（watch-only）**：`active == nonroot` 且 `input.keys` 为空。此时画面照常推流，但
  `input.*` 被 core `BackendManager.dispatch` 的能力闸门以 `UNSUPPORTED_ACTION` 拒绝，不会下发到
  TV；界面「输入」行与引导文案会明确提示「仅观看，不能发送按键」。
- **root 模式**：直接使用 core `RootCapabilities`（`root_screencap`，max_fps 15 / max_long_edge 1280 /
  32 键 / pointer `click,scroll,drag`，`key_injection=root_input`，`text=root_input`）。TV 端未对
  root 能力做额外收窄；见 §7 与 spike §7.2 的差异说明。

---

## 4. 屏幕与遥控器操作（Leanback / DPAD）

单屏布局（横屏，`Theme.RdTv` = 平台 `@android:style/Theme.Material.NoActionBar`，深色、无 ActionBar、`FLAG_KEEP_SCREEN_ON`）：

- **顶部**：应用名 + 当前中继地址。
- **左上「配对」卡**：6 位配对码（84sp 等宽、3+3 分组，如 `482 913`）、倒计时（`m:ss`，默认 5 分钟）、
  「生成配对码」按钮。
- **左下「设置向导」卡**：按状态给出一条下一步指引：
  `① 开始托管 → ② 投屏授权 → ③ 开启无障碍 → ④ 生成配对码 → ⑤ 控制端输入配对码 → ✓ 已连接`；
  仅观看时追加「当前：仅观看，不能发送按键」。root 生效时跳过 ②③。
- **右侧「主机状态」面板**：模式（请求/生效）、回退原因、root 可用（是/否/未探测）、采集后端与上限、
  输入摘要、按键列表、会话（已连接/未连接）、连接状态行；错误/提示以醒目颜色显示在面板底部。
- **底部按钮（两行三列，DPAD 3×2 焦点网）**：
  1. `开始托管 / 停止托管 / 取消连接`、`模式：自动（优先 root）`（每次点击循环 auto → root → 非 root）、
     `投屏授权 / 投屏已授权 · 重新授权`
  2. `无障碍设置`（跳系统无障碍设置，失败回退系统设置）、`撤销全部配对`（确认框）、`修改中继地址`（对话框）

首次焦点落在「开始托管」；`生成配对码` ↓ 进入按钮区；按钮区左右循环、上下按列对应。
所有按钮均有 `state_focused` 高亮背景与文字反色。

---

## 5. 权限与首次设置

| 权限/能力 | 声明 | 用途与说明 |
|---|---|---|
| `INTERNET`, `ACCESS_NETWORK_STATE` | 普通 | 连接中继 |
| `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_MEDIA_PROJECTION` | 普通 | `TvHostService` / core `ProjectionService` 前台保活 |
| `POST_NOTIFICATIONS` | 运行时（API 33+） | 前台服务通知；未授予不影响托管（通知不显示） |
| 无障碍服务 `TvAccessibilityService` | 用户在系统设置手动开启 | 非 root 按键/文本注入；不开启则仅观看 |
| MediaProjection 录屏授权 | 系统弹窗，每次托管/重新授权时确认（Android 14+ 强制） | 非 root 采集；`FLAG_SECURE` 内容为黑屏（`secure_content_black=true`） |

`TvAccessibilityService` 在清单中 `exported="true"` + `BIND_ACCESSIBILITY_SERVICE`（系统绑定需要），
`res/xml/tv_accessibility_service.xml` 声明 `typeWindowStateChanged|typeWindowContentChanged|typeViewFocused`、
`canRetrieveWindowContent=true`、`canPerformGestures=true`（后者仅为兼容性，TV 服务不执行手势）。
清单用 `tools:node="remove"` 移除了 core 清单合并进来的手机端 `RdAccessibilityService`，避免 TV 上出现
两个无障碍服务条目。

> 不同厂商 TV 的无障碍设置路径不同（如「设置 → 无障碍 → Remote Desktop TV input」）；应用不自动
> 开启无障碍（系统限制），只做提示与跳转。

---

## 6. root 模式

- 依赖设备已 root 且 `su` 可用（`su -c id` 返回 `uid=0`）；TV 端使用 core `RootBackend`，执行前经
  `RootWhitelist` 校验（仅白名单命令：`id`、`screencap -p`、`input tap|swipe|roll`、
  `input keyevent <NAME>`、`input text <arg>`、`wm size`；单命令 3 s 超时；禁止任意命令）。
- root 采集为 `screencap -p` 循环 + `AndroidFrameEncoder` 转 JPEG；输入为 `input keyevent` /
  `input text` / `input tap|swipe|roll`。
- 控制端可发 `mode.set` 远程切换（受 `remote_switch_allowed` 策略约束，本应用默认 `true`）；
  TV 本机「模式」按钮始终可切（`remote=false`），不受该策略限制。
- 未 root 设备：`su` 不存在 → `root_unsupported`，自动回退非 root，界面「回退原因」显示原因。

---

## 7. 构建、安装与配置

要求：JDK 17、Android SDK Platform 35 + Build-Tools 35.0.0、Gradle 8.14.x（本机无 wrapper，使用
`D:\AItool\gradle-8.14.6`；AGP 8.13.2 / Kotlin 2.0.20 与 `:core` 一致）。

```powershell
$env:JAVA_HOME = 'D:\AItool\jdk17'
$env:ANDROID_HOME = 'D:\AItool\android-sdk'
cd agents\android
# 注意 -Dorg.gradle.jvmargs 覆盖（见下方「中文路径下的单测 ClassNotFoundException」）
gradle '-Dorg.gradle.jvmargs=-Xmx2g -Dfile.encoding=GBK' :tv:assembleDebug :tv:testDebugUnitTest --console=plain
# 产出：agents/android/tv/build/outputs/apk/debug/tv-debug.apk
```

> **中文路径下的单测 ClassNotFoundException（环境问题，已定位）**
> 本仓库路径含中文（`D:\Documents\远程桌面\…`）。`agents/android/gradle.properties` 把 Gradle 守护进程设为
> `-Dfile.encoding=UTF-8`，而 Gradle 把测试 worker 的 classpath 写入 `@gradle-worker-classpath*.txt` 时用守护
> 进程字符集（UTF-8），JDK 17 的 `java` 启动器却按系统 ANSI 代码页（中文 Windows = GBK）读取该 argfile —— 中文
> 路径被打乱，测试类全部 `ClassNotFoundException: …Test`（`initializationError`，0 个用例真正执行）。
> `:core:testDebugUnitTest` 同样受影响（3 个测试类全部 initializationError）。
> **规避**：命令行加 `-Dorg.gradle.jvmargs="-Xmx2g -Dfile.encoding=GBK"`（或把 `gradle.properties` 的
> `-Dfile.encoding=UTF-8` 改为 GBK）。已实测：GBK 守护进程下 Kotlin 源文件仍按 UTF-8 解码（`TvUiModel.class`
> 中「优先 / 自动 / 未激活」等常量字节为正确 UTF-8），`:core` 78 个用例 + `:tv` 29 个用例全部通过。

- **中继地址**（优先级从高到低）：
  1. 启动 Intent extra：`adb shell am start -n com.remotedesktop.tv/.TvMainActivity --es relay_url http://192.168.1.20:27183`
  2. 应用内「修改中继地址」保存的 `SharedPreferences`（`tv_prefs/relay_url`，持久化）
  3. 构建时 `-PrdRelayUrl=http://192.168.1.20:27183`（写入 `BuildConfig.RD_RELAY_URL`）
  4. 默认 `http://10.0.2.2:27183`（模拟器指向宿主机；真机需修改）
  输入归一化：自动补 `http://`、`ws://`→`http://`、`wss://`→`https://`、去路径与末尾 `/`、校验端口 1..65535。
  明文 HTTP 由 `res/xml/network_security_config.xml` 的 `cleartextTrafficPermitted="true"` 允许（MVP 局域网场景）。
- **安装**：
  ```powershell
  & 'D:\AItool\android-sdk\platform-tools\adb.exe' install -r agents\android\tv\build\outputs\apk\debug\tv-debug.apk
  & 'D:\AItool\android-sdk\platform-tools\adb.exe' shell am start -n com.remotedesktop.tv/.TvMainActivity
  ```
- **设备凭据**：首次托管时 `POST /api/devices/register`（platform=`android_tv`），`device_id`/`device_token`
  经 `EncryptedTokenStore` 持久化；之后复用。若中继返回 `AUTH_FAILED`（如中继数据库重置），界面提示
  「清除本应用数据后重新打开可重新注册设备」（`adb shell pm clear com.remotedesktop.tv`）。

---

## 8. 测试

```powershell
cd agents\android
gradle '-Dorg.gradle.jvmargs=-Xmx2g -Dfile.encoding=GBK' :tv:testDebugUnitTest --console=plain
# 报告：agents/android/tv/build/reports/tests/testDebugUnitTest/index.html
# 最近一次实测：TvInputCapsTest 5 / TvBackendManagerTest 14 / TvUiModelTest 10 / TvControlUiTest 17（控制端 D-pad 映射），共 46 个用例，0 失败 0 跳过
```

- `TvInputCapsTest`：API 31+/28–30 键表、无 pointer、无障碍关闭 = `InputCapabilities.NONE`、
  与 core `NonRootCapabilities.keys(ANDROID_TV, api)` 逐 API 一致、不声明 `Menu`/`Escape`。
- `TvUiModelTest`：引导步骤顺序（含 root 跳过权限步骤）、仅观看判定、输入摘要、回退原因文案全覆盖、
  中继地址归一化（合法/非法）、倒计时格式、模式循环。
- `TvBackendManagerTest`：用 core `BackendManager` + 假后端（能力 getter 动态读取，镜像真实后端）覆盖：
  - AUTO 有 root → `root`，能力 = `root_screencap` / `root_input` / `RootCapabilities.KEYS`；
  - AUTO 无 root → `nonroot`，能力 = `media_projection` + TV 8 键、无 pointer；
  - 无投屏/无无障碍 → `REQUEST_CAPTURE_CONSENT` + `PROMPT_ENABLE_ACCESSIBILITY`；授权后非 root 激活但仅观看；
  - 非 root 无无障碍 = 仅观看，`PermissionChanged(a11yEnabled=true)` 后 8 键出现；
  - 非 root 无投屏 → `none` + `nonroot_permission_missing`；`ProjectionGranted` 后激活；
  - API 30 → 仅 4 键；root 连续失败 3 次 / `RootLost` → 回退非 root + `root_command_failed`；
  - 推流中 `ProjectionStopped` → `none` + `SESSION_CLOSE` + `backend_lost`；
  - 本地 `mode.set` 循环切换；`remote_switch_allowed=false` 时远程 `FORBIDDEN` 而本地仍可切；
  - 非法模式字符串 → `INVALID_ACTION`；能力闸门拒绝未声明按键/无激活后端（`UNSUPPORTED_ACTION`）。

---

## 9. 未验证项与已知边界（无真机/无 TV 模拟器）

- **未在真机或 Android TV 模拟器上运行过**：Leanback 布局在 720p/1080p 电视上的实际观感、焦点链、
  `Theme.Material.NoActionBar` 下的 `AlertDialog` 与 `EditText` 可用性（TV 上对话框 DPAD 焦点与软键盘输入）需真机确认。
- **未在真机上验证的假设**：
  - `GLOBAL_ACTION_DPAD_*`（API 31+）在第三方无障碍服务中对 Leanback 应用焦点移动的实际生效范围
    （部分厂商 ROM 可能限制）；若个别设备不生效，该键会以 `ACTION_FAILED` 显式失败。
  - API 28–30 的「焦点节点点击」启发式只对可点击节点有效，对纯焦点列表（如 Leanback 网格）无效——
    该 API 区间无 D-pad 方向注入能力，属于平台硬边界（见 spike §7）。
  - 某些厂商 TV 的 MediaProjection 授权弹窗/前台服务限制（Android 14+ 需先授权才能以
    `mediaProjection` 类型前台；未授权前本应用以普通 Service 运行，Activity 不可见时可能被回收）。
  - 厂商 TV 上 `su` 的存在性与 `input keyevent` 对 TV 键（`KEYCODE_DPAD_*`）的支持。
- **`RootBackend` 能力沿用 core 表**（max_fps 15 / 1280 / 32 键 / pointer 含 click,scroll,drag），
  与 spike 文档 §7.2 示例（root 3 fps 等）不同；以 core `RootCapabilities` 为准。
- 未实现 `network_adb` 输入（`key_injection=network_adb` 仅协议预留）；TV 非 root 不使用 ADB。
- 明文 HTTP 仅适用于局域网 MVP；生产需 TLS 中继。
- **已在本机验证（2026-12-23）**：`:tv:assembleDebug` 成功产出 `tv-debug.apk`（约 4.07 MB，minSdk 28 /
  targetSdk 34 / compileSdk 35）；`aapt2 dump badging` 确认 `leanback-launchable-activity` =
  `com.remotedesktop.tv.TvMainActivity`、`touchscreen` not-required、`android.software.leanback` required；
  合并后清单组件为 `TvMainActivity`、`TvHostService`、`TvAccessibilityService`、`ProjectionService`（core
  手机端 `RdAccessibilityService` 已按预期移除）；`:tv:testDebugUnitTest` 29 个单测全部通过（需上面的 GBK
  守护进程规避参数，见 §7/§8）。**未做**：真机/模拟器安装运行、真机中继联调、无障碍全局动作与 MediaProjection
  的真机行为验证。

---

## 10. Controller mode (控制端模式，新增)

The TV app is now both **Host (existing)** and **Controller (new)**: it can drive another paired host (a phone or another TV) from the remote.

### 10.1 Entry & D-pad navigation

- From `TvMainActivity`, press **DPAD_DOWN** from the second button row to reach the full-width button「控制其他设备（控制端模式）」(`@string/action_open_controller`) and press OK → `TvControlActivity` (landscape, platform `Activity`, no AndroidX).
- `TvControlActivity` focus order: `btnRelay` → `etCode` → `btnClaim` → paired-host list (each host is a focusable button; OK connects, OK again disconnects) → preset buttons → right panel:
  - `ivScreen` (remote screen, `FIT_CENTER`) is focusable. When focused, hardware D-pad keys behave as remote input: **DPAD arrows → `DpadUp/Down/Left/Right` key actions** (only when the host advertises them), **OK / ENTER → `DpadCenter` key action**, or if `DpadCenter` is unsupported but pointer `click` is supported → **pointer click at the frame center**; **BACK → `Back`**, **ESCAPE → `Escape`**, **HOME → `Home`** (each only if advertised). Unsupported keys are swallowed and an error hint is shown; when `Back` is unsupported the hardware BACK key never leaves the activity from within the session.
  - **Long-press OK** on the focused screen releases focus back to the on-screen controls (message: 「已移出画面焦点…」); press「聚焦画面」to return.
  - Bottom button rows (always reachable with D-pad when screen is not focused): `Back`(→`Back`), `Home`(→`Home`), `Esc`(→`Escape`), `Enter`(→`Enter`), 「点击画面中心」 (→ `pointer.click` at frame center), and 「聚焦画面 / 刷新主机 / 忘记配对 / 退出控制端」.
  - All buttons are disabled (`isEnabled=false`, dimmed) when the host `capabilities` do not allow the action.
- Pairing flow: edit relay URL (normalized via `TvUiModel.normalizeRelayUrl`, persisted in `tv_prefs`), enter 6-digit code, claim (`platform:"android_tv"`, name「Android TV 控制器」; credentials in `EncryptedControllerCredentialStore`), pick a paired host and connect. `session.request` → `session.opened` → live JPEG frames rendered on `ivScreen`; auto-focus moves to `ivScreen` when the session opens and back to `btnLeave` when it closes.

### 10.2 Code

- `src/main/kotlin/com/remotedesktop/tv/control/TvControlModels.kt` — pure logic `TvControlUi` (`screenKey(keyCode, caps)`, `keyEnabled`, `clickEnabled`, `centerPoint`, `aspectFitRect`, labels/hints)
- `src/main/kotlin/com/remotedesktop/tv/control/TvControlActivity.kt` — native UI + `ControllerRestClient` / `ControllerClient` wiring
- `TvMainActivity.kt` — third button row「控制其他设备（控制端模式）」with explicit `nextFocusDownId`/`nextFocusUpId` wiring; existing host UI unchanged
- manifest — `.control.TvControlActivity` (`exported=false`, landscape, `Theme.RdTv`); strings — `action_open_controller`, `controller_title`
- tests — `src/test/kotlin/com/remotedesktop/tv/control/TvControlUiTest.kt` (17 cases: D-pad mapping/gating, center fallback, geometry, labels/hints)

### 10.3 Test/build status (local, 2026-12-23)

- `:tv:testDebugUnitTest` — **46 tests, 0 failed** (TvInputCapsTest 5 / TvBackendManagerTest 14 / TvUiModelTest 10 / TvControlUiTest 17)
- `:tv:assembleDebug` — BUILD SUCCESSFUL → `agents/android/tv/build/outputs/apk/debug/tv-debug.apk`
- `:core:testDebugUnitTest` 125 tests and `:phone:testDebugUnitTest` 35 tests also green; `node agents/android/scripts/check_phone_static.mjs` 15/15.

### 10.4 Limitations

- `ControllerPlatform.TV = "android_tv"` requires relay/protocol to accept it; until then TV claim shows the relay error.
- No real-device / TV-emulator run: D-pad focus traversal, key listener, and JPEG frame rendering are verified by compile + pure-logic unit tests only.
- Hardware keys not listed above (volume, menu, media keys) are passed through to the local activity (not forwarded). No long-press repeat forwarding (repeat events are ignored except the OK long-press-to-release-focus gesture).
