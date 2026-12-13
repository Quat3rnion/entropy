package software.lumina.entropy

import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.io.OutputStream

/** Deterministic ownership regressions for the startup attempt race windows. */
class StartupAttemptTest {
  private class FakeProcess : Process() {
    var destroyed = false
    override fun getOutputStream(): OutputStream = ByteArrayOutputStream()
    override fun getInputStream(): InputStream = ByteArrayInputStream(ByteArray(0))
    override fun getErrorStream(): InputStream = ByteArrayInputStream(ByteArray(0))
    override fun waitFor(): Int = 0
    override fun exitValue(): Int = 0
    override fun destroy() { destroyed = true }
  }

  @Test
  fun cancelBeforeSpawnYieldsNoProcess() {
    val attempt = StartupAttempt()
    assertNull(attempt.cancel())
    assertTrue(attempt.isCancelled)
  }

  @Test
  fun adoptBeforeCancelHandsOffTheSpawnedProcess() {
    val attempt = StartupAttempt()
    val process = FakeProcess()
    assertTrue(attempt.adopt(process))
    assertSame(process, attempt.cancel())
    assertTrue(attempt.isCancelled)
  }

  @Test
  fun cancelBeforeAdoptRefusesTheHandoff() {
    val attempt = StartupAttempt()
    attempt.cancel()
    val process = FakeProcess()
    assertFalse(attempt.adopt(process))
    // The caller destroys a refused process; the attempt never holds it.
    assertNull(attempt.cancel())
  }

  @Test
  fun repeatedAdoptAfterCancelNeverHandsOff() {
    val attempt = StartupAttempt()
    attempt.cancel()
    repeat(100) { assertFalse(attempt.adopt(FakeProcess())) }
    assertNull(attempt.cancel())
  }

  @Test
  fun racingAdoptAndCancelNeverLoseTheProcess() {
    // Under any interleaving: if adopt succeeded, cancel must return the
    // handle; if cancel won, adopt must refuse. The monitor linearizes them.
    repeat(2000) {
      val attempt = StartupAttempt()
      val process = FakeProcess()
      val adopted = java.util.concurrent.atomic.AtomicBoolean(false)
      val handle = java.util.concurrent.atomic.AtomicReference<Process?>(null)
      val start = java.util.concurrent.CountDownLatch(1)
      val thread = Thread {
        start.await()
        if (attempt.adopt(process)) adopted.set(true)
      }
      thread.start()
      start.countDown()
      val cancelled = attempt.cancel()
      thread.join(5000)
      if (adopted.get()) {
        assertSame("adopted process must be recoverable by cancel", process, cancelled)
      } else {
        assertNull("refused adopt must not surface as a cancel handle", cancelled)
      }
    }
  }
}