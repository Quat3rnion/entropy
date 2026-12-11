package software.lumina.entropy

import android.app.Activity
import android.app.Dialog
import android.widget.LinearLayout
import android.widget.TextView
import com.google.zxing.BarcodeFormat
import com.journeyapps.barcodescanner.CameraPreview
import com.journeyapps.barcodescanner.DecoratedBarcodeView
import com.journeyapps.barcodescanner.DefaultDecoderFactory

/** Embedded preview only: no exported scan request, image file or external intent. */
internal fun pairingScanner(activity: Activity, screen: ConnectScreen): Dialog {
  val preview = DecoratedBarcodeView(activity)
  preview.decoderFactory = DefaultDecoderFactory(listOf(BarcodeFormat.QR_CODE))
  val dialog = Dialog(activity)
  dialog.requestWindowFeature(android.view.Window.FEATURE_NO_TITLE)
  val body = LinearLayout(activity).apply {
    orientation = LinearLayout.VERTICAL
    setBackgroundResource(R.color.entropy_surface)
  }
  val pad = SetupUi.dp(activity, 16)
  body.addView(TextView(activity).apply {
    setText(R.string.scan_hint)
    setTextColor(SetupUi.color(activity, R.color.entropy_text))
    textSize = 16f
    setPadding(pad, pad, pad, pad)
    accessibilityLiveRegion = android.view.View.ACCESSIBILITY_LIVE_REGION_POLITE
  })
  body.addView(preview, LinearLayout.LayoutParams(-1, 0, 1f))
  body.addView(secondaryButton(activity, android.R.string.cancel) { dialog.dismiss() },
    LinearLayout.LayoutParams(-1, -2).apply { setMargins(pad, pad, pad, pad) })
  dialog.setContentView(body)
  preview.statusView.visibility = android.view.View.GONE
  preview.barcodeView.addStateListener(object : CameraPreview.StateListener {
    override fun previewSized() {}
    override fun previewStarted() {}
    override fun previewStopped() {}
    override fun cameraClosed() {}
    override fun cameraError(error: Exception) {
      if (!dialog.isShowing) return
      dialog.dismiss()
      screen.pairingState(R.string.scan_failed)
    }
  })
  dialog.setOnDismissListener { preview.pause() }
  dialog.setOnShowListener {
    if (!dialog.isShowing) return@setOnShowListener
    dialog.window?.setLayout(-1, -1)
    preview.decodeSingle { result ->
      if (!dialog.isShowing) return@decodeSingle
      dialog.dismiss()
      val url = pairingUrl(result.text)
      if (url == null) screen.pairingState(R.string.scan_invalid) else screen.checkCandidate(url)
    }
    preview.resume()
  }
  return dialog
}
