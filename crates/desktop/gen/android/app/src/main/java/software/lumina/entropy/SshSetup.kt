package software.lumina.entropy

import android.app.Activity
import android.app.AlertDialog
import android.text.InputType
import android.view.View
import android.webkit.CookieManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.widget.doAfterTextChanged
import org.json.JSONArray
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URI
import java.net.URLEncoder
import java.util.concurrent.Executor

internal class CheckoutSnapshot(val local: String?, val remote: Map<String, String>?) {
  fun expected() = mapOf("expected_directory" to local, "expected_ssh_location" to remote)
}

internal class SshTarget(val project: String, val id: String) {
  init { require(id.matches(Regex("sshprof-[A-Za-z0-9-]+"))) }

  fun checkedPin(owner: String, profile: String, value: String): String? =
    value.takeIf { owner == project && profile == id && it.matches(Regex("SHA256:[A-Za-z0-9+/]{43}")) }

  fun installed(owner: String, profile: String, received: String, expected: String) =
    checkedPin(owner, profile, received) == expected
}

internal fun sshCredentials(header: String?, phone: String?): String? {
  val parts = header?.split(';')?.map(String::trim) ?: return null
  val session = parts.singleOrNull { it.startsWith("entropy_session=") } ?: return null
  if (session.substringAfter('=').isBlank() || session.any { it.isWhitespace() || it == ',' }) return null
  if (phone == null) return session
  if (parts.singleOrNull { it.startsWith("entropy_phone=") } != "entropy_phone=$phone") return null
  return "entropy_phone=$phone; $session"
}

/** Native views only. Neither the controller WebView nor its scripts receive a bridge. */
internal class SshSetup(
  private val host: Activity,
  base: URI,
  private val phone: String?,
  private val worker: Executor,
) {
  private val api = "${base.scheme}://${base.rawAuthority}${base.rawPath.trimEnd('/')}/api/"
  private val scroll = scrollableColumn(host)
  private val body = scroll.getChildAt(0) as LinearLayout
  private val dialog = AlertDialog.Builder(host).setTitle("SSH connections")
    .setView(scroll).setNegativeButton("Close", null).create()
  private val session = credentials("ssh/keys")
  @Volatile private var live = true
  private var project = ""
  private var projectName = ""
  private var location: JSONObject? = null
  private var localDirectory: String? = null
  private val permission = "Sign in to the controller as an Admin or Owner."

  private fun credentials(path: String) =
    sshCredentials(CookieManager.getInstance().getCookie(api + path), phone)

  fun show(onDismiss: () -> Unit): AlertDialog {
    val pad = SetupUi.dp(host, 16)
    body.setPadding(pad, pad, pad, pad)
    dialog.setOnDismissListener { live = false; onDismiss() }
    dialog.show()
    if (session == null) page(permission) else request("auth/state") { data ->
      when (JSONObject(data).optJSONObject("principal")?.optString("role")) {
        "admin", "owner" -> projects()
        else -> page(permission)
      }
    }
    return dialog
  }

  private fun page(title: String) {
    body.removeAllViews()
    scroll.scrollTo(0, 0)
    text(title).apply {
      accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
      androidx.core.view.ViewCompat.setAccessibilityHeading(this, true)
    }
  }

  private fun text(value: String) = TextView(host).apply {
    text = value
    textSize = 16f
    setTextColor(SetupUi.color(host, R.color.entropy_text))
    body.addView(this)
  }

  private fun action(title: String, click: () -> Unit) = Button(host).apply {
    text = title
    isAllCaps = false
    setOnClickListener { click() }
    body.addView(this)
  }

  private fun field(title: String, initial: String = ""): EditText {
    val label = text(title)
    return EditText(host).apply {
      id = View.generateViewId()
      label.labelFor = id
      setSingleLine()
      setText(initial)
      isSaveEnabled = false
      setTextColor(SetupUi.color(host, R.color.entropy_text))
      body.addView(this)
    }
  }

  private fun <T> choose(title: String, items: List<T>, name: (T) -> String, select: (T) -> Unit) {
    if (items.isEmpty()) { text("No $title available."); return }
    val search = field("Find $title")
    val buttons = items.map { item -> action(name(item)) { select(item) } }
    val empty = text("No matches.").apply { visibility = View.GONE }
    search.doAfterTextChanged { query ->
      buttons.forEach { it.visibility = if (it.text.contains(query.toString(), true)) View.VISIBLE else View.GONE }
      empty.visibility = if (buttons.none { it.visibility == View.VISIBLE }) View.VISIBLE else View.GONE
    }
  }

  private fun request(path: String, post: JSONObject? = null, done: (String) -> Unit) {
    if (session == null || session != credentials(path)) { page(permission); return }
    page("Contacting the controller…")
    val generate = path == "ssh/keys/generate"
    val write = generate || post != null
    worker.execute {
      if (!live || session != credentials(path)) {
        host.runOnUiThread { if (dialog.isShowing) page(permission) }
        return@execute
      }
      var status = 0
      val response = runCatching {
        val url = URI(api + path).toURL()
        val conn = (if (phone != null) url.openConnection(Proxy.NO_PROXY) else url.openConnection()) as HttpURLConnection
        try {
          conn.instanceFollowRedirects = false
          conn.useCaches = false
          conn.connectTimeout = 5000
          conn.readTimeout = if (path == "ssh/provision") 120000 else 20000
          conn.setRequestProperty("Cookie", session)
          conn.setRequestProperty("Accept", "application/json")
          if (write) {
            conn.requestMethod = "POST"
            val bytes = post?.toString()?.toByteArray() ?: byteArrayOf()
            conn.setRequestProperty("Content-Type", "application/json")
            conn.setFixedLengthStreamingMode(bytes.size)
            conn.doOutput = true
            conn.outputStream.use { it.write(bytes) }
          }
          status = conn.responseCode
          check(status in 200..201)
          val bytes = conn.inputStream.use { it.readNBytesCompat(1_048_577) }
          check(bytes.size <= 1_048_576)
          bytes.toString(Charsets.UTF_8)
        } finally { conn.disconnect() }
      }
      host.runOnUiThread {
        if (!dialog.isShowing) return@runOnUiThread
        if (session != credentials(path) || status == 401 || status == 403) page(permission)
        else if (runCatching { done(response.getOrThrow()) }.isFailure) {
          page(if (status == 400) "The controller refused this request. Check the settings and host key."
            else "Could not verify the result. Check the controller before you try again.")
          action("View projects", ::projects)
        }
      }
    }
  }

  private fun rows(data: String) = JSONArray(data).let { array -> List(array.length()) { array.getJSONObject(it) } }

  private fun projects() = request("projects") { data ->
    page("Choose a project")
    choose("projects", rows(data), { "${it.getString("name")} · ${it.getString("id")}" }) {
      project = it.getString("id")
      projectName = it.getString("name")
      location = it.optJSONObject("ssh_location")
      localDirectory = it.opt("directory") as? String
      profiles()
    }
  }

  private fun describe(profile: JSONObject) =
    "${profile.getString("alias")} · ${profile.getString("user")}@${profile.getString("address")}:${profile.getInt("port")}"

  private fun profiles(): Unit = request("ssh/profiles?project=${URLEncoder.encode(project, "UTF-8")}") { data ->
    val profiles = rows(data).filter { it.getString("project_id") == project }
    val jumps = profiles.filter { it.optJSONObject("pin") != null }
    page(projectName)
    action("New connection") { keys(jumps) }
    action("Change project", ::projects)
    choose("connections", profiles, ::describe) { profile ->
      page(describe(profile))
      val pin = profile.optJSONObject("pin")
      if (pin != null) {
        val fingerprint = pin.getString("fingerprint")
        text("Pinned host key\n$fingerprint")
        text("Install or update the verified Entropy helper under this SSH account. This does not change the project checkout.")
        action("Approve helper installation") { install(profile, fingerprint) }
        action("Browse with installed helper") { browse(profile, "") }
      } else action("Scan host key") { scan(SshTarget(project, profile.getString("id"))) }
      action("Back", ::profiles)
    }
  }

  private fun selection(profile: JSONObject) =
    JSONObject().put("project", project).put("profile_id", profile.getString("id"))

  private fun install(profile: JSONObject, fingerprint: String) {
    val target = SshTarget(project, profile.getString("id"))
    request("ssh/provision", selection(profile).put("approved", true)) { data ->
      val receipt = JSONObject(data)
      check(target.installed(receipt.getString("project_id"), receipt.getString("profile_id"),
        receipt.getString("host_fingerprint"), fingerprint))
      page("Helper installed on ${describe(profile)}")
      action("Browse remote folders") { browse(profile, "") }
      action("Back", ::profiles)
    }
  }

  private fun browse(profile: JSONObject, path: String) {
    request("ssh/browse", selection(profile).put("directory", path)) { data ->
      val result = JSONObject(data)
      val directory = result.getString("directory")
      check(directory.startsWith("/") && (path.isEmpty() || path == directory))
      page("${describe(profile)}\n$directory")
      if (result.getBoolean("checkout")) {
        action("Review this checkout") { review(profile, directory) }
      } else text("This folder is not a checkout.")
      action("Back to connections", ::profiles)
      if (path.isNotEmpty()) action("Remote home") { browse(profile, "") }
      val folders = rows(result.getJSONArray("entries").toString()).filter { it.getString("kind") == "directory" }
      choose("folders", folders, { it.getString("name") }) {
        val name = it.getString("name")
        require(name !in listOf(".", "..", ".git") && '/' !in name)
        browse(profile, "${directory.trimEnd('/')}/$name")
      }
    }
  }

  private fun review(profile: JSONObject, directory: String) {
    page("Change the checkout for $projectName?")
    val prior = CheckoutSnapshot(localDirectory, location?.let {
      mapOf("profile_id" to it.getString("profile_id"), "directory" to it.getString("directory"))
    })
    val remote = prior.remote?.let { "${it["profile_id"]} · ${it["directory"]}" } ?: "None"
    text("Current local folder: ${prior.local ?: "None"}\nCurrent SSH checkout: $remote")
    text("To: ${describe(profile)}\n$directory")
    text("The board stays in place. No files are copied. The project must be idle.")
    action("Approve checkout change") {
      val input = selection(profile).put("directory", directory).put("approved", true)
      prior.expected().forEach { (key, value) -> input.put(key, JSONObject.wrap(value) ?: JSONObject.NULL) }
      request("ssh/location", input) { data ->
        val row = JSONObject(data)
        val next = row.getJSONObject("ssh_location")
        check(row.getString("id") == project && next.getString("profile_id") == profile.getString("id") &&
          next.getString("directory") == directory)
        location = next
        localDirectory = null
        page("Checkout changed for $projectName")
        action("View connections", ::profiles)
      }
    }
    action("Cancel", ::profiles)
  }

  private fun keys(jumps: List<JSONObject>): Unit = request("ssh/keys") { data ->
    val keys = JSONArray(data)
    request("ssh/agent-keys") { agents ->
      page("Choose a controller identity")
      action("Generate key on controller") {
        request("ssh/keys/generate") { result ->
          val key = JSONObject(result)
          page("Install this public key on the SSH host.")
          text(key.getString("public_key")).setTextIsSelectable(true)
          action("Use generated key") { jump(jumps, key.getString("key_ref"), null) }
          action("Back", ::profiles)
        }
      }
      choose("installed keys", List(keys.length()) { keys.getString(it) }, { it }) { jump(jumps, it, null) }
      choose("agent identities", rows(agents), { it.getString("key_ref") }) { jump(jumps, null, it) }
      action("Back", ::profiles)
    }
  }

  private fun jump(jumps: List<JSONObject>, key: String?, agent: JSONObject?) {
    page("Route to the SSH host")
    action("Connect directly") { enroll(key, agent, null) }
    choose("pinned jumps", jumps, ::describe) { enroll(key, agent, it) }
    action("Back", ::profiles)
  }

  private fun enroll(key: String?, agent: JSONObject?, jump: JSONObject?) {
    page("$projectName · ${key ?: agent?.getString("key_ref")}\n${jump?.let(::describe) ?: "Direct connection"}")
    val alias = field("Alias (1–32 lowercase letters, digits or interior hyphens)")
    val address = field("Host name or IP address")
    val user = field("SSH user")
    val port = field("Port", "22").apply { inputType = InputType.TYPE_CLASS_NUMBER }
    val error = text("").apply { accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE }
    action("Save connection") {
      val name = alias.text.toString().trim()
      val number = port.text.toString().toIntOrNull() ?: 0
      if (!name.matches(Regex("[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?")) || number !in 1..65535 ||
          address.text.isBlank() || user.text.isBlank()) {
        error.text = "Check the alias, host, user and port (1–65535)."
        return@action
      }
      val input = JSONObject().put("project_id", project).put("name", name).put("alias", name)
        .put("address", address.text.toString().trim()).put("user", user.text.toString().trim()).put("port", number)
        .put("key_refs", JSONArray(listOfNotNull(key))).put("agent_keys", JSONArray(listOfNotNull(agent)))
        .put("jump", jump?.getString("id"))
      request("ssh/profiles", input) { profiles() }
    }
    action("Cancel", ::profiles)
  }

  private fun scan(target: SshTarget) {
    val path = "ssh/profiles/${target.id}"
    val input = JSONObject().put("project", target.project)
    request("$path/scan", input) { data ->
      val profile = JSONObject(data)
      val fingerprint = requireNotNull(target.checkedPin(profile.getString("project_id"), profile.getString("id"),
        profile.getJSONObject("candidate").getString("fingerprint")))
      page("$projectName · ${describe(profile)}")
      text("Compare this fingerprint with the host administrator over a separate channel.")
      text(fingerprint).setTextIsSelectable(true)
      action("Fingerprints match — pin host key") {
        request("$path/confirm", input.put("fingerprint", fingerprint)) { result ->
          val pinned = JSONObject(result)
          check(target.checkedPin(pinned.getString("project_id"), pinned.getString("id"),
            pinned.getJSONObject("pin").getString("fingerprint")) == fingerprint)
          page("Host key pinned. Checkout approval is separate.")
          action("View connections", ::profiles)
        }
      }
      action("Cancel", ::profiles)
    }
  }
}
