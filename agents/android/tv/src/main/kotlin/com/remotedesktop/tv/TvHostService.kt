package com.remotedesktop.tv

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import com.remotedesktop.tv.runtime.TvHostRuntime

/**
 * TV host foreground service. Owns the lifetime of [TvHostRuntime] (which in turn owns the
 * shared core's HostAgent/BackendManager) so hosting survives the activity being paused while
 * the user is in system settings or a consent dialog.
 *
 * Foreground type: `mediaProjection` (manifest). On Android 14+ a mediaProjection foreground
 * service may only be started after screen-capture consent has been granted; before that the
 * system throws a SecurityException. In that window the service keeps running as a plain
 * started service, and the shared core's ProjectionService becomes the foreground service once
 * consent exists. The exception is caught and logged — hosting still works as long as the
 * activity stays visible (which is the normal TV usage).
 */
class TvHostService : Service() {

    override fun onCreate() {
        super.onCreate()
        val nm = getSystemService(NotificationManager::class.java)
        val channel = NotificationChannel(CHANNEL_ID, "Remote Desktop TV host", NotificationManager.IMPORTANCE_LOW)
        channel.description = "Keeps the TV host connected to the relay while hosting"
        nm.createNotificationChannel(channel)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_START -> {
                val relayUrl = intent.getStringExtra(EXTRA_RELAY_URL)
                if (relayUrl.isNullOrEmpty()) {
                    stopSelf()
                    return START_NOT_STICKY
                }
                startForegroundCompat()
                TvHostRuntime.start(applicationContext, relayUrl, deviceName(), BuildConfig.VERSION_NAME)
            }
        }
        return START_NOT_STICKY
    }

    private fun startForegroundCompat() {
        try {
            val notification = buildNotification()
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        } catch (e: Exception) {
            // Android 14+: no projection consent yet. Stay a plain started service; ProjectionService
            // becomes the foreground service as soon as the user grants capture consent.
            Log.w(TAG, "foreground(mediaProjection) not allowed yet: ${e.javaClass.simpleName}")
        }
    }

    private fun buildNotification(): Notification {
        val pi = PendingIntent.getActivity(
            this,
            0,
            Intent(this, TvMainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle("远程桌面 TV 主机")
            .setContentText("正在托管：等待控制端配对或连接")
            .setOngoing(true)
            .setContentIntent(pi)
            .build()
    }

    private fun deviceName(): String = "Android TV · ${Build.MODEL ?: "TV"}"

    override fun onDestroy() {
        TvHostRuntime.stop()
        try {
            stopForeground(STOP_FOREGROUND_REMOVE)
        } catch (_: Exception) {
        }
        super.onDestroy()
    }

    companion object {
        private const val TAG = "RdTvHostService"
        private const val CHANNEL_ID = "rd_tv_host"
        private const val NOTIFICATION_ID = 4211

        const val ACTION_START = "com.remotedesktop.tv.action.START_HOST"
        const val ACTION_STOP = "com.remotedesktop.tv.action.STOP_HOST"
        const val EXTRA_RELAY_URL = "relay_url"
    }
}
