package com.nafaq.app

import android.Manifest
import android.app.Activity
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.Uri
import android.media.RingtoneManager
import android.os.Build
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Exposed to the WebView as `window.__NAFAQ_ANDROID__`.
 *
 * JavascriptInterface methods run on a WebView binder thread, so everything here is
 * synchronized and UI-only work is posted to the activity.
 */
class NafaqAndroidBridge(private val activity: Activity, private val webView: WebView) {
  private val context: Context = activity.applicationContext
  private val audio = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
  private val lock = Any()

  private var active = false
  private var callServiceStarted = false
  private var pendingCallTitle: String? = null
  private var pendingCallBody: String? = null
  private var pendingCallHasCamera = false
  private var pendingNotificationTap: String? = null
  private var focusRequest: AudioFocusRequest? = null
  private var scoStarted = false

  private val focusListener = AudioManager.OnAudioFocusChangeListener { /* keep the call going */ }

  // One APK download at a time, so a double tap can't race on the .part file.
  private val installing = AtomicBoolean(false)

  @JavascriptInterface
  fun startCallMode(title: String?, body: String?, hasCamera: Boolean) {
    synchronized(lock) {
      (activity as? MainActivity)?.requestBluetoothPermissionOnce()
      val resolvedTitle = title ?: "Nafaq"
      val resolvedBody = body ?: "Call in progress"
      pendingCallTitle = resolvedTitle
      pendingCallBody = resolvedBody
      pendingCallHasCamera = hasCamera
      if (!active) {
        requestAudioFocus()
        audio.mode = AudioManager.MODE_IN_COMMUNICATION // enables hardware AEC/NS
        active = true
        activity.runOnUiThread { activity.volumeControlStream = AudioManager.STREAM_VOICE_CALL }
        applyDefaultRoute(hasCamera)
      }
      callServiceStarted = startService(resolvedTitle, resolvedBody, hasCamera)
    }
  }

  /**
   * Starts [CallForegroundService] if a call is active and the initial start was skipped
   * because RECORD_AUDIO had not yet been granted (e.g. first call before WebView's
   * getUserMedia prompt completes).
   */
  @JavascriptInterface
  fun ensureCallServiceRunning(): Boolean = synchronized(lock) {
    if (!active) return false
    if (callServiceStarted) return true
    val title = pendingCallTitle ?: "Nafaq"
    val body = pendingCallBody ?: "Call in progress"
    callServiceStarted = startService(title, body, pendingCallHasCamera)
    callServiceStarted
  }

  /** Called by [MainActivity] when call-related runtime permissions change. */
  fun onPermissionsUpdated() {
    synchronized(lock) {
      if (!active) return
      if (!callServiceStarted) {
        val title = pendingCallTitle ?: "Nafaq"
        val body = pendingCallBody ?: "Call in progress"
        callServiceStarted = startService(title, body, pendingCallHasCamera)
      }
      if (hasBluetoothAudio() && getAudioRoute() != "bluetooth") {
        routeBluetooth()
      }
    }
  }

  @JavascriptInterface
  fun stopCallMode() {
    synchronized(lock) {
      callServiceStarted = false
      pendingCallTitle = null
      pendingCallBody = null
      pendingCallHasCamera = false
      try {
        context.stopService(Intent(context, CallForegroundService::class.java))
      } catch (e: Exception) {
        Log.w(TAG, "stopService failed", e)
      }
      if (!active) return
      active = false
      try {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
          audio.clearCommunicationDevice()
        } else {
          @Suppress("DEPRECATION")
          audio.isSpeakerphoneOn = false
        }
        stopSco()
        audio.mode = AudioManager.MODE_NORMAL
        abandonAudioFocus()
      } catch (e: Exception) {
        Log.w(TAG, "audio restore failed", e)
      }
      activity.runOnUiThread {
        activity.volumeControlStream = AudioManager.USE_DEFAULT_STREAM_TYPE
      }
    }
  }

  @JavascriptInterface
  fun setAudioRoute(route: String?): Boolean = synchronized(lock) {
    try {
      when (route) {
        "speaker" -> routeSpeaker()
        "earpiece" -> routeEarpiece()
        "bluetooth" -> routeBluetooth()
        else -> false
      }
    } catch (e: Exception) {
      Log.w(TAG, "setAudioRoute($route) failed", e)
      false
    }
  }

  @JavascriptInterface
  fun getAudioRoute(): String = synchronized(lock) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      val dev = audio.communicationDevice
      return when {
        dev == null -> "earpiece"
        isBluetooth(dev) -> "bluetooth"
        dev.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> "speaker"
        else -> "earpiece"
      }
    }
    @Suppress("DEPRECATION")
    when {
      audio.isBluetoothScoOn -> "bluetooth"
      audio.isSpeakerphoneOn -> "speaker"
      else -> "earpiece"
    }
  }

  @JavascriptInterface
  fun hasBluetoothAudio(): Boolean = synchronized(lock) { bluetoothDevice() != null || legacyBluetoothPresent() }

  // ---- routing ----

  private fun applyDefaultRoute(hasCamera: Boolean) {
    when {
      hasBluetoothAudio() && routeBluetooth() -> Unit
      hasWiredHeadset() && routeWiredHeadset() -> Unit
      hasCamera -> routeSpeaker()
      else -> routeEarpiece()
    }
  }

  private fun routeSpeaker(): Boolean {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      val dev = audio.availableCommunicationDevices.firstOrNull {
        it.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER
      } ?: return false
      return audio.setCommunicationDevice(dev)
    }
    stopSco()
    @Suppress("DEPRECATION")
    audio.isSpeakerphoneOn = true
    return true
  }

  private fun routeEarpiece(): Boolean {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      // If a wired/USB headset is connected, route to it instead of forcing the built-in earpiece.
      if (hasWiredHeadset() && routeWiredHeadset()) return true
      val dev = audio.availableCommunicationDevices.firstOrNull {
        it.type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE
      }
      if (dev == null) {
        // Tablets etc. have no earpiece: let the system pick (wired headset / speaker).
        audio.clearCommunicationDevice()
        return true
      }
      return audio.setCommunicationDevice(dev)
    }
    stopSco()
    @Suppress("DEPRECATION")
    audio.isSpeakerphoneOn = false
    return true
  }

  private fun routeWiredHeadset(): Boolean {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      val dev = wiredHeadsetDevice()
      if (dev != null) return audio.setCommunicationDevice(dev)
      if (audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS).any { isWiredHeadset(it) }) {
        audio.clearCommunicationDevice()
        return true
      }
      return false
    }
    @Suppress("DEPRECATION")
    if (!audio.isWiredHeadsetOn) return false
    stopSco()
    @Suppress("DEPRECATION")
    audio.isSpeakerphoneOn = false
    return true
  }

  private fun hasWiredHeadset(): Boolean {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      if (wiredHeadsetDevice() != null) return true
      return audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS).any { isWiredHeadset(it) }
    }
    @Suppress("DEPRECATION")
    return audio.isWiredHeadsetOn
  }

  /** API 31+: a wired/USB headset usable as the communication device, or null. */
  private fun wiredHeadsetDevice(): AudioDeviceInfo? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return null
    return audio.availableCommunicationDevices.firstOrNull { isWiredHeadset(it) }
  }

  private fun isWiredHeadset(dev: AudioDeviceInfo): Boolean = when (dev.type) {
    AudioDeviceInfo.TYPE_WIRED_HEADSET,
    AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
    AudioDeviceInfo.TYPE_USB_HEADSET,
    AudioDeviceInfo.TYPE_USB_DEVICE -> true
    else -> false
  }

  private fun routeBluetooth(): Boolean {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      val dev = bluetoothDevice() ?: return false
      return audio.setCommunicationDevice(dev)
    }
    if (!legacyBluetoothPresent() || !audio.isBluetoothScoAvailableOffCall) return false
    @Suppress("DEPRECATION")
    audio.isSpeakerphoneOn = false
    if (!scoStarted) {
      @Suppress("DEPRECATION")
      audio.startBluetoothSco()
      @Suppress("DEPRECATION")
      audio.isBluetoothScoOn = true
      scoStarted = true
    }
    return true
  }

  private fun stopSco() {
    if (scoStarted && Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
      @Suppress("DEPRECATION")
      audio.isBluetoothScoOn = false
      @Suppress("DEPRECATION")
      audio.stopBluetoothSco()
    }
    scoStarted = false
  }

  /** API 31+: a Bluetooth device usable as the communication device, or null. */
  private fun bluetoothDevice(): AudioDeviceInfo? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return null
    return audio.availableCommunicationDevices.firstOrNull { isBluetooth(it) }
  }

  private fun isBluetooth(dev: AudioDeviceInfo): Boolean = when (dev.type) {
    AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
    AudioDeviceInfo.TYPE_BLE_HEADSET,
    AudioDeviceInfo.TYPE_HEARING_AID -> true
    else -> false
  }

  /** API 24-30: a connected SCO output (needs BLUETOOTH_CONNECT only on 31+, so no check). */
  private fun legacyBluetoothPresent(): Boolean {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) return false
    return audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS).any {
      it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO
    }
  }

  // ---- audio focus ----

  private fun requestAudioFocus() {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
        .setAudioAttributes(
          AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
            .build()
        )
        .setOnAudioFocusChangeListener(focusListener)
        .build()
      focusRequest = req
      audio.requestAudioFocus(req)
    } else {
      @Suppress("DEPRECATION")
      audio.requestAudioFocus(
        focusListener, AudioManager.STREAM_VOICE_CALL, AudioManager.AUDIOFOCUS_GAIN_TRANSIENT
      )
    }
  }

  private fun abandonAudioFocus() {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      focusRequest?.let { audio.abandonAudioFocusRequest(it) }
      focusRequest = null
    } else {
      @Suppress("DEPRECATION")
      audio.abandonAudioFocus(focusListener)
    }
  }

  // ---- in-app update (APK download + system installer) ----

  /**
   * Download the release APK at [url] and hand it to the system package installer, which
   * shows its own confirm dialog. Results go back to JS through
   * `window.__NAFAQ_ANDROID_APK__` (onProgress / onReady / onError), tagged with [callbackId].
   *
   * On Android 8+ the app needs the per-app "install unknown apps" grant; without it we open
   * that settings screen and report an error prefixed with [ERR_INSTALL_PERMISSION].
   */
  @JavascriptInterface
  fun installApk(url: String?, callbackId: String?) {
    val cbId = callbackId ?: ""
    try {
      if (url == null || !isTrustedUpdateUrl(url)) {
        Log.w(TAG, "installApk: refusing untrusted URL")
        emitApkError(cbId, "Update failed: untrusted download URL")
        return
      }

      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
        !context.packageManager.canRequestPackageInstalls()
      ) {
        val settingsIntent = Intent(
          Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
          Uri.parse("package:${context.packageName}")
        ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(settingsIntent)
        emitApkError(cbId, "$ERR_INSTALL_PERMISSION Allow Nafaq to install apps, then tap Install again.")
        return
      }

      if (!installing.compareAndSet(false, true)) {
        emitApkError(cbId, "An update is already downloading. Try again in a moment.")
        return
      }

      Thread {
        try {
          val apkFile = downloadApk(url, cbId)
          launchInstaller(apkFile)
          emitApkReady(cbId)
        } catch (e: Exception) {
          Log.e(TAG, "APK download/install failed: ${e.message}", e)
          emitApkError(cbId, "Download failed: ${e.message}")
        } finally {
          installing.set(false)
        }
      }.start()
    } catch (e: Exception) {
      Log.e(TAG, "installApk error: ${e.message}", e)
      emitApkError(cbId, "Update failed: ${e.message}")
    }
  }

  /**
   * Only an https link to one of this repo's GitHub release assets may be downloaded and
   * handed to the installer — never an arbitrary URL from JS.
   */
  private fun isTrustedUpdateUrl(url: String): Boolean {
    val uri = try { URI(url) } catch (e: Exception) { return false }
    val path = uri.path ?: return false // decoded, so "%2e%2e" is seen as ".."
    return uri.scheme.equals("https", ignoreCase = true) &&
      uri.host.equals(UPDATE_HOST, ignoreCase = true) &&
      uri.userInfo == null &&
      (uri.port == -1 || uri.port == 443) &&
      path.startsWith(UPDATE_PATH_PREFIX) &&
      // no dot segments, so the prefix can't be climbed back out of
      path.split('/').none { it == ".." || it == "." }
  }

  /**
   * Open [url], following redirects by hand so every hop is checked: GitHub sends release
   * downloads on to its asset CDN, which is fine — but only ever over https.
   */
  private fun openHttps(url: String): HttpURLConnection {
    var current = URL(url)
    repeat(MAX_REDIRECTS + 1) {
      if (!current.protocol.equals("https", ignoreCase = true)) {
        throw IOException("insecure redirect")
      }
      val connection = (current.openConnection() as HttpURLConnection).apply {
        instanceFollowRedirects = false
        connectTimeout = 30_000
        readTimeout = 60_000
        // Uncompressed, so Content-Length is the APK size and truncation can be detected.
        setRequestProperty("Accept-Encoding", "identity")
        connect()
      }
      if (connection.responseCode !in 300..399) return connection
      val location = connection.getHeaderField("Location")
      connection.disconnect()
      if (location == null) throw IOException("redirect without a location")
      current = URL(current, location)
    }
    throw IOException("too many redirects")
  }

  private fun downloadApk(url: String, cbId: String): File {
    val updatesDir = File(context.cacheDir, UPDATE_DIR_NAME).apply { mkdirs() }
    val outFile = File(updatesDir, UPDATE_APK_NAME)
    val prefs = context.getSharedPreferences(UPDATE_PREFS, Context.MODE_PRIVATE)

    // A finished download of this same release is still here (the user backed out of the
    // system install dialog and tapped Install again) — don't fetch it twice.
    if (outFile.exists() && outFile.length() > 0 && prefs.getString(KEY_UPDATE_APK_URL, null) == url) {
      emitApkProgress(cbId, outFile.length(), outFile.length())
      return outFile
    }
    prefs.edit().remove(KEY_UPDATE_APK_URL).apply()

    val connection = openHttps(url)
    try {
      if (connection.responseCode !in 200..299) {
        throw IOException("HTTP ${connection.responseCode}")
      }
      val total = connection.contentLengthLong // -1 when the server doesn't say
      // Write to .part and rename at the end, so an interrupted download can never be
      // mistaken for a complete APK.
      val partFile = File(updatesDir, "$UPDATE_APK_NAME.part")
      var downloaded = 0L
      var lastSent = 0L
      emitApkProgress(cbId, 0, total)
      connection.inputStream.use { input ->
        partFile.outputStream().use { output ->
          val buffer = ByteArray(64 * 1024)
          while (true) {
            val n = input.read(buffer)
            if (n < 0) break
            output.write(buffer, 0, n)
            downloaded += n
            val now = SystemClock.uptimeMillis()
            if (now - lastSent >= PROGRESS_INTERVAL_MS) {
              lastSent = now
              emitApkProgress(cbId, downloaded, total)
            }
          }
        }
      }
      if (downloaded == 0L || (total > 0 && downloaded != total)) {
        partFile.delete()
        throw IOException("connection dropped ($downloaded of $total bytes)")
      }
      emitApkProgress(cbId, downloaded, downloaded)
      outFile.delete()
      if (!partFile.renameTo(outFile)) {
        partFile.delete()
        throw IOException("couldn't save the update")
      }
      prefs.edit().putString(KEY_UPDATE_APK_URL, url).apply()
      return outFile
    } finally {
      connection.disconnect()
    }
  }

  private fun launchInstaller(apkFile: File) {
    // The app's FileProvider (AndroidManifest.xml) shares cache/updates/.
    val apkUri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", apkFile)
    val intent = Intent(Intent.ACTION_VIEW).apply {
      setDataAndType(apkUri, "application/vnd.android.package-archive")
      addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
    }
    context.startActivity(intent)
  }

  private fun evalJs(script: String) {
    webView.post {
      try {
        webView.evaluateJavascript(script, null)
      } catch (e: Exception) {
        Log.w(TAG, "evaluateJavascript failed", e)
      }
    }
  }

  private fun emitApkProgress(cbId: String, downloaded: Long, total: Long) =
    evalJs("window.__NAFAQ_ANDROID_APK__?.onProgress(${JSONObject.quote(cbId)}, $downloaded, $total)")

  private fun emitApkReady(cbId: String) =
    evalJs("window.__NAFAQ_ANDROID_APK__?.onReady(${JSONObject.quote(cbId)})")

  private fun emitApkError(cbId: String, msg: String) =
    evalJs("window.__NAFAQ_ANDROID_APK__?.onError(${JSONObject.quote(cbId)}, ${JSONObject.quote(msg)})")

  // ---- background node service + battery optimisation ----

  /** Prompt for POST_NOTIFICATIONS on Android 13+ when notifications are enabled. */
  @JavascriptInterface
  fun requestNotificationPermission() {
    (activity as? MainActivity)?.requestNotificationPermission()
  }

  /** Keep the process (and relay connection) alive while the app is backgrounded. */
  @JavascriptInterface
  fun startBackgroundService(): Boolean {
    (activity as? MainActivity)?.requestNotificationPermission()
    BackgroundNodeService.isRunning = true
    return try {
      ContextCompat.startForegroundService(
        context,
        Intent(context, BackgroundNodeService::class.java).apply { action = BackgroundNodeService.ACTION_START }
      )
      true
    } catch (e: Exception) {
      BackgroundNodeService.isRunning = false
      Log.w(TAG, "could not start background service", e)
      false
    }
  }

  @JavascriptInterface
  fun stopBackgroundService(): Boolean {
    BackgroundNodeService.isRunning = false
    return try {
      context.startService(
        Intent(context, BackgroundNodeService::class.java).apply { action = BackgroundNodeService.ACTION_STOP }
      )
      true
    } catch (e: Exception) {
      // Not allowed to start a service from the background: a plain stop still works.
      context.stopService(Intent(context, BackgroundNodeService::class.java))
      true
    }
  }

  @JavascriptInterface
  fun isBackgroundServiceRunning(): Boolean = BackgroundNodeService.isRunning

  @JavascriptInterface
  fun isIgnoringBatteryOptimizations(): Boolean {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return true
    val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
    return pm.isIgnoringBatteryOptimizations(context.packageName)
  }

  @JavascriptInterface
  fun requestIgnoreBatteryOptimizations(): Boolean {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) return true
    val direct = Intent(
      Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${context.packageName}")
    )
    val list = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
    return listOf(direct, list).any {
      try {
        context.startActivity(it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        true
      } catch (e: Exception) {
        Log.w(TAG, "battery settings intent failed: ${it.action}", e)
        false
      }
    }
  }

  // ---- incoming call + message notifications ----

  @JavascriptInterface
  fun notifyIncomingCall(callerName: String?, peerId: String?) {
    if (!canNotify()) return
    ensureNotificationChannels()
    val notification = NotificationCompat.Builder(context, CHANNEL_CALLS)
      .setSmallIcon(android.R.drawable.stat_sys_phone_call)
      .setContentTitle(callerName?.ifBlank { null } ?: "Nafaq")
      .setContentText("Incoming call")
      .setCategory(NotificationCompat.CATEGORY_CALL)
      .setPriority(NotificationCompat.PRIORITY_HIGH)
      .setDefaults(NotificationCompat.DEFAULT_ALL) // pre-O; O+ uses the channel's ringtone
      .setAutoCancel(true)
      .setContentIntent(openAppIntent(ID_INCOMING_CALL, peerId, KIND_CALL))
      .build()
    notify(null, ID_INCOMING_CALL, notification)
  }

  @JavascriptInterface
  fun cancelIncomingCallNotification() {
    NotificationManagerCompat.from(context).cancel(ID_INCOMING_CALL)
  }

  @JavascriptInterface
  fun notifyMessage(senderName: String?, preview: String?, peerId: String?) {
    if (!canNotify()) return
    ensureNotificationChannels()
    val id = messageNotificationId(peerId)
    val notification = NotificationCompat.Builder(context, CHANNEL_MESSAGES)
      .setSmallIcon(android.R.drawable.stat_notify_chat)
      .setContentTitle(senderName?.ifBlank { null } ?: "Nafaq")
      .setContentText(preview ?: "")
      .setStyle(NotificationCompat.BigTextStyle().bigText(preview ?: ""))
      .setCategory(NotificationCompat.CATEGORY_MESSAGE)
      .setAutoCancel(true)
      .setContentIntent(openAppIntent(id, peerId, KIND_DM))
      .build()
    notify(TAG_MESSAGE, id, notification)
  }

  /**
   * Returns any pending notification tap as a JSON string `{"peerId":"...","kind":"dm"|"call"}`
   * and clears it, or null if none is pending. Used by the frontend on cold launch.
   */
  @JavascriptInterface
  fun consumePendingNotificationTap(): String? = synchronized(lock) {
    val tap = pendingNotificationTap
    pendingNotificationTap = null
    tap
  }

  /**
   * Called by [MainActivity] when launched or resumed from a notification tap.
   * Stores the tap for cold-launch pickup via [consumePendingNotificationTap] and dispatches
   * immediately to `window.__NAFAQ_ANDROID_NAV__?.onNotificationTap(peerId, kind)` if the
   * frontend is already loaded.
   */
  fun onNotificationTap(peerId: String, kind: String) {
    val payload = JSONObject()
      .put("peerId", peerId)
      .put("kind", kind)
      .toString()
    synchronized(lock) {
      pendingNotificationTap = payload
    }
    val script =
      "(function(){var h=window.__NAFAQ_ANDROID_NAV__;if(h&&typeof h.onNotificationTap==='function'){h.onNotificationTap(${JSONObject.quote(peerId)},${JSONObject.quote(kind)});return true;}return false;})()"
    webView.post {
      try {
        webView.evaluateJavascript(script) { result ->
          if (result == "true") {
            synchronized(lock) {
              if (pendingNotificationTap == payload) {
                pendingNotificationTap = null
              }
            }
          }
        }
      } catch (e: Exception) {
        Log.w(TAG, "evaluateJavascript notification tap failed", e)
      }
    }
  }

  /** Clear one contact's message notification (e.g. when their chat is opened). */
  @JavascriptInterface
  fun cancelMessageNotification(peerId: String?) {
    NotificationManagerCompat.from(context).cancel(TAG_MESSAGE, messageNotificationId(peerId))
  }

  /** Clear every message notification (e.g. when the app returns to the foreground). */
  @JavascriptInterface
  fun clearMessageNotifications() {
    val nm = NotificationManagerCompat.from(context)
    nm.activeNotifications.filter { it.tag == TAG_MESSAGE }.forEach { nm.cancel(it.tag, it.id) }
  }

  private fun canNotify(): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
      ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
      PackageManager.PERMISSION_GRANTED

  private fun notify(tag: String?, id: Int, notification: android.app.Notification) {
    try {
      NotificationManagerCompat.from(context).notify(tag, id, notification)
    } catch (e: SecurityException) {
      Log.w(TAG, "notify skipped: no notification permission", e)
    }
  }

  /** Stable per-contact id, kept clear of the service notifications (4201-4203). */
  private fun messageNotificationId(peerId: String?): Int =
    MESSAGE_ID_BASE + ((peerId ?: "").hashCode() and 0x7FFFFF)

  private fun openAppIntent(requestCode: Int, peerId: String?, kind: String): PendingIntent {
    val open = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
      if (peerId != null) putExtra(EXTRA_PEER_ID, peerId)
      putExtra(EXTRA_KIND, kind)
    }
    return PendingIntent.getActivity(
      context, requestCode, open, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
    )
  }

  private fun ensureNotificationChannels() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
    val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    if (nm.getNotificationChannel(CHANNEL_CALLS) == null) {
      nm.createNotificationChannel(
        NotificationChannel(CHANNEL_CALLS, "Incoming calls", NotificationManager.IMPORTANCE_HIGH).apply {
          description = "Rings when someone calls you on Nafaq"
          enableVibration(true)
          setSound(
            RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE),
            AudioAttributes.Builder()
              .setUsage(AudioAttributes.USAGE_NOTIFICATION_RINGTONE)
              .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
              .build()
          )
        }
      )
    }
    if (nm.getNotificationChannel(CHANNEL_MESSAGES) == null) {
      nm.createNotificationChannel(
        NotificationChannel(CHANNEL_MESSAGES, "Messages", NotificationManager.IMPORTANCE_DEFAULT).apply {
          description = "New direct messages"
        }
      )
    }
  }

  // ---- service ----

  private fun startService(title: String, body: String, hasCamera: Boolean): Boolean {
    if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO)
      != PackageManager.PERMISSION_GRANTED
    ) {
      // A microphone foreground service cannot start without it (SecurityException on 14+).
      Log.w(TAG, "RECORD_AUDIO not granted; skipping foreground service")
      return false
    }
    val intent = Intent(context, CallForegroundService::class.java).apply {
      action = CallForegroundService.ACTION_START
      putExtra(CallForegroundService.EXTRA_TITLE, title)
      putExtra(CallForegroundService.EXTRA_BODY, body)
      putExtra(CallForegroundService.EXTRA_HAS_CAMERA, hasCamera)
    }
    return try {
      ContextCompat.startForegroundService(context, intent)
      true
    } catch (e: Exception) {
      Log.w(TAG, "could not start call service", e)
      false
    }
  }

  companion object {
    private const val TAG = "NafaqBridge"

    // The JS updater matches this prefix to show "allow installs" instead of a failure.
    private const val ERR_INSTALL_PERMISSION = "[install-permission]"
    private const val UPDATE_HOST = "github.com"
    private const val UPDATE_PATH_PREFIX = "/KazBrekker1/nafaq/releases/download/"
    private const val UPDATE_DIR_NAME = "updates"
    private const val UPDATE_APK_NAME = "nafaq-update.apk"
    private const val UPDATE_PREFS = "nafaq_update"
    private const val KEY_UPDATE_APK_URL = "apk_url"
    private const val MAX_REDIRECTS = 5
    private const val CHANNEL_CALLS = "nafaq_incoming_calls"
    private const val CHANNEL_MESSAGES = "nafaq_messages"
    private const val ID_INCOMING_CALL = 4203
    private const val MESSAGE_ID_BASE = 10_000
    private const val TAG_MESSAGE = "nafaq_message"
    const val EXTRA_PEER_ID = "peerId"
    const val EXTRA_KIND = "kind"
    const val KIND_CALL = "call"
    const val KIND_DM = "dm"
    private const val PROGRESS_INTERVAL_MS = 120L
  }
}
