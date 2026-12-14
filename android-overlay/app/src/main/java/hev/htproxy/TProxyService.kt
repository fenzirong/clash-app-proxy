package hev.htproxy

/**
 * JNI facade over `libhev-socks5-tunnel.so` (heiher/hev-socks5-tunnel).
 *
 * The shipped `hev-socks5-tunnel.aar` does not rely on name-mangled
 * `Java_hev_htproxy_...` exports: it registers every method from `JNI_OnLoad`
 * through `RegisterNatives`. That means the class name, the method names AND the
 * JNI signatures below must match the AAR byte for byte - otherwise
 * `System.loadLibrary` still succeeds while the first call throws
 * `UnsatisfiedLinkError`. Do not rename, do not move, do not retype.
 *
 * Registered native signatures:
 *  * `TProxyStartService(Ljava/lang/String;I)Z`
 *  * `TProxyStopService()Z`
 *  * `TProxyIsRunning()Z`
 *  * `TProxyGetStats()[J`
 *
 * [loaded] is `false` when the `.so` is missing (absent from the APK, or stripped
 * by R8) or when the ABI does not match; callers must degrade gracefully instead
 * of crashing the VPN service.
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
    external fun TProxyStartService(configPath: String, fd: Int): Boolean

    @JvmStatic
    external fun TProxyStopService(): Boolean

    @JvmStatic
    external fun TProxyIsRunning(): Boolean

    @JvmStatic
    external fun TProxyGetStats(): LongArray
}
