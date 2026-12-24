package com.remotedesktop.tv

import android.app.Activity
import android.app.AlertDialog
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Typeface
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import com.remotedesktop.core.controller.AccountClient
import com.remotedesktop.core.controller.AccountCredentials
import com.remotedesktop.core.controller.AccountValidation
import com.remotedesktop.core.controller.EncryptedAccountCredentialStore
import com.remotedesktop.core.protocol.ErrorCode
import com.remotedesktop.core.protocol.ProtocolException
import com.remotedesktop.tv.control.TvControlActivity
import com.remotedesktop.tv.runtime.TvHostRuntime
import com.remotedesktop.tv.ui.GuideStep
import com.remotedesktop.tv.ui.HostPhase
import com.remotedesktop.tv.ui.TvUiModel
import com.remotedesktop.tv.ui.TvUiState

/**
 * Leanback TV host screen — fully programmatic (no XML layout, no AppCompat dependency), D-pad
 * first: every control is a focusable button reachable with the remote, pairing code is the
 * visual anchor, setup guidance is one line at a time, and a status panel shows the active
 * capture/input backend plus the fallback reason.
 *
 * Flow: 开始托管 (starts [TvHostService]) → 投屏授权 (MediaProjection consent dialog) →
 * 无障碍设置 (system accessibility settings) → 生成配对码 → controller pairs with code.
 * Root devices can switch the mode locally at any time (模式 button cycles auto → root → 非 root).
 */
class TvMainActivity : Activity() {

    private lateinit var pairingCodeView: TextView
    private lateinit var pairingCountdownView: TextView
    private lateinit var guideView: TextView
    private lateinit var relayView: TextView
    private lateinit var hintView: TextView
    private val rowValues = HashMap<String, TextView>()

    private lateinit var generateButton: Button
    private lateinit var hostButton: Button
    private lateinit var modeButton: Button
    private lateinit var projectionButton: Button
    private lateinit var a11yButton: Button
    private lateinit var revokeButton: Button
    private lateinit var relayButton: Button
    private lateinit var controlButton: Button
    private lateinit var accountButton: Button

    private var relayUrl: String = ""
    private var accountUsername: String? = null
    private var accountBusy = false
    private var hintText: String? = null
    private var hintUntil = 0L
    private var renderedOnce = false
    private val mainHandler = Handler(Looper.getMainLooper())

    private val listener: (TvUiState) -> Unit = { s -> runOnUiThread { render(s) } }

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            when (intent?.action) {
                TvHostRuntime.ACTION_REQUEST_CONSENT -> launchConsent()
                TvHostRuntime.ACTION_SHOW_A11Y_HINT ->
                    showHint("无障碍未开启：当前仅能观看，开启后才能发送 D-pad 按键")
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val prefs = getSharedPreferences(PREFS, MODE_PRIVATE)
        relayUrl = TvUiModel.normalizeRelayUrl(intent?.getStringExtra(EXTRA_RELAY_URL) ?: "")
            ?: prefs.getString(KEY_RELAY_URL, null)
            ?: BuildConfig.RD_RELAY_URL
        accountUsername = runCatching { EncryptedAccountCredentialStore(this).load()?.username }.getOrNull()
        setContentView(buildRoot())
    }

    override fun onStart() {
        super.onStart()
        val filter = IntentFilter().apply {
            addAction(TvHostRuntime.ACTION_REQUEST_CONSENT)
            addAction(TvHostRuntime.ACTION_SHOW_A11Y_HINT)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            registerReceiver(receiver, filter)
        }
        TvHostRuntime.addListener(listener)
        render(TvHostRuntime.state())
    }

    override fun onStop() {
        TvHostRuntime.removeListener(listener)
        try {
            unregisterReceiver(receiver)
        } catch (_: Exception) {
        }
        super.onStop()
    }

    override fun onResume() {
        super.onResume()
        // Returning from the accessibility settings screen or the consent dialog: re-check now.
        TvHostRuntime.recheckPermissions()
    }

    // ---------------------------------------------------------------------------------------
    // Programmatic Leanback UI
    // ---------------------------------------------------------------------------------------

    private fun dp(value: Int): Int =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, value.toFloat(), resources.displayMetrics).toInt()

    private fun textView(text: String, sizeSp: Float, color: Int, bold: Boolean = false): TextView {
        return TextView(this).apply {
            this.text = text
            setTextSize(TypedValue.COMPLEX_UNIT_SP, sizeSp)
            setTextColor(color)
            if (bold) typeface = Typeface.DEFAULT_BOLD
            setLineSpacing(0f, 1.15f)
        }
    }

    private fun tvButton(text: String, onClick: () -> Unit): Button {
        return Button(this).apply {
            this.text = text
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 19f)
            setTextColor(getColorStateList(R.color.button_text))
            background = getDrawable(R.drawable.button_background)
            isFocusable = true
            isFocusableInTouchMode = true
            isClickable = true
            setPadding(dp(16), dp(10), dp(16), dp(10))
            minimumHeight = dp(60)
            stateListAnimator = null
            id = View.generateViewId()
            setOnClickListener { onClick() }
        }
    }

    private fun buttonRow(vararg buttons: Button): LinearLayout {
        val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        for (b in buttons) {
            val lp = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            lp.marginStart = dp(5)
            lp.marginEnd = dp(5)
            row.addView(b, lp)
        }
        return row
    }

    private fun addRow(parent: LinearLayout, label: String, key: String) {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(5) }
        }
        val labelView = TextView(this).apply {
            text = label
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            setTextColor(getColor(R.color.rd_text_dim))
            layoutParams = LinearLayout.LayoutParams(dp(104), ViewGroup.LayoutParams.WRAP_CONTENT)
        }
        val valueView = TextView(this).apply {
            text = "—"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            setTextColor(getColor(R.color.rd_text))
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        row.addView(labelView)
        row.addView(valueView)
        parent.addView(row)
        rowValues[key] = valueView
    }

    private fun buildRoot(): View {
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(getColor(R.color.rd_background))
            setPadding(dp(44), dp(24), dp(44), dp(20))
            fitsSystemWindows = true
        }

        // Header: app title + current relay address
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        header.addView(
            textView(getString(R.string.app_name), 30f, getColor(R.color.rd_text), bold = true),
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f),
        )
        relayView = textView("中继：—", 18f, getColor(R.color.rd_text_dim)).apply { gravity = Gravity.END }
        header.addView(relayView)
        root.addView(
            header,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(12) },
        )

        // Body: left = pairing + guide, right = host status
        val body = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        val left = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        val pairingCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            background = getDrawable(R.drawable.panel_background)
            setPadding(dp(24), dp(18), dp(24), dp(20))
        }
        pairingCard.addView(textView(getString(R.string.pairing_title), 20f, getColor(R.color.rd_text_dim)))
        pairingCodeView = TextView(this).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 84f)
            setTextColor(getColor(R.color.rd_accent))
            typeface = Typeface.create(Typeface.MONOSPACE, Typeface.BOLD)
            letterSpacing = 0.12f
            gravity = Gravity.CENTER
            text = "— — —"
        }
        pairingCard.addView(
            pairingCodeView,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(2) },
        )
        pairingCountdownView = TextView(this).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 22f)
            setTextColor(getColor(R.color.rd_text_dim))
            gravity = Gravity.CENTER
            text = "开始托管后可生成配对码"
        }
        pairingCard.addView(
            pairingCountdownView,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT),
        )
        generateButton = tvButton("生成配对码") { TvHostRuntime.requestNewPairingCode() }
        pairingCard.addView(
            generateButton,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(12) },
        )
        left.addView(
            pairingCard,
            LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT),
        )

        val guideCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = getDrawable(R.drawable.panel_background)
            setPadding(dp(22), dp(14), dp(22), dp(16))
        }
        guideCard.addView(textView("设置向导", 19f, getColor(R.color.rd_text_dim)))
        guideView = textView("—", 21f, getColor(R.color.rd_text))
        guideCard.addView(
            guideView,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(6) },
        )
        left.addView(
            guideCard,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(14) },
        )
        body.addView(
            left,
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1.08f).apply { marginEnd = dp(16) },
        )

        val right = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = getDrawable(R.drawable.panel_background)
            setPadding(dp(22), dp(16), dp(22), dp(16))
        }
        right.addView(textView("主机状态", 22f, getColor(R.color.rd_text), bold = true))
        addRow(right, "模式", "mode")
        addRow(right, "回退原因", "fallback")
        addRow(right, "root 可用", "root")
        addRow(right, "采集", "capture")
        addRow(right, "输入", "input")
        addRow(right, "按键", "keys")
        addRow(right, "会话", "session")
        addRow(right, "连接", "status")
        hintView = textView("", 16f, getColor(R.color.rd_warn)).apply { visibility = View.GONE }
        right.addView(
            hintView,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) },
        )
        body.addView(
            right,
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 0.92f),
        )
        root.addView(
            body,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(10) },
        )

        // Bottom: two rows of three buttons, DPAD reachable in a 3x2 grid.
        hostButton = tvButton("开始托管") { onHostClicked() }
        modeButton = tvButton("模式：自动") {
            modeButton.setTextSize(TypedValue.COMPLEX_UNIT_SP, 19f)
            TvHostRuntime.cycleMode()
        }
        projectionButton = tvButton("投屏授权") { launchConsent() }
        a11yButton = tvButton("无障碍设置") { openAccessibilitySettings() }
        revokeButton = tvButton("撤销全部配对") { confirmRevokeAll() }
        relayButton = tvButton("修改中继地址") { editRelayUrl() }
        // Controller mode: this TV drives another paired host (phone or TV). Opens TvControlActivity.
        controlButton = tvButton(getString(R.string.action_open_controller)) {
            startActivity(Intent(this, TvControlActivity::class.java))
        }
        accountButton = tvButton(getString(R.string.account_action_login)) { showAccountDialog() }

        val bar = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        bar.addView(buttonRow(hostButton, modeButton, projectionButton))
        bar.addView(
            buttonRow(a11yButton, revokeButton, relayButton),
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) },
        )
        bar.addView(
            buttonRow(controlButton, accountButton),
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) },
        )
        root.addView(
            bar,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(6) },
        )

        wireFocus()
        return root
    }

    private fun wireFocus() {
        generateButton.nextFocusDownId = hostButton.id
        hostButton.nextFocusUpId = generateButton.id

        hostButton.nextFocusRightId = modeButton.id
        modeButton.nextFocusRightId = projectionButton.id
        projectionButton.nextFocusRightId = hostButton.id
        hostButton.nextFocusLeftId = projectionButton.id
        modeButton.nextFocusLeftId = hostButton.id
        projectionButton.nextFocusLeftId = modeButton.id

        a11yButton.nextFocusRightId = revokeButton.id
        revokeButton.nextFocusRightId = relayButton.id
        relayButton.nextFocusRightId = a11yButton.id
        a11yButton.nextFocusLeftId = relayButton.id
        revokeButton.nextFocusLeftId = a11yButton.id
        relayButton.nextFocusLeftId = revokeButton.id

        hostButton.nextFocusDownId = a11yButton.id
        modeButton.nextFocusDownId = revokeButton.id
        projectionButton.nextFocusDownId = relayButton.id
        a11yButton.nextFocusUpId = hostButton.id
        revokeButton.nextFocusUpId = modeButton.id
        relayButton.nextFocusUpId = projectionButton.id

        // Third row: controller mode entry. D-pad down from the second row reaches it.
        controlButton.nextFocusUpId = a11yButton.id
        accountButton.nextFocusUpId = a11yButton.id
        controlButton.nextFocusRightId = accountButton.id
        accountButton.nextFocusLeftId = controlButton.id
        a11yButton.nextFocusDownId = controlButton.id
        revokeButton.nextFocusDownId = controlButton.id
        relayButton.nextFocusDownId = controlButton.id
    }

    // ---------------------------------------------------------------------------------------
    // Rendering
    // ---------------------------------------------------------------------------------------

    private fun setRow(key: String, value: String) {
        rowValues[key]?.text = value
    }

    private fun render(s: TvUiState) {
        relayView.text = "中继：${s.relayUrl.ifEmpty { relayUrl }}"

        val code = s.pairingCode
        pairingCodeView.text = when {
            code == null -> "— — —"
            code.length == 6 -> "${code.substring(0, 3)} ${code.substring(3)}"
            else -> code
        }
        pairingCountdownView.text = when {
            code == null -> if (s.phase == HostPhase.HOSTING) "点击「生成配对码」创建 6 位配对码" else "开始托管后可生成配对码"
            s.pairingRemainingS > 0 -> "剩余 ${TvUiModel.formatRemaining(s.pairingRemainingS)}"
            else -> "已过期，请重新生成"
        }
        generateButton.isEnabled = s.phase == HostPhase.HOSTING

        val step = TvUiModel.guideStep(s)
        val guide = TvUiModel.guideLabel(step)
        guideView.text = if (TvUiModel.isWatchOnly(s.active, s.keys) && step != GuideStep.CONNECTED) {
            "$guide\n（当前：仅观看，不能发送按键）"
        } else {
            guide
        }

        setRow("mode", "请求 ${TvUiModel.modeLabel(s.requested)} · 生效 ${TvUiModel.activeLabel(s.active)}")
        setRow("fallback", TvUiModel.fallbackLabel(s.fallbackReason))
        setRow(
            "root",
            when (s.rootAvailable) {
                true -> "是"
                false -> "否"
                null -> "未探测"
            },
        )
        setRow(
            "capture",
            if (s.maxFps > 0) {
                "${TvUiModel.captureLabel(s.captureBackend)}（≤${s.maxFps} fps · 长边 ${s.maxLongEdge}）"
            } else {
                TvUiModel.captureLabel(s.captureBackend)
            },
        )
        setRow("input", TvUiModel.inputSummary(s))
        setRow("keys", TvUiModel.keysLabel(s.keys))
        setRow("session", TvUiModel.sessionLabel(s))
        setRow("status", s.statusLine.ifEmpty { "—" })

        val err = s.lastError
        val hint = hintText
        when {
            err != null -> {
                hintView.text = "⚠ $err"
                hintView.setTextColor(getColor(R.color.rd_error))
                hintView.visibility = View.VISIBLE
            }
            hint != null && System.currentTimeMillis() < hintUntil -> {
                hintView.text = "提示：$hint"
                hintView.setTextColor(getColor(R.color.rd_warn))
                hintView.visibility = View.VISIBLE
            }
            else -> hintView.visibility = View.GONE
        }

        hostButton.text = when (s.phase) {
            HostPhase.HOSTING -> "停止托管"
            HostPhase.CONNECTING -> "取消连接"
            else -> "开始托管"
        }
        modeButton.text = "模式：${TvUiModel.modeLabel(s.requested)}"
        projectionButton.text = if (s.projectionAuthorized) "投屏已授权 · 重新授权" else "投屏授权"
        revokeButton.text = "撤销全部配对"
        accountButton.text = if (accountUsername != null) {
            "账号：${accountUsername}（点击管理）"
        } else {
            getString(R.string.account_action_login)
        }

        if (!renderedOnce) {
            renderedOnce = true
            val target = when {
                s.phase != HostPhase.HOSTING -> hostButton
                s.pairingCode == null -> generateButton
                !s.projectionAuthorized -> projectionButton
                else -> projectionButton
            }
            target.requestFocus()
        }
    }

    private fun showHint(text: String) {
        hintText = text
        hintUntil = System.currentTimeMillis() + 8000L
        runOnUiThread {
            hintView.text = "提示：$text"
            hintView.setTextColor(getColor(R.color.rd_warn))
            hintView.visibility = View.VISIBLE
            mainHandler.postDelayed({
                if (hintText == text && System.currentTimeMillis() >= hintUntil) {
                    hintText = null
                    render(TvHostRuntime.state())
                }
            }, 8000L)
        }
    }

    // ---------------------------------------------------------------------------------------
    // Button handlers
    // ---------------------------------------------------------------------------------------

    private fun onHostClicked() {
        val phase = TvHostRuntime.state().phase
        if (phase == HostPhase.HOSTING || phase == HostPhase.CONNECTING) stopHost() else startHost()
    }

    private fun startHost() {
        val url = TvUiModel.normalizeRelayUrl(relayUrl)
        if (url == null) {
            showHint("中继地址无效，请先点「修改中继地址」")
            return
        }
        relayUrl = url
        getSharedPreferences(PREFS, MODE_PRIVATE).edit().putString(KEY_RELAY_URL, url).apply()
        val i = Intent(this, TvHostService::class.java)
            .setAction(TvHostService.ACTION_START)
            .putExtra(TvHostService.EXTRA_RELAY_URL, url)
        startService(i)
    }

    private fun stopHost() {
        stopService(Intent(this, TvHostService::class.java).setAction(TvHostService.ACTION_STOP))
        TvHostRuntime.stop()
    }

    /** Launches the system MediaProjection consent dialog (Android 14: mandatory per session). */
    private fun launchConsent() {
        val pm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        try {
            @Suppress("DEPRECATION")
            startActivityForResult(pm.createScreenCaptureIntent(), REQ_PROJECTION)
        } catch (e: Exception) {
            showHint("无法打开投屏授权弹窗：${e.javaClass.simpleName}")
            TvHostRuntime.onProjectionConsent(Activity.RESULT_CANCELED, null)
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION")
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQ_PROJECTION) {
            TvHostRuntime.onProjectionConsent(resultCode, data)
        }
    }

    private fun openAccessibilitySettings() {
        val candidates = listOf(
            Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS),
            Intent(Settings.ACTION_SETTINGS),
        )
        for (i in candidates) {
            try {
                i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                startActivity(i)
                return
            } catch (_: Exception) {
            }
        }
        showHint("请在系统设置 → 无障碍 中开启「Remote Desktop TV input」")
    }

    private fun confirmRevokeAll() {
        AlertDialog.Builder(this)
            .setTitle("撤销全部配对")
            .setMessage("将撤销所有已配对的控制端，它们需要重新输入新的配对码。")
            .setPositiveButton("撤销") { _, _ -> TvHostRuntime.revokeAllControllers() }
            .setNegativeButton("取消", null)
            .show()
    }

    private fun editRelayUrl() {
        val input = EditText(this).apply {
            setText(relayUrl)
            hint = "http://192.168.1.20:27183"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            isSingleLine = true
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 20f)
            setTextColor(getColor(R.color.rd_text))
        }
        val pad = dp(24)
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad / 2, pad, 0)
            addView(input)
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle("中继地址")
            .setMessage("格式：http://<中继 IP>:<端口>，例如 http://192.168.1.20:27183。保存后会自动重新托管。")
            .setView(box)
            .setPositiveButton("保存并应用", null)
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
                dialog.dismiss()
                val phase = TvHostRuntime.state().phase
                if (phase == HostPhase.HOSTING || phase == HostPhase.CONNECTING) {
                    // startHost() → service onStartCommand → runtime.start(newUrl): the runtime
                    // tears down the old stack and restarts against the new relay.
                    startHost()
                } else {
                    showHint("中继地址已保存：$normalized")
                    render(TvHostRuntime.state())
                }
            }
        }
        dialog.show()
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

    private fun showAccountDialog() {
        val current = accountUsername
        if (current != null) {
            AlertDialog.Builder(this)
                .setTitle(getString(R.string.account_section))
                .setMessage(getString(R.string.account_logged_in, current))
                .setPositiveButton(getString(R.string.account_action_logout)) { _, _ -> logoutAccount() }
                .setNegativeButton("取消", null)
                .show()
            return
        }
        val pad = dp(24)
        val username = EditText(this).apply {
            hint = getString(R.string.account_hint_username)
            inputType = InputType.TYPE_CLASS_TEXT
            isSingleLine = true
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            setTextColor(getColor(R.color.rd_text))
        }
        val password = EditText(this).apply {
            hint = getString(R.string.account_hint_password)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            isSingleLine = true
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            setTextColor(getColor(R.color.rd_text))
        }
        val signup = EditText(this).apply {
            hint = getString(R.string.account_hint_signup_code)
            inputType = InputType.TYPE_CLASS_TEXT
            isSingleLine = true
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            setTextColor(getColor(R.color.rd_text))
        }
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad / 2, pad, 0)
            addView(username)
            addView(password)
            addView(signup)
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle(getString(R.string.account_section))
            .setView(box)
            .setPositiveButton(getString(R.string.account_action_login), null)
            .setNeutralButton(getString(R.string.account_action_register), null)
            .setNegativeButton("取消", null)
            .create()
        dialog.setOnShowListener {
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
                if (submitAccount(false, username.text.toString(), password.text.toString(), signup.text.toString())) {
                    dialog.dismiss()
                }
            }
            dialog.getButton(AlertDialog.BUTTON_NEUTRAL).setOnClickListener {
                if (submitAccount(true, username.text.toString(), password.text.toString(), signup.text.toString())) {
                    dialog.dismiss()
                }
            }
        }
        dialog.show()
    }

    private fun submitAccount(register: Boolean, username: String, password: String, signupCode: String): Boolean {
        if (accountBusy) return false
        val url = TvUiModel.normalizeRelayUrl(relayUrl)
        if (url == null) {
            showHint("中继地址无效，请先点「修改中继地址」")
            return false
        }
        AccountValidation.usernameError(username)?.let { showHint(it); return false }
        AccountValidation.passwordError(password)?.let { showHint(it); return false }
        accountBusy = true
        showHint(if (register) "正在注册账号…" else "正在登录账号…")
        val code = signupCode.trim().ifEmpty { null }
        Thread {
            try {
                val client = AccountClient(url)
                val session = if (register) client.register(username, password, code) else client.login(username, password)
                runCatching {
                    EncryptedAccountCredentialStore(this).save(AccountCredentials(session.username, session.userToken))
                }
                runOnUiThread {
                    accountBusy = false
                    accountUsername = session.username
                    render(TvHostRuntime.state())
                    showHint("已登录账号：${session.username}")
                }
            } catch (e: ProtocolException) {
                runOnUiThread {
                    accountBusy = false
                    showHint("账号操作失败：${accountErrorMessage(e)}")
                }
            } catch (t: Throwable) {
                runOnUiThread {
                    accountBusy = false
                    showHint("账号操作失败：${t.message ?: t.javaClass.simpleName}")
                }
            }
        }.start()
        return true
    }

    private fun logoutAccount() {
        if (accountBusy) return
        val url = TvUiModel.normalizeRelayUrl(relayUrl)
        val token = runCatching { EncryptedAccountCredentialStore(this).load()?.userToken }.getOrNull()
        runCatching { EncryptedAccountCredentialStore(this).clear() }
        accountUsername = null
        render(TvHostRuntime.state())
        showHint(getString(R.string.account_logged_out))
        if (token != null && url != null) {
            Thread { runCatching { AccountClient(url).logout(token) } }.start()
        }
    }

    companion object {
        private const val PREFS = "tv_prefs"
        private const val KEY_RELAY_URL = "relay_url"
        private const val EXTRA_RELAY_URL = "relay_url"
        private const val REQ_PROJECTION = 41
    }
}
