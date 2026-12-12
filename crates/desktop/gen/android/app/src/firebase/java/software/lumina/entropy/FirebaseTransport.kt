package software.lumina.entropy

import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

internal object FirebaseTransport {
  const val available = true
  fun token(result: (String?) -> Unit) {
    FirebaseMessaging.getInstance().token.addOnCompleteListener { result(if (it.isSuccessful) it.result else null) }
  }
}

class EntropyMessaging : FirebaseMessagingService() {
  override fun onMessageReceived(message: RemoteMessage) {
    AndroidPush.get(this).message("fcm", message.data)
  }
  override fun onNewToken(token: String) {
    AndroidPush.get(this).rotated("fcm", token)
  }
}
