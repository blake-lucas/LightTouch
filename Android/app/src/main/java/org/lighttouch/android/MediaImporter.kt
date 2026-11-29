package org.lighttouch.android

import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.DocumentsContract
import java.io.File
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean

/*
 * The media import (the Tools page's Import tab), as the desktop's lighttouch-model media.rs: files and folders in,
 * each file routed by kind to Music, Videos or Photos, one queue per device that outlives the page. Each item is
 * checked (its staging ID from its content, so a file imported before goes straight to the library's own duplicate
 * check), converted by the app-service helper (lt_appservice media-prepare, which loads the engine library for its
 * FFmpeg), copied onto the device over AFC (media-stage), and added by the guest's itmedia/itphoto through the
 * :engine worker (IEngine.mediaImport). Up to [MediaQueue.PARALLEL] items are checked, converted and copied at once;
 * iOS adds them one at a time. Anything else is skipped and counted. Copies made on this phone for the helper are
 * removed as soon as the item is on the device.
 */

enum class MediaKind(val destination: String, val noun: String) {
    SONG("Music", "music"), VIDEO("Videos", "videos"), PHOTO("Photos", "photos");

    companion object {
        private val SONGS = setOf("mp3", "m4a", "m4b", "aac", "wav", "aif", "aiff", "flac", "ogg", "oga", "opus", "alac", "caf")
        private val VIDEOS = setOf("mp4", "m4v", "mov", "mkv", "webm", "avi", "3gp", "3g2", "mpg", "mpeg", "ts", "m2ts", "wmv", "flv", "ogv")
        private val PHOTOS = setOf("jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff")

        /** A first guess from the file name, as lighttouch_services::media::kind_from_name. */
        fun fromName(name: String): MediaKind? {
            val ext = name.substringAfterLast('.', "").lowercase()
            return when (ext) { in SONGS -> SONG; in VIDEOS -> VIDEO; in PHOTOS -> PHOTO; else -> null }
        }
    }
}

enum class ImportState { WAITING, CHECKING, CONVERTING, COPYING, ADDING, DONE, FAILED }

/** A file to import: where to read it, and its name. */
data class MediaSource(val uri: String, val name: String)

data class ImportItem(
    val id: Long, val source: MediaSource, val name: String, val kind: MediaKind, val state: ImportState,
    val progress: Float?, val status: String, val finalFailure: Boolean = false,
) {
    val active get() = state != ImportState.DONE && state != ImportState.FAILED
    val cancellable get() = active && state != ImportState.ADDING
}

data class ImportSnapshot(val items: List<ImportItem> = emptyList(), val skipped: Int = 0) {
    val active get() = items.any { it.active }
    val finished get() = items.count { !it.active }
}

/** A converted item: its files (local path, name in LightTouch/<id>/), metadata.plist last for songs and movies. */
data class PreparedMedia(val kind: MediaKind, val title: String, val files: List<Pair<String, String>>)

enum class Committed { IMPORTED, ALREADY }

class ImportFailure(message: String) : Exception(message)

/** The steps that reach outside, so tests can stand in for them. */
interface MediaSteps {
    fun stagingId(source: MediaSource, profile: String, progress: (Long, Long) -> Boolean): String
    fun staged(socket: String, id: String, photo: Boolean): Boolean
    fun prepare(source: MediaSource, profile: String, out: File, progress: (Float) -> Boolean): PreparedMedia
    fun stage(socket: String, id: String, files: List<Pair<String, String>>, progress: (Long, Long) -> Boolean)
    fun commit(photo: Boolean, id: String): Committed
}

/** The A4 boards play 720p H.264 Main, the others 640×480 Baseline (lighttouch_services::media::Profile). */
internal fun mediaProfile(board: String) = if (board in setOf("k48ap", "n81ap", "n90ap", "n92ap")) "hd" else "sd"

/** The first 16 bytes of a SHA-256 as the version-4-shaped lowercase UUID the guest helpers accept. */
internal fun stagingUuid(digest: ByteArray): String {
    val b = digest.copyOf(16)
    b[6] = ((b[6].toInt() and 0x0f) or 0x40).toByte()
    b[8] = ((b[8].toInt() and 0x3f) or 0x80).toByte()
    val hex = b.joinToString("") { "%02x".format(it) }
    return "${hex.substring(0, 8)}-${hex.substring(8, 12)}-${hex.substring(12, 16)}-${hex.substring(16, 20)}-${hex.substring(20)}"
}

/** One device's queue, worked through by up to [PARALLEL] threads; one content (copies of a file) goes once at a time. */
class MediaQueue(
    private val steps: MediaSteps, private val profile: String, private val refusals: Map<MediaKind, String>,
    private val scratch: File, private val onChange: () -> Unit,
    private val spawn: (Runnable) -> Unit = { Thread(it, "media-import").start() },
) {
    private class Entry(var item: ImportItem, var cancelled: AtomicBoolean = AtomicBoolean(false))
    private val lock = Object()
    private val entries = mutableListOf<Entry>()
    private var skipped = 0
    private var nextId = 0L
    private var workers = 0
    /** Staging IDs being worked on: the same content again waits for the first, then lands as a duplicate. */
    private val inFlight = mutableSetOf<String>()
    /** Held while iOS adds an item: the guest takes one at a time. */
    private val adding = Object()
    /** The running device's usbmux socket; null while it isn't running. */
    @Volatile var socket: String? = null

    fun snapshot(): ImportSnapshot = synchronized(lock) { ImportSnapshot(entries.map { it.item }, skipped) }

    /** Add files (folders already listed by the caller); what isn't media is counted. */
    fun add(sources: List<MediaSource>, notMedia: Int = 0) {
        synchronized(lock) {
            if (entries.none { it.item.active }) skipped = 0
            skipped += notMedia
            for (source in sources) {
                val kind = MediaKind.fromName(source.name)
                if (kind == null) { skipped++; continue }
                if (entries.any { it.item.source.uri == source.uri && it.item.active }) continue
                entries.removeAll { it.item.source.uri == source.uri }
                val refusal = refusals[kind]
                entries += Entry(ImportItem(++nextId, source, source.name, kind,
                    if (refusal != null) ImportState.FAILED else ImportState.WAITING, null, refusal ?: "Waiting", refusal != null))
            }
        }
        pump()
    }

    fun cancel(id: Long) {
        synchronized(lock) {
            val entry = entries.firstOrNull { it.item.id == id && it.item.cancellable } ?: return
            if (entry.item.state == ImportState.WAITING) entries.remove(entry) else entry.cancelled.set(true)
        }
        onChange()
    }

    fun retry(id: Long) {
        synchronized(lock) {
            val entry = entries.firstOrNull { it.item.id == id && it.item.state == ImportState.FAILED && !it.item.finalFailure } ?: return
            entries.remove(entry)
            entries += Entry(entry.item.copy(state = ImportState.WAITING, status = "Waiting", progress = null))
        }
        pump()
    }

    fun clearFinished() {
        synchronized(lock) { entries.removeAll { !it.item.active }; if (entries.isEmpty()) skipped = 0 }
        onChange()
    }

    private fun pump() {
        val start = synchronized(lock) {
            val start = minOf(entries.count { it.item.state == ImportState.WAITING }, PARALLEL - workers).coerceAtLeast(0)
            workers += start
            start
        }
        onChange()
        repeat(start) { spawn(Runnable { run() }) }
    }

    private fun update(id: Long, change: (ImportItem) -> ImportItem) {
        synchronized(lock) { entries.firstOrNull { it.item.id == id }?.let { it.item = change(it.item) } }
        onChange()
    }

    private fun run() {
        while (true) {
            // Taken under the lock, so no other thread takes it too.
            val entry = synchronized(lock) {
                entries.firstOrNull { it.item.state == ImportState.WAITING }
                    ?.also { it.item = it.item.copy(state = ImportState.CHECKING, status = "Checking", progress = 0f) }
                    ?: run { workers--; null }
            } ?: break
            val id = entry.item.id
            val result = runCatching { import(id, entry.item.source, entry.item.kind, entry.cancelled) }
            synchronized(lock) {
                val current = entries.firstOrNull { it.item.id == id }
                if (current != null) {
                    if (current.cancelled.get() && current.item.state != ImportState.ADDING) entries.remove(current)
                    else current.item = result.fold(
                        { current.item.copy(state = ImportState.DONE, status = it, progress = null) },
                        { current.item.copy(state = ImportState.FAILED, status = it.message ?: "The import failed.", progress = null) })
                }
            }
            onChange()
        }
        onChange()
    }

    /** The device's link, waiting while it starts (its USB link comes up once iOS has). */
    private fun link(cancelled: AtomicBoolean): String {
        val start = System.nanoTime()
        val deadline = start + 600_000_000_000L
        while (!cancelled.get() && System.nanoTime() < deadline) {
            socket?.let { return it }
            // A moment for the activity's next poll to say whether the device runs at all.
            if (!deviceRunning() && System.nanoTime() - start > 2_000_000_000L) break
            Thread.sleep(250)
        }
        return socket ?: throw ImportFailure("Start the device to import, then retry.")
    }

    /** Whether the device runs (set by the importer); a queue without one fails at once. */
    @Volatile var deviceRunning: () -> Boolean = { socket != null }

    private fun import(id: Long, source: MediaSource, kind: MediaKind, cancelled: AtomicBoolean): String {
        fun stop() = cancelled.get()
        fun checked(block: () -> Unit) { try { block() } catch (e: Exception) { throw if (stop()) ImportFailure("Cancelled.") else e } }
        val socket = link(cancelled)
        var staging = ""
        checked { staging = steps.stagingId(source, profile) { done, total -> update(id) { it.copy(progress = if (total > 0) done.toFloat() / total else 0f) }; !stop() } }
        synchronized(lock) {
            while (staging in inFlight) {
                if (stop()) throw ImportFailure("Cancelled.")
                lock.wait(250)
            }
            inFlight += staging
        }
        try { return importClaimed(id, source, kind, staging, socket, cancelled) }
        finally { synchronized(lock) { inFlight -= staging; lock.notifyAll() } }
    }

    private fun importClaimed(id: Long, source: MediaSource, kind: MediaKind, staging: String, socket: String, cancelled: AtomicBoolean): String {
        fun stop() = cancelled.get()
        fun checked(block: () -> Unit) { try { block() } catch (e: Exception) { throw if (stop()) ImportFailure("Cancelled.") else e } }
        val photo = kind == MediaKind.PHOTO
        var kindNow = kind
        update(id) { it.copy(status = "Connecting to the device", progress = null) }
        if (!steps.staged(socket, staging, photo)) {
            val out = File(scratch, "item-$id").apply { deleteRecursively(); mkdirs() }
            try {
                update(id) { it.copy(state = ImportState.CONVERTING, status = "Converting", progress = 0f) }
                var prepared: PreparedMedia? = null
                checked { prepared = steps.prepare(source, profile, out) { f -> update(id) { it.copy(progress = f) }; !stop() } }
                if (stop()) throw ImportFailure("Cancelled.")
                val p = prepared!!
                kindNow = p.kind
                update(id) { it.copy(name = p.title, kind = p.kind, state = ImportState.COPYING, status = "Copying", progress = 0f) }
                checked {
                    steps.stage(socket, staging, p.files) { sent, total ->
                        update(id) { it.copy(progress = if (total > 0) sent.toFloat() / total else 0f,
                            status = "Copying · %.1f of %.1f MB".format(sent / 1e6, total / 1e6)) }
                        !stop()
                    }
                }
            } finally { out.deleteRecursively() }
        }
        if (stop()) throw ImportFailure("Cancelled.")
        val destination = kindNow.destination
        update(id) { it.copy(state = ImportState.ADDING, status = "Waiting to add to $destination", progress = null) }
        val committed = synchronized(adding) {
            update(id) { it.copy(status = "Adding to $destination") }
            steps.commit(photo, staging)
        }
        return when (committed) {
            Committed.IMPORTED -> "Added to $destination"
            Committed.ALREADY -> "Already in $destination"
        }
    }

    companion object {
        /** Items worked on at once (as the desktop's media.rs PARALLEL): a conversion takes a core, a copy waits on
         * the guest's replies, so a few overlap well. */
        const val PARALLEL = 4
    }
}

/**
 * The import queues wired to Android: one per process, like [StoreInstaller], so they outlive the activity; while one
 * has work it holds [DownloadService] (the process stays out of the freezer, a notification says so).
 */
internal class MediaImporter private constructor(private val context: Context) {
    private val apps = GuestApps(context)
    private val main = Handler(Looper.getMainLooper())
    private val queues = mutableMapOf<String, MediaQueue>()
    private val posted = AtomicBoolean(false)
    private var holding = false
    /** Posted to the main thread when any queue changes. */
    @Volatile var onChanged: () -> Unit = {}
    /** The worker's commit, set by the activity once it reaches the engine. */
    @Volatile var commit: ((Boolean, String) -> Committed)? = null
    /** The device that runs and its usbmux socket (empty until the USB link is up), set by the activity. */
    @Volatile private var runningRecord: String? = null

    private val steps = object : MediaSteps {
        override fun stagingId(source: MediaSource, profile: String, progress: (Long, Long) -> Boolean): String {
            val digest = MessageDigest.getInstance("SHA-256")
            digest.update("lighttouch-media 1 $profile\n".toByteArray())
            val uri = Uri.parse(source.uri)
            val total = runCatching { context.contentResolver.openAssetFileDescriptor(uri, "r")?.use { it.length } }.getOrNull() ?: -1L
            context.contentResolver.openInputStream(uri)?.use { input ->
                val buffer = ByteArray(1 shl 20); var done = 0L
                while (true) {
                    val n = input.read(buffer); if (n < 0) break
                    digest.update(buffer, 0, n); done += n
                    if (!progress(done, maxOf(total, done))) throw ImportFailure("Cancelled.")
                }
            } ?: throw ImportFailure("The file couldn't be read.")
            return stagingUuid(digest.digest())
        }

        override fun staged(socket: String, id: String, photo: Boolean): Boolean =
            apps.run(socket, listOf("media-staged", "--id", id) + if (photo) listOf("--photo", "1") else emptyList(), 120)
                .optBoolean("staged")

        override fun prepare(source: MediaSource, profile: String, out: File, progress: (Float) -> Boolean): PreparedMedia {
            // The helper reads files, not documents: a copy for the time it takes, removed with `out`.
            val input = File(out, "source." + source.name.substringAfterLast('.', "bin").lowercase().take(8))
            context.contentResolver.openInputStream(Uri.parse(source.uri))?.use { s -> input.outputStream().use { s.copyTo(it) } }
                ?: throw ImportFailure("The file couldn't be read.")
            val renamed = File(out, source.name.replace('/', '_').ifEmpty { input.name })
            if (!input.renameTo(renamed)) throw ImportFailure("Couldn't make room for the conversion.")
            val engine = File(context.applicationInfo.nativeLibraryDir, "libqemu-arm.so").absolutePath
            val result = apps.runRaw(listOf("media-prepare", "--engine", engine, "--in", renamed.absolutePath,
                "--out", File(out, "prepared").absolutePath, "--profile", profile), 3600, { false }) { event ->
                if (event.has("progress") && !progress(event.optDouble("progress").toFloat())) throw ImportFailure("Cancelled.")
            }
            val files = result.optJSONArray("files") ?: throw ImportFailure("The converter gave no files.")
            val kind = when (result.optString("kind")) { "song" -> MediaKind.SONG; "video" -> MediaKind.VIDEO; else -> MediaKind.PHOTO }
            // A song staged as it is points at the copy, which stays until the stage is done.
            return PreparedMedia(kind, result.optString("title"),
                (0 until files.length()).map { files.getJSONArray(it).let { f -> f.getString(0) to f.getString(1) } })
        }

        override fun stage(socket: String, id: String, files: List<Pair<String, String>>, progress: (Long, Long) -> Boolean) {
            val args = mutableListOf("media-stage", "--id", id)
            for ((path, name) in files) { args += listOf("--file", path, "--name", name) }
            var cancelled = false
            apps.run(socket, args, 3600, { cancelled }) { event ->
                if (event.optString("phase") == "upload") cancelled = !progress(event.optLong("sent"), event.optLong("total"))
            }
        }

        override fun commit(photo: Boolean, id: String): Committed =
            (commit ?: throw ImportFailure("The device stopped; start it and retry.")).invoke(photo, id)
    }

    /** The queue of [device], made the first time it's asked for. */
    fun queue(device: DeviceSummary): MediaQueue = synchronized(queues) {
        queues.getOrPut(device.id) {
            val firmware = FirmwareCatalog.firmware(context, device.board, device.build)
            val refusals = MediaKind.entries.mapNotNull { kind -> mediaRefusal(firmware, kind.destination)?.let { kind to it } }.toMap()
            MediaQueue(steps, mediaProfile(device.board), refusals, File(context.cacheDir, "media-import/${device.id}"), ::changed).also { q ->
                q.deviceRunning = { runningRecord == device.id }
            }
        }
    }

    fun snapshot(id: String): ImportSnapshot = synchronized(queues) { queues[id]?.snapshot() } ?: ImportSnapshot()

    /** The device that runs now (null: none) and its socket once its USB link is up. */
    fun follow(record: String?, socket: String?) {
        runningRecord = record
        synchronized(queues) { for ((id, q) in queues) q.socket = if (id == record) socket?.ifEmpty { null } else null }
    }

    private val releaseIfIdle = Runnable {
        if (holding && !busy()) { holding = false; DownloadService.release(context) }
    }

    private fun busy() = synchronized(queues) { queues.values.any { it.snapshot().active } }

    private fun changed() {
        if (posted.compareAndSet(false, true)) main.post {
            posted.set(false)
            // On the main thread, and let go only after a moment idle: a foreground service stopped before it has
            // started takes the app down (ForegroundServiceDidNotStartInTimeException), and an item can fail at once.
            if (busy()) {
                main.removeCallbacks(releaseIfIdle)
                if (!holding) { holding = true; DownloadService.hold(context, "Importing media") }
            } else if (holding) {
                main.removeCallbacks(releaseIfIdle); main.postDelayed(releaseIfIdle, 3000)
            }
            onChanged()
        }
    }

    companion object {
        @Volatile private var instance: MediaImporter? = null
        fun of(context: Context): MediaImporter = instance ?: synchronized(this) {
            instance ?: MediaImporter(context.applicationContext).also { instance = it }
        }

        /** Why [destination] ("Music", "Videos", "Photos") can't be added on [firmware], or null when it can. */
        fun mediaRefusal(firmware: CatalogFirmware?, destination: String): String? {
            if (firmware != null && firmware.prerelease.isEmpty() && destination in firmware.media) return null
            val what = when (destination) { "Music" -> "music"; "Videos" -> "videos"; "Photos" -> "photos"; else -> "media" }
            return "Adding $what isn't supported on ${firmware?.let { "iOS ${it.version}" } ?: "this iOS"} yet."
        }

        /** Why [device] takes no media at all, or null. */
        fun refusal(context: Context, device: DeviceSummary): String? {
            val firmware = FirmwareCatalog.firmware(context, device.board, device.build)
            if (listOf("Music", "Videos", "Photos").any { mediaRefusal(firmware, it) == null }) return null
            return "Adding music, videos and photos isn't supported on ${firmware?.let { "iOS ${it.version}" } ?: "this iOS"} yet."
        }

        /**
         * Documents picked or dropped, folders listed all the way down (hidden entries left out): the media, and how
         * many other files there were.
         */
        fun expand(context: Context, uris: List<Uri>, tree: Boolean): Pair<List<MediaSource>, Int> {
            val out = mutableListOf<MediaSource>(); var other = 0
            fun name(uri: Uri): String = runCatching {
                context.contentResolver.query(uri, arrayOf(android.provider.OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                    if (it.moveToFirst()) it.getString(0) else null
                }
            }.getOrNull() ?: uri.lastPathSegment?.substringAfterLast('/') ?: "file"
            fun walk(treeUri: Uri, documentId: String) {
                val children = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, documentId)
                val columns = arrayOf(DocumentsContract.Document.COLUMN_DOCUMENT_ID, DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                    DocumentsContract.Document.COLUMN_MIME_TYPE)
                val found = mutableListOf<Triple<String, String, String>>()
                context.contentResolver.query(children, columns, null, null, null)?.use { c ->
                    while (c.moveToNext()) found += Triple(c.getString(0), c.getString(1) ?: "", c.getString(2) ?: "")
                }
                for ((id, display, mime) in found.sortedBy { it.second.lowercase() }) {
                    if (display.startsWith(".")) continue
                    if (mime == DocumentsContract.Document.MIME_TYPE_DIR) walk(treeUri, id)
                    else if (MediaKind.fromName(display) != null) out += MediaSource(DocumentsContract.buildDocumentUriUsingTree(treeUri, id).toString(), display)
                    else other++
                }
            }
            for (uri in uris) {
                if (tree) walk(uri, DocumentsContract.getTreeDocumentId(uri))
                else { val n = name(uri); if (MediaKind.fromName(n) != null) out += MediaSource(uri.toString(), n) else other++ }
            }
            return out to other
        }
    }
}
