package software.lumina.entropy

import java.net.ConnectException
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.SocketTimeoutException
import java.net.URI
import java.net.UnknownHostException
import java.security.GeneralSecurityException
import javax.net.ssl.SSLException

/** Why a probe could not talk to an address at all. */
internal enum class FailureKind { Dns, Refused, Timeout, Tls, Network }

/** One raw GET outcome: an HTTP answer, or a failure before an answer arrived. */
internal sealed interface ProbeExchange {
  data class Response(
    val status: Int,
    val body: String,
    val location: String?,
    val contentType: String? = null,
  ) : ProbeExchange
  data class Failure(val kind: FailureKind, val reason: String?) : ProbeExchange
}

/** Performs one GET without proxy, caches or automatic redirects. Replaceable in tests. */
internal fun interface ProbeFetcher {
  fun fetch(url: String): ProbeExchange
}

/** What the connect flow shows after a probe. */
internal sealed interface ProbeResult {
  /**
   * An Entropy controller answered. [base] is the URL that worked, so the UI can show
   * which scheme was used before saving. [version] is `null` when the controller does
   * not report one; [signInNeeded] is `null` when the auth state could not be read.
   */
  data class Reachable(
    val base: String,
    val version: String?,
    val encrypted: Boolean,
    val signInNeeded: Boolean?,
  ) : ProbeResult

  /** Something answered, but it is not an Entropy controller. */
  data object NotEntropy : ProbeResult

  /** An Entropy controller answered, but this address does not serve the operator panel. */
  data object NoPanel : ProbeResult

  /** The address could not be reached. [reason] carries the TLS detail when present. */
  data class Failed(val kind: FailureKind, val reason: String? = null) : ProbeResult
}

internal object ControllerProbe {
  private const val MAX_REDIRECTS = 3

  /**
   * Probes one address. Scheme-less input tries HTTPS first and falls back to HTTP when
   * the TLS handshake fails or the connection is refused. Never downgrade a slow
   * response from a working TLS endpoint or an explicit HTTPS address.
   */
  fun probe(address: ControllerAddress, fetcher: ProbeFetcher = HttpProbeFetcher): ProbeResult {
    val schemes = address.schemesToProbe()
    var failure: ProbeResult.Failed? = null
    for ((step, scheme) in schemes.withIndex()) {
      val result = probeScheme(address, scheme, fetcher)
      if (result is ProbeResult.Reachable) return result
      if (result is ProbeResult.Failed) failure = result
      val mayFallBack = !address.hasExplicitScheme() && step == 0 && result is ProbeResult.Failed &&
        (result.kind == FailureKind.Tls || result.kind == FailureKind.Refused)
      if (!mayFallBack) return result
    }
    return failure ?: ProbeResult.Failed(FailureKind.Network)
  }

  private fun probeScheme(address: ControllerAddress, scheme: String, fetcher: ProbeFetcher): ProbeResult {
    val base = address.urlFor(scheme)
    return when (val exchange = fetchFollowing(endpoint(base, "/api/health"), fetcher)) {
      is ProbeExchange.Failure -> ProbeResult.Failed(exchange.kind, exchange.reason)
      is ProbeExchange.Response -> {
        if (exchange.status != 200) return ProbeResult.NotEntropy
        val fields = ProbeJson.parse(exchange.body) ?: return ProbeResult.NotEntropy
        if (ProbeJson.text(fields, "status") != "ok") return ProbeResult.NotEntropy
        panelProblem(base, fetcher) ?: reachable(base, scheme, fields, fetcher)
      }
    }
  }

  /** One GET that follows redirects on the same origin only. */
  private fun fetchFollowing(start: String, fetcher: ProbeFetcher): ProbeExchange {
    var url = start
    var redirects = 0
    while (true) {
      val exchange = fetcher.fetch(url)
      if (exchange !is ProbeExchange.Response || exchange.status !in 300..399 || redirects >= MAX_REDIRECTS) {
        return exchange
      }
      url = exchange.location?.let { resolveSameOrigin(url, it) } ?: return exchange
      redirects++
    }
  }

  /** The rule of the desktop `check_panel`: the page the app opens must answer with HTML. */
  private fun panelProblem(base: String, fetcher: ProbeFetcher): ProbeResult? {
    // A relative redirect cannot resolve against an empty path.
    val page = if (URI(base).rawPath.isEmpty()) "$base/" else base
    return when (val exchange = fetchFollowing(page, fetcher)) {
      // The scheme already answered, so this failure must not start the HTTP fallback.
      is ProbeExchange.Failure -> ProbeResult.Failed(
        if (exchange.kind == FailureKind.Timeout) FailureKind.Timeout else FailureKind.Network,
      )
      is ProbeExchange.Response -> {
        val type = exchange.contentType?.substringBefore(';')?.trim()
        if (exchange.status in 200..299 && type.equals("text/html", ignoreCase = true)) null
        else ProbeResult.NoPanel
      }
    }
  }

  /** [documentType] is `document.contentType` of a loaded page, as the WebView encodes it. */
  fun lacksPanel(documentType: String?): Boolean =
    documentType != null && documentType.startsWith('"') && documentType != "\"text/html\""

  private fun reachable(base: String, scheme: String, health: Map<String, ProbeValue>, fetcher: ProbeFetcher): ProbeResult {
    val version = ProbeJson.text(health, "version")
    var signInNeeded: Boolean? = null
    val auth = fetcher.fetch(endpoint(base, "/api/auth/state"))
    if (auth is ProbeExchange.Response && auth.status == 200) {
      val fields = ProbeJson.parse(auth.body)
      if (fields != null) {
        val required = ProbeJson.flag(fields, "required")
        val noPrincipal = ProbeJson.isNull(fields, "principal")
        if (required != null && noPrincipal != null) signInNeeded = required && noPrincipal
      }
    }
    return ProbeResult.Reachable(base, version, encrypted = scheme == "https", signInNeeded)
  }

  /** Maps any exception from a probe connection to a failure kind, following the cause chain. */
  fun classifyFailure(error: Throwable): ProbeExchange.Failure {
    var tls: ProbeExchange.Failure? = null
    var dns = false
    var timeout = false
    var refused = false
    var current: Throwable? = error
    var depth = 0
    // A bounded walk avoids cause cycles without an identity set.
    while (current != null && depth < 16) {
      when (current) {
        is UnknownHostException -> dns = true
        is SocketTimeoutException -> timeout = true
        is SSLException, is GeneralSecurityException ->
          if (tls == null) tls = ProbeExchange.Failure(FailureKind.Tls, current.message)
        is ConnectException -> refused = true
      }
      current = current.cause
      depth++
    }
    return when {
      dns -> ProbeExchange.Failure(FailureKind.Dns, null)
      timeout -> ProbeExchange.Failure(FailureKind.Timeout, null)
      tls != null -> tls
      refused -> ProbeExchange.Failure(FailureKind.Refused, null)
      else -> ProbeExchange.Failure(FailureKind.Network, error.message)
    }
  }

  private fun endpoint(base: String, path: String): String = base.trimEnd('/') + path

  /** Resolves a redirect Location and keeps it only when it stays on the controller origin. */
  private fun resolveSameOrigin(base: String, location: String): String? = try {
    val target = URI(base).resolve(URI(location))?.toString()
    if (target != null && URI(target).rawUserInfo == null && sameOrigin(URI(base), URI(target))) target else null
  } catch (_: Exception) {
    null
  }

  private fun sameOrigin(a: URI, b: URI): Boolean =
    a.scheme == b.scheme && a.host.equals(b.host, ignoreCase = true) && effectivePort(a) == effectivePort(b)

  private fun effectivePort(uri: URI): Int =
    if (uri.port != -1) uri.port else if (uri.scheme == "https") 443 else 80
}

/** The real fetcher: one GET per URL, no proxy, no caches, no automatic redirects. */
internal object HttpProbeFetcher : ProbeFetcher {
  private const val BODY_LIMIT = 65536

  override fun fetch(url: String): ProbeExchange {
    val connection = try {
      URI(url).toURL().openConnection(Proxy.NO_PROXY) as HttpURLConnection
    } catch (error: Exception) {
      return ControllerProbe.classifyFailure(error)
    }
    try {
      connection.requestMethod = "GET"
      connection.instanceFollowRedirects = false
      connection.connectTimeout = 5000
      connection.readTimeout = 5000
      connection.useCaches = false
      connection.setRequestProperty("Accept", "application/json, text/html")
      // tiny_http can wait for a line ending when it receives a TLS ClientHello.
      // Separate handshake reads from timeouts reading an actual HTTPS response.
      if (connection is javax.net.ssl.HttpsURLConnection) {
        try {
          connection.connect()
        } catch (error: SocketTimeoutException) {
          if (error.message?.contains("read timed out", ignoreCase = true) == true) {
            return ProbeExchange.Failure(FailureKind.Tls, "TLS handshake timed out")
          }
          throw error
        }
      }
      val status = connection.responseCode
      val body = if (status in 200..299) {
        connection.inputStream.use { String(it.readNBytesCompat(BODY_LIMIT), Charsets.UTF_8) }
      } else {
        ""
      }
      return ProbeExchange.Response(status, body, connection.getHeaderField("Location"), connection.contentType)
    } catch (error: Exception) {
      return ControllerProbe.classifyFailure(error)
    } finally {
      connection.disconnect()
    }
  }
}
