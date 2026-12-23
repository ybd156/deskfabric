package com.remotedesktop.phone.ui

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.updatePadding
import androidx.fragment.app.Fragment
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import com.remotedesktop.phone.EXTRA_OPEN_HOST
import com.remotedesktop.phone.PhoneApp
import com.remotedesktop.phone.PhoneRuntime
import com.remotedesktop.phone.PhoneUiState
import com.remotedesktop.phone.R
import kotlinx.coroutines.launch

/**
 * Single activity hosting [PairFragment] (relay/registration/pairing) and [HostFragment]
 * (host lifecycle, backend mode, permissions, capabilities). All state comes from
 * [PhoneRuntime.state]; this activity only dispatches system dialogs and screen switches.
 */
class MainActivity : AppCompatActivity() {

    private val runtime: PhoneRuntime get() = (application as PhoneApp).runtime

    private var consentInFlight = false
    private var currentScreen: String? = null

    /** System MediaProjection consent dialog (result → ProjectionService → core event). */
    private val consentLauncher = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        consentInFlight = false
        runtime.onProjectionConsentResult(result.resultCode, result.data)
    }

    /** Android 13+ runtime notification permission (optional: host works without it, silently). */
    private val notificationPermissionLauncher = registerForActivityResult(ActivityResultContracts.RequestPermission()) { _ -> }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        val root = findViewById<android.view.View>(R.id.root)
        ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime())
            v.updatePadding(left = bars.left, top = bars.top, right = bars.right, bottom = bars.bottom)
            insets
        }

        handleIntent(intent)
        requestNotificationPermissionIfNeeded()

        // Controller mode lives in its own activity so the host flow (runtime, service, fragments)
        // is untouched; both roles share the core controller client.
        findViewById<android.view.View>(R.id.btnController)?.setOnClickListener {
            startActivity(Intent(this, ControllerActivity::class.java))
        }

        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                runtime.state.collect { onState(it) }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent)
    }

    private fun handleIntent(intent: Intent?) {
        if (intent?.getBooleanExtra(EXTRA_OPEN_HOST, false) == true) {
            runtime.setShowPairing(false)
        }
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT < 33) return
        val granted = ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        if (!granted) {
            notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    private fun onState(state: PhoneUiState) {
        if (state.consentRequested && !consentInFlight) {
            launchConsentDialog()
        }
        val target = if (!state.paired || state.showPairing) SCREEN_PAIR else SCREEN_HOST
        if (target != currentScreen) {
            currentScreen = target
            val fragment: Fragment = if (target == SCREEN_PAIR) PairFragment() else HostFragment()
            supportFragmentManager.beginTransaction()
                .replace(R.id.container, fragment, target)
                .commitAllowingStateLoss()
        }
    }

    private fun launchConsentDialog() {
        val mpm = getSystemService(MediaProjectionManager::class.java)
        val intent = try {
            mpm?.createScreenCaptureIntent()
        } catch (_: Exception) {
            null
        }
        if (intent == null) {
            runtime.onProjectionConsentResult(android.app.Activity.RESULT_CANCELED, null)
            return
        }
        consentInFlight = true
        runtime.consentDialogLaunched()
        try {
            consentLauncher.launch(intent)
        } catch (_: Exception) {
            consentInFlight = false
            runtime.onProjectionConsentResult(android.app.Activity.RESULT_CANCELED, null)
        }
    }

    /** Called by fragments once the system dialog result has been delivered. */
    fun onConsentFlowFinished() {
        consentInFlight = false
    }

    override fun onResume() {
        super.onResume()
        if (!consentInFlight) runtime.refreshControllers(manual = false)
    }

    companion object {
        private const val SCREEN_PAIR = "pair"
        private const val SCREEN_HOST = "host"
    }
}
