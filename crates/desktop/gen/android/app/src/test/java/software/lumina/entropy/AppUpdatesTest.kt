package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress
import java.net.ServerSocket
import java.net.URI
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/**
 * Minimal stand-in for the JDK HttpServer on raw sockets: answers every
 * request through the handler and records what arrived. The JDK server does
 * not compile under the current test toolchain.
 */
private class RecordingHttpServer(
  private val handler: (method: String, path: String, cookie: String?) -> String,
) : Thread() {
  val server = ServerSocket(0, 50, InetAddress.getByName("127.0.0.1"))
  val port: Int get() = server.localPort

  override fun run() {
    while (!isInterrupted) {
      val socket = try { server.accept() } catch (_: Exception) { return }
      socket.use { s ->
        val reader = s.getInputStream().bufferedReader()
        val requestLine = reader.readLine() ?: return
        val headers = generateSequence { reader.readLine() }.takeWhile { it.isNotEmpty() }.toList()
        val parts = requestLine.split(" ")
        val cookie = headers.firstOrNull { it.startsWith("Cookie:", ignoreCase = true) }
          ?.substringAfter(':')?.trim()
        val reply = handler(parts.getOrNull(0) ?: "", (parts.getOrNull(1) ?: "").substringBefore('?'), cookie)
        s.getOutputStream().write(reply.toByteArray())
        s.getOutputStream().flush()
      }
    }
  }

  fun shutdown() {
    interrupt()
    runCatching { server.close() }
  }
}

private const val ANSWER_401 = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"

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
    val received = AtomicReference<List<String?>>()
    val server = RecordingHttpServer { method, path, cookie ->
      received.set(listOf(method, path, cookie))
      ANSWER_401
    }
    server.start()
    try {
      val base = URI("http://127.0.0.1:${server.port}/controller/")
      assertEquals(AppUpdates.Result.SignInRequired, AppUpdates.check(base, false, "entropy_session=test", false))
      assertEquals(listOf("GET", "/controller/api/updates", "entropy_session=test"), received.get())
      val phoneCookies = "entropy_phone=test; entropy_session=viewer"
      assertEquals(AppUpdates.Result.SignInRequired, AppUpdates.check(base, true, phoneCookies, true))
      assertEquals(listOf("POST", "/controller/api/updates/check", phoneCookies), received.get())
    } finally {
      server.shutdown()
    }
  }

  @Test
  fun doesNotFollowRedirectsWithTheControllerCookie() {
    val escaped = AtomicBoolean()
    val server = RecordingHttpServer { _, path, _ ->
      if (path.startsWith("/outside-controller")) {
        escaped.set(true)
        ANSWER_401
      } else {
        "HTTP/1.1 302 Found\r\nLocation: /outside-controller\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
      }
    }
    server.start()
    try {
      val base = URI("http://127.0.0.1:${server.port}/")
      assertEquals(AppUpdates.Result.Unavailable, AppUpdates.check(base, false, "entropy_phone=test", true))
      assertFalse(escaped.get())
    } finally {
      server.shutdown()
    }
  }
}