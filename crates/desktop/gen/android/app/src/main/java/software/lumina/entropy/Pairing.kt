package software.lumina.entropy

private const val PREFIX = "entropy-controller:"
private val segment = Regex("[A-Za-z0-9._~-]+")

// The web pairing code carries just an explicit URL and an optional panel base path.
internal fun pairingUrl(payload: String): String? {
  if (!payload.startsWith(PREFIX) || payload.length > 2048) return null
  val raw = payload.removePrefix(PREFIX)
  if (raw != raw.trim()) return null
  val address = parseControllerAddress(raw) ?: return null
  val path = address.path.removeSuffix("/")
  if (path.isNotEmpty() && path.drop(1).split('/').any {
      it == "." || it == ".." || !segment.matches(it)
    }) return null
  return address.copy(path = path).baseString()
}

internal data class NearbyController(val name: String, val url: String)

internal fun nearbyController(name: String, host: String, port: Int, txt: Map<String, String>): NearbyController? {
  val scheme = txt["scheme"]?.lowercase() ?: return null
  val path = txt["path"] ?: "/"
  if (scheme !in setOf("http", "https") || !path.startsWith('/') || port !in 1..65535) return null
  if (name.isBlank() || name.length > 63 || name.any { it.isISOControl() || it.category == CharCategory.FORMAT }) return null
  // NSD supplies a numeric InetAddress, never a hostname from TXT.
  val parsed = parseControllerAddress(host) ?: return null
  if (parsed.host != host.lowercase() || parsed.port != null || parsed.path.isNotEmpty()) return null
  if (':' !in host && !host.all { it.isDigit() || it == '.' }) return null
  if (host.startsWith("127.") || host == "0.0.0.0" || host == "::1" || host == "0:0:0:0:0:0:0:1") return null
  val base = parsed.copy(scheme = scheme, port = port, path = path).urlFor(scheme)
  return NearbyController(name, pairingUrl(PREFIX + base) ?: return null)
}
