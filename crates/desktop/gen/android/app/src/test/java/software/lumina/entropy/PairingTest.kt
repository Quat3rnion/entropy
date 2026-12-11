package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PairingTest {
  @Test fun acceptsOnlyAnEntropyCodeWithAnExplicitControllerUrl() {
    assertEquals("https://home.example/panel", pairingUrl("entropy-controller:https://HOME.example:443/panel"))
    assertEquals("http://[fd00::2]:8100", pairingUrl("entropy-controller:http://[fd00::2]:8100"))
    for (invalid in listOf("http://home", "other:https://home", "entropy-controller:home:80",
        "entropy-controller:ftp://home", "entropy-controller:https://user:pass@home",
        "entropy-controller:https://home?token=abc", "entropy-controller:http://home/#secret",
        "entropy-controller:https://home\n", "entropy-controller:https://home/path%0afoo",
        "entropy-controller:https://home//elsewhere", "entropy-controller:https://home/token=secret")) {
      assertNull(invalid, pairingUrl(invalid))
    }
  }

  @Test fun mapsOnlyAddressFieldsFromAnAdvertisement() {
    val txt = mapOf("scheme" to "http", "path" to "/", "version" to "1", "token" to "ignored")
    assertEquals(NearbyController("Home", "http://192.168.1.8:8100"),
      nearbyController("Home", "192.168.1.8", 8100, txt))
    assertEquals(NearbyController("Work", "https://[fd00::2]/panel"),
      nearbyController("Work", "fd00::2", 443, mapOf("scheme" to "https", "path" to "/panel")))
  }

  @Test fun rejectsInvalidOrAmbiguousAdvertisements() {
    fun record(host: String = "10.0.0.2", port: Int = 80, path: String = "/", scheme: String = "http") =
      nearbyController("Home", host, port, mapOf("path" to path, "scheme" to scheme))
    for (bad in listOf("user@host", "10.0.0.1/evil", "10.0.0.1?x", "0.0.0.0", "127.0.0.1", "::1"))
      assertNull(record(host = bad))
    for (bad in listOf("//host", "/?token=x", "/#token", "/../else", "https://other"))
      assertNull(record(path = bad))
    assertNull(record(port = 0))
    assertNull(record(port = 65536))
    assertNull(record(scheme = "ftp"))
    assertNull(nearbyController("Home", "10.0.0.2", 80, emptyMap()))
  }
}
