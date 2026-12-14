package hev.htproxy

/**
 * JNI facade over `libhev-socks5-tunnel.so` (heiher/hev-socks5-tunnel).
 *
 * The native library exports the exact symbols
 * `Java_hev_htproxy_TProxyService_TProxyStartService`,
 * `Java_hev_htproxy_TProxyService_TProxyStopService` and
 * `Java_hev_htproxy_TProxyService_TProxyGetStats`, so the package name and the
 * class name are load-bearing. Do not rename, do not move.
 *
 * [loaded] is `false` when the `.so` is not bundled (best-effort CI download) or
 * when the ABI does not match; callers must degrade gracefully instead of
 * crashing the VPN service.
 */
object TProxyService {
    @Volatile
    var loaded: Boolean = false
        private set

    init {
        loaded = try {
            System.loadLibrary("hev-socks5-tunnel")
            true
        } catch (_: Throwable) {
            false
        }
    }

    @JvmStatic
    external fun TProxyStartService(configPath: String, fd: Int)

    @JvmStatic
    external fun TProxyStopService()

    @JvmStatic
    external fun TProxyGetStats(): LongArray
}
