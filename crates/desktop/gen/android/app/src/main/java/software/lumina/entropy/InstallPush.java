package software.lumina.entropy;

import java.security.SecureRandom;
import java.util.Map;
import java.util.HashSet;
import java.util.Set;
import java.util.function.LongSupplier;
import java.util.function.Supplier;

/** Transport-neutral admission of the relay's data-only messages. No provider token or destination. */
final class InstallPush {
    /** Session is a local fingerprint, not a credential. All four fields come from local state. */
    static final class Scope {
        final String origin, controller, installation, session;
        Scope(String origin, String controller, String installation, String session) {
            this.origin = required(origin);
            this.controller = required(controller);
            this.installation = required(installation);
            this.session = required(session);
        }
        boolean matches(Scope s) {
            return s != null && origin.equals(s.origin) && controller.equals(s.controller)
                && installation.equals(s.installation) && session.equals(s.session);
        }
    }

    static final class Enrollment {
        final Scope scope;
        final String registration, nonce, initiationSecret;
        private long expiry;
        private String pending;
        private boolean completing;
        private boolean active;
        private Object muteRequest;
        private final Set<String> shown = new HashSet<>();
        Enrollment(Scope s, String registration, long expiry) {
            this.scope = s;
            if (!required(registration).matches("[A-Za-z0-9_-]{1,128}")) throw new IllegalArgumentException();
            this.registration = registration;
            this.expiry = expiry;
            this.nonce = randomSecret();
            this.initiationSecret = randomSecret();
        }
    }

    private static String required(String s) {
        if (s == null || s.isEmpty()) throw new IllegalArgumentException();
        return s;
    }
    // 32 uniformly random base64 symbols encode 24 random bytes without padding.
    private static final SecureRandom RANDOM = new SecureRandom();
    private static String randomSecret() {
        String alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        StringBuilder out = new StringBuilder(32);
        for (int i = 0; i < 32; i++) out.append(alphabet.charAt(RANDOM.nextInt(64)));
        return out.toString();
    }

    private final Supplier<Scope> current;
    private final LongSupplier unixSeconds;
    private Enrollment enrollment;

    InstallPush(Supplier<Scope> current, LongSupplier unixSeconds) {
        this.current = current;
        this.unixSeconds = unixSeconds;
    }

    /** Explicit opt-in only. An absent/restarted state machine is always disabled. */
    synchronized Enrollment start(Scope scope, String registration, long expiresAt) {
        if (!scope.matches(current.get()) || expiresAt <= unixSeconds.getAsLong()) return null;
        return enrollment = new Enrollment(scope, registration, expiresAt);
    }
    private boolean live(Enrollment e) {
        if (e == null || enrollment != e) return false;
        if (e.expiry > unixSeconds.getAsLong() && e.scope.matches(current.get())) return true;
        enrollment = null;
        return false;
    }
    synchronized boolean pending(Enrollment e, String pendingId) {
        if (!live(e) || e.pending != null || pendingId == null ||
            !pendingId.matches("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")) return false;
        e.pending = pendingId;
        return true;
    }

    /** Return the initiating request only to the trusted relay completion adapter. */
    synchronized Enrollment challenge(Map<String,String> data) {
        Enrollment e = enrollment;
        String challenge = data.get("challenge");
        if (!live(e) || e.pending == null || e.completing || data.size() != 4 ||
            !"challenge".equals(data.get("kind")) || !e.pending.equals(data.get("pending_id")) ||
            !e.nonce.equals(data.get("nonce")) || challenge == null ||
            !challenge.matches("[A-Za-z0-9+/]{43}=")) return null;
        e.completing = true;
        return e;
    }

    /** Only after relay completion and controller acknowledgement of the send capability.
     * The pending registration deadline ends here; the acknowledged active expiry governs from now on. */
    synchronized boolean activate(Enrollment e, String binding, long expiresAt) {
        if (!live(e) || !e.completing || e.active || !e.pending.equals(binding)
            || expiresAt <= unixSeconds.getAsLong()) return false;
        e.expiry = expiresAt;
        e.active = true;
        return true;
    }
    /** Restore only an acknowledged binding from this installation's non-backed-up private store. */
    synchronized Enrollment restore(Scope scope, String registration, String binding, long expiry) {
        Enrollment e = start(scope, registration, expiry);
        if (!pending(e, binding)) { disable(); return null; }
        e.completing = true;
        return activate(e, binding, expiry) ? e : null;
    }

    static final class Fetch {
        private final Enrollment owner;
        Fetch(Enrollment owner) { this.owner = owner; }
        Scope scope() { return owner.scope; }
        String path() { return "/api/push/registrations/" + owner.registration + "/notifications"; }
    }
    private Fetch fetch;
    synchronized Fetch wake(Map<String,String> data) {
        Enrollment e = enrollment;
        if (!live(e) || !e.active || e.muteRequest != null || data.size() != 2 ||
            !"wake".equals(data.get("kind")) || !e.pending.equals(data.get("binding_id"))) return null;
        return fetch = new Fetch(e);
    }
    /** Dispatch only data from the server's current mute-filtered inbox, never from the wake. */
    synchronized void deliver(Fetch f, String id, boolean read, Runnable display) {
        if (f == null || f != fetch || !live(f.owner) || id == null || id.isEmpty() || read) return;
        if (f.owner.shown.add(id)) display.run();
    }
    /** On a 401, 403 or 404 invalidate this enrollment unless the request was superseded. */
    synchronized void rejected(Fetch f) {
        if (f != null && f == fetch && f.owner == enrollment) disable();
    }
    synchronized Object muting(Enrollment e) {
        if (!live(e) || !e.active || e.muteRequest != null) return null;
        fetch = null;
        return e.muteRequest = new Object();
    }
    synchronized void muted(Enrollment e, Object request) {
        if (request != null && live(e) && request == e.muteRequest) e.muteRequest = null;
    }
    /** Invalidate locally before remote delete/revoke or removing a login cookie. */
    synchronized void disable() { enrollment = null; fetch = null; }
}
