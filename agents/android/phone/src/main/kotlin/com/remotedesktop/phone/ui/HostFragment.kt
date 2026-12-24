package com.remotedesktop.phone.ui

import android.os.Bundle
import android.view.View
import android.widget.EditText
import android.widget.RadioGroup
import android.widget.TextView
import androidx.fragment.app.Fragment
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import com.google.android.material.button.MaterialButton
import com.google.android.material.materialswitch.MaterialSwitch
import com.remotedesktop.core.protocol.Mode
import com.remotedesktop.phone.HostPhase
import com.remotedesktop.phone.PhoneApp
import com.remotedesktop.phone.PhoneRuntime
import com.remotedesktop.phone.PhoneText
import com.remotedesktop.phone.PhoneUiState
import com.remotedesktop.phone.R
import kotlinx.coroutines.launch
import java.util.Locale

/**
 * Host dashboard: lifecycle controls, backend mode switching (auto/root/nonroot + remote switch
 * policy), permission grants and live capability/stream status. Renders from
 * [PhoneRuntime.state].
 */
class HostFragment : Fragment(R.layout.fragment_host) {

    private val runtime: PhoneRuntime get() = (requireActivity().application as PhoneApp).runtime

    private lateinit var tvPhase: TextView
    private lateinit var tvSession: TextView
    private lateinit var tvDevice: TextView
    private lateinit var tvRelay: TextView
    private lateinit var tvStream: TextView
    private lateinit var tvError: TextView
    private lateinit var tvStatus: TextView
    private lateinit var btnStartHost: MaterialButton
    private lateinit var btnStopHost: MaterialButton
    private lateinit var btnOpenPairing: MaterialButton
    private lateinit var rgMode: RadioGroup
    private lateinit var swRemoteSwitch: MaterialSwitch
    private lateinit var tvRequested: TextView
    private lateinit var tvActive: TextView
    private lateinit var tvRoot: TextView
    private lateinit var tvFallback: TextView
    private lateinit var tvProjection: TextView
    private lateinit var btnGrantProjection: MaterialButton
    private lateinit var tvAccessibility: TextView
    private lateinit var btnOpenAccessibility: MaterialButton
    private lateinit var tvCapture: TextView
    private lateinit var tvInput: TextView
    private lateinit var btnForget: MaterialButton
    private lateinit var tvAccountStatus: TextView
    private lateinit var accountForm: View
    private lateinit var etAccountUsername: EditText
    private lateinit var etAccountPassword: EditText
    private lateinit var etAccountSignupCode: EditText
    private lateinit var btnAccountLogin: MaterialButton
    private lateinit var btnAccountRegister: MaterialButton
    private lateinit var btnAccountLogout: MaterialButton

    /** True while [render] writes widgets, so listeners don't echo the state back as user input. */
    private var rendering = false

    override fun onViewCreated(view: View, savedInstanceState: Bundle?) {
        super.onViewCreated(view, savedInstanceState)
        tvPhase = view.findViewById(R.id.tvPhase)
        tvSession = view.findViewById(R.id.tvSession)
        tvDevice = view.findViewById(R.id.tvDevice)
        tvRelay = view.findViewById(R.id.tvRelay)
        tvStream = view.findViewById(R.id.tvStream)
        tvError = view.findViewById(R.id.tvError)
        tvStatus = view.findViewById(R.id.tvStatus)
        btnStartHost = view.findViewById(R.id.btnStartHost)
        btnStopHost = view.findViewById(R.id.btnStopHost)
        btnOpenPairing = view.findViewById(R.id.btnOpenPairing)
        rgMode = view.findViewById(R.id.rgMode)
        swRemoteSwitch = view.findViewById(R.id.swRemoteSwitch)
        tvRequested = view.findViewById(R.id.tvRequested)
        tvActive = view.findViewById(R.id.tvActive)
        tvRoot = view.findViewById(R.id.tvRoot)
        tvFallback = view.findViewById(R.id.tvFallback)
        tvProjection = view.findViewById(R.id.tvProjection)
        btnGrantProjection = view.findViewById(R.id.btnGrantProjection)
        tvAccessibility = view.findViewById(R.id.tvAccessibility)
        btnOpenAccessibility = view.findViewById(R.id.btnOpenAccessibility)
        tvCapture = view.findViewById(R.id.tvCapture)
        tvInput = view.findViewById(R.id.tvInput)
        btnForget = view.findViewById(R.id.btnForget)
        tvAccountStatus = view.findViewById(R.id.tvAccountStatus)
        accountForm = view.findViewById(R.id.accountForm)
        etAccountUsername = view.findViewById(R.id.etAccountUsername)
        etAccountPassword = view.findViewById(R.id.etAccountPassword)
        etAccountSignupCode = view.findViewById(R.id.etAccountSignupCode)
        btnAccountLogin = view.findViewById(R.id.btnAccountLogin)
        btnAccountRegister = view.findViewById(R.id.btnAccountRegister)
        btnAccountLogout = view.findViewById(R.id.btnAccountLogout)

        btnStartHost.setOnClickListener { runtime.startHost() }
        btnStopHost.setOnClickListener { runtime.stopHost() }
        btnOpenPairing.setOnClickListener { runtime.setShowPairing(true) }
        btnGrantProjection.setOnClickListener { runtime.requestProjectionConsent() }
        btnOpenAccessibility.setOnClickListener { runtime.openAccessibilitySettings() }
        btnForget.setOnClickListener { runtime.forgetDevice() }
        btnAccountLogin.setOnClickListener {
            runtime.loginAccount(etAccountUsername.text.toString(), etAccountPassword.text.toString())
        }
        btnAccountRegister.setOnClickListener {
            runtime.registerAccount(
                etAccountUsername.text.toString(),
                etAccountPassword.text.toString(),
                etAccountSignupCode.text.toString(),
            )
        }
        btnAccountLogout.setOnClickListener { runtime.logoutAccount() }

        rgMode.setOnCheckedChangeListener { _, checkedId ->
            if (rendering) return@setOnCheckedChangeListener
            val mode = when (checkedId) {
                R.id.rbRoot -> Mode.ROOT
                R.id.rbNonRoot -> Mode.NONROOT
                else -> Mode.AUTO
            }
            runtime.setMode(mode)
        }
        swRemoteSwitch.setOnCheckedChangeListener { _, isChecked ->
            if (rendering) return@setOnCheckedChangeListener
            runtime.setRemoteSwitchAllowed(isChecked)
        }

        viewLifecycleOwner.lifecycleScope.launch {
            viewLifecycleOwner.repeatOnLifecycle(Lifecycle.State.STARTED) {
                runtime.state.collect { render(it) }
            }
        }
    }

    private fun render(s: PhoneUiState) {
        rendering = true
        try {
            tvPhase.text = PhoneText.describePhase(s.hostPhase, s.sessionActive)
            tvSession.text = if (s.sessionActive) "进行中（${s.sessionId ?: "-"}）" else "空闲"
            tvDevice.text = "${s.deviceName} · ${s.deviceId}"
            tvRelay.text = s.relayUrl
            tvStream.text = if (s.sessionActive) {
                "预设 ${s.streamPreset.ifEmpty { "-" }} · ${s.streamFps}fps · 长边 ${s.streamLongEdge}px · " +
                    "实际 ${String.format(Locale.US, "%.1f", s.streamActualFps)}fps · 帧 ${s.streamFrameSeq} · " +
                    "丢帧 ${s.streamDropped} · 自适应 ${s.streamAdaptive}"
            } else {
                "无会话"
            }
            if (s.error.isNotEmpty()) {
                tvError.text = s.error
                tvError.visibility = View.VISIBLE
            } else {
                tvError.visibility = View.GONE
            }
            tvStatus.text = s.status

            tvAccountStatus.text = if (s.accountLoggedIn) {
                getString(R.string.account_status_logged_in, s.accountUsername)
            } else {
                getString(R.string.account_status_logged_out)
            }
            accountForm.visibility = if (s.accountLoggedIn) View.GONE else View.VISIBLE
            btnAccountLogout.visibility = if (s.accountLoggedIn) View.VISIBLE else View.GONE
            btnAccountLogin.isEnabled = !s.busy
            btnAccountRegister.isEnabled = !s.busy
            btnAccountLogout.isEnabled = !s.busy

            when (s.requestedMode) {
                "root" -> rgMode.check(R.id.rbRoot)
                "nonroot" -> rgMode.check(R.id.rbNonRoot)
                else -> rgMode.check(R.id.rbAuto)
            }
            swRemoteSwitch.isChecked = s.remoteSwitchAllowed

            tvRequested.text = PhoneText.describeRequestedMode(s.requestedMode)
            tvActive.text = PhoneText.describeBackend(s.activeBackend)
            tvRoot.text = PhoneText.describeRootAvailability(s.rootAvailable, s.rootFailCount)
            tvFallback.text = PhoneText.describeFallback(s.fallbackReason)

            tvProjection.text = if (s.projectionAuthorized) "已授权" else "未授权（非 Root 采集需要）"
            tvAccessibility.text = if (s.accessibilityEnabled) "已启用" else "未启用（非 Root 注入需要）"
            tvCapture.text = PhoneText.describeCapture(s.captureBackend)
            tvInput.text = PhoneText.describeInput(s.pointer, s.keys, s.keyInjection, s.textInjection)

            val running = s.hostPhase != HostPhase.STOPPED
            btnStartHost.isEnabled = s.paired && !running
            btnStopHost.isEnabled = running
            btnGrantProjection.isEnabled = !s.projectionAuthorized && !s.consentRequested
            btnOpenAccessibility.isEnabled = !s.accessibilityEnabled
            btnForget.isEnabled = !s.busy
        } finally {
            rendering = false
        }
    }
}
