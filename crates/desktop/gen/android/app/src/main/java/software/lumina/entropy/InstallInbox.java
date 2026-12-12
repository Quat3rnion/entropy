package software.lumina.entropy;

import java.net.URI;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;

final class InstallInbox {
    static boolean pinned(String buildOrigin, String controllerOrigin) {
        try {
            URI u = URI.create(buildOrigin);
            return buildOrigin.equals(controllerOrigin) && "https".equals(u.getScheme())
                && u.getHost() != null && u.getRawUserInfo() == null && u.getRawPath().isEmpty()
                && u.getRawQuery() == null && u.getRawFragment() == null;
        } catch (IllegalArgumentException e) { return false; }
    }
    static URL endpoint(InstallPush.Fetch f) throws Exception {
        URI base = URI.create(f.scope().origin);
        if (!"https".equals(base.getScheme()) || base.getHost() == null || base.getRawUserInfo() != null ||
            base.getRawQuery() != null || base.getRawFragment() != null) throw new IllegalArgumentException();
        return new URL(base.toASCIIString().replaceFirst("/$", "") + f.path());
    }
    static String cookie(String header) {
        if (header == null) return null;
        String session = null;
        for (String value : header.split(";")) {
            String v = value.trim();
            if (!v.startsWith("entropy_session=")) continue;
            if (session != null || !v.matches("entropy_session=[a-zA-Z0-9_-]{1,256}")) return null;
            session = v;
        }
        return session;
    }
    /** True when persisted push state must be dropped: the controller or login no longer
     * matches, or its persisted deadline (pending registration or active binding) passed. */
    static boolean stale(String storedBase, String selectedBase, String storedSession, String currentSession, long expiresAt, long now) {
        return storedBase == null || selectedBase == null || !storedBase.equals(selectedBase)
            || !java.util.Objects.equals(storedSession, currentSession)
            || expiresAt <= now;
    }
    static String fingerprint(String cookie) {
        try {
            byte[] hash = MessageDigest.getInstance("SHA-256").digest(cookie.getBytes(StandardCharsets.UTF_8));
            StringBuilder out = new StringBuilder();
            for (byte b : hash) out.append(String.format(java.util.Locale.ROOT, "%02x", b & 255));
            return out.toString();
        } catch (NoSuchAlgorithmException impossible) { throw new AssertionError(impossible); }
    }
}
