package com.clashappproxy.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ProxyInfo
import android.net.VpnService
import android.os.Build
import android.os.ParcelFileDescriptor
import hev.htproxy.TProxyService
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.ArrayDeque

/**
 * Native Android VPN front-end.
 *
 * Two data paths ride on one tun device:
 *
 *  * `mihomo` (bundled as `libmihomo.so`) is spawned as a child process and owns
 *    the SOCKS5/mixed inbound plus the external controller.
 *  * `libhev-socks5-tunnel.so`, when present, pumps the tun fd into that mixed
 *    port for full-device transparent proxying. Without it the interface is
 *    still established (so the in-app HTTP proxy keeps working) but tun traffic
 *    is not forwarded.
 *
 * All runtime state lives in [Companion] so the JS bridge in [MainActivity] can
 * read it without binding to the service.
 */
class ClashVpnService : VpnService() {

    private var tunInterface: ParcelFileDescriptor? = null
    private var mihomoProcess: Process? = null
    private var logPump: Thread? = null
    private var starter: Thread? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            appendLog("收到停止指令")
            shutdown()
            return START_NOT_STICKY
        }

        // startForeground must run on the main thread, before the slow core
        // startup work moves to a worker thread.
        ensureChannel()
        startForegroundCompat()

        if (running) {
            appendLog("VPN 已在运行，忽略重复启动")
            return START_STICKY
        }

        lastError = null
        starter = Thread {
            try {
                startStack(intent)
            } catch (t: Throwable) {
                failWith(t.message ?: t.javaClass.simpleName)
            }
        }.apply {
            name = "clash-vpn-start"
            isDaemon = true
        }.also { it.start() }

        return START_STICKY
    }

    override fun onRevoke() {
        appendLog("VPN 授权被系统撤销")
        shutdown()
        super.onRevoke()
    }

    override fun onDestroy() {
        shutdown()
        super.onDestroy()
    }

    // ------------------------------------------------------------------ start

    private fun startStack(intent: Intent?) {
        val dataDir = resolveDataDir(intent)
        if (!dataDir.exists()) dataDir.mkdirs()

        val configPath = intent?.getStringExtra(EXTRA_CONFIG_PATH)
            ?.takeIf { it.isNotBlank() }
            ?: File(dataDir, "config.yaml").absolutePath

        val mixedPort = intent?.getIntExtra(EXTRA_MIXED_PORT, 7890) ?: 7890
        val controllerPort = intent?.getIntExtra(EXTRA_CONTROLLER_PORT, 9090) ?: 9090
        val appProxyMode = intent?.getStringExtra(EXTRA_APP_PROXY_MODE) ?: "blacklist"
        val allowedPackages = intent?.getStringArrayListExtra(EXTRA_ALLOWED_PACKAGES) ?: ArrayList()
        val disallowedPackages = intent?.getStringArrayListExtra(EXTRA_DISALLOWED_PACKAGES) ?: ArrayList()

        appendLog("数据目录: ${dataDir.absolutePath}")
        appendLog("配置: $configPath (mode=$appProxyMode, mixed=$mixedPort, ctrl=$controllerPort)")

        copyBundledGeoAssets(dataDir)

        // --- locate the bundled core --------------------------------------
        val mihomoPath = File(applicationInfo.nativeLibraryDir, "libmihomo.so")
        corePath = mihomoPath.absolutePath
        if (!mihomoPath.exists() || !mihomoPath.isFile) {
            lastError = "未找到内置 Android Mihomo 内核 (libmihomo.so)"
            appendLog(lastError!!)
            shutdown()
            return
        }
        runCatching { mihomoPath.setExecutable(true) }

        version = probeVersion(mihomoPath.absolutePath)
        if (version.isNotEmpty()) appendLog("内核版本: $version")

        // --- spawn mihomo ---------------------------------------------------
        val process = ProcessBuilder(
            mihomoPath.absolutePath,
            "-d", dataDir.absolutePath,
            "-f", configPath,
        ).redirectErrorStream(true).start()
        mihomoProcess = process
        startLogPump(process, File(dataDir, "mihomo.log"))

        if (!waitForController(controllerPort, process)) {
            val exitedEarly = !isAlive(process)
            lastError = if (exitedEarly) {
                val code = runCatching { process.exitValue() }.getOrDefault(-1)
                "Mihomo 内核启动失败（进程提前退出，退出码 $code）"
            } else {
                "Mihomo 控制器未在 6 秒内就绪 (127.0.0.1:$controllerPort)"
            }
            appendLog(lastError!!)
            shutdown()
            return
        }
        appendLog("控制器就绪: http://127.0.0.1:$controllerPort")

        // --- build the tun device ------------------------------------------
        val tun = buildInterface(mixedPort, appProxyMode, allowedPackages, disallowedPackages)
        if (tun == null) {
            lastError = "VpnService.Builder.establish() 返回空（VPN 权限可能已被撤销）"
            appendLog(lastError!!)
            shutdown()
            return
        }
        tunInterface = tun

        // --- hand the fd over to hev-socks5-tunnel -------------------------
        if (TProxyService.loaded) {
            startTProxy(tun.fd, mixedPort, dataDir)
        } else {
            appendLog("hev-socks5-tunnel 未加载：仅 app 内 HTTP 代理生效，TUN 流量不转发")
        }

        running = true
        startedAtMs = System.currentTimeMillis()
        appendLog("VPN 已启动 (fd=${tun.fd}, mtu=8500)")
    }

    private fun resolveDataDir(intent: Intent?): File {
        val raw = intent?.getStringExtra(EXTRA_DATA_DIR)
        return if (!raw.isNullOrBlank()) File(raw) else File(filesDir, "mihomo")
    }

    /**
     * Copies every file from `assets/geo/` into `<dataDir>/`, skipping files that
     * already exist so a user-refreshed database is never clobbered by the
     * bundled snapshot.
     */
    private fun copyBundledGeoAssets(dataDir: File) {
        for (name in GEO_ASSETS) {
            val target = File(dataDir, name)
            if (target.exists() && target.length() > 0L) continue
            runCatching {
                assets.open("geo/$name").use { input ->
                    FileOutputStream(target, false).use { output -> input.copyTo(output) }
                }
            }.onFailure { appendLog("跳过 geo 资源 $name (${it.javaClass.simpleName})") }
        }
    }

    private fun probeVersion(path: String): String = runCatching {
        val probe = ProcessBuilder(path, "-v").redirectErrorStream(true).start()
        val text = probe.inputStream.bufferedReader().use { it.readText() }.trim()
        probe.waitFor()
        text.lineSequence().firstOrNull { it.isNotBlank() } ?: ""
    }.getOrDefault("")

    private fun startLogPump(process: Process, logFile: File) {
        logPump = Thread {
            runCatching {
                FileOutputStream(logFile, true).use { sink ->
                    process.inputStream.bufferedReader().forEachLine { line ->
                        appendLog(line)
                        runCatching { sink.write((line + "\n").toByteArray()) }
                    }
                }
            }
        }.apply {
            name = "mihomo-log-pump"
            isDaemon = true
        }.also { it.start() }
    }

    private fun waitForController(port: Int, process: Process): Boolean {
        val deadline = System.currentTimeMillis() + CONTROLLER_WAIT_MS
        val url = URL("http://127.0.0.1:$port/version")
        while (System.currentTimeMillis() < deadline) {
            if (!isAlive(process)) return false
            val ok = runCatching {
                val conn = url.openConnection() as HttpURLConnection
                try {
                    conn.connectTimeout = 800
                    conn.readTimeout = 800
                    conn.requestMethod = "GET"
                    if (conn.responseCode == 200) {
                        conn.inputStream.use { it.readBytes() }
                        true
                    } else {
                        false
                    }
                } finally {
                    runCatching { conn.disconnect() }
                }
            }.getOrDefault(false)
            if (ok) return true
            runCatching { Thread.sleep(250) }
        }
        return false
    }

    private fun isAlive(process: Process): Boolean = try {
        process.exitValue()
        false
    } catch (_: IllegalThreadStateException) {
        true
    }

    private fun buildInterface(
        mixedPort: Int,
        appProxyMode: String,
        allowedPackages: List<String>,
        disallowedPackages: List<String>,
    ): ParcelFileDescriptor? {
        val builder = Builder()
        builder.setSession("Clash App Proxy")
        builder.setMtu(8500)
        builder.addAddress("172.19.0.1", 30)
        builder.addRoute("0.0.0.0", 0)
        builder.addDnsServer("172.19.0.2")

        if (appProxyMode == "whitelist" && allowedPackages.isNotEmpty()) {
            for (pkg in allowedPackages) {
                if (pkg == packageName) continue
                runCatching { builder.addAllowedApplication(pkg) }
            }
            appendLog("白名单模式: ${allowedPackages.size} 个应用")
        } else {
            // `blacklist` and `override` both keep our own app outside the tun so
            // controller / socket traffic can never loop back into the tunnel.
            runCatching { builder.addDisallowedApplication(packageName) }
            if (appProxyMode == "blacklist") {
                for (pkg in disallowedPackages) {
                    if (pkg == packageName) continue
                    runCatching { builder.addDisallowedApplication(pkg) }
                }
                appendLog("黑名单模式: ${disallowedPackages.size} 个应用")
            } else {
                appendLog("override 模式: 仅本应用直连")
            }
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            runCatching { builder.setHttpProxy(ProxyInfo.buildDirectProxy("127.0.0.1", mixedPort)) }
        }

        return runCatching { builder.establish() }.getOrNull()
    }

    private fun startTProxy(tunFd: Int, mixedPort: Int, dataDir: File) {
        val tproxyFile = File(dataDir, "tproxy.yml")
        runCatching {
            tproxyFile.writeText(
                """
                tunnel:
                  mtu: 8500
                socks5:
                  port: $mixedPort
                  address: 127.0.0.1
                  udp: 'udp'
                misc:
                  task-stack-size: 81920
                  log-level: warn
                """.trimIndent() + "\n",
            )
        }.onFailure { appendLog("写入 tproxy.yml 失败: ${it.message}") }

        Thread {
            runCatching {
                // JNI_OnLoad + RegisterNatives registers this as returning a
                // Boolean, so a `true` here means the tun pump really started.
                val started = TProxyService.TProxyStartService(tproxyFile.absolutePath, tunFd)
                if (started) {
                    appendLog("hev-socks5-tunnel 已接管 TUN fd=$tunFd -> 127.0.0.1:$mixedPort")
                } else {
                    appendLog("TProxyStartService 返回 false：hev-socks5-tunnel 初始化失败，TUN 流量不转发")
                }
            }.onFailure { appendLog("TProxyStartService 失败: ${it.message}") }
        }.apply {
            name = "hev-tproxy"
            isDaemon = true
        }.start()
    }

    // ------------------------------------------------------------------- stop

    private fun failWith(message: String) {
        lastError = message
        appendLog("启动失败: $message")
        shutdown()
    }

    private fun shutdown() {
        runCatching {
            if (TProxyService.loaded && !TProxyService.TProxyStopService()) {
                appendLog("TProxyStopService 返回 false：hev-socks5-tunnel 未在运行")
            }
        }

        runCatching { tunInterface?.close() }
        tunInterface = null

        runCatching { mihomoProcess?.destroy() }
        mihomoProcess = null

        runCatching { logPump?.interrupt() }
        logPump = null

        runCatching { starter?.interrupt() }
        starter = null

        running = false
        startedAtMs = 0L

        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                stopForeground(STOP_FOREGROUND_REMOVE)
            } else {
                @Suppress("DEPRECATION")
                stopForeground(true)
            }
        }
        runCatching { stopSelf() }
    }

    // ----------------------------------------------------------- notification

    private fun ensureChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager = runCatching { getSystemService(NotificationManager::class.java) }.getOrNull() ?: return
        if (manager.getNotificationChannel(CHANNEL_ID) != null) return
        val channel = NotificationChannel(CHANNEL_ID, "Clash VPN", NotificationManager.IMPORTANCE_LOW)
        channel.description = "VPN 转发与内核运行状态"
        channel.setShowBadge(false)
        runCatching { manager.createNotificationChannel(channel) }
    }

    private fun notificationIcon(): Int {
        val byName = resources.getIdentifier("ic_launcher", "mipmap", packageName)
        if (byName != 0) return byName
        val fallback = resources.getIdentifier("icon", "mipmap", packageName)
        if (fallback != 0) return fallback
        val appIcon = applicationInfo.icon
        return if (appIcon != 0) appIcon else android.R.drawable.stat_sys_warning
    }

    private fun buildNotification(): Notification {
        val launch = Intent(this, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        }
        val pending = PendingIntent.getActivity(
            this,
            0,
            launch,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        return builder
            .setContentTitle("Clash App Proxy")
            .setContentText("VPN 转发运行中")
            .setSmallIcon(notificationIcon())
            .setOngoing(true)
            .setContentIntent(pending)
            .build()
    }

    private fun startForegroundCompat() {
        val notification = buildNotification()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
            )
        } else {
            runCatching { startForeground(NOTIFICATION_ID, notification) }
        }
    }

    // ------------------------------------------------------------- companion

    companion object {
        const val ACTION_START = "com.clashappproxy.app.action.START"
        const val ACTION_STOP = "com.clashappproxy.app.action.STOP"

        const val EXTRA_CONFIG_PATH = "configPath"
        const val EXTRA_DATA_DIR = "dataDir"
        const val EXTRA_MIXED_PORT = "mixedPort"
        const val EXTRA_CONTROLLER_PORT = "controllerPort"
        const val EXTRA_APP_PROXY_MODE = "appProxyMode"
        const val EXTRA_ALLOWED_PACKAGES = "allowedPackages"
        const val EXTRA_DISALLOWED_PACKAGES = "disallowedPackages"

        private const val CHANNEL_ID = "clash_vpn_channel"
        private const val NOTIFICATION_ID = 1001
        private const val MAX_LOG_LINES = 150
        private const val CONTROLLER_WAIT_MS = 6_000L

        private val GEO_ASSETS = listOf("geosite.dat", "geoip.dat", "geoip.metadb", "Country.mmdb")

        private val logLock = Any()
        private val recentLogs = ArrayDeque<String>()

        @Volatile
        var running: Boolean = false
            internal set

        @Volatile
        var startedAtMs: Long = 0L
            internal set

        @Volatile
        var version: String = ""
            internal set

        @Volatile
        var corePath: String = ""
            internal set

        @Volatile
        var lastError: String? = null
            internal set

        /** Newest last, capped at [MAX_LOG_LINES]. Safe to call from any thread. */
        fun snapshotLogs(): List<String> = synchronized(logLock) { ArrayList(recentLogs) }

        /** Also used by the JS bridge to seed a log line from the UI side. */
        @JvmStatic
        fun appendLog(line: String) {
            synchronized(logLock) {
                while (recentLogs.size >= MAX_LOG_LINES) recentLogs.removeFirst()
                recentLogs.addLast(line)
            }
        }
    }
}
