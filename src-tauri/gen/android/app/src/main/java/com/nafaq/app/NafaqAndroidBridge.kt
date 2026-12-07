package com.nafaq.app

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build
import android.util.Log
import android.webkit.JavascriptInterface
import androidx.core.content.ContextCompat

/**
 * Exposed to the WebView as `window.__NAFAQ_ANDROID__`.
 *
 * JavascriptInterface methods run on a WebView binder thread, so everything here is
 * synchronized and UI-only work is posted to the activity.
 */
class NafaqAndroidBridge(private val activity: Activity) {
  private val context: Context = activity.applicationContext
  private val audio = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
  private val lock = Any()

  private var active = false
  private var focusRequest: AudioFocusRequest? = null
  private var scoStarted = false

  private val focusListener = AudioManager.OnAudioFocusChangeListener { /* keep the call going */ }

  @JavascriptInterface
  fun startCallMode(title: String?, body: String?, hasCamera: Boolean) {
    synchronized(lock) {
      (activity as? MainActivity)?.requestCallPermissionsOnce()
      if (!active) {
        requestAudioFocus()
        audio.mode = AudioManager.MODE_IN_COMMUNICATION // enables hardware AEC/NS
        active = true
        activity.runOnUiThread { activity.volumeControlStream = AudioManager.STREAM_VOICE_CALL }
        applyDefaultRoute(hasCamera)
      }
      startService(title ?: "Nafaq", body ?: "Call in progress", hasCamera)
    }
  }

  @JavascriptInterface
  fun stopCallMode() {
    synchronized(lock) {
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

  // ---- service ----

  private fun startService(title: String, body: String, hasCamera: Boolean) {
    if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO)
      != PackageManager.PERMISSION_GRANTED
    ) {
      // A microphone foreground service cannot start without it (SecurityException on 14+).
      Log.w(TAG, "RECORD_AUDIO not granted; skipping foreground service")
      return
    }
    val intent = Intent(context, CallForegroundService::class.java).apply {
      action = CallForegroundService.ACTION_START
      putExtra(CallForegroundService.EXTRA_TITLE, title)
      putExtra(CallForegroundService.EXTRA_BODY, body)
      putExtra(CallForegroundService.EXTRA_HAS_CAMERA, hasCamera)
    }
    try {
      ContextCompat.startForegroundService(context, intent)
    } catch (e: Exception) {
      Log.w(TAG, "could not start call service", e)
    }
  }

  companion object {
    private const val TAG = "NafaqBridge"
  }
}
