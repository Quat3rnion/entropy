package software.lumina.entropy

/**
 * 4.06: what the app may do about the notification permission, decided from plain facts so it is testable.
 * The UI explains before it asks, and once a prompt cannot succeed (denied, or blocked in system settings)
 * it offers the OS settings screen instead.
 */
internal object NotificationConsent {
  enum class Action {
    /** Granted, or this Android version has no runtime prompt and nothing is blocked: nothing to do. */
    NONE,

    /** A version with a runtime prompt that was never asked: explain, then ask. */
    ASK,

    /** Denied or blocked in system settings: a prompt cannot succeed; offer the OS settings screen. */
    OPEN_SETTINGS,
  }

  /**
   * [runtimePermission] tells whether this Android version has the POST_NOTIFICATIONS prompt.
   * [granted] is its prompt state (always true where there is no prompt), [askedBefore] whether the app
   * already showed the prompt, and [notificationsEnabled] the system switch for this app's notifications.
   */
  fun decide(runtimePermission: Boolean, granted: Boolean, askedBefore: Boolean, notificationsEnabled: Boolean): Action = when {
    runtimePermission && !granted -> if (askedBefore) Action.OPEN_SETTINGS else Action.ASK
    !notificationsEnabled -> Action.OPEN_SETTINGS
    else -> Action.NONE
  }
}
