package software.lumina.entropy

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files

class PanelRetirementTest {
  @Test fun retireRemovesOnlyObsoletePanelBundlesAfterCurrentExtraction() {
    val dir = Files.createTempDirectory("panels").toFile()
    try {
      val current = File(dir, "panel-7").apply { mkdirs(); resolve("index.html").writeText("new") }
      val old = File(dir, "panel-6").apply { mkdirs(); resolve("index.html").writeText("old") }
      val odd = File(dir, "panel-5").apply { writeText("a file, not a directory") }
      val unrelated = File(dir, "controller").apply { mkdirs(); resolve("state").writeText("keep") }
      val notes = File(dir, "panel-notes").apply { mkdirs() }
      Files.createSymbolicLink(old.resolve("linked").toPath(), unrelated.toPath())
      Files.createSymbolicLink(dir.resolve("panel-3").toPath(), unrelated.toPath())
      retireObsoletePanels(dir, "panel-8")
      assertTrue(old.exists())
      retireObsoletePanels(dir, "panel-7")
      assertTrue(current.isDirectory)
      assertFalse(old.exists())
      assertTrue(odd.isFile)
      assertTrue(notes.isDirectory)
      assertTrue(unrelated.resolve("state").isFile)
      assertTrue(Files.isSymbolicLink(dir.resolve("panel-3").toPath()))
    } finally {
      dir.deleteRecursively()
    }
  }
}
