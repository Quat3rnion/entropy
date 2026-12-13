package software.lumina.entropy

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files

/** The panel bundle must never serve a partial copy and must not be rewritten
 *  when an unchanged, complete bundle is already on disk. */
class PanelExtractionTest {
  private fun complete(dir: File) = dir.apply {
    mkdirs()
    resolve("index.html").writeText("<html>")
    resolve(PANEL_MARKER).writeText("1")
  }

  @Test fun aPanelWithoutMarkerOrEntryPointIsNotUsable() {
    val dir = File.createTempFile("panel", "").apply { delete(); mkdirs() }
    try {
      assertFalse(panelUsable(dir, "1"))
      dir.resolve("index.html").writeText("<html>")
      assertFalse("index.html alone is an interrupted copy", panelUsable(dir, "1"))
      dir.resolve(PANEL_MARKER).writeText("")
      assertFalse("an empty marker proves nothing", panelUsable(dir, "1"))
      dir.resolve("index.html").writeText("")
      assertFalse(panelUsable(dir, "1"))
      complete(dir)
      assertTrue(panelUsable(dir, "1"))
      assertFalse("same version code, different installation", panelUsable(dir, "2"))
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test fun aMissingPanelDirectoryIsNotUsable() {
    assertFalse(panelUsable(File(createTempDirPath(), "panel-9"), "1"))
  }

  private fun createTempDirPath(): String {
    val dir = Files.createTempDirectory("panels").toFile()
    dir.deleteOnExit()
    return dir.absolutePath
  }

  @Test fun stagingCleansUpWithoutTouchingRealPanels() {
    val dir = Files.createTempDirectory("panels").toFile()
    try {
      val stale = complete(File(dir, "panel-6.tmp"))
      val mine = complete(File(dir, "panel-7.tmp"))
      val active = complete(File(dir, "panel-7"))
      val unrelated = File(dir, "controller").apply { mkdirs() }
      val linked = Files.createSymbolicLink(File(dir, "panel-8.tmp").toPath(), active.toPath())
      removePanelStaging(dir)
      assertFalse(stale.exists())
      assertFalse(mine.exists())
      assertTrue(active.isDirectory)
      assertTrue(unrelated.isDirectory)
      assertTrue(Files.isSymbolicLink(linked))
      assertTrue(runCatching { createPanelStaging(File(dir, "panel-8")) }.isFailure)
      assertTrue(active.resolve("index.html").isFile)
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test fun stagingIsCleanedWhenTheGivenPathCanonicalizesDifferently() {
    // Android: /data/user/0/... canonicalizes to /data/data/..., so the raw
    // input path never equals an entry's canonical path. The filter must
    // compare against the canonical root, not the raw path.
    val real = Files.createTempDirectory("real").toFile()
    val linkPath = real.parentFile.toPath().resolve("link-${real.name}")
    val link = Files.createSymbolicLink(linkPath, real.toPath()).toFile()
    try {
      val stale = complete(File(real, "panel-6.tmp"))
      removePanelStaging(link)
      assertFalse(stale.exists())
      assertTrue(Files.isSymbolicLink(linkPath))
    } finally {
      real.deleteRecursively()
      link.delete()
    }
  }
}
