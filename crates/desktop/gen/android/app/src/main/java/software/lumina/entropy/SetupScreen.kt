package software.lumina.entropy

import android.content.Context
import android.view.View
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.core.content.ContextCompat
import kotlin.math.roundToInt

internal object SetupUi {
  fun dp(context: Context, value: Int): Int = (value * context.resources.displayMetrics.density).roundToInt()
  fun color(context: Context, res: Int): Int = ContextCompat.getColor(context, res)
}

/** A full-height scrollable column painted with the app background; child 0 is the content. */
internal fun scrollableColumn(context: Context): ScrollView {
  val bg = SetupUi.color(context, R.color.entropy_bg)
  val scroll = ScrollView(context)
  val column = LinearLayout(context).apply {
    orientation = LinearLayout.VERTICAL
    setBackgroundColor(bg)
  }
  scroll.addView(column, android.widget.FrameLayout.LayoutParams(-1, -2))
  scroll.setBackgroundColor(bg)
  return scroll
}

/** Actions the connect screen asks the hosting activity to perform. */
internal interface ConnectActions {
  fun onScan()
  fun onFindNearby()
  fun onCheckAddress(address: String)
  fun onConnect()
  fun onSwitchToSaved(entry: SavedController)
  fun onRenameSaved(entry: SavedController)
  fun onRemoveSaved(entry: SavedController)
  fun onBackToOnboarding()
}

/** The full-screen onboarding welcome with its two mode cards. */
internal object OnboardingScreen {
  fun build(context: Context, onPhone: () -> Unit, onConnect: () -> Unit, back: (() -> Unit)?): View {
    val root = scrollableColumn(context)
    val content = root.getChildAt(0) as LinearLayout
    val pad = SetupUi.dp(context, 24)
    content.setPadding(pad, pad, pad, pad)
    root.isFillViewport = true
    content.gravity = android.view.Gravity.CENTER_VERTICAL
    if (back != null) content.addView(secondaryButton(context, R.string.connect_back, back))
    val size = SetupUi.dp(context, 64)
    content.addView(android.widget.ImageView(context).apply {
      setImageResource(R.mipmap.ic_launcher)
      importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }, LinearLayout.LayoutParams(size, size).apply { bottomMargin = pad })

    content.addView(
      TextView(context).apply {
        setText(R.string.onboarding_title)
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 30f)
        setTextColor(SetupUi.color(context, R.color.entropy_text))
        typeface = android.graphics.Typeface.DEFAULT_BOLD
        androidx.core.view.ViewCompat.setAccessibilityHeading(this, true)
      },
      LinearLayout.LayoutParams(-1, -2),
    )
    content.addView(
      TextView(context).apply {
        setText(R.string.onboarding_subtitle)
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 15f)
        setTextColor(SetupUi.color(context, R.color.entropy_text2))
      },
      LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 8) },
    )
    content.addView(
      modeCard(context, R.string.mode_phone_title, R.string.mode_phone_desc, onPhone),
      LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 24) },
    )
    content.addView(
      modeCard(context, R.string.mode_connect_title, R.string.mode_connect_desc, onConnect),
      LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 12) },
    )
    return root
  }

  private fun modeCard(context: Context, titleRes: Int, descRes: Int, onClick: () -> Unit): View {
    val title = context.getString(titleRes)
    val desc = context.getString(descRes)
    val card = LinearLayout(context).apply {
      orientation = LinearLayout.VERTICAL
      setBackgroundResource(R.drawable.setup_card)
      isClickable = true
      isFocusable = true
      contentDescription = "$title. $desc"
      val pad = SetupUi.dp(context, 16)
      setPadding(pad, pad, pad, pad)
      minimumHeight = SetupUi.dp(context, 76)
      setOnClickListener { onClick() }
    }
    card.addView(
      TextView(context).apply {
        text = title
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 17f)
        setTextColor(SetupUi.color(context, R.color.entropy_accent))
        typeface = android.graphics.Typeface.DEFAULT_BOLD
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
      },
      LinearLayout.LayoutParams(-1, -2),
    )
    card.addView(
      TextView(context).apply {
        text = desc
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 14f)
        setTextColor(SetupUi.color(context, R.color.entropy_text2))
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
      },
      LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 4) },
    )
    return card
  }
}
