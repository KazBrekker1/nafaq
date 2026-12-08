package com.nafaq.app

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat

class MainActivity : TauriActivity() {
  private var bridge: NafaqAndroidBridge? = null
  private var askedCallPermissions = false

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
  }

  // Provided by wry's WryActivity (wry 0.55.x): called once the WebView exists.
  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    val b = NafaqAndroidBridge(this, webView)
    bridge = b
    webView.addJavascriptInterface(b, "__NAFAQ_ANDROID__")
  }

  override fun onResume() {
    super.onResume()
    // The user is back in the app: drop stale message notifications. The incoming-call
    // notification is cancelled from JS (accept / decline / cancel), not here, so opening
    // the app to answer doesn't dismiss it early.
    bridge?.clearMessageNotifications()
  }

  override fun onDestroy() {
    // Never leak the call service / MODE_IN_COMMUNICATION if the activity goes away.
    // BackgroundNodeService is left running on purpose: it only stops via its Stop action
    // or the JS bridge.
    bridge?.stopCallMode()
    bridge = null
    super.onDestroy()
  }

  /**
   * Ask (once per process) for the notification and Bluetooth permissions that improve calls.
   * Denial is fine: the service still runs (notification hidden) and routing falls back to
   * speaker/earpiece. Mic/camera prompts are handled by the WebView's own permission flow.
   */
  fun requestCallPermissionsOnce() {
    if (askedCallPermissions) return
    askedCallPermissions = true
    val wanted = mutableListOf<String>()
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) wanted += Manifest.permission.POST_NOTIFICATIONS
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) wanted += Manifest.permission.BLUETOOTH_CONNECT
    val missing = wanted.filter {
      ContextCompat.checkSelfPermission(this, it) != PackageManager.PERMISSION_GRANTED
    }
    if (missing.isEmpty()) return
    runOnUiThread {
      try {
        ActivityCompat.requestPermissions(this, missing.toTypedArray(), REQUEST_CALL_PERMISSIONS)
      } catch (_: Exception) {
      }
    }
  }

  companion object {
    private const val REQUEST_CALL_PERMISSIONS = 7101
  }
}
