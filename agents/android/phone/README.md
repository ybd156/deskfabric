# agents/android/phone — Android 手机 Agent App（`com.remotedesktop.phone`）

Android 手机作为被控端（host）的壳工程：首启配对（扫码或输入 6 位配对码）、设备注册、MediaProjection 授权引导、
AccessibilityService 开启引导、root 检测与 `auto / root / nonroot` 切换、连接状态与错误提示，并通过共享核心
`agents/android/core` 以 relay host 身份发送屏幕帧、执行控制输入。

> 协议基线：`docs/PROTOCOL.md`（v1，wire v1.1）、`docs/ARCHITECTURE.md` §5、`docs/SECURITY.md` §7。
> 本模块**不重复实现协议/状态机/root 白名单**，全部复用 `:core`（见 `agents/android/core/README.md`）。

---

## 1. 目录结构

```
agents/android/phone/
├── build.gradle.kts                      # application 模块；依赖 :core + okhttp + AndroidX + zxing
├── README.md
└── src/
    ├── main/
    │   ├── AndroidManifest.xml           # MainActivity(launcher) + PhoneHostService(specialUse FGS)
    │   ├── kotlin/com/remotedesktop/phone/
    │   │   ├── PhoneApp.kt               # Application：持有 PhoneRuntime 单例、建通知渠道
    │   │   ├── PhoneModels.kt            # 纯 Kotlin UI 状态模型 + 文案/格式/QR 负载（可 JVM 单测）
    │   │   ├── PhoneSettings.kt          # SharedPreferences：relay 地址、设备名、enroll secret、远程切换开关
    │   │   ├── PhoneRuntime.kt           # 进程级协调器：装配 core、状态机事件、采集/输入、配对/控制器管理
    │   │   ├── PhoneHostService.kt       # 前台服务：保活 HostAgent + 通知 + 授权请求通知
    │   │   ├── PairingQr.kt              # zxing 生成配对二维码 Bitmap（rd://pair?relay=…&code=…）
    │   │   └── ui/
    │   │       ├── MainActivity.kt       # 单 Activity：配对页/主机页切换、MediaProjection 授权回调、通知权限
    │   │       ├── PairFragment.kt       # 配对页：relay 配置、设备注册、6 位配对码 + 倒计时 + 二维码、已配对控制端管理
    │   │       └── HostFragment.kt       # 主机页：连接状态/会话/流状态、模式切换、权限引导、能力与回退原因
    │   └── res/
    │       ├── layout/                   # activity_main + fragment_pair + fragment_host + item_controller
    │       ├── values/                   # strings / colors / themes（Material DayNight 主题）
    │       ├── drawable/                 # 输入框背景 + 启动图标 + 通知图标（矢量）
    │       └── xml/network_security_config.xml   # MVP 局域网明文 http 允许（生产由 relay 终止 TLS）
    └── test/kotlin/com/remotedesktop/phone/
        └── PhoneModelsTest.kt            # 18 个纯 JVM 单测（地址归一化、倒计时、配对负载、文案映射）
```

`agents/android/scripts/check_phone_static.mjs` 是本模块的可执行静态检查（见 §5）。

---

## 2. 功能与页面

### 2.1 配对页（`PairFragment`）

| 能力 | 说明 |
|---|---|
| Relay 地址 / 设备名 / enroll secret | 首启预填 `BuildConfig.RD_RELAY_URL`（默认 `http://127.0.0.1:27183`，可 `-PrdRelayUrl=` 覆盖），保存到 `PhoneSettings` |
| 设备注册 | `RelayRestClient.register(name, "android_phone")` → 凭据经 `EncryptedTokenStore`（Keystore AES-256-GCM）落盘，界面显示 `device_id` |
| 生成 6 位配对码 | `PairingManager.requestNewCode()`（`POST /api/v1/pairing/codes`，TTL 300 s），显示配对码 + 倒计时 + 二维码 |
| 二维码负载 | `rd://pair?relay=<urlencoded>&code=<code>`（iOS 控制端扫码用；PWA 控制端直接输入 6 位配对码） |
| 已配对控制端 | `listControllers()` 每 4 s 刷新（页面可见时），显示名称/平台/在线/配对时间，可 `revokeController(id)` 解除 |
| 忘记设备 | 清除本地凭据，回到未注册状态 |

### 2.2 主机页（`HostFragment`）

| 区域 | 内容 |
|---|---|
| 连接状态 | 阶段（`STOPPED / CONNECTING / READY / RECONNECTING / ERROR`）、会话 id、设备 id、relay 地址、流状态（preset / 分辨率 / fps / 码率）、最近错误 |
| 后端模式 | 单选 `auto / root / nonroot`（`mode.set`）；展示 requested / active 后端、root 可用性、回退原因（`FallbackReason`）、采集与输入能力 |
| 远程切换开关 | `remote_switch_allowed`（`BackendPolicy.remoteSwitchAllowed`；关闭时远端 `mode.set` 被拒绝并回 `policy_disabled`） |
| 权限引导 | 「授予录屏权限」→ 系统 `createScreenCaptureIntent` 对话框；「开启无障碍」→ `ACTION_ACCESSIBILITY_SETTINGS`；状态实时回显 |
| 操作 | 启动主机 / 停止主机 / 打开配对页 / 忘记设备 |

### 2.3 前台服务（`PhoneHostService`）

- `foregroundServiceType="specialUse"`（Android 14+ 需 `PROPERTY_SPECIAL_USE_FGS_SUBTYPE=remote_desktop_host`），
  通知渠道 `rd_host` 常驻通知 + `rd_consent` 授权请求通知。
- 启动主机时先 `startForeground` 再让 `PhoneRuntime.ensureAgentRunning()` 装配 `HostAgent` 连接 relay `/ws`；
  停止时 `stopForeground(STOP_FOREGROUND_REMOVE)` + `stopSelf`。
- 屏幕采集由 core 的 `ProjectionService`（`mediaProjection` FGS 类型，清单由 `:core` 合并）持有，`PhoneHostService` 只负责连接保活。

### 2.4 与共享核心的装配（`PhoneRuntime`）

```kotlin
BackendManager(
    platform = HostPlatform.ANDROID_PHONE,
    apiLevel = Build.VERSION.SDK_INT,
    requested = Mode.AUTO / ROOT / NONROOT,
    policy = BackendPolicy(remoteSwitchAllowed = settings.remoteSwitchAllowed),
    a11yEnabled = RdAccessibilityService.isEnabledInSettings(context),
    projectionAuthorized = ProjectionService.session() != null,
    rootBackend = RootBackend(ProcessSuExecutor(), encoder, InMemoryAuditLog()),
    nonRootBackend = NonRootBackend(
        platform = HostPlatform.ANDROID_PHONE,
        apiLevel = Build.VERSION.SDK_INT,
        capture = MediaProjectionCapture(context, encoder),
        a11y = RdAccessibilityService.bridge(context),
    ),
)
HostAgent(backend = manager, transportFactory = { OkHttpTransport() },
          scheduler = ExecutorScheduler(), observer = runtimeObserver)
    .start(HostAgent.Config(url = rest.wsUrl(), deviceId, token, clientName, "android_phone", versionName))
```

- `HostAgent.Observer.onHostAction` → 壳执行：`PROBE_ROOT` → `rootBackend.probe()` 回 `BackendEvent.RootProbeResult`；
  `START_MEDIA_PROJECTION` / `REQUEST_CAPTURE_CONSENT` → 发授权通知并拉起 `createScreenCaptureIntent`；
  `PROMPT_ENABLE_ACCESSIBILITY` → 跳转无障碍设置；`STOP_ROOT_CAPTURE` / `RELEASE_MEDIA_PROJECTION` → 停对应后端。
- 采集循环、帧编码、输入路由、`mode.get/set`、`stream.configure`、3 次失败回退、`fallbackReason` 上报全部由 `:core` 完成；
  `PhoneRuntime` 只把 `HostAgent.Observer` 回调与 `PhoneHostService` 通知映射成 `PhoneUiState`。
- 切换 `auto/root/nonroot`：`runtime.setMode(mode)` → `BackendManager.handle(BackendEvent.ModeSet(mode.wire))`（经 `HostAgent` 发送 `mode.set` 后由 host 侧状态机生效）。
- 修改「远程切换」开关会持久化并以新 `BackendPolicy` 重建 agent（`BackendStateMachine.remoteSwitchAllowed` 为构造期策略）。

---

## 3. 权限与 Android 版本差异

| 版本 | 要点 | 本 App 处理 |
|---|---|---|
| Android 10 (API 29) | MediaProjection 必须运行在 `foregroundServiceType="mediaProjection"` 的前台服务中 | 清单声明（`:core` 合并）；`ProjectionService` 启动后才可采集 |
| Android 11 (API 30) | 包可见性；无障碍服务需用户在系统设置手动开启 | 不查询第三方包；`RdAccessibilityService.isEnabledInSettings()` 读 `Settings.Secure` 判断 |
| Android 12 (API 31) | 所有带 intent-filter 的组件必须显式 `android:exported`；`PendingIntent` 必须显式可变性 | 清单全部显式 `exported`；`PendingIntent.FLAG_IMMUTABLE` |
| Android 13 (API 33) | 运行时通知权限 `POST_NOTIFICATIONS`；`NEARBY_WIFI_DEVICES` 与局域网无关 | 进入主界面时请求通知权限（拒绝不影响前台服务，但通知不可见） |
| Android 14 (API 34) | 前台服务必须声明具体类型；`specialUse` 需 `PROPERTY_SPECIAL_USE_FGS_SUBTYPE`；MediaProjection 每次会话需用户授权且需 `MediaProjection.Callback` | `PhoneHostService` 用 `specialUse` + subtype；`ProjectionService` 用 `mediaProjection` 类型并注册 `Callback`；每次开始采集都重新弹授权 |

系统权限（清单）：`INTERNET`、`ACCESS_NETWORK_STATE`、`FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_SPECIAL_USE`、
`POST_NOTIFICATIONS`，并由 `:core` 合并 `FOREGROUND_SERVICE_MEDIA_PROJECTION`。
MVP 局域网明文 `http://` 通过 `network_security_config.xml` 允许；生产部署由 relay 终止 TLS（`wss://`）。

---

## 4. 构建

环境（本机已验证）：JDK 17（`D:\AItool\jdk17`）、Android SDK（`D:\AItool\android-sdk`，platforms;android-35）、
Gradle 8.14.6、AGP 8.13.2、Kotlin 2.0.20。

```powershell
# 工作区含非 ASCII 路径（D:\Documents\远程桌面）：用 ASCII 目录联接规避 Gradle @argfile 编码问题（只需一次）
cmd /c mklink /J C:\Users\Z\AppData\Local\Temp\rd-android "D:\Documents\远程桌面\agents\android"

$env:JAVA_HOME='D:\AItool\jdk17'; $env:ANDROID_HOME='D:\AItool\android-sdk'
$g='D:\AItool\gradle-8.14.6\bin\gradle.bat'; $p='C:\Users\Z\AppData\Local\Temp\rd-android'

# 构建 debug APK + 跑单测（首次需联网拉取依赖，之后可加 --offline）
& $g -p $p :phone:assembleDebug :phone:testDebugUnitTest --console=plain

# 自定义默认 relay 地址（写入 BuildConfig.RD_RELAY_URL；App 内仍可再改）
& $g -p $p :phone:assembleDebug -PrdRelayUrl=http://192.168.1.20:27183 --console=plain

# 产物
#   agents/android/phone/build/outputs/apk/debug/phone-debug.apk
#   agents/android/phone/build/test-results/testDebugUnitTest/*.xml
```

真机联调提示：

- USB 连接时可用 `adb reverse tcp:27183 tcp:27183`，App 内 relay 地址保持默认 `http://127.0.0.1:27183`。
- 或与 relay 同一局域网：填 `http://<PC-IP>:27183`（relay 默认监听 27183）。
- 安装：`adb install -r agents/android/phone/build/outputs/apk/debug/phone-debug.apk`。

`gradle.properties`（`agents/android/`）已设 `android.overridePathCheck=true`；`local.properties` 写 `sdk.dir`（不入库）。

---

## 5. 验证

### 5.1 已执行并通过（本机，2026-12-23）

| 验证 | 命令 | 结果 |
|---|---|---|
| 静态检查 | `node agents/android/scripts/check_phone_static.mjs --verbose` | **15/15 通过**（清单组件/权限/exported、XML 良构、Kotlin 括号平衡、R.* 引用全部存在、layout 资源引用可解析、phone 不直接 shell out、PhoneRuntime 装配 core 且未重复实现协议/状态机、core 导入符号全部存在、配对/QR/MediaProjection/无障碍接线、单测 ≥15、README 章节） |
| 编译 + 打包 + 单测 | `gradle :phone:assembleDebug :phone:testDebugUnitTest` | **BUILD SUCCESSFUL**；`PhoneModelsTest`：**tests=18, failures=0, errors=0, skipped=0** |
| APK 清单回读 | `aapt2 dump badging` | package `com.remotedesktop.phone`，versionName `0.1.0`，compileSdk 35 / minSdk 28 / targetSdk 34；权限含 `INTERNET`、`FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_SPECIAL_USE`、`FOREGROUND_SERVICE_MEDIA_PROJECTION`、`POST_NOTIFICATIONS`；合并清单含 `.ui.MainActivity`、`.PhoneHostService`（`specialUse`）、core 的 `ProjectionService`（`mediaProjection`）与 `RdAccessibilityService` |

单测清单（`PhoneModelsTest.kt`，纯 JVM）：`RelayAddress.normalize`（去尾斜杠/补协议/非法输入）、
`PhoneText.formatRemaining`、`formatCode`、`pairingPayload`（URL 编码与格式）、以及各 `describe*` 文案映射（阶段/后端/模式/root 可用性/回退原因/采集/输入/控制端平台/错误）。

### 5.2 静态检查脚本

```powershell
node agents/android/scripts/check_phone_static.mjs [--verbose]
# 0 = 全部通过；1 = 有失败项（逐条打印）
```

脚本只依赖 Node.js，不需要 JDK/Android SDK/真机；它与 Gradle 构建/单测互补，不替代真机构建与运行。

### 5.3 未验证项（需真机 / 模拟器）

- **MediaProjection 授权与采集**：`createScreenCaptureIntent` 弹窗、授权结果回调 → `ProjectionService` 前台服务启动 → `ImageReader/VirtualDisplay` 实际像素输出与 `AndroidFrameEncoder` 编码（Android 10–14 各版本行为）。
- **AccessibilityService**：系统设置开启流程、`dispatchGesture`（tap/swipe/长按/滚动/拖拽）、`ACTION_SET_TEXT`、`ACTION_CLICK` 与 DPad 在 API 28–30/31+ 的差异。
- **root 路径**：真机 `su` 授权弹窗、`ProcessSuExecutor` 超时与 SELinux 限制、`RootBackend.probe()` / `screencap` / `input` 真机执行。
- **前台服务生命周期**：Android 10–14 后台保活、`specialUse` 在 Android 14 的可用性、通知权限拒绝后的表现、Doze/省电策略。
- **端到端**：与 relay（`relay/`）的注册、配对码认领、WebSocket `hello`/`session.invite/opened` 会话、帧回传与控制输入；与 PWA/iOS 控制端的实际联调。
- **二维码**：zxing 生成位图在真机上的渲染与第三方扫码 App 识别（iOS 控制端扫码尚未实现，当前以 6 位配对码为准）。
- **局域网明文 HTTP**：Android 9+ 默认禁止明文，已用 `network_security_config.xml` 放开；生产 `wss://` 未验证。

---

## 6. 已知限制

- 仅手机（`HostPlatform.ANDROID_PHONE`）；TV 形态由 `:core` + `agents/android/tv` 承载。
- 配对二维码负载 `rd://pair?relay=…&code=…` 是给控制端扫码用的约定；当前 PWA 控制端通过输入 6 位配对码完成配对，二维码需 iOS 控制端后续接入。
- 修改「远程切换」开关会短暂重建 `HostAgent` 连接（因为 `remoteSwitchAllowed` 是构造期策略）。
- 首次构建需联网拉取 AndroidX/OkHttp/zxing 依赖（本机已缓存后可 `--offline`）。

---

## 7. 控制端模式（Controller，新增）

手机 App 现在同时是 **Host（既有）** 与 **Controller（新增原生界面）**。入口：主页标题栏右侧按钮「控制其他设备」（`@string/action_open_controller`）→ `ControllerActivity`。

### 7.1 操作步骤

1. 在另一台设备（Android 手机/TV/桌面 Host）打开 Host 模式，生成 6 位配对码（5 分钟有效）。
2. 在本机进入「控制其他设备」：
   - **中继地址**：可编辑并保存到 `PhoneSettings`（默认 `BuildConfig.RD_RELAY_URL`）；留空/非法会提示错误。
   - **配对码**：6 位数字，点「配对」→ `POST /api/v1/pairing/claim`（`platform:"android"`；控制器名称输入框默认 `Android 控制器`，可改，≤64 字符）；凭证经 `EncryptedControllerCredentialStore` 持久化。
3. **已配对主机**：列出 `/api/v1/controller/pairings`（主机名、平台、在线/离线）；点主机卡片上的「连接」进入会话，按钮变「断开」可再次点击断开；「解除」调用 `unpair(deviceId)`（`DELETE`）并清理对应状态；「刷新」「忘记配对」分别刷新列表/清除本地 controller 凭证。
4. 连接后进入远程画面（`session.request`，`session.opened` 后显示 JPEG 帧，`FIT_CENTER` aspect-fit）：
   - 轻触画面 → 归一化 `pointer.click`（`x,y,frame_w,frame_h`）；
   - 按住拖动 → `sendDrag`（`pointer.drag`，含起止点、`durationMs`）；
   - 纵向滑动 → `sendSwipeScroll`（`pointer.scroll`，按手势方向取 `dx/dy` 滚轮刻度）；
   - 所有手势输入均按 `capabilities.input.pointer` 门控，不接受则禁用并提示。
5. 按键区（Back/Home/Enter/方向键/OK）：仅当 `capabilities.input.keys` 包含对应键名时启用，否则置灰；文本输入框 + 「发送文本」受 `capabilities.input.text` 门控（`text.accessibility`/`clipboard` 才可用）。
6. 画质预设 `low / balanced / high` 按钮 → `stream.configure`；画面状态行显示阶段、流规格、帧序号、丢帧数；错误显示在底部。
7. 返回/销毁时自动 `session.close` + 断开 WebSocket；控制器凭证与中继地址跨启动保留。

### 7.2 代码位置

- `src/main/kotlin/com/remotedesktop/phone/ui/ControllerActivity.kt`（原生界面，纯代码布局，无新增 layout XML）
- `src/main/kotlin/com/remotedesktop/phone/ControllerUi.kt`（`RemoteControlUi`：手势分类/坐标归一化/aspect-fit 等纯逻辑）
- 核心复用：`com.remotedesktop.core.controller.*`（见 `agents/android/core/README.md` §7）
- 单测：`src/test/kotlin/com/remotedesktop/phone/ControllerUiTest.kt`（25 例）；host 既有测试 `PhoneSettingsTest`/`RelayAddressTest`/`PhoneUiModelTest` 10 例保留。

### 7.3 限制

- `android_tv` 平台常量已在 `ControllerPlatform.TV` 就绪；中继若尚未登记该枚举，TV 认领配对码会返回 `INVALID_REQUEST`/`PAIR_*` 错误（UI 展示错误文本），待 relay/protocol 更新后生效。
- 真机联调（relay + 双端）未执行，见 §5.3 未验证项。
- 画面为 ImageView 位图刷新（非 Surface 硬解），高帧率下有一定 CPU 开销。
