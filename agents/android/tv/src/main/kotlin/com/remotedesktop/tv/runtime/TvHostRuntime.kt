package com.remotedesktop.tv.runtime

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import com.remotedesktop.core.backend.BackendEvent
import com.remotedesktop.core.backend.BackendManager
import com.remotedesktop.core.backend.BackendPolicy
import com.remotedesktop.core.backend.HostAction
import com.remotedesktop.core.controller.EncryptedAccountCredentialStore
import com.remotedesktop.core.host.HostAgent
import com.remotedesktop.core.nonroot.AccessibilityBridge
import com.remotedesktop.core.nonroot.AndroidFrameEncoder
import com.remotedesktop.core.nonroot.MediaProjectionCapture
import com.remotedesktop.core.nonroot.NonRootBackend
import com.remotedesktop.core.nonroot.ProjectionService
import com.remotedesktop.core.pairing.PairingManager
import com.remotedesktop.core.pairing.RelayRestClient
import com.remotedesktop.core.pairing.RelayTransportException
import com.remotedesktop.core.protocol.BackendKind
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.FallbackReason
import com.remotedesktop.core.protocol.HostPlatform
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.StreamState
import com.remotedesktop.core.root.ProcessSuExecutor
import com.remotedesktop.core.root.RootBackend
import com.remotedesktop.core.store.DeviceCredentials
import com.remotedesktop.core.store.EncryptedTokenStore
import com.remotedesktop.core.ws.ExecutorScheduler
import com.remotedesktop.core.ws.OkHttpTransport
import com.remotedesktop.tv.accessibility.TvAccessibilityService
import com.remotedesktop.tv.ui.HostPhase
import com.remotedesktop.tv.ui.TvUiModel
import com.remotedesktop.tv.ui.TvUiState
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException

/**
 * Process-wide TV host runtime owned by [com.remotedesktop.tv.TvHostService] and observed by
 * [com.remotedesktop.tv.TvMainActivity].
 *
 * It wires the shared core's pieces into the TV shell (ARCHITECTURE §5.4, docs/spikes/tv.md §6):
 *  - [BackendManager] with platform ANDROID_TV, requested AUTO, and two backends:
 *      root      = core [RootBackend] (`su -c` whitelist: id / screencap -p / input keyevent …)
 *      non-root  = core [NonRootBackend] with MediaProjection capture + [TvAccessibilityService]
 *  - [HostAgent] for the relay WebSocket (role=host) + session/stream handling
 *  - [PairingManager] for the 6-digit pairing code shown on the TV screen
 *
 * Threading: every HostAgent/BackendManager call runs on a single "rd-tv-actions" executor
 * (observer callbacks post there), blocking shell/network work (root probe, consent, pairing
 * REST calls) runs on "rd-tv-io", and UI state is published to [TvMainActivity] on the main
 * thread.
 */
object TvHostRuntime {
    private const val TAG = "RdTvRuntime"

    const val ACTION_REQUEST_CONSENT = "com.remotedesktop.tv.action.REQUEST_CONSENT"
    const val ACTION_SHOW_A11Y_HINT = "com.remotedesktop.tv.action.SHOW_A11Y_HINT"

    private val main = Handler(Looper.getMainLooper())
    private val listeners = CopyOnWriteArrayList<(TvUiState) -> Unit>()
    private val stateLock = Any()

    @Volatile
    private var state = TvUiState()

    @Volatile
    private var appCtx: Context? = null

    @Volatile
    private var endpoint: String = ""

    @Volatile
    private var deviceName: String = "Android TV"

    @Volatile
    private var deviceVersion: String = "0.1.0"

    @Volatile
    private var generation: Int = 0

    private var agent: HostAgent? = null
    private var manager: BackendManager? = null
    private var pairing: PairingManager? = null
    private var rest: RelayRestClient? = null
    private var rootBackendRef: RootBackend? = null
    private var a11yBridge: AccessibilityBridge? = null
    private var scheduler: ExecutorScheduler? = null
    private var captureExecutor: ExecutorService? = null
    private var actionExecutor: ExecutorService? = null
    private var ioExecutor: ExecutorService? = null
    private var pollTask: Runnable? = null

    @Volatile
    private var lastA11y = false

    @Volatile
    private var lastProjection = false

    private val consentLock = Any()
    private var lastConsentAt = 0L

    fun state(): TvUiState = state

    fun addListener(listener: (TvUiState) -> Unit) {
        listeners.add(listener)
        listener(state)
    }

    fun removeListener(listener: (TvUiState) -> Unit) {
        listeners.remove(listener)
    }

    private fun publish(transform: (TvUiState) -> TvUiState) {
        val next = synchronized(stateLock) { transform(state).also { state = it } }
        main.post { for (l in listeners) l(next) }
    }

    private fun uiExecutor(): ExecutorService = Executors.newSingleThreadExecutor { r ->
        Thread(r, "rd-tv-actions").apply { isDaemon = true }
    }

    // ---------------------------------------------------------------------------------------
    // Start / stop
    // ---------------------------------------------------------------------------------------

    /**
     * Starts (or restarts) the host for [relayUrl]: registers this TV once (token persisted via
     * EncryptedTokenStore), builds the core stack and connects to the relay WebSocket.
     */
    @Synchronized
    fun start(context: Context, relayUrl: String, name: String, version: String) {
        val normalized = TvUiModel.normalizeRelayUrl(relayUrl)
        if (normalized == null) {
            val msg = "中继地址无效：$relayUrl"
            publish { it.copy(phase = HostPhase.ERROR, statusLine = msg, lastError = msg) }
            return
        }
        appCtx = context.applicationContext
        if (agent != null || ioExecutor != null) stopInternal()
        endpoint = normalized
        deviceName = name
        deviceVersion = version
        val gen = ++generation
        val io = Executors.newSingleThreadExecutor { r -> Thread(r, "rd-tv-io").apply { isDaemon = true } }
        ioExecutor = io
        publish {
            it.copy(
                relayUrl = normalized,
                phase = HostPhase.CONNECTING,
                statusLine = "正在连接中继并注册设备…",
                lastError = null,
                pairingCode = null,
                pairingRemainingS = 0,
                sessionActive = false,
                a11yEnabled = false,
                projectionAuthorized = false,
            )
        }
        io.execute { bootstrap(gen) }
    }

    /** Stops the host, closes any session and releases both capture backends. Idempotent. */
    @Synchronized
    fun stop() {
        stopInternal()
    }

    private fun stopInternal() {
        generation++
        stopPolling()
        val ag = agent
        val mgr = manager
        val sched = scheduler
        val capEx = captureExecutor
        val actEx = actionExecutor
        val io = ioExecutor
        agent = null
        manager = null
        pairing = null
        rest = null
        rootBackendRef = null
        a11yBridge = null
        scheduler = null
        captureExecutor = null
        actionExecutor = null
        ioExecutor = null
        try {
            ag?.stop()
        } catch (e: Exception) {
            Log.w(TAG, "agent stop failed", e)
        }
        try {
            mgr?.stopBackend(BackendKind.ROOT)
        } catch (_: Exception) {
        }
        try {
            mgr?.stopBackend(BackendKind.NONROOT)
        } catch (_: Exception) {
        }
        try {
            sched?.shutdown()
        } catch (_: Exception) {
        }
        capEx?.shutdownNow()
        actEx?.shutdownNow()
        io?.shutdownNow()
        lastA11y = false
        lastProjection = false
        publish {
            it.copy(
                phase = HostPhase.IDLE,
                statusLine = "未托管",
                lastError = null,
                requested = Mode.AUTO,
                active = BackendKind.NONE,
                rootAvailable = null,
                fallbackReason = null,
                captureBackend = "none",
                maxFps = 0,
                maxLongEdge = 0,
                pointerKinds = emptyList(),
                keys = emptyList(),
                keyInjection = "none",
                textInjection = "none",
                a11yEnabled = false,
                projectionAuthorized = false,
                sessionActive = false,
                pairingCode = null,
                pairingRemainingS = 0,
            )
        }
    }

    private fun bootstrap(gen: Int) {
        val ctx = appCtx ?: return
        try {
            // 1. Credentials: reuse the persisted device token, register only on first launch.
            val store = EncryptedTokenStore(ctx)
            var creds = store.load()
            if (creds == null) {
                val account = runCatching { EncryptedAccountCredentialStore(ctx).load() }.getOrNull()
                if (account == null) {
                    if (gen != generation) return
                    val msg = "请先登录中继账号后再开始托管（可在控制端模式或首页「账号登录」中登录）"
                    publish { it.copy(phase = HostPhase.ERROR, statusLine = msg, lastError = msg) }
                    return
                }
                val reg = RelayRestClient(baseUrl = endpoint).register(
                    deviceName,
                    HostPlatform.ANDROID_TV,
                    deviceVersion,
                    accountToken = account.userToken,
                )
                creds = DeviceCredentials(reg.deviceId, reg.deviceToken)
                store.save(creds)
            }
            if (gen != generation) return

            // 2. Backends + manager (platform ANDROID_TV, AUTO = root first, then non-root).
            val restClient = RelayRestClient(baseUrl = endpoint, token = creds.deviceToken)
            val encoder = AndroidFrameEncoder()
            val capture = MediaProjectionCapture(ctx, encoder)
            val root = RootBackend(su = ProcessSuExecutor(), encoder = encoder)
            val bridge = TvAccessibilityService.bridge(ctx)
            val a11y = bridge.isEnabled()
            val proj = ProjectionService.session() != null
            val mgr = BackendManager(
                platform = HostPlatform.ANDROID_TV,
                apiLevel = Build.VERSION.SDK_INT,
                requested = Mode.AUTO,
                policy = BackendPolicy(remoteSwitchAllowed = true),
                a11yEnabled = a11y,
                projectionAuthorized = proj,
                rootBackend = root,
                nonRootBackend = NonRootBackend(HostPlatform.ANDROID_TV, Build.VERSION.SDK_INT, capture, bridge),
            )

            // 3. Executors, observer, HostAgent.
            val actionEx = uiExecutor()
            val captureEx = Executors.newSingleThreadExecutor { r -> Thread(r, "rd-tv-capture").apply { isDaemon = true } }
            val sched = ExecutorScheduler("rd-tv-client")
            val observer = object : HostAgent.Observer {
                override fun onHostAction(action: HostAction) {
                    try {
                        actionEx.execute {
                            try {
                                handleHostAction(action)
                            } catch (e: Exception) {
                                Log.w(TAG, "host action $action failed", e)
                            }
                        }
                    } catch (_: RejectedExecutionException) {
                    }
                }

                override fun onSession(active: Boolean, sessionId: String?) {
                    publish {
                        it.copy(
                            sessionActive = active,
                            statusLine = if (active) "控制端已连接（会话 ${sessionId ?: "-"}）" else "控制端已断开，等待再次连接或重新配对",
                        )
                    }
                }

                override fun onStreamState(state: StreamState) {
                    // Stream presets are negotiated by HostAgent; the TV screen only shows capabilities.
                }

                override fun onFatal(error: ProtocolException) {
                    val msg = fatalMessage(error)
                    publish { it.copy(phase = HostPhase.ERROR, statusLine = msg, lastError = msg) }
                }

                override fun onProtocolError(error: ProtocolException) {
                    Log.w(TAG, "protocol error: ${error.code.wire} ${error.message ?: ""}")
                }
            }
            val hostAgent = HostAgent(
                backend = mgr,
                transportFactory = { OkHttpTransport() },
                scheduler = sched,
                clock = { System.currentTimeMillis() },
                captureExecutor = captureEx,
                observer = observer,
            )

            synchronized(this) {
                if (gen != generation) {
                    sched.shutdown()
                    actionEx.shutdownNow()
                    captureEx.shutdownNow()
                    return
                }
                agent = hostAgent
                manager = mgr
                rest = restClient
                pairing = PairingManager(restClient)
                rootBackendRef = root
                a11yBridge = bridge
                scheduler = sched
                captureExecutor = captureEx
                actionExecutor = actionEx
                lastA11y = a11y
                lastProjection = proj
            }

            publish {
                it.copy(
                    phase = HostPhase.HOSTING,
                    statusLine = "已连接中继（$endpoint），正在解析采集后端…",
                    requested = Mode.AUTO,
                    a11yEnabled = a11y,
                    projectionAuthorized = proj,
                )
            }
            // Startup emits PROBE_ROOT (AUTO) or REQUEST_CAPTURE_CONSENT (NONROOT); the observer
            // posts those actions to the action executor.
            hostAgent.start(
                HostAgent.Config(
                    url = restClient.wsUrl(),
                    deviceId = creds.deviceId,
                    token = creds.deviceToken,
                    clientName = deviceName,
                    platform = HostPlatform.ANDROID_TV,
                    version = deviceVersion,
                ),
            )
            startPolling(gen)
        } catch (e: ProtocolException) {
            if (gen != generation) return
            val msg = if (e.code == ErrorCode.AUTH_REQUIRED || e.code == ErrorCode.AUTH_FAILED) {
                appCtx?.let { ctx -> runCatching { EncryptedAccountCredentialStore(ctx).clear() } }
                "账号登录已失效，请重新登录中继账号后再开始托管"
            } else if (e.code == ErrorCode.FORBIDDEN) {
                "中继拒绝了注册请求（FORBIDDEN）：${e.message ?: "权限不足"}"
            } else {
                "协议错误 ${e.code.wire}：${e.message ?: ""}"
            }
            publish { it.copy(phase = HostPhase.ERROR, statusLine = msg, lastError = msg) }
        } catch (e: RelayTransportException) {
            if (gen != generation) return
            val msg = "无法连接中继 $endpoint：${e.message ?: "网络不可达"}"
            publish { it.copy(phase = HostPhase.ERROR, statusLine = msg, lastError = msg) }
        } catch (e: Exception) {
            if (gen != generation) return
            Log.w(TAG, "bootstrap failed", e)
            val msg = "启动失败：${e.javaClass.simpleName}: ${e.message ?: ""}"
            publish { it.copy(phase = HostPhase.ERROR, statusLine = msg, lastError = msg) }
        }
    }

    private fun fatalMessage(error: ProtocolException): String {
        return if (error.code == ErrorCode.AUTH_FAILED) {
            "中继拒绝了设备令牌（AUTH_FAILED）。清除本应用数据后重新打开可重新注册设备。"
        } else {
            "连接已终止（${error.code.wire}）：${error.message ?: "协议错误"}"
        }
    }

    // ---------------------------------------------------------------------------------------
    // HostAction handling (always on the action executor)
    // ---------------------------------------------------------------------------------------

    private fun handleHostAction(action: HostAction) {
        val ag = agent
        val mgr = manager
        when (action) {
            HostAction.PROBE_ROOT -> {
                val root = rootBackendRef
                val io = ioExecutor
                if (root == null || io == null) return
                try {
                    io.execute {
                        val probe = try {
                            root.probe()
                        } catch (e: Exception) {
                            Log.w(TAG, "root probe failed", e)
                            null
                        }
                        val ok = probe?.available == true
                        val reason = if (ok) null else (probe?.reason ?: FallbackReason.ROOT_UNSUPPORTED)
                        val ex = actionExecutor
                        try {
                            ex?.execute {
                                agent?.handleBackendEvent(BackendEvent.RootProbeResult(ok, reason))
                                publishState()
                            }
                        } catch (_: RejectedExecutionException) {
                        }
                    }
                } catch (_: RejectedExecutionException) {
                }
                return
            }
            HostAction.START_ROOT_CAPTURE -> {
                ag?.startActiveCapture()
            }
            HostAction.START_MEDIA_PROJECTION -> {
                if (ProjectionService.session() == null) {
                    requestConsentFromUi()
                } else {
                    ag?.startActiveCapture()
                }
            }
            HostAction.REQUEST_CAPTURE_CONSENT -> requestConsentFromUi()
            HostAction.PROMPT_ENABLE_ACCESSIBILITY -> {
                val ctx = appCtx
                if (ctx != null) ctx.sendBroadcast(Intent(ACTION_SHOW_A11Y_HINT).setPackage(ctx.packageName))
            }
            // STOP_ROOT_CAPTURE / RELEASE_MEDIA_PROJECTION are executed inside
            // HostAgent.applyOutcomeLocked; EMIT_MODE_STATE / SESSION_CLOSE are wire effects.
            HostAction.STOP_ROOT_CAPTURE, HostAction.RELEASE_MEDIA_PROJECTION, HostAction.EMIT_MODE_STATE, HostAction.SESSION_CLOSE -> Unit
        }
        if (mgr != null) publishState()
    }

    private fun requestConsentFromUi() {
        val ctx = appCtx ?: return
        val now = System.currentTimeMillis()
        synchronized(consentLock) {
            if (now - lastConsentAt < 2500L) return
            lastConsentAt = now
        }
        ctx.sendBroadcast(Intent(ACTION_REQUEST_CONSENT).setPackage(ctx.packageName))
    }

    /**
     * Called by the activity with the MediaProjection consent result. Starts the core
     * [ProjectionService], waits briefly for its session, then routes ProjectionGranted /
     * ProjectionDenied into the state machine.
     */
    fun onProjectionConsent(resultCode: Int, data: Intent?) {
        val ctx = appCtx ?: return
        if (resultCode != Activity.RESULT_OK || data == null) {
            try {
                actionExecutor?.execute {
                    lastProjection = false
                    agent?.handleBackendEvent(BackendEvent.ProjectionDenied)
                    publishState()
                }
            } catch (_: RejectedExecutionException) {
            }
            return
        }
        val io = ioExecutor
        if (io == null) return
        try {
            io.execute {
                try {
                    ProjectionService.start(ctx, resultCode, data)
                    var ready = false
                    val deadline = System.currentTimeMillis() + 3000L
                    while (System.currentTimeMillis() < deadline) {
                        if (ProjectionService.session() != null) {
                            ready = true
                            break
                        }
                        try {
                            Thread.sleep(100L)
                        } catch (_: InterruptedException) {
                            break
                        }
                    }
                    val ex = actionExecutor
                    try {
                        ex?.execute {
                            if (ready) {
                                lastProjection = true
                                agent?.handleBackendEvent(BackendEvent.ProjectionGranted)
                            } else {
                                agent?.handleBackendEvent(BackendEvent.ProjectionDenied)
                            }
                            publishState()
                        }
                    } catch (_: RejectedExecutionException) {
                    }
                } catch (e: Exception) {
                    Log.w(TAG, "projection start failed", e)
                    try {
                        actionExecutor?.execute {
                            agent?.handleBackendEvent(BackendEvent.ProjectionDenied)
                            publishState()
                        }
                    } catch (_: RejectedExecutionException) {
                    }
                }
            }
        } catch (_: RejectedExecutionException) {
        }
    }

    // ---------------------------------------------------------------------------------------
    // UI-triggered operations
    // ---------------------------------------------------------------------------------------

    /** Local mode switch (auto → root → nonroot). Always permitted locally, even when the relay
     *  policy sets remote_switch_allowed=false (that flag only gates `mode.set` from controllers). */
    fun setMode(mode: Mode) {
        val ex = actionExecutor ?: return
        try {
            ex.execute {
                agent?.handleBackendEvent(BackendEvent.ModeSet(mode.wire, remote = false))
                publishState()
            }
        } catch (_: RejectedExecutionException) {
        }
    }

    fun cycleMode() {
        setMode(TvUiModel.nextMode(state.requested))
    }

    /** Re-checks accessibility + projection authorization immediately (after returning from settings). */
    fun recheckPermissions() {
        val ex = actionExecutor ?: return
        try {
            ex.execute {
                tick()
                publishState()
            }
        } catch (_: RejectedExecutionException) {
        }
    }

    fun requestNewPairingCode() {
        val io = ioExecutor ?: return
        val pm = pairing ?: return
        try {
            io.execute {
                try {
                    val code = pm.requestNewCode()
                    val remaining = ((code.expiresAt - System.currentTimeMillis()).coerceAtLeast(0L) / 1000L).toInt()
                    publish { it.copy(pairingCode = code.code, pairingRemainingS = remaining, lastError = null) }
                } catch (e: ProtocolException) {
                    val msg = "生成配对码失败（${e.code.wire}）：${e.message ?: ""}"
                    publish { it.copy(statusLine = msg, lastError = msg) }
                } catch (e: Exception) {
                    val msg = "生成配对码失败：${e.message ?: e.javaClass.simpleName}"
                    publish { it.copy(statusLine = msg, lastError = msg) }
                }
            }
        } catch (_: RejectedExecutionException) {
        }
    }

    fun revokeAllControllers() {
        val io = ioExecutor ?: return
        val pm = pairing ?: return
        try {
            io.execute {
                try {
                    val list = pm.listControllers()
                    var revoked = 0
                    for (c in list) {
                        if (pm.revokeController(c.controllerId)) revoked++
                    }
                    val msg = if (list.isEmpty()) "暂无已配对的控制端" else "已撤销 $revoked 个已配对控制端"
                    publish { it.copy(statusLine = msg, lastError = null) }
                } catch (e: ProtocolException) {
                    publish { it.copy(statusLine = "撤销失败（${e.code.wire}）：${e.message ?: ""}") }
                } catch (e: Exception) {
                    publish { it.copy(statusLine = "撤销失败：${e.message ?: e.javaClass.simpleName}") }
                }
            }
        } catch (_: RejectedExecutionException) {
        }
    }

    // ---------------------------------------------------------------------------------------
    // Permission polling + state projection
    // ---------------------------------------------------------------------------------------

    private fun startPolling(gen: Int) {
        stopPolling()
        val task = object : Runnable {
            override fun run() {
                if (gen != generation) return
                val ex = actionExecutor
                if (ex != null) {
                    try {
                        ex.execute { tick() }
                    } catch (_: RejectedExecutionException) {
                    }
                }
                if (gen == generation) main.postDelayed(this, 1000L)
            }
        }
        pollTask = task
        main.postDelayed(task, 1000L)
    }

    private fun stopPolling() {
        pollTask?.let { main.removeCallbacks(it) }
        pollTask = null
    }

    /** Runs on the action executor once per second: detects permission changes + code expiry. */
    private fun tick() {
        val ag = agent ?: return
        val bridge = a11yBridge ?: return
        val a11y = try {
            bridge.isEnabled()
        } catch (_: Exception) {
            false
        }
        val proj = ProjectionService.session() != null
        if (a11y != lastA11y || proj != lastProjection) {
            lastA11y = a11y
            lastProjection = proj
            try {
                ag.handleBackendEvent(BackendEvent.PermissionChanged(projectionAuthorized = proj, a11yEnabled = a11y))
            } catch (e: Exception) {
                Log.w(TAG, "permission event failed", e)
            }
        }
        val pm = pairing
        val code = try {
            pm?.currentCode()
        } catch (_: Exception) {
            null
        }
        val remaining = if (code != null) {
            (((try {
                pm?.remainingMs()
            } catch (_: Exception) {
                0L
            } ?: 0L) + 999L) / 1000L).toInt()
        } else {
            0
        }
        val cur = state
        if (cur.pairingCode != code?.code || cur.pairingRemainingS != remaining || cur.a11yEnabled != a11y ||
            cur.projectionAuthorized != proj || cur.sessionActive != ag.isSessionActive()
        ) {
            publishState()
        }
    }

    /** Projects BackendManager/HostAgent/PairingManager into [TvUiState]. Action executor only. */
    private fun publishState() {
        val mgr = manager ?: return
        val caps = mgr.capabilities()
        val ag = agent
        val pm = pairing
        val code = try {
            pm?.currentCode()
        } catch (_: Exception) {
            null
        }
        val remaining = if (code != null) {
            (((try {
                pm?.remainingMs()
            } catch (_: Exception) {
                0L
            } ?: 0L) + 999L) / 1000L).toInt()
        } else {
            0
        }
        val a11y = try {
            a11yBridge?.isEnabled() ?: false
        } catch (_: Exception) {
            false
        }
        val proj = ProjectionService.session() != null
        val sessionActive = ag?.isSessionActive() ?: false
        publish {
            it.copy(
                requested = mgr.requested,
                active = mgr.active,
                rootAvailable = mgr.rootAvailable,
                fallbackReason = mgr.fallbackReason,
                captureBackend = caps.capture.backend,
                maxFps = caps.capture.maxFps,
                maxLongEdge = caps.capture.maxLongEdge,
                pointerKinds = caps.input.pointer,
                keys = caps.input.keys,
                keyInjection = caps.input.keyInjection,
                textInjection = caps.input.text,
                remoteSwitchAllowed = mgr.remoteSwitchAllowed,
                a11yEnabled = a11y,
                projectionAuthorized = proj,
                sessionActive = sessionActive,
                pairingCode = code?.code,
                pairingRemainingS = remaining,
            )
        }
    }
}
