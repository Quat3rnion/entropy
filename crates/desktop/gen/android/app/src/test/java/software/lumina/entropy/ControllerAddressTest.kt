package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ControllerAddressTest {
  @Test
  fun acceptsFullUrlsWithEitherScheme() {
    val secure = parse("https://entropy.example")
    assertEquals("https", secure?.scheme)
    assertEquals("entropy.example", secure?.host)
    assertNull(secure?.port)
    assertEquals("", secure?.path)
    assertTrue(secure!!.encryptedByDefault())

    val plain = parse("http://entropy.example")
    assertEquals("http", plain?.scheme)
    assertEquals("entropy.example", plain?.host)
    assertFalse(plain!!.encryptedByDefault())

    // A scheme is case-insensitive; the host is lowercased.
    val upper = parse("HTTPS://Entropy.Example")
    assertEquals("https", upper?.scheme)
    assertEquals("entropy.example", upper?.host)
  }

  @Test
  fun acceptsBareHostsHostPortAndIpv4Port() {
    val bare = parse("entropy.example")
    assertNull(bare?.scheme)
    assertEquals("entropy.example", bare?.host)
    assertNull(bare?.port)

    val withPort = parse("entropy.example:8443")
    assertEquals("entropy.example", withPort?.host)
    assertEquals(8443, withPort?.port)

    val loopback = parse("127.0.0.1:7860")
    assertEquals("127.0.0.1", loopback?.host)
    assertEquals(7860, loopback?.port)

    val emulator = parse("10.0.2.2:9")
    assertEquals("10.0.2.2", emulator?.host)
    assertEquals(9, emulator?.port)
  }

  @Test
  fun acceptsBracketedIpv6WithAndWithoutAPort() {
    val bare = parse("[::1]")
    assertEquals("::1", bare?.host)
    assertNull(bare?.port)

    val withPort = parse("[fe80::1%eth0]:8443")
    assertEquals("fe80::1%eth0", withPort?.host)
    assertEquals(8443, withPort?.port)

    val secure = parse("https://[2001:db8::1]:443/panel")
    assertEquals("https", secure?.scheme)
    assertEquals("2001:db8::1", secure?.host)
    assertEquals(443, secure?.port)
    assertEquals("/panel", secure?.path)

    // An unbracketed IPv6 literal without a port is a bare host.
    val compressed = parse("::1")
    assertEquals("::1", compressed?.host)
    assertNull(compressed?.port)
    val full = parse("2001:db8::1")
    assertEquals("2001:db8::1", full?.host)
  }

  @Test
  fun keepsAnOptionalBasePath() {
    val withPath = parse("https://entropy.example/panel")
    assertEquals("/panel", withPath?.path)
    assertEquals("https://entropy.example/panel", withPath?.baseString())

    val root = parse("http://entropy.example/")
    assertEquals("/", root?.path)
    assertEquals("http://entropy.example/", root?.baseString())
  }

  @Test
  fun rejectsCredentialsQueriesFragmentsAndBadPorts() {
    assertNull(parse("[example.com]:80"))
    assertNull(parse("host/[?query]"))
    assertNull(parse("host/bad path"))
    assertNull(parse("https://user:pass@entropy.example"))
    assertNull(parse("user@entropy.example"))
    assertNull(parse("https://entropy.example/?next=x"))
    assertNull(parse("entropy.example#top"))
    assertNull(parse("https://entropy.example:0"))
    assertNull(parse("https://entropy.example:65536"))
    assertNull(parse("entropy.example:99999"))
    assertNull(parse("entropy.example:abc"))
    assertNull(parse("entropy.example:8080:9090"))
    assertNull(parse("entropy.example:"))
    assertNull(parse(":8080"))
    assertNull(parse("ftp://entropy.example"))
    assertNull(parse("ws://entropy.example"))
    assertNull(parse(""))
    assertNull(parse("   "))
    assertNull(parse("//entropy.example"))
    assertNull(parse("https://"))
    assertNull(parse("entropy.example:080"))
    assertNull(parse("10.0.2.256:80"))
    assertNull(parse("10.0.2:80"))
    assertNull(parse("-entropy.example"))
    assertNull(parse("entropy-.example"))
    assertNull(parse("https://[::1"))
    assertNull(parse("https://[fe80::1]x"))
    assertNull(parse("[::1]x:80"))
  }

  @Test
  fun reportsWhichSchemeWouldBeProbedFirst() {
    // Scheme-less input is probed with HTTPS first, then HTTP.
    assertEquals(listOf("https", "http"), parse("10.0.2.2:8080")?.schemesToProbe())
    // An explicit scheme is probed as given.
    assertEquals(listOf("http"), parse("http://10.0.2.2:8080")?.schemesToProbe())
    assertEquals(listOf("https"), parse("https://entropy.example")?.schemesToProbe())
  }

  private fun parse(value: String): ControllerAddress? = parseControllerAddress(value)
}
