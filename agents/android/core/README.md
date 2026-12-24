# agents/android/core — Android 共享核心库（Kotlin）

`com.remotedesktop.core`：Android 手机 / TV Agent 共用的协议、配对、后端切换与 root/非 root 能力实现。
纯 Kotlin 库（`com.android.library`），不依赖 Compose/UI；壳工程（`agents/android/phone`、TV Agent）只做权限引导、
前台服务启动与 `HostAction` 执行。

> 协议基线：`docs/PROTOCOL.md`（v1，wire v1.1）、`docs/ARCHITECTURE.md` §5、`docs/SECURITY.md` §7。
> 本库是 Kotlin 正式实现；历史 spike 的 Python 参考模型已按用户要求移除（结果保留在 `docs/spikes/android.md`）。

---

## 1. 模块结构

| 包 | 文件 | 职责 |
|---|---|---|
| `protocol` | `Protocol.kt` | 常量：`VERSION=1`、`WS_PATH=/ws`、`REST_PREFIX=/api/v1`、超时/限流值（hello 5 s、心跳 10 s/30 s、invite 30 s、输入 60 msg/s burst 120、帧队列 8 帧/4 MiB、配对码 TTL 300 s/5 次）；`TOKEN_REGEX`(`rdt_`+43)、`PAIR_CODE_REGEX`(6 位)、`DEVICE_ID_REGEX`(`dev_`+16hex)、`CONTROLLER_ID_REGEX`；`HostPlatform`（`android_phone`/`android_tv`）；`MessageType` |
| `protocol` | `Json.kt` | 零依赖 JSON（`JsonValue.Obj/Arr/Str/Num/Bool/Null`、`JsonParser`、`JsonWriter`），保持键序、输出稳定 |
| `protocol` | `Errors.kt` | `ErrorCode`（25 个线协议错误码，含 `httpStatus`/`wsClose`/`retryable`）、`CloseCode`（含 4001–4014）、`ProtocolException`、`BackendError`、`ActionError` |
| `protocol` | `Envelope.kt` | 消息信封（`id/type/session_id/ts/payload`）与消息构造/校验：`hello`、`hello.ok`、`register`、`session.invite/accept/reject/opened/close/closed`、`input`、`mode.get/set/state`、`stream.configure/state`、`error`、`ping/pong` |
| `protocol` | `Capabilities.kt` | `Mode`（auto/root/nonroot）、`BackendKind`（none/root/nonroot）、`FallbackReason`（wire 枚举）、`BackendCapabilities`、`CaptureCapabilities`、`InputCapabilities`、`Capabilities.toJson/fromJson` |
| `protocol` | `StreamConfig.kt` | `Preset`（v1.5：`low` 640@30 q50 4000kbps / `balanced` 960@60 q60 12000kbps / `high` 1280@60 q70 25000kbps）、`StreamSpec`（`long_edge/fps/quality/max_bitrate_kbps` 范围 320–1920 / 1–240 / 40–85 / 0–200000，覆盖任一显式参数后 preset 记为 `custom`）、`StreamState`（含 `max_bitrate_kbps`、`actual_kbps`）、`AdaptivePolicy`（3 s 窗口 `actual_fps < 0.6×target` 降档：high→balanced→low，low 下 fps 6→4 封底，只降不升）、`StreamOption`/`StreamOptions`（控制器帧率/画质/码率选项、`effectiveMaxFps`、`fpsEnabled`、`resolveSpec`） |
| `protocol` | `InputAction.kt` | `InputAction` 密封类（`PointerMove/Down/Up/Click/Scroll/Drag`、`Key`、`Text`、`NodeClick`、`NodeText`、`ClipboardPaste`）+ 严格 JSON 解析（未知键/越界/类型错 → `INVALID_ACTION`） |
| `protocol` | `FrameCodec.kt` | 二进制帧：24 字节头（`magic` 0x52 0x44 `"RD"`、`version` 0x01、`seq` u32 BE、`capture_ts_ms`、`width`、`height`、`jpeg_bytes`、`flags` bit0=keyframe）+ JPEG；上限 `MAX_FRAME_BYTES=524288`、`MAX_FRAME_DIMENSION=7680`；`FrameHeader.encode/decode`、`FrameCodec.validate/encodeFrame` |
| `ws` | `Transport.kt` | `Transport` 接口（`connect(url, listener)`、`sendText/sendBinary/close/cancel`）、`TransportListener`、`Scheduler`（`ExecutorScheduler` 生产 / `ManualScheduler` 测试） |
| `ws` | `OkHttpTransport.kt` | OkHttp WebSocket 适配（文本/二进制帧、close code） |
| `ws` | `ProtocolClient.kt` | 协议客户端：`hello` 握手（5 s 超时）、`ping/pong` 心跳（10 s/30 s）、指数退避重连、不可重试 close code（4001/4002/4005/4006/4011）、致命 `Error` 上抛；状态 `IDLE/CONNECTING/HANDSHAKING/READY/RECONNECT_WAIT/CLOSED`；`connect(Config)`、`send(Envelope)`、`sendFrame(ByteArray)`、`close()` |
| `store` | `TokenStore.kt` | `TokenStore` 接口（`load/save/clear`）+ `DeviceCredentials(deviceId, token)` |
| `store` | `EncryptedTokenStore.kt` | `EncryptedTokenStore(context)`：Android Keystore AES-256-GCM 加密后存 `SharedPreferences`（IV 随机、密文/IV 分键）；`load()` 校验 `DEVICE_ID_REGEX`/`TOKEN_REGEX` |
| `pairing` | `RelayRestClient.kt` | `RelayRestClient(baseUrl = "http://…:27183", token = null, enrollSecret = null, http = OkHttpClient)`：`health()`、`register(name, platform)`、`rotateToken()`、`createPairingCode()`、`listHostPairings()`、`revokePairing()` 等；token 仅走 `Authorization` 头；`wsUrl()` 推导 `ws(s)://host[:port]/ws` |
| `pairing` | `PairingManager.kt` | `PairingManager(rest, clock)`：`requestNewCode()`、`currentCode()`、`remainingMs()`、`clear()`、`listControllers()`、`revokeController(id)` |
| `root` | `SuExecutor.kt` | `SuExecutor` 接口（`exec(argv, timeoutMs)`、`suBinaryPresent()`）+ `ProcessSuExecutor`（`ProcessBuilder(argv)` 直接启动、并发排空 stdout/stderr、超时杀进程）+ `ExecResult(exitCode, stdout, stderr, timedOut, launchError, durationMs)` |
| `root` | `RootWhitelist.kt` | **白名单命令构建器**（见 §3）：`planId()`、`planWmSize()`、`planScreencap()`、`planTap/Swipe/Roll/Keyevent/Text`、`buildRootCommand(request, screenW, screenH)`、`planForInput(action, screenW, screenH)`、`encodeRootText()`、`parseSuIdOutput()`、`parseWmSize()`、`classifyProbeFailure()`；`CommandPlan(action, argv, suArgv, suString)`；`SAFE_TOKEN_RE=^[A-Za-z0-9_.%-]+$`；**不存在任意 shell 入口** |
| `root` | `AuditLog.kt` | root 命令审计（`AuditSink` 接口 + `InMemoryAuditLog` 环形缓冲：`ts/action/argv/exit/durationMs`） |
| `root` | `RootBackend.kt` | `RootBackend(su, encoder: FrameEncoder, audit, clock, flavor: SuFlavor)`：`probe()` = `su -c id`（5 s，stdout 含 `uid=0` → 可用；进程起不来 → `root_unsupported`，有 su 但未授权 → `root_not_granted`）；`start(spec)` = `wm size` 解析屏尺寸；`captureOnce()` = `screencap -p`（3 s，PNG stdout → `FrameEncoder.transcodePng` → JPEG）；`dispatch(action)` 经 `RootWhitelist` 生成 `input tap|swipe|roll|keyevent|text` |
| `nonroot` | `NonRootBackend.kt` | `NonRootBackend(platform, apiLevel, capture: CaptureBackend, a11y: AccessibilityBridge)`：`dispatch(action)` 校验 + 转发、`capabilities()`；`AccessibilityBridge` 接口（`isEnabled/capabilities/dispatch`） |
| `nonroot` | `MediaProjectionCapture.kt` | `MediaProjectionCapture(context, encoder: AndroidFrameEncoder) : CaptureBackend`：`isReady()` = `ProjectionService.session() != null`、`start(spec)`、`captureOnce()`；Android 10+ 前台服务类型 `mediaProjection`；Android 14 `FOREGROUND_SERVICE_MEDIA_PROJECTION` + `MediaProjection.Callback` |
| `nonroot` | `ProjectionService.kt` | 前台服务（常驻通知、`START_NOT_STICKY`、一次性令牌；`ProjectionSession` 持有 `MediaProjection`/`ImageReader`/`VirtualDisplay`，停止时释放） |
| `nonroot` | `AndroidFrameEncoder.kt` | `AndroidFrameEncoder : FrameEncoder`：`transcodePng(png, maxLongEdge, quality)`（`BitmapFactory` 解码 → 缩放 → JPEG）与 `encode(src: Bitmap, …)`（`ImageReader` 帧 → 缩放 → JPEG） |
| `nonroot` | `RdAccessibilityService.kt` | `AccessibilityService`：`dispatchGesture`（tap/双击/long-press/swipe/scroll/drag）、`performGlobalAction`（Back/Escape→`GLOBAL_ACTION_BACK`、Home→`HOME`、DPad/Enter/DpadCenter→`GLOBAL_ACTION_DPAD_*` API 31+；API 28–30 Enter/DpadCenter→焦点节点 `ACTION_CLICK` 启发式）、`ACTION_SET_TEXT`（仅焦点可编辑节点）、`ACTION_CLICK`（焦点节点）；`isEnabledInSettings(context)`、`bridge(context)`（返回 `AccessibilityBridge`）；keys 由 `NonRootCapabilities.input(platform, apiLevel, a11yEnabled)` 按 SDK 裁剪 |
| `backend` | `BackendStateMachine.kt` | 纯函数状态机（无 Android 依赖）：`requested`（AUTO/ROOT/NONROOT）、`active`（NONE/ROOT/NONROOT）、权限标志、3 次失败回退、`rootAvailable`、`fallbackReason`；输出 `Outcome(actions, error, sessionCloseReason, …)`；`HostAction`：`PROBE_ROOT`、`START_MEDIA_PROJECTION`、`REQUEST_CAPTURE_CONSENT`、`PROMPT_ENABLE_ACCESSIBILITY`、`STOP_ROOT_CAPTURE`、`RELEASE_MEDIA_PROJECTION`、`EMIT_MODE_STATE`、`SESSION_CLOSE` |
| `backend` | `Backends.kt` | `HostBackend`（`kind/probe/start/stop/captureOnce/dispatch/capabilities`）、`CaptureBackend`、`InputBackend`、`FrameEncoder`、`EncodedFrame`、`BackendProbe`、`BackendPolicy`、`HostAction`、`BackendEvent`（`Startup/RootProbeResult/ProjectionAuthorized/ProjectionStopped/PermissionChanged/ModeSet/StartSession/SessionEnded/RootCmdFailed/ActionError`）、`Outcome`、`NonRootCapabilities`、`RootCapabilities` |
| `backend` | `BackendManager.kt` | `BackendManager(platform, apiLevel, requested, policy, a11yEnabled, projectionAuthorized, rootBackend, nonRootBackend, clock)`：`handle(event)` → `Outcome`；`dispatch(action)` 先做能力门禁 `capabilityViolation(action, caps)`（不支持 → `UNSUPPORTED_ACTION`，不触达后端、不计失败）；`onActionError/onBackendError` 映射为状态机事件（ROOT + `ACTION_FAILED` / `root_command_failed` → `RootCmdFailed`；NONROOT + `nonroot_permission_missing` → `ProjectionStopped`）；`modeStatePayload()`、`capabilities()` |
| `host` | `HostAgent.kt` | `HostAgent(backend: BackendManager, transportFactory, scheduler, clock, captureExecutor, observer: Observer?) : ProtocolClient.Listener`：`start(Config(url, deviceId, token, clientName, platform, version))`、`stop()`、`sessionId()`、`isSessionActive()`；内部持有 `ProtocolClient`；`hello.ok` 校验、`session.invite` → `session.accept`（id `h-reply`）、`session.opened` → 初始 `stream.state` + `mode.state` 并启动采集循环、`input` 路由与错误 `ref`、`mode.get/set`、`stream.configure`、`session.close`、帧记录与自适应降档；`Observer` 回调：`onHostAction(action)`、`onSession(active, sessionId)`、`onStreamState(state)`、`onFatal(err)`、`onProtocolError(err)` |

Android 组件（`AndroidManifest.xml` 合并进壳工程）：`ProjectionService`（`foregroundServiceType="mediaProjection"`）、
`RdAccessibilityService`（`BIND_ACCESSIBILITY_SERVICE` + `res/xml/rd_accessibility_service.xml`）。

---

## 2. 典型装配（壳工程伪代码，签名与源码一致）

```kotlin
val rest = RelayRestClient(baseUrl = "http://relay-host:27183")
val pairing = PairingManager(rest)
val code = pairing.requestNewCode()                      // 展示 6 位配对码
// 控制端完成配对后，壳保存凭据（EncryptedTokenStore(context).save(DeviceCredentials(deviceId, token))）
val store = EncryptedTokenStore(context)
val creds = store.load() ?: return

val encoder = AndroidFrameEncoder()
val manager = BackendManager(
    platform = HostPlatform.ANDROID_PHONE,
    apiLevel = Build.VERSION.SDK_INT,
    requested = Mode.AUTO,
    a11yEnabled = RdAccessibilityService.isEnabledInSettings(context),
    projectionAuthorized = ProjectionService.session() != null,
    rootBackend = RootBackend(su = ProcessSuExecutor(), encoder = encoder, audit = InMemoryAuditLog()),
    nonRootBackend = NonRootBackend(
        platform = HostPlatform.ANDROID_PHONE,
        apiLevel = Build.VERSION.SDK_INT,
        capture = MediaProjectionCapture(context, encoder),
        a11y = RdAccessibilityService.bridge(context),
    ),
)
val agent = HostAgent(
    backend = manager,
    transportFactory = { OkHttpTransport() },
    scheduler = ExecutorScheduler(),
    observer = object : HostAgent.Observer {
        override fun onHostAction(action: HostAction) { /* 壳执行 PROBE_ROOT / 启动 ProjectionService / 跳转无障碍设置 / 停后端 */ }
        override fun onSession(active: Boolean, sessionId: String?) {}
        override fun onStreamState(state: StreamState) {}
        override fun onFatal(error: ProtocolException) {}
        override fun onProtocolError(error: ProtocolException) {}
    },
)
agent.start(HostAgent.Config(url = rest.wsUrl(), deviceId = creds.deviceId, token = creds.token, clientName = "Pixel 7"))
```

`HostAgent.Observer.onHostAction(action)` 由壳执行：`PROBE_ROOT` → `rootBackend.probe()` 并回 `BackendEvent.RootProbeResult`；
`START_MEDIA_PROJECTION` → 启动 `ProjectionService`（`createScreenCaptureIntent` 授权回调后回 `BackendEvent.ProjectionAuthorized`）；
`PROMPT_ENABLE_ACCESSIBILITY` → 跳转系统无障碍设置；`STOP_ROOT_CAPTURE`/`RELEASE_MEDIA_PROJECTION` → 停对应后端；
帧由 `HostAgent` 采集循环调用 `captureOnce()` 后直接发送（`ProtocolClient.sendFrame`）。

---

## 3. Root 白名单（`RootWhitelist.kt`）

原则：**只允许固定命令模板 + 严格校验的参数**；所有 `su -c` 字符串中的 token 必须匹配 `^[A-Za-z0-9_.%-]+$`；
不存在任意 shell / 任意路径 / 任意 keyevent 数值。白名单二进制只有：`id`、`wm size`、`screencap -p`、
`input tap|swipe|roll|keyevent|text`。

| 请求 | 命令模板 | 参数约束 |
|---|---|---|
| `pointer.move` | 不产生命令（仅更新指针位置） | 坐标 `0 ≤ x < screenW`，`0 ≤ y < screenH` |
| `pointer.click` / `down` / `up` | `input tap X Y` | 同上；`button` 仅 `primary`（其他 → `UNSUPPORTED_ACTION`） |
| `pointer.scroll` | `input roll DX DY` | `DX/DY ∈ [-20, 20]` |
| `pointer.drag` | `input swipe X1 Y1 X2 Y2 D` | 起终点在屏内；`D ∈ [50, 3000]` ms（缺省 300） |
| `key` | `input keyevent CODE` | `code` ∈ `KEYCODE_MAP`（81 项：Enter/Escape/Tab/Backspace/Delete/Insert/Home/End/PageUp/PageDown/Arrow*/Dpad*/Back/Menu/Space/F1–F12 + KeyA–KeyZ + Digit0–Digit9 + Minus/Equal/BracketLeft/BracketRight/Backslash/Semicolon/Quote/Backquote/Comma/Period/Slash）；`key_action` 仅 `press`；修饰键（Shift/Control/Alt/Meta）不可表达 → `UNSUPPORTED_ACTION` |
| `text` | `input text TOKEN [TOKEN…]` | 仅 ASCII 0x20–0x7E，逐 token 校验并 shell 转义；长度 1–1024 字符且 ≤ 4096 UTF-8 字节；非 ASCII 或字面 `%s` → `UNSUPPORTED_ACTION` |
| `node.click` / `node.text` / `clipboard.paste` | — | root 不支持（`UNSUPPORTED_ACTION`；节点操作只由非 root a11y 提供） |

其他：`planId()` → `su -c id`（探测）；`planWmSize()` → `wm size`（解析 `Physical size: WxH`，范围 1–7680）；
`planScreencap()` → `screencap -p`（PNG 到 stdout，不写文件）。所有执行走 `SuExecutor`：探测超时 5 s，命令超时 3 s，
stdout 上限 4 MiB，全部记审计。

---

## 4. 后端状态机（`BackendStateMachine.kt`）

规则摘要（详见 `docs/spikes/android.md` §8）：

1. `AUTO` 启动先 `PROBE_ROOT`；成功 → `ROOT`，失败（`root_not_granted`/`root_unsupported`）→ `NONROOT` 并记 `fallback_reason`。
2. `ROOT` 模式：root 不可用 → 立即回退 `NONROOT`（保留原因）。
3. `NONROOT` 模式：root 永不探测；MediaProjection 未授权 → 请求授权（`REQUEST_CAPTURE_CONSENT`）；a11y 未启用 → 提示（仅观看，不阻塞采集）。
4. `ROOT` 运行期连续 3 次失败（采集 `root_command_failed` 或输入 `ACTION_FAILED`）→ `rootRuntimeFailure`：停 root、`root_available=false`、回退 `NONROOT`（`root_command_failed`）；成功一次清零计数。
5. `NONROOT` 采集期间 MediaProjection 被撤销 → `ProjectionStopped`：若在会话中 → `SESSION_CLOSE(backend_lost)`，`fallback_reason=nonroot_permission_missing`。
6. 会话中状态变化（active/fallback/root_available）→ `EMIT_MODE_STATE`；`ModeSet` 永远回一条 `mode.state`（远程切换被禁 → `FORBIDDEN`；未知模式 → `INVALID_ACTION`）。
7. `ModeSet(root)`：若已在 root 且可用 → 仅清 `fallback_reason`；否则停当前后端、重置探测、重新 `PROBE_ROOT`。

`BackendManager.dispatch(action)` 在转发前做能力门禁：`capabilityViolation(action, capabilities)` 非 null →
`ActionError(UNSUPPORTED_ACTION, 原因)`，不触达后端、不计入 3 次失败。

---

## 5. 构建与测试

环境（本机已验证）：JDK 17（`D:\AItool\jdk17`）、Android SDK（`D:\AItool\android-sdk`）、Gradle 8.14.6、AGP 8.13.2、Kotlin 2.0.20、OkHttp 4.12.0。

```powershell
# 1) 工作区含非 ASCII 路径（D:\Documents\远程桌面）：Gradle test worker 的 @argfile 在 GBK 默认编码下会乱码，
#    导致 ClassNotFoundException。用 ASCII 目录联接规避（只需一次）：
cmd /c mklink /J C:\Users\Z\AppData\Local\Temp\rd-android "D:\Documents\远程桌面\agents\android"

$env:JAVA_HOME='D:\AItool\jdk17'; $env:ANDROID_HOME='D:\AItool\android-sdk'
$g='D:\AItool\gradle-8.14.6\bin\gradle.bat'; $p='C:\Users\Z\AppData\Local\Temp\rd-android'

& $g -p $p :core:testDebugUnitTest --console=plain --offline   # 78 tests, 0 failures
& $g -p $p :core:assembleDebug --console=plain                 # 产出 core/build/outputs/aar/core-debug.aar（340,785 B）
# 注：离线模式缺 com.android.tools.lint:lint-gradle:31.13.2；assembleDebug 首次需联网拉取该 lint 工件（已缓存后可离线）。
```

`gradle.properties` 已设 `android.overridePathCheck=true`（AGP 默认拒绝非 ASCII 项目路径）；`local.properties` 写 `sdk.dir`（不入库）。

### 单测清单（`src/test/kotlin`，纯 JVM，无 Robolectric）

| 套件 | 用例数 | 覆盖 |
|---|---|---|
| `ws.ProtocolClientTest` | 20 | hello 握手/超时、ping/pong、心跳超时重连、退避序列、不可重试 close code、致命 `Error`、发送队列与 `send` 返回、关闭语义、二进制帧透传 |
| `pairing.RelayRestClientTest` | 22 | 注册/配对四步（`StubRelay`：基于 `ServerSocket` 的真 HTTP/1.1 桩）、错误码映射、鉴权头、`wsUrl()` 推导、baseUrl 可配置、默认端口 27183 |
| `host.HostAgentTest` | 36 | invite/opened/close 生命周期、mode.get/set、stream.configure、输入路由与错误 ref、root 3 次失败回退（输入 & 采集）、auto 回退、投影撤销、帧序号/时间戳/关键帧、stream.state 节流与自适应降档、session 隔离、断开清理、observer 动作序列 |
| **合计** | **78** | 全通过（`agents/android/core/build/test-results/testDebugUnitTest/*.xml`） |

`HostAgentTest` 用 `FakeTransport`（记录文本/二进制帧）+ `ManualScheduler`（虚拟时钟）+ 假后端（`FakeRootBackend`/`FakeNonRootBackend`），不触 Android 运行时。

### 静态校验与未验证项

- 已编译通过：`:core:compileDebugKotlin`、`:core:compileDebugUnitTestKotlin`、`:core:assembleDebug`（AAR 340,785 B）。
- 未在真机/模拟器运行：`MediaProjectionCapture`/`ProjectionSession`（`ImageReader`/`VirtualDisplay`/`YuvImage` 实际像素路径）、`ProjectionService` 前台服务生命周期（Android 10/13/14 权限与通知）、`RdAccessibilityService`（`dispatchGesture`、`ACTION_SET_TEXT`、节点遍历）、`EncryptedTokenStore`（Keystore/EncryptedSharedPreferences 需 Android 运行时）、`ProcessSuExecutor` 真 `su` 行为（授权弹窗、超时、SELinux）、`OkHttpTransport` 真 WebSocket 断线重连、`AndroidFrameEncoder` 真 Bitmap 编解码。
- 上述需在真机验证，见 `docs/spikes/android.md` §13/§16 的真机回填表。

---

## 6. 协议要点对照（PROTOCOL v1）

- 信封：`{"id":…,"type":…,"session_id":…,"ts":…,"payload":{…}}`；`ref` 指向被响应消息的 `id`；host 对 `session.invite`/`input`/`mode.*`/`stream.configure` 的即时响应 id 固定 `h-reply`。
- WS 握手：`hello`（`role:"host"`, `proto:1`, `device_token`, `device_id`, `capabilities`）→ `hello.ok`（`proto/role/server_time/limits`）；token 只在 `hello` payload，不进 URL（SECURITY §7.1）。
- 帧：24 B 头 + JPEG；`magic` = `"RD"`（0x52 0x44），`version=1`，`seq` 自增，`flags` bit0 = keyframe；上限 512 KiB / 7680 px。
- 错误码：`INVALID_REQUEST`、`UNSUPPORTED_TYPE`、`UNSUPPORTED_VERSION`、`AUTH_REQUIRED`、`AUTH_FAILED`、`FORBIDDEN`、`NOT_FOUND`、`HOST_OFFLINE`、`SESSION_BUSY`、`SESSION_NOT_FOUND`、`PAYLOAD_TOO_LARGE`、`FRAME_TOO_LARGE`、`INVALID_FRAME`、`INVALID_ACTION`、`UNSUPPORTED_ACTION`、`ACTION_FAILED`、`PAIR_CODE_INVALID`、`PAIR_CODE_EXPIRED`、`PAIR_CODE_USED`、`PAIR_ATTEMPTS_EXCEEDED`、`RATE_LIMITED`、`DEVICE_REPLACED`、`HEARTBEAT_TIMEOUT`、`SHUTDOWN`、`INTERNAL`。
- 流策略（v1.5）：`low` 640 长边@30fps q50 4000kbps / `balanced` 960@60 q60 12000kbps / `high` 1280@60 q70 25000kbps；3 s 窗口 `actual_fps < 0.6×target` → 降一档；`low` 下 fps 6→4；只降不升，显式 `stream.configure` 重置。
- 帧率/码率：fps 硬上限 240；非 root（MediaProjection）`capture.max_fps=60`，root（screencap）`15`；`max_bitrate_kbps>0` 时每帧预算 = kbps×1000/8/fps（允许 1.5×），超预算降 quality 重编码一次（最低 40），仍超则丢帧；`actual_kbps` 为近 2 s 发送速率。

---

## 7. 控制端（Controller）共享实现 — `com.remotedesktop.core.controller`

手机 App 与 TV App 复用的原生控制端逻辑，纯 Kotlin/JVM（仅依赖 OkHttp/org.json 与 core 既有 `Json`/`Envelope`/`FrameCodec`/`InputAction`/`Transport`/`OkHttpTransport`/`Scheduler`/`ExecutorScheduler`）：

| 文件 | 内容 |
|---|---|
| `ControllerModels.kt` | `ControllerPlatform`（`ANDROID = "android"`、`ANDROID_TV = "android_tv"`、`KNOWN`）、`ControllerCredentials(controllerId, controllerToken)`（`validate()` / `isValid()` 校验 `ctl_…`/`rdt_…` 格式）、`ControllerHost(deviceId, name, platform, pairedAt: Long? = null, online, source = "pairing")`、`ControllerHosts`（`normalizeSource/sourceLabel/sortHosts/mergeHosts`，online 优先并标注已配对/同账号）、`ControllerClaimResult(controllerId, controllerToken, host, proto)` + `credentials()`、`ControllerStage`（`IDLE, CONNECTING, HANDSHAKING, READY, REQUESTING, IN_SESSION, RECONNECT_WAIT, CLOSED, FAILED`）、`ControllerSnapshot`（`stage, sessionId, host, hostName, hostPlatform, capabilities, stream, streamState, frameSeq, dropped, lastErrorCode, lastErrorMessage, reconnectAttempt`；派生 `inSession / canSendInput / watchOnly`）、`ControllerFrame(header, jpeg)`、`ControllerFrames.decode/tryDecode`（`FrameCodec.validate` 校验 24B 头后切出 JPEG）、`ControllerMessages`（`hello`, `sessionRequest`, `sessionClose`, `input`, `streamConfigure` 的 Envelope 组装）、`parseControllerStreamState`、`ControllerInput`（`normalize/clampUnit`, `pointerEnabled/keyEnabled/textEnabled/supportedKeys`, `tap/drag/scroll/swipeScroll/key/text` 能力门控与白名单校验, `notch`）、`ControllerInputLimiter`（`Protocol.MAX_INPUT_MSG_PER_SEC` / `INPUT_BURST` 令牌桶，`tryAcquire/reset`） |
| `ControllerRestClient.kt` | `ControllerRestClient(baseUrl, token: String? = null)`：`claim(code, controllerName, platform): ControllerClaimResult` → `POST /api/v1/pairing/claim`（body `code/name/platform`，解析 `controller_id/controller_token/host/…`）；`createControllerSession(accountToken, name, platform = "android"): ControllerCredentials` → `POST /api/v1/controller/session`（账号 Bearer `rdu_…`，解析 `controller_id/controller_token/proto`）；`listHosts(): List<ControllerHost>`（别名 `listPairings`）→ `GET /api/v1/controller/pairings`（解析 `source` 与可空 `paired_at`，online 优先）；`unpair(deviceId): Boolean` → `DELETE /api/v1/controller/pairings/{deviceId}`；`wsUrl()`；伴生 `wsUrlFor(baseUrl)`、`parseClaimResponse`、`parseControllerSessionResponse`、`parsePairingsResponse`。401 → `AUTH_FAILED`，404 → `NOT_FOUND` |
| `ControllerSessionBinder.kt` | 纯函数 `bind(existing, listHosts, createSession): Outcome(Reused/Created)`：已有 controller 令牌先试列表复用；缺失或 401/403（`isControllerAuthRejection`）时经 `createSession` 重建并重新列表；账号令牌失效（`isAccountAuthRejection`）交调用方回登录页 |
| `ControllerCredentialStore.kt` | `interface ControllerCredentialStore { load(): ControllerCredentials?; save(...); clear() }`；`InMemoryControllerCredentialStore`（测试/预览）；`EncryptedControllerCredentialStore(context)`（Android Keystore AES-256-GCM 加密 `controller_token`，密文+IV+非密 `controller_id` 存私有 SharedPreferences，keystore 别名与 host 的 `EncryptedTokenStore` 分离；解密失败 `load()` 返回 null 以便重新配对） |
| `ControllerClient.kt` | `ControllerClient(rest, credentials, clientName = "Android", platform = ControllerPlatform.ANDROID, version = null, transportFactory = { OkHttpTransport() }, schedulerFactory = { ExecutorScheduler("rd-controller-client") }, clock, nanoClock, backoffMs)`。`val state: StateFlow<ControllerSnapshot>`、`currentState`、`var listener: Listener?`（`onState/onFrame/onError`）；`connect()`、`requestSession(hostDeviceId, preset = BALANCED)`、`closeSession(reason = "user_closed")`、`disconnect()`、`release()`、`configureStream(preset, fps, longEdge, quality)`、`sendInput(InputAction)`、`isActionSupported(action, caps)`、`sendTap(x, y, width, height)`、`sendDrag(fromX, fromY, toX, toY, width, height, durationMs = DRAG_DEFAULT_MS)`、`sendSwipeScroll(x, y, width, height, dxPx, dyPx)`、`sendKey(code)`、`sendText(text)`。流程：WS 连 `rest.wsUrl()` → `hello`（`role:"controller"`, `controller_id`, `controller_token`, `client{name, platform, version}`, `proto:1`）→ `hello.ok` → `READY` → `session.request` → `session.opened`（`capabilities/stream`）→ `IN_SESSION`（二进制帧 `ControllerFrames.decode` 后经 `onFrame` 交付 JPEG，`frameSeq/dropped` 记录；`stream.state` 更新 `streamState`）；`session.closed`/`closeSession()` → `READY`；传输中断 → `RECONNECT_WAIT`，退避 0.5/1/2/4/8/10 s 后重新 hello 并重发 `session.request`；致命 close code 4001/4002/4005/4006/4011 → `FAILED` 不重试。输入发送前经 `ControllerInputLimiter` 限速。 |

装配示例（与 App 源码一致）：

```kotlin
val creds = EncryptedControllerCredentialStore(context).load() ?: return
val rest = ControllerRestClient(relayUrl, creds.controllerToken)
val client = ControllerClient(
    rest = rest,
    credentials = creds,
    clientName = "Android 手机控制器",
    platform = ControllerPlatform.ANDROID, // TV: ControllerPlatform.ANDROID_TV
    version = BuildConfig.VERSION_NAME,
)
client.listener = object : ControllerClient.Listener {
    override fun onState(state: ControllerSnapshot) { /* 阶段/能力/错误 */ }
    override fun onFrame(frame: ControllerFrame) { /* frame.jpeg: ByteArray */ }
    override fun onError(code: String?, message: String) { }
}
client.connect()
client.requestSession(host.deviceId, Preset.BALANCED)
```

配对：`ControllerRestClient(url).claim(code, name, ControllerPlatform.ANDROID)` → `creds.save(result.credentials())`；主机列表 `ControllerRestClient(url, token).listPairings()`；解除配对 `unpair(host.deviceId)`。

单测（纯 JVM，无 Robolectric）：`ControllerClientTest` 29 例（MockWebServer 真 WebSocket：hello 顺序、session.request/opened、帧解码与丢弃、输入门控与 JSON、preset/stream.configure、错误码、重连/关闭）与 `ControllerInputTest` 18 例（归一化、拖拽/滚动/限速/白名单）。合计 core 125 例通过。

TV 使用 `ControllerPlatform.ANDROID_TV = "android_tv"`（relay/protocol 侧由 lead 登记为已知平台；未登记前 claim 返回的错误由 UI 原样展示）。
