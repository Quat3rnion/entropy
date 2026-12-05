package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AppUpdateReleaseTest {
  @Test
  fun comparesTheReleaseWithTheInstalledApkVersion() {
    val release = release("0.10.0")
    assertTrue(release.isNewerThan("0.9.8") == true)
    assertFalse(release.isNewerThan("0.11.0") ?: true)
    assertFalse(release.isNewerThan("0.10.0+local") ?: true)
    assertNull(release.isNewerThan("unknown"))
    assertNull(release.isNewerThan(null))
  }

  @Test
  fun comparesPrereleasesBySemVerPrecedence() {
    val candidate = release("1.0.0-rc.10", prerelease = true)
    assertTrue(candidate.isNewerThan("1.0.0-rc.2") == true)
    assertFalse(candidate.isNewerThan("1.0.0") ?: true)
    assertTrue(candidate.prerelease)
    assertTrue(release("1.0.0").isNewerThan("1.0.0-rc.10") == true)
  }

  @Test
  fun onlyAcceptsTheCanonicalPageForTheExactTag() {
    val prefix = "https://github.com/Quat3rnion/entropy/releases/tag/"
    val tag = "v1.0.0-rc.1+build"
    val canonical = prefix + tag
    assertEquals(canonical, AppUpdateRelease.parse(tag.drop(1), tag, true, canonical)?.notes)
    for (url in listOf(
      "http" + canonical.drop(5),
      canonical.replace("github.com", "github.com.evil.test"),
      canonical.replace("github.com", "user@github.com"),
      canonical.replace("github.com", "github.com:443"),
      canonical.replace("Quat3rnion", "other-owner"),
      canonical.replace("/tag/", "/download/"),
      canonical.replace("+", "%2B"),
      "$canonical?file=entropy.apk",
      "$canonical#download",
      prefix + "v2.0.0",
      prefix + "v1.0.0/../$tag",
    )) {
      assertNull(url, AppUpdateRelease.parse(tag.drop(1), tag, true, url))
    }
    assertNull(AppUpdateRelease.parse("1.0.1", tag, true, canonical))
    assertNull(AppUpdateRelease.parse("1.0.0-01", "v1.0.0-01", true, prefix + "v1.0.0-01"))
  }

  private fun release(version: String, prerelease: Boolean = false) =
    checkNotNull(AppUpdateRelease.parse(version, "v$version", prerelease,
      "https://github.com/Quat3rnion/entropy/releases/tag/v$version"))
}
