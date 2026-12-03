package software.lumina.entropy

import android.Manifest
import android.annotation.SuppressLint
import android.app.AlertDialog
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.view.View
import android.webkit.CookieManager
import android.webkit.ServiceWorkerController
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONArray
import java.io.ByteArrayInputStream
import java.net.HttpURLConnection
import java.net.URI
import java.util.concurrent.Executors

class MainActivity : TauriActivity() {
  override val handleBackNavigation = false
  private val preferences by lazy { getSharedPreferences("controller", MODE_PRIVATE) }
  private val handler = Handler(Looper.getMainLooper())
  private val worker = Executors.newSingleThreadExecutor()
  private lateinit var body: LinearLayout
  private var panel: WebView? = null
  private var controller: URI? = null
  private var phoneToken: String? = null
  private var openingPhone = false
  private var visible = false
  private var active = false
  private var initialized = false
  private var lastCookie: String? = null
  private val seen = LinkedHashSet<String>()
  private val poll = Runnable { pollNotifications() }
  private var pendingPatch: ByteArray? = null
  private val savePatch = registerForActivityResult(ActivityResultContracts.CreateDocument("text/x-diff")) { uri ->
    val patch = pendingPatch
    pendingPatch = null
    if (uri != null && patch != null) {
      worker.execute {
        val saved = runCatching {
          contentResolver.openOutputStream(uri)?.use { it.write(patch) } ?: error("Cannot open document.")
        }.isSuccess
        handler.post {
          Toast.makeText(this, if (saved) "Patch saved." else "Cannot save the patch.", Toast.LENGTH_SHORT).show()
        }
      }
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    // Wry attaches its own WebView after this callback. Replace the visible
    // view afterward. Only the hidden, bundled shell has a Tauri bridge.
    webView.post {
      if (isDestroyed) return@post
      WebView.setWebContentsDebuggingEnabled(false)
      ServiceWorkerController.getInstance().serviceWorkerWebSettings.apply {
        blockNetworkLoads = true
        allowFileAccess = false
        allowContentAccess = false
      }
      body = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
      ViewCompat.setOnApplyWindowInsetsListener(body) { view, insets ->
        val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars())
        view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
        insets
      }
      body.addView(Button(this).apply {
        text = "Controller settings"
        setOnClickListener { chooseController() }
      })
      setContentView(body)
      restoreMode()
    }
  }

  private fun chooseController() {
    AlertDialog.Builder(this)
      .setTitle("Choose a controller")
      .setItems(arrayOf("Run on this phone", "Connect to a controller")) { _, which ->
        if (which == 0) {
          if (isPhone() && panel != null) return@setItems
          preferences.edit().putString("mode", "phone").apply()
          switchPanel { openPhone() }
          askNotifications()
        } else {
          chooseRemote()
        }
      }
      .setNegativeButton("Cancel", null)
      .show()
  }

  private fun isPhone() = preferences.getString("mode", "") == "phone"

  private fun restoreMode() {
    if (isPhone()) {
      openPhone()
    } else if (panel == null) {
      val saved = parseController(preferences.getString("url", "").orEmpty())
      if (saved == null) chooseController() else openPanel(saved)
    }
  }

  private fun openPhone() {
    if (!visible || openingPhone) return
    openingPhone = true
    PhoneController.open(this) { local ->
      openingPhone = false
      if (isDestroyed || !visible || !isPhone()) return@open
      if (local == null) {
        closePanel()
        Toast.makeText(this, "Cannot start the controller on this phone.", Toast.LENGTH_LONG).show()
      } else {
        if (phoneToken == local.token && panel != null) {
          panel?.settings?.blockNetworkLoads = false
          panel?.onResume()
          schedulePoll()
          return@open
        }
        closePanel()
        phoneToken = local.token
        CookieManager.getInstance().setCookie(local.origin.toString(),
          "entropy_phone=${local.token}; Path=/; HttpOnly; SameSite=Strict") {
          if (!isDestroyed && visible && isPhone()) openPanel(local.origin)
        }
      }
    }
  }

  private fun switchPanel(next: () -> Unit) {
    val previous = controller
    closePanel()
    controller = null
    phoneToken = null
    if (previous == null) {
      next()
    } else {
      // Cookies are shared by hostname, even across ports.
      CookieManager.getInstance().removeAllCookies {
        if (!isDestroyed) {
          CookieManager.getInstance().flush()
          WebStorage.getInstance().deleteAllData()
          next()
        }
      }
    }
  }

  private fun chooseRemote() {
    val entry = EditText(this).apply {
      hint = "https://entropy.example"
      inputType = android.text.InputType.TYPE_CLASS_TEXT or android.text.InputType.TYPE_TEXT_VARIATION_URI
      setSingleLine()
      setText(preferences.getString("url", "").orEmpty())
    }
    val dialog = AlertDialog.Builder(this)
      .setTitle("Connect to an Entropy controller")
      .setView(entry)
      .setNegativeButton("Cancel", null)
      .setPositiveButton("Connect", null)
      .show()
    dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
      val next = parseController(entry.text.toString())
      if (next == null) {
        entry.error = if (BuildConfig.DEBUG) "Use HTTPS or a debug loopback URL, without credentials, a query, or a fragment."
          else "Use an HTTPS URL without credentials, a query, or a fragment."
        return@setOnClickListener
      }
      dialog.dismiss()
      val previous = controller
      if (next == previous && !isPhone()) {
        panel?.reload()
      } else {
        if (isPhone()) PhoneController.hide(this)
        preferences.edit().putString("mode", "remote").putString("url", next.toString()).apply()
        switchPanel {
          if (!isPhone()) openPanel(next)
        }
        askNotifications()
      }
    }
  }

  private fun askNotifications() {
    val permission = Manifest.permission.POST_NOTIFICATIONS
    if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED &&
      !preferences.getBoolean("asked-notifications", false)) {
      preferences.edit().putBoolean("asked-notifications", true).apply()
      requestPermissions(arrayOf(permission), 1)
    }
  }

  @SuppressLint("SetJavaScriptEnabled")
  private fun openPanel(origin: URI) {
    controller = origin
    val cookies = CookieManager.getInstance()
    val web = WebView(this)
    panel = web
    if (Build.VERSION.SDK_INT >= 26) {
      web.importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
    }
    cookies.setAcceptThirdPartyCookies(web, false)
    web.settings.apply {
      javaScriptEnabled = true
      domStorageEnabled = true
      allowFileAccess = false
      allowContentAccess = false
      javaScriptCanOpenWindowsAutomatically = false
      setSupportMultipleWindows(false)
      setGeolocationEnabled(false)
      mixedContentMode = android.webkit.WebSettings.MIXED_CONTENT_NEVER_ALLOW
    }
    web.webViewClient = object : WebViewClient() {
      override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
        val target = parseUri(request.url.toString())
        if (target != null && sameOrigin(origin, target)) return false
        if (target != null && request.isForMainFrame && request.hasGesture() && !request.isRedirect) {
          try {
            startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(target.toString())))
          } catch (_: android.content.ActivityNotFoundException) {
            Toast.makeText(this@MainActivity, "No browser can open this link.", Toast.LENGTH_SHORT).show()
          }
        }
        return true
      }
      override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
        val target = parseUri(request.url.toString())
        if (target != null && sameOrigin(origin, target)) return null
        return WebResourceResponse("text/plain", "UTF-8", 403, "Blocked", emptyMap(), ByteArrayInputStream(byteArrayOf()))
      }
      override fun onPageStarted(view: WebView, url: String, favicon: android.graphics.Bitmap?) {
        super.onPageStarted(view, url, favicon)
        val target = parseUri(url)
        if (target == null || !sameOrigin(origin, target)) {
          view.stopLoading()
          view.visibility = View.INVISIBLE
          Toast.makeText(this@MainActivity, "Blocked navigation outside the controller.", Toast.LENGTH_SHORT).show()
        }
      }
      override fun onPageCommitVisible(view: WebView, url: String) {
        view.visibility = if (parseUri(url)?.let { sameOrigin(origin, it) } == true) View.VISIBLE else View.INVISIBLE
      }
      override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
        if (request.isForMainFrame) {
          Toast.makeText(this@MainActivity, "Cannot open the controller. Check the URL and connection.", Toast.LENGTH_LONG).show()
        }
      }
    }
    if (isPhone()) web.setDownloadListener { url, _, _, _, _ -> downloadPatch(web, origin, url) }
    web.visibility = View.INVISIBLE
    body.addView(web, LinearLayout.LayoutParams(-1, 0, 1f))
    web.loadUrl(origin.toString())
    schedulePoll()
  }

  private fun downloadPatch(web: WebView, origin: URI, rawUrl: String) {
    val target = parseUri(rawUrl) ?: return
    if (!sameOrigin(origin, target) || !Regex("/api/cards/[A-Za-z0-9-]+/review/patch").matches(target.path)) return
    val cookie = CookieManager.getInstance().getCookie(target.toString()) ?: return
    worker.execute {
      val patch = runCatching {
        val request = target.toURL().openConnection(java.net.Proxy.NO_PROXY) as HttpURLConnection
        try {
          request.instanceFollowRedirects = false
          request.connectTimeout = 5000
          request.readTimeout = 5000
          request.setRequestProperty("Cookie", cookie)
          check(request.responseCode == 200 && request.contentType == "text/x-diff")
          val limit = 16 * 1024 * 1024
          request.inputStream.use { it.readNBytesCompat(limit + 1) }.also { check(it.size <= limit) }
        } finally {
          request.disconnect()
        }
      }.getOrNull()
      handler.post {
        if (panel !== web || isDestroyed) return@post
        if (patch == null) Toast.makeText(this, "Cannot download the patch.", Toast.LENGTH_SHORT).show()
        else {
          pendingPatch = patch
          savePatch.launch("entropy-card.patch")
        }
      }
    }
  }

  private fun closePanel() {
    handler.removeCallbacks(poll)
    panel?.let {
      body.removeView(it)
      it.stopLoading()
      it.destroy()
    }
    panel = null
    seen.clear()
    initialized = false
    lastCookie = null
  }

  override fun onPause() {
    active = false
    handler.removeCallbacks(poll)
    panel?.onPause()
    super.onPause()
  }

  override fun onResume() {
    super.onResume()
    active = true
    if (!isPhone()) panel?.onResume()
    schedulePoll()
  }

  override fun onStart() {
    super.onStart()
    visible = true
    if (::body.isInitialized && isPhone()) openPhone()
  }

  override fun onStop() {
    visible = false
    if (isPhone()) {
      // Do not send cookies to an old loopback port after the child exits.
      // Keep the document for a pending provider sign-in or active card.
      panel?.settings?.blockNetworkLoads = true
      PhoneController.hide(this)
    }
    super.onStop()
  }

  override fun onDestroy() {
    active = false
    closePanel()
    worker.shutdownNow()
    super.onDestroy()
  }

  private fun schedulePoll(delay: Long = 5000) {
    handler.removeCallbacks(poll)
    if (active && panel?.settings?.blockNetworkLoads == false) handler.postDelayed(poll, delay)
  }

  private fun pollNotifications() {
    val current = panel ?: return
    val base = controller ?: return
    val endpoint = URI("${base.scheme}://${base.rawAuthority}${base.rawPath.trimEnd('/')}/api/notifications")
    val cookie = CookieManager.getInstance().getCookie(endpoint.toString())
      ?.split(';')?.map(String::trim)?.filter {
        it.startsWith("entropy_session=") || (phoneToken != null && it.startsWith("entropy_phone="))
      }?.joinToString("; ")
    worker.execute {
      val notices = try {
        val connection = endpoint.toURL().openConnection() as HttpURLConnection
        try {
          connection.instanceFollowRedirects = false
          connection.connectTimeout = 5000
          connection.readTimeout = 5000
          if (cookie != null) connection.setRequestProperty("Cookie", cookie)
          if (connection.responseCode != 200) null else connection.inputStream.use { input ->
            val bytes = input.readNBytesCompat(1_048_577)
            if (bytes.size > 1_048_576) null else JSONArray(bytes.toString(Charsets.UTF_8))
          }
        } finally {
          connection.disconnect()
        }
      } catch (_: Exception) {
        null
      }
      handler.post {
        if (!active || panel !== current) return@post
        if (lastCookie != cookie) {
          lastCookie = cookie
          seen.clear()
          initialized = false
        }
        if (notices != null) {
          for (i in 0 until notices.length()) {
            val notice = notices.optJSONObject(i) ?: continue
            val id = notice.optString("id")
            if (id.isNotEmpty() && seen.add(id) && initialized && !notice.optBoolean("read")) {
              showNotification(id, notice.optString("title"), notice.optString("body"))
            }
          }
          while (seen.size > 2000) seen.remove(seen.first())
          initialized = true
        }
        schedulePoll(if (notices == null) 30000 else 5000)
      }
    }
  }

  private fun showNotification(id: String, title: String, text: String) {
    val manager = getSystemService(NotificationManager::class.java) ?: return
    if (!manager.areNotificationsEnabled()) return
    if (Build.VERSION.SDK_INT >= 26) {
      manager.createNotificationChannel(NotificationChannel("entropy", "Entropy", NotificationManager.IMPORTANCE_DEFAULT))
    }
    val launch = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
    val message = NotificationCompat.Builder(this, "entropy")
      .setSmallIcon(android.R.drawable.ic_dialog_info)
      .setContentTitle(title)
      .setContentText(text)
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setContentIntent(launch)
      .setAutoCancel(true)
      .build()
    manager.notify(id, 1, message)
  }
}

private fun parseUri(value: String): URI? = try {
  URI(value.trim()).takeIf {
    (it.scheme == "https" || it.scheme == "http") && it.host != null &&
      it.userInfo == null && (it.port == -1 || it.port in 1..65535)
  }
} catch (_: java.net.URISyntaxException) {
  null
}

private fun parseController(value: String): URI? = parseUri(value)?.takeIf {
  it.rawQuery == null && it.rawFragment == null &&
    (it.scheme == "https" || (BuildConfig.DEBUG && it.host in setOf("10.0.2.2", "127.0.0.1")))
}

private fun sameOrigin(a: URI, b: URI): Boolean =
  a.scheme == b.scheme && a.host.equals(b.host, ignoreCase = true) && effectivePort(a) == effectivePort(b)

private fun effectivePort(url: URI): Int = if (url.port != -1) url.port else if (url.scheme == "https") 443 else 80

// InputStream.readNBytes is not available on all supported Android releases.
private fun java.io.InputStream.readNBytesCompat(limit: Int): ByteArray {
  val out = java.io.ByteArrayOutputStream()
  val buffer = ByteArray(8192)
  while (out.size() < limit) {
    val count = read(buffer, 0, minOf(buffer.size, limit - out.size()))
    if (count <= 0) break
    out.write(buffer, 0, count)
  }
  return out.toByteArray()
}
