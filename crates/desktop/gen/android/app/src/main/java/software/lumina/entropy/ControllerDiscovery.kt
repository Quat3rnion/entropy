package software.lumina.entropy

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper

/** One foreground browse. Only the main thread owns the queue, lock and UI. */
@Suppress("DEPRECATION") // resolveService is also available on API 24–33.
internal class ControllerDiscovery(
  context: Context,
  private val screen: ConnectScreen,
  private val finish: (Int) -> Unit,
) : NsdManager.DiscoveryListener {
  private val nsd = context.getSystemService(NsdManager::class.java)
  private val wifi = context.applicationContext.getSystemService(WifiManager::class.java)
  private val main = Handler(Looper.getMainLooper())
  private var lock: WifiManager.MulticastLock? = null
  private var active = false
  private val services = mutableMapOf<String, NsdServiceInfo>()
  private val pending = ArrayDeque<NsdServiceInfo>()
  private var resolving: NsdManager.ResolveListener? = null
  private val entries = linkedMapOf<String, NearbyController>()

  fun start() {
    active = true
    try {
      lock = wifi?.createMulticastLock("entropy-discovery")?.apply { acquire() }
      checkNotNull(nsd).discoverServices("_entropy._tcp", NsdManager.PROTOCOL_DNS_SD, this)
      render()
      main.postDelayed({ if (active && entries.isEmpty()) finish(R.string.search_empty) }, 15_000)
      main.postDelayed({ if (active) finish(0) }, 60_000)
    } catch (_: RuntimeException) {
      finish(R.string.search_failed)
    }
  }

  fun stop() {
    if (!active) return
    active = false
    main.removeCallbacksAndMessages(null)
    if (Build.VERSION.SDK_INT >= 34) resolving?.let { runCatching { nsd?.stopServiceResolution(it) } }
    resolving = null
    runCatching { nsd?.stopServiceDiscovery(this) }
    lock?.let { if (it.isHeld) it.release() }
    lock = null
  }

  private fun dispatch(action: () -> Unit) {
    main.post { if (active) action() }
  }

  override fun onDiscoveryStarted(type: String) {}
  override fun onDiscoveryStopped(type: String) = dispatch { finish(0) }
  override fun onStartDiscoveryFailed(type: String, code: Int) = dispatch { finish(R.string.search_failed) }
  override fun onStopDiscoveryFailed(type: String, code: Int) = dispatch { finish(R.string.search_failed) }

  override fun onServiceFound(info: NsdServiceInfo) = dispatch {
    if (!info.serviceType.trim('.').equals("_entropy._tcp", ignoreCase = true)) return@dispatch
    if (services.size >= 32 || services.containsKey(info.serviceName)) return@dispatch
    services[info.serviceName] = info
    pending.addLast(info)
    resolveNext()
  }

  override fun onServiceLost(info: NsdServiceInfo) = dispatch {
    services.remove(info.serviceName)?.let { pending.remove(it) }
    if (entries.remove(info.serviceName) != null) render()
  }

  // Older Android releases permit only one outstanding resolution.
  private fun resolveNext() {
    if (resolving != null || pending.isEmpty()) return
    val requested = pending.removeFirst()
    try {
      val listener = object : NsdManager.ResolveListener {
        override fun onResolveFailed(info: NsdServiceInfo, code: Int) = resolved(null)
        override fun onServiceResolved(info: NsdServiceInfo) = resolved(info)

        private fun resolved(info: NsdServiceInfo?) = dispatch {
          resolving = null
          val name = requested.serviceName
          if (services[name] === requested) {
            val candidate = info?.let { mapService(name, it) }
            if (candidate == null) services.remove(name) else {
              entries[name] = candidate
              render()
            }
          }
          resolveNext()
        }
      }
      resolving = listener
      checkNotNull(nsd).resolveService(requested, listener)
    } catch (_: RuntimeException) {
      finish(R.string.search_failed)
    }
  }

  private fun mapService(name: String, info: NsdServiceInfo): NearbyController? {
    val addresses = if (Build.VERSION.SDK_INT >= 34) info.hostAddresses else listOfNotNull(info.host)
    val txt = mutableMapOf<String, String>()
    for (key in listOf("scheme", "path")) {
      info.attributes[key]?.let { txt[key] = it.toString(Charsets.UTF_8) }
    }
    return addresses.sortedBy { it.address.size }.firstNotNullOfOrNull { address ->
      if (address.isAnyLocalAddress || address.isLoopbackAddress || address.isMulticastAddress) null
      else address.hostAddress?.let { nearbyController(name, it, info.port, txt) }
    }
  }

  private fun render() {
    val message = if (entries.isEmpty()) R.string.search_active else R.string.nearby_choose
    screen.pairingState(message, true, entries.values.toList())
  }
}
