package software.lumina.entropy

import org.junit.Assert.*
import org.junit.Test

class SshSetupTest {
  @Test fun checkoutReviewKeepsTheTwoPreviousValuesSeparate() {
    val local = CheckoutSnapshot("/local/old", null)
    assertEquals(mapOf("expected_directory" to "/local/old", "expected_ssh_location" to null), local.expected())
    val remote = mapOf("profile_id" to "old", "directory" to "/srv/old")
    assertEquals(mapOf("expected_directory" to null, "expected_ssh_location" to remote),
      CheckoutSnapshot(null, remote).expected())
  }

  @Test fun installReceiptMustMatchTheSelectedProjectProfileAndPin() {
    val target = SshTarget("project", "sshprof-42")
    val pin = "SHA256:" + "a".repeat(43)
    assertTrue(target.installed("project", "sshprof-42", pin, pin))
    assertFalse(target.installed("project", "sshprof-42", pin, "SHA256:" + "b".repeat(43)))
    assertFalse(target.installed("other", "sshprof-42", pin, pin))
    assertFalse(target.installed("project", "sshprof-43", pin, pin))
  }

  @Test fun onlyTheScannedProjectAndProfileCanSupplyThePin() {
    val fingerprint = "SHA256:" + "a".repeat(43)
    val target = SshTarget("project", "sshprof-42")
    assertEquals(fingerprint, target.checkedPin("project", "sshprof-42", fingerprint))
    assertNull(target.checkedPin("other", "sshprof-42", fingerprint))
    assertNull(target.checkedPin("project", "sshprof-other", fingerprint))
    assertNull(target.checkedPin("project", "sshprof-42", ""))
    assertThrows(IllegalArgumentException::class.java) { SshTarget("project", "../keys") }
  }

  @Test fun requiresOneSessionAndTheCurrentLocalLaunch() {
    val cookies = "entropy_phone=local; other=ignored; entropy_session=s"
    assertEquals("entropy_session=s", sshCredentials(cookies, null))
    assertEquals("entropy_phone=local; entropy_session=s", sshCredentials(cookies, "local"))
    assertNull(sshCredentials(cookies, "old"))
    assertNull(sshCredentials("entropy_phone=local", "local"))
    assertNull(sshCredentials("$cookies; entropy_session=t", null))
    assertNull(sshCredentials("entropy_session=", null))
  }
}
