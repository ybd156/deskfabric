package com.remotedesktop.core.nonroot

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.Image
import android.media.ImageReader
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * Foreground service hosting the MediaProjection session (ARCHITECTURE §5.3).
 *
 * Android 10+ requires a foreground service with type `mediaProjection` started
 * *before* `getMediaProjection()`. Android 14+ requires a fresh consent token for
 * every capture session, and `MediaProjection.Callback` must be registered before
 * `createVirtualDisplay()`.
 *
 * Flow (phone module):
 *  1. Activity: `MediaProjectionManager.createScreenCaptureIntent()` → user approves.
 *  2. `ProjectionService.start(context, resultCode, data)`.
 *  3. Service: startForeground → getMediaProjection → registerCallback → createVirtualDisplay.
 *  4. When the user/system stops the projection (status bar chip, lock screen, Android 14
 *     per-session revoke), `onStop` releases the session; [MediaProjectionCapture] then
 *     reports `nonroot_permission_missing`, and the host shell feeds
 *     `BackendEvent.ProjectionStopped` to the state machine.
 */
class ProjectionService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_START -> {
                val resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, Activity.RESULT_CANCELED)
                @Suppress("DEPRECATION")
                val data: Intent? = intent.getParcelableExtra(EXTRA_RESULT_DATA)
                startForegroundCompat()
                if (resultCode == Activity.RESULT_OK && data != null) {
                    try {
                        startProjection(resultCode, data)
                    } catch (e: Exception) {
                        active = null
                        stopSelf()
                    }
                } else {
                    stopSelf()
                }
            }
            ACTION_STOP -> {
                stopProjection()
                stopSelf()
            }
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        stopProjection()
        super.onDestroy()
    }

    private fun startForegroundCompat() {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            if (nm.getNotificationChannel(CHANNEL_ID) == null) {
                nm.createNotificationChannel(
                    NotificationChannel(CHANNEL_ID, "Screen sharing", NotificationManager.IMPORTANCE_LOW)
                )
            }
        }
        val builder: Notification.Builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        val notification = builder
            .setContentTitle("Remote Desktop")
            .setContentText("Screen sharing is active")
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setOngoing(true)
            .build()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIFICATION_ID, notification, android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    private fun startProjection(resultCode: Int, data: Intent) {
        val mpm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val projection = mpm.getMediaProjection(resultCode, data) ?: return
        val dm = resources.displayMetrics
        val session = ProjectionSession(this, projection, dm.widthPixels, dm.heightPixels, dm.densityDpi)
        // Callback must be registered before createVirtualDisplay (Android 14 requirement).
        projection.registerCallback(object : MediaProjection.Callback() {
            override fun onStop() {
                session.release()
                if (active === session) active = null
                stopSelf()
            }
        }, Handler(Looper.getMainLooper()))
        session.create()
        active = session
    }

    private fun stopProjection() {
        val s = active
        active = null
        if (s != null) {
            s.release()
            try {
                s.projection.stop()
            } catch (_: Exception) {
            }
        }
    }

    companion object {
        private const val CHANNEL_ID = "rd_projection"
        private const val NOTIFICATION_ID = 4210
        const val ACTION_START = "com.remotedesktop.core.action.START_PROJECTION"
        const val ACTION_STOP = "com.remotedesktop.core.action.STOP_PROJECTION"
        const val EXTRA_RESULT_CODE = "result_code"
        const val EXTRA_RESULT_DATA = "result_data"

        @Volatile
        private var active: ProjectionSession? = null

        /** The live projection session, or null when not authorized/running. */
        fun session(): ProjectionSession? = active

        /** Start the foreground service with a fresh consent result (Activity onActivityResult). */
        fun start(context: Context, resultCode: Int, data: Intent) {
            val i = Intent(context, ProjectionService::class.java)
                .setAction(ACTION_START)
                .putExtra(EXTRA_RESULT_CODE, resultCode)
                .putExtra(EXTRA_RESULT_DATA, data)
            context.startForegroundService(i)
        }

        /** Release the projection (e.g. when the session ends or the backend stops). */
        fun stop(context: Context) {
            try {
                context.startService(Intent(context, ProjectionService::class.java).setAction(ACTION_STOP))
            } catch (_: Exception) {
                // App in background: best-effort; the session is also released in onDestroy.
            }
        }
    }
}

/**
 * One MediaProjection + VirtualDisplay + ImageReader triple. All mutating methods are
 * synchronized on the instance because capture runs on a worker thread while resize
 * happens on the main thread.
 */
class ProjectionSession(
    private val context: Context,
    val projection: MediaProjection,
    private val initialWidth: Int,
    private val initialHeight: Int,
    private val densityDpi: Int,
) {
    @Volatile var width: Int = even(initialWidth)
        private set
    @Volatile var height: Int = even(initialHeight)
        private set

    private val handler = Handler(Looper.getMainLooper())
    private var reader: ImageReader? = null
    private var display: VirtualDisplay? = null
    private var released = false

    /** Signals that a new image is waiting in [pendingImage] (capacity 1: one pending wake-up is enough). */
    private val frameSignals = LinkedBlockingQueue<Unit>(1)
    private val imageLock = Any()
    private var pendingImage: Image? = null

    /** Reusable pixel buffers; guarded by [bufferLock] and never recycled by the encoder. */
    private val bufferLock = Any()
    private var padded: Bitmap? = null
    private var cropped: Bitmap? = null
    private var paddedW = 0
    private var paddedH = 0

    /** Must be called after `registerCallback` (Android 14). */
    @Synchronized
    fun create() {
        if (released) return
        val r = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 2)
        // Event-driven wait: the listener immediately grabs the newest image so the producer
        // never stalls on a full buffer queue, and wakes grabBitmap() without 30 ms polling.
        r.setOnImageAvailableListener({ ir ->
            val img: Image? = try {
                ir.acquireLatestImage()
            } catch (_: Exception) {
                null
            }
            if (img != null) {
                val old: Image?
                synchronized(imageLock) {
                    old = pendingImage
                    pendingImage = img
                }
                try {
                    old?.close()
                } catch (_: Exception) {
                }
                frameSignals.offer(Unit)
            }
        }, handler)
        reader = r
        display = projection.createVirtualDisplay(
            "rd-projection",
            width,
            height,
            densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            r.surface,
            null,
            handler,
        )
    }

    /** Re-create the display when the stream long edge changes. */
    @Synchronized
    fun ensureSize(newWidth: Int, newHeight: Int) {
        if (released) return
        val w = even(newWidth)
        val h = even(newHeight)
        if (w == width && h == height) return
        discardPendingImage()
        frameSignals.clear()
        display?.release()
        display = null
        reader?.close()
        reader = null
        resetBuffers()
        width = w
        height = h
        create()
    }

    /**
     * Latest frame as an ARGB_8888 [Bitmap] cropped to (width, height), or null when no
     * image arrived within [GRAB_TIMEOUT_MS] and no frame was captured yet.
     *
     * The returned bitmap is owned by this session and reused across frames: the caller
     * must encode it without recycling it (see [AndroidFrameEncoder.encode] `recycleSrc`).
     * When the screen is static and no new image arrives, the previous frame is returned.
     */
    fun grabBitmap(): Bitmap? {
        val r: ImageReader
        val w: Int
        val h: Int
        synchronized(this) {
            if (released) return null
            r = reader ?: return null
            w = width
            h = height
        }
        val deadline = SystemClock.uptimeMillis() + GRAB_TIMEOUT_MS
        while (true) {
            val remaining = deadline - SystemClock.uptimeMillis()
            if (remaining <= 0) return lastFrame()
            val signaled: Unit? = try {
                frameSignals.poll(remaining, TimeUnit.MILLISECONDS)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                return null
            }
            if (signaled == null) return lastFrame()
            // Drain coalesced wake-ups; the pending image is always the newest one.
            frameSignals.clear()
            val img: Image? = synchronized(imageLock) {
                val current = pendingImage
                pendingImage = null
                current
            }
            if (img == null) continue
            try {
                val bitmap = toBitmap(img, w, h)
                if (bitmap != null) return bitmap
            } catch (_: Exception) {
                // fall through to wait for the next frame
            } finally {
                try {
                    img.close()
                } catch (_: Exception) {
                }
            }
        }
    }

    /** Previous reusable frame, or null when nothing has been captured yet. */
    private fun lastFrame(): Bitmap? = synchronized(bufferLock) {
        val p = padded
        if (p == null || p.isRecycled) return null
        val c = cropped
        if (c != null && !c.isRecycled) return c
        return p
    }

    /** Copy [img] into the reusable bitmap buffers (no per-frame bitmap allocation). */
    private fun toBitmap(img: Image, w: Int, h: Int): Bitmap? {
        val plane = img.planes[0]
        val pixelStride = plane.pixelStride
        val rowStride = plane.rowStride
        if (pixelStride <= 0 || rowStride <= 0) return null
        val rowPadding = rowStride - pixelStride * w
        if (rowPadding < 0) return null
        val paddedWidth = w + rowPadding / pixelStride
        synchronized(bufferLock) {
            val existing = padded
            val p: Bitmap
            if (existing == null || existing.isRecycled || paddedW != paddedWidth || paddedH != h) {
                try {
                    existing?.recycle()
                } catch (_: Exception) {
                }
                val created = Bitmap.createBitmap(paddedWidth, h, Bitmap.Config.ARGB_8888)
                padded = created
                paddedW = paddedWidth
                paddedH = h
                try {
                    cropped?.recycle()
                } catch (_: Exception) {
                }
                cropped = null
                p = created
            } else {
                p = existing
            }
            p.copyPixelsFromBuffer(plane.buffer)
            if (rowPadding == 0) return p
            val existingCrop = cropped
            val c: Bitmap
            if (existingCrop == null || existingCrop.isRecycled) {
                val created = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
                cropped = created
                c = created
            } else {
                c = existingCrop
            }
            Canvas(c).drawBitmap(p, 0f, 0f, null)
            return c
        }
    }

    private fun discardPendingImage() {
        val old: Image? = synchronized(imageLock) {
            val current = pendingImage
            pendingImage = null
            current
        }
        try {
            old?.close()
        } catch (_: Exception) {
        }
    }

    private fun resetBuffers() = synchronized(bufferLock) {
        try {
            padded?.recycle()
        } catch (_: Exception) {
        }
        try {
            cropped?.recycle()
        } catch (_: Exception) {
        }
        padded = null
        cropped = null
        paddedW = 0
        paddedH = 0
    }

    /** Release the display and reader; does not stop the MediaProjection itself. */
    @Synchronized
    fun release() {
        if (released) return
        released = true
        discardPendingImage()
        frameSignals.clear()
        resetBuffers()
        try {
            display?.release()
        } catch (_: Exception) {
        }
        display = null
        try {
            reader?.close()
        } catch (_: Exception) {
        }
        reader = null
    }

    private fun even(v: Int): Int = (v and 1.inv()).coerceAtLeast(2)

    companion object {
        /** Upper bound for one [grabBitmap] wait when no frame arrives. */
        const val GRAB_TIMEOUT_MS = 150L
    }
}
