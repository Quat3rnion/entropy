package software.lumina.entropy

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Base64
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URI
import java.security.KeyStore
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/** Why the phone-local controller never became ready. */
internal enum class StartupFailure {
  /** The readiness deadline passed; the child may still be starting. */
  Timeout,
  /** The child exited before reporting readiness. */
  Exited,
  /** Bundled files, libraries or the process itself could not be prepared. */
  Bundle,
}

/** Maps a startup exception to the failure kind the UI explains. Pure; tested on the JVM. */
internal fun startupFailureFor(error: Throwable): StartupFailure = when {
  // Only the readiness future reports a deadline; it throws TimeoutException itself.
  error is java.util.concurrent.TimeoutException -> StartupFailure.Timeout
  // The readiness thread completes exceptionally when the child exits early.
  error is java.util.concurrent.ExecutionException -> StartupFailure.Exited
  else -> StartupFailure.Bundle
}

/** Ownership of one startup attempt: a cancel can only ever take the process
 *  this attempt spawned, and a spawn that races a cancel is refused, never
 *  handed to a later attempt. The monitor makes adopt/cancel linearizable so
 *  the process handle cannot be lost between the two. */
internal class StartupAttempt {
  private var cancelled = false
  private var process: Process? = null

  val isCancelled: Boolean get() = synchronized(this) { cancelled }

  /** Marks the attempt cancelled and returns its spawned process, if any. */
  fun cancel(): Process? = synchronized(this) {
    cancelled = true
    process.also { process = null }
  }

  /** Adopts a spawned process; false means the attempt was already cancelled
   *  and the caller must destroy the process instead of continuing. */
  fun adopt(candidate: Process): Boolean = synchronized(this) {
    if (cancelled) false else {
      process = candidate
      true
    }
  }
}

/** Cadence of the status poll that watches the phone-local controller. */
internal const val FAST_POLL_MS = 250L
/** Longest delay between polls while the controller sits idle. */
internal const val IDLE_POLL_CEILING_MS = 2000L

/** Poll delay for [idleStreak] consecutive idle polls. Active controllers keep
 *  the fast cadence so card-run protection stays prompt; idle polls back off
 *  geometrically to the ceiling. Failures never reach this function: the error
 *  path and startup readiness keep the fast cadence, so backoff cannot hide a
 *  failing controller. */
internal fun observeDelayMs(idleStreak: Int): Long {
  if (idleStreak <= 0) return FAST_POLL_MS
  return minOf(FAST_POLL_MS * (1L shl minOf(idleStreak, 3)), IDLE_POLL_CEILING_MS)
}

internal object PhoneController {
  data class Panel(val origin: URI, val token: String)

  /** A startup error carrying the [StartupFailure] the UI explains and recovers from. */
  class PhoneStartupException(val failure: StartupFailure, cause: Throwable?) : Exception(cause)

  private data class Running(val process: Process, val panel: Panel)
  private data class Activity(val cards: Int, val signIn: Boolean) {
    val idle get() = cards == 0 && !signIn
  }
  private val worker = Executors.newSingleThreadScheduledExecutor()
  private val ui = Handler(Looper.getMainLooper())
  @Volatile private var visible = false
  private var child: Running? = null
  // Ownership of the one in-flight startup; null once it finished or was cancelled.
  @Volatile private var currentAttempt: StartupAttempt? = null
  private var foreground = false

  fun open(context: Context, callback: (Panel?, StartupFailure?) -> Unit) {
    val app = context.applicationContext
    visible = true
    // Register the attempt synchronously so a cancel racing the queue still owns it.
    val attempt = StartupAttempt()
    currentAttempt = attempt
    worker.execute {
      var panel: Panel? = null
      var failure: StartupFailure? = null
      try {
        if (attempt.isCancelled) throw IllegalStateException("startup abandoned")
        val current = child?.takeIf { it.process.running() } ?: start(app, attempt).also { started ->
          if (attempt.isCancelled) {
            // Never hand a cancelled startup over to the child slot.
            killAttemptProcess(attempt.cancel())
            throw IllegalStateException("startup abandoned")
          }
          child = started
          worker.schedule({ observe(app, started) }, 0, TimeUnit.MILLISECONDS)
        }
        control(current, "resume", "POST")
        panel = current.panel
      } catch (error: Exception) {
        android.util.Log.e("EntropyPhone", "Cannot start local controller", error)
        if (child?.process?.running() != true) stop(app)
        failure = (error as? PhoneStartupException)?.failure ?: StartupFailure.Bundle
      } finally {
        if (currentAttempt === attempt) currentAttempt = null
      }
      ui.post { callback(panel, failure) }
    }
  }

  /** Abandons the in-flight startup attempt. Only its own process is killed;
   *  a reused child is kept: it may still serve the panel, an active card
   *  run or a pending sign-in. A queued or already-finished startup is not
   *  touched, so a cancel can never stop a later child. */
  fun cancel() {
    visible = false
    val attempt = currentAttempt ?: return
    killAttemptProcess(attempt.cancel())
  }

  private fun killAttemptProcess(process: Process?) {
    if (process == null) return
    if (Build.VERSION.SDK_INT >= 26) process.destroyForcibly() else process.destroy()
  }

  fun hide(context: Context) {
    val app = context.applicationContext
    visible = false
    worker.execute {
      val current = child ?: return@execute
      try {
        val activity = control(current, "pause", "POST")
        if (!visible && activity.idle) stop(app)
        else if (activity.cards > 0) service(app, true)
      } catch (_: Exception) {
        if (!current.process.running()) stop(app)
      }
    }
  }

  private fun observe(context: Context, running: Running, idleStreak: Int = 0) {
    if (child !== running) return
    if (!running.process.running()) {
      stop(context)
      return
    }
    try {
      val activity = control(running, "status", "GET")
      if (activity.idle && !visible && control(running, "pause", "POST").idle) {
        stop(context)
        return
      }
      service(context, activity.cards > 0)
      val next = if (activity.idle) idleStreak + 1 else 0
      worker.schedule({ observe(context, running, next) }, observeDelayMs(next), TimeUnit.MILLISECONDS)
    } catch (_: Exception) {
      // Do not stop a running controller on a failed status request, and do not
      // slow down: a controller that starts failing must be noticed promptly.
      worker.schedule({ observe(context, running) }, FAST_POLL_MS, TimeUnit.MILLISECONDS)
    }
  }

  private fun service(context: Context, needed: Boolean) {
    if (needed == foreground) return
    val intent = Intent(context, CardRunService::class.java)
    if (needed) {
      try {
        ContextCompat.startForegroundService(context, intent)
      } catch (error: IllegalStateException) {
        android.util.Log.w("EntropyPhone", "Android refused foreground service start", error)
        return
      }
    } else {
      context.stopService(intent)
    }
    foreground = needed
  }

  private fun stop(context: Context) {
    val running = child
    child = null
    try {
      running?.process?.let { process ->
        process.outputStream.close()
        if (Build.VERSION.SDK_INT >= 26) {
          if (!process.waitFor(2, TimeUnit.SECONDS)) {
            process.destroyForcibly()
            process.waitFor(1, TimeUnit.SECONDS)
          }
        } else {
          val end = System.nanoTime() + TimeUnit.SECONDS.toNanos(2)
          while (process.running() && System.nanoTime() < end) Thread.sleep(25)
          if (process.running()) process.destroy()
        }
      }
    } finally {
      if (BuildConfig.DEBUG) File(context.cacheDir, "phone-smoke.json").delete()
      service(context, false)
    }
  }

  private fun control(running: Running, action: String, verb: String): Activity {
    val url = running.panel.origin.resolve("/api/phone/$action").toURL()
    val http = url.openConnection(java.net.Proxy.NO_PROXY) as HttpURLConnection
    try {
      http.requestMethod = verb
      http.instanceFollowRedirects = false
      http.connectTimeout = 1000
      http.readTimeout = 1500
      http.setRequestProperty("X-Entropy-Phone", running.panel.token)
      check(http.responseCode == 200) { "Local controller did not accept $action." }
      return http.inputStream.bufferedReader().use {
        val result = JSONObject(it.readText())
        Activity(result.getInt("active"), result.getBoolean("sign_in_pending"))
      }
    } finally {
      http.disconnect()
    }
  }

  private fun start(context: Context, attempt: StartupAttempt): Running {
    val home = File(context.filesDir, "git").apply { mkdirs() }
    val bin = File(home, "bin").apply { mkdirs() }
    File(home, "empty").mkdirs()
    val libs = File(context.applicationInfo.nativeLibraryDir)
    for ((name, library) in listOf(
      "git" to "libgit.so",
      "git-remote-https" to "libgit_remote_https.so",
      "git-askpass" to "libgit_askpass.so"
    )) {
      val link = File(bin, name)
      // The old APK extraction path may change after an update.
      removeIfPresent(link)
      android.system.Os.symlink(File(libs, library).absolutePath, link.absolutePath)
    }
    val ca = File(home, "ca.pem")
    val store = KeyStore.getInstance("AndroidCAStore").apply { load(null) }
    ca.bufferedWriter().use { out ->
      for (name in store.aliases()) {
        if (!name.startsWith("system:")) continue
        val encoded = Base64.encodeToString(store.getCertificate(name).encoded, Base64.NO_WRAP)
        out.appendLine("-----BEGIN CERTIFICATE-----")
        encoded.chunked(64).forEach { out.appendLine(it) }
        out.appendLine("-----END CERTIFICATE-----")
      }
    }
    val panel = File(context.filesDir.canonicalFile, "panel-${BuildConfig.VERSION_CODE}")
    // Staging from an interrupted startup (any version) is never in use here.
    removePanelStaging(context.filesDir)
    ensurePanel(context, panel)
    // The new bundle is on disk; retire panels left by obsolete versions.
    retireObsoletePanels(context.filesDir, panel.name)
    val state = File(context.filesDir, "controller").apply { mkdirs() }
    val scratch = File(state, "scratch").apply { mkdirs() }
    if (attempt.isCancelled) throw IllegalStateException("startup abandoned")
    val token = UUID.randomUUID().toString() + UUID.randomUUID().toString()
    val command = ProcessBuilder(File(libs, "libentropy_controller.so").absolutePath).apply {
      directory(state)
      environment()["ENTROPY_STATE_DIR"] = state.absolutePath
      environment()["ENTROPY_LISTEN"] = "127.0.0.1:0"
      environment()["ENTROPY_LOCAL_APP"] = "1"
      environment()["ENTROPY_WEB_DIR"] = panel.absolutePath
      environment()["ENTROPY_ANDROID_TOKEN"] = token
      environment()["ENTROPY_ANDROID_GIT"] = File(libs, "libgit.so").absolutePath
      environment()["ENTROPY_ANDROID_GIT_HOME"] = home.absolutePath
      environment()["SSL_CERT_FILE"] = ca.absolutePath
      environment()["TMPDIR"] = scratch.absolutePath
      environment()["NO_PROXY"] = "localhost,127.0.0.1"
      environment()["no_proxy"] = "localhost,127.0.0.1"
      redirectErrorStream(true)
    }
    val process = command.start()
    if (!attempt.adopt(process)) {
      // The spawn raced a cancel: never adopt it, destroy it and abort.
      if (Build.VERSION.SDK_INT >= 26) process.destroyForcibly() else process.destroy()
      throw IllegalStateException("startup abandoned")
    }
    val readiness = java.util.concurrent.CompletableFuture<URI>()
    Thread {
      var address: URI? = null
      try {
        process.inputStream.bufferedReader().useLines { lines ->
          for (line in lines) {
            if (line.startsWith("entropy controller listening on ")) {
              val host = line.removePrefix("entropy controller listening on ").substringBefore(' ')
              if (host.matches(Regex("127\\.0\\.0\\.1:[1-9][0-9]{0,4}"))) address = URI("http://$host/")
            } else if (line == "entropy controller ready") {
              address?.let {
                if (BuildConfig.DEBUG) android.util.Log.i("EntropyPhone", "Local controller ready at $it")
                readiness.complete(it)
              }
            } else {
              android.util.Log.i("EntropyPhone", line)
            }
          }
        }
      } catch (_: Exception) {
        // A timeout or cancel destroys the child and closes this stream mid-read.
      }
      readiness.completeExceptionally(IllegalStateException("Local controller exited."))
    }.apply { isDaemon = true; start() }
    return try {
      val origin = readiness.get(30, TimeUnit.SECONDS)
      // The disposable emulator smoke uses adb run-as (debug APK only).
      if (BuildConfig.DEBUG) File(context.cacheDir, "phone-smoke.json").writeText(
        JSONObject().put("url", origin.toString()).put("token", token).toString()
      )
      Running(process, Panel(origin, token))
    } catch (error: Exception) {
      if (Build.VERSION.SDK_INT >= 26) process.destroyForcibly() else process.destroy()
      throw PhoneStartupException(startupFailureFor(error), error)
    }
  }

  private fun extract(context: Context, src: String, dest: File) {
    val children = context.assets.list(src).orEmpty()
    if (children.isEmpty()) {
      context.assets.open(src).use { input -> dest.outputStream().use { input.copyTo(it) } }
    } else {
      dest.mkdirs()
      children.forEach { name -> extract(context, "$src/$name", File(dest, name)) }
    }
  }

  /** Realises the bundle directory without ever serving a partial copy: an
   *  unchanged, complete panel is reused untouched; otherwise the assets are
   *  staged beside the target and moved into place in one rename. The reuse
   *  and staging rules are covered by the [panelUsable] and
   *  [removePanelStaging] tests. */
  private fun ensurePanel(context: Context, panel: File) {
    // An APK replacement can change the split assets without bumping versionCode.
    val installation = context.packageManager.getPackageInfo(context.packageName, 0).lastUpdateTime.toString()
    check(panel.canonicalFile == panel) { "Invalid panel directory" }
    if (panelUsable(panel, installation)) return
    val staging = createPanelStaging(panel)
    extract(context, "entropy-panel", staging)
    check(staging.resolve("index.html").length() > 0) { "Missing panel entry point" }
    File(staging, PANEL_MARKER).writeText(installation)
    // Drop a partial or marker-less bundle before the atomic move.
    panel.deleteRecursively()
    if (!staging.renameTo(panel)) {
      throw IllegalStateException("Cannot move panel ${panel.name} into place.")
    }
  }
}

/** Marker file written once a panel extraction finished completely. */
internal const val PANEL_MARKER = ".entropy-panel-extracted"

/** True when [panel] holds a complete bundle: the completion marker and the
 *  panel entry point are both present and non-empty. A directory interrupted
 *  mid-extraction, or one written before the marker existed, is not usable, so
 *  startup re-extracts instead of serving a partial panel. Pure; JVM-tested. */
internal fun panelUsable(panel: File, installation: String): Boolean {
  val index = panel.resolve("index.html")
  val marker = panel.resolve(PANEL_MARKER)
  return index.isFile && index.length() > 0L && marker.isFile &&
    marker.length() == installation.length.toLong() && marker.readText() == installation
}

internal fun createPanelStaging(panel: File): File {
  val staging = File(panel.parentFile, "${panel.name}.tmp")
  check(staging.mkdir()) { "Cannot create a fresh panel staging directory" }
  return staging
}

/** Removes extraction staging (`panel-*.tmp`) left by an interrupted startup.
 *  Only plain directories it owns are removed; symlinks, final panel
 *  directories and unrelated state are kept. Pure; JVM-tested. */
internal fun removePanelStaging(dir: File) {
  val staging = Regex("panel-[0-9]+\\.tmp")
  // /data/user/0 canonicalizes to /data/data inside the app: compare entries
  // against the canonical root, never against the raw input path.
  val root = dir.canonicalFile
  root.listFiles { file ->
    file.isDirectory && file.canonicalFile == file && staging.matches(file.name)
  }?.forEach { it.deleteRecursively() }
}

private fun Process.running(): Boolean = try {
  exitValue()
  false
} catch (_: IllegalThreadStateException) {
  true
}

private fun removeIfPresent(file: File) {
  try {
    android.system.Os.remove(file.absolutePath)
  } catch (error: android.system.ErrnoException) {
    if (error.errno != android.system.OsConstants.ENOENT) throw error
  }
}

internal fun retireObsoletePanels(dir: File, current: String) {
  val versioned = Regex("panel-[0-9]+")
  val root = dir.canonicalFile
  if (!versioned.matches(current)) return
  val active = root.resolve(current)
  val index = active.resolve("index.html")
  if (index.canonicalFile != index || !index.isFile || index.length() == 0L) return
  // File.deleteRecursively follows directory links. Unlink them instead.
  fun remove(file: File) {
    if (file.canonicalFile == file && file.isDirectory) file.listFiles()?.forEach(::remove)
    file.delete()
  }
  root.listFiles()?.forEach { file ->
    if (file != active && versioned.matches(file.name) && file.canonicalFile == file && file.isDirectory) {
      remove(file)
    }
  }
}

class CardRunService : Service() {
  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val manager = getSystemService(NotificationManager::class.java)
    val channel = "entropy-card-run"
    if (Build.VERSION.SDK_INT >= 26) {
      manager.createNotificationChannel(NotificationChannel(channel, "Local card runs", NotificationManager.IMPORTANCE_LOW))
    }
    val launch = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
    val notice = NotificationCompat.Builder(this, channel)
      .setSmallIcon(R.drawable.ic_notification)
      .setContentTitle("Entropy is running a card")
      .setContentText("This phone will keep the controller running until the card run ends.")
      .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
      .setOngoing(true)
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setContentIntent(launch)
      .build()
    val type = if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE else 0
    ServiceCompat.startForeground(this, 701, notice, type)
    return START_NOT_STICKY
  }
}
