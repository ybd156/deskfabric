package com.remotedesktop.phone.ui

import android.content.res.ColorStateList
import android.graphics.BitmapFactory
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import com.remotedesktop.core.controller.AccountClient
import com.remotedesktop.core.controller.AccountCredentials
import com.remotedesktop.core.controller.AccountValidation
import com.remotedesktop.core.controller.ControllerClient
import com.remotedesktop.core.controller.ControllerCredentials
import com.remotedesktop.core.controller.ControllerFrame
import com.remotedesktop.core.controller.ControllerHost
import com.remotedesktop.core.controller.ControllerHosts
import com.remotedesktop.core.controller.ControllerInput
import com.remotedesktop.core.controller.ControllerPlatform
import com.remotedesktop.core.controller.ControllerRestClient
import com.remotedesktop.core.controller.ControllerSessionBinder
import com.remotedesktop.core.controller.ControllerSnapshot
import com.remotedesktop.core.controller.ControllerStage
import com.remotedesktop.core.controller.EncryptedControllerCredentialStore
import com.remotedesktop.core.controller.EncryptedAccountCredentialStore
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.StreamOption
import com.remotedesktop.core.protocol.StreamOptions
import com.remotedesktop.core.protocol.StreamSpec
import com.remotedesktop.phone.BuildConfig
import com.remotedesktop.phone.ControllerGesture
import com.remotedesktop.phone.RemoteControlUi
import com.remotedesktop.phone.PhoneSettings
import com.remotedesktop.phone.R
import com.remotedesktop.phone.RelayAddress
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Native controller screen for the phone: claim a pairing code, list paired hosts, connect and
 * drive the remote desktop with touch (tap / drag / swipe-scroll), on-screen keys and text.
 *
 * All UI is built programmatically (the phone module keeps a fixed set of 4 layout XML files);
 * pure gesture / aspect-fit logic lives in [RemoteControlUi] and is unit-tested on the JVM.
 * Wire work is delegated to the shared core [ControllerClient] / [ControllerRestClient].
 */
class ControllerActivity : AppCompatActivity() {

    private lateinit var settings: PhoneSettings
    private lateinit var credentialStore: EncryptedControllerCredentialStore
    private lateinit var accountStore: EncryptedAccountCredentialStore

    private var account: AccountCredentials? = null
    private var credentials: ControllerCredentials? = null
    private var restClient: ControllerRestClient? = null
    private var client: ControllerClient? = null
    private var controllerName: String = "Android 控制器"
    private var hosts: List<ControllerHost> = emptyList()
    private var activeHostId: String? = null
    private var selectedPreset: Preset = Preset.BALANCED
    private var selectedFps: Int = StreamOptions.FOLLOW_PRESET
    private var selectedQuality: Int = StreamOptions.FOLLOW_PRESET
    private var selectedBitrateKbps: Int = StreamOptions.FOLLOW_PRESET
    private var renderedHostsSignature: String? = null
    private var busy = false
    private var refreshing = false
    private var registerMode = false
    private var lastSnapshot: ControllerSnapshot = ControllerSnapshot()
    private val mainHandler = Handler(Looper.getMainLooper())
    private val refreshTick = object : Runnable {
        override fun run() {
            if (account != null && !isFinishing && !isDestroyed) {
                refreshHosts(manual = false)
                mainHandler.postDelayed(this, REFRESH_INTERVAL_MS)
            }
        }
    }

    // Frame state shared with the touch listener.
    private val frameInFlight = AtomicBoolean(false)
    @Volatile
    private var frameWidth = 0
    @Volatile
    private var frameHeight = 0
    private var downX = 0f
    private var downY = 0f
    private var downAt = 0L

    private val keyButtons = ArrayList<Pair<Button, String>>()
    private val presetButtons = LinkedHashMap<Preset, Button>()
    private val fpsButtons = LinkedHashMap<StreamOption, Button>()
    private val qualityButtons = LinkedHashMap<StreamOption, Button>()
    private val bitrateButtons = LinkedHashMap<StreamOption, Button>()

    private lateinit var loginRoot: View
    private lateinit var mainRoot: View
    private lateinit var tvStatus: TextView
    private lateinit var tvError: TextView
    private lateinit var tvLoginError: TextView
    private lateinit var pairingScroll: ScrollView
    private lateinit var tvAccount: TextView
    private lateinit var etUsername: EditText
    private lateinit var etPassword: EditText
    private lateinit var etSignupCode: EditText
    private lateinit var btnModeLogin: Button
    private lateinit var btnModeRegister: Button
    private lateinit var btnSubmit: Button
    private lateinit var btnLogout: Button
    private lateinit var tvHint: TextView
    private lateinit var etRelay: EditText
    private lateinit var etCode: EditText
    private lateinit var etName: EditText
    private lateinit var btnClaim: Button
    private lateinit var btnRefresh: Button
    private lateinit var btnForget: Button
    private lateinit var hostsBox: LinearLayout
    private lateinit var tvHostsEmpty: TextView
    private lateinit var screenBox: FrameLayout
    private lateinit var ivScreen: ImageView
    private lateinit var etText: EditText
    private lateinit var btnSendText: Button

    private val listener = object : ControllerClient.Listener {
        override fun onState(state: ControllerSnapshot) = onSnapshot(state)

        override fun onFrame(frame: ControllerFrame) = onFrameReceived(frame)

        override fun onError(code: String?, message: String) {
            runOnUiThread { showError("错误 ${code ?: ""}：$message") }
        }
    }

    // ---- lifecycle ---------------------------------------------------------------------------

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        settings = PhoneSettings(this)
        credentialStore = EncryptedControllerCredentialStore(this)
        accountStore = EncryptedAccountCredentialStore(this)
        account = runCatching { accountStore.load() }.getOrNull()
        credentials = runCatching { credentialStore.load() }.getOrNull()
        val saved = settings.load()
        controllerName = Build.MODEL?.trim().takeUnless { it.isNullOrEmpty() } ?: "Android 控制器"

        setContentView(buildUi(saved.relayUrl))
        bindUi()
        renderAccountUi()

        if (account == null) {
            renderHosts()
        } else {
            ensureRest()
            showStatus(if (credentials != null) "正在刷新我的设备…" else "正在绑定账号控制端…")
            refreshHosts(manual = true)
        }
    }

    override fun onResume() {
        super.onResume()
        mainHandler.removeCallbacks(refreshTick)
        if (account != null) mainHandler.postDelayed(refreshTick, REFRESH_INTERVAL_MS)
    }

    override fun onPause() {
        mainHandler.removeCallbacks(refreshTick)
        super.onPause()
    }

    override fun onDestroy() {
        mainHandler.removeCallbacks(refreshTick)
        disconnectClient()
        super.onDestroy()
    }

    // ---- UI construction ---------------------------------------------------------------------

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density + 0.5f).toInt()

    private fun color(id: Int): Int = ContextCompat.getColor(this, id)

    private fun buildUi(initialRelay: String): View {
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(color(R.color.rd_bg))
            setPadding(dp(16), dp(12), dp(16), dp(8))
        }

        // ===== Logged-out screen: pure login / register form (no post-login chrome) ==========
        val loginScroll = ScrollView(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT,
            )
            isFillViewport = true
        }
        val loginBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(4), dp(32), dp(4), dp(16))
        }
        loginScroll.addView(loginBox)
        loginRoot = loginScroll
        root.addView(loginRoot)

        loginBox.addView(TextView(this).apply {
            text = "登录控制端"
            textSize = 24f
            setTextColor(color(R.color.rd_text))
            setTypeface(typeface, android.graphics.Typeface.BOLD)
        })
        loginBox.addView(TextView(this).apply {
            text = "登录同一账号即可看到该账号下的所有主机，也可以用配对码添加其他设备。"
            textSize = 13f
            setTextColor(color(R.color.rd_text_dim))
            setPadding(0, dp(4), 0, dp(12))
        })
        val modeRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        btnModeLogin = actionButton("登录") { onModeSelected(false) }
        btnModeLogin.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        btnModeRegister = actionButton("注册") { onModeSelected(true) }
        btnModeRegister.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        modeRow.addView(btnModeLogin)
        modeRow.addView(btnModeRegister)
        loginBox.addView(modeRow)

        etUsername = EditText(this).apply {
            hint = getString(R.string.controller_account_hint_username)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
            setSingleLine(true)
        }
        loginBox.addView(etUsername)
        etPassword = EditText(this).apply {
            hint = getString(R.string.controller_account_hint_password)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            setSingleLine(true)
        }
        loginBox.addView(etPassword)
        etSignupCode = EditText(this).apply {
            hint = getString(R.string.controller_account_hint_signup_code)
            inputType = InputType.TYPE_CLASS_TEXT
            setSingleLine(true)
            visibility = View.GONE
        }
        loginBox.addView(etSignupCode)
        btnSubmit = actionButton("登录") { onSubmitAccountClicked() }
        loginBox.addView(btnSubmit)
        tvLoginError = TextView(this).apply {
            textSize = 13f
            setTextColor(color(R.color.rd_error))
            visibility = View.GONE
            setPadding(0, dp(8), 0, 0)
        }
        loginBox.addView(tvLoginError)

        // ===== Logged-in screen: 我的设备 + pairing + remote session ==========================
        val main = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        mainRoot = main
        root.addView(mainRoot)

        val titleRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        titleRow.addView(TextView(this).apply {
            text = "我的设备"
            textSize = 20f
            setTextColor(color(R.color.rd_text))
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        tvStatus = TextView(this).apply {
            textSize = 13f
            setTextColor(color(R.color.rd_text_dim))
            gravity = Gravity.END
        }
        titleRow.addView(tvStatus)
        main.addView(titleRow)

        tvError = TextView(this).apply {
            textSize = 13f
            setTextColor(color(R.color.rd_error))
            visibility = View.GONE
            setPadding(0, dp(4), 0, 0)
        }
        main.addView(tvError)

        // --- current account + logout ---------------------------------------------------------
        val accountRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        tvAccount = TextView(this).apply {
            text = getString(R.string.controller_account_logged_out)
            textSize = 13f
            setTextColor(color(R.color.rd_text_dim))
            setPadding(0, dp(2), 0, dp(4))
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        accountRow.addView(tvAccount)
        btnLogout = actionButton(getString(R.string.controller_account_action_logout)) { onLogoutClicked() }
        btnLogout.textSize = 12f
        accountRow.addView(btnLogout)
        main.addView(accountRow)

        pairingScroll = ScrollView(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f,
            )
        }
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, dp(8), 0, dp(16))
        }
        pairingScroll.addView(content)
        main.addView(pairingScroll)

        // --- my devices (paired + same-account hosts) -----------------------------------------
        content.addView(sectionTitle(getString(R.string.controller_section_hosts)))
        tvHostsEmpty = TextView(this).apply {
            text = getString(R.string.controller_hosts_empty)
            textSize = 13f
            setTextColor(color(R.color.rd_text_dim))
        }
        content.addView(tvHostsEmpty)
        hostsBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        content.addView(hostsBox)

        // --- add device by pairing code / relay -----------------------------------------------
        content.addView(sectionTitle(getString(R.string.controller_section_pair)))

        etCode = EditText(this).apply {
            hint = getString(R.string.controller_hint_code)
            inputType = InputType.TYPE_CLASS_NUMBER
            setSingleLine(true)
            filters = arrayOf(android.text.InputFilter.LengthFilter(6))
        }
        content.addView(etCode)

        etName = EditText(this).apply {
            hint = getString(R.string.controller_hint_name)
            inputType = InputType.TYPE_CLASS_TEXT
            setSingleLine(true)
            setText(controllerName)
        }
        content.addView(etName)

        btnClaim = actionButton(getString(R.string.controller_action_claim)) { onClaimClicked() }
        content.addView(btnClaim)

        val manageRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        btnRefresh = actionButton(getString(R.string.controller_action_refresh)) { refreshHosts(manual = true) }
        btnRefresh.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        btnForget = actionButton(getString(R.string.controller_action_forget)) { onForgetClicked() }
        btnForget.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        manageRow.addView(btnRefresh)
        manageRow.addView(btnForget)
        content.addView(manageRow)

        etRelay = EditText(this).apply {
            hint = getString(R.string.controller_hint_relay)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setSingleLine(true)
            setText(initialRelay)
        }
        content.addView(etRelay)

        // --- remote screen --------------------------------------------------------------------
        content.addView(sectionTitle(getString(R.string.controller_section_screen)))
        tvHint = TextView(this).apply {
            textSize = 12f
            setTextColor(color(R.color.rd_text_dim))
            setPadding(0, dp(2), 0, dp(4))
        }
        content.addView(tvHint)
        screenBox = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(240))
        }
        ivScreen = ImageView(this).apply {
            scaleType = ImageView.ScaleType.FIT_CENTER
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        screenBox.addView(ivScreen)
        content.addView(screenBox)

        // --- presets --------------------------------------------------------------------------
        content.addView(sectionTitle(getString(R.string.controller_section_preset)))
        val presetRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        for (preset in Preset.values()) {
            val b = actionButton(RemoteControlUi.presetLabel(preset)) { onPresetSelected(preset) }
            b.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            presetButtons[preset] = b
            presetRow.addView(b)
        }
        content.addView(presetRow)

        // --- fps / quality / bitrate (protocol v1.5) ------------------------------------------
        addOptionRows(
            content,
            getString(R.string.controller_section_fps),
            StreamOptions.FPS,
            fpsButtons,
        ) { option -> onFpsSelected(option) }
        addOptionRows(
            content,
            getString(R.string.controller_section_quality),
            StreamOptions.QUALITY,
            qualityButtons,
        ) { option -> onQualitySelected(option) }
        addOptionRows(
            content,
            getString(R.string.controller_section_bitrate),
            StreamOptions.BITRATE,
            bitrateButtons,
        ) { option -> onBitrateSelected(option) }

        // --- on-screen keys + D-pad -----------------------------------------------------------
        content.addView(sectionTitle(getString(R.string.controller_section_keys)))
        val keyRow1 = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        addKeyButton(keyRow1, "Back", "返回")
        addKeyButton(keyRow1, "Home", "主页")
        addKeyButton(keyRow1, "Enter", "确认")
        content.addView(keyRow1)

        val keyRow2 = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        addKeyButton(keyRow2, "DpadUp", "▲")
        addKeyButton(keyRow2, "DpadLeft", "◀")
        addKeyButton(keyRow2, "DpadCenter", "●")
        addKeyButton(keyRow2, "DpadRight", "▶")
        addKeyButton(keyRow2, "DpadDown", "▼")
        content.addView(keyRow2)

        // --- text input -----------------------------------------------------------------------
        val textRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        etText = EditText(this).apply {
            hint = getString(R.string.controller_hint_text)
            inputType = InputType.TYPE_CLASS_TEXT
            setSingleLine(true)
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        btnSendText = actionButton(getString(R.string.controller_action_send_text)) { onSendTextClicked() }
        btnSendText.layoutParams = LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
        )
        textRow.addView(etText)
        textRow.addView(btnSendText)
        content.addView(textRow)

        return root
    }

    private fun sectionTitle(text: String): TextView = TextView(this).apply {
        this.text = text
        textSize = 14f
        setTextColor(color(R.color.rd_text))
        setTypeface(typeface, android.graphics.Typeface.BOLD)
        setPadding(0, dp(12), 0, dp(4))
    }

    private fun actionButton(label: String, onClick: () -> Unit): Button = Button(this).apply {
        text = label
        textSize = 13f
        isAllCaps = false
        setTextColor(color(R.color.rd_on_primary))
        backgroundTintList = ColorStateList.valueOf(color(R.color.rd_primary))
        minHeight = dp(44)
        setPadding(dp(8), dp(4), dp(8), dp(4))
        setOnClickListener { onClick() }
    }

    private fun addKeyButton(row: LinearLayout, code: String, label: String) {
        val b = actionButton(label) { client?.sendKey(code) }
        b.textSize = 12f
        b.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
            setMargins(dp(2), dp(2), dp(2), dp(2))
        }
        row.addView(b)
        keyButtons.add(b to code)
    }

    /** Adds one titled block of selectable stream options, three buttons per row. */
    private fun addOptionRows(
        content: LinearLayout,
        title: String,
        options: List<StreamOption>,
        buttons: LinkedHashMap<StreamOption, Button>,
        onPick: (StreamOption) -> Unit,
    ) {
        content.addView(sectionTitle(title))
        val rows = ArrayList<LinearLayout>()
        for (i in options.indices) {
            if (i % 3 == 0) {
                val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
                content.addView(row)
                rows.add(row)
            }
            val option = options[i]
            val b = actionButton(option.label) { onPick(option) }
            b.textSize = 12f
            b.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                setMargins(dp(2), dp(2), dp(2), dp(2))
            }
            rows[rows.size - 1].addView(b)
            buttons[option] = b
        }
    }

    // ---- UI wiring ---------------------------------------------------------------------------

    private fun bindUi() {
        ivScreen.setOnTouchListener { v, event ->
            val c = client
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.x
                    downY = event.y
                    downAt = SystemClock.elapsedRealtime()
                    true
                }
                MotionEvent.ACTION_UP -> {
                    if (c != null) handleScreenTouch(c, v, event)
                    true
                }
                MotionEvent.ACTION_CANCEL -> true
                else -> true
            }
        }
        updatePresetButtons()
        updateStreamOptionButtons()
    }

    private fun handleScreenTouch(c: ControllerClient, view: View, event: MotionEvent) {
        val fw = frameWidth
        val fh = frameHeight
        if (fw <= 0 || fh <= 0 || view.width <= 0 || view.height <= 0) return
        val duration = SystemClock.elapsedRealtime() - downAt
        val gesture = RemoteControlUi.classifyTouch(
            downX, downY, event.x, event.y, duration,
            view.width.toFloat(), view.height.toFloat(), fw, fh,
            slopPx = RemoteControlUi.TAP_SLOP_PX * resources.displayMetrics.density,
        ) ?: return
        when (gesture) {
            is ControllerGesture.Tap -> c.sendTap(gesture.x.toDouble(), gesture.y.toDouble(), fw, fh)
            is ControllerGesture.Drag -> c.sendDrag(
                gesture.fromX.toDouble(), gesture.fromY.toDouble(),
                gesture.toX.toDouble(), gesture.toY.toDouble(),
                fw, fh, gesture.durationMs,
            )
            is ControllerGesture.Scroll -> c.sendSwipeScroll(
                gesture.x.toDouble(), gesture.y.toDouble(), fw, fh,
                gesture.dxPx.toDouble(), gesture.dyPx.toDouble(),
            )
        }
    }

    // ---- user actions ------------------------------------------------------------------------

    private fun relayUrlOrDefault(): String {
        val typed = RelayAddress.normalize(etRelay.text.toString())
        return typed.ifEmpty { RelayAddress.normalize(settings.load().relayUrl) }
    }

    private fun persistRelayUrl(url: String) {
        val cur = settings.load()
        if (cur.relayUrl != url) settings.save(url, cur.deviceName, cur.enrollSecret)
    }

    private fun controllerDisplayName(): String =
        etName.text.toString().trim().ifEmpty { "Android 控制器" }.take(64)

    private fun renderAccountUi() {
        val loggedIn = account != null
        loginRoot.visibility = if (loggedIn) View.GONE else View.VISIBLE
        mainRoot.visibility = if (loggedIn) View.VISIBLE else View.GONE
        tvAccount.text = if (loggedIn) {
            getString(R.string.controller_account_logged_in, account?.username ?: "")
        } else {
            getString(R.string.controller_account_logged_out)
        }
        etSignupCode.visibility = if (!loggedIn && registerMode) View.VISIBLE else View.GONE
        updateModeButtons()
        val enabled = !busy
        btnModeLogin.isEnabled = enabled
        btnModeRegister.isEnabled = enabled
        btnSubmit.isEnabled = enabled
        btnLogout.isEnabled = enabled
        btnSubmit.text = when {
            busy -> if (registerMode) "注册中…" else "登录中…"
            registerMode -> "注册并登录"
            else -> "登录"
        }
    }

    private fun onModeSelected(register: Boolean) {
        if (busy) return
        registerMode = register
        hideError()
        renderAccountUi()
    }

    private fun updateModeButtons() {
        btnModeLogin.backgroundTintList = ColorStateList.valueOf(
            color(if (!registerMode) R.color.rd_success else R.color.rd_primary),
        )
        btnModeLogin.alpha = if (!registerMode) 1f else 0.7f
        btnModeRegister.backgroundTintList = ColorStateList.valueOf(
            color(if (registerMode) R.color.rd_success else R.color.rd_primary),
        )
        btnModeRegister.alpha = if (registerMode) 1f else 0.7f
    }

    private fun accountUrl(): String? {
        val url = relayUrlOrDefault()
        if (url.isEmpty()) {
            showError("请填写中继地址")
            return null
        }
        persistRelayUrl(url)
        return url
    }

    private fun onSubmitAccountClicked() {
        val username = etUsername.text.toString()
        val password = etPassword.text.toString()
        AccountValidation.usernameError(username)?.let { showError(it); return }
        AccountValidation.passwordError(password)?.let { showError(it); return }
        val url = accountUrl() ?: return
        if (busy) return
        val registering = registerMode
        val signupCode = etSignupCode.text.toString().trim().ifEmpty { null }
        setBusy(true)
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    val client = AccountClient(url)
                    if (registering) client.register(username, password, signupCode)
                    else client.login(username, password)
                }
            }
            setBusy(false)
            result.onSuccess { session ->
                val creds = AccountCredentials(session.username, session.userToken)
                runCatching { accountStore.save(creds) }
                account = creds
                etPassword.setText("")
                hideError()
                renderAccountUi()
                showStatus(if (registering) "已注册并登录：${session.username}" else "已登录账号：${session.username}")
                mainHandler.removeCallbacks(refreshTick)
                mainHandler.postDelayed(refreshTick, REFRESH_INTERVAL_MS)
                refreshHosts(manual = true)
            }.onFailure {
                showError((if (registering) "注册失败：" else "登录失败：") + describeAccount(it))
            }
        }
    }

    private fun onLogoutClicked() {
        if (busy) return
        val current = account
        val url = relayUrlOrDefault()
        mainHandler.removeCallbacks(refreshTick)
        disconnectClient()
        runCatching { accountStore.clear() }
        runCatching { credentialStore.clear() }
        account = null
        credentials = null
        restClient = null
        hosts = emptyList()
        activeHostId = null
        renderedHostsSignature = null
        etPassword.setText("")
        renderHosts()
        renderAccountUi()
        hideError()
        showStatus(getString(R.string.controller_account_logged_out))
        if (current != null && url.isNotEmpty()) {
            lifecycleScope.launch {
                withContext(Dispatchers.IO) {
                    runCatching { AccountClient(url).logout(current.userToken) }
                }
            }
        }
    }

    private fun describeAccount(t: Throwable): String {
        if (t is ProtocolException) {
            return when (t.code) {
                ErrorCode.AUTH_FAILED -> "用户名或密码错误（AUTH_FAILED）"
                ErrorCode.AUTH_REQUIRED -> "请先登录中继账号（AUTH_REQUIRED）"
                ErrorCode.FORBIDDEN -> t.message?.takeIf { it.isNotBlank() }?.let { "注册被拒绝：$it" }
                    ?: "邀请码无效或当前不允许注册（FORBIDDEN）"
                ErrorCode.INVALID_REQUEST -> t.message?.takeIf { it.isNotBlank() }?.let { "请求无效：$it" }
                    ?: "用户名或密码格式不正确（INVALID_REQUEST）"
                ErrorCode.RATE_LIMITED -> "请求过于频繁（RATE_LIMITED），请稍后再试"
                else -> describe(t)
            }
        }
        return describe(t)
    }

    private fun clearAccountForLogin(message: String) {
        mainHandler.removeCallbacks(refreshTick)
        disconnectClient()
        runCatching { accountStore.clear() }
        runCatching { credentialStore.clear() }
        account = null
        credentials = null
        restClient = null
        hosts = emptyList()
        activeHostId = null
        renderedHostsSignature = null
        renderHosts()
        renderAccountUi()
        showError(message)
    }

    private fun onClaimClicked() {
        val code = etCode.text.toString().trim()
        if (!Regex("\\d{6}").matches(code)) {
            showError("请输入主机上显示的 6 位数字配对码")
            return
        }
        val url = relayUrlOrDefault()
        if (url.isEmpty()) {
            showError("请填写中继地址")
            return
        }
        val accountToken = account?.userToken
        if (accountToken.isNullOrBlank()) {
            renderAccountUi()
            showError("请先登录或注册中继账号")
            return
        }
        persistRelayUrl(url)
        val name = controllerDisplayName()
        if (busy) return
        setBusy(true)
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    val rest = ControllerRestClient(url)
                    val claimed = rest.claim(code, name, ControllerPlatform.ANDROID, accountToken = accountToken)
                    controllerName = name
                    claimed
                }
            }
            setBusy(false)
            result.onSuccess { claimed ->
                val creds = claimed.credentials()
                credentials = creds
                runCatching { credentialStore.save(creds) }
                restClient = ControllerRestClient(url, creds.controllerToken)
                etCode.setText("")
                hideError()
                showStatus("配对成功：${claimed.host.name}")
                refreshHosts()
            }.onFailure {
                if (it is ProtocolException && (it.code == ErrorCode.AUTH_REQUIRED || it.code == ErrorCode.AUTH_FAILED)) {
                    clearAccountForLogin("账号登录已失效，请重新登录")
                } else {
                    showError("配对失败：${describeAccount(it)}")
                }
            }
        }
    }

    private fun onForgetClicked() {
        disconnectClient()
        runCatching { credentialStore.clear() }
        credentials = null
        restClient = null
        hosts = emptyList()
        activeHostId = null
        renderedHostsSignature = null
        renderHosts()
        hideError()
        showStatus("已清除控制端凭据，可重新领取配对码")
    }

    private fun ensureRest(): ControllerRestClient? {
        val creds = credentials ?: return null
        restClient?.let { return it }
        val rest = ControllerRestClient(relayUrlOrDefault(), creds.controllerToken)
        restClient = rest
        return rest
    }

    /**
     * Ensures the account-bound controller token (reuse on 200, recreate on 401/403 or when
     * missing) and reloads `GET /controller/pairings` (paired + same-account hosts).
     * [manual] controls busy UI/error text; automatic periodic ticks stay silent.
     */
    private fun refreshHosts(manual: Boolean = true) {
        val acct = account
        if (acct == null) {
            renderAccountUi()
            return
        }
        val url = relayUrlOrDefault()
        if (url.isEmpty()) {
            if (manual) showError("请检查中继地址设置")
            return
        }
        if (busy || refreshing) return
        val name = controllerDisplayName()
        val existing = credentials
        if (manual) persistRelayUrl(url)
        refreshing = true
        if (manual) setBusy(true)
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    val rest = ControllerRestClient(url, existing?.controllerToken)
                    val outcome = ControllerSessionBinder.bind(
                        existing = existing,
                        listHosts = { c ->
                            rest.token = c.controllerToken
                            rest.listHosts()
                        },
                        createSession = { prev ->
                            rest.createControllerSession(acct.userToken, name, controllerId = prev?.controllerId)
                        },
                    )
                    rest to outcome
                }
            }
            refreshing = false
            if (isFinishing || isDestroyed) return@launch
            if (manual) setBusy(false)
            result.onSuccess { pair ->
                val (rest, outcome) = pair
                restClient = rest
                if (manual) hideError()
                if (outcome is ControllerSessionBinder.Outcome.Created) {
                    credentials = outcome.credentials
                    val saved = runCatching {
                        credentialStore.save(outcome.credentials)
                        true
                    }.getOrDefault(false)
                    if (!saved) showError("控制端凭据保存失败，下次刷新会重新绑定")
                }
                hosts = outcome.hosts
                renderedHostsSignature = null
                renderHosts()
                showStatus("我的设备 ${hosts.size} 台（在线 ${hosts.count { it.online }} 台）")
            }.onFailure { t ->
                if (t is ProtocolException && ControllerSessionBinder.isAccountAuthRejection(t)) {
                    clearAccountForLogin("账号登录已失效，请重新登录")
                } else if (manual) {
                    showError("刷新设备失败：${describeAccount(t)}")
                }
            }
        }
    }

    private fun onUnpairClicked(host: ControllerHost) {
        val rest = ensureRest() ?: return
        if (activeHostId == host.deviceId) disconnectClient()
        if (busy) return
        setBusy(true)
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) { runCatching { rest.unpair(host.deviceId) } }
            setBusy(false)
            result.onSuccess {
                hideError()
                showStatus(if (it) "已解除与 ${host.name} 的配对" else "主机已不存在")
                refreshHosts()
            }.onFailure { showError("解除配对失败：${describe(it)}") }
        }
    }

    private fun onConnectClicked(host: ControllerHost) {
        if (activeHostId == host.deviceId && client != null) {
            disconnectClient()
            activeHostId = null
            renderedHostsSignature = null
            renderHosts()
            ivScreen.setImageDrawable(null)
            frameWidth = 0
            frameHeight = 0
            showStatus("已断开与 ${host.name} 的连接")
            return
        }
        if (!host.online) {
            showStatus("${host.name} 当前离线，无法连接")
            return
        }
        val creds = credentials
        if (creds == null) {
            showError("尚未绑定控制端，请先刷新我的设备")
            refreshHosts(manual = true)
            return
        }
        val url = relayUrlOrDefault()
        persistRelayUrl(url)
        disconnectClient()
        val rest = ControllerRestClient(url, creds.controllerToken)
        val name = controllerDisplayName()
        val c = ControllerClient(
            rest = rest,
            credentials = creds,
            clientName = name,
            platform = ControllerPlatform.ANDROID,
            version = BuildConfig.VERSION_NAME,
        )
        c.listener = listener
        restClient = rest
        client = c
        activeHostId = host.deviceId
        hideError()
        showStatus("正在连接 ${host.name}…")
        c.connect()
        c.requestSession(host.deviceId, selectedPreset)
        renderedHostsSignature = null
        renderHosts()
    }

    private fun onPresetSelected(preset: Preset) {
        selectedPreset = preset
        updatePresetButtons()
        applyStreamChange("画面预设：${RemoteControlUi.presetLabel(preset)}")
    }

    private fun onFpsSelected(option: StreamOption) {
        if (!StreamOptions.fpsEnabled(option, lastSnapshot.capabilities, helloLimitsFps())) {
            showStatus("当前主机不支持 ${option.label}")
            return
        }
        selectedFps = option.value
        applyStreamChange("帧率：${option.label}")
    }

    private fun onQualitySelected(option: StreamOption) {
        selectedQuality = option.value
        applyStreamChange("画质：${option.label}")
    }

    private fun onBitrateSelected(option: StreamOption) {
        selectedBitrateKbps = option.value
        applyStreamChange("码率：${option.label}")
    }

    private fun helloLimitsFps(): Int = client?.helloLimits()?.maxStreamFps ?: StreamSpec.FPS_MAX

    /**
     * Applies the current selection. A live session always receives a complete spec
     * (preset + fps + long_edge + quality + max_bitrate_kbps) because every configure
     * resolves missing fields from the preset base.
     */
    private fun applyStreamChange(label: String) {
        updateStreamOptionButtons()
        val c = client
        val inSession = c != null && c.currentState.inSession
        if (c != null && inSession) {
            val ok = pushFullSpec()
            showStatus(if (ok) "已切换$label" else "切换失败")
        } else {
            showStatus("已选择$label（连接后生效）")
        }
    }

    /** True when any fps/quality/bitrate choice differs from "follow preset". */
    private fun hasStreamOverrides(): Boolean =
        selectedFps != StreamOptions.FOLLOW_PRESET ||
            selectedQuality != StreamOptions.FOLLOW_PRESET ||
            selectedBitrateKbps != StreamOptions.FOLLOW_PRESET

    /** Sends a complete `stream.configure` spec for the current selection. */
    private fun pushFullSpec(): Boolean {
        val c = client ?: return false
        val maxFps = StreamOptions.effectiveMaxFps(lastSnapshot.capabilities, helloLimitsFps())
        val spec = StreamOptions.resolveSpec(
            selectedPreset, selectedFps, selectedQuality, selectedBitrateKbps, maxFps,
        )
        return c.configureStream(
            preset = selectedPreset,
            fps = spec.fps,
            longEdge = spec.longEdge,
            quality = spec.quality,
            maxBitrateKbps = spec.maxBitrateKbps,
        )
    }

    private fun onSendTextClicked() {
        val c = client ?: return
        val text = etText.text.toString()
        if (text.isEmpty()) return
        if (c.sendText(text)) {
            etText.setText("")
            hideError()
        } else {
            showError("发送文本失败：主机未开放文本注入或当前不在会话中")
        }
    }

    // ---- controller events -------------------------------------------------------------------

    private fun onSnapshot(state: ControllerSnapshot) {
        runOnUiThread {
            if (isFinishing || isDestroyed) return@runOnUiThread
            val enteredSession = state.inSession && !lastSnapshot.inSession
            lastSnapshot = state
            if (enteredSession && hasStreamOverrides()) pushFullSpec()
            showStatus(statusText(state))
            updateControlGating(state)
            val sig = hostsSignature(state)
            if (sig != renderedHostsSignature) {
                renderedHostsSignature = sig
                renderHosts(state)
            }
        }
    }

    private fun onFrameReceived(frame: ControllerFrame) {
        if (!frameInFlight.compareAndSet(false, true)) return
        val bitmap = try {
            BitmapFactory.decodeByteArray(frame.jpeg, 0, frame.jpeg.size)
        } catch (t: Throwable) {
            null
        }
        if (bitmap == null) {
            frameInFlight.set(false)
            return
        }
        runOnUiThread {
            if (isFinishing || isDestroyed) {
                frameInFlight.set(false)
                return@runOnUiThread
            }
            if (frame.width > 0 && frame.height > 0) {
                frameWidth = frame.width
                frameHeight = frame.height
            }
            ivScreen.setImageBitmap(bitmap)
            frameInFlight.set(false)
        }
    }

    // ---- rendering ---------------------------------------------------------------------------

    private fun statusText(s: ControllerSnapshot): String {
        val base = RemoteControlUi.stageLabel(s.stage)
        if (!s.inSession) {
            val host = s.host?.name ?: hosts.firstOrNull { it.deviceId == activeHostId }?.name
            return if (host != null && s.stage != ControllerStage.READY) "$base · $host" else base
        }
        val spec = s.streamState?.spec
        val parts = ArrayList<String>()
        parts.add(base)
        s.hostName?.let { parts.add(it) }
        if (spec != null) {
            parts.add(
                RemoteControlUi.streamSummary(
                    spec.preset,
                    spec.longEdge,
                    spec.fps,
                    s.streamState?.actualFps ?: 0.0,
                    s.streamState?.actualKbps ?: 0,
                ),
            )
        }
        if (s.frameSeq > 0) parts.add("帧 ${s.frameSeq}")
        if (s.dropped > 0) parts.add("丢帧 ${s.dropped}")
        return parts.joinToString(" · ")
    }

    private fun updateControlGating(s: ControllerSnapshot) {
        val caps = s.capabilities
        val canInput = s.canSendInput
        for ((button, code) in keyButtons) {
            button.isEnabled = canInput && ControllerInput.keyEnabled(caps, code)
            button.alpha = if (button.isEnabled) 1f else 0.4f
        }
        val textOk = canInput && ControllerInput.textEnabled(caps)
        etText.isEnabled = textOk
        btnSendText.isEnabled = textOk
        btnSendText.alpha = if (textOk) 1f else 0.4f

        tvHint.text = when {
            !s.inSession -> getString(R.string.controller_hint_waiting)
            caps == null -> getString(R.string.controller_hint_waiting)
            !canInput -> getString(R.string.controller_hint_watch_only)
            else -> {
                val pointer = caps.input.pointer
                val click = pointer.contains(ControllerInput.POINTER_CLICK)
                val drag = pointer.contains(ControllerInput.POINTER_DRAG)
                val scroll = pointer.contains(ControllerInput.POINTER_SCROLL)
                val mode = when {
                    click && drag && scroll -> "点按 / 拖动 / 上下滑动滚动"
                    click && drag -> "点按 / 拖动"
                    click -> "点按"
                    else -> "主机未开放指针输入"
                }
                getString(R.string.controller_hint_gestures, mode)
            }
        }
        updateStreamOptionButtons()
    }

    private fun updatePresetButtons() {
        for ((preset, button) in presetButtons) {
            val selected = preset == selectedPreset
            button.backgroundTintList = ColorStateList.valueOf(
                color(if (selected) R.color.rd_success else R.color.rd_primary),
            )
            button.alpha = if (selected) 1f else 0.75f
        }
    }

    /** Refreshes fps/quality/bitrate buttons: selection colour, and fps disabled above host cap. */
    private fun updateStreamOptionButtons() {
        val caps = lastSnapshot.capabilities
        val limitFps = helloLimitsFps()
        var fpsBlocked = false
        for ((option, button) in fpsButtons) {
            val enabled = StreamOptions.fpsEnabled(option, caps, limitFps)
            if (option.value == selectedFps && !enabled) fpsBlocked = true
            val selected = option.value == selectedFps && enabled
            button.isEnabled = enabled
            button.backgroundTintList = ColorStateList.valueOf(
                color(if (selected) R.color.rd_success else R.color.rd_primary),
            )
            button.alpha = when {
                !enabled -> 0.35f
                selected -> 1f
                else -> 0.75f
            }
        }
        if (fpsBlocked) {
            // Host capability dropped (e.g. switched to root backend): fall back to the preset fps.
            selectedFps = StreamOptions.FOLLOW_PRESET
            updateStreamOptionButtons()
            return
        }
        for ((option, button) in qualityButtons) {
            val selected = option.value == selectedQuality
            button.backgroundTintList = ColorStateList.valueOf(
                color(if (selected) R.color.rd_success else R.color.rd_primary),
            )
            button.alpha = if (selected) 1f else 0.75f
        }
        for ((option, button) in bitrateButtons) {
            val selected = option.value == selectedBitrateKbps
            button.backgroundTintList = ColorStateList.valueOf(
                color(if (selected) R.color.rd_success else R.color.rd_primary),
            )
            button.alpha = if (selected) 1f else 0.75f
        }
    }

    private fun hostsSignature(s: ControllerSnapshot): String {
        val active = if (s.inSession || s.stage == ControllerStage.REQUESTING ||
            s.stage == ControllerStage.CONNECTING || s.stage == ControllerStage.HANDSHAKING
        ) {
            activeHostId
        } else {
            null
        }
        return hosts.joinToString(";") {
            "${it.deviceId}:${it.online}:${it.name}:${it.platform}:${it.source}:${it.pairedAt}"
        } + "|" + (active ?: "") + "|" + busy
    }

    private fun renderHosts(snapshot: ControllerSnapshot = lastSnapshot) {
        hostsBox.removeAllViews()
        tvHostsEmpty.visibility = if (hosts.isEmpty()) View.VISIBLE else View.GONE
        val connectedId = if (snapshot.inSession || snapshot.stage == ControllerStage.REQUESTING ||
            snapshot.stage == ControllerStage.CONNECTING || snapshot.stage == ControllerStage.HANDSHAKING
        ) {
            activeHostId
        } else {
            null
        }
        val dateFormat = SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault())
        for (host in hosts) {
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(0, dp(4), 0, dp(4))
            }
            val connected = host.deviceId == connectedId
            val info = TextView(this).apply {
                val pairedAt = host.pairedAt
                val paired = if (pairedAt != null && pairedAt > 0L) {
                    " · 配对于 ${dateFormat.format(Date(pairedAt))}"
                } else {
                    ""
                }
                val sourceLabel = ControllerHosts.sourceLabel(host.source)
                val state = if (connected) "已连接" else RemoteControlUi.onlineLabel(host.online)
                text = "${host.name}\n${host.platform} · $sourceLabel · $state$paired"
                textSize = 13f
                setTextColor(color(if (host.online) R.color.rd_text else R.color.rd_text_dim))
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            }
            if (!host.online) info.alpha = 0.55f
            if (host.online) {
                row.setOnClickListener { onConnectClicked(host) }
            }
            row.addView(info)
            val connect = actionButton(
                when {
                    connected -> "断开"
                    host.online -> "连接"
                    else -> "离线"
                },
            ) { onConnectClicked(host) }
            connect.layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { setMargins(dp(4), 0, dp(4), 0) }
            connect.isEnabled = host.online || connected
            connect.alpha = if (connect.isEnabled) 1f else 0.4f
            row.addView(connect)
            if (host.source == ControllerHosts.SOURCE_PAIRING) {
                val unpair = actionButton("解除") { onUnpairClicked(host) }
                unpair.textSize = 12f
                unpair.isEnabled = !busy
                row.addView(unpair)
            }
            hostsBox.addView(row)
        }
    }

    // ---- small helpers -----------------------------------------------------------------------

    private fun disconnectClient() {
        val c = client ?: return
        client = null
        runCatching { if (c.currentState.inSession) c.closeSession() }
        runCatching { c.disconnect() }
        runCatching { c.release() }
    }

    private fun setBusy(value: Boolean) {
        busy = value
        btnClaim.isEnabled = !value
        btnRefresh.isEnabled = !value
        btnForget.isEnabled = !value
        btnModeLogin.isEnabled = !value
        btnModeRegister.isEnabled = !value
        btnSubmit.isEnabled = !value
        btnLogout.isEnabled = !value
        renderedHostsSignature = null
        renderAccountUi()
        renderHosts()
    }

    private fun showStatus(text: String) {
        tvStatus.text = text
    }

    private fun showError(text: String) {
        if (account == null) {
            tvLoginError.text = text
            tvLoginError.visibility = View.VISIBLE
            tvError.text = ""
            tvError.visibility = View.GONE
        } else {
            tvError.text = text
            tvError.visibility = View.VISIBLE
            tvLoginError.text = ""
            tvLoginError.visibility = View.GONE
        }
    }

    private fun hideError() {
        if (tvError.visibility != View.GONE) {
            tvError.text = ""
            tvError.visibility = View.GONE
        }
        if (tvLoginError.visibility != View.GONE) {
            tvLoginError.text = ""
            tvLoginError.visibility = View.GONE
        }
    }

    private fun describe(t: Throwable): String {
        val msg = t.message?.takeIf { it.isNotBlank() }
        return msg ?: t.javaClass.simpleName
    }

    companion object {
        /** Periodic "My devices" refresh interval (matches the phone controller cadence). */
        private const val REFRESH_INTERVAL_MS = 8_000L
    }
}
