package software.lumina.entropy

import android.app.AlertDialog
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build
import android.webkit.CookieManager
import android.widget.Toast
import androidx.core.app.NotificationCompat
import org.json.JSONArray
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URI
import java.util.UUID
import java.util.concurrent.Executors

/** Only the pinned relay gets provider addresses. Only the selected controller gets its cookie. */
internal class AndroidPush private constructor(private val app: Context) {
  companion object {
    private var instance: AndroidPush? = null
    @Synchronized fun get(context: Context): AndroidPush =
      instance ?: AndroidPush(context.applicationContext).also { instance = it }
  }
  private val prefs = app.getSharedPreferences("push-install", Context.MODE_PRIVATE)
  private val selected = app.getSharedPreferences("controller", Context.MODE_PRIVATE)
  private val queue = Executors.newSingleThreadExecutor()
  private val install = prefs.getString("install", null) ?: UUID.randomUUID().toString().also {
    check(prefs.edit().putString("install", it).commit())
  }
  private val pin = BuildConfig.PUSH_RELAY_ORIGIN
  private val now get() = System.currentTimeMillis() / 1000
  private fun cookie(base: String) = InstallInbox.cookie(CookieManager.getInstance().getCookie("$base/api/push/registrations"))
  private fun selectedBase() = selected.getString("url", null)?.trimEnd('/')?.takeIf {
    selected.getString("mode", "") != "phone" && it.startsWith("https://")
  }
  private fun scope(): InstallPush.Scope? {
    val base = selectedBase() ?: return null
    if (base != prefs.getString("base", null) || !InstallInbox.pinned(pin, prefs.getString("pin", ""))) return null
    val session = cookie(base) ?: return null
    return InstallPush.Scope(base, prefs.getString("controller", null) ?: return null, install, InstallInbox.fingerprint(session))
  }
  private val machine = InstallPush(::scope) { now }
  @Volatile private var enrollment: InstallPush.Enrollment? = null
  private var epoch = Any()
  init {
    val s = scope()
    if (s != null && s.session == prefs.getString("session", null) && prefs.getBoolean("active", false) &&
        !prefs.getBoolean("muting",false)) {
      enrollment = machine.restore(s, prefs.getString("reg", ""), prefs.getString("binding", ""), prefs.getLong("expires", 0))
    }
    // Pending secrets are process-local. A restart cannot complete a half-finished enrollment.
    if (enrollment == null && prefs.contains("base")) disable()
  }

  private class Status(val code: Int) : Exception()
  private fun http(url: String, method: String, body: JSONObject? = null, session: String? = null): String {
    val u = URI(url)
    require(u.scheme == "https" && u.host != null && u.rawUserInfo == null && u.fragment == null && u.query == null)
    val c = u.toURL().openConnection() as HttpURLConnection
    try {
      c.instanceFollowRedirects = false
      c.connectTimeout = 4500; c.readTimeout = 4500
      c.useCaches = false; c.requestMethod = method
      if (session != null) c.setRequestProperty("Cookie", session)
      if (body != null) {
        c.doOutput = true; c.setRequestProperty("Content-Type", "application/json")
        c.outputStream.use { it.write(body.toString().toByteArray(Charsets.UTF_8)) }
      }
      if (c.responseCode !in 200..299) throw Status(c.responseCode)
      val bytes = c.inputStream.use { it.readNBytesCompat(1_048_577) }
      require(bytes.size <= 1_048_576)
      return String(bytes, Charsets.UTF_8)
    } finally { c.disconnect() }
  }
  private fun auth(s: InstallPush.Scope, path: String, verb: String, body: JSONObject? = null): String {
    require(s.matches(scope()))
    val credential = cookie(s.origin)
    require(credential != null && InstallInbox.fingerprint(credential) == s.session)
    return http(s.origin + path, verb, body, credential)
  }
  private fun relay(path: String, body: JSONObject): JSONObject {
    require(InstallInbox.pinned(pin, pin))
    return JSONObject(http(pin + path, "POST", body))
  }
  private fun path(e: InstallPush.Enrollment) = "/api/push/registrations/${e.registration}"
  private fun toast(a: MainActivity, text: String) = a.runOnUiThread {
    if (!a.isDestroyed) Toast.makeText(a, text, Toast.LENGTH_LONG).show()
  }
  fun menu(a: MainActivity, base: String?) {
    // 4.06: while the system blocks this app, nothing Entropy posts can show; say so and offer the settings screen.
    val notifications = app.getSystemService(NotificationManager::class.java)
    if (notifications != null && !notifications.areNotificationsEnabled()) {
      val dialog = AlertDialog.Builder(a).setTitle(R.string.notify_title)
        .setMessage(R.string.notify_blocked)
        .setPositiveButton(R.string.notify_open_settings) { _, _ -> a.openNotificationSettings() }
        .setNegativeButton(android.R.string.cancel, null)
      // Blocking display in Android does not revoke the controller registration.
      if (prefs.contains("base")) dialog.setNeutralButton("Disable") { _, _ -> disable() }
      dialog.show()
      return
    }
    if (prefs.contains("base")) {
      AlertDialog.Builder(a).setTitle("Push notifications")
        .setMessage(if (prefs.getBoolean("active", false)) "Push is enabled." else "Registration is pending.")
        .setPositiveButton("Disable") { _,_ -> disable() }
        .setNeutralButton("Project mutes") { _,_ -> projects(a) }.setNegativeButton("Close",null).show()
      return
    }
    if (!InstallInbox.pinned(pin, pin) || base == null || base.trimEnd('/') != selectedBase() ||
        cookie(base.trimEnd('/')) == null) {
      toast(a,"Push requires a configured relay and a signed-in HTTPS controller."); return
    }
    val providers = mutableListOf<Pair<String,String>>()
    if (FirebaseTransport.available) providers.add("Firebase" to "")
    providers.addAll(AndroidDistributor.choices(app))
    if (providers.isEmpty()) { toast(a,"No push provider is available in this installation."); return }
    AlertDialog.Builder(a).setTitle("Enable push with").setItems(providers.map { it.first }.toTypedArray()) { _,i ->
      val provider = providers[i].second
      begin(a,base.trimEnd('/'),if (provider.isEmpty()) "fcm" else "unifiedpush", provider)
    }.setNegativeButton("Cancel",null).show()
  }
  @Synchronized private fun begin(a: MainActivity, base: String, provider: String, distributor: String) {
    if (base != selectedBase() || prefs.contains("base")) return
    val session = cookie(base) ?: return
    val gen = Any().also { epoch = it }
    prefs.edit().putString("base",base).putString("provider",provider).putString("pin",pin)
      .putString("session",InstallInbox.fingerprint(session)).apply()
    queue.execute {
      try {
        check(base == selectedBase() && cookie(base) == session && current(gen))
        val meta = JSONObject(http("$base/api/push/registrations","POST",JSONObject(), session))
        require(!meta.getBoolean("active") && InstallInbox.pinned(pin,meta.getString("relay_origin")))
        synchronized(this) {
          check(current(gen) && base == selectedBase() && cookie(base) == session)
          prefs.edit().putString("controller",meta.getString("controller_id")).apply()
          val expiresAt = meta.getLong("expires_at")
          val e = machine.start(scope()!!, meta.getString("registration_id"), expiresAt) ?: error("expired")
          enrollment = e
          // Persist the pending deadline too: an unanswered challenge must still expire
          // so observedSession clears the state and foreground polling resumes.
          prefs.edit().putString("reg",e.registration).putLong("expires",expiresAt).apply()
          if (provider == "fcm") FirebaseTransport.token { token -> address(gen,provider,token) }
          else AndroidDistributor.register(app, prefs, distributor)
        }
      } catch (_: Exception) { failed(gen); toast(a,"Push enrollment failed. Check the controller and relay configuration.") }
    }
  }
  @Synchronized private fun current(gen: Any) = epoch === gen
  @Synchronized private fun failed(gen: Any) { if (current(gen)) disable() }
  @Synchronized fun distributorAddress(token: String, url: String) {
    if (prefs.getString("connection",null) == token && token.isNotEmpty()) address(epoch,"unifiedpush",url)
  }
  fun distributorMessage(token: String, data: Map<String,String>) {
    if (token == prefs.getString("connection",null)) message("unifiedpush",data)
  }
  @Synchronized fun distributorGone(token: String) {
    if (token == prefs.getString("connection",null)) disable()
  }
  private fun address(gen: Any, provider: String, value: String?) {
    queue.execute {
      try {
        val e = enrollment ?: return@execute
        if (!current(gen) || prefs.getString("provider",null) != provider || !e.scope.matches(scope())) return@execute
        require(!value.isNullOrBlank())
        if (provider == "unifiedpush") {
          val u = URI(value)
          require(value.length <= 1000 && u.scheme == "https" && u.host != null && u.rawUserInfo == null && u.fragment == null)
        }
        val digest = InstallInbox.fingerprint(value)
        val previous = prefs.getString("addressHash",null)
        if (previous != null) { if (previous != digest) failed(gen); return@execute }
        val pending = relay("/v1/enroll",JSONObject().put("controller_id",e.scope.controller)
          .put("registration_id",e.registration).put("token",value).put("transport",provider)
          .put("client_nonce",e.nonce).put("initiation_secret",e.initiationSecret))
        synchronized(this) {
          if (current(gen) && machine.pending(e,pending.getString("pending_id")))
            prefs.edit().putString("addressHash",digest).apply()
        }
      } catch (_: Exception) { failed(gen) }
    }
  }
  @Synchronized fun rotated(provider: String, value: String) {
    val hash = prefs.getString("addressHash",null) ?: return
    if (provider == prefs.getString("provider",null) && InstallInbox.fingerprint(value) != hash) disable()
  }
  fun message(provider: String, data: Map<String,String>) {
    // Synchronous for the provider's worker callback. Enrollment and challenge are ordered:
    // the relay may deliver the challenge before returning its pending id.
    queue.submit {
      if (provider != prefs.getString("provider",null)) return@submit
      val gen = synchronized(this) { epoch }
      try {
        val e = machine.challenge(data)
        if (e != null) {
          val result = relay("/v1/enroll/complete",JSONObject().put("pending_id",data["pending_id"])
            .put("challenge",data["challenge"]).put("initiation_secret",e.initiationSecret))
          val binding = result.getString("binding_id")
          require(binding == data["pending_id"])
          val revoke = result.getString("revoke_capability")
          synchronized(this) {
            if (!current(gen) || !e.scope.matches(scope())) {
              queue.execute { runCatching { remoteRevoke(binding,revoke) } }; return@submit
            }
            check(prefs.edit().putString("binding",binding).putString("revoke",revoke).commit())
          }
          val meta = JSONObject(auth(e.scope,path(e)+"/binding","PUT",JSONObject()
            .put("send_capability",result.getString("send_capability")).put("expires_at",result.getLong("expires_at"))))
          val expiry = minOf(meta.getLong("expires_at"),result.getLong("expires_at"))
          synchronized(this) {
            require(meta.getBoolean("active") && meta.getString("registration_id") == e.registration &&
              meta.getString("controller_id") == e.scope.controller && current(gen) && machine.activate(e,binding,expiry))
            prefs.edit().putBoolean("active",true).putLong("expires",expiry).apply()
          }
          return@submit
        }
        val f = machine.wake(data) ?: return@submit
        val rows = JSONArray(auth(f.scope(),f.path(),"GET"))
        for (i in 0 until rows.length()) {
          val row = rows.getJSONObject(i)
          val id = row.getString("id")
          machine.deliver(f,id,row.getBoolean("read")) { display(id,row.getString("title"),row.getString("body")) }
        }
      } catch (status: Status) { if (status.code in listOf(401,403,404,410)) failed(gen) }
        catch (_: Exception) { if (data["kind"] == "challenge") failed(gen) }
    }.get()
  }
  private fun remoteRevoke(binding: String, capability: String) {
    relay("/v1/revoke",JSONObject().put("binding_id",binding).put("capability",capability))
  }
  @Synchronized fun observedSession() {
    if (!prefs.contains("base")) return
    val base = selectedBase()
    if (InstallInbox.stale(prefs.getString("base",null), base, prefs.getString("session",null),
        base?.let { cookie(it) }?.let(InstallInbox::fingerprint), prefs.getLong("expires",Long.MAX_VALUE), now)) disable()
  }
  @Synchronized fun disable() {
    val base = prefs.getString("base",null) ?: return
    val session = cookie(base)?.takeIf { InstallInbox.fingerprint(it) == prefs.getString("session",null) }
    val reg = prefs.getString("reg",null)
    val binding = prefs.getString("binding",null)
    val revoke = prefs.getString("revoke",null)
    val matchedPin = InstallInbox.pinned(pin,prefs.getString("pin",""))
    val displayed = prefs.getStringSet("shown",emptySet()).orEmpty().toSet()
    machine.disable(); enrollment = null; epoch = Any()
    AndroidDistributor.unregister(app,prefs)
    prefs.edit().clear().putString("install",install).commit()
    val nm = app.getSystemService(NotificationManager::class.java)
    for (id in displayed) nm?.cancel(id,1)
    queue.execute {
      if (reg != null && session != null) runCatching { http("$base/api/push/registrations/$reg","DELETE",session=session) }
      if (matchedPin && binding != null && revoke != null) runCatching { remoteRevoke(binding,revoke) }
    }
  }
  fun configured() = prefs.contains("base")
  private fun display(id: String, title: String, body: String) {
    val seen = prefs.getStringSet("shown",emptySet()).orEmpty()
    if (id in seen) return
    val nm = app.getSystemService(NotificationManager::class.java) ?: return
    if (!nm.areNotificationsEnabled()) return
    if (Build.VERSION.SDK_INT >= 26) nm.createNotificationChannel(NotificationChannel("entropy","Entropy",NotificationManager.IMPORTANCE_DEFAULT))
    // Tapping an alert always opens the local main activity; push payloads never steer navigation.
    val launch = PendingIntent.getActivity(app, 0, Intent(app, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
    nm.notify(id,1, NotificationCompat.Builder(app,"entropy").setSmallIcon(R.drawable.ic_notification)
      .setContentTitle(title).setContentText(body).setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setContentIntent(launch).setAutoCancel(true).build())
    prefs.edit().putStringSet("shown",seen + id).apply()
  }
  private fun projects(a: MainActivity) {
    val e = enrollment ?: return toast(a,"An active registration is required.")
    queue.execute {
      try {
        val meta = JSONObject(auth(e.scope,path(e),"GET"))
        val muted = meta.getJSONArray("muted_projects").let { arr -> (0 until arr.length()).map(arr::getString).toMutableSet() }
        val projects = JSONArray(auth(e.scope,"/api/projects","GET"))
        val rows = (0 until projects.length()).map(projects::getJSONObject)
        a.runOnUiThread {
          if (a.isDestroyed || enrollment !== e || !e.scope.matches(scope())) return@runOnUiThread
          AlertDialog.Builder(a).setTitle("Mute projects")
            .setMultiChoiceItems(rows.map { it.getString("name") }.toTypedArray(), rows.map { it.getString("id") in muted }.toBooleanArray()) { _,i,on ->
              if (on) muted.add(rows[i].getString("id")) else muted.remove(rows[i].getString("id"))
            }.setPositiveButton("Save") { _,_ ->
              val change = machine.muting(e) ?: return@setPositiveButton
              if (!prefs.edit().putBoolean("muting",true).commit()) { disable(); return@setPositiveButton }
              queue.execute {
                try {
                  auth(e.scope,path(e)+"/mutes","PUT",JSONObject().put("muted_projects",JSONArray(muted)))
                  machine.muted(e,change)
                  if (enrollment === e) prefs.edit().remove("muting").apply()
                } catch (_: Exception) { if (enrollment === e) disable(); toast(a,"Could not save mutes. Push was disabled.") }
              }
            }.setNegativeButton("Cancel",null).show()
        }
      } catch (_: Exception) { toast(a,"Could not load project mutes.") }
    }
  }
}
