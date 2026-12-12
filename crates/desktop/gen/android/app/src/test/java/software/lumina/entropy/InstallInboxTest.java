package software.lumina.entropy;

import static org.junit.Assert.*;
import org.junit.Test;

public class InstallInboxTest {
    @Test public void unansweredEnrollmentExpiresWithTheSameSessionAndController() {
        // Same foreground process, same login: only the persisted deadline passes.
        assertFalse(InstallInbox.stale("https://a.example", "https://a.example", "fp-a", "fp-a", 400, 399));
        assertTrue(InstallInbox.stale("https://a.example", "https://a.example", "fp-a", "fp-a", 400, 400));
    }
    @Test public void controllerOrLoginChangeInvalidatesEvenBeforeTheDeadline() {
        assertTrue(InstallInbox.stale("https://a.example", "https://b.example", "fp-a", "fp-a", 400, 100));
        assertTrue(InstallInbox.stale("https://a.example", "https://a.example", "fp-a", "fp-b", 400, 100));
        assertTrue(InstallInbox.stale("https://a.example", null, "fp-a", "fp-a", 400, 100));
        assertTrue(InstallInbox.stale(null, "https://a.example", "fp-a", "fp-a", 400, 100));
    }
}
