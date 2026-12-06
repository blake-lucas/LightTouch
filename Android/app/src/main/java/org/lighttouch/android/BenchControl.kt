package org.lighttouch.android

import android.content.Intent
import android.os.SystemClock
import android.util.Log
import java.io.File

/**
 * Benchmark control over ADB, in debuggable builds only (tools/bench drives it): the same verbs the desktop's
 * `lighttouch run --control` takes, so one harness runs a test matrix on both.
 *
 *   adb shell am start --activity-single-top -n org.lighttouch.android/.MainActivity \
 *       -a org.lighttouch.android.BENCH --es cmd CMD [--es arg ARG]
 *
 * CMD: select RECORD | start | stop | status | button "N down|up|press" | tap "X Y" | swipe "X0 Y0 X1 Y1 MS" |
 * launch BUNDLE_ID | frontmost | lockstatus | frames "start NAME" | frames stop | scaling "METHOD [MULTIPLE]" |
 * view device|fullscreen | install "IPA BUNDLE_ID" | uninstall BUNDLE_ID | storage | savestate | states |
 * loadstate ID | statejob | import "PATH…" | imports | tools TAB | upload PATH. Coordinates are the guest screen's, normalized (0..1, y down). Every command answers with
 * one logcat line, tag LTBench: "CMD -> RESULT". `frames start NAME` keeps appending the engine's frame timeline
 * (`sequence published_ns presented_ns present_work_ns`, CLOCK_MONOTONIC) to files/bench/NAME.frames until `frames
 * stop`. `install` takes an IPA path the app can read (files/…); `storage` answers the engine's NAND counters
 * (read ops/bytes/ns, write ops/bytes/ns, erase ops/ns). `scaling` sets Settings › Screen scaling (SMOOTH, SHARP, CRISP
 * or PIXEL_PERFECT). `savestate` saves the running device as the States menu does and `loadstate` loads one of
 * `states` (id name bytes per line) into it; `statejob` is the save or load under way, or the last outcome. `import`
 * queues files the app can read (files/…, space-separated) for the Tools page's media import and `imports` answers its
 * queue (state and status per item); `tools TAB` opens the Tools page there; `upload PATH` copies a file into the Files
 * tab's folder, as its upload button does.
 */
internal class BenchControl(private val host: Host, private val dir: File) {
    interface Host {
        val engine: IEngine?
        val status: String
        val displayAsleep: Boolean
        /** A save state is loading (the screen shows its picture). */
        val restoringState: Boolean
        fun select(id: String)
        fun start()
        fun stop()
        fun scaling(method: ScreenScaling, multiple: Int)
        /** Settings > Location: the set position and Live GPS, as the page sets them (Live GPS needs the permission). */
        fun location(latitude: Double, longitude: Double, live: Boolean)
        fun fullscreen(on: Boolean)
        /** The running guest's usbmux socket, or null. */
        val muxSocket: String?
        val apps: GuestApps
        val saveStates: SaveStatesController
        val recordId: String?
        fun saveState()
        fun loadState(state: SaveStateSummary)
        fun importMedia(paths: List<File>)
        fun imports(): String
        fun tools(tab: String)
        fun upload(file: File)
    }

    @Volatile private var recording: Thread? = null

    fun handle(intent: Intent) {
        val cmd = intent.getStringExtra("cmd") ?: return
        val arg = intent.getStringExtra("arg") ?: ""
        // Off the main thread: guest requests and gestures wait.
        Thread({ answer("$cmd $arg".trim(), try { run(cmd, arg) } catch (e: Exception) { "error: ${e.message}" }) }, "bench-$cmd").start()
    }

    private fun answer(command: String, result: String) {
        Log.i(TAG, "$command -> $result")
    }

    private fun engine(): IEngine = host.engine ?: error("no engine worker")

    private fun run(cmd: String, arg: String): String = when (cmd) {
        "select" -> { onMain { host.select(arg) }; "ok" }
        "start" -> { onMain { host.start() }; "ok" }
        "stop" -> { onMain { host.stop() }; "ok" }
        "status" -> "state=${host.status} asleep=${host.displayAsleep} restoring=${host.restoringState}"
        "button" -> {
            val (button, how) = arg.split(" ").let { it[0].toInt() to it.getOrElse(1) { "press" } }
            if (how != "up") engine().button(button, true)
            if (how == "press") Thread.sleep(100)
            if (how != "down") engine().button(button, false)
            "ok"
        }
        "tap" -> {
            val (x, y) = arg.split(" ").map { it.toFloat() }
            touch(0, x, y); Thread.sleep(150); touch(2, x, y)
        }
        "swipe" -> {
            val v = arg.split(" ").map { it.toFloat() }
            val steps = 15
            var result = touch(0, v[0], v[1])
            for (i in 1..steps) {
                Thread.sleep((v[4] / steps).toLong())
                val f = i.toFloat() / steps
                result = touch(1, v[0] + (v[2] - v[0]) * f, v[1] + (v[3] - v[1]) * f)
            }
            touch(2, v[2], v[3]).ifEmpty { result }
        }
        "launch" -> guest(LAUNCH_APP, arg, 15000)
        // The Tools view's Open (OpenApp in the worker): "opened" or why not.
        "open" -> engine().openApp(arg).ifEmpty { "opened" }
        "frontmost" -> guest(FRONTMOST, "", 5000)
        "lockstatus" -> guest(LOCK_STATUS, "", 5000)
        "frames" -> frames(arg)
        "scaling" -> {
            val parts = arg.split(" ")
            val method = ScreenScaling.entries.firstOrNull { it.name == parts[0] } ?: return "error: no method ${parts[0]}"
            onMain { host.scaling(method, parts.getOrNull(1)?.toIntOrNull() ?: 0) }; "ok"
        }
        "view" -> { onMain { host.fullscreen(arg == "fullscreen") }; "ok" }
        // "LAT LON [live]": Settings > Location; "gps": the worker's Live GPS state and iOS's GPS session.
        "location" -> {
            val parts = arg.split(" ").filter { it.isNotEmpty() }
            val (latitude, longitude) = parts.take(2).map { it.toDouble() }
            onMain { host.location(latitude, longitude, parts.getOrNull(2) == "live") }; "ok"
        }
        "gps" -> engine().locationState().let { b -> b.keySet().sorted().joinToString(" ") { "$it=${b.get(it)}" } }
        "install" -> {
            val (ipa, bundle) = arg.split(" ").let { it[0] to it[1] }
            host.apps.install(host.muxSocket ?: error("no guest"), File(ipa), bundle, { false }) { }.toString()
        }
        "uninstall" -> host.apps.uninstall(host.muxSocket ?: error("no guest"), arg).toString()
        "storage" -> engine().frameStats(Long.MAX_VALUE).getLongArray("storage")?.joinToString(" ") ?: "error: no counters"
        "savestate" -> { onMain { host.saveState() }; "ok" }
        "states" -> states().joinToString(";") { "${it.id} ${it.name} ${it.bytes}" }.ifEmpty { "none" }
        "loadstate" -> {
            val state = states().firstOrNull { it.id == arg } ?: return "error: no state $arg"
            onMain { host.loadState(state) }; "ok"
        }
        "statejob" -> host.saveStates.job?.let { "${it.label} ${it.done}/${it.total}" } ?: "idle"
        "import" -> { host.importMedia(arg.split(" ").filter { it.isNotEmpty() }.map(::File)); "ok" }
        "imports" -> host.imports()
        "tools" -> { onMain { host.tools(arg) }; "ok" }
        "upload" -> { onMain { host.upload(File(arg)) }; "ok" }
        else -> "error: unknown command"
    }.ifEmpty { "ok" }

    private fun states(): List<SaveStateSummary> =
        engine().states(host.recordId ?: error("no device selected")).map { SaveStateSummary.of(it) }

    private fun touch(phase: Int, x: Float, y: Float): String =
        // width -1: the coordinates are already normalized guest ones
        engine().touch(SystemClock.uptimeMillis() * 1_000_000, intArrayOf(1), intArrayOf(phase), floatArrayOf(x, y), -1, -1, 0)

    private fun guest(operation: Int, argument: String, timeoutMs: Int): String {
        val worker = engine()
        val request = worker.guestRequest(operation, argument, timeoutMs)
        request.getString("error")?.takeIf { it.isNotEmpty() }?.let { return "error: $it" }
        val id = request.getLong("requestId")
        val deadline = SystemClock.uptimeMillis() + timeoutMs + 2000
        while (SystemClock.uptimeMillis() < deadline) {
            val poll = worker.guestPoll(id)
            val state = poll.getInt("state")
            if (state >= 2) return "state=$state status=${poll.getInt("guestStatus")} output=${poll.getString("output")?.trim()}"
            Thread.sleep(100)
        }
        worker.guestCancel(id)
        return "error: no answer"
    }

    private fun frames(arg: String): String {
        val parts = arg.split(" ")
        recording?.interrupt(); recording?.join(2000); recording = null
        if (parts[0] != "start") return "stopped"
        val name = parts.getOrNull(1)?.takeIf { it.matches(Regex("[A-Za-z0-9._-]+")) } ?: return "error: frames start NAME"
        dir.mkdirs()
        val file = File(dir, "$name.frames")
        val worker = engine()
        recording = Thread({
            var since = Long.MAX_VALUE
            file.bufferedWriter().use { out ->
                try {
                    while (!Thread.currentThread().isInterrupted) {
                        val stats = worker.frameStats(if (since == Long.MAX_VALUE) 0 else since)
                        val frames = stats.getLongArray("frames") ?: LongArray(0)
                        // quads: sequence, published, presented, presenter work; the first poll only sets the start
                        var i = 0
                        while (i + 3 < frames.size) {
                            if (since != Long.MAX_VALUE) out.write("${frames[i]} ${frames[i + 1]} ${frames[i + 2]} ${frames[i + 3]}\n")
                            i += 4
                        }
                        if (frames.size >= 4) since = frames[frames.size - 4]
                        else if (since == Long.MAX_VALUE) since = 0
                        out.flush()
                        Thread.sleep(250)
                    }
                } catch (_: InterruptedException) {
                } catch (e: Exception) { answer("frames", "error: ${e.message}") }
            }
        }, "bench-frames").apply { start() }
        return "recording ${file.name}"
    }

    private fun onMain(block: () -> Unit) {
        val done = java.util.concurrent.CountDownLatch(1)
        android.os.Handler(android.os.Looper.getMainLooper()).post { try { block() } finally { done.countDown() } }
        done.await()
    }

    companion object {
        const val ACTION = "org.lighttouch.android.BENCH"
        const val TAG = "LTBench"
        private const val FRONTMOST = 1
        private const val LAUNCH_APP = 11
        private const val LOCK_STATUS = 12
    }
}
