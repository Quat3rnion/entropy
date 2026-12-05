package software.lumina.entropy

import com.sun.net.httpserver.HttpServer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetSocketAddress
import java.net.URI
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

class AppUpdatesTest {
  @Test
  fun keepsViewerAuthButRequiresTheExactPhoneLaunchCookieOnLoopback() {
    val cookies = "entropy_phone=old; unrelated=secret; entropy_phone=current; entropy_session=viewer"
    assertEquals("entropy_phone=current; entropy_session=viewer", AppUpdates.credentials(cookies, "current"))
    assertEquals("entropy_session=viewer", AppUpdates.credentials(cookies, null))
    assertEquals("entropy_phone=current", AppUpdates.credentials("entropy_phone=current", "current"))
    assertEquals(null, AppUpdates.credentials(cookies, "missing"))
  }

  @Test
  fun startsOnceAfterPhoneViewerSignInAndStillAllowsManualChecks() {
    val state = AppUpdateState()
    val base = URI("http://127.0.0.1:34567/")
    val launchOnly = AppUpdateState.Target(base, "entropy_phone=launch", "entropy_phone=launch", true)
    val signedIn = launchOnly.copy(
      cookie = "entropy_phone=launch; entropy_session=viewer",
      manualCookie = "entropy_phone=launch; entropy_session=viewer",
    )
    val anonymous = checkNotNull(state.select(launchOnly))
    assertTrue(state.begin(anonymous, manual = false))
    state.finish(anonymous, AppUpdates.Result.SignInRequired)
    assertFalse(state.begin(anonymous, manual = false))
    assertFalse(state.begin(anonymous, manual = true))

    val viewer = checkNotNull(state.select(signedIn))
    assertTrue(state.begin(viewer, manual = false))
    assertFalse(state.begin(viewer, manual = false))
    state.select(null)
    assertFalse(state.isEligible(viewer))
    state.finish(viewer, AppUpdates.Result.Checked(null))
    assertNotNull(state.select(signedIn))
    assertFalse(state.begin(viewer, manual = false))
    assertTrue(state.begin(viewer, manual = true))
    state.finish(viewer, AppUpdates.Result.Checked(null))

    val afterSignOut = checkNotNull(state.select(launchOnly))
    assertFalse(state.begin(afterSignOut, manual = false))
    assertEquals(null, afterSignOut.result)
  }

  @Test
  fun usesTheSelectedControllerPathAndCredentialsForEachCheck() {
    val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
    val received = AtomicReference<List<String?>>()
    server.createContext("/") { request ->
      request.use {
        received.set(listOf(it.requestMethod, it.requestURI.path, it.requestHeaders.getFirst("Cookie")))
        it.sendResponseHeaders(401, -1)
      }
    }
    server.start()
    try {
      val base = URI("http://127.0.0.1:${server.address.port}/controller/")
      assertEquals(AppUpdates.Result.SignInRequired, AppUpdates.check(base, false, "entropy_session=test", false))
      assertEquals(listOf("GET", "/controller/api/updates", "entropy_session=test"), received.get())
      val phoneCookies = "entropy_phone=test; entropy_session=viewer"
      assertEquals(AppUpdates.Result.SignInRequired, AppUpdates.check(base, true, phoneCookies, true))
      assertEquals(listOf("POST", "/controller/api/updates/check", phoneCookies), received.get())
    } finally {
      server.stop(0)
    }
  }

  @Test
  fun doesNotFollowRedirectsWithTheControllerCookie() {
    val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
    val escaped = AtomicBoolean()
    server.createContext("/api/updates") { request ->
      request.use {
        it.responseHeaders.set("Location", "/outside-controller")
        it.sendResponseHeaders(302, -1)
      }
    }
    server.createContext("/outside-controller") { request ->
      request.use {
        escaped.set(true)
        it.sendResponseHeaders(401, -1)
      }
    }
    server.start()
    try {
      val base = URI("http://127.0.0.1:${server.address.port}/")
      assertEquals(AppUpdates.Result.Unavailable, AppUpdates.check(base, false, "entropy_phone=test", true))
      assertFalse(escaped.get())
    } finally {
      server.stop(0)
    }
  }
}
