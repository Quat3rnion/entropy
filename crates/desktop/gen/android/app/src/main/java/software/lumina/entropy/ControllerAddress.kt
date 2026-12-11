package software.lumina.entropy

/**
 * A controller address as typed by the user, before any probe decides the scheme.
 *
 * [scheme] is `null` when the input carried no scheme; the connect flow then probes
 * HTTPS first and falls back to HTTP. [port] is `null` when the input carried no
 * explicit port. [host] never keeps the IPv6 brackets and is lowercased. [path] is
 * the optional base path exactly as typed; it is empty for a plain origin.
 */
internal data class ControllerAddress(
  val scheme: String?,
  val host: String,
  val port: Int?,
  val path: String,
) {
  fun hasExplicitScheme(): Boolean = scheme != null

  /** The schemes to probe, in order. Scheme-less input tries HTTPS first. */
  fun schemesToProbe(): List<String> = if (scheme != null) listOf(scheme) else listOf("https", "http")

  /** True only for an explicit HTTPS scheme; scheme-less input is unknown until probed. */
  fun encryptedByDefault(): Boolean = scheme == "https"

  /** The full base URL for a resolved scheme, normalizing away a default port. Null without a scheme. */
  fun baseString(): String? = scheme?.let(::urlFor)

  /** The full base URL for a resolved scheme. The brackets return for IPv6 hosts. */
  fun urlFor(scheme: String): String {
    val defaultPort = if (scheme == "https") 443 else 80
    // Keep an explicit port unless it is the scheme default, which normalizes away.
    val showPort = port != null && port != defaultPort
    val hostPart = if (host.indexOf(':') >= 0) "[$host]" else host
    return scheme + "://" + hostPart + (if (showPort) ":$port" else "") + path
  }
}

private const val MAX_HOST_LENGTH = 253
private const val MAX_LABEL_LENGTH = 63

/**
 * Parses a controller address without touching the network.
 *
 * Accepts a full `http`/`https` URL, a bare host, `host:port`, IPv4:port and
 * bracketed `[IPv6]:port`. An explicit scheme must be http or https. Credentials
 * (`user@host`), a query, a fragment and any unusable port or host are rejected
 * with `null`. An unbracketed IPv6 literal is accepted as a bare host.
 */
internal fun parseControllerAddress(value: String): ControllerAddress? {
  val input = value.trim()
  if (input.isEmpty()) return null
  var scheme: String? = null
  var rest = input
  val separator = input.indexOf("://")
  if (separator >= 0) {
    val candidate = input.substring(0, separator).lowercase()
    if (candidate.isEmpty() || (candidate != "http" && candidate != "https")) return null
    scheme = candidate
    rest = input.substring(separator + 3)
  } else if (input.startsWith("//")) {
    return null
  }
  if (rest.isEmpty()) return null
  if ('?' in rest || '#' in rest) return null
  val slash = rest.indexOf('/')
  val authority = if (slash >= 0) rest.substring(0, slash) else rest
  val path = if (slash >= 0) rest.substring(slash) else ""
  if (authority.isEmpty() || authority.indexOf('@') >= 0) return null
  val hostPort = parseHostPort(authority.lowercase()) ?: return null
  val host = hostPort.first.lowercase()
  if (!isValidHost(host)) return null
  val address = ControllerAddress(scheme, host, hostPort.second, path)
  return address.takeIf { runCatching { java.net.URI(it.urlFor(scheme ?: "https")).host }.getOrNull() != null }
}

/** Splits an authority into a host and an optional port. The port must be 1..65535 without leading zeros. */
private fun parseHostPort(authority: String): Pair<String, Int?>? {
  if (authority.startsWith("[")) {
    val close = authority.indexOf(']')
    if (close < 0) return null
    val host = authority.substring(1, close)
    if (!isValidIpv6(host)) return null
    val remainder = authority.substring(close + 1)
    return when {
      remainder.isEmpty() -> host to null
      remainder.startsWith(":") -> parsePort(remainder.substring(1))?.let { host to it }
      else -> null
    }
  }
  val colon = authority.lastIndexOf(':')
  if (colon < 0) return authority to null
  val host = authority.substring(0, colon)
  val port = parsePort(authority.substring(colon + 1))
  if (port != null && isDomainOrIpv4(host)) return host to port
  // An unbracketed IPv6 literal keeps every colon and carries no port.
  if (isValidIpv6(authority)) return authority to null
  return null
}

private fun parsePort(value: String): Int? {
  if (!value.matches(Regex("[1-9][0-9]{0,4}"))) return null
  return value.toInt().takeIf { it in 1..65535 }
}

private fun isDomainOrIpv4(host: String): Boolean =
  host.isNotEmpty() && (isIpv4(host) || isDomain(host))

/** A host literal is an IPv4 address, an IPv6 literal, or a domain name. */
private fun isValidHost(host: String): Boolean =
  host.isNotEmpty() && (isIpv4(host) || isValidIpv6(host) || isDomain(host))

/** Four dotted decimal octets, each 0..255 without leading zeros. */
private fun isIpv4(host: String): Boolean {
  val parts = host.split('.')
  if (parts.size != 4) return false
  return parts.all { part ->
    part.matches(Regex("0|[1-9][0-9]?|[1-9][0-9]{2}")) && part.toInt() <= 255
  }
}

/** RFC 1123 names: dot-separated labels of letters, digits and inner hyphens. An all-numeric
 *  name that is not an IPv4 literal is a typo, not a domain. */
private fun isDomain(host: String): Boolean {
  if (host.length > MAX_HOST_LENGTH) return false
  if (host.all { it.isDigit() || it == '.' }) return false
  return host.split('.').all { label ->
    label.length in 1..MAX_LABEL_LENGTH && label.matches(Regex("[a-z0-9]([a-z0-9-]*[a-z0-9])?"))
  }
}

/** A strict IPv6 literal, optionally with a `%zone` or `:zone` interface suffix. */
private fun isValidIpv6(value: String): Boolean {
  if (value.indexOf('%') >= 0) {
    val cut = value.indexOf('%')
    return isValidIpv6(value.substring(0, cut)) &&
      value.substring(cut + 1).matches(Regex("[A-Za-z0-9_-]+"))
  }
  if (value.indexOf(':') < 0) return false
  val halves = value.split("::", limit = 3)
  if (halves.size > 2) return false
  val left = halves.getOrNull(0).orEmpty()
  val right = halves.getOrNull(1).orEmpty()
  val leftGroups = if (left.isEmpty()) emptyList() else left.split(':')
  val rightGroups = if (right.isEmpty()) emptyList() else right.split(':')
  if (leftGroups.any { !isHexGroup(it) } || rightGroups.any { !isHexGroup(it) }) return false
  val total = leftGroups.size + rightGroups.size
  return if (halves.size == 2) total in 1..7 else total == 8
}

private fun isHexGroup(group: String): Boolean = group.matches(Regex("[0-9a-fA-F]{1,4}"))
