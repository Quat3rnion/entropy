package software.lumina.entropy;

import static org.junit.Assert.*;
import java.util.*;
import org.junit.Test;

public class InstallPushTest {
    final InstallPush.Scope a = new InstallPush.Scope("https://a.example", "controller-a", "install-a", "session-a");
    final InstallPush.Scope b = new InstallPush.Scope("https://b.example", "controller-b", "install-a", "session-a");
    InstallPush.Scope current = a;
    long now = 100;
    final InstallPush push = new InstallPush(() -> current, () -> now);
    final String id = "a74ccbbb-e2cc-4af5-b88e-ad9573bc7081";
    final String challenge = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    private Map<String,String> challenge(String nonce) {
        Map<String,String> fields = new HashMap<>();
        fields.put("kind", "challenge"); fields.put("nonce", nonce);
        fields.put("pending_id", id); fields.put("challenge", challenge);
        return fields;
    }

    @Test public void onlyLocallyStartedMatchingChallengeCanCompleteOnce() {
        assertNull(push.challenge(challenge("unsolicited")));
        InstallPush.Enrollment en = push.start(a, "reg-a", 200);
        assertNotEquals(en.nonce, en.initiationSecret);
        assertTrue(push.pending(en, id));
        assertNull(push.challenge(challenge("wrong")));
        current = b;
        assertNull(push.challenge(challenge(en.nonce)));
        current = a;
        InstallPush.Enrollment fresh = push.start(a, "reg-a2", 200);
        assertTrue(push.pending(fresh, id));
        Map<String,String> proof = challenge(fresh.nonce);
        assertSame(fresh, push.challenge(proof));
        assertNull(push.challenge(proof));
    }

    private InstallPush.Enrollment activate() {
        InstallPush.Enrollment e = push.start(a, "reg-a", 200);
        assertTrue(push.pending(e, id));
        assertSame(e, push.challenge(challenge(e.nonce)));
        assertFalse(push.activate(e, "another-binding", 190));
        assertTrue(push.activate(e, id, 190));
        return e;
    }
    Map<String,String> wake(String binding) {
        Map<String,String> m = new HashMap<>();
        m.put("kind","wake"); m.put("binding_id", binding);
        return m;
    }
    @Test public void wakeFetchesOnlyTheAuthenticatedScopedInboxAndDisplaysEachUnreadRowOnce() {
        activate();
        Map<String,String> extra = wake(id); extra.put("body","do not display");
        assertNull(push.wake(extra));
        assertNull(push.wake(wake("someone-else")));
        InstallPush.Fetch f = push.wake(wake(id));
        assertEquals("/api/push/registrations/reg-a/notifications", f.path());
        assertSame(a, f.scope());
        List<String> shown = new ArrayList<>();
        push.deliver(f, "note-a", false, () -> shown.add("a"));
        push.deliver(f, "note-a", false, () -> shown.add("duplicate"));
        push.deliver(f, "note-b", true, () -> shown.add("read"));
        assertEquals(Collections.singletonList("a"), shown);
    }
    @Test public void acknowledgedBindingOutlivesTheShortPendingDeadline() {
        InstallPush.Enrollment e = push.start(a, "reg-a", now + 300); // pending registration: five minutes
        assertTrue(push.pending(e, id));
        assertSame(e, push.challenge(challenge(e.nonce)));
        assertTrue(push.activate(e, id, now + 3600)); // acknowledged active expiry
        now += 600; // a wake after the five-minute pending deadline
        assertNotNull(push.wake(wake(id)));
        now += 3600; // and the acknowledged expiry is still enforced
        assertNull(push.wake(wake(id)));
    }
    @Test public void restoredBindingAfterRestartKeepsTheAcknowledgedExpiry() {
        assertEquals(a, push.restore(a, "reg-a", id, now + 3600).scope);
        now += 600; // past the original pending window, inside the restored active expiry
        assertNotNull(push.wake(wake(id)));
    }
    @Test public void staleResponsesNeverRenderAfterScopeLossRevocationOrMuteChange() {
        for (int reason = 0; reason < 8; reason++) {
            current = a; now = 100;
            InstallPush.Enrollment e = activate();
            InstallPush.Fetch f = push.wake(wake(id));
            switch(reason) {
                case 0: current = b; break;
                case 1: current = null; break;
                case 2: current = new InstallPush.Scope(a.origin,a.controller,"install-b",a.session); break;
                case 3: current = new InstallPush.Scope(a.origin,a.controller,a.installation,"session-b"); break;
                case 4: push.disable(); break;
                case 5: now = 190; break;
                case 6: push.muting(e); break;
                case 7: push.rejected(f); break;
            }
            push.deliver(f,"new",false,() -> fail("stale response"));
            assertNull(push.wake(wake(id)));
        }
    }
    @Test public void muteUpdateRequiresAcknowledgementThenRefetchesWithNewPolicy() {
        InstallPush.Enrollment e = activate();
        InstallPush.Fetch old = push.wake(wake(id));
        Object change = push.muting(e);
        assertNull(push.wake(wake(id)));
        push.muted(e, new Object());
        assertNull(push.wake(wake(id)));
        push.muted(e, change);
        push.deliver(old, "old", false, () -> fail("old mute policy"));
        assertNotNull(push.wake(wake(id)));
    }
    @Test public void scopedRequestOnlyUsesSingleCurrentSessionCookieAndNeverFollowsADestinationFromWake() throws Exception {
        activate();
        InstallPush.Fetch f = push.wake(wake(id));
        assertEquals("https://a.example/api/push/registrations/reg-a/notifications",
            InstallInbox.endpoint(f).toExternalForm());
        assertEquals("entropy_session=test", InstallInbox.cookie("other=x; entropy_session=test"));
        assertNull(InstallInbox.cookie("entropy_session=one; entropy_session=two"));
        assertNull(InstallInbox.cookie("entropy_session=bad\r\nX: injected"));
        assertNull(InstallInbox.cookie("unrelated=entropy_session=test"));
        assertNotEquals("entropy_session=test", InstallInbox.fingerprint("entropy_session=test"));
    }
    @Test public void rawProviderAddressMayOnlyGoToIndependentlyPinnedHttpsOrigin() {
        assertFalse(InstallInbox.pinned("", "https://relay.example"));
        assertFalse(InstallInbox.pinned("https://relay.example", "https://rogue.example"));
        for (String s : Arrays.asList("http://relay.example","https://user@relay.example","https://relay.example/path","https://relay.example?x"))
            assertFalse(InstallInbox.pinned(s,s));
        assertTrue(InstallInbox.pinned("https://relay.example", "https://relay.example"));
    }
}
