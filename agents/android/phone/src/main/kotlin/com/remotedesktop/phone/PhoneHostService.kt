package com.remotedesktop.phone

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.remotedesktop.phone.ui.MainActivity

/**
 * Foreground service that keeps the host process alive while the WebSocket session is active and
 * surfaces the mandatory Android 10+ "ongoing screen capture" style notification.
 *
 * It owns no protocol logic: [PhoneRuntime] runs the agent on its own thread; this service only
 * promotes the process, exposes the stop action and posts the consent notification.
 */
class PhoneHostService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ensureChannels(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val runtime = appRuntime()
        when (intent?.action) {
            ACTION_STOP -> {
                runtime.stopAgent()
                ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
                NotificationManagerCompat.from(this).cancel(NOTIFICATION_HOST)
                stopSelf()
                return START_NOT_STICKY
            }
        }
        // ACTION_START (or a null intent from a restarted process): promote to foreground first,
        // otherwise the system throws ForegroundServiceDidNotStartInTimeException on Android 12+.
        val type = if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE else 0
        val notification = buildHostNotification(this, "远程桌面主机", "正在启动主机…")
        try {
            ServiceCompat.startForeground(this, NOTIFICATION_HOST, notification, type)
        } catch (_: Exception) {
            // Notification permission missing or FGS start disallowed: keep the service alive
            // only if the system let us; runtime errors surface on the host page.
        }
        runtime.ensureAgentRunning()
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        appRuntime().stopAgent()
        super.onDestroy()
    }

    private fun appRuntime(): PhoneRuntime = (application as PhoneApp).runtime

    companion object {
        const val ACTION_START = "com.remotedesktop.phone.action.START_HOST"
        const val ACTION_STOP = "com.remotedesktop.phone.action.STOP_HOST"
        const val CHANNEL_HOST = "rd_host"
        const val CHANNEL_CONSENT = "rd_consent"
        const val NOTIFICATION_HOST = 4101
        const val NOTIFICATION_CONSENT = 4102

        /** Starts (or re-delivers ACTION_START to) the host foreground service. */
        fun start(context: Context) {
            val intent = Intent(context, PhoneHostService::class.java).setAction(ACTION_START)
            ContextCompat.startForegroundService(context, intent)
        }

        /** Stops the host: the service's onStartCommand(ACTION_STOP) stops the agent first. */
        fun stop(context: Context) {
            val intent = Intent(context, PhoneHostService::class.java).setAction(ACTION_STOP)
            try {
                context.startService(intent)
            } catch (_: Exception) {
                // Background start not allowed: fall back to stopService (onDestroy stops the agent).
                context.stopService(Intent(context, PhoneHostService::class.java))
            }
        }

        /** Updates the ongoing host notification text; no-op when the service is not foreground. */
        fun updateStatus(context: Context, title: String, text: String) {
            ensureChannels(context)
            try {
                NotificationManagerCompat.from(context).notify(NOTIFICATION_HOST, buildHostNotification(context, title, text))
            } catch (_: SecurityException) {
                // POST_NOTIFICATIONS not granted: nothing to update.
            }
        }

        /** Posts the "grant screen capture" notification so a backgrounded app can still ask. */
        fun postConsentNotification(context: Context) {
            ensureChannels(context)
            val open = openHostIntent(context)
            val n = NotificationCompat.Builder(context, CHANNEL_CONSENT)
                .setSmallIcon(R.drawable.ic_rd_notification)
                .setContentTitle("远程桌面：需要屏幕采集授权")
                .setContentText("控制端请求开始屏幕采集，点击返回应用并允许")
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setCategory(NotificationCompat.CATEGORY_CALL)
                .setContentIntent(open)
                .setAutoCancel(true)
                .build()
            try {
                NotificationManagerCompat.from(context).notify(NOTIFICATION_CONSENT, n)
            } catch (_: SecurityException) {
                // No notification permission; the in-app dialog still appears when visible.
            }
        }

        private fun openHostIntent(context: Context): PendingIntent {
            val intent = Intent(context, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
                .putExtra(EXTRA_OPEN_HOST, true)
            return PendingIntent.getActivity(
                context,
                0,
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }

        private fun buildHostNotification(context: Context, title: String, text: String): Notification {
            val stop = PendingIntent.getService(
                context,
                1,
                Intent(context, PhoneHostService::class.java).setAction(ACTION_STOP),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            return NotificationCompat.Builder(context, CHANNEL_HOST)
                .setSmallIcon(R.drawable.ic_rd_notification)
                .setContentTitle(title)
                .setContentText(text)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setPriority(NotificationCompat.PRIORITY_LOW)
                .setCategory(NotificationCompat.CATEGORY_SERVICE)
                .setContentIntent(openHostIntent(context))
                .addAction(0, "停止主机", stop)
                .build()
        }

        private fun ensureChannels(context: Context) {
            if (Build.VERSION.SDK_INT < 26) return
            val nm = context.getSystemService(NotificationManager::class.java) ?: return
            val host = NotificationChannel(CHANNEL_HOST, "远程桌面主机", NotificationManager.IMPORTANCE_LOW).apply {
                description = "主机运行状态（远程桌面）"
                setShowBadge(false)
            }
            val consent = NotificationChannel(CHANNEL_CONSENT, "屏幕采集授权", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "控制端请求屏幕采集时的提醒"
            }
            nm.createNotificationChannel(host)
            nm.createNotificationChannel(consent)
        }
    }
}
