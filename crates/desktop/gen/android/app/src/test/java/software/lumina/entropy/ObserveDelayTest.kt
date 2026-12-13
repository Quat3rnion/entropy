package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Idle status polling must back off without ever hiding a failure. */
class ObserveDelayTest {
  @Test fun theFirstPollAndAnyActiveStateStayFast() {
    assertEquals(250L, observeDelayMs(0))
    assertEquals(250L, observeDelayMs(-1))
  }

  @Test fun idlePollsBackOffGeometricallyUpToTheCeiling() {
    assertEquals(500L, observeDelayMs(1))
    assertEquals(1000L, observeDelayMs(2))
    assertEquals(2000L, observeDelayMs(3))
    assertEquals(2000L, observeDelayMs(4))
    assertEquals(2000L, observeDelayMs(1000))
  }

  @Test fun theCeilingIsNeverExceeded() {
    var previous = observeDelayMs(0)
    for (streak in 1..64) {
      val delay = observeDelayMs(streak)
      assertTrue("delay must not shrink while idle", delay >= previous)
      assertTrue("delay must stay bounded", delay <= IDLE_POLL_CEILING_MS)
      previous = delay
    }
  }
}