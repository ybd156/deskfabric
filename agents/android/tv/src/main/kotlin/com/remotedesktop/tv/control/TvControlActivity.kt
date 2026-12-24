package com.remotedesktop.tv.control

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Typeface
import android.os.Bundle
import android.text.InputFilter
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import com.remotedesktop.core.controller.AccountClient
import com.remotedesktop.core.controller.AccountCredentials
import com.remotedesktop.core.controller.AccountValidation
import com.remotedesktop.core.controller.ControllerClient
import com.remotedesktop.core.controller.ControllerCredentials
import com.remotedesktop.core.controller.ControllerFrame
import com.remotedesktop.core.controller.ControllerHost
import com.remotedesktop.core.controller.ControllerPlatform
import com.remotedesktop.core.controller.ControllerRestClient
import com.remotedesktop.core.controller.ControllerSnapshot
import com.remotedesktop.core.controller.ControllerStage
import com.remotedesktop.core.controller.EncryptedControllerCredentialStore
import com.remotedesktop.core.controller.EncryptedAccountCredentialStore
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.Preset
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.core.protocol.StreamOptions
import com.remotedesktop.core.protocol.StreamSpec
import com.remotedesktop.tv.BuildConfig
import com.remotedesktop.tv.R
import com.remotedesktop.tv.ui.TvUiModel
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Android TV controller mode: the TV can drive another paired host (phone or TV) in addition to
 * hosting. Platform [Activity] with programmatic layout (same style as [TvMainActivity]), fully
 * D-pad navigable:
 *
 *  - left: relay address (button opens edit dialog), 6-digit pairing-code field + claim button,
 *    paired host list (focusable buttons; OK toggles connect/disconnect), stream presets
 *  - right: remote screen (aspect-fit JPEG frames) + hint line
 *  - bottom: Back / Home / Esc / Enter / 点击画面中心 buttons and 聚焦画面 / 刷新主机 /
 *    忘记配对 / 退出控制端
 *
 * When the remote-screen view has focus, the remote's D-pad/OK/Back are forwarded as protocol key
 * actions (gated by the host capabilities); OK without a DpadCenter capability falls back to a
 * pointer click at the frame centre. Long-press OK releases focus back to the buttons.
 */
class TvControlActivity : Activity() {

    private lateinit var credentialStore: EncryptedControllerCredentialStore
    private lateinit var accountStore: EncryptedAccountCredentialStore
    private var account: AccountCredentials? = null
    private var credentials: ControllerCredentials? = null
    private var restClient: ControllerRestClient? = null
    private var client: ControllerClient? = null
    private var relayUrl: String = ""
    private val controllerName = "Android TV 控制器"
    private var hosts: List<ControllerHost> = emptyList()
    private var activeHostId: String? = null
    private var selectedPreset: Preset = Preset.BALANCED
    private var selectedFps: Int = StreamOptions.FOLLOW_PRESET
    private var selectedQuality: Int = StreamOptions.FOLLOW_PRESET
    private var selectedBitrateKbps: Int = StreamOptions.FOLLOW_PRESET
    private var busy = false
    private var lastSnapshot = ControllerSnapshot()
    private var renderedHostsSignature: String? = null
    private var autoFocusedSession: String? = null

    private val frameInFlight = AtomicBoolean(false)
    @Volatile
    private var frameWidth = 0
    @Volatile
    private var frameHeight = 0

    private lateinit var tvStatus: TextView
    private lateinit var tvMessage: TextView
    private lateinit var tvHint: TextView
    private lateinit var btnRelay: Button
    private lateinit var tvAccountStatus: TextView
    private lateinit var accountForm: LinearLayout
    private lateinit var etAccountUsername: EditText
    private lateinit var etAccountPassword: EditText
    private lateinit var etAccountSignupCode: EditText
    private lateinit var btnAccountLogin: Button
    private lateinit var btnAccountRegister: Button
    private lateinit var btnAccountLogout: Button
    private lateinit var etCode: EditText
    private lateinit var btnClaim: Button
    private lateinit var tvHostsEmpty: TextView
    private lateinit var hostsBox: LinearLayout
    private lateinit var ivScreen: ImageView
    private lateinit var btnCenter: Button
    private lateinit var btnFocus: Button
    private lateinit var btnRefresh: Button
    private lateinit var btnForget: Button
    private lateinit var btnLeave: Button
    private lateinit var btnFps: Button
    private lateinit var btnQuality: Button
    private lateinit var btnBitrate: Button

    private val keyButtons = ArrayList<Pair<Button, String>>()
    private val presetButtons = LinkedHashMap<Preset, Button>()

    private val listener = object : ControllerClient.Listener {
        override fun onState(state: ControllerSnapshot) {
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                onSnapshot(state)
            }
        }

        override fun onFrame(frame: ControllerFrame) = handleFrame(frame)

        override fun onError(code: String?, message: String) {
            runOnUiThread {
                if (!isFinishing && !isDestroyed) showError("错误 ${code ?: ""}：$message")
            }
        }
    }

    // ---- lifecycle ---------------------------------------------------------------------------

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        credentialStore = EncryptedControllerCredentialStore(this)
        accountStore = EncryptedAccountCredentialStore(this)
        account = runCatching { accountStore.load() }.getOrNull()
        credentials = runCatching { credentialStore.load() }.getOrNull()
        val prefs = getSharedPreferences(PREFS, MODE_PRIVATE)
        val fromIntent = intent?.getStringExtra(EXTRA_RELAY_URL)?.let { TvUiModel.normalizeRelayUrl(it) }
        relayUrl = fromIntent
            ?: prefs.getString(KEY_RELAY_URL, null)?.let { TvUiModel.normalizeRelayUrl(it) }
            ?: BuildConfig.RD_RELAY_URL

        setContentView(buildRoot())
        bindUi()
        renderAccountUi()

        if (account == null) {
            renderHosts()
            showMessage(getString(R.string.account_logged_out), warn = false)
        } else if (credentials != null) {
            showMessage("已加载控制端凭据，正在刷新主机列表…", warn = false)
            refreshHosts()
        } else {
            renderHosts()
            showMessage("未配对：在主机端生成配对码后，在此输入 6 位数字领取", warn = false)
        }
        val firstFocus = when {
            account == null -> etAccountUsername
            credentials == null -> etCode
            else -> btnRefresh
        }
        firstFocus.post { firstFocus.requestFocus() }
    }

    override fun onDestroy() {
        disconnectAll()
        super.onDestroy()
    }

    // ---- UI construction ---------------------------------------------------------------------

    private fun dp(value: Int): Int =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, value.toFloat(), resources.displayMetrics).toInt()

    private fun textView(text: String, sizeSp: Float, color: Int, bold: Boolean = false): TextView =
        TextView(this).apply {
            this.text = text
            setTextSize(TypedValue.COMPLEX_UNIT_SP, sizeSp)
            setTextColor(color)
            if (bold) typeface = Typeface.DEFAULT_BOLD
            setLineSpacing(0f, 1.12f)
        }

    private fun tvButton(label: String, onClick: () -> Unit): Button = Button(this).apply {
        text = label
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f)
        setTextColor(getColorStateList(R.color.button_text))
        background = getDrawable(R.drawable.button_background)
        isFocusable = true
        isFocusableInTouchMode = true
        isClickable = true
        setPadding(dp(10), dp(8), dp(10), dp(8))
        minimumHeight = dp(52)
        stateListAnimator = null
        id = View.generateViewId()
        setOnClickListener { onClick() }
    }

    private fun accountEditText(hintText: String, inputTypeValue: Int): EditText = EditText(this).apply {
        hint = hintText
        inputType = inputTypeValue
        isSingleLine = true
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        setTextColor(getColor(R.color.rd_text))
        setHintTextColor(getColor(R.color.rd_text_dim))
        isFocusable = true
        isFocusableInTouchMode = true
        minimumHeight = dp(48)
    }

    private fun rowParams(left: Int, right: Int, weight: Float): LinearLayout.LayoutParams =
        LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, weight).apply {
            marginStart = dp(left)
            marginEnd = dp(right)
        }

    private fun buildRoot(): View {
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(getColor(R.color.rd_background))
            setPadding(dp(32), dp(18), dp(32), dp(14))
            fitsSystemWindows = true
        }

        // Header
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        header.addView(
            textView("控制端模式", 28f, getColor(R.color.rd_text), bold = true),
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f),
        )
        tvStatus = textView("未连接", 16f, getColor(R.color.rd_text_dim)).apply { gravity = Gravity.END }
        header.addView(tvStatus, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1.2f))
        root.addView(
            header,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(10) },
        )

        // Body
        val body = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }

        val left = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = getDrawable(R.drawable.panel_background)
            setPadding(dp(14), dp(12), dp(14), dp(12))
        }
        tvAccountStatus = textView(getString(R.string.account_logged_out), 13f, getColor(R.color.rd_text_dim))
        left.addView(tvAccountStatus)
        accountForm = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        etAccountUsername = accountEditText(getString(R.string.account_hint_username), InputType.TYPE_CLASS_TEXT)
        accountForm.addView(etAccountUsername)
        etAccountPassword = accountEditText(
            getString(R.string.account_hint_password),
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD,
        )
        accountForm.addView(etAccountPassword)
        etAccountSignupCode = accountEditText(getString(R.string.account_hint_signup_code), InputType.TYPE_CLASS_TEXT)
        accountForm.addView(etAccountSignupCode)
        val accountRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        btnAccountLogin = tvButton(getString(R.string.account_action_login)) { onAccountLoginClicked(register = false) }
        btnAccountLogin.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
        btnAccountRegister = tvButton(getString(R.string.account_action_register)) { onAccountLoginClicked(register = true) }
        btnAccountRegister.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
        accountRow.addView(btnAccountLogin, rowParams(2, 4, 1f))
        accountRow.addView(btnAccountRegister, rowParams(4, 2, 1f))
        accountForm.addView(accountRow)
        left.addView(accountForm)
        btnAccountLogout = tvButton(getString(R.string.account_action_logout)) { onAccountLogoutClicked() }
        btnAccountLogout.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
        btnAccountLogout.minimumHeight = dp(44)
        left.addView(btnAccountLogout)

        btnRelay = tvButton("中继：$relayUrl\n（点击修改）") { editRelayUrl() }
        btnRelay.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
        left.addView(btnRelay)

        val pairRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        etCode = EditText(this).apply {
            hint = "6 位配对码"
            inputType = InputType.TYPE_CLASS_NUMBER
            filters = arrayOf(InputFilter.LengthFilter(6))
            isSingleLine = true
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 22f)
            setTextColor(getColor(R.color.rd_text))
            setHintTextColor(getColor(R.color.rd_text_dim))
            isFocusable = true
            isFocusableInTouchMode = true
            minimumHeight = dp(56)
        }
        pairRow.addView(
            etCode,
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply { marginEnd = dp(8) },
        )
        btnClaim = tvButton("领取配对码") { onClaimClicked() }
        pairRow.addView(btnClaim)
        left.addView(
            pairRow,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply {
                topMargin = dp(8)
                bottomMargin = dp(4)
            },
        )

        tvHostsEmpty = textView("暂无已配对主机：先领取配对码", 14f, getColor(R.color.rd_text_dim))
        left.addView(tvHostsEmpty)
        hostsBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        left.addView(
            hostsBox,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(6) },
        )

        val presetRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        for (preset in Preset.values()) {
            val b = tvButton(TvControlUi.presetLabel(preset)) { onPresetSelected(preset) }
            b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            b.minimumHeight = dp(46)
            b.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = dp(3)
                marginEnd = dp(3)
            }
            presetButtons[preset] = b
            presetRow.addView(b)
        }
        left.addView(
            presetRow,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(4) },
        )

        // Stream fine-tuning (protocol v1.5): each button cycles through its options with OK,
        // so the whole selector stays D-pad reachable in one compact row.
        val optionRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        btnFps = tvButton(TvControlUi.optionButtonLabel("帧率", StreamOptions.FPS, selectedFps)) { onFpsCycle() }
        btnQuality = tvButton(TvControlUi.optionButtonLabel("画质", StreamOptions.QUALITY, selectedQuality)) {
            onQualityCycle()
        }
        btnBitrate = tvButton(TvControlUi.optionButtonLabel("码率", StreamOptions.BITRATE, selectedBitrateKbps)) {
            onBitrateCycle()
        }
        for (b in listOf(btnFps, btnQuality, btnBitrate)) {
            b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            b.minimumHeight = dp(44)
            b.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = dp(3)
                marginEnd = dp(3)
            }
            optionRow.addView(b)
        }
        left.addView(
            optionRow,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(4) },
        )

        tvMessage = textView("", 14f, getColor(R.color.rd_warn)).apply {
            visibility = View.GONE
            setPadding(0, dp(6), 0, 0)
        }
        left.addView(
            tvMessage,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT),
        )
        body.addView(
            left,
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 0.36f).apply { marginEnd = dp(14) },
        )

        // Right: remote screen + hint
        val right = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val screenBox = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f,
            )
        }
        ivScreen = ImageView(this).apply {
            scaleType = ImageView.ScaleType.FIT_CENTER
            isFocusable = true
            isFocusableInTouchMode = true
            isClickable = true
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
        ivScreen.setOnKeyListener { _, keyCode, event -> onScreenKey(keyCode, event) }
        screenBox.addView(ivScreen)
        right.addView(screenBox)
        tvHint = textView(TvControlUi.screenHint(false, null), 14f, getColor(R.color.rd_text_dim)).apply {
            gravity = Gravity.CENTER_HORIZONTAL
        }
        right.addView(
            tvHint,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(6) },
        )
        body.addView(
            right,
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 0.64f),
        )
        root.addView(
            body,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f,
            ).apply { bottomMargin = dp(8) },
        )

        // Bottom bar: two rows of focusable buttons (D-pad reachable).
        val btnBack = tvButton("Back") { client?.sendKey(TvControlUi.KEY_BACK) }
        val btnHome = tvButton("Home") { client?.sendKey(TvControlUi.KEY_HOME) }
        val btnEscape = tvButton("Esc") { client?.sendKey(TvControlUi.KEY_ESCAPE) }
        val btnEnter = tvButton("Enter") { client?.sendKey(TvControlUi.KEY_ENTER) }
        btnCenter = tvButton("点击画面中心") { clickCenter() }
        keyButtons.add(btnBack to TvControlUi.KEY_BACK)
        keyButtons.add(btnHome to TvControlUi.KEY_HOME)
        keyButtons.add(btnEscape to TvControlUi.KEY_ESCAPE)
        keyButtons.add(btnEnter to TvControlUi.KEY_ENTER)

        btnFocus = tvButton("聚焦画面") { focusScreen() }
        btnRefresh = tvButton("刷新主机") { refreshHosts() }
        btnForget = tvButton("忘记配对") { onForgetClicked() }
        btnLeave = tvButton("退出控制端") { leave() }

        val bar = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        bar.addView(buttonRow(btnBack, btnHome, btnEscape, btnEnter, btnCenter))
        val row2 = buttonRow(btnFocus, btnRefresh, btnForget, btnLeave)
        bar.addView(
            row2,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) },
        )
        root.addView(
            bar,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT),
        )

        return root
    }

    private fun buttonRow(vararg buttons: Button): LinearLayout {
        val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        for (b in buttons) {
            row.addView(b, rowParams(4, 4, 1f))
        }
        return row
    }

    private fun bindUi() {
        updateOptionButtons()
        // Screen view focus changes: keep hint/notice consistent with the current mode.
        ivScreen.setOnFocusChangeListener { _, hasFocus ->
            if (hasFocus) {
                hideMessage()
            }
        }
    }

    // ---- key events on the remote screen ----------------------------------------------------

    private fun onScreenKey(keyCode: Int, event: KeyEvent): Boolean {
        val snap = lastSnapshot
        if (!snap.inSession) return false
        if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount > 0) {
            // Long-press OK (or any held key) releases the screen focus so the D-pad can move
            // between the on-screen buttons again.
            if (TvControlUi.isCenterKey(keyCode)) {
                focusScreen(false)
                showMessage("已移出画面焦点：方向键可在控件间移动；按「聚焦画面」返回", warn = false)
            }
            return true
        }
        if (event.action == KeyEvent.ACTION_UP) return true
        if (event.action != KeyEvent.ACTION_DOWN) return true

        val c = client ?: return false
        if (keyCode == KeyEvent.KEYCODE_BACK && !TvControlUi.keyEnabled(snap.capabilities, TvControlUi.KEY_BACK)) {
            showError("主机不支持返回键；长按 OK 移出焦点后可用「退出控制端」离开画面")
            return true
        }
        val action = TvControlUi.screenKey(keyCode, snap.capabilities) ?: return false
        when (action) {
            is TvScreenKey.Send -> {
                if (!c.sendKey(action.code)) {
                    showMessage("发送按键 ${action.code} 失败（主机未开放该按键）", warn = true)
                }
            }
            TvScreenKey.CenterClick -> clickCenter()
        }
        return true
    }

    private fun clickCenter() {
        val c = client ?: return
        val fw = frameWidth
        val fh = frameHeight
        if (fw <= 0 || fh <= 0) {
            showMessage("尚未收到远程画面，无法点击画面中心", warn = true)
            return
        }
        val (cx, cy) = TvControlUi.centerPoint(fw, fh)
        if (!c.sendTap(cx.toDouble(), cy.toDouble(), fw, fh)) {
            showMessage("主机未开放指针点击", warn = true)
        }
    }

    private fun focusScreen() {
        if (!lastSnapshot.inSession) {
            showMessage("尚未建立会话：先在左侧选择主机连接", warn = true)
            return
        }
        ivScreen.requestFocus()
        hideMessage()
    }

    private fun focusScreen(hasFocus: Boolean) {
        if (hasFocus) {
            ivScreen.requestFocus()
        } else {
            btnLeave.requestFocus()
        }
    }

    // ---- actions -----------------------------------------------------------------------------

    private fun renderAccountUi() {
        val loggedIn = account != null
        tvAccountStatus.text = if (loggedIn) {
            getString(R.string.account_logged_in, account?.username ?: "")
        } else {
            getString(R.string.account_logged_out)
        }
        accountForm.visibility = if (loggedIn) View.GONE else View.VISIBLE
        btnAccountLogout.visibility = if (loggedIn) View.VISIBLE else View.GONE
        val enabled = !busy
        btnAccountLogin.isEnabled = enabled
        btnAccountRegister.isEnabled = enabled
        btnAccountLogout.isEnabled = enabled
    }

    private fun accountErrorMessage(e: ProtocolException): String = when (e.code) {
        ErrorCode.AUTH_FAILED -> "用户名或密码错误（AUTH_FAILED）"
        ErrorCode.AUTH_REQUIRED -> "请先登录中继账号（AUTH_REQUIRED）"
        ErrorCode.FORBIDDEN -> e.message?.takeIf { it.isNotBlank() }?.let { "注册被拒绝：$it" }
            ?: "邀请码无效或当前不允许注册（FORBIDDEN）"
        ErrorCode.INVALID_REQUEST -> e.message?.takeIf { it.isNotBlank() }?.let { "请求无效：$it" }
            ?: "用户名或密码格式不正确（INVALID_REQUEST）"
        ErrorCode.RATE_LIMITED -> "请求过于频繁（RATE_LIMITED），请稍后再试"
        else -> e.message ?: e.code.wire
    }

    private fun onAccountLoginClicked(register: Boolean) {
        val url = effectiveRelayUrl()
        if (url.isEmpty()) {
            showError("中继地址无效，请先点击上方按钮修改")
            return
        }
        val username = etAccountUsername.text.toString()
        val password = etAccountPassword.text.toString()
        val signupCode = etAccountSignupCode.text.toString().trim().ifEmpty { null }
        AccountValidation.usernameError(username)?.let { showError(it); return }
        AccountValidation.passwordError(password)?.let { showError(it); return }
        if (busy) return
        setBusy(true)
        io {
            try {
                val client = AccountClient(url)
                val session = if (register) {
                    client.register(username, password, signupCode)
                } else {
                    client.login(username, password)
                }
                val creds = AccountCredentials(session.username, session.userToken)
                runCatching { accountStore.save(creds) }
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    account = creds
                    etAccountPassword.setText("")
                    setBusy(false)
                    renderAccountUi()
                    hideMessage()
                    showMessage("已登录账号：${session.username}", warn = false)
                }
            } catch (e: ProtocolException) {
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    setBusy(false)
                    showError("账号操作失败：${accountErrorMessage(e)}")
                }
            }
        }
    }

    private fun onAccountLogoutClicked() {
        if (busy) return
        val current = account
        val url = effectiveRelayUrl()
        runCatching { accountStore.clear() }
        account = null
        etAccountPassword.setText("")
        renderAccountUi()
        hideMessage()
        showMessage(getString(R.string.account_logged_out), warn = false)
        if (current != null && url.isNotEmpty()) {
            io { runCatching { AccountClient(url).logout(current.userToken) } }
        }
    }

    private fun clearAccountForLogin(message: String) {
        runCatching { accountStore.clear() }
        account = null
        setBusy(false)
        renderAccountUi()
        showError(message)
    }

    private fun onClaimClicked() {
        val code = etCode.text.toString().trim()
        if (!Regex("\\d{6}").matches(code)) {
            showError("请输入主机上显示的 6 位数字配对码")
            return
        }
        val url = effectiveRelayUrl()
        if (url.isEmpty()) {
            showError("中继地址无效，请先点击上方按钮修改")
            return
        }
        if (busy) return
        val accountToken = account?.userToken
        if (accountToken.isNullOrBlank()) {
            renderAccountUi()
            showError("请先登录或注册中继账号")
            return
        }
        setBusy(true)
        io {
            try {
                val claimed = ControllerRestClient(url, null).claim(
                    code,
                    controllerName,
                    ControllerPlatform.ANDROID_TV,
                    accountToken = accountToken,
                )
                val creds = claimed.credentials()
                runCatching { credentialStore.save(creds) }
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    credentials = creds
                    restClient = ControllerRestClient(url, creds.controllerToken)
                    busy = false
                    etCode.setText("")
                    hideMessage()
                    tvStatus.text = "配对成功：${claimed.host.name}"
                    renderedHostsSignature = null
                    refreshHosts()
                }
            } catch (e: ProtocolException) {
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    if (e.code == ErrorCode.AUTH_REQUIRED || e.code == ErrorCode.AUTH_FAILED) {
                        clearAccountForLogin("账号登录已失效，请重新登录")
                    } else {
                        setBusy(false)
                        showError("领取配对码失败：${e.message ?: e.code.wire}")
                    }
                }
            }
        }
    }

    private fun onForgetClicked() {
        disconnectAll()
        runCatching { credentialStore.clear() }
        credentials = null
        restClient = null
        hosts = emptyList()
        activeHostId = null
        renderedHostsSignature = null
        renderHosts()
        hideMessage()
        tvStatus.text = "已清除控制端凭据，可重新领取配对码"
    }

    private fun refreshHosts() {
        val creds = credentials
        if (creds == null) {
            renderHosts()
            showMessage("未配对：请先输入配对码", warn = false)
            return
        }
        val url = effectiveRelayUrl()
        if (url.isEmpty()) {
            showError("中继地址无效，请先点击上方按钮修改")
            return
        }
        if (busy) return
        setBusy(true)
        io {
            val rest = restClient ?: ControllerRestClient(url, creds.controllerToken).also { restClient = it }
            rest.token = creds.controllerToken
            val list = rest.listPairings()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                hosts = list
                renderedHostsSignature = null
                setBusy(false)
                hideMessage()
                tvStatus.text = "已配对主机 ${list.size} 台"
            }
        }
    }

    private fun onHostClicked(host: ControllerHost) {
        if (activeHostId == host.deviceId && client != null) {
            disconnectAll()
            activeHostId = null
            autoFocusedSession = null
            renderedHostsSignature = null
            renderHosts()
            ivScreen.setImageDrawable(null)
            frameWidth = 0
            frameHeight = 0
            showMessage("已断开与 ${host.name} 的连接", warn = false)
            btnLeave.requestFocus()
            return
        }
        val creds = credentials
        if (creds == null) {
            showError("请先领取配对码完成配对")
            return
        }
        val url = effectiveRelayUrl()
        if (url.isEmpty()) {
            showError("中继地址无效，请先点击上方按钮修改")
            return
        }
        disconnectAll()
        val rest = ControllerRestClient(url, creds.controllerToken)
        val c = ControllerClient(
            rest = rest,
            credentials = creds,
            clientName = controllerName,
            platform = ControllerPlatform.ANDROID_TV,
            version = BuildConfig.VERSION_NAME,
        )
        c.listener = listener
        restClient = rest
        client = c
        activeHostId = host.deviceId
        autoFocusedSession = null
        showMessage("正在连接 ${host.name}…", warn = false)
        c.connect()
        c.requestSession(host.deviceId, selectedPreset)
        renderedHostsSignature = null
        renderHosts(lastSnapshot)
    }

    private fun onPresetSelected(preset: Preset) {
        selectedPreset = preset
        updatePresetButtons()
        applyStreamChange("画面预设：${TvControlUi.presetLabel(preset)}")
    }

    private fun onFpsCycle() {
        val caps = lastSnapshot.capabilities
        val limit = helloLimitsFps()
        val next = TvControlUi.nextOption(StreamOptions.FPS, selectedFps) {
            StreamOptions.fpsEnabled(it, caps, limit)
        }
        if (next == null) {
            showMessage("当前主机不支持可选帧率", warn = true)
            return
        }
        selectedFps = next.value
        applyStreamChange("帧率：${next.label}")
    }

    private fun onQualityCycle() {
        val next = TvControlUi.nextOption(StreamOptions.QUALITY, selectedQuality) ?: return
        selectedQuality = next.value
        applyStreamChange("画质：${next.label}")
    }

    private fun onBitrateCycle() {
        val next = TvControlUi.nextOption(StreamOptions.BITRATE, selectedBitrateKbps) ?: return
        selectedBitrateKbps = next.value
        applyStreamChange("码率：${next.label}")
    }

    private fun helloLimitsFps(): Int = client?.helloLimits()?.maxStreamFps ?: StreamSpec.FPS_MAX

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

    /**
     * Applies the current selection. A live session always receives a complete spec
     * (preset + fps + long_edge + quality + max_bitrate_kbps) because every configure
     * resolves missing fields from the preset base.
     */
    private fun applyStreamChange(label: String) {
        updateOptionButtons()
        val c = client
        if (c != null && c.currentState.inSession) {
            val ok = pushFullSpec()
            showMessage(if (ok) "已切换$label" else "切换失败", warn = !ok)
        } else {
            showMessage("已选择$label（连接后生效）", warn = false)
        }
    }

    private fun leave() {
        disconnectAll()
        finish()
    }

    private fun editRelayUrl() {
        val input = EditText(this).apply {
            setText(effectiveRelayUrl())
            hint = "http://192.168.1.20:27183"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            isSingleLine = true
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 20f)
            setTextColor(getColor(R.color.rd_text))
        }
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(24), dp(12), dp(24), 0)
            addView(input)
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle("中继地址")
            .setMessage("格式：http://<中继 IP>:<端口>，例如 http://192.168.1.20:27183。修改后需要重新连接主机。")
            .setView(box)
            .setPositiveButton("保存", null)
            .setNegativeButton("取消", null)
            .create()
        dialog.setOnShowListener {
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
                val normalized = TvUiModel.normalizeRelayUrl(input.text.toString())
                if (normalized == null) {
                    input.error = "地址无效，示例：http://192.168.1.20:27183"
                    return@setOnClickListener
                }
                relayUrl = normalized
                getSharedPreferences(PREFS, MODE_PRIVATE).edit().putString(KEY_RELAY_URL, normalized).apply()
                btnRelay.text = "中继：$normalized\n（点击修改）"
                dialog.dismiss()
                if (credentials != null) refreshHosts()
            }
        }
        dialog.show()
    }

    // ---- controller events -------------------------------------------------------------------

    private fun onSnapshot(state: ControllerSnapshot) {
        val enteredSession = state.inSession && !lastSnapshot.inSession
        lastSnapshot = state
        if (enteredSession && hasStreamOverrides()) pushFullSpec()
        tvStatus.text = statusText(state)
        updateGating(state)
        updateOptionButtons()
        val sig = hostsSignature(state)
        if (sig != renderedHostsSignature) {
            renderedHostsSignature = sig
            renderHosts(state)
        }
        val sid = state.sessionId
        if (state.inSession && sid != null && autoFocusedSession != sid) {
            autoFocusedSession = sid
            ivScreen.requestFocus()
            showMessage("会话已建立：方向键 / OK / Back 已发送到主机；长按 OK 可移出画面焦点", warn = false)
        }
        if (!state.inSession && autoFocusedSession != null) {
            autoFocusedSession = null
            if (ivScreen.hasFocus()) btnLeave.requestFocus()
        }
    }

    private fun handleFrame(frame: ControllerFrame) {
        if (!frameInFlight.compareAndSet(false, true)) return
        val bitmap = try {
            BitmapFactory.decodeByteArray(frame.jpeg, 0, frame.jpeg.size)
        } catch (_: Throwable) {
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
        val base = TvControlUi.stageLabel(s.stage)
        if (!s.inSession) {
            val host = s.host?.name ?: hosts.firstOrNull { it.deviceId == activeHostId }?.name
            return if (host != null && s.stage != ControllerStage.READY) "$base · $host" else base
        }
        val parts = ArrayList<String>()
        parts.add(base)
        s.hostName?.let { parts.add(it) }
        val spec = s.streamState?.spec
        TvControlUi.streamSummary(spec, s.streamState?.actualFps ?: 0.0, s.streamState?.actualKbps ?: 0)
            ?.let { parts.add(it) }
        if (s.frameSeq > 0) parts.add("帧 ${s.frameSeq}")
        if (s.dropped > 0) parts.add("丢帧 ${s.dropped}")
        return parts.joinToString(" · ")
    }

    private fun updateGating(s: ControllerSnapshot) {
        val caps = s.capabilities
        val canInput = s.canSendInput
        for ((button, code) in keyButtons) {
            val enabled = canInput && TvControlUi.keyEnabled(caps, code)
            button.isEnabled = enabled
            button.alpha = if (enabled) 1f else 0.4f
        }
        val clickEnabled = canInput && TvControlUi.clickEnabled(caps)
        btnCenter.isEnabled = clickEnabled
        btnCenter.alpha = if (clickEnabled) 1f else 0.4f
        btnFocus.isEnabled = s.inSession
        btnFocus.alpha = if (s.inSession) 1f else 0.4f
        tvHint.text = TvControlUi.screenHint(s.inSession, caps)
    }

    private fun updatePresetButtons() {
        for ((preset, button) in presetButtons) {
            val selected = preset == selectedPreset
            button.text = (if (selected) "● " else "") + TvControlUi.presetLabel(preset)
            button.alpha = if (selected) 1f else 0.65f
        }
    }

    /** Refreshes the fps/quality/bitrate selector labels (and dims fps when the host is capped). */
    private fun updateOptionButtons() {
        if (!::btnFps.isInitialized) return
        btnFps.text = TvControlUi.optionButtonLabel("帧率", StreamOptions.FPS, selectedFps)
        btnQuality.text = TvControlUi.optionButtonLabel("画质", StreamOptions.QUALITY, selectedQuality)
        btnBitrate.text = TvControlUi.optionButtonLabel("码率", StreamOptions.BITRATE, selectedBitrateKbps)
        val caps = lastSnapshot.capabilities
        val limit = helloLimitsFps()
        val fpsSelectable = StreamOptions.FPS.any { it.value != selectedFps && StreamOptions.fpsEnabled(it, caps, limit) }
        btnFps.alpha = if (fpsSelectable) 1f else 0.5f
        val selectedOption = StreamOptions.FPS.firstOrNull { it.value == selectedFps }
        val selectedFpsEnabled = selectedOption == null || StreamOptions.fpsEnabled(selectedOption, caps, limit)
        if (!selectedFpsEnabled && selectedFps != StreamOptions.FOLLOW_PRESET) {
            // Host capability dropped (e.g. root backend): fall back to the preset fps.
            selectedFps = StreamOptions.FOLLOW_PRESET
            btnFps.text = TvControlUi.optionButtonLabel("帧率", StreamOptions.FPS, selectedFps)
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
        return hosts.joinToString(";") { "${it.deviceId}:${it.online}:${it.name}" } +
            "|" + (active ?: "") + "|" + busy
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
        for (host in hosts) {
            val connected = host.deviceId == connectedId
            val label = "${host.name} · ${TvControlUi.onlineLabel(host.online)}" + if (connected) " · 已连接" else ""
            val b = tvButton(label) { onHostClicked(host) }
            b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            b.minimumHeight = dp(48)
            b.isEnabled = host.online || connected
            b.alpha = if (b.isEnabled) 1f else 0.45f
            hostsBox.addView(
                b,
                LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply {
                    topMargin = dp(4)
                    bottomMargin = dp(4)
                },
            )
        }
        updatePresetButtons()
    }

    // ---- helpers -----------------------------------------------------------------------------

    private fun effectiveRelayUrl(): String {
        val fromEdit = runCatching { TvUiModel.normalizeRelayUrl(relayUrl) }.getOrNull()
        if (!fromEdit.isNullOrEmpty()) return fromEdit
        return runCatching { TvUiModel.normalizeRelayUrl(BuildConfig.RD_RELAY_URL) }.getOrNull() ?: ""
    }

    private fun io(work: () -> Unit) {
        Thread {
            try {
                work()
            } catch (t: Throwable) {
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    setBusy(false)
                    showError("操作失败：${t.message ?: t.javaClass.simpleName}")
                }
            }
        }.start()
    }

    private fun disconnectAll() {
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
        btnAccountLogin.isEnabled = !value
        btnAccountRegister.isEnabled = !value
        btnAccountLogout.isEnabled = !value
        renderedHostsSignature = null
        renderHosts()
    }

    private fun showError(text: String) {
        tvMessage.text = "⚠ $text"
        tvMessage.setTextColor(getColor(R.color.rd_error))
        tvMessage.visibility = View.VISIBLE
    }

    private fun showMessage(text: String, warn: Boolean) {
        tvMessage.text = text
        tvMessage.setTextColor(getColor(if (warn) R.color.rd_warn else R.color.rd_text_dim))
        tvMessage.visibility = View.VISIBLE
    }

    private fun hideMessage() {
        if (tvMessage.visibility != View.GONE) {
            tvMessage.text = ""
            tvMessage.visibility = View.GONE
        }
    }

    companion object {
        private const val PREFS = "tv_prefs"
        private const val KEY_RELAY_URL = "relay_url"
        private const val EXTRA_RELAY_URL = "relay_url"
    }
}
