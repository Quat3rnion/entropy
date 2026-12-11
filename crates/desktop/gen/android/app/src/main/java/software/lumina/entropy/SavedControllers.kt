package software.lumina.entropy

import android.content.SharedPreferences
import org.json.JSONArray
import org.json.JSONObject

/**
 * A controller this phone remembers. [origin] is the full base URL that probed
 * successfully (`scheme://host[:port][/path]`); it is the unique key and the key for the
 * once-per-origin unencrypted confirmation. [label] is a user-editable display name.
 * [scheme] and [encrypted] are derived from [origin], never stored separately.
 */
data class SavedController(
  val origin: String,
  val label: String,
  val lastUsed: Long,
  val confirmedUnencrypted: Boolean,
) {
  val scheme: String get() = origin.substringBefore("://", "")
  val encrypted: Boolean get() = scheme == "https"
}

/**
 * The saved controllers list plus its persistence. The list operations are pure functions over
 * a [SavedController] list so they can be unit tested; only [load], [store] and
 * [migrateIfNeeded] touch Android or JSON.
 */
object SavedControllers {
  private const val KEY = "saved-controllers"
  private const val LEGACY_URL_KEY = "url"
  const val MAX = 8

  /** Insert or replace by origin, move to the front, and cap the list. */
  fun upsert(list: MutableList<SavedController>, controller: SavedController): MutableList<SavedController> {
    list.removeAll { it.origin == controller.origin }
    list.add(0, controller)
    while (list.size > MAX) list.removeAt(list.lastIndex)
    return list
  }

  fun remove(list: MutableList<SavedController>, origin: String): MutableList<SavedController> {
    list.removeAll { it.origin == origin }
    return list
  }

  fun rename(list: MutableList<SavedController>, origin: String, label: String): MutableList<SavedController> {
    val index = list.indexOfFirst { it.origin == origin }
    if (index >= 0) list[index] = list[index].copy(label = label)
    return list
  }

  /** Record a use: set [now] as lastUsed and move the controller to the front. */
  fun touch(list: MutableList<SavedController>, origin: String, now: Long): MutableList<SavedController> {
    val index = list.indexOfFirst { it.origin == origin }
    if (index >= 0) list.add(0, list.removeAt(index).copy(lastUsed = now))
    return list
  }

  fun setConfirmedUnencrypted(
    list: MutableList<SavedController>,
    origin: String,
    confirmed: Boolean,
  ): MutableList<SavedController> {
    val index = list.indexOfFirst { it.origin == origin }
    if (index >= 0) list[index] = list[index].copy(confirmedUnencrypted = confirmed)
    return list
  }

  fun isConfirmedUnencrypted(list: List<SavedController>, origin: String): Boolean {
    val authority = origin.removePrefix("http://").substringBefore('/')
    return origin.startsWith("http://") && list.any {
      it.confirmedUnencrypted && it.origin.startsWith("http://") &&
        it.origin.removePrefix("http://").substringBefore('/') == authority
    }
  }

  /**
   * Add a legacy single-URL preference to the list once. An invalid or already-present URL is
   * ignored. An HTTPS legacy URL counts as confirmed (it never needs the unencrypted prompt).
   */
  fun migrate(
    list: MutableList<SavedController>,
    legacyUrl: String?,
    now: Long,
  ): MutableList<SavedController> {
    if (legacyUrl == null) return list
    val address = parseControllerAddress(legacyUrl) ?: return list
    val base = address.baseString() ?: return list
    if (list.any { it.origin == base }) return list
    list.add(
      SavedController(
        origin = base,
        label = address.host,
        lastUsed = now,
        confirmedUnencrypted = address.encryptedByDefault(),
      )
    )
    return list
  }

  /** Migrate the legacy `url` preference exactly once, before any saved list exists. */
  fun migrateIfNeeded(prefs: SharedPreferences, now: Long) {
    if (prefs.contains(KEY)) return
    val legacy = prefs.getString(LEGACY_URL_KEY, null) ?: return
    val list = mutableListOf<SavedController>()
    migrate(list, legacy, now)
    if (list.isNotEmpty()) {
      prefs.edit().putString(LEGACY_URL_KEY, list.first().origin).apply()
      store(prefs, list)
    }
  }

  fun load(prefs: SharedPreferences): MutableList<SavedController> {
    val raw = prefs.getString(KEY, null) ?: return mutableListOf()
    val out = mutableListOf<SavedController>()
    runCatching {
      val array = JSONArray(raw)
      for (i in 0 until array.length()) {
        val item = array.optJSONObject(i) ?: continue
        val origin = item.optString("origin")
        if (origin.isEmpty()) continue
        out.add(
          SavedController(
            origin = origin,
            label = item.optString("label", origin).ifEmpty { origin },
            lastUsed = item.optLong("lastUsed", 0L),
            confirmedUnencrypted = item.optBoolean("confirmedUnencrypted", false),
          )
        )
      }
    }
    return out
  }

  fun store(prefs: SharedPreferences, list: List<SavedController>) {
    val array = JSONArray()
    for (controller in list) {
      array.put(
        JSONObject()
          .put("origin", controller.origin)
          .put("label", controller.label)
          .put("lastUsed", controller.lastUsed)
          .put("confirmedUnencrypted", controller.confirmedUnencrypted)
      )
    }
    prefs.edit().putString(KEY, array.toString()).apply()
  }
}
