package software.lumina.entropy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SavedControllersTest {
  private fun controller(origin: String, label: String = origin, lastUsed: Long = 0L, confirmed: Boolean = false) =
    SavedController(origin, label, lastUsed, confirmed)

  @Test
  fun upsertReplacesAnExistingOriginAndMovesItToTheFront() {
    val list = mutableListOf(controller("http://a.example", "A"), controller("http://b.example", "B"))
    SavedControllers.upsert(list, controller("http://a.example", "A renamed", lastUsed = 5))
    assertEquals(listOf("http://a.example", "http://b.example"), list.map { it.origin })
    assertEquals("A renamed", list[0].label)
    assertEquals(5L, list[0].lastUsed)
  }

  @Test
  fun upsertCapsTheListAtTheMostRecentEntries() {
    val list = mutableListOf<SavedController>()
    // Add one at a time through upsert, which keeps the list newest-first.
    for (i in 1..(SavedControllers.MAX + 3)) {
      SavedControllers.upsert(list, controller("http://h$i.example", "H$i", lastUsed = i.toLong()))
    }
    assertEquals(SavedControllers.MAX, list.size)
    assertEquals("http://h${SavedControllers.MAX + 3}.example", list[0].origin)
    // The oldest entries fall off the back; the newest MAX remain.
    assertFalse(list.any { it.origin == "http://h1.example" })
    assertFalse(list.any { it.origin == "http://h3.example" })
    assertTrue(list.any { it.origin == "http://h4.example" })
  }

  @Test
  fun removeDropsOnlyTheChosenOrigin() {
    val list = mutableListOf(controller("http://a.example"), controller("http://b.example"))
    SavedControllers.remove(list, "http://a.example")
    assertEquals(listOf("http://b.example"), list.map { it.origin })
  }

  @Test
  fun renameChangesTheLabelAndNothingElse() {
    val list = mutableListOf(controller("http://a.example", "Old", lastUsed = 3, confirmed = true))
    SavedControllers.rename(list, "http://a.example", "Home")
    assertEquals("Home", list[0].label)
    assertEquals(3L, list[0].lastUsed)
    assertTrue(list[0].confirmedUnencrypted)
  }

  @Test
  fun touchRecordsUseAndReorders() {
    val list = mutableListOf(controller("http://a.example"), controller("http://b.example"))
    SavedControllers.touch(list, "http://a.example", now = 42)
    assertEquals(listOf("http://a.example", "http://b.example"), list.map { it.origin })
    assertEquals(42L, list[0].lastUsed)
  }

  @Test
  fun theUnencryptedFlagIsTrackedPerOrigin() {
    val list = mutableListOf(controller("http://a.example", confirmed = false))
    assertFalse(SavedControllers.isConfirmedUnencrypted(list, "http://a.example"))
    SavedControllers.setConfirmedUnencrypted(list, "http://a.example", true)
    assertTrue(SavedControllers.isConfirmedUnencrypted(list, "http://a.example"))
    assertTrue(SavedControllers.isConfirmedUnencrypted(list, "http://a.example/panel"))
    assertFalse(SavedControllers.isConfirmedUnencrypted(list, "http://a.example:8443"))
    assertFalse(SavedControllers.isConfirmedUnencrypted(list, "http://missing.example"))
  }

  @Test
  fun migrateAddsALegacyHttpsControllerOnceAndCountsItAsEncrypted() {
    val list = mutableListOf<SavedController>()
    SavedControllers.migrate(list, "https://entropy.example", now = 7)
    assertEquals(1, list.size)
    assertEquals("https://entropy.example", list[0].origin)
    assertEquals("entropy.example", list[0].label)
    assertEquals(7L, list[0].lastUsed)
    assertTrue(list[0].confirmedUnencrypted)
    // A second migration must not duplicate it.
    SavedControllers.migrate(list, "https://entropy.example", now = 8)
    assertEquals(1, list.size)
  }

  @Test
  fun migrateIgnoresInvalidAndSchemelessLegacyUrls() {
    val list = mutableListOf<SavedController>()
    SavedControllers.migrate(list, null, now = 1)
    SavedControllers.migrate(list, "not a url", now = 1)
    SavedControllers.migrate(list, "https://user@host.example", now = 1)
    assertTrue(list.isEmpty())
  }

  @Test
  fun schemeAndEncryptionAreDerivedFromTheOrigin() {
    assertTrue(controller("https://a.example").encrypted)
    assertFalse(controller("http://a.example").encrypted)
    assertEquals("https", controller("https://a.example:8443/x").scheme)
  }
}
