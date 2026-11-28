package org.lighttouch.android

import org.junit.Assert.*
import org.junit.Test
import java.io.File

class MediaQueueTest {
    private class Fake(var staged: Boolean = false, var failPrepare: Boolean = false, var commitResult: Committed = Committed.IMPORTED) : MediaSteps {
        val commits = mutableListOf<Pair<Boolean, String>>()
        var prepared = 0
        override fun stagingId(source: MediaSource, profile: String, progress: (Long, Long) -> Boolean): String {
            progress(1, 1); return stagingUuid(ByteArray(32) { source.uri.length.toByte() })
        }
        override fun staged(socket: String, id: String, photo: Boolean) = staged
        override fun prepare(source: MediaSource, profile: String, out: File, progress: (Float) -> Boolean): PreparedMedia {
            prepared++
            if (failPrepare) throw ImportFailure("The file couldn't be read.")
            return PreparedMedia(MediaKind.fromName(source.name)!!, "Tone", listOf("x" to "audio.m4a"))
        }
        override fun stage(socket: String, id: String, files: List<Pair<String, String>>, progress: (Long, Long) -> Boolean) { progress(5, 10) }
        override fun commit(photo: Boolean, id: String): Committed { commits += photo to id; return commitResult }
    }

    /** Runs the queue's thread inline. */
    private fun queue(steps: MediaSteps, refusals: Map<MediaKind, String> = emptyMap()) =
        MediaQueue(steps, "sd", refusals, File(System.getProperty("java.io.tmpdir"), "lt-media-test"), {}, { it.run() }).also { it.socket = "/mux" }

    @Test fun mediaIsRoutedAndOtherFilesCounted() {
        val steps = Fake()
        val q = queue(steps)
        q.add(listOf(MediaSource("content://a", "Song.mp3"), MediaSource("content://b", "notes.txt"), MediaSource("content://c", "IMG_1.JPG"), MediaSource("content://d", "clip.webm")))
        val s = q.snapshot()
        assertEquals(1, s.skipped)
        assertEquals(listOf("Added to Music", "Added to Photos", "Added to Videos"), s.items.map { it.status })
        assertEquals(listOf(false, true, false), steps.commits.map { it.first })
    }

    @Test fun anItemStagedBeforeSkipsTheConversionAndReportsADuplicate() {
        val steps = Fake(staged = true, failPrepare = true, commitResult = Committed.ALREADY)
        val q = queue(steps)
        q.add(listOf(MediaSource("content://a", "Song.mp3")))
        assertEquals("Already in Music", q.snapshot().items.single().status)
        assertEquals(0, steps.prepared)
    }

    @Test fun failuresRetryButRefusalsDont() {
        val steps = Fake(failPrepare = true)
        val q = queue(steps, mapOf(MediaKind.VIDEO to "Adding videos isn't supported on iOS 10.3.4 yet."))
        q.add(listOf(MediaSource("content://a", "Song.mp3"), MediaSource("content://b", "clip.mp4")))
        val (song, video) = q.snapshot().items
        assertEquals(ImportState.FAILED, song.state)
        assertFalse(song.finalFailure)
        assertTrue(video.finalFailure)
        steps.failPrepare = false
        q.retry(song.id)
        assertEquals("Added to Music", q.snapshot().items.first { it.source.uri == "content://a" }.status)
    }

    @Test fun stagingIdsAreUuidsTheHelpersAccept() {
        assertEquals("abababab-abab-4bab-abab-abababababab", stagingUuid(ByteArray(32) { 0xAB.toByte() }))
        assertEquals("hd", mediaProfile("n81ap")); assertEquals("sd", mediaProfile("n72ap"))
    }

    @Test fun refusalsFollowTheCatalog() {
        val ios10 = CatalogFirmware("n42ap-14G61", "n42ap", "iPhone5,2", "10.3.4", "14G61", "", "", "", 0, emptyList(), media = emptyList())
        val ios3 = ios10.copy(version = "3.1.3", media = listOf("Music", "Photos", "Videos"))
        assertEquals("Adding music isn't supported on iOS 10.3.4 yet.", MediaImporter.mediaRefusal(ios10, "Music"))
        assertNull(MediaImporter.mediaRefusal(ios3, "Videos"))
    }
}
