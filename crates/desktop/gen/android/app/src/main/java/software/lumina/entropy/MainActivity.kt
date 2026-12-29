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
import android.provider.Settings
import android.view.Gravity
import android.view.View
import android.webkit.CookieManager
import android.webkit.ServiceWorkerController
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.OnBackPressedCallback
import androidx.core.view.WindowCompat
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.PopupMenu
import android.widget.TextView
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.graphics.Insets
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
  private val updateWorker = Executors.newSingleThreadExecutor()
  private lateinit var root: FrameLayout
  private var connectScreen: ConnectScreen? = null
  private var scanner: android.app.Dialog? = null
  private var discovery: ControllerDiscovery? = null
  private var pendingPermission: ConnectScreen? = null
  private val cameraPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
    val screen = pendingPermission
    pendingPermission = null
    if (screen != null && screen === connectScreen && visible) {
      if (granted) startScanner(screen) else screen.pairingState(R.string.camera_permission)
    }
  }
  private val networkPermission = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
    val screen = pendingPermission
    pendingPermission = null
    if (screen != null && screen === connectScreen && visible) {
      if (networkAllowed()) startSearch(screen)
      else screen.pairingState(if (Build.VERSION.SDK_INT >= 33) R.string.nearby_permission else R.string.location_permission)
    }
  }
  private var lastProbe: ProbeResult.Reachable? = null
  private var probeGeneration = 0L
  private val installedVersion by lazy {
    @Suppress("DEPRECATION")
    runCatching { packageManager.getPackageInfo(packageName, 0).versionName }.getOrNull()
  }
  private val updates = AppUpdateState()
  private var updateRoot = false
  private var updateDialog: AlertDialog? = null
  private var sshDialog: AlertDialog? = null
  private var panel: WebView? = null
  private var controller: URI? = null
  private var phoneToken: String? = null
  private var openingPhone = false
  private var phoneStartup: PhoneStartupScreen? = null
  private var phoneGeneration = 0L
  private var modeBeforePhone: String? = null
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
      root = FrameLayout(this).apply { setBackgroundResource(R.color.entropy_bg) }
      val light = resources.configuration.uiMode and android.content.res.Configuration.UI_MODE_NIGHT_MASK ==
        android.content.res.Configuration.UI_MODE_NIGHT_NO
      WindowCompat.getInsetsController(window, root).apply {
        isAppearanceLightStatusBars = light
        isAppearanceLightNavigationBars = light
      }
      onBackPressedDispatcher.addCallback(this, setupBack)
      ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
        val handled = WindowInsetsCompat.Type.systemBars() or
          WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime()
        val bars = insets.getInsets(handled)
        view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
        // Zero what the padding covers. A WebView below would apply it again
        // as CSS safe-area insets.
        WindowInsetsCompat.Builder(insets).setInsets(handled, Insets.NONE).build()
      }
      setContentView(root)
      uiReady = true
      startUp()
    }
  }

  private fun showScreen(view: View) {
    stopPairing()
    root.removeAllViews()
    root.addView(view, FrameLayout.LayoutParams(-1, -1))
    updateBackState()
  }

  /** Back is offered on setup screens and, while a panel is open, while it has
   *  same-origin history to return to. Otherwise the system exit path applies. */
  private fun updateBackState() {
    val current = root.getChildAt(0)
    setupBack.isEnabled = when {
      current === panelContainer -> panel?.canGoBack() == true
      current === connectScreen?.view -> true
      current === phoneStartup?.view -> true
      else -> panel != null
    }
  }

  private val setupBack = object : OnBackPressedCallback(false) {
    override fun handleOnBackPressed() {
      val web = panel
      if (web != null && root.getChildAt(0) === panelContainer && web.canGoBack()) {
        web.goBack()
      } else {
        leaveSetup()
      }
    }
  }

  private fun leaveSetup() {
    val startup = phoneStartup
    phoneStartup = null
    if (startup != null) abandonPhoneStartup()
    val container = panelContainer
    if (container == null) showOnboarding() else {
      connectScreen = null
      showScreen(container)
      // A restored panel must not stay blocked from an earlier background.
      panel?.let {
        it.settings.blockNetworkLoads = false
        it.onResume()
      }
      schedulePoll()
    }
  }

  /** Leaves phone mode without opening its panel: restores the earlier mode,
   *  stops the pending startup child and invalidates late cookie callbacks. */
  private fun abandonPhoneStartup() {
    phoneGeneration++
    val previous = modeBeforePhone
    modeBeforePhone = null
    if (previous == null) preferences.edit().remove("mode").apply()
    else preferences.edit().putString("mode", previous).apply()
    PhoneController.cancel()
  }

  private fun startUp() {
    SavedControllers.migrateIfNeeded(preferences, System.currentTimeMillis())
    if (isPhone()) {
      openPhone()
    } else {
      val current = SavedControllers.load(preferences).find { it.origin == preferences.getString("url", null) }
      val uri = current?.origin?.let(::parseUri)
      when {
        current == null || uri == null -> showOnboarding()
        !current.encrypted && !current.confirmedUnencrypted -> {
          showConnect()
          switchToSaved(current)
        }
        else -> openPanel(uri, current.label, current.origin, current.encrypted)
      }
    }
  }

  private fun showOnboarding() {
    connectScreen = null
    lastProbe = null
    showScreen(OnboardingScreen.build(this, ::choosePhoneMode, ::showConnect, if (panel != null) ::leaveSetup else null))
  }

  private fun showConnect() {
    lastProbe = null
    val screen = ConnectScreen(this, connectActions).also { connectScreen = it }
    screen.renderSaved(SavedControllers.load(preferences), activeOrigin())
    showScreen(screen.view)
  }

  private fun choosePhoneMode() {
    if (isPhone() && panel != null) return leaveSetup()
    if (openingPhone) return // a previous startup is still unwinding
    modeBeforePhone = preferences.getString("mode", null)
    preferences.edit().putString("mode", "phone").apply()
    switchPanel { openPhone() }
    askNotifications()
  }

  private val connectActions = object : ConnectActions {
    override fun onScan() {
      val screen = connectScreen ?: return
      stopPairing()
      screen.pairingState()
      if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) startScanner(screen)
      else {
        pendingPermission = screen
        cameraPermission.launch(Manifest.permission.CAMERA)
      }
    }

    override fun onFindNearby() {
      val screen = connectScreen ?: return
      if (discovery != null) return stopSearch()
      if (networkAllowed()) startSearch(screen)
      else {
        pendingPermission = screen
        networkPermission.launch(networkPermissions())
      }
    }

    override fun onCheckAddress(address: String) = checkAddress(address)
    override fun onConnect() = connectChecked()
    override fun onSwitchToSaved(entry: SavedController) = switchToSaved(entry)
    override fun onRenameSaved(entry: SavedController) = renameSaved(entry)
    override fun onRemoveSaved(entry: SavedController) = removeSaved(entry)
    override fun onBackToOnboarding() = leaveSetup()
  }

  private fun networkPermissions() = if (Build.VERSION.SDK_INT >= 33) {
    arrayOf(Manifest.permission.NEARBY_WIFI_DEVICES)
  } else {
    // Android 12 requires coarse and fine to be requested together.
    arrayOf(Manifest.permission.ACCESS_COARSE_LOCATION, Manifest.permission.ACCESS_FINE_LOCATION)
  }

  private fun networkAllowed() = networkPermissions().all { checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED }

  private fun startSearch(screen: ConnectScreen) {
    discovery = ControllerDiscovery(this, screen, ::stopSearch)
    discovery?.start()
  }

  private fun stopSearch(message: Int = 0, keepEntries: Boolean = false) {
    val search = discovery ?: return
    discovery = null
    search.stop()
    // A manual check must not discard the other results the user can still pick.
    if (!keepEntries) connectScreen?.pairingState(message)
  }

  private fun startScanner(screen: ConnectScreen) {
    probeGeneration++
    lastProbe = null
    screen.renderChecking(cleared = true)
    scanner = pairingScanner(this, screen).also { it.show() }
  }

  private fun stopPairing() {
    pendingPermission = null
    scanner?.dismiss()
    scanner = null
    stopSearch()
  }

  private fun checkAddress(raw: String) {
    val screen = connectScreen ?: return
    val generation = ++probeGeneration
    stopSearch(keepEntries = true)
    // Reset the probe area without discarding other discovery results.
    screen.pairingState(0, clearEntries = false)
    lastProbe = null
    val address = parseControllerAddress(raw)
    if (address == null) {
      lastProbe = null
      screen.showAddressError(getString(R.string.err_invalid_address))
      return
    }
    screen.showAddressError("")
    screen.renderChecking()
    worker.execute {
      val result = ControllerProbe.probe(address)
      handler.post {
        if (isDestroyed || connectScreen !== screen || screen.addressText != raw || generation != probeGeneration) return@post
        lastProbe = result as? ProbeResult.Reachable
        screen.renderResult(result)
      }
    }
  }

  private fun connectChecked() {
    val probe = lastProbe ?: return
    connectRemote(probe.base)
  }

  private fun confirmUnencrypted(origin: String, onConfirm: (String) -> Unit) {
    AlertDialog.Builder(this)
      .setTitle(R.string.unencrypted_title)
      .setMessage("$origin\n\n${getString(R.string.unencrypted_message)}")
      .setPositiveButton(R.string.unencrypted_confirm) { _, _ -> onConfirm(origin) }
      .setNegativeButton(R.string.unencrypted_cancel, null)
      .show()
  }

  private fun connectRemote(base: String) {
    if (base.startsWith("http://") && !SavedControllers.isConfirmedUnencrypted(SavedControllers.load(preferences), base)) {
      confirmUnencrypted(base, ::persistAndOpen)
    } else persistAndOpen(base)
  }

  private fun persistAndOpen(base: String) {
    val uri = parseUri(base) ?: return
    val address = parseControllerAddress(base)
    val label = address?.host ?: uri.host ?: base
    val now = System.currentTimeMillis()
    val saved = SavedControllers.load(preferences)
    val existing = saved.firstOrNull { it.origin == base }
    SavedControllers.upsert(
      saved,
      SavedController(base, existing?.label ?: label, now, confirmedUnencrypted = true),
    )
    SavedControllers.store(preferences, saved)
    val wasPhone = isPhone()
    preferences.edit().putString("mode", "remote").putString("url", base).apply()
    if (wasPhone) PhoneController.hide(this)
    if (!wasPhone && controller == uri && panel != null) return leaveSetup()
    switchPanel { openPanel(uri, existing?.label ?: label, base, uri.scheme == "https") }
    askNotifications()
  }

  private fun switchToSaved(entry: SavedController) = connectRemote(entry.origin)

  private fun renameSaved(entry: SavedController) {
    val field = EditText(this).apply {
      setText(entry.label)
      setSingleLine()
      contentDescription = getString(R.string.saved_rename)
    }
    AlertDialog.Builder(this)
      .setTitle(R.string.saved_rename)
      .setView(field)
      .setPositiveButton(android.R.string.ok) { _, _ ->
        val label = field.text.toString().trim().ifEmpty { entry.label }
        val saved = SavedControllers.load(preferences)
        SavedControllers.rename(saved, entry.origin, label)
        if (entry.origin == activeOrigin()) panelTitle?.text = label
        SavedControllers.store(preferences, saved)
        connectScreen?.renderSaved(saved, activeOrigin())
      }
      .setNegativeButton(android.R.string.cancel, null)
      .show()
  }

  private fun removeSaved(entry: SavedController) {
    AlertDialog.Builder(this)
      .setTitle(R.string.saved_remove)
      .setMessage(R.string.saved_remove_confirm)
      .setPositiveButton(R.string.saved_remove) { _, _ ->
        val saved = SavedControllers.load(preferences)
        SavedControllers.remove(saved, entry.origin)
        if (entry.origin == preferences.getString("url", null)) {
          AndroidPush.get(this).disable()
          preferences.edit().remove("url").apply()
        }
        SavedControllers.store(preferences, saved)
        connectScreen?.renderSaved(saved, activeOrigin())
      }
      .setNegativeButton(android.R.string.cancel, null)
      .show()
  }

  // --- Setup navigation and controller switching ---------------------------

  private var uiReady = false
  private var panelContainer: LinearLayout? = null
  private var updateBadge = false

  private companion object {
    const val MENU_SWITCH = 1
    const val MENU_SAVED = 2
    const val MENU_UPDATES = 3
  }

  private fun isPhone() = preferences.getString("mode", "") == "phone"

  /** The origin whose panel is open, or null; used to mark the current saved entry. */
  private fun activeOrigin(): String? = if (panel != null) controller?.toString() else null

  private var panelTitle: TextView? = null

  private fun showControllerMenu(anchor: View) {
    val popup = PopupMenu(this, anchor)
    popup.menu.add(0, MENU_SWITCH, 0, R.string.menu_switch)
      .setOnMenuItemClickListener { showOnboarding(); true }
    popup.menu.add(0, MENU_SAVED, 1, R.string.menu_saved)
      .setOnMenuItemClickListener { showConnect(); true }
    popup.menu.add(0, MENU_UPDATES, 2, if (updateBadge) R.string.menu_updates_available else R.string.menu_updates)
      .setOnMenuItemClickListener { showAppUpdates(); true }
    popup.menu.add("Push notifications").setOnMenuItemClickListener {
      AndroidPush.get(this).menu(this,activeOrigin()); true
    }
    popup.menu.add("SSH connections").setOnMenuItemClickListener {
      val base = controller
      val current = panel
      val phone = if (isPhone()) phoneToken else null
      if (base != null && current != null && active && visible && updateRoot &&
          !current.settings.blockNetworkLoads && isControllerRoot(base, current.url) && (!isPhone() || phone != null)) {
        sshDialog = SshSetup(this, base, phone, updateWorker).show { sshDialog = null }
      } else {
        Toast.makeText(this, "Open the controller and sign in first.", Toast.LENGTH_LONG).show()
      }
      true
    }
    popup.show()
  }

  private fun buildTopBar(label: String, base: String, encrypted: Boolean): LinearLayout {
    val bar = LinearLayout(this).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      setBackgroundResource(R.color.entropy_surface)
      val pad = SetupUi.dp(this@MainActivity, 10)
      // The 48 dp menu button gives the height; vertical padding only adds to it.
      setPadding(pad, 0, pad, 0)
    }
    val column = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
    column.addView(TextView(this).apply {
      text = label
      setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16f)
      setTextColor(SetupUi.color(context, R.color.entropy_text))
      typeface = android.graphics.Typeface.DEFAULT_BOLD
      maxLines = 1
      ellipsize = android.text.TextUtils.TruncateAt.END
      panelTitle = this
    })
    val phone = isPhone()
    val status = if (phone) {
      base
    } else if (encrypted) {
      "$base · ${getString(R.string.probe_encrypted)}"
    } else {
      base
    }
    column.addView(TextView(this).apply {
      text = status
      setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 12f)
      setTextColor(SetupUi.color(context, if (!phone && !encrypted) R.color.entropy_warn else R.color.entropy_text2))
      maxLines = 2
      ellipsize = android.text.TextUtils.TruncateAt.END
    })
    bar.addView(column, LinearLayout.LayoutParams(0, -2, 1f))
    val menu = Button(this).apply {
      text = "⋮"
      contentDescription = getString(R.string.topbar_menu)
      setBackgroundResource(android.R.drawable.list_selector_background)
      setTextColor(SetupUi.color(context, R.color.entropy_text))
      textSize = 18f
      minimumHeight = SetupUi.dp(this@MainActivity, 48)
      setOnClickListener { showControllerMenu(this) }
    }
    bar.addView(menu, LinearLayout.LayoutParams(SetupUi.dp(this, 48), -2))
    return bar
  }

  private fun buildStrip(): LinearLayout {
    val strip = LinearLayout(this).apply {
      orientation = LinearLayout.HORIZONTAL
      gravity = Gravity.CENTER_VERTICAL
      setBackgroundResource(R.drawable.setup_strip)
      val pad = SetupUi.dp(this@MainActivity, 12)
      setPadding(pad, pad / 6, pad, pad / 6)
    }
    strip.addView(TextView(this).apply {
      text = getString(R.string.not_encrypted_strip)
      setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 13f)
      setTextColor(SetupUi.color(context, R.color.entropy_warn))
      typeface = android.graphics.Typeface.DEFAULT_BOLD
    })
    return strip
  }

  // --- Controller panel ----------------------------------------------------

  private fun openPhone() {
    if (!visible || openingPhone) return
    openingPhone = true
    val startup = PhoneStartupScreen(this,
      onRetry = { openPhone() },
      onCancel = { leaveSetup() },
      onRemote = {
        phoneStartup = null
        abandonPhoneStartup()
        showConnect()
      })
    phoneStartup = startup
    showScreen(startup.view)
    startup.renderStarting()
    PhoneController.open(this) { local, failure ->
      openingPhone = false
      if (isDestroyed || !visible || !isPhone()) {
        phoneStartup = null
        return@open
      }
      // A cancel or a Retry replaced this screen; its outcome is stale.
      if (phoneStartup !== startup) return@open
      phoneStartup = null
      if (local == null) {
        closePanel()
        phoneToken = null
        startup.renderFailure(failure ?: StartupFailure.Bundle)
        return@open
      }
      if (phoneToken == local.token && panel != null) {
        val container = panelContainer ?: return@open
        modeBeforePhone = null
        showScreen(container)
        panel?.settings?.blockNetworkLoads = false
        panel?.onResume()
        refreshUpdateState()
        schedulePoll()
        return@open
      }
      closePanel()
      phoneToken = local.token
      modeBeforePhone = null
      val generation = phoneGeneration
      CookieManager.getInstance().setCookie(local.origin.toString(),
        "entropy_phone=${local.token}; Path=/; HttpOnly; SameSite=Strict") {
        // An abandoned startup must not be overridden by a late cookie write.
        if (!isDestroyed && visible && isPhone() && generation == phoneGeneration) {
          openPanel(local.origin, getString(R.string.panel_phone), local.origin.toString(), encrypted = false)
        }
      }
    }
  }

  private fun switchPanel(next: () -> Unit) {
    connectScreen = null
    showScreen(android.widget.ProgressBar(this).apply { contentDescription = getString(R.string.connect_connect) })
    root.getChildAt(0).layoutParams = FrameLayout.LayoutParams(-2, -2, Gravity.CENTER)
    setupBack.isEnabled = false
    val previous = controller
    AndroidPush.get(this).disable()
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

  /** 4.06: explain first, then ask. Once the prompt was answered denied, or the system blocks this app,
   *  a prompt cannot succeed — offer the OS settings screen instead. */
  private fun askNotifications() {
    val permission = Manifest.permission.POST_NOTIFICATIONS
    val runtime = Build.VERSION.SDK_INT >= 33
    val granted = !runtime || checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED
    val notifications = getSystemService(NotificationManager::class.java)?.areNotificationsEnabled() ?: true
    when (NotificationConsent.decide(runtime, granted, preferences.getBoolean("asked-notifications", false), notifications)) {
      NotificationConsent.Action.ASK -> AlertDialog.Builder(this)
        .setTitle(R.string.notify_title)
        .setMessage(R.string.notify_rationale)
        .setPositiveButton(R.string.notify_allow) { _, _ ->
          preferences.edit().putBoolean("asked-notifications", true).apply()
          requestPermissions(arrayOf(permission), 1)
        }
        .setNegativeButton(R.string.notify_notnow, null)
        .show()
      NotificationConsent.Action.OPEN_SETTINGS -> notificationSettingsDialog()
      NotificationConsent.Action.NONE -> Unit
    }
  }

  private fun notificationSettingsDialog() {
    AlertDialog.Builder(this)
      .setTitle(R.string.notify_title)
      .setMessage(R.string.notify_blocked)
      .setPositiveButton(R.string.notify_open_settings) { _, _ -> openNotificationSettings() }
      .setNegativeButton(android.R.string.cancel, null)
      .show()
  }

  /** Opens the system screen for this app's notifications; never guesses another app's settings. */
  internal fun openNotificationSettings() {
    val action = if (Build.VERSION.SDK_INT >= 26) Settings.ACTION_APP_NOTIFICATION_SETTINGS else Settings.ACTION_SETTINGS
    val intent = Intent(action).putExtra(Settings.EXTRA_APP_PACKAGE, packageName)
    runCatching { startActivity(intent) }.onFailure {
      Toast.makeText(this, R.string.notify_settings_failed, Toast.LENGTH_SHORT).show()
    }
  }

  @SuppressLint("SetJavaScriptEnabled")
  private fun openPanel(origin: URI, label: String, base: String, encrypted: Boolean) {
    controller = origin
    val cookies = CookieManager.getInstance()
    val container = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
    panelContainer = container
    container.addView(buildTopBar(label, base, encrypted))
    val showStrip = !encrypted && !isPhone()
    val strip = buildStrip()
    strip.visibility = if (showStrip) View.VISIBLE else View.GONE
    container.addView(strip)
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
    // Persistent main-frame failure state: names the problem and offers both
    // ways out — retry this controller or choose another one.
    val errorPanel = LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      visibility = View.GONE
      val pad = SetupUi.dp(this@MainActivity, 16)
      setPadding(pad, pad, pad, pad)
    }
    errorPanel.addView(TextView(this).apply {
      setText(R.string.panel_load_failed)
      setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 15f)
      setTextColor(SetupUi.color(context, R.color.entropy_text))
    })
    val gap = SetupUi.dp(this, 12)
    errorPanel.addView(primaryButton(this, R.string.startup_retry) {
      errorPanel.visibility = View.GONE
      if (isPhone()) {
        // The local child may be dead; restart and validate it instead of
        // reloading a port nothing listens on.
        openPhone()
      } else {
        web.visibility = View.INVISIBLE
        web.loadUrl(origin.toString())
      }
    }, LinearLayout.LayoutParams(-1, -2).also { it.topMargin = gap })
    errorPanel.addView(secondaryButton(this, R.string.menu_switch) { showConnect() },
      LinearLayout.LayoutParams(-1, -2).also { it.topMargin = gap })
    web.webViewClient = object : WebViewClient() {
      private var mainFrameFailed = false
      private var controllerRootCommitted = false
      private var noPanel = false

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
        mainFrameFailed = false
        controllerRootCommitted = false
        noPanel = false
        setUpdateRoot(view, false)
        val target = parseUri(url)
        if (target == null || !sameOrigin(origin, target)) {
          view.stopLoading()
          view.visibility = View.INVISIBLE
          Toast.makeText(this@MainActivity, "Blocked navigation outside the controller.", Toast.LENGTH_SHORT).show()
        }
      }
      override fun onPageCommitVisible(view: WebView, url: String) {
        val committed = parseUri(url)?.let { sameOrigin(origin, it) } == true
        view.visibility = if (committed && !noPanel) View.VISIBLE else View.INVISIBLE
        // An HTTP error page can commit too; only a real load clears the panel.
        if (committed && !mainFrameFailed) errorPanel.visibility = View.GONE
        controllerRootCommitted = !mainFrameFailed && isControllerRoot(origin, url)
        setUpdateRoot(view, controllerRootCommitted)
      }
      // An API-only answer is not a panel. This check does not depend on the
      // order of the HTTP error and page callbacks.
      override fun onPageFinished(view: WebView, url: String) {
        if (parseUri(url)?.let { sameOrigin(origin, it) } != true) return
        view.evaluateJavascript("document.contentType") { type ->
          if (panel !== view || !ControllerProbe.lacksPanel(type)) return@evaluateJavascript
          noPanel = true
          mainFrameFailed = true
          controllerRootCommitted = false
          setUpdateRoot(view, false)
          view.visibility = View.INVISIBLE
          errorPanel.visibility = View.VISIBLE
        }
      }
      override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) {
        setUpdateRoot(view, controllerRootCommitted && isControllerRoot(origin, url))
        if (panel === view) updateBackState()
      }
      override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
        if (request.isForMainFrame) {
          mainFrameFailed = true
          controllerRootCommitted = false
          setUpdateRoot(view, false)
          view.visibility = View.INVISIBLE
          errorPanel.visibility = View.VISIBLE
        }
      }
      override fun onReceivedHttpError(view: WebView, request: WebResourceRequest, errorResponse: WebResourceResponse) {
        if (request.isForMainFrame) {
          mainFrameFailed = true
          controllerRootCommitted = false
          setUpdateRoot(view, false)
          view.visibility = View.INVISIBLE
          errorPanel.visibility = View.VISIBLE
        }
      }
    }
    if (isPhone()) web.setDownloadListener { url, _, _, _, _ -> downloadPatch(web, origin, url) }
    web.visibility = View.INVISIBLE
    container.addView(errorPanel)
    container.addView(web, LinearLayout.LayoutParams(-1, 0, 1f))
    showScreen(container)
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
    updateRoot = false
    updates.reset()
    sshDialog?.dismiss()
    updateDialog?.dismiss()
    panel?.let {
      panelContainer?.removeView(it)
      it.stopLoading()
      it.destroy()
    }
    panel = null
    panelContainer = null
    panelTitle = null
    refreshUpdateState()
    seen.clear()
    initialized = false
    lastCookie = null
  }

  // --- Lifecycle -----------------------------------------------------------

  override fun onPause() {
    scanner?.dismiss()
    scanner = null
    stopSearch()
    active = false
    sshDialog?.dismiss()
    updateDialog?.dismiss()
    refreshUpdateState()
    handler.removeCallbacks(poll)
    panel?.onPause()
    super.onPause()
  }

  override fun onResume() {
    super.onResume()
    active = true
    if (!isPhone()) panel?.onResume()
    refreshUpdateState()
    schedulePoll()
  }

  override fun onStart() {
    super.onStart()
    visible = true
    if (uiReady && isPhone()) openPhone()
  }

  override fun onStop() {
    stopPairing()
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
    stopPairing()
    active = false
    closePanel()
    worker.shutdownNow()
    updateWorker.shutdownNow()
    super.onDestroy()
  }

  // --- App updates ----------------------------------------------------------

  private fun setUpdateRoot(view: WebView, root: Boolean) {
    if (panel !== view) return
    updateRoot = root
    if (!root) sshDialog?.dismiss()
    refreshUpdateState()
  }

  private fun updateTarget(): AppUpdateState.Target? {
    if (!active || !visible || !updateRoot) return null
    val web = panel ?: return null
    val base = controller ?: return null
    if (web.settings.blockNetworkLoads || !isControllerRoot(base, web.url)) return null
    val onPhone = isPhone()
    val phone = phoneToken.takeIf { onPhone }
    if (onPhone && phone == null) return null
    fun cookie(manual: Boolean): String? =
      AppUpdates.credentials(CookieManager.getInstance().getCookie(AppUpdates.endpoint(base, manual).toString()), phone)
    val cookie = cookie(false)
    val manualCookie = cookie(true)
    if (onPhone && (cookie == null || manualCookie == null)) return null
    return AppUpdateState.Target(base, cookie, manualCookie, onPhone)
  }

  private fun refreshUpdateState(): AppUpdateState.Session? {
    val session = updates.select(updateTarget())
    if (session != null) checkAppUpdates(session, manual = false)
    renderUpdateState(session)
    return session
  }

  private fun checkAppUpdates(session: AppUpdateState.Session, manual: Boolean) {
    if (!updates.begin(session, manual)) return
    val target = session.target
    updateWorker.execute {
      val result = if (updates.isEligible(session)) {
        AppUpdates.check(target.base, manual, if (manual) target.manualCookie else target.cookie, target.onPhone)
      } else null
      handler.post {
        if (isDestroyed) return@post
        updates.finish(session, result)
        refreshUpdateState()
      }
    }
  }

  private fun showAppUpdates() {
    if (!visible || !active) return
    updateDialog = AlertDialog.Builder(this)
      .setTitle("App updates")
      .setMessage("")
      .setPositiveButton("Check now", null)
      .setNeutralButton("Release notes", null)
      .setNegativeButton("Close", null)
      .show().also { dialog ->
        dialog.setOnDismissListener { if (updateDialog === dialog) updateDialog = null }
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
          refreshUpdateState()?.let {
            checkAppUpdates(it, manual = true)
            renderUpdateState(it)
          }
        }
        dialog.getButton(AlertDialog.BUTTON_NEUTRAL).setOnClickListener {
          val session = refreshUpdateState() ?: return@setOnClickListener
          if (updates.busy) return@setOnClickListener
          val release = (session.result as? AppUpdates.Result.Checked)?.release ?: return@setOnClickListener
          try {
            startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(release.notes)).addCategory(Intent.CATEGORY_BROWSABLE))
          } catch (_: android.content.ActivityNotFoundException) {
            Toast.makeText(this, "No browser can open the release notes.", Toast.LENGTH_SHORT).show()
          }
        }
      }
    refreshUpdateState()
  }

  private fun renderUpdateState(session: AppUpdateState.Session?) {
    val running = updates.busy
    val release = (session?.result as? AppUpdates.Result.Checked)?.release
    val newer = release?.isNewerThan(installedVersion)
    updateBadge = !running && newer == true
    updateDialog?.let { dialog ->
      val status = when {
        session == null -> "Update information is unavailable. Open the controller to check for updates."
        running -> "Checking for updates…"
        release != null -> {
          val channel = if (release.prerelease) " (pre-release)" else ""
          val comparison = when (newer) {
            true -> "An update is available."
            false -> "No newer release is available."
            null -> "Cannot compare the installed version with this release."
          }
          "Latest release: ${release.version}$channel\n$comparison"
        }
        session.result == AppUpdates.Result.SignInRequired -> "Sign in to the controller to check for updates."
        session.result == AppUpdates.Result.Unavailable -> "Update information is unavailable."
        session.result is AppUpdates.Result.Checked -> "No release was found."
        else -> "Select Check now to check for an update."
      }
      dialog.setMessage("Installed app: ${installedVersion ?: "Unknown"}\n\n$status")
      dialog.getButton(AlertDialog.BUTTON_POSITIVE).isEnabled =
        session != null && !running && session.result != AppUpdates.Result.SignInRequired
      dialog.getButton(AlertDialog.BUTTON_NEUTRAL).visibility = if (release != null && !running) View.VISIBLE else View.GONE
    }
  }

  // --- Notification polling --------------------------------------------------

  private fun schedulePoll(delay: Long = 5000) {
    handler.removeCallbacks(poll)
    if (active && panel?.settings?.blockNetworkLoads == false) handler.postDelayed(poll, delay)
  }

  private fun pollNotifications() {
    val current = panel ?: return
    val base = controller ?: return
    // Web sign-in can change the session cookie without a page navigation.
    refreshUpdateState()
    val push = AndroidPush.get(this)
    push.observedSession()
    if (push.configured()) { initialized = false; schedulePoll(); return }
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
        if (push.configured()) { schedulePoll(); return@post }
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
      .setSmallIcon(R.drawable.ic_notification)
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

private fun isControllerRoot(base: URI, url: String?): Boolean = url?.let(::parseUri)?.let {
  sameOrigin(base, it) && base.rawPath.removeSuffix("/") == it.rawPath.removeSuffix("/")
} == true

private fun sameOrigin(a: URI, b: URI): Boolean =
  a.scheme == b.scheme && a.host.equals(b.host, ignoreCase = true) && effectivePort(a) == effectivePort(b)

private fun effectivePort(url: URI): Int = if (url.port != -1) url.port else if (url.scheme == "https") 443 else 80

// InputStream.readNBytes is not available on all supported Android releases.
internal fun java.io.InputStream.readNBytesCompat(limit: Int): ByteArray {
  val out = java.io.ByteArrayOutputStream()
  val buffer = ByteArray(8192)
  while (out.size() < limit) {
    val count = read(buffer, 0, minOf(buffer.size, limit - out.size()))
    if (count <= 0) break
    out.write(buffer, 0, count)
  }
  return out.toByteArray()
}
