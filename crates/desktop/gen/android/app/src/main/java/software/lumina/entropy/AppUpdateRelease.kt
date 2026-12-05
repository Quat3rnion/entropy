package software.lumina.entropy

internal class AppUpdateRelease private constructor(
  val version: String,
  val prerelease: Boolean,
  val notes: String,
  private val parsed: AppVersion,
) {
  fun isNewerThan(installed: String?): Boolean? =
    installed?.let(AppVersion::parse)?.let { parsed > it }

  companion object {
    private const val NOTES_PREFIX = "https://github.com/Quat3rnion/entropy/releases/tag/"

    fun parse(version: String, tag: String, prerelease: Boolean, url: String): AppUpdateRelease? {
      val parsed = AppVersion.parse(version) ?: return null
      if (tag.removePrefix("v") != version || url != NOTES_PREFIX + tag) return null
      return AppUpdateRelease(version, prerelease, NOTES_PREFIX + tag, parsed)
    }
  }
}

private class AppVersion(
  private val numbers: List<String>,
  private val prerelease: List<String>,
) : Comparable<AppVersion> {
  override fun compareTo(other: AppVersion): Int {
    for ((a, b) in numbers.zip(other.numbers)) {
      compareNumbers(a, b).takeIf { it != 0 }?.let { return it }
    }
    if (prerelease.isEmpty() || other.prerelease.isEmpty()) {
      return prerelease.isEmpty().compareTo(other.prerelease.isEmpty())
    }
    for ((a, b) in prerelease.zip(other.prerelease)) {
      val comparison = when {
        numeric(a) && numeric(b) -> compareNumbers(a, b)
        numeric(a) -> -1
        numeric(b) -> 1
        else -> a.compareTo(b)
      }
      if (comparison != 0) return comparison
    }
    return prerelease.size.compareTo(other.prerelease.size)
  }

  companion object {
    private const val NUMBER = "(0|[1-9][0-9]*)"
    private const val IDENTIFIERS = "[0-9A-Za-z-]+(?:\\.[0-9A-Za-z-]+)*"
    private val pattern = Regex("$NUMBER\\.$NUMBER\\.$NUMBER(?:-($IDENTIFIERS))?(?:\\+$IDENTIFIERS)?")

    fun parse(value: String): AppVersion? {
      val match = pattern.matchEntire(value.takeIf { it.length <= 255 } ?: return null) ?: return null
      val suffix = match.groups[4]?.value?.split('.').orEmpty()
      if (suffix.any { numeric(it) && it.length > 1 && it.startsWith('0') }) return null
      return AppVersion(match.groupValues.subList(1, 4), suffix)
    }

    private fun numeric(value: String): Boolean = value.all { it in '0'..'9' }

    private fun compareNumbers(a: String, b: String): Int =
      if (a.length == b.length) a.compareTo(b) else a.length.compareTo(b.length)
  }
}
