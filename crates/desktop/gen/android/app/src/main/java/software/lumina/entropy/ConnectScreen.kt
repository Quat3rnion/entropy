package software.lumina.entropy

import android.content.Context
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.view.Gravity
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView

/** Pure decision for the pairing/results area, so the retained-results rule
 *  is testable on the JVM without an Android UI. */
internal object PairingUi {
  data class State(
    val showMessage: Boolean,
    val messageRes: Int,
    val rebuildList: Boolean,
    val showStaleHint: Boolean,
  )

  fun state(messageRes: Int, clearEntries: Boolean, rowCount: Int): State = State(
    showMessage = messageRes != 0,
    messageRes = messageRes,
    rebuildList = clearEntries,
    // Retained rows are no longer live: mark them stale, but never hint at an empty list.
    showStaleHint = !clearEntries && rowCount > 0,
  )
}

/** The connect screen: an address field with a live probe, and the saved controllers list. */
internal class ConnectScreen(private val context: Context, private val actions: ConnectActions) {
  private val addressField: EditText
  private val connectButton: Button
  private val resultPanel: LinearLayout
  private val savedList: LinearLayout
  private val errorText = TextView(context)
  private val checkButton = secondaryButton(context, R.string.connect_check) { check() }
  private val nearbyButton = secondaryButton(context, R.string.find_nearby) { actions.onFindNearby() }
  private val nearbyList = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
  private val pairingStatus = label(context, R.string.search_active).apply {
    accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    visibility = View.GONE
  }
  private val freshnessHint = label(context, R.string.pairing_stale).apply {
    accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    visibility = View.GONE
  }

  private fun check() {
    androidx.core.view.ViewCompat.getWindowInsetsController(view)?.hide(androidx.core.view.WindowInsetsCompat.Type.ime())
    actions.onCheckAddress(addressText)
  }

  val view: View

  init {
    val root = scrollableColumn(context)
    val content = root.getChildAt(0) as LinearLayout
    val pad = SetupUi.dp(context, 20)
    content.setPadding(pad, pad, pad, pad)

    content.addView(
      secondaryButton(context, R.string.connect_back) { actions.onBackToOnboarding() },
      LinearLayout.LayoutParams(-2, -2),
    )
    content.addView(
      heading(context, R.string.connect_title),
      LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 16) },
    )
    val methods = LinearLayout(context)
    val stacked = context.resources.configuration.run { screenWidthDp < 360 || fontScale > 1.5f }
    if (stacked) methods.orientation = LinearLayout.VERTICAL
    val gap = SetupUi.dp(context, 8)
    fun methodSize() = if (stacked) LinearLayout.LayoutParams(-1, -2) else LinearLayout.LayoutParams(0, -2, 1f)
    methods.addView(secondaryButton(context, R.string.scan_code) { actions.onScan() }, methodSize().apply {
      if (stacked) bottomMargin = gap else marginEnd = gap
    })
    methods.addView(nearbyButton, methodSize())
    content.addView(methods, LinearLayout.LayoutParams(-1, -2).apply { topMargin = 2 * gap })
    content.addView(pairingStatus, LinearLayout.LayoutParams(-1, -2).apply { topMargin = gap })
    content.addView(freshnessHint, LinearLayout.LayoutParams(-1, -2).apply { topMargin = gap })
    content.addView(nearbyList, LinearLayout.LayoutParams(-1, -2))
    content.addView(
      label(context, R.string.connect_address_label),
      LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 16) },
    )

    addressField = EditText(context).apply {
      hint = context.getString(R.string.connect_address_hint)
      inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
      setBackgroundResource(R.drawable.setup_field)
      setTextColor(SetupUi.color(context, R.color.entropy_text))
      setHintTextColor(SetupUi.color(context, R.color.entropy_muted))
      setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16f)
      contentDescription = context.getString(R.string.connect_address_label)
      isSingleLine = true
      imeOptions = android.view.inputmethod.EditorInfo.IME_ACTION_GO
      setOnEditorActionListener { _, _, _ -> checkButton.performClick(); true }
      val fieldPad = SetupUi.dp(context, 12)
      setPadding(fieldPad, fieldPad, fieldPad, fieldPad)
      addTextChangedListener(object : TextWatcher {
        override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
        override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
        override fun afterTextChanged(s: Editable?) {
          // Any edit invalidates a previous result; the user must check again.
          errorText.text = ""
          errorText.visibility = View.GONE
          renderChecking(cleared = true)
        }
      })
    }
    content.addView(addressField, LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 6) })

    content.addView(label(context, R.string.connect_help), LinearLayout.LayoutParams(-1, -2).apply { topMargin = SetupUi.dp(context, 6) })
    errorText.apply {
      accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
      setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 14f)
      setTextColor(SetupUi.color(context, R.color.entropy_bad))
      visibility = View.GONE
    }
    content.addView(errorText, LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 6) })

    checkButton.isEnabled = false
    checkButton.alpha = 0.5f
    content.addView(checkButton, LinearLayout.LayoutParams(-1, -2).apply { topMargin = SetupUi.dp(context, 12) })
    connectButton = primaryButton(context, R.string.connect_connect) { actions.onConnect() }
    setConnectEnabled(false)

    resultPanel = panel(context).apply { visibility = View.GONE }
    resultPanel.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    content.addView(resultPanel, LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 12) })
    content.addView(connectButton, LinearLayout.LayoutParams(-1, -2).apply { topMargin = SetupUi.dp(context, 12) })

    content.addView(
      heading(context, R.string.saved_title),
      LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 24) },
    )
    savedList = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
    content.addView(savedList, LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 8) })

    view = root
  }

  val addressText: String get() = addressField.text.toString()

  fun checkCandidate(url: String) {
    addressField.setText(url)
    check()
    view.post { view.scrollTo(0, 0) }
  }

  fun pairingState(message: Int = 0, searching: Boolean = false,
                    entries: List<NearbyController> = emptyList(), clearEntries: Boolean = true) {
    nearbyButton.setText(if (searching) R.string.stop_search else R.string.find_nearby)
    val state = PairingUi.state(message, clearEntries, nearbyList.childCount)
    pairingStatus.visibility = if (state.showMessage) View.VISIBLE else View.GONE
    if (state.showMessage) pairingStatus.setText(state.messageRes)
    if (state.rebuildList) {
      nearbyList.removeAllViews()
      for (entry in entries) {
        val button = secondaryButton(context, R.string.connect_check) { checkCandidate(entry.url) }
        // Keep an insecure discovery unmistakable in the list itself, using the
        // existing localized warning resource.
        val shown = entry.url +
          if (entry.url.startsWith("http://")) "  " + context.getString(R.string.probe_not_encrypted) else ""
        button.text = context.getString(R.string.nearby_row, entry.name, shown)
        button.gravity = Gravity.START or Gravity.CENTER_VERTICAL
        button.isSingleLine = false
        val pad = SetupUi.dp(context, 12)
        button.setPadding(pad, pad, pad, pad)
        nearbyList.addView(button, LinearLayout.LayoutParams(-1, -2).apply { topMargin = SetupUi.dp(context, 8) })
      }
      freshnessHint.visibility = View.GONE
    } else {
      // Retained rows from an earlier search: show the staleness cue only when
      // there are rows to mark, and never fabricate a hint for an empty list.
      freshnessHint.visibility = if (state.showStaleHint) View.VISIBLE else View.GONE
    }
  }

  fun showAddressError(message: String) {
    errorText.text = message
    errorText.visibility = if (message.isEmpty()) View.GONE else View.VISIBLE
  }

  fun renderChecking(cleared: Boolean = false) {
    checkButton.isEnabled = cleared && addressText.isNotBlank()
    checkButton.alpha = if (checkButton.isEnabled) 1f else 0.5f
    resultPanel.removeAllViews()
    resultPanel.visibility = if (cleared) View.GONE else View.VISIBLE
    setConnectEnabled(false)
    if (!cleared) resultPanel.addView(resultLine(context.getString(R.string.probe_checking), R.color.entropy_text2))
  }

  fun renderResult(result: ProbeResult) {
    checkButton.isEnabled = true
    checkButton.alpha = 1f
    resultPanel.removeAllViews()
    resultPanel.visibility = View.VISIBLE
    var reachable = false
    when (result) {
      is ProbeResult.Reachable -> {
        reachable = true
        resultPanel.addView(resultLine(context.getString(R.string.probe_reachable), R.color.entropy_ok, bold = true))
        resultPanel.addView(resultLine(result.base, R.color.entropy_text))
        resultPanel.addView(
          resultLine("${context.getString(R.string.probe_version)}: ${result.version ?: context.getString(R.string.probe_version_unknown)}", R.color.entropy_text2)
        )
        resultPanel.addView(
          resultLine(
            if (result.encrypted) context.getString(R.string.probe_encrypted) else context.getString(R.string.probe_not_encrypted),
            if (result.encrypted) R.color.entropy_ok else R.color.entropy_warn
          )
        )
        val signIn = when (result.signInNeeded) {
          true -> context.getString(R.string.probe_signin_needed)
          false -> context.getString(R.string.probe_signin_not_needed)
          null -> context.getString(R.string.probe_signin_unknown)
        }
        resultPanel.addView(resultLine(signIn, R.color.entropy_text2))
      }
      is ProbeResult.NotEntropy -> resultPanel.addView(resultLine(context.getString(R.string.err_not_entropy), R.color.entropy_bad))
      is ProbeResult.NoPanel -> resultPanel.addView(resultLine(context.getString(R.string.err_no_panel), R.color.entropy_bad))
      is ProbeResult.Failed -> resultPanel.addView(resultLine(describeFailure(result), R.color.entropy_bad))
    }
    setConnectEnabled(reachable)
  }

  fun renderSaved(controllers: List<SavedController>, currentOrigin: String?) {
    savedList.removeAllViews()
    if (controllers.isEmpty()) {
      savedList.addView(resultLine(context.getString(R.string.saved_empty), R.color.entropy_muted))
      return
    }
    for (controller in controllers) {
      savedList.addView(
        savedRow(context, controller, controller.origin == currentOrigin),
        LinearLayout.LayoutParams(-1, -2).also { it.topMargin = SetupUi.dp(context, 8) }
      )
    }
  }

  private fun setConnectEnabled(enabled: Boolean) {
    connectButton.isEnabled = enabled
    connectButton.visibility = if (enabled) View.VISIBLE else View.GONE
  }

  private fun savedRow(context: Context, controller: SavedController, current: Boolean): View {
    val row = LinearLayout(context).apply {
      orientation = LinearLayout.VERTICAL
      setBackgroundResource(if (current) R.drawable.setup_card else R.drawable.setup_panel)
      val pad = SetupUi.dp(context, 12)
      setPadding(pad, pad, pad, pad)
    }
    val textColumn = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
    textColumn.addView(
      TextView(context).apply {
        text = controller.label
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 15f)
        setTextColor(SetupUi.color(context, R.color.entropy_text))
        typeface = android.graphics.Typeface.DEFAULT_BOLD
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
      },
      LinearLayout.LayoutParams(-1, -2)
    )
    textColumn.addView(
      TextView(context).apply {
        text = controller.origin +
          if (controller.encrypted) "" else "  " + context.getString(R.string.probe_not_encrypted)
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 13f)
        setTextColor(SetupUi.color(context, if (controller.encrypted) R.color.entropy_text2 else R.color.entropy_warn))
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
      },
      LinearLayout.LayoutParams(-1, -2)
    )
    textColumn.isFocusable = true
    textColumn.minimumHeight = SetupUi.dp(context, 48)
    // Visible press and focus cues for the switch target (D-pad/keyboard).
    textColumn.setBackgroundResource(R.drawable.setup_row)
    textColumn.contentDescription = "${context.getString(R.string.menu_switch)}: ${controller.label}, ${controller.origin}, " +
      context.getString(if (controller.encrypted) R.string.probe_encrypted else R.string.probe_not_encrypted)
    textColumn.setOnClickListener { actions.onSwitchToSaved(controller) }
    row.addView(textColumn)
    val controls = LinearLayout(context)
    val rename = textButton(context, R.string.saved_rename) { actions.onRenameSaved(controller) }
    // Name the action's target so a screen reader never guesses which row it serves.
    rename.contentDescription = "${context.getString(R.string.saved_rename)} ${controller.label}"
    controls.addView(rename, LinearLayout.LayoutParams(0,-2,1f))
    val remove = textButton(context, R.string.saved_remove) { actions.onRemoveSaved(controller) }
    remove.contentDescription = "${context.getString(R.string.saved_remove)} ${controller.label}"
    remove.setTextColor(SetupUi.color(context, R.color.entropy_bad))
    controls.addView(remove, LinearLayout.LayoutParams(0,-2,1f))
    row.addView(controls)
    return row
  }

  private fun resultLine(text: String, colorRes: Int, bold: Boolean = false): TextView = TextView(context).apply {
    this.text = text
    setLineSpacing(0f, 1.15f)
    setPadding(0, SetupUi.dp(context, 2), 0, SetupUi.dp(context, 2))
    setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 14f)
    setTextColor(SetupUi.color(context, colorRes))
    if (bold) typeface = android.graphics.Typeface.DEFAULT_BOLD
  }

  private fun describeFailure(failure: ProbeResult.Failed): String {
    val res = when (failure.kind) {
      FailureKind.Dns -> R.string.err_dns
      FailureKind.Refused -> R.string.err_refused
      FailureKind.Timeout -> R.string.err_timeout
      FailureKind.Tls -> R.string.err_tls
      FailureKind.Network -> R.string.err_network
    }
    val base = context.getString(res)
    return if (failure.kind == FailureKind.Tls && !failure.reason.isNullOrBlank()) "$base (${failure.reason})" else base
  }
}

private fun heading(context: Context, res: Int): TextView = TextView(context).apply {
  setText(res)
  setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 20f)
  setTextColor(SetupUi.color(context, R.color.entropy_text))
  typeface = android.graphics.Typeface.DEFAULT_BOLD
}

private fun label(context: Context, res: Int): TextView = TextView(context).apply {
  setText(res)
  setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 14f)
  setTextColor(SetupUi.color(context, R.color.entropy_text2))
}

private fun panel(context: Context): LinearLayout = LinearLayout(context).apply {
  orientation = LinearLayout.VERTICAL
  setBackgroundResource(R.drawable.setup_panel)
  val pad = SetupUi.dp(context, 12)
  setPadding(pad, pad, pad, pad)
}

internal fun primaryButton(context: Context, res: Int, onClick: () -> Unit): Button =
  actionButton(context, res, R.drawable.setup_button_primary, R.color.entropy_on_accent, onClick)

internal fun secondaryButton(context: Context, res: Int, onClick: () -> Unit): Button =
  actionButton(context, res, R.drawable.setup_button_secondary, R.color.entropy_text, onClick)

private fun actionButton(context: Context, res: Int, backgroundRes: Int, textColorRes: Int, onClick: () -> Unit): Button =
  Button(context).apply {
    setText(res)
    setBackgroundResource(backgroundRes)
    setTextColor(SetupUi.color(context, textColorRes))
    isAllCaps = false
    val pad = SetupUi.dp(context, 14)
    setPadding(pad, 0, pad, 0)
    minimumHeight = SetupUi.dp(context, 48)
    setOnClickListener { onClick() }
  }

private fun textButton(context: Context, res: Int, onClick: () -> Unit): Button = Button(context).apply {
  setText(res)
  setBackgroundResource(android.R.drawable.list_selector_background)
  setTextColor(SetupUi.color(context, R.color.entropy_accent))
  isAllCaps = false
  minWidth = 0
  minimumWidth = SetupUi.dp(context, 44)
  val pad = SetupUi.dp(context, 4)
  setPadding(pad, pad, pad, pad)
  setOnClickListener { onClick() }
}
