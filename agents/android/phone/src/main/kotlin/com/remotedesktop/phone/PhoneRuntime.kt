package com.remotedesktop.phone

import android.app.Activity
import android.app.Application
import android.content.Intent
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import com.remotedesktop.core.backend.BackendEvent
import com.remotedesktop.core.backend.BackendManager
import com.remotedesktop.core.backend.BackendPolicy
import com.remotedesktop.core.backend.BackendProbe
import com.remotedesktop.core.backend.HostAction
import com.remotedesktop.core.controller.AccountClient
import com.remotedesktop.core.controller.AccountCredentials
import com.remotedesktop.core.controller.AccountValidation
import com.remotedesktop.core.controller.EncryptedAccountCredentialStore
import com.remotedesktop.core.host.HostAgent
import com.remotedesktop.core.nonroot.AndroidFrameEncoder
import com.remotedesktop.core.nonroot.MediaProjectionCapture
import com.remotedesktop.core.nonroot.NonRootBackend
import com.remotedesktop.core.nonroot.ProjectionService
import com.remotedesktop.core.nonroot.RdAccessibilityService
import com.remotedesktop.core.pairing.PairedController
import com.remotedesktop.core.pairing.PairingManager
import com.remotedesktop.core.pairing.RelayRestClient
import com.remotedesktop.core.pairing.RelayTransportException
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.StreamState
import com.remotedesktop.core.root.InMemoryAuditLog
import com.remotedesktop.core.root.ProcessSuExecutor
import com.remotedesktop.core.root.RootBackend
import com.remotedesktop.core.store.DeviceCredentials
import com.remotedesktop.core.store.EncryptedTokenStore
import com.remotedesktop.core.ws.ExecutorScheduler
import com.remotedesktop.core.ws.OkHttpTransport
import com.remotedesktop.core.ws.ProtocolClient
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Process-wide coordinator between the Android shell (UI + foreground service) and the shared core
 * (`com.remotedesktop.core`): registration, pairing, host lifecycle, MediaProjection consent,
 * AccessibilityService prompts and backend-mode switching.
 *
 * Threading model:
 *  - `main`   : all [state] mutations and UI-facing work;
 *  - `shell`  : single thread that owns [HostAgent]/[BackendManager] and executes every
 *               [HostAction] the state machine emits (root probe, capture start, consent request);
 *  - `ticker` : every 600 ms queues a snapshot of the core state onto `shell`.
 *
 * The core's `BackendStateMachine` is single-threaded, so it is only ever touched from `shell`.
 */
class PhoneRuntime(private val app: Application) {

    private val settings = PhoneSettings(app)
    private val tokenStore = EncryptedTokenStore(app)
    private val accountStore = EncryptedAccountCredentialStore(app)

    private val _state = MutableStateFlow(PhoneUiState())
    val state: StateFlow<PhoneUiState> = _state.asStateFlow()

    private val main = Handler(Looper.getMainLooper())
    private val shell = Executors.newSingleThreadExecutor { r -> Thread(r, "rd-phone-shell").apply { isDaemon = true } }
    private val ticker = Executors.newSingleThreadScheduledExecutor { r -> Thread(r, "rd-phone-ticker").apply { isDaemon = true } }

    @Volatile
    private var agent: HostAgent? = null

    @Volatile
    private var manager: BackendManager? = null

    @Volatile
    private var rootBackend: RootBackend? = null

    @Volatile
    private var scheduler: ExecutorScheduler? = null

    @Volatile
    private var pendingMode: Mode? = null

    @Volatile
    private var lastStreamState: StreamState? = null

    @Volatile
    private var lastProjectionReady: Boolean = false

    @Volatile
    private var lastA11y: Boolean = false

    @Volatile
    private var pairCodeExpiresAtLocal: Long = 0L

    private val consentPending = AtomicBoolean(false)
    private val controllersBusy = AtomicBoolean(false)
    private val snapshotQueued = AtomicBoolean(false)

    private val tickerRunnable = object : Runnable {
        override fun run() {
            queueSnapshot()
            main.postDelayed(this, TICK_MS)
        }
    }

    init {
        val saved = settings.load()
        val creds = tokenStore.load()
        val account = runCatching { accountStore.load() }.getOrNull()
        lastA11y = RdAccessibilityService.isEnabledInSettings(app)
        lastProjectionReady = ProjectionService.session() != null
        _state.value = PhoneUiState(
            relayUrl = saved.relayUrl,
            deviceName = saved.deviceName,
            enrollSecret = saved.enrollSecret,
            remoteSwitchAllowed = saved.remoteSwitchAllowed,
            accountLoggedIn = account != null,
            accountUsername = account?.username ?: "",
            paired = creds != null,
            deviceId = creds?.deviceId ?: "",
            projectionAuthorized = lastProjectionReady,
            accessibilityEnabled = lastA11y,
        )
        ticker.scheduleAtFixedRate({ main.post { tickerRunnable.run() } }, TICK_MS, TICK_MS, java.util.concurrent.TimeUnit.MILLISECONDS)
    }

    // ---- settings / navigation ---------------------------------------------------------------

    fun updateSettings(relayUrl: String, deviceName: String, enrollSecret: String) {
        val normalized = RelayAddress.normalize(relayUrl)
        val name = deviceName.trim().ifEmpty { "Android Phone" }
        val secret = enrollSecret.trim()
        settings.save(normalized, name, secret)
        _state.value = _state.value.copy(relayUrl = normalized, deviceName = name, enrollSecret = secret)
    }

    fun setShowPairing(show: Boolean) {
        _state.value = _state.value.copy(showPairing = show)
        if (show) refreshControllers(manual = false)
    }

    fun setStatus(status: String) {
        _state.value = _state.value.copy(status = status)
    }

    fun setRemoteSwitchAllowed(allowed: Boolean) {
        settings.saveRemoteSwitchAllowed(allowed)
        _state.value = _state.value.copy(remoteSwitchAllowed = allowed)
        shell.execute {
            // remoteSwitchAllowed is a construction-time policy of BackendManager: applying a
            // change to a running host means rebuilding the agent with the new policy.
            if (agent != null) {
                stopAgentInternal()
                startAgentInternal()
                main.post {
                    _state.value = _state.value.copy(
                        status = if (allowed) "已允许控制端远程切换模式（主机已重启生效）" else "已禁止控制端远程切换模式（主机已重启生效）",
                    )
                }
            }
        }
    }

    // ---- registration / pairing (REST) -------------------------------------------------------

    /** Logs in with an existing relay account and persists the `rdu_...` session token. */
    fun loginAccount(username: String, password: String) {
        val cur = _state.value
        if (cur.busy) return
        val url = RelayAddress.normalize(cur.relayUrl)
        if (url.isEmpty()) {
            _state.value = cur.copy(error = "请填写中继地址", status = "")
            return
        }
        AccountValidation.usernameError(username)?.let {
            _state.value = cur.copy(error = it, status = "")
            return
        }
        AccountValidation.passwordError(password)?.let {
            _state.value = cur.copy(error = it, status = "")
            return
        }
        _state.value = cur.copy(busy = true, status = "正在登录账号…", error = "")
        shell.execute {
            try {
                val session = AccountClient(url).login(username, password)
                accountStore.save(AccountCredentials(session.username, session.userToken))
                main.post {
                    _state.value = _state.value.copy(
                        accountLoggedIn = true,
                        accountUsername = session.username,
                        busy = false,
                        status = "已登录账号：${session.username}",
                        error = "",
                    )
                }
            } catch (e: RelayTransportException) {
                failBusy("无法连接中继：${e.message ?: "网络错误"}")
            } catch (e: ProtocolException) {
                failBusy(PhoneText.describeAccountError(e.code.wire, e.message))
            } catch (e: Exception) {
                failBusy("登录失败：${e.message ?: e.javaClass.simpleName}")
            }
        }
    }

    /** Registers a new relay account (optional invite code) and persists the session token. */
    fun registerAccount(username: String, password: String, signupCode: String = "") {
        val cur = _state.value
        if (cur.busy) return
        val url = RelayAddress.normalize(cur.relayUrl)
        if (url.isEmpty()) {
            _state.value = cur.copy(error = "请填写中继地址", status = "")
            return
        }
        AccountValidation.usernameError(username)?.let {
            _state.value = cur.copy(error = it, status = "")
            return
        }
        AccountValidation.passwordError(password)?.let {
            _state.value = cur.copy(error = it, status = "")
            return
        }
        _state.value = cur.copy(busy = true, status = "正在注册账号…", error = "")
        val code = signupCode.trim().ifEmpty { null }
        shell.execute {
            try {
                val session = AccountClient(url).register(username, password, code)
                accountStore.save(AccountCredentials(session.username, session.userToken))
                main.post {
                    _state.value = _state.value.copy(
                        accountLoggedIn = true,
                        accountUsername = session.username,
                        busy = false,
                        status = "已注册并登录账号：${session.username}",
                        error = "",
                    )
                }
            } catch (e: RelayTransportException) {
                failBusy("无法连接中继：${e.message ?: "网络错误"}")
            } catch (e: ProtocolException) {
                failBusy(PhoneText.describeAccountError(e.code.wire, e.message))
            } catch (e: Exception) {
                failBusy("注册账号失败：${e.message ?: e.javaClass.simpleName}")
            }
        }
    }

    /** Clears the local account session; the relay logout is best-effort. */
    fun logoutAccount() {
        val cur = _state.value
        if (cur.busy) return
        val account = runCatching { accountStore.load() }.getOrNull()
        runCatching { accountStore.clear() }
        _state.value = cur.copy(
            accountLoggedIn = false,
            accountUsername = "",
            status = "已退出账号",
            error = "",
        )
        val url = RelayAddress.normalize(cur.relayUrl)
        if (account != null && url.isNotEmpty()) {
            shell.execute { runCatching { AccountClient(url).logout(account.userToken) } }
        }
    }

    /** Called after a 401 on an account-authenticated request: drop the stale token. */
    private fun clearAccountForLogin(message: String) {
        runCatching { accountStore.clear() }
        _state.value = _state.value.copy(
            accountLoggedIn = false,
            accountUsername = "",
            busy = false,
            status = "",
            error = message,
        )
    }

    fun registerDevice() {
        val cur = _state.value
        if (cur.busy) return
        val url = RelayAddress.normalize(cur.relayUrl)
        if (url.isEmpty()) {
            _state.value = cur.copy(error = "请填写中继地址", status = "")
            return
        }
        val name = cur.deviceName.trim().ifEmpty { "Android Phone" }
        val secret = cur.enrollSecret.trim().ifEmpty { null }
        val account = runCatching { accountStore.load() }.getOrNull()
        if (account == null) {
            _state.value = cur.copy(error = "请先登录中继账号，再注册设备", status = "")
            return
        }
        _state.value = cur.copy(busy = true, status = "正在注册设备…", error = "")
        shell.execute {
            try {
                val client = RelayRestClient(baseUrl = url, token = null, enrollSecret = secret)
                val result = client.register(
                    name = name,
                    platform = HostPlatform.ANDROID_PHONE,
                    clientVersion = BuildConfig.VERSION_NAME,
                    accountToken = account.userToken,
                )
                tokenStore.save(DeviceCredentials(result.deviceId, result.deviceToken))
                main.post {
                    _state.value = _state.value.copy(
                        paired = true,
                        deviceId = result.deviceId,
                        busy = false,
                        controllers = emptyList(),
                        pairCode = "",
                        pairCodeRemainingMs = 0L,
                        status = "注册成功：设备 ${result.deviceId}（协议 v${result.proto}）",
                        error = "",
                    )
                    pairCodeExpiresAtLocal = 0L
                }
            } catch (e: RelayTransportException) {
                failBusy("无法连接中继：${e.message ?: "网络错误"}")
            } catch (e: ProtocolException) {
                if (e.code == ErrorCode.AUTH_REQUIRED || e.code == ErrorCode.AUTH_FAILED) {
                    main.post { clearAccountForLogin("账号登录已失效，请重新登录") }
                    return@execute
                }
                failBusy(PhoneText.describeError(e.code.wire, e.message))
            } catch (e: Exception) {
                failBusy("注册失败：${e.message ?: e.javaClass.simpleName}")
            }
        }
    }

    fun createPairingCode() {
        val cur = _state.value
        if (cur.busy) return
        val creds = tokenStore.load()
        if (!cur.paired || creds == null) {
            _state.value = cur.copy(error = "请先注册设备", status = "")
            return
        }
        val url = RelayAddress.normalize(cur.relayUrl)
        _state.value = cur.copy(busy = true, status = "正在生成配对码…", error = "")
        shell.execute {
            try {
                val client = RelayRestClient(baseUrl = url, token = creds.deviceToken, enrollSecret = null)
                val code = PairingManager(client).requestNewCode()
                val ttlS = if (code.ttlS > 0) code.ttlS else 300
                pairCodeExpiresAtLocal = SystemClock.elapsedRealtime() + ttlS * 1000L
                main.post {
                    _state.value = _state.value.copy(
                        busy = false,
                        pairCode = code.code,
                        pairCodeRemainingMs = ttlS * 1000L,
                        status = "配对码已生成（$ttlS 秒内有效），请在控制端输入或扫码",
                        error = "",
                    )
                }
            } catch (e: RelayTransportException) {
                failBusy("无法连接中继：${e.message ?: "网络错误"}")
            } catch (e: ProtocolException) {
                failBusy(PhoneText.describeError(e.code.wire, e.message))
            } catch (e: Exception) {
                failBusy("生成配对码失败：${e.message ?: e.javaClass.simpleName}")
            }
        }
    }

    fun refreshControllers(manual: Boolean = false) {
        val cur = _state.value
        if (!cur.paired) return
        val creds = tokenStore.load() ?: return
        if (!controllersBusy.compareAndSet(false, true)) return
        val url = RelayAddress.normalize(cur.relayUrl)
        shell.execute {
            try {
                val client = RelayRestClient(baseUrl = url, token = creds.deviceToken, enrollSecret = null)
                val list: List<PairedController> = client.listHostPairings()
                val mapped = list.map { ControllerUi(it.controllerId, it.name, it.platform, it.online, it.pairedAt) }
                main.post {
                    val next = _state.value.copy(controllers = mapped)
                    _state.value = if (manual) next.copy(status = "已刷新控制端列表（${mapped.size} 个）", error = "") else next
                }
            } catch (e: Exception) {
                if (manual) {
                    val msg = when (e) {
                        is RelayTransportException -> "无法连接中继：${e.message ?: "网络错误"}"
                        is ProtocolException -> PhoneText.describeError(e.code.wire, e.message)
                        else -> "刷新失败：${e.message ?: e.javaClass.simpleName}"
                    }
                    main.post { _state.value = _state.value.copy(error = msg) }
                }
            } finally {
                controllersBusy.set(false)
            }
        }
    }

    fun revokeController(controllerId: String) {
        val cur = _state.value
        if (!cur.paired) return
        val creds = tokenStore.load() ?: return
        val url = RelayAddress.normalize(cur.relayUrl)
        shell.execute {
            try {
                val client = RelayRestClient(baseUrl = url, token = creds.deviceToken, enrollSecret = null)
                client.revokePairing(controllerId)
                main.post {
                    _state.value = _state.value.copy(
                        controllers = _state.value.controllers.filterNot { it.controllerId == controllerId },
                        status = "已撤销控制端 $controllerId",
                        error = "",
                    )
                }
            } catch (e: Exception) {
                val msg = when (e) {
                    is RelayTransportException -> "无法连接中继：${e.message ?: "网络错误"}"
                    is ProtocolException -> PhoneText.describeError(e.code.wire, e.message)
                    else -> "撤销失败：${e.message ?: e.javaClass.simpleName}"
                }
                main.post { _state.value = _state.value.copy(error = msg) }
            }
        }
    }

    fun forgetDevice() {
        shell.execute {
            stopAgentInternal()
            tokenStore.clear()
            pairCodeExpiresAtLocal = 0L
            main.post {
                _state.value = _state.value.copy(
                    paired = false,
                    deviceId = "",
                    controllers = emptyList(),
                    pairCode = "",
                    pairCodeRemainingMs = 0L,
                    showPairing = true,
                    status = "已清除设备凭据",
                    error = "",
                    busy = false,
                )
            }
        }
        PhoneHostService.stop(app)
    }

    // ---- host lifecycle ----------------------------------------------------------------------

    fun startHost() {
        val cur = _state.value
        if (!cur.paired) {
            _state.value = cur.copy(error = "设备尚未注册：请先在配对页注册设备", status = "")
            return
        }
        _state.value = cur.copy(error = "", status = "")
        PhoneHostService.start(app)
    }

    fun stopHost() {
        PhoneHostService.stop(app)
    }

    /** Called by [PhoneHostService] on ACTION_START (service already promoted to foreground). */
    fun ensureAgentRunning() {
        shell.execute { startAgentInternal() }
    }

    /** Called by [PhoneHostService] on ACTION_STOP / onDestroy. Idempotent. */
    fun stopAgent() {
        shell.execute { stopAgentInternal() }
    }

    fun setMode(mode: Mode) {
        val m = manager
        val a = agent
        if (m == null || a == null) {
            pendingMode = mode
            _state.value = _state.value.copy(requestedMode = mode.wire, status = "主机未启动：模式将在下次启动时生效")
            return
        }
        shell.execute {
            val ag = agent ?: return@execute
            try {
                ag.handleBackendEvent(BackendEvent.ModeSet(mode = mode.wire, remote = false))
            } catch (e: Exception) {
                main.post { _state.value = _state.value.copy(error = "切换模式失败：${e.message ?: e.javaClass.simpleName}") }
            }
        }
    }

    // ---- MediaProjection consent -------------------------------------------------------------

    /**
     * Ask the user for screen-capture consent. Must be called on the main thread (UI button or
     * [HostAction.REQUEST_CAPTURE_CONSENT]). MainActivity observes `state.consentRequested` and
     * launches the system dialog; a notification covers the backgrounded case.
     */
    fun requestProjectionConsent() {
        if (!consentPending.compareAndSet(false, true)) return
        _state.value = _state.value.copy(
            consentRequested = true,
            status = "请在弹出的系统对话框中允许屏幕采集",
            error = "",
        )
        PhoneHostService.postConsentNotification(app)
    }

    /** MainActivity reports that the system consent dialog has been launched. */
    fun consentDialogLaunched() {
        _state.value = _state.value.copy(consentRequested = false)
    }

    /**
     * Result of the system MediaProjection consent dialog. Starts core's [ProjectionService],
     * waits for the projection session to come up, then reports ProjectionGranted/Denied to the
     * state machine (which activates the non-root backend and emits START_MEDIA_PROJECTION).
     */
    fun onProjectionConsentResult(resultCode: Int, data: Intent?) {
        shell.execute {
            val ag = agent
            if (resultCode == Activity.RESULT_OK && data != null) {
                try {
                    ProjectionService.start(app, resultCode, data)
                } catch (e: Exception) {
                    consentPending.set(false)
                    runCatching { ag?.handleBackendEvent(BackendEvent.ProjectionDenied) }
                    main.post { _state.value = _state.value.copy(error = "无法启动屏幕采集服务：${e.message ?: e.javaClass.simpleName}") }
                    return@execute
                }
                var ready = false
                for (i in 0 until 50) {
                    if (ProjectionService.session() != null) {
                        ready = true
                        break
                    }
                    try {
                        Thread.sleep(100)
                    } catch (_: InterruptedException) {
                        Thread.currentThread().interrupt()
                        break
                    }
                }
                consentPending.set(false)
                if (ready) {
                    lastProjectionReady = true
                    runCatching { ag?.handleBackendEvent(BackendEvent.ProjectionGranted) }
                    main.post { _state.value = _state.value.copy(status = "屏幕采集已授权", error = "") }
                } else {
                    runCatching { ProjectionService.stop(app) }
                    runCatching { ag?.handleBackendEvent(BackendEvent.ProjectionDenied) }
                    main.post { _state.value = _state.value.copy(error = "屏幕采集服务未就绪（可能未授予录屏权限）") }
                }
            } else {
                consentPending.set(false)
                runCatching { ag?.handleBackendEvent(BackendEvent.ProjectionDenied) }
                main.post { _state.value = _state.value.copy(status = "已取消屏幕采集授权") }
            }
        }
    }

    fun openAccessibilitySettings() {
        val intent = Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        try {
            app.startActivity(intent)
        } catch (_: Exception) {
            // Background activity start blocked: the host page still shows the a11y status and a button.
        }
        _state.value = _state.value.copy(status = "请在系统设置中启用「远程桌面注入」无障碍服务")
    }

    // ---- shell thread internals --------------------------------------------------------------

    private fun startAgentInternal() {
        if (agent != null) {
            queueSnapshot()
            return
        }
        val creds = tokenStore.load()
        if (creds == null) {
            main.post { _state.value = _state.value.copy(error = "设备尚未注册：请先在配对页注册设备", status = "") }
            PhoneHostService.stop(app)
            return
        }
        val cur = _state.value
        val url = RelayAddress.normalize(cur.relayUrl)
        if (url.isEmpty()) {
            main.post { _state.value = _state.value.copy(error = "中继地址为空：请先在配对页填写中继地址", status = "") }
            PhoneHostService.stop(app)
            return
        }
        try {
            val encoder = AndroidFrameEncoder()
            val root = RootBackend(su = ProcessSuExecutor(), encoder = encoder, audit = InMemoryAuditLog())
            val a11y = RdAccessibilityService.isEnabledInSettings(app)
            val projectionReady = ProjectionService.session() != null
            val requested = pendingMode ?: Mode.AUTO
            val mgr = BackendManager(
                platform = HostPlatform.ANDROID_PHONE,
                apiLevel = Build.VERSION.SDK_INT,
                requested = requested,
                policy = BackendPolicy(remoteSwitchAllowed = cur.remoteSwitchAllowed, probeTimeoutMs = 5000),
                a11yEnabled = a11y,
                projectionAuthorized = projectionReady,
                rootBackend = root,
                nonRootBackend = NonRootBackend(
                    platform = HostPlatform.ANDROID_PHONE,
                    apiLevel = Build.VERSION.SDK_INT,
                    capture = MediaProjectionCapture(app, encoder),
                    a11y = RdAccessibilityService.bridge(app),
                ),
            )
            pendingMode = null
            lastA11y = a11y
            lastProjectionReady = projectionReady
            lastStreamState = null
            val sched = ExecutorScheduler("rd-phone-agent")
            val ag = HostAgent(
                backend = mgr,
                transportFactory = { OkHttpTransport() },
                scheduler = sched,
                observer = buildObserver(mgr, root),
            )
            rootBackend = root
            manager = mgr
            scheduler = sched
            agent = ag
            val rest = RelayRestClient(
                baseUrl = url,
                token = creds.deviceToken,
                enrollSecret = cur.enrollSecret.trim().ifEmpty { null },
            )
            main.post {
                _state.value = _state.value.copy(
                    hostPhase = HostPhase.CONNECTING,
                    requestedMode = requested.wire,
                    error = "",
                    status = "正在启动主机…",
                )
            }
            ag.start(
                HostAgent.Config(
                    url = rest.wsUrl(),
                    deviceId = creds.deviceId,
                    token = creds.deviceToken,
                    clientName = cur.deviceName.trim().ifEmpty { "Android Phone" },
                    platform = HostPlatform.ANDROID_PHONE,
                    version = BuildConfig.VERSION_NAME,
                ),
            )
        } catch (e: Exception) {
            main.post { _state.value = _state.value.copy(error = "启动主机失败：${e.message ?: e.javaClass.simpleName}", status = "") }
            stopAgentInternal()
            PhoneHostService.stop(app)
        }
    }

    private fun stopAgentInternal() {
        val a = agent
        agent = null
        manager = null
        rootBackend = null
        pendingMode = null
        lastStreamState = null
        val s = scheduler
        scheduler = null
        runCatching { a?.stop() }
        runCatching { s?.shutdown() }
        consentPending.set(false)
        lastProjectionReady = false
        runCatching { ProjectionService.stop(app) }
        runCatching { app.stopService(Intent(app, ProjectionService::class.java)) }
        main.post {
            _state.value = _state.value.copy(
                hostPhase = HostPhase.STOPPED,
                sessionActive = false,
                sessionId = null,
                activeBackend = "none",
                rootAvailable = null,
                fallbackReason = null,
                rootFailCount = 0,
                captureBackend = "none",
                pointer = emptyList(),
                keys = emptyList(),
                keyInjection = "none",
                textInjection = "none",
                streamPreset = "",
                streamFps = 0,
                streamLongEdge = 0,
                streamActualFps = 0.0,
                streamFrameSeq = 0L,
                streamDropped = 0L,
                streamAdaptive = "none",
                consentRequested = false,
            )
        }
    }

    private fun buildObserver(mgr: BackendManager, root: RootBackend): HostAgent.Observer = object : HostAgent.Observer {
        override fun onHostAction(action: HostAction) {
            // Actions can be emitted on any thread while a lock is held: run them on the shell
            // thread, after the emitting call returns.
            shell.execute { executeAction(action) }
        }

        override fun onSession(active: Boolean, sessionId: String?) {
            if (active) lastStreamState = null
            main.post {
                _state.value = _state.value.copy(
                    status = if (active) "控制端已连接，会话进行中" else "会话已结束",
                )
            }
            queueSnapshot()
        }

        override fun onStreamState(state: StreamState) {
            lastStreamState = state
            queueSnapshot()
        }

        override fun onFatal(error: ProtocolException) {
            main.post {
                _state.value = _state.value.copy(
                    error = PhoneText.describeError(error.code.wire, error.message),
                    status = "",
                )
            }
            shell.execute { if (agent != null && manager === mgr) stopAgentInternal() }
            PhoneHostService.stop(app)
        }

        override fun onProtocolError(error: ProtocolException) {
            main.post {
                _state.value = _state.value.copy(status = "协议提示：" + PhoneText.describeError(error.code.wire, error.message))
            }
        }
    }

    /** Executes one shell-side [HostAction] on the shell thread. */
    private fun executeAction(action: HostAction) {
        val ag = agent ?: return
        when (action) {
            HostAction.PROBE_ROOT -> {
                val rb = rootBackend ?: return
                val probe: BackendProbe = try {
                    rb.probe()
                } catch (_: Exception) {
                    BackendProbe(false, FallbackReason.ROOT_NOT_GRANTED)
                }
                val reason: FallbackReason? = if (probe.available) null else (probe.reason ?: FallbackReason.ROOT_NOT_GRANTED)
                runCatching { ag.handleBackendEvent(BackendEvent.RootProbeResult(ok = probe.available, reason = reason)) }
            }
            HostAction.START_ROOT_CAPTURE, HostAction.START_MEDIA_PROJECTION -> {
                runCatching { ag.startActiveCapture() }
            }
            HostAction.REQUEST_CAPTURE_CONSENT -> {
                main.post { requestProjectionConsent() }
            }
            HostAction.PROMPT_ENABLE_ACCESSIBILITY -> {
                main.post { openAccessibilitySettings() }
            }
            HostAction.STOP_ROOT_CAPTURE,
            HostAction.RELEASE_MEDIA_PROJECTION,
            HostAction.EMIT_MODE_STATE,
            HostAction.SESSION_CLOSE -> {
                // Handled inside HostAgent.applyOutcomeLocked.
            }
        }
    }

    // ---- state snapshots ---------------------------------------------------------------------

    private fun queueSnapshot() {
        if (!snapshotQueued.compareAndSet(false, true)) return
        shell.execute {
            snapshotQueued.set(false)
            try {
                snapshotAndPost()
            } catch (_: Exception) {
                // Never let a snapshot failure kill the ticker.
            }
        }
    }

    private fun snapshotAndPost() {
        val a = agent
        val m = manager
        val now = SystemClock.elapsedRealtime()
        // Permission drift detection (the user toggled accessibility or the system stopped projection).
        val a11yNow = RdAccessibilityService.isEnabledInSettings(app)
        val projNow = ProjectionService.session() != null
        if (a != null) {
            if (a11yNow != lastA11y) {
                lastA11y = a11yNow
                runCatching { a.handleBackendEvent(BackendEvent.PermissionChanged(a11yEnabled = a11yNow)) }
            }
            if (lastProjectionReady && !projNow) {
                lastProjectionReady = false
                runCatching { a.handleBackendEvent(BackendEvent.ProjectionStopped) }
            } else if (projNow) {
                lastProjectionReady = true
            }
        }
        val snap: CoreSnapshot = if (a == null || m == null) {
            CoreSnapshot(
                hostPhase = HostPhase.STOPPED,
                sessionActive = false,
                sessionId = null,
                activeBackend = "none",
                requestedMode = (pendingMode ?: Mode.fromWire(_state.value.requestedMode) ?: Mode.AUTO).wire,
                rootAvailable = null,
                fallbackReason = null,
                rootFailCount = 0,
                remoteSwitchAllowed = _state.value.remoteSwitchAllowed,
                projectionAuthorized = projNow,
                accessibilityEnabled = a11yNow,
                captureBackend = "none",
                pointer = emptyList(),
                keys = emptyList(),
                keyInjection = "none",
                textInjection = "none",
                streamPreset = "",
                streamFps = 0,
                streamLongEdge = 0,
                streamActualFps = 0.0,
                streamFrameSeq = 0L,
                streamDropped = 0L,
                streamAdaptive = "none",
            )
        } else {
            val phase = when (a.client.state) {
                ProtocolClient.State.READY -> HostPhase.READY
                ProtocolClient.State.CONNECTING, ProtocolClient.State.HANDSHAKING -> HostPhase.CONNECTING
                ProtocolClient.State.RECONNECT_WAIT -> HostPhase.RECONNECTING
                ProtocolClient.State.CLOSED -> HostPhase.ERROR
                ProtocolClient.State.IDLE -> HostPhase.STOPPED
            }
            val caps = m.capabilities()
            val spec = a.currentStreamSpec()
            val active = a.isSessionActive()
            val ss = lastStreamState
            CoreSnapshot(
                hostPhase = phase,
                sessionActive = active,
                sessionId = a.sessionId(),
                activeBackend = m.active.wire,
                requestedMode = m.requested.wire,
                rootAvailable = m.rootAvailable,
                fallbackReason = m.fallbackReason?.wire,
                rootFailCount = m.rootFailCount,
                remoteSwitchAllowed = m.remoteSwitchAllowed,
                projectionAuthorized = projNow,
                accessibilityEnabled = a11yNow,
                captureBackend = caps.capture.backend,
                pointer = caps.input.pointer,
                keys = caps.input.keys,
                keyInjection = caps.input.keyInjection,
                textInjection = caps.input.text,
                streamPreset = spec.preset,
                streamFps = spec.fps,
                streamLongEdge = spec.longEdge,
                streamActualFps = if (active) (ss?.actualFps ?: 0.0) else 0.0,
                streamFrameSeq = if (active) (ss?.frameSeq ?: 0L) else 0L,
                streamDropped = if (active) (ss?.dropped ?: 0L) else 0L,
                streamAdaptive = if (active) (ss?.adaptive ?: "none") else "none",
            )
        }
        main.post { applySnapshot(snap) }
    }

    private fun applySnapshot(snap: CoreSnapshot) {
        val before = _state.value
        val remaining = if (before.pairCode.isEmpty()) 0L else (pairCodeExpiresAtLocal - SystemClock.elapsedRealtime()).coerceAtLeast(0L)
        val next = snap.applyTo(before).copy(pairCodeRemainingMs = remaining)
        if (next != before) _state.value = next
        if (next.hostPhase != before.hostPhase || next.sessionActive != before.sessionActive || next.activeBackend != before.activeBackend) {
            updateHostNotification(next)
        }
    }

    private fun updateHostNotification(s: PhoneUiState) {
        if (s.hostPhase == HostPhase.STOPPED) return
        val text = PhoneText.describePhase(s.hostPhase, s.sessionActive) + " · " + PhoneText.describeBackendShort(s.activeBackend)
        PhoneHostService.updateStatus(app, "远程桌面主机", text)
    }

    private fun failBusy(message: String) {
        main.post { _state.value = _state.value.copy(busy = false, status = "", error = message) }
    }

    /** Core-derived slice of [PhoneUiState]; merged on the main thread so UI-only fields never race. */
    private data class CoreSnapshot(
        val hostPhase: HostPhase,
        val sessionActive: Boolean,
        val sessionId: String?,
        val activeBackend: String,
        val requestedMode: String,
        val rootAvailable: Boolean?,
        val fallbackReason: String?,
        val rootFailCount: Int,
        val remoteSwitchAllowed: Boolean,
        val projectionAuthorized: Boolean,
        val accessibilityEnabled: Boolean,
        val captureBackend: String,
        val pointer: List<String>,
        val keys: List<String>,
        val keyInjection: String,
        val textInjection: String,
        val streamPreset: String,
        val streamFps: Int,
        val streamLongEdge: Int,
        val streamActualFps: Double,
        val streamFrameSeq: Long,
        val streamDropped: Long,
        val streamAdaptive: String,
    ) {
        fun applyTo(s: PhoneUiState): PhoneUiState = s.copy(
            hostPhase = hostPhase,
            sessionActive = sessionActive,
            sessionId = sessionId,
            activeBackend = activeBackend,
            requestedMode = requestedMode,
            rootAvailable = rootAvailable,
            fallbackReason = fallbackReason,
            rootFailCount = rootFailCount,
            remoteSwitchAllowed = remoteSwitchAllowed,
            projectionAuthorized = projectionAuthorized,
            accessibilityEnabled = accessibilityEnabled,
            captureBackend = captureBackend,
            pointer = pointer,
            keys = keys,
            keyInjection = keyInjection,
            textInjection = textInjection,
            streamPreset = streamPreset,
            streamFps = streamFps,
            streamLongEdge = streamLongEdge,
            streamActualFps = streamActualFps,
            streamFrameSeq = streamFrameSeq,
            streamDropped = streamDropped,
            streamAdaptive = streamAdaptive,
        )
    }

    companion object {
        private const val TICK_MS = 600L
    }
}
