package com.remotedesktop.phone.ui

import android.graphics.Bitmap
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.fragment.app.Fragment
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import com.google.android.material.button.MaterialButton
import com.remotedesktop.phone.ControllerUi
import com.remotedesktop.phone.PairingQr
import com.remotedesktop.phone.PhoneApp
import com.remotedesktop.phone.PhoneRuntime
import com.remotedesktop.phone.PhoneText
import com.remotedesktop.phone.PhoneUiState
import com.remotedesktop.phone.R
import kotlinx.coroutines.launch
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Relay/device registration, pairing code + QR, and the list of paired controllers.
 * Renders from [PhoneRuntime.state]; user edits are pushed back through runtime methods.
 */
class PairFragment : Fragment(R.layout.fragment_pair) {

    private val runtime: PhoneRuntime get() = (requireActivity().application as PhoneApp).runtime

    private lateinit var etRelayUrl: EditText
    private lateinit var etDeviceName: EditText
    private lateinit var etEnrollSecret: EditText
    private lateinit var tvDeviceId: TextView
    private lateinit var tvPairCode: TextView
    private lateinit var tvPairCountdown: TextView
    private lateinit var ivQr: ImageView
    private lateinit var llControllers: LinearLayout
    private lateinit var tvControllersEmpty: TextView
    private lateinit var tvPairStatus: TextView
    private lateinit var tvPairError: TextView
    private lateinit var btnSave: MaterialButton
    private lateinit var btnRegister: MaterialButton
    private lateinit var btnNewCode: MaterialButton
    private lateinit var btnRefreshControllers: MaterialButton
    private lateinit var btnBackToHost: MaterialButton
    private lateinit var btnForget: MaterialButton
    private lateinit var tvAccountStatus: TextView
    private lateinit var accountForm: View
    private lateinit var etAccountUsername: EditText
    private lateinit var etAccountPassword: EditText
    private lateinit var etAccountSignupCode: EditText
    private lateinit var btnAccountLogin: MaterialButton
    private lateinit var btnAccountRegister: MaterialButton
    private lateinit var btnAccountLogout: MaterialButton

    private var fieldsInitialized = false
    private var lastControllers: List<ControllerUi>? = null
    private var lastQrPayload: String? = null
    private var lastQrBitmap: Bitmap? = null

    private val handler = Handler(Looper.getMainLooper())
    private val autoRefresh = object : Runnable {
        override fun run() {
            runtime.refreshControllers(manual = false)
            handler.postDelayed(this, AUTO_REFRESH_MS)
        }
    }

    override fun onViewCreated(view: View, savedInstanceState: Bundle?) {
        super.onViewCreated(view, savedInstanceState)
        etRelayUrl = view.findViewById(R.id.etRelayUrl)
        etDeviceName = view.findViewById(R.id.etDeviceName)
        etEnrollSecret = view.findViewById(R.id.etEnrollSecret)
        tvDeviceId = view.findViewById(R.id.tvDeviceId)
        tvPairCode = view.findViewById(R.id.tvPairCode)
        tvPairCountdown = view.findViewById(R.id.tvPairCountdown)
        ivQr = view.findViewById(R.id.ivQr)
        llControllers = view.findViewById(R.id.llControllers)
        tvControllersEmpty = view.findViewById(R.id.tvControllersEmpty)
        tvPairStatus = view.findViewById(R.id.tvPairStatus)
        tvPairError = view.findViewById(R.id.tvPairError)
        btnSave = view.findViewById(R.id.btnSave)
        btnRegister = view.findViewById(R.id.btnRegister)
        btnNewCode = view.findViewById(R.id.btnNewCode)
        btnRefreshControllers = view.findViewById(R.id.btnRefreshControllers)
        btnBackToHost = view.findViewById(R.id.btnBackToHost)
        btnForget = view.findViewById(R.id.btnForget)
        tvAccountStatus = view.findViewById(R.id.tvAccountStatus)
        accountForm = view.findViewById(R.id.accountForm)
        etAccountUsername = view.findViewById(R.id.etAccountUsername)
        etAccountPassword = view.findViewById(R.id.etAccountPassword)
        etAccountSignupCode = view.findViewById(R.id.etAccountSignupCode)
        btnAccountLogin = view.findViewById(R.id.btnAccountLogin)
        btnAccountRegister = view.findViewById(R.id.btnAccountRegister)
        btnAccountLogout = view.findViewById(R.id.btnAccountLogout)

        btnSave.setOnClickListener {
            pushFields()
            runtime.setStatus("设置已保存")
        }
        btnRegister.setOnClickListener {
            pushFields()
            runtime.registerDevice()
        }
        btnNewCode.setOnClickListener {
            pushFields()
            runtime.createPairingCode()
        }
        btnRefreshControllers.setOnClickListener { runtime.refreshControllers(manual = true) }
        btnBackToHost.setOnClickListener { runtime.setShowPairing(false) }
        btnForget.setOnClickListener { runtime.forgetDevice() }
        btnAccountLogin.setOnClickListener {
            pushFields()
            runtime.loginAccount(etAccountUsername.text.toString(), etAccountPassword.text.toString())
        }
        btnAccountRegister.setOnClickListener {
            pushFields()
            runtime.registerAccount(
                etAccountUsername.text.toString(),
                etAccountPassword.text.toString(),
                etAccountSignupCode.text.toString(),
            )
        }
        btnAccountLogout.setOnClickListener { runtime.logoutAccount() }

        viewLifecycleOwner.lifecycleScope.launch {
            viewLifecycleOwner.repeatOnLifecycle(Lifecycle.State.STARTED) {
                runtime.state.collect { render(it) }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        runtime.refreshControllers(manual = false)
        handler.removeCallbacks(autoRefresh)
        handler.postDelayed(autoRefresh, AUTO_REFRESH_MS)
    }

    override fun onPause() {
        super.onPause()
        handler.removeCallbacks(autoRefresh)
    }

    override fun onDestroyView() {
        super.onDestroyView()
        handler.removeCallbacks(autoRefresh)
    }

    private fun pushFields() {
        runtime.updateSettings(
            relayUrl = etRelayUrl.text.toString(),
            deviceName = etDeviceName.text.toString(),
            enrollSecret = etEnrollSecret.text.toString(),
        )
    }

    private fun render(s: PhoneUiState) {
        if (!fieldsInitialized) {
            fieldsInitialized = true
            etRelayUrl.setText(s.relayUrl)
            etDeviceName.setText(s.deviceName)
            etEnrollSecret.setText(s.enrollSecret)
        }

        tvDeviceId.text = if (s.paired) {
            "已注册 · 设备 ID：${s.deviceId}"
        } else {
            "未注册（填写中继地址后点击「注册设备」）"
        }

        if (s.pairCode.isNotEmpty()) {
            tvPairCode.text = PhoneText.formatCode(s.pairCode)
            tvPairCountdown.text = if (s.pairCodeRemainingMs > 0L) {
                "剩余 ${PhoneText.formatRemaining(s.pairCodeRemainingMs)} · 过期后请重新生成"
            } else {
                "已过期，请重新生成"
            }
        } else {
            tvPairCode.text = getString(R.string.pair_code_placeholder)
            tvPairCountdown.text = ""
        }

        val payload = if (s.pairCode.isNotEmpty()) PhoneText.pairingPayload(s.relayUrl, s.pairCode) else ""
        if (payload != lastQrPayload) {
            lastQrPayload = payload
            lastQrBitmap = if (payload.isNotEmpty()) PairingQr.render(payload) else null
            if (lastQrBitmap != null) {
                ivQr.setImageBitmap(lastQrBitmap)
                ivQr.visibility = View.VISIBLE
            } else {
                ivQr.setImageDrawable(null)
                ivQr.visibility = View.GONE
            }
        }

        if (s.controllers != lastControllers) {
            lastControllers = s.controllers
            renderControllers(s.controllers)
        }

        tvPairStatus.text = s.status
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
        if (s.error.isNotEmpty()) {
            tvPairError.text = s.error
            tvPairError.visibility = View.VISIBLE
        } else {
            tvPairError.visibility = View.GONE
        }

        btnSave.isEnabled = !s.busy
        btnRegister.isEnabled = !s.busy
        btnNewCode.isEnabled = !s.busy && s.paired
        btnRefreshControllers.isEnabled = !s.busy && s.paired
        btnForget.isEnabled = !s.busy && (s.paired || s.deviceId.isNotEmpty())
        btnBackToHost.visibility = if (s.paired && s.showPairing) View.VISIBLE else View.GONE
    }

    private fun renderControllers(controllers: List<ControllerUi>) {
        llControllers.removeAllViews()
        tvControllersEmpty.visibility = if (controllers.isEmpty()) View.VISIBLE else View.GONE
        val inflater = LayoutInflater.from(requireContext())
        for (c in controllers) {
            val row = inflater.inflate(R.layout.item_controller, llControllers, false)
            row.findViewById<TextView>(R.id.tvControllerName).text = c.name.ifBlank { c.controllerId }
            val meta = buildString {
                append(PhoneText.describeControllerPlatform(c.platform))
                append(" · ")
                append(if (c.online) "在线" else "离线")
                val at = formatPairedAt(c.pairedAt)
                if (at.isNotEmpty()) {
                    append(" · 配对于 ")
                    append(at)
                }
            }
            row.findViewById<TextView>(R.id.tvControllerMeta).text = meta
            row.findViewById<MaterialButton>(R.id.btnRevoke).setOnClickListener {
                runtime.revokeController(c.controllerId)
            }
            llControllers.addView(row)
        }
    }

    private fun formatPairedAt(pairedAt: Long): String {
        if (pairedAt <= 0L) return ""
        val ms = if (pairedAt > 100_000_000_000L) pairedAt else pairedAt * 1000L
        return try {
            SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.US).format(Date(ms))
        } catch (_: Exception) {
            ""
        }
    }

    companion object {
        private const val AUTO_REFRESH_MS = 4000L
    }
}
