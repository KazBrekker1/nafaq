package com.nafaq.app

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

/**
 * Keeps the process alive (mic capture + QUIC sockets) while a call is active, so locking the
 * screen or switching apps does not suspend the call.
 */
class CallForegroundService : Service() {
  private var wakeLock: PowerManager.WakeLock? = null

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    when (intent?.action) {
      ACTION_START -> {
        val title = intent.getStringExtra(EXTRA_TITLE) ?: "Nafaq"
        val body = intent.getStringExtra(EXTRA_BODY) ?: "Call in progress"
        val hasCamera = intent.getBooleanExtra(EXTRA_HAS_CAMERA, false)
        if (!enterForeground(title, body, hasCamera)) {
          stopSelf()
          return START_NOT_STICKY
        }
        acquireWakeLock()
      }
      else -> {
        // ACTION_STOP (sent with plain startService/stopService), or a null intent after the
        // process was killed: never restart a call.
        stopForegroundCompat()
        stopSelf()
        return START_NOT_STICKY
      }
    }
    return START_NOT_STICKY
  }

  override fun onDestroy() {
    releaseWakeLock()
    super.onDestroy()
  }

  private fun enterForeground(title: String, body: String, hasCamera: Boolean): Boolean {
    ensureChannel()
    val notification = buildNotification(title, body)
    return try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        // Android 14+ throws SecurityException if a declared type's runtime permission is not
        // granted, so only claim the types we are actually allowed to use.
        var type = 0
        if (granted(Manifest.permission.RECORD_AUDIO)) {
          type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        }
        if (hasCamera && granted(Manifest.permission.CAMERA)) {
          type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
        }
        if (type == 0) {
          Log.w(TAG, "No mic/camera permission; not starting call foreground service")
          return false
        }
        ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, type)
      } else {
        startForeground(NOTIFICATION_ID, notification)
      }
      true
    } catch (e: Exception) {
      // SecurityException (missing permission) or ForegroundServiceStartNotAllowedException.
      Log.e(TAG, "startForeground failed", e)
      false
    }
  }

  private fun stopForegroundCompat() {
    try {
      ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
    } catch (_: Exception) {
    }
  }

  private fun buildNotification(title: String, body: String): Notification {
    val open = Intent(this, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
    }
    val pending = PendingIntent.getActivity(
      this, 0, open, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
    )
    return NotificationCompat.Builder(this, CHANNEL_ID)
      .setSmallIcon(android.R.drawable.stat_sys_phone_call)
      .setContentTitle(title)
      .setContentText(body)
      .setCategory(NotificationCompat.CATEGORY_CALL)
      .setPriority(NotificationCompat.PRIORITY_LOW)
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setShowWhen(false)
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
      .setContentIntent(pending)
      .build()
  }

  private fun ensureChannel() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
    val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    if (nm.getNotificationChannel(CHANNEL_ID) == null) {
      val channel = NotificationChannel(
        CHANNEL_ID, "Active Calls", NotificationManager.IMPORTANCE_LOW
      ).apply {
        description = "Shown while a Nafaq call is in progress"
        setShowBadge(false)
      }
      nm.createNotificationChannel(channel)
    }
  }

  private fun acquireWakeLock() {
    if (wakeLock?.isHeld == true) return
    val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
    wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "nafaq:active_call").apply {
      setReferenceCounted(false)
      acquire(WAKE_LOCK_TIMEOUT_MS)
    }
  }

  private fun releaseWakeLock() {
    try {
      wakeLock?.takeIf { it.isHeld }?.release()
    } catch (_: Exception) {
    }
    wakeLock = null
  }

  private fun granted(permission: String): Boolean =
    ContextCompat.checkSelfPermission(this, permission) == PackageManager.PERMISSION_GRANTED

  companion object {
    private const val TAG = "NafaqCallService"
    const val ACTION_START = "com.nafaq.app.action.START_CALL"
    const val ACTION_STOP = "com.nafaq.app.action.STOP_CALL"
    const val EXTRA_TITLE = "title"
    const val EXTRA_BODY = "body"
    const val EXTRA_HAS_CAMERA = "hasCamera"
    private const val CHANNEL_ID = "nafaq_active_call"
    private const val NOTIFICATION_ID = 4201
    private const val WAKE_LOCK_TIMEOUT_MS = 4L * 60 * 60 * 1000
  }
}
