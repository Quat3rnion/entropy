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

internal object PhoneController {
  data class Panel(val origin: URI, val token: String)
  private data class Running(val process: Process, val panel: Panel)
  private data class Activity(val cards: Int, val signIn: Boolean) {
    val idle get() = cards == 0 && !signIn
  }
  private val worker = Executors.newSingleThreadScheduledExecutor()
  private val ui = Handler(Looper.getMainLooper())
  @Volatile private var visible = false
  private var child: Running? = null
  private var foreground = false

  fun open(context: Context, callback: (Panel?) -> Unit) {
    val app = context.applicationContext
    visible = true
    worker.execute {
      val panel = try {
        val current = child?.takeIf { it.process.running() } ?: start(app).also { started ->
          child = started
          worker.schedule({ observe(app, started) }, 0, TimeUnit.MILLISECONDS)
        }
        control(current, "resume", "POST")
        current.panel
      } catch (error: Exception) {
        android.util.Log.e("EntropyPhone", "Cannot start local controller", error)
        if (child?.process?.running() != true) stop(app)
        null
      }
      ui.post { callback(panel) }
    }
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

  private fun observe(context: Context, running: Running) {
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
    } catch (_: Exception) {
      // Do not stop a running controller on a failed status request.
    }
    worker.schedule({ observe(context, running) }, 250, TimeUnit.MILLISECONDS)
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

  private fun start(context: Context): Running {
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
    val panel = File(context.filesDir, "panel-${BuildConfig.VERSION_CODE}")
    extract(context, "entropy-panel", panel)
    // The new bundle is on disk; retire panels left by obsolete versions.
    retireObsoletePanels(context.filesDir, panel.name)
    val state = File(context.filesDir, "controller").apply { mkdirs() }
    val scratch = File(state, "scratch").apply { mkdirs() }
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
    val readiness = java.util.concurrent.CompletableFuture<URI>()
    Thread {
      var address: URI? = null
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
      throw error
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
