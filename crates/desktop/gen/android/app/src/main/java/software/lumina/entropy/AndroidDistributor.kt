package software.lumina.entropy

import android.app.BroadcastOptions
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.os.Build
import java.util.UUID
import java.util.concurrent.Executors

/** Endpoint-only distributor profile. The client never opens the endpoint URL. */
internal object AndroidDistributor {
  private const val PREFIX = "org.unifiedpush.android.distributor."
  fun choices(context: Context): List<Pair<String,String>> =
    context.packageManager.queryBroadcastReceivers(Intent(PREFIX+"REGISTER"),0)
      .filter { it.activityInfo.exported }.map {
        val pkg = it.activityInfo.packageName
        "UnifiedPush, raw JSON (${it.loadLabel(context.packageManager)}: $pkg)" to pkg
      }.distinctBy { it.second }

  private fun send(context: Context,pkg: String,verb: String,token: String,id: String? = null) {
    val intent = Intent(PREFIX+verb).setPackage(pkg).putExtra("token",token)
    if (id != null) intent.putExtra("id",id)
    if (Build.VERSION.SDK_INT >= 34) {
      context.sendBroadcast(intent,null,BroadcastOptions.makeBasic().setShareIdentityEnabled(true).toBundle())
    } else {
      val pi = PendingIntent.getBroadcast(context,0,Intent().setPackage("org.unifiedpush.dummy_app"),PendingIntent.FLAG_IMMUTABLE)
      context.sendBroadcast(intent.putExtra("pi",pi).putExtra("application",context.packageName))
    }
  }
  fun register(ctx: Context,prefs: SharedPreferences,pkg: String) {
    require(choices(ctx).any { it.second == pkg })
    val token = UUID.randomUUID().toString()
    check(prefs.edit().putString("distributor",pkg).putString("connection",token).commit())
    send(ctx,pkg,"REGISTER",token)
  }
  fun unregister(ctx: Context,prefs: SharedPreferences) {
    val pkg = prefs.getString("distributor",null) ?: return
    val token = prefs.getString("connection",null) ?: return
    runCatching { send(ctx,pkg,"UNREGISTER",token) }
  }
  fun ack(ctx: Context,pkg: String,token: String,id: String?) {
    if (!id.isNullOrEmpty() && id.length <= 100) send(ctx,pkg,"MESSAGE_ACK",token,id)
  }
}

class EntropyDistributorReceiver : BroadcastReceiver() {
  companion object { private val worker = Executors.newSingleThreadExecutor() }
  override fun onReceive(context: Context,intent: Intent) {
    val app = context.applicationContext
    val prefs = app.getSharedPreferences("push-install",Context.MODE_PRIVATE)
    val pkg = prefs.getString("distributor",null) ?: return
    val token = intent.getStringExtra("token") ?: return
    if (token != prefs.getString("connection",null)) return
    val result = goAsync()
    worker.execute {
      try {
        val push = AndroidPush.get(app)
        when (intent.action?.removePrefix("org.unifiedpush.android.connector.")) {
          "NEW_ENDPOINT" -> intent.getStringExtra("endpoint")?.let { push.distributorAddress(token,it) }
          "MESSAGE" -> {
            val bytes = intent.getByteArrayExtra("bytesMessage") ?: return@execute
            if (bytes.size !in 1..4096) return@execute
            val values = ProbeJson.parse(String(bytes,Charsets.UTF_8)) ?: return@execute
            if (values.values.any { it !is ProbeText }) return@execute
            push.distributorMessage(token,values.mapValues { (it.value as ProbeText).text })
          }
          "REGISTRATION_FAILED","UNREGISTERED" -> push.distributorGone(token)
          else -> return@execute
        }
        AndroidDistributor.ack(app,pkg,token,intent.getStringExtra("id"))
      } finally { result.finish() }
    }
  }
}
