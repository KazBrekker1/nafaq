package com.nafaq.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat

class MainActivity : TauriActivity() {
  private var bridge: NafaqAndroidBridge? = null
  private var askedBluetoothPermission = false
  private var pendingTapPeerId: String? = null
  private var pendingTapKind: String? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    handleNotificationIntent(intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    handleNotificationIntent(intent)
  }

  // Provided by wry's WryActivity (wry 0.55.x): called once the WebView exists.
  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    val b = NafaqAndroidBridge(this, webView)
    bridge = b
    webView.addJavascriptInterface(b, "__NAFAQ_ANDROID__")
    val peerId = pendingTapPeerId
    if (peerId != null) {
      val kind = pendingTapKind ?: NafaqAndroidBridge.KIND_DM
      pendingTapPeerId = null
      pendingTapKind = null
      b.onNotificationTap(peerId, kind)
    }
  }

  override fun onResume() {
    super.onResume()
    // The user is back in the app: drop stale message notifications. The incoming-call
    // notification is cancelled from JS (accept / decline / cancel), not here, so opening
    // the app to answer doesn't dismiss it early.
    bridge?.clearMessageNotifications()
    // If RECORD_AUDIO was just granted via WebView's getUserMedia prompt during an active
    // call, start the deferred CallForegroundService now.
    bridge?.ensureCallServiceRunning()
  }

  @Deprecated("Deprecated in Java")
  override fun onRequestPermissionsResult(
    requestCode: Int,
    permissions: Array<String>,
    grantResults: IntArray,
  ) {
    super.onRequestPermissionsResult(requestCode, permissions, grantResults)
    if (requestCode == REQUEST_BLUETOOTH_PERMISSION) {
      val relevantGranted = permissions.indices.any { i ->
        (permissions[i] == Manifest.permission.BLUETOOTH_CONNECT ||
          permissions[i] == Manifest.permission.RECORD_AUDIO) &&
          grantResults.getOrNull(i) == PackageManager.PERMISSION_GRANTED
      }
      if (relevantGranted) {
        bridge?.onPermissionsUpdated()
      }
    } else if (requestCode != REQUEST_NOTIFICATION_PERMISSION) {
      bridge?.ensureCallServiceRunning()
    }
  }

  override fun onDestroy() {
    // Never leak the call service / MODE_IN_COMMUNICATION if the activity goes away.
    // BackgroundNodeService is left running on purpose: it only stops via its Stop action
    // or the JS bridge.
    bridge?.stopCallMode()
    bridge = null
    super.onDestroy()
  }

  private fun handleNotificationIntent(intent: Intent?) {
    val peerId = intent?.getStringExtra(NafaqAndroidBridge.EXTRA_PEER_ID)?.takeIf { it.isNotBlank() }
      ?: return
    val rawKind = intent.getStringExtra(NafaqAndroidBridge.EXTRA_KIND)
    val kind = if (rawKind == NafaqAndroidBridge.KIND_CALL || rawKind == NafaqAndroidBridge.KIND_DM) {
      rawKind
    } else {
      NafaqAndroidBridge.KIND_DM
    }
    intent.removeExtra(NafaqAndroidBridge.EXTRA_PEER_ID)
    intent.removeExtra(NafaqAndroidBridge.EXTRA_KIND)

    val b = bridge
    if (b != null) {
      b.onNotificationTap(peerId, kind)
    } else {
      pendingTapPeerId = peerId
      pendingTapKind = kind
    }
  }

  /**
   * Ask for POST_NOTIFICATIONS on Android 13+. Denial is fine: foreground services still run
   * (with the notification hidden) and calls/messages keep working.
   */
  fun requestNotificationPermission() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
    if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) ==
      PackageManager.PERMISSION_GRANTED
    ) return
    runOnUiThread {
      try {
        ActivityCompat.requestPermissions(
          this,
          arrayOf(Manifest.permission.POST_NOTIFICATIONS),
          REQUEST_NOTIFICATION_PERMISSION,
        )
      } catch (_: Exception) {
      }
    }
  }

  /**
   * Ask (once per process) for BLUETOOTH_CONNECT on Android 12+ so calls can route to Bluetooth
   * headsets. Denial is fine: routing falls back to speaker/earpiece.
   */
  fun requestBluetoothPermissionOnce() {
    if (askedBluetoothPermission) return
    askedBluetoothPermission = true
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
    if (ContextCompat.checkSelfPermission(this, Manifest.permission.BLUETOOTH_CONNECT) ==
      PackageManager.PERMISSION_GRANTED
    ) return
    runOnUiThread {
      try {
        ActivityCompat.requestPermissions(
          this,
          arrayOf(Manifest.permission.BLUETOOTH_CONNECT),
          REQUEST_BLUETOOTH_PERMISSION,
        )
      } catch (_: Exception) {
      }
    }
  }

  companion object {
    private const val REQUEST_BLUETOOTH_PERMISSION = 7101
    private const val REQUEST_NOTIFICATION_PERMISSION = 7102
  }
}
