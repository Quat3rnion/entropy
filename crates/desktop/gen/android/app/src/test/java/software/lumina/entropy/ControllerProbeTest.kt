package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.ConnectException
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.security.cert.CertificateException
import javax.net.ssl.SSLHandshakeException

class ControllerProbeTest {
  /** Records every URL the probe asked for and answers from a fixed table. */
  private class FakeFetcher(
    private val answers: Map<String, ProbeExchange>,
    private val panel: Boolean = true,
  ) : ProbeFetcher {
    val requested = mutableListOf<String>()
    override fun fetch(url: String): ProbeExchange {
      requested.add(url)
      return answers[url]
        ?: if (panel && "/api/" !in url) ProbeExchange.Response(200, "<title>Panel</title>", null, "text/html")
        else ProbeExchange.Response(404, "", null)
    }
  }

  private fun health(version: String? = null): String {
    val fields = mutableListOf("\"status\":\"ok\"")
    if (version != null) fields.add("\"version\":\"$version\"")
    return "{${fields.joinToString(",")},\"storage\":{\"backend\":\"sqlite\"}}"
  }

  private fun auth(required: Boolean, principal: String?): String =
    "{\"required\":$required,\"has_users\":true,\"principal\":$principal}"

  private val okAuth = auth(required = false, principal = "null")

  @Test
  fun reportsReachableVersionAndEncryptionForAnHttpsController() {
    val base = "https://entropy.example"
    val fetcher = FakeFetcher(mapOf(
      "$base/api/health" to ProbeExchange.Response(200, health("0.3.1"), null),
      "$base/api/auth/state" to ProbeExchange.Response(200, okAuth, null),
    ))
    val result = ControllerProbe.probe(parse("https://entropy.example"), fetcher)
    assertEquals(
      ProbeResult.Reachable(base, "0.3.1", encrypted = true, signInNeeded = false),
      result,
    )
    assertEquals(listOf("$base/api/health", "$base/", "$base/api/auth/state"), fetcher.requested)
  }

  @Test
  fun showsTheVersionAsUnknownWhenTheControllerDoesNotReportOne() {
    val base = "http://10.0.2.2:8080"
    val fetcher = FakeFetcher(mapOf(
      "$base/api/health" to ProbeExchange.Response(200, health(), null),
      "$base/api/auth/state" to ProbeExchange.Response(200, okAuth, null),
    ))
    val result = ControllerProbe.probe(parse("http://10.0.2.2:8080"), fetcher)
    assertEquals(ProbeResult.Reachable(base, version = null, encrypted = false, signInNeeded = false), result)
  }

  @Test
  fun needsSignInOnlyWhenTheControllerRequiresItAndNobodyIsSignedIn() {
    fun signIn(principal: String?): Boolean? {
      val base = "https://entropy.example"
      val fetcher = FakeFetcher(mapOf(
        "$base/api/health" to ProbeExchange.Response(200, health(), null),
        "$base/api/auth/state" to ProbeExchange.Response(200, auth(required = true, principal), null),
      ))
      val result = ControllerProbe.probe(parse("https://entropy.example"), fetcher)
      return (result as ProbeResult.Reachable).signInNeeded ?: error("no answer")
    }
    assertEquals(true, signIn("null"))
    assertEquals(false, signIn("{\"name\":\"owner\"}"))
  }

  @Test
  fun leavesTheSignInStateUnknownWhenAuthStateCannotBeRead() {
    val base = "https://entropy.example"
    val fetcher = FakeFetcher(mapOf(
      "$base/api/health" to ProbeExchange.Response(200, health(), null),
      "$base/api/auth/state" to ProbeExchange.Response(500, "boom", null),
    ))
    val result = ControllerProbe.probe(parse("https://entropy.example"), fetcher)
    assertEquals(ProbeResult.Reachable(base, version = null, encrypted = true, signInNeeded = null), result)
  }

  @Test
  fun callsAnyOtherResponderNotAnEntropyController() {
    fun notEntropy(health: ProbeExchange): Boolean {
      val result = ControllerProbe.probe(parse("https://other.example"), FakeFetcher(mapOf(
        "https://other.example/api/health" to health,
      )))
      return result is ProbeResult.NotEntropy
    }
    assertTrue(notEntropy(ProbeExchange.Response(404, "not found", null)))
    assertTrue(notEntropy(ProbeExchange.Response(200, "<html>hello</html>", null)))
    assertTrue(notEntropy(ProbeExchange.Response(200, "{\"status\":\"error\"}", null)))
    assertTrue(notEntropy(ProbeExchange.Response(200, "{", null)))
    // A 500 from health is a server error, not a controller.
    assertTrue(notEntropy(ProbeExchange.Response(500, "oops", null)))
  }

  @Test
  fun followsASameOriginRedirectButNotACrossOriginOne() {
    val sameOrigin = FakeFetcher(mapOf(
      "https://entropy.example/api/health" to ProbeExchange.Response(302, "", "https://entropy.example/panel/api/health"),
      "https://entropy.example/panel/api/health" to ProbeExchange.Response(200, health(), null),
      "https://entropy.example/api/auth/state" to ProbeExchange.Response(200, okAuth, null),
    ))
    val followed = ControllerProbe.probe(parse("https://entropy.example"), sameOrigin)
    assertEquals(
      ProbeResult.Reachable("https://entropy.example", null, encrypted = true, signInNeeded = false),
      followed,
    )

    val crossOrigin = FakeFetcher(mapOf(
      "https://entropy.example/api/health" to ProbeExchange.Response(302, "", "https://elsewhere.example/api/health"),
    ))
    val blocked = ControllerProbe.probe(parse("https://entropy.example"), crossOrigin)
    assertEquals(ProbeResult.NotEntropy, blocked)
    assertEquals(listOf("https://entropy.example/api/health"), crossOrigin.requested)
  }

  @Test
  fun fallsBackToHttpWhenTheTlsAttemptFailsForABareAddress() {
    val fetcher = FakeFetcher(mutableMapOf(
      "https://10.0.2.2:8080/api/health" to ProbeExchange.Failure(FailureKind.Tls, "unrecognized SSL message"),
      "http://10.0.2.2:8080/api/health" to ProbeExchange.Response(200, health(), null),
      "http://10.0.2.2:8080/api/auth/state" to ProbeExchange.Response(200, okAuth, null),
    ))
    val result = ControllerProbe.probe(parse("10.0.2.2:8080"), fetcher)
    assertEquals(
      ProbeResult.Reachable("http://10.0.2.2:8080", version = null, encrypted = false, signInNeeded = false),
      result,
    )
    assertEquals(
      listOf(
        "https://10.0.2.2:8080/api/health",
        "http://10.0.2.2:8080/api/health",
        "http://10.0.2.2:8080/",
        "http://10.0.2.2:8080/api/auth/state",
      ),
      fetcher.requested,
    )
  }

  @Test
  fun doesNotDowngradeAfterAnOrdinaryTimeoutOrNetworkFailure() {
    for (kind in listOf(FailureKind.Timeout, FailureKind.Network)) {
      val fetcher = FakeFetcher(mapOf("https://host/api/health" to ProbeExchange.Failure(kind, null)))
      assertEquals(ProbeResult.Failed(kind), ControllerProbe.probe(parse("host"), fetcher))
      assertEquals(listOf("https://host/api/health"), fetcher.requested)
    }
  }

  @Test
  fun fallsBackOnTlsRefusalOrHandshakeFailureButNotOnDns() {
    val refused = FakeFetcher(mutableMapOf(
      "https://bare.example/api/health" to ProbeExchange.Failure(FailureKind.Refused, null),
      "http://bare.example/api/health" to ProbeExchange.Response(200, health(), null),
      "http://bare.example/api/auth/state" to ProbeExchange.Response(200, okAuth, null),
    ))
    assertTrue(ControllerProbe.probe(parse("bare.example"), refused) is ProbeResult.Reachable)

    // A plaintext HTTP server never answers the TLS ClientHello, so the HTTPS attempt
    // times out; a bare address must still reach the controller over HTTP.
    val timedOut = FakeFetcher(mutableMapOf(
      "https://slow.example/api/health" to ProbeExchange.Failure(FailureKind.Tls, "TLS handshake timed out"),
      "http://slow.example/api/health" to ProbeExchange.Response(200, health(), null),
      "http://slow.example/api/auth/state" to ProbeExchange.Response(200, okAuth, null),
    ))
    assertTrue(ControllerProbe.probe(parse("slow.example"), timedOut) is ProbeResult.Reachable)

    // A DNS failure means the host does not exist, so HTTP cannot help.
    val dns = FakeFetcher(mutableMapOf(
      "https://gone.example/api/health" to ProbeExchange.Failure(FailureKind.Dns, null),
    ))
    val result = ControllerProbe.probe(parse("gone.example"), dns)
    assertEquals(ProbeResult.Failed(FailureKind.Dns), result)
    assertEquals(listOf("https://gone.example/api/health"), dns.requested)
  }

  @Test
  fun probesAnExplicitSchemeAsGivenAndNeverFallsBack() {
    val plain = FakeFetcher(mutableMapOf(
      "http://only.example/api/health" to ProbeExchange.Failure(FailureKind.Network, "connection reset"),
    ))
    assertEquals(
      ProbeResult.Failed(FailureKind.Network, "connection reset"),
      ControllerProbe.probe(parse("http://only.example"), plain),
    )
    assertEquals(listOf("http://only.example/api/health"), plain.requested)

    val secure = FakeFetcher(mutableMapOf(
      "https://only.example/api/health" to ProbeExchange.Failure(FailureKind.Tls, "bad cert"),
    ))
    assertEquals(
      ProbeResult.Failed(FailureKind.Tls, "bad cert"),
      ControllerProbe.probe(parse("https://only.example"), secure),
    )
    assertEquals(listOf("https://only.example/api/health"), secure.requested)
  }

  /** A healthy controller at [base] whose entry page at [page] answers [panel]. */
  private fun probeWithPanel(
    address: String,
    panel: Map<String, ProbeExchange>,
  ): Pair<ProbeResult, List<String>> {
    val base = address.trimEnd('/')
    val fetcher = FakeFetcher(mapOf(
      "$base/api/health" to ProbeExchange.Response(200, health(), null),
      "$base/api/auth/state" to ProbeExchange.Response(200, okAuth, null),
    ) + panel, panel = false)
    return ControllerProbe.probe(parse(address), fetcher) to fetcher.requested
  }

  private fun page(status: Int = 200, type: String? = "text/html; charset=utf-8") =
    ProbeExchange.Response(status, "", null, type)

  @Test
  fun refusesAControllerThatDoesNotServeThePanel() {
    for (answer in listOf(
      page(401, "application/json"),
      page(404, "text/plain"),
      page(200, "application/json"),
      page(200, null),
    )) {
      val (result, _) = probeWithPanel("http://10.0.0.1:8080", mapOf("http://10.0.0.1:8080/" to answer))
      assertEquals(answer.toString(), ProbeResult.NoPanel, result)
    }
  }

  @Test
  fun neverDowngradesToHttpBecauseAnHttpsControllerHasNoPanel() {
    val (result, requested) = probeWithPanel("https://api.example", mapOf("https://api.example/" to page(401)))
    assertEquals(ProbeResult.NoPanel, result)
    val bare = FakeFetcher(mapOf(
      "https://api.example/api/health" to ProbeExchange.Response(200, health(), null),
      "https://api.example/" to ProbeExchange.Failure(FailureKind.Refused, null),
    ), panel = false)
    assertTrue(ControllerProbe.probe(parse("api.example"), bare) is ProbeResult.Failed)
    assertTrue((requested + bare.requested).none { it.startsWith("http://") })
  }

  @Test
  fun findsAPanelUnderAPathPrefixAndBehindASameOriginRedirect() {
    val (prefix, requested) = probeWithPanel(
      "https://host.example/entropy",
      mapOf(
        "https://host.example/entropy" to ProbeExchange.Response(301, "", "/entropy/"),
        "https://host.example/entropy/" to page(),
      ),
    )
    assertTrue(prefix.toString(), prefix is ProbeResult.Reachable)
    assertEquals("https://host.example/entropy", (prefix as ProbeResult.Reachable).base)
    assertTrue("https://host.example/entropy/" in requested)

    val (relative, _) = probeWithPanel("https://host.example", mapOf(
      "https://host.example/" to ProbeExchange.Response(302, "", "login"),
      "https://host.example/login" to page(),
    ))
    assertTrue(relative.toString(), relative is ProbeResult.Reachable)
  }

  @Test
  fun treatsAGatewayAsTheDesktopRuleDoes() {
    // A sign-in page served as HTML on this origin is accepted.
    val (html, _) = probeWithPanel("https://gate.example", mapOf("https://gate.example/" to page()))
    assertTrue(html is ProbeResult.Reachable)
    // The app cannot follow a gateway to another origin, and does not ask it.
    val (away, requested) = probeWithPanel("https://gate.example", mapOf(
      "https://gate.example/" to ProbeExchange.Response(302, "", "https://sso.example/login"),
    ))
    assertEquals(ProbeResult.NoPanel, away)
    assertTrue(requested.none { "sso.example" in it })
  }

  @Test
  fun knowsFromTheDocumentTypeThatASavedControllerHasNoPanel() {
    assertTrue(ControllerProbe.lacksPanel("\"application/json\""))
    assertTrue(ControllerProbe.lacksPanel("\"text/plain\""))
    assertFalse(ControllerProbe.lacksPanel("\"text/html\""))
    // No answer from the page is not proof.
    assertFalse(ControllerProbe.lacksPanel("null"))
    assertFalse(ControllerProbe.lacksPanel(null))
  }

  @Test
  fun classifiesNetworkFailuresByCause() {
    assertEquals(FailureKind.Dns, failureKindOf(UnknownHostException("entropy.example")))
    assertEquals(FailureKind.Timeout, failureKindOf(SocketTimeoutException("timed out")))
    assertEquals(FailureKind.Refused, failureKindOf(ConnectException("Connection refused")))
    assertEquals(FailureKind.Tls, failureKindOf(SSLHandshakeException("unrecognized SSL message")))
    assertEquals(FailureKind.Tls, failureKindOf(CertificateException("expired")))
    // A handshake failure wrapped in a generic IO error is still a TLS failure.
    assertEquals(FailureKind.Tls, failureKindOf(java.io.IOException("handshake", SSLHandshakeException("bad cert"))))
    assertEquals(FailureKind.Network, failureKindOf(java.io.IOException("Connection reset")))
    // A plain IO error is never mistaken for a DNS, timeout, refusal or TLS problem.
    assertEquals(FailureKind.Network, failureKindOf(java.io.IOException("broken pipe")))
  }

  private fun failureKindOf(error: Throwable): FailureKind =
    ControllerProbe.classifyFailure(error).kind

  private fun parse(value: String) = checkNotNull(parseControllerAddress(value))
}

class ProbeJsonTest {
  @Test
  fun readsTopLevelFieldsAndSkipsNestedValues() {
    val fields = ProbeJson.parse(
      """{"status":"ok","storage":{"backend":"sqlite","warning":"x"},"event_log":[1,2],""" +
        """"version":"0.3.1","sandbox_warmup":"not_required"}"""
    ) ?: error("valid object did not parse")
    assertEquals("ok", ProbeJson.text(fields, "status"))
    assertEquals("0.3.1", ProbeJson.text(fields, "version"))
    assertEquals("not_required", ProbeJson.text(fields, "sandbox_warmup"))
    assertNull(ProbeJson.text(fields, "storage"))
    assertNull(ProbeJson.text(fields, "event_log"))
    assertNull(ProbeJson.text(fields, "missing"))
  }

  @Test
  fun readsBooleansAndNull() {
    val fields = ProbeJson.parse("""{"required":true,"has_users":false,"principal":null}""")
      ?: error("valid object did not parse")
    assertEquals(true, ProbeJson.flag(fields, "required"))
    assertEquals(false, ProbeJson.flag(fields, "has_users"))
    assertEquals(true, ProbeJson.isNull(fields, "principal"))
    assertNull(ProbeJson.flag(fields, "principal"))
    assertNull(ProbeJson.isNull(fields, "missing"))

    val signedIn = ProbeJson.parse("""{"required":true,"principal":{"name":"owner"}}""")
      ?: error("valid object did not parse")
    assertEquals(false, ProbeJson.isNull(signedIn, "principal"))
  }

  @Test
  fun decodesStringEscapes() {
    val fields = ProbeJson.parse("""{"version":"1.0 \"rc\" \\ \u0041\n"}""")
      ?: error("valid object did not parse")
    assertEquals("1.0 \"rc\" \\ A\n", ProbeJson.text(fields, "version"))
  }

  @Test
  fun rejectsAnythingThatIsNotASingleJsonObject() {
    assertNull(ProbeJson.parse("{} trailing"))
    assertNull(ProbeJson.parse("""{"status":"ok","bad":[}]}"""))
    assertNull(ProbeJson.parse("""{"status":"ok","bad":1.2.3}"""))
    assertNull(ProbeJson.parse(""))
    assertNull(ProbeJson.parse("[]"))
    assertNull(ProbeJson.parse("{\"a\":1} trailing"))
    assertNull(ProbeJson.parse("{\"a\"}"))
    assertNull(ProbeJson.parse("{\"a\":}"))
    assertNull(ProbeJson.parse("{\"a\":tru}"))
    assertNull(ProbeJson.parse("{\"a\":\"unterminated"))
    assertNull(ProbeJson.parse("{\"a\":\"bad \\q escape\"}"))
    assertNull(ProbeJson.parse("{\"status\":\"ok\"}{\"other\":true}"))
  }
}
