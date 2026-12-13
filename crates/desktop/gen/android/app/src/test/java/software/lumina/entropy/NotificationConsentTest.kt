package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Test

class NotificationConsentTest {
  private fun decide(runtime: Boolean = true, granted: Boolean = true, asked: Boolean = false, enabled: Boolean = true) =
    NotificationConsent.decide(runtime, granted, asked, enabled)

  @Test
  fun aGrantedPermissionOrAPromptlessVersionDoesNothing() {
    assertEquals(NotificationConsent.Action.NONE, decide())
    assertEquals(NotificationConsent.Action.NONE, decide(runtime = false, enabled = true))
  }

  @Test
  fun theFirstPromptComesOnlyAfterTheExplanation() {
    assertEquals(NotificationConsent.Action.ASK, decide(granted = false, asked = false))
  }

  @Test
  fun aDeniedPermissionOffersSettingsInsteadOfAnotherPrompt() {
    assertEquals(NotificationConsent.Action.OPEN_SETTINGS, decide(granted = false, asked = true))
  }

  @Test
  fun aSystemBlockOffersSettingsEvenWhenGranted() {
    assertEquals(NotificationConsent.Action.OPEN_SETTINGS, decide(enabled = false))
    assertEquals(NotificationConsent.Action.OPEN_SETTINGS, decide(runtime = false, enabled = false))
    assertEquals(NotificationConsent.Action.OPEN_SETTINGS, decide(granted = false, asked = true, enabled = false))
  }
}
