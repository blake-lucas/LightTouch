package org.lighttouch.android

/**
 * The Tools view's Open in the :engine worker, as the desktop's lighttouch-model open_app.rs: ask SpringBoard, through
 * the guest agent's `launch` (lighttouch.h LT_GUEST_LAUNCH_APP), to open an app or bring it to the front, and say why
 * when it doesn't. The agent takes one request at a time, so Open waits its turn behind network setup, imports or a
 * question about the app in front, and is polled to its end so the slot is free again after. Independent of Android,
 * like MediaCommit, for tests.
 */
internal class OpenApp(
    private val request: (Int, String, Int) -> Array<String>,
    private val poll: (Long) -> Array<String>,
    private val cancel: (Long) -> Unit,
    private val active: () -> Boolean,
    private val now: () -> Long,
    private val sleep: (Long) -> Unit,
) {
    /** Open [bundleId]; null when iOS opened it, else a short sentence for the player. */
    fun open(bundleId: String): String? {
        val settle = now() + SETTLE_MS
        while (true) {
            val reply = launch(bundleId)
            if (reply.problem != null) return reply.problem
            // SpringBoard turns a launch away with 6 while the previous one is still on its way in (an Open right
            // after another): a refusal, so asking again is safe.
            if (reply.state == 3 && reply.status == 6 && now() < settle) { sleep(300); continue }
            return problem(reply.state, reply.status, reply.output)
        }
    }

    private class Reply(val state: Int = 0, val status: Int = 0, val output: String = "", val problem: String? = null)

    /** One `launch` request, admitted when the agent is free and polled to its end. */
    private fun launch(bundleId: String): Reply {
        val deadline = now() + ADMISSION_MS
        var id: Long
        while (true) {
            if (!active()) return Reply(problem = "The device stopped.")
            val admitted = request(LAUNCH_APP, bundleId, LAUNCH_MS)
            id = admitted[0].toLongOrNull() ?: 0L
            if (id != 0L) break
            // LT_BUSY (3) / LT_AGAIN (8): not sent, so asking again is safe.
            when (val status = admitted.getOrElse(2) { "1" }.toIntOrNull()) {
                3, 8 -> if (now() >= deadline) return Reply(problem = if (status == 8) "The guest tools aren't running yet. Try again once iOS is up."
                    else "The guest tools are busy. Try again in a moment.")
                else -> return Reply(problem = admitted[1].ifEmpty { "The guest tools didn't take the request." })
            }
            sleep(100)
        }
        try {
            while (true) {
                if (!active()) return Reply(problem = "The device stopped.")
                val reply = poll(id)
                if (reply.getOrElse(3) { "" }.isNotEmpty()) return Reply(problem = reply[3])
                val state = reply[0].toIntOrNull() ?: 3
                if (state == 1) { sleep(100); continue }
                return Reply(state, reply[1].toIntOrNull() ?: -1, reply.getOrElse(2) { "" })
            }
        } finally { cancel(id) }
    }

    companion object {
        private const val LAUNCH_APP = 11
        private const val ADMISSION_MS = 5_000L
        private const val LAUNCH_MS = 20_000
        private const val SETTLE_MS = 4_000L

        /** Why a finished `launch` (core state, agent status, its output) didn't open the app, or null when it did. */
        fun problem(state: Int, status: Int, output: String): String? {
            // The agent's own explanation (SpringBoard's reason, from guest tools that send one) is its last line.
            val said = output.trim().lines().lastOrNull()?.trim()?.ifEmpty { null }
            return when {
                state == 2 && status == 0 -> null
                state == 5 -> "iOS didn't answer in time. Try again."
                state == 4 -> "Open was cancelled."
                said != null -> "iOS didn't open it: ${said.trimEnd('.')}."
                // Darwin errno from the agent.
                status == -13 -> "iOS is locked. Unlock it first."
                status == -60 -> "SpringBoard didn't answer. Try again."
                status == -78 -> "This iOS version's guest tools can't open apps."
                status < 0 -> "The guest tools couldn't ask SpringBoard (error ${-status})."
                // SpringBoard's own launch errors, the same from iOS 3.1 to 10.3: 3 while the device is locked, 7 for an
                // app it doesn't have (removed since the list was read), 6 while another launch is still under way.
                status == 3 -> "iOS is locked. Unlock it first."
                status == 7 -> "iOS doesn't have that app any more. Refresh the list."
                status == 6 -> "iOS is still opening another app. Try again."
                else -> "SpringBoard didn't open it (error $status)."
            }
        }
    }
}
