package software.lumina.entropy

internal object FirebaseTransport {
  const val available = false
  fun token(result: (String?) -> Unit) = result(null)
}

// Disabled in the manifest for builds without the Firebase Android client config.
class EntropyMessaging : android.app.Service() {
  override fun onBind(intent: android.content.Intent?) = null
}
