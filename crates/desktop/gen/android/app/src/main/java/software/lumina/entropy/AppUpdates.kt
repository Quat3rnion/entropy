package software.lumina.entropy

import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URI

internal object AppUpdates {
  sealed interface Result {
    data object Unavailable : Result
    data object SignInRequired : Result
    data class Checked(val release: AppUpdateRelease?) : Result
  }

  fun endpoint(base: URI, manual: Boolean): URI {
    val suffix = if (manual) "/check" else ""
    return URI("${base.scheme}://${base.rawAuthority}${base.rawPath.trimEnd('/')}/api/updates$suffix")
  }

  fun credentials(cookieHeader: String?, phoneToken: String?): String? {
    val cookies = cookieHeader?.split(';')?.map(String::trim).orEmpty()
    val phone = phoneToken?.let { token ->
      cookies.firstOrNull { it == "entropy_phone=$token" } ?: return null
    }
    val session = cookies.firstOrNull { it.startsWith("entropy_session=") }
    return listOfNotNull(phone, session).joinToString("; ").ifEmpty { null }
  }

  fun check(base: URI, manual: Boolean, cookie: String?, onPhone: Boolean): Result {
    return try {
      val url = endpoint(base, manual).toURL()
      val request = (if (onPhone) url.openConnection(Proxy.NO_PROXY) else url.openConnection()) as HttpURLConnection
      try {
        request.requestMethod = if (manual) "POST" else "GET"
        request.instanceFollowRedirects = false
        request.connectTimeout = 5000
        request.readTimeout = 10000
        request.useCaches = false
        request.setRequestProperty("Accept", "application/json")
        if (cookie != null) request.setRequestProperty("Cookie", cookie)
        when (request.responseCode) {
          200 -> request.inputStream.use {
            val limit = 16 * 1024
            val bytes = it.readNBytesCompat(limit + 1)
            if (bytes.size > limit) Result.Unavailable else decode(JSONObject(bytes.toString(Charsets.UTF_8)))
          }
          401, 403 -> Result.SignInRequired
          else -> Result.Unavailable
        }
      } finally {
        request.disconnect()
      }
    } catch (_: Exception) {
      Result.Unavailable
    }
  }

  private fun decode(body: JSONObject): Result {
    if (body.getString("status") != "ok") return Result.Unavailable
    val release = body.get("release")
    if (release == JSONObject.NULL) return Result.Checked(null)
    if (release !is JSONObject) return Result.Unavailable
    val checked = AppUpdateRelease.parse(
      release.get("version") as? String ?: return Result.Unavailable,
      release.get("tag") as? String ?: return Result.Unavailable,
      release.get("prerelease") as? Boolean ?: return Result.Unavailable,
      release.get("url") as? String ?: return Result.Unavailable,
    ) ?: return Result.Unavailable
    return Result.Checked(checked)
  }
}

// All state except eligibility belongs to the UI thread.
internal class AppUpdateState {
  data class Target(val base: URI, val cookie: String?, val manualCookie: String?, val onPhone: Boolean)
  class Session(val target: Target) {
    var started = false
    var result: AppUpdates.Result? = null
  }

  private var current: Session? = null
  private var inFlight: Session? = null
  private var checked = false
  // A queued request must not send a cookie after the panel is hidden or replaced.
  @Volatile private var eligible: Session? = null
  val busy get() = inFlight != null

  fun select(target: Target?): Session? {
    val session = target?.let {
      current?.takeIf { it.target == target } ?: Session(target).also { current = it }
    }
    eligible = session
    return session
  }

  fun isEligible(session: Session): Boolean = eligible === session

  fun begin(session: Session, manual: Boolean): Boolean {
    if (!isEligible(session) || busy || session.result == AppUpdates.Result.SignInRequired) return false
    if (!manual && (checked || session.started)) return false
    session.started = true
    inFlight = session
    return true
  }

  fun finish(session: Session, result: AppUpdates.Result?) {
    if (inFlight !== session) return
    inFlight = null
    if (result == null) {
      session.started = false
      return
    }
    if (current === session) session.result = result
    if (result != AppUpdates.Result.SignInRequired) checked = true
  }

  fun reset() {
    select(null)
    current = null
    inFlight = null
    checked = false
  }
}
