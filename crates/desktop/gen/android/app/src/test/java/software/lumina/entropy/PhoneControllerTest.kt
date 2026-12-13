package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Test
import java.io.IOException
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeoutException

/** The startup screen can only explain and recover from failures it classifies. */
class PhoneControllerTest {
  @Test
  fun classifiesAReadinessTimeoutAsTimeout() {
    assertEquals(StartupFailure.Timeout, startupFailureFor(TimeoutException()))
  }

  @Test
  fun classifiesAnEarlyChildExitAsExited() {
    val exited = ExecutionException(IllegalStateException("Local controller exited."))
    assertEquals(StartupFailure.Exited, startupFailureFor(exited))
  }

  @Test
  fun classifiesBundleAndLaunchFailuresAsBundle() {
    assertEquals(StartupFailure.Bundle, startupFailureFor(IOException("assets missing: entropy-panel")))
    assertEquals(StartupFailure.Bundle, startupFailureFor(IOException("Cannot run program libentropy_controller.so")))
    assertEquals(StartupFailure.Bundle, startupFailureFor(IllegalStateException("other")))
  }

  @Test
  fun wrappedTimeoutsAreNotMisreadAsExits() {
    // Only the readiness future reports an exit; a timeout must not become one.
    assertEquals(StartupFailure.Timeout, startupFailureFor(TimeoutException()))
    assertEquals(StartupFailure.Exited, startupFailureFor(ExecutionException(IllegalStateException("x"))))
  }
}