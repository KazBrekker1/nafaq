package com.nafaq.app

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
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat

/**
 * Keeps the Nafaq process (and its Iroh QUIC relay socket) alive while the app is in the
 * background, so calls and messages arrive without a push server. Deliberately holds no
 * wake lock: only [CallForegroundService] does, during an active call.
 */
class BackgroundNodeService : Service() {
  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    if (intent == null || intent.action != ACTION_START) {
      // ACTION_STOP, or a null intent if Android restarts the service after killing the
      // process (when the WebView / Rust Iroh node is no longer running): never show a
      // zombie "reachable" notification.
      isRunning = false
      stopForegroundCompat()
      stopSelf()
      return START_NOT_STICKY
    }
    if (!enterForeground()) {
      isRunning = false
      stopSelf()
      return START_NOT_STICKY
    }
    isRunning = true
    return START_NOT_STICKY
  }

  override fun onDestroy() {
    isRunning = false
    super.onDestroy()
  }

  private fun enterForeground(): Boolean {
    ensureChannel()
    val notification = buildNotification()
    return try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
        ServiceCompat.startForeground(
          this, NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING
        )
      } else {
        startForeground(NOTIFICATION_ID, notification)
      }
      true
    } catch (e: Exception) {
      // ForegroundServiceStartNotAllowedException (started from the background) or SecurityException.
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

  private fun buildNotification(): Notification {
    val open = Intent(this, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
    }
    val openPending = PendingIntent.getActivity(
      this, 0, open, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
    )
    val stop = Intent(this, BackgroundNodeService::class.java).apply { action = ACTION_STOP }
    val stopPending = PendingIntent.getService(
      this, 0, stop, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
    )
    return NotificationCompat.Builder(this, CHANNEL_ID)
      .setSmallIcon(android.R.drawable.stat_notify_chat)
      .setContentTitle("Nafaq")
      .setContentText("Running in background · reachable for calls & messages")
      .setCategory(NotificationCompat.CATEGORY_SERVICE)
      .setPriority(NotificationCompat.PRIORITY_MIN)
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setShowWhen(false)
      .setVisibility(NotificationCompat.VISIBILITY_SECRET)
      .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
      .setContentIntent(openPending)
      .addAction(0, "Stop", stopPending)
      .build()
  }

  private fun ensureChannel() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
    val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    if (nm.getNotificationChannel(CHANNEL_ID) == null) {
      val channel = NotificationChannel(
        CHANNEL_ID, "Background connection", NotificationManager.IMPORTANCE_MIN
      ).apply {
        description = "Keeps Nafaq reachable for calls and messages while it's in the background"
        setShowBadge(false)
      }
      nm.createNotificationChannel(channel)
    }
  }

  companion object {
    private const val TAG = "NafaqBgService"
    const val ACTION_START = "com.nafaq.app.action.START_BACKGROUND"
    const val ACTION_STOP = "com.nafaq.app.action.STOP_BACKGROUND"
    private const val CHANNEL_ID = "nafaq_background"
    private const val NOTIFICATION_ID = 4202

    @Volatile
    var isRunning: Boolean = false
      internal set
  }
}
