package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Deterministic regressions for the retained-results freshness cue (4.08). */
class PairingUiTest {
  @Test
  fun failedProbeRetainsRowsAndShowsFreshnessCue() {
    val state = PairingUi.state(messageRes = 0, clearEntries = false, rowCount = 2)
    assertFalse("retained rows must not be wiped", state.rebuildList)
    assertTrue("retained rows must be marked stale", state.showStaleHint)
    assertFalse("no status message on a retained list", state.showMessage)
  }

  @Test
  fun retainedButEmptyListGetsNoHint() {
    val state = PairingUi.state(messageRes = 0, clearEntries = false, rowCount = 0)
    assertFalse(state.rebuildList)
    assertFalse("a hint for no results must not appear", state.showStaleHint)
  }

  @Test
  fun normalClearRebuildsAndHidesHint() {
    val state = PairingUi.state(messageRes = 0, clearEntries = true, rowCount = 5)
    assertTrue(state.rebuildList)
    assertFalse(state.showStaleHint)
  }

  @Test
  fun statusMessageStillWins() {
    val state = PairingUi.state(messageRes = R_stub_search_failed, clearEntries = true, rowCount = 3)
    assertTrue(state.showMessage)
    assertEquals(R_stub_search_failed, state.messageRes)
    assertFalse(state.showStaleHint)
  }

  private companion object {
    // Any non-zero resource id stands in for a real string resource.
    const val R_stub_search_failed = 1
  }
}