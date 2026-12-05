package org.lighttouch.android

/**
 * The media import's last step in the :engine worker, as the desktop's lighttouch-model media_commit.rs: put the
 * bundled itmedia/itphoto into the guest once per session (in 2 KiB chunks the agent assembles), make the staging
 * folder mobile's, and run the helper on the staged item. Only typed operations reach the guest (lighttouch.h's
 * LT_GUEST_MEDIA_*: a staging ID, never a path). Independent of Android, like GuestNetworkOperation, for tests.
 */
internal class MediaCommit(
    private val request: (Int, String, Int) -> Array<String>,
    private val poll: (Long) -> Array<String>,
    private val cancel: (Long) -> Unit,
    private val active: () -> Boolean,
    private val now: () -> Long,
    private val sleep: (Long) -> Unit,
    private val helper: (String) -> ByteArray,
) {
    private val pushed = mutableSetOf<String>()
    private val lock = Object()

    /** A new guest boot: /tmp is empty again. */
    fun newSession() = synchronized(lock) { pushed.clear() }

    /** One operation to its end, waiting while the agent is busy with another (network setup, the app's own requests). */
    private fun operation(kind: Int, argument: String, admissionMs: Long): String {
        val deadline = now() + admissionMs
        var id: Long
        while (true) {
            check(active()) { "The device stopped." }
            val admitted = request(kind, argument, RUN_MS)
            id = admitted[0].toLong()
            if (id != 0L) break
            // LT_BUSY / LT_AGAIN: not sent, so asking again is safe.
            check(admitted.getOrElse(2) { "3" }.toIntOrNull() in listOf(3, 8) && now() < deadline) {
                admitted[1].ifEmpty { "The device's guest tools aren't answering. Restart the device and try again." }
            }
            sleep(100)
        }
        try {
            while (true) {
                check(active()) { "The device stopped." }
                val reply = poll(id)
                check(reply.getOrElse(3) { "" }.isEmpty()) { reply[3] }
                val output = reply.getOrElse(2) { "" }
                when (reply[0].toInt()) {
                    1 -> sleep(100)
                    2 -> if (reply[1] == "0") return output else error(output.trim().lines().lastOrNull()?.ifEmpty { null } ?: "The guest tools refused the step (${reply[1]}).")
                    5 -> error("The device took too long to answer; its result isn't known.")
                    else -> error(output.trim().lines().lastOrNull()?.ifEmpty { null } ?: "The guest tools refused the step (${reply[1]}).")
                }
            }
        } finally { cancel(id) }
    }

    fun commit(photo: Boolean, id: String): Committed = synchronized(lock) {
        val name = if (photo) "itphoto" else "itmedia"
        if (name !in pushed) {
            val binary = try { helper(name) } catch (_: Exception) { error("This build doesn't include the guest media helper ($name).") }
            check(binary.size in 1..1_048_576) { "The bundled media helper $name is invalid." }
            operation(0, "", 120_000)
            var offset = 0
            while (offset < binary.size) {
                val end = minOf(offset + 2048, binary.size)
                val chunk = java.util.Base64.getEncoder().encodeToString(binary.copyOfRange(offset, end))
                operation(if (photo) ITPHOTO_CHUNK else ITMEDIA_CHUNK, "$offset ${if (end == binary.size) 1 else 0} $chunk", 30_000)
                offset = end
            }
            pushed += name
        }
        operation(OWNER, "", 30_000)
        operation(OWNER, id, 30_000)
        val output = try { operation(IMPORT, "${if (photo) "photo" else "music"} $id", 30_000) } catch (e: IllegalStateException) {
            // itphoto reached this only past a receipt saying the photo was saved, but on iOS 4 its asset lookup never
            // answers: the photo was imported before.
            if (photo && e.message?.contains("cannot inspect the saved photo") == true) return Committed.ALREADY
            throw e
        }
        when (output.trimEnd().lines().lastOrNull()?.trim()) {
            "imported" -> Committed.IMPORTED
            "already-imported" -> Committed.ALREADY
            else -> error(if (photo) "Photos didn't confirm the import. Check Saved Photos before importing it again."
                else "The music library didn't confirm the import.")
        }
    }

    companion object {
        private const val RUN_MS = 65_000
        const val ITMEDIA_CHUNK = 13
        const val ITPHOTO_CHUNK = 14
        const val OWNER = 15
        const val IMPORT = 16
    }
}
