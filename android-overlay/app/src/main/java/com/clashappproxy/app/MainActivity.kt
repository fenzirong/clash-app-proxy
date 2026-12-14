package com.clashappproxy.app

import android.app.Activity
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.net.VpnService
import android.os.Build
import android.os.Bundle
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * Tauri Android entry point.
 *
 * Three additions over the generated stub:
 *
 *  1. `onWebViewCreate` installs [AndroidBridge] as `ClashAndroidBridge` so the
 *     web layer can start/stop the VPN, poll status and enumerate apps.
 *  2. The `VpnService.prepare` consent dialog may only be shown by an Activity,
 *     so the start request is parked in [pendingStart] and replayed from
 *     `onActivityResult` once the user approves.
 *  3. Every VPN transition funnels through `window.dispatchEvent(new
 *     Event('clash-state-changed'))` via [notifyWebViewStateChanged], so the UI
 *     refreshes immediately instead of waiting for the next poll.
 */
class MainActivity : TauriActivity() {

    private val pendingLock = Any()
    private var pendingStart: JSONObject? = null

    /**
     * Set in [onWebViewCreate]; `null` before the WebView exists. Nullable on
     * purpose so nothing keeps the WebView (or this Activity) alive.
     */
    private var webViewRef: WebView? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
    }

    override fun onWebViewCreate(webView: WebView) {
        super.onWebViewCreate(webView)
        runCatching {
            webView.settings.javaScriptEnabled = true
            webView.settings.domStorageEnabled = true
        }
        runCatching {
            webViewRef = webView
            webView.addJavascriptInterface(AndroidBridge(this), "ClashAndroidBridge")
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQ_VPN_CONSENT) return

        val params = synchronized(pendingLock) {
            val parked = pendingStart
            pendingStart = null
            parked
        }

        if (resultCode == Activity.RESULT_OK) {
            if (params != null) {
                startServiceNow(params)
            } else {
                ClashVpnService.appendLog("VPN 授权已通过，但没有待启动的参数")
            }
        } else {
            ClashVpnService.lastError = "用户拒绝了 VPN 授权"
            ClashVpnService.appendLog("用户拒绝了 VPN 授权")
        }

        // The service flips `running` from its own worker thread a moment later,
        // so nudge the web layer to re-read the status instead of waiting for the
        // next poll tick.
        notifyWebViewStateChanged()
    }

    /**
     * Re-dispatches the DOM event the React store listens for, so a state change
     * that happened outside the JS bridge (consent dialog, system revoke) does
     * not leave the UI stale. Safe from any thread: `post` marshals to the UI one.
     */
    internal fun notifyWebViewStateChanged() {
        webViewRef?.post {
            webViewRef?.evaluateJavascript(
                "window.dispatchEvent(new Event('clash-state-changed'))",
                null,
            )
        }
    }

    // ------------------------------------------------------------ service ops

    internal fun startServiceNow(params: JSONObject) {
        val intent = Intent(this, ClashVpnService::class.java).apply {
            action = ClashVpnService.ACTION_START
            putExtra(ClashVpnService.EXTRA_CONFIG_PATH, params.optString("configPath", ""))
            putExtra(ClashVpnService.EXTRA_DATA_DIR, params.optString("dataDir", ""))
            putExtra(ClashVpnService.EXTRA_MIXED_PORT, params.optInt("mixedPort", 7890))
            putExtra(ClashVpnService.EXTRA_CONTROLLER_PORT, params.optInt("controllerPort", 9090))
            putExtra(
                ClashVpnService.EXTRA_APP_PROXY_MODE,
                params.optString("appProxyMode", "blacklist").ifBlank { "blacklist" },
            )
            putStringArrayListExtra(
                ClashVpnService.EXTRA_ALLOWED_PACKAGES,
                toStringList(params.optJSONArray("allowedPackages")),
            )
            putStringArrayListExtra(
                ClashVpnService.EXTRA_DISALLOWED_PACKAGES,
                toStringList(params.optJSONArray("disallowedPackages")),
            )
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(intent)
        } else {
            startService(intent)
        }
    }

    internal fun stopServiceNow() {
        val intent = Intent(this, ClashVpnService::class.java).apply {
            action = ClashVpnService.ACTION_STOP
        }
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                startForegroundService(intent)
            } else {
                startService(intent)
            }
        }
    }

    internal fun toStringList(array: JSONArray?): ArrayList<String> {
        val out = ArrayList<String>()
        if (array == null) return out
        for (index in 0 until array.length()) {
            val value = array.optString(index, "")
            if (value.isNotBlank()) out.add(value)
        }
        return out
    }

    // ---------------------------------------------------------------- JS bridge

    /** Exposed to JavaScript as `ClashAndroidBridge`. */
    class AndroidBridge(private val activity: MainActivity) {

        @JavascriptInterface
        fun isAvailable(): Boolean = true

        @JavascriptInterface
        fun startVpn(launchJson: String): String = try {
            val params = JSONObject(if (launchJson.isBlank()) "{}" else launchJson)
            synchronized(activity.pendingLock) { activity.pendingStart = params }

            // `@JavascriptInterface` runs on the WebView JavaBridge binder thread,
            // not the UI thread: both the service start and the consent dialog
            // have to be marshalled across.
            val consent = runCatching { VpnService.prepare(activity) }.getOrNull()
            if (consent == null) {
                activity.runOnUiThread {
                    runCatching { activity.startServiceNow(params) }
                        .onFailure {
                            ClashVpnService.lastError = "启动 VPN 服务失败: ${it.message}"
                        }
                    activity.notifyWebViewStateChanged()
                }
                JSONObject().put("ok", true).put("pendingPermission", false).toString()
            } else {
                activity.runOnUiThread {
                    runCatching {
                        activity.startActivityForResult(consent, REQ_VPN_CONSENT)
                    }.onFailure {
                        ClashVpnService.lastError = "无法打开 VPN 授权对话框: ${it.message}"
                        activity.notifyWebViewStateChanged()
                    }
                }
                JSONObject().put("ok", true).put("pendingPermission", true).toString()
            }
        } catch (t: Throwable) {
            JSONObject()
                .put("ok", false)
                .put("error", t.message ?: t.javaClass.simpleName)
                .toString()
        }

        @JavascriptInterface
        fun stopVpn(): String = try {
            activity.runOnUiThread {
                activity.stopServiceNow()
                activity.notifyWebViewStateChanged()
            }
            JSONObject().put("ok", true).toString()
        } catch (t: Throwable) {
            JSONObject()
                .put("ok", false)
                .put("error", t.message ?: t.javaClass.simpleName)
                .toString()
        }

        @JavascriptInterface
        fun getVpnStatusJson(): String = try {
            val running = ClashVpnService.running
            val corePath = ClashVpnService.corePath
            val startedAt = ClashVpnService.startedAtMs
            val uptime = if (running && startedAt > 0L) {
                ((System.currentTimeMillis() - startedAt) / 1000L).coerceAtLeast(0L)
            } else {
                0L
            }
            JSONObject()
                .put("running", running)
                .put("version", ClashVpnService.version)
                .put("corePath", corePath)
                .put("coreFound", corePath.isNotEmpty() && File(corePath).exists())
                .put("uptimeSeconds", uptime)
                .put("lastError", ClashVpnService.lastError ?: JSONObject.NULL)
                .toString()
        } catch (t: Throwable) {
            JSONObject().put("running", false).put("error", t.message ?: "unknown").toString()
        }

        @JavascriptInterface
        fun getCoreLogsJson(): String = try {
            val array = JSONArray()
            for (line in ClashVpnService.snapshotLogs()) array.put(line)
            array.toString()
        } catch (_: Throwable) {
            "[]"
        }

        @JavascriptInterface
        fun listInstalledAppsJson(): String = try {
            val pm = activity.packageManager
            val self = activity.packageName
            val entries = ArrayList<JSONObject>()

            for (info in pm.getInstalledApplications(0)) {
                if (info.packageName == self) continue
                val isSystem = (info.flags and ApplicationInfo.FLAG_SYSTEM) != 0
                val label = runCatching { pm.getApplicationLabel(info).toString() }
                    .getOrDefault(info.packageName)
                entries.add(
                    JSONObject()
                        .put("id", info.packageName)
                        .put("name", label)
                        .put("processName", info.packageName)
                        .put("executablePath", info.packageName)
                        .put("isRunning", false)
                        .put("category", if (isSystem) "system" else "user"),
                )
            }

            // User-installed apps first, then alphabetical.
            entries.sortWith(
                compareBy<JSONObject>(
                    { if (it.optString("category") == "user") 0 else 1 },
                    { it.optString("name").lowercase() },
                ),
            )

            val array = JSONArray()
            for (entry in entries) array.put(entry)
            array.toString()
        } catch (_: Throwable) {
            "[]"
        }
    }

    companion object {
        private const val REQ_VPN_CONSENT = 0x5601
    }
}
