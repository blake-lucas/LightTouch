package org.lighttouch.android

import android.content.Context
import android.graphics.BitmapFactory
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.*
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.atomic.AtomicLong

/*
 * The Tools page for the current device: Import (music, videos and photos, each routed by its kind; the queue is
 * MediaImporter's and outlives the page), Files (the media area, apps' documents, the whole file system on a
 * jailbroken device), Apps (every app, iOS's own included), Info (iOS's own values as a developer's table while it
 * runs, the record's facts), Logs (the device's system log and kernel console) and, on a jailbroken device, SSH. The same tabs as the desktop's Tools panel. Guest work goes
 * through the app-service helper (lt_appservice), as the Legacy Store's does.
 */

enum class ToolsTab(val title: String) { IMPORT("Import"), FILES("Files"), APPS("Apps"), INFO("Info"), LOGS("Logs"), SSH("SSH") }

/** A long-running helper (serve, syslog-follow, forward): JSON lines out, requests in, ended by closing its input. */
internal class HelperProcess(context: Context, args: List<String>, private val onLine: (JSONObject) -> Unit, private val onExit: (String?) -> Unit) {
    private val process: Process = ProcessBuilder(listOf(File(context.applicationInfo.nativeLibraryDir, "liblt_appservice.so").absolutePath) + args)
        .apply { environment()["LD_LIBRARY_PATH"] = context.applicationInfo.nativeLibraryDir }.start()
    private val writer = process.outputStream.bufferedWriter()

    init {
        Thread({
            var error: String? = null
            runCatching {
                process.inputStream.bufferedReader().useLines { lines ->
                    for (line in lines) {
                        val value = runCatching { JSONObject(line) }.getOrNull() ?: continue
                        if (value.has("error") && !value.has("id")) error = value.optString("error")
                        onLine(value)
                    }
                }
            }
            process.waitFor()
            onExit(error)
        }, "tools-helper").apply { isDaemon = true; start() }
        Thread({ runCatching { process.errorStream.readBytes() } }, "tools-helper-err").apply { isDaemon = true; start() }
    }

    fun send(request: JSONObject) = synchronized(writer) { runCatching { writer.write(request.toString()); writer.newLine(); writer.flush() } }

    fun stop() {
        runCatching { writer.close() }
        Thread({ if (!process.waitFor(2, java.util.concurrent.TimeUnit.SECONDS)) process.destroy() }, "tools-helper-stop").start()
    }
}

/** An app on the device (the Apps tab): user apps first, then iOS's own. */
data class DeviceApp(val bundleId: String, val name: String, val version: String?, val system: Boolean)

/** A Files tab entry. */
data class GuestFile(val name: String, val size: Long, val directory: Boolean)

/** Where the Files tab is: media, root, or an app's documents (its bundle ID and name). */
data class FilesLocation(val kind: String, val bundleId: String = "", val name: String = "") {
    val label get() = when (kind) { "root" -> "Whole file system"; "app" -> "$name documents"; else -> "Media" }
    val home get() = if (kind == "app") "/Documents" else "/"
}

/** The Tools page's state for the device on screen; reset when another device comes on screen. */
/** Lines the device log keeps, and how long new lines are collected before the list shows them. */
private const val LOG_KEPT = 5000
private const val LOG_BATCH_MS = 100L

internal class DeviceToolsModel(private val context: Context, private val socket: () -> String?) {
    private val main = android.os.Handler(android.os.Looper.getMainLooper())
    private val apps = GuestApps(context)
    private var record = ""
    private var followedSocket: String? = null

    // The page opens on the tab it was last left on (kept across app restarts).
    private val prefs = context.getSharedPreferences("tools", Context.MODE_PRIVATE)
    var tab: ToolsTab
        get() = tabState
        set(value) { tabState = value; prefs.edit().putString("tab", value.name).apply() }
    private var tabState by mutableStateOf(prefs.getString("tab", null)?.let { n -> ToolsTab.entries.firstOrNull { it.name == n } } ?: ToolsTab.IMPORT)
    var facts by mutableStateOf<Result<List<Pair<String, String>>>?>(null)
    var deviceApps by mutableStateOf<Result<List<DeviceApp>>?>(null)
    /** The app Open asked for, until iOS answers (one at a time), and why the last Open didn't open its app. */
    var opening by mutableStateOf<String?>(null)
    var openProblem by mutableStateOf<String?>(null)
    private var appsAsked = false
    var jailbroken by mutableStateOf<Boolean?>(null)
    val icons = mutableStateMapOf<String, ImageBitmap?>()
    private val iconsAsked = mutableSetOf<String>()
    /** Icons still to fetch, one helper run at a time, so a long list of apps doesn't start a helper per icon at once. */
    private val iconQueue = ArrayDeque<Pair<String, String>>()
    private var iconWorker = false

    // Files.
    var location by mutableStateOf(FilesLocation("media"))
    var path by mutableStateOf("/")
    var entries by mutableStateOf<List<GuestFile>?>(null)
    var filesLoading by mutableStateOf(false)
    var filesError by mutableStateOf<String?>(null)
    var filesNotice by mutableStateOf<String?>(null)
    var transfer by mutableStateOf<Pair<String, Pair<Long, Long>>?>(null)
    val selected = mutableStateListOf<String>()
    private var session: HelperProcess? = null
    private val nextId = AtomicLong(0)
    private val waiting = mutableMapOf<Long, (JSONObject) -> Unit>()

    // Logs.
    val log = mutableStateListOf<String>()
    /** The Logs tab shows the kernel console instead of iOS's system log. */
    var logKernel by mutableStateOf(false)
    var logError by mutableStateOf<String?>(null)
    private var follower: HelperProcess? = null
    var kernel by mutableStateOf("")

    // SSH.
    var forwardPort by mutableStateOf<Int?>(null)
    var forwardConnections by mutableIntStateOf(0)
    var forwardError by mutableStateOf<String?>(null)
    private var forwarder: HelperProcess? = null

    /** Follow the device on screen and its running guest's socket (called as the activity polls). */
    fun follow(id: String, current: String?) {
        if (id != record) {
            record = id; icons.clear(); iconsAsked.clear(); synchronized(iconQueue) { iconQueue.clear() }; jailbroken = null; selected.clear()
            location = FilesLocation("media"); path = "/"; stopLog(); log.clear(); stopForward()
        }
        if (current != followedSocket) {
            followedSocket = current
            facts = null; deviceApps = null; appsAsked = false; openProblem = null; entries = null; filesError = null; transfer = null
            session?.stop(); session = null; synchronized(waiting) { waiting.clear() }
            stopLog(); logError = null
            if (current == null) stopForward()
        }
    }

    val running get() = followedSocket != null

    private fun background(name: String, work: () -> Unit) = Thread(work, name).start()

    fun checkJailbreak() {
        val s = socket() ?: return
        if (jailbroken != null) return
        jailbroken = false
        background("tools-jailbreak") {
            val root = runCatching { apps.run(s, listOf("jailbroken"), 60).optBoolean("root") }.getOrDefault(false)
            main.post { jailbroken = root }
        }
    }

    /** Ask the device for its values; [board] names the emulated machine. */
    fun loadFacts(board: String, force: Boolean = false) {
        val s = socket() ?: return
        if (facts != null && !force) return
        facts = null
        background("tools-facts") {
            val result = runCatching {
                val rows = apps.run(s, listOf("facts", "--board", board), 60).optJSONArray("rows") ?: JSONArray()
                (0 until rows.length()).map { rows.getJSONArray(it).let { r -> r.getString(0) to r.getString(1) } }
            }
            main.post { facts = result }
        }
    }

    /** Every app on the device (again when [force]; the list shown stays until the new one comes). */
    fun loadApps(force: Boolean = false) {
        val s = socket() ?: return
        if (appsAsked && !force) return
        appsAsked = true
        background("tools-apps") {
            val result = runCatching {
                val list = apps.run(s, listOf("apps"), 90).optJSONArray("apps") ?: JSONArray()
                (0 until list.length()).map { list.getJSONObject(it) }.map {
                    DeviceApp(it.optString("bundle_id"), it.optString("name").ifEmpty { it.optString("bundle_id") },
                        it.optString("version").takeIf { v -> v.isNotEmpty() && v != "null" }, it.optBoolean("system"))
                }
            }
            main.post { deviceApps = result }
        }
    }

    fun icon(bundleId: String): ImageBitmap? {
        val s = socket()
        if (s != null && iconsAsked.add(bundleId)) {
            val start = synchronized(iconQueue) { iconQueue.addLast(s to bundleId); !iconWorker.also { iconWorker = true } }
            if (start) background("tools-icons") {
                while (true) {
                    val (socket, id) = synchronized(iconQueue) { iconQueue.removeFirstOrNull() ?: run { iconWorker = false; null } } ?: break
                    val bitmap = runCatching {
                        apps.run(socket, listOf("icon", "--bundle-id", id), 30).optString("png").takeIf { it.isNotEmpty() && it != "null" }?.let {
                            val bytes = android.util.Base64.decode(it, android.util.Base64.DEFAULT)
                            BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
                        }
                    }.getOrNull()
                    main.post { icons[id] = bitmap }
                }
            }
        }
        return icons[bundleId]
    }

    // ---- Files.

    private fun request(op: String, fill: JSONObject.() -> Unit = {}, done: (JSONObject) -> Unit) {
        val s = socket() ?: return
        val helper = session ?: HelperProcess(context, listOf("serve", "--socket", s), { line ->
            val id = line.optLong("id", -1)
            if (id < 0) return@HelperProcess
            line.optJSONArray("progress")?.let { p -> main.post { transfer = transfer?.let { it.first to (p.getLong(0) to p.getLong(1)) } }; return@HelperProcess }
            val callback = synchronized(waiting) { waiting.remove(id) } ?: return@HelperProcess
            main.post { callback(line) }
        }, { error -> main.post {
            session = null
            val pending = synchronized(waiting) { waiting.values.toList().also { waiting.clear() } }
            val failure = JSONObject().put("error", error ?: "The device's file service stopped.")
            for (callback in pending) callback(failure)
        } }).also { session = it }
        val id = nextId.incrementAndGet()
        synchronized(waiting) { waiting[id] = done }
        helper.send(JSONObject().put("id", id).put("op", op).put("location", location.kind).put("bundle_id", location.bundleId).apply(fill))
    }

    fun openLocation(next: FilesLocation) { location = next; selected.clear(); filesNotice = null; open(next.home) }

    fun open(next: String) {
        filesLoading = true; filesError = null
        request("list", { put("path", next) }) { reply ->
            filesLoading = false
            if (reply.has("error")) { filesError = reply.optString("error"); return@request }
            val list = reply.optJSONObject("result")?.optJSONArray("entries") ?: JSONArray()
            path = next; selected.clear()
            entries = (0 until list.length()).map { list.getJSONObject(it) }.map { GuestFile(it.optString("name"), it.optLong("size"), it.optBoolean("directory")) }
        }
    }

    fun refresh() = open(path)
    val canGoUp get() = path != "/" && path != location.home
    fun up() { val parent = path.trimEnd('/').substringBeforeLast('/', ""); open(parent.ifEmpty { "/" }) }
    fun join(name: String) = if (path.endsWith("/")) path + name else "$path/$name"

    private fun operation(label: String, op: String, fill: JSONObject.() -> Unit, notice: (JSONObject) -> String? = { null }, after: () -> Unit = {}) {
        if (transfer != null) return
        transfer = label to (0L to 0L); filesError = null; filesNotice = null
        request(op, fill) { reply ->
            transfer = null
            if (reply.has("error")) filesError = reply.optString("error") else filesNotice = notice(reply)
            after(); refresh()
        }
    }

    fun makeFolder(name: String) = operation("Making the folder", "mkdir", { put("path", join(name.trim())) })
    fun rename(from: String, to: String) = operation("Renaming", "rename", { put("from", join(from)); put("to", join(to.trim())) })
    fun delete(names: List<String>) = operation("Deleting", "delete", { put("paths", JSONArray(names.map(::join))) })
    fun cancelTransfer() { session?.send(JSONObject().put("op", "cancel")) }

    /** Local copies (of picked documents) into the folder shown; removed afterwards. */
    fun upload(copies: List<File>, cleanup: () -> Unit) = operation("Copying to the device", "upload",
        { put("paths", JSONArray(copies.map { it.absolutePath })); put("into", path) },
        { "Copied ${copies.size} item${if (copies.size == 1) "" else "s"} to the device" }, cleanup)

    /** Entries of the folder shown into a local folder; `deliver` gets the files written (to hand to the picked folder). */
    fun download(names: List<String>, into: File, deliver: (List<File>) -> Unit) = operation("Saving to this phone", "download",
        { put("paths", JSONArray(names.map(::join))); put("into", into.absolutePath) },
        { reply -> val written = reply.optJSONObject("result")?.optJSONArray("written") ?: JSONArray()
            deliver((0 until written.length()).map { File(written.getString(it)) }); null })

    // ---- Logs.

    // iOS's log relay first sends everything it has kept since boot. Posted one line at a time, that backlog played back
    // like a burst of live activity (each line a recomposition, a filter pass and a scroll), so lines are collected and
    // handed to the list together, at most every LOG_BATCH_MS: the backlog appears at once and live lines still follow.
    private val logPending = ArrayList<String>()
    private var logFlushPosted = false
    private val logFlush = Runnable {
        val batch = synchronized(logPending) { logFlushPosted = false; ArrayList(logPending).also { logPending.clear() } }
        log.addAll(if (batch.size > LOG_KEPT) batch.subList(batch.size - LOG_KEPT, batch.size) else batch)
        if (log.size > LOG_KEPT) log.removeRange(0, log.size - LOG_KEPT)
    }

    fun followLog() {
        val s = socket() ?: return
        if (follower != null || logError != null) return
        follower = HelperProcess(context, listOf("syslog-follow", "--socket", s), { line ->
            line.optString("line").takeIf { it.isNotEmpty() }?.let { text ->
                synchronized(logPending) {
                    logPending += text
                    if (!logFlushPosted) { logFlushPosted = true; main.postDelayed(logFlush, LOG_BATCH_MS) }
                }
            }
        }, { error -> main.post { follower = null; if (error != null) logError = error } })
    }

    fun stopLog() {
        follower?.stop(); follower = null
        main.removeCallbacks(logFlush); synchronized(logPending) { logPending.clear(); logFlushPosted = false }
    }

    fun refreshKernel() = background("tools-kernel") {
        val text = runCatching { Logs.tail(Logs.files(File(context.filesDir, "logs"), "guest-serial"), 256 * 1024) }.getOrDefault("")
        main.post { kernel = text }
    }

    // ---- SSH.

    fun startForward(port: Int) {
        val s = socket() ?: return
        stopForward(); forwardError = null
        forwarder = HelperProcess(context, listOf("forward", "--socket", s, "--port", port.toString(), "--key", File(context.filesDir, "ssh_host_key").path), { line ->
            main.post {
                if (line.has("listening")) forwardPort = line.optInt("listening")
                if (line.has("connections")) forwardConnections = line.optInt("connections")
            }
        }, { error -> main.post { forwarder = null; forwardPort = null; forwardConnections = 0; if (error != null) forwardError = error } })
    }

    fun stopForward() { forwarder?.stop(); forwarder = null; forwardPort = null; forwardConnections = 0 }
}

/** What the page asks of the activity: the pickers, and the store's install and removal. */
internal interface ToolsActions {
    fun importFiles()
    fun importFolder()
    fun uploadFiles()
    fun saveFiles(names: List<String>)
    fun saveLog(text: String, kernel: Boolean)
    fun openApp(bundleId: String)
}

@OptIn(androidx.compose.ui.ExperimentalComposeUiApi::class)
@Composable
internal fun ToolsScreen(device: DeviceSummary, model: DeviceToolsModel, store: StoreModel, importer: MediaImporter,
                         actions: ToolsActions, onClose: () -> Unit) {
    BackHandler(onBack = onClose)
    val context = androidx.compose.ui.platform.LocalContext.current
    if (model.running) LaunchedEffect(model.running) { model.checkJailbreak() }
    val jailbroken = model.jailbroken == true || remember(device.id) { preparedJailbroken(context, device.id) }
    val tabs = ToolsTab.entries.filter { it != ToolsTab.SSH || jailbroken }
    val shownTab = if (model.tab in tabs) model.tab else ToolsTab.IMPORT
    Surface(Modifier.fillMaxSize().semantics { testTagsAsResourceId = true }.testTag("tools"), color = MaterialTheme.colorScheme.background) {
        Column(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
            Row(Modifier.fillMaxWidth().height(64.dp).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = onClose, modifier = Modifier.testTag("tools_back")) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
                Column(Modifier.weight(1f)) {
                    Text("Tools", style = MaterialTheme.typography.titleLarge, maxLines = 1)
                    Text(device.name, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
            // Fixed tabs sharing the width: all six fit a phone (each needs about 56 dp), none hides past the edge.
            TabRow(tabs.indexOf(shownTab), Modifier.padding(horizontal = 4.dp).testTag("tools_tabs"),
                containerColor = androidx.compose.ui.graphics.Color.Transparent, divider = {}) {
                for (tab in tabs) Tab(shownTab == tab, { model.tab = tab }, Modifier.testTag("tools_tab_" + tab.name.lowercase()),
                    text = { Text(tab.title, maxLines = 1, softWrap = false, overflow = TextOverflow.Visible) })
            }
            Box(Modifier.weight(1f).fillMaxWidth()) {
                when (shownTab) {
                    ToolsTab.IMPORT -> ImportTab(device, model, importer, actions)
                    ToolsTab.FILES -> FilesTab(model, store, actions)
                    ToolsTab.APPS -> AppsTab(model, store, actions)
                    ToolsTab.INFO -> {
                        LaunchedEffect(model.running) { model.loadFacts(device.board) }
                        DeviceInfo(device, model.running, model.facts) { model.loadFacts(device.board, force = true) }
                    }
                    ToolsTab.LOGS -> LogsTab(model, actions)
                    ToolsTab.SSH -> SshTab(model)
                }
            }
        }
    }
}

/** Whether a prepared device carries the jailbreak (afc2 and Cydia), from its lock file. */
internal fun preparedJailbroken(context: Context, id: String): Boolean = runCatching {
    File(context.filesDir, "library/records/$id/base/device.lock.json").readText().lowercase().let { it.contains("cydia") || it.contains("\"jailbreak\"") }
}.getOrDefault(false)

@Composable
private fun StoppedHint(text: String) {
    Row(Modifier.padding(16.dp).fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(MaterialTheme.colorScheme.surfaceContainer).padding(16.dp),
        verticalAlignment = Alignment.CenterVertically) {
        Icon(LtIcons.Power, null, Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.width(12.dp))
        Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

private fun kindIcon(kind: MediaKind): ImageVector = when (kind) { MediaKind.SONG -> LtIcons.Music; MediaKind.VIDEO -> LtIcons.Movie; MediaKind.PHOTO -> LtIcons.Photo }

// ---- Import.

@Composable
private fun ImportTab(device: DeviceSummary, model: DeviceToolsModel, importer: MediaImporter, actions: ToolsActions) {
    val context = androidx.compose.ui.platform.LocalContext.current
    val refusal = remember(device.id) { MediaImporter.refusal(context, device) }
    var tick by remember { mutableIntStateOf(0) }
    DisposableEffect(importer) { val previous = importer.onChanged; importer.onChanged = { previous(); tick++ }; onDispose { importer.onChanged = previous } }
    val snapshot = remember(tick, device.id) { importer.snapshot(device.id) }
    val usable = refusal == null && model.running
    val colors = MaterialTheme.colorScheme
    LazyColumn(Modifier.fillMaxSize().testTag("tools_import"), contentPadding = PaddingValues(16.dp)) {
        item {
            Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(colors.surfaceContainer)
                .border(BorderStroke(1.5.dp, colors.outline), RoundedCornerShape(20.dp)).padding(vertical = 20.dp, horizontal = 16.dp),
                horizontalAlignment = Alignment.CenterHorizontally) {
                Row(horizontalArrangement = Arrangement.spacedBy(28.dp)) {
                    for (kind in MediaKind.entries) Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        Box(Modifier.size(44.dp).background(colors.primary.copy(alpha = if (usable) 0.14f else 0.06f), CircleShape), contentAlignment = Alignment.Center) {
                            Icon(kindIcon(kind), null, Modifier.size(22.dp), tint = colors.primary.copy(alpha = if (usable) 1f else 0.45f))
                        }
                        Text(kind.destination, Modifier.padding(top = 6.dp), style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant)
                    }
                }
                Spacer(Modifier.height(14.dp))
                Text("Add music, videos and photos", style = MaterialTheme.typography.titleSmall)
                Spacer(Modifier.height(10.dp))
                when {
                    refusal != null -> Text(refusal, style = MaterialTheme.typography.bodySmall, color = LtColors.Warning, textAlign = TextAlign.Center)
                    !model.running -> Text("Start the device to import.", style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                    else -> Row(verticalAlignment = Alignment.CenterVertically) {
                        Button(onClick = actions::importFiles, modifier = Modifier.testTag("import_files")) { Text("Choose files…") }
                        TextButton(onClick = actions::importFolder, modifier = Modifier.testTag("import_folder")) { Text("Choose a folder…") }
                    }
                }
            }
        }
        if (snapshot.items.isEmpty() && snapshot.skipped == 0) {
            item {
                Text("Songs go to Music, movies to Videos and pictures to Photos. Files iOS can't play are converted first; importing the same file again doesn't add it twice.",
                    Modifier.padding(top = 14.dp, start = 4.dp, end = 4.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
            }
        } else {
            item {
                Row(Modifier.fillMaxWidth().padding(top = 12.dp, start = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                    val total = snapshot.items.size
                    Text(if (snapshot.active) "Importing · ${snapshot.finished} of $total done" else "$total item${if (total == 1) "" else "s"}",
                        Modifier.weight(1f), style = MaterialTheme.typography.labelLarge, color = colors.primary)
                    if (snapshot.items.any { !it.active }) TextButton(onClick = { importer.queue(device).clearFinished() }) { Text("Clear finished") }
                }
                if (snapshot.skipped > 0) Text("${snapshot.skipped} file${if (snapshot.skipped == 1) "" else "s"} skipped: not music, videos or photos.",
                    Modifier.padding(start = 4.dp, bottom = 4.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
            }
            items(snapshot.items, key = { it.id }) { item -> ImportRow(item, importer.queue(device)) }
        }
    }
}

@Composable
private fun ImportRow(item: ImportItem, queue: MediaQueue) {
    val colors = MaterialTheme.colorScheme
    Row(Modifier.padding(vertical = 3.dp).fillMaxWidth().clip(RoundedCornerShape(14.dp)).background(colors.surfaceContainer)
        .padding(horizontal = 10.dp, vertical = 8.dp).testTag("import_item"), verticalAlignment = Alignment.CenterVertically) {
        val (fill, tint) = when (item.state) {
            ImportState.FAILED -> colors.errorContainer to colors.onErrorContainer
            ImportState.DONE -> colors.surfaceContainerHighest to colors.onSurfaceVariant
            else -> colors.primaryContainer to colors.onPrimaryContainer
        }
        Box(Modifier.size(36.dp).background(fill, RoundedCornerShape(10.dp)), contentAlignment = Alignment.Center) {
            Icon(kindIcon(item.kind), null, Modifier.size(18.dp), tint = tint)
        }
        Spacer(Modifier.width(10.dp))
        Column(Modifier.weight(1f)) {
            Text(item.name, style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            val status = if (item.state in listOf(ImportState.CHECKING, ImportState.CONVERTING) && (item.progress ?: 0f) > 0f)
                "${item.status} · ${(item.progress!! * 100).toInt()}%" else item.status
            Text(status, style = MaterialTheme.typography.bodySmall, color = if (item.state == ImportState.FAILED) colors.error else colors.onSurfaceVariant)
            if (item.active && item.state != ImportState.WAITING) {
                Spacer(Modifier.height(4.dp))
                val p = item.progress
                if (p != null) LinearProgressIndicator({ p }, Modifier.fillMaxWidth()) else LinearProgressIndicator(Modifier.fillMaxWidth())
            }
        }
        when {
            item.cancellable -> IconButton(onClick = { queue.cancel(item.id) }) { Icon(Icons.Filled.Close, "Cancel") }
            item.state == ImportState.FAILED && !item.finalFailure -> TextButton(onClick = { queue.retry(item.id) }) { Text("Retry") }
            item.state == ImportState.DONE -> Icon(Icons.Filled.Check, null, Modifier.padding(12.dp).size(20.dp), tint = colors.primary)
        }
    }
}

// ---- Files.

@OptIn(androidx.compose.foundation.ExperimentalFoundationApi::class)
@Composable
private fun FilesTab(model: DeviceToolsModel, store: StoreModel, actions: ToolsActions) {
    if (!model.running) { StoppedHint("Start the device to browse its files."); return }
    LaunchedEffect(model.running) { if (model.entries == null) model.openLocation(model.location) }
    val colors = MaterialTheme.colorScheme
    var newFolder by remember { mutableStateOf<String?>(null) }
    var renaming by remember { mutableStateOf<String?>(null) }
    var confirmDelete by remember { mutableStateOf<List<String>?>(null) }
    val busy = model.transfer != null
    Column(Modifier.fillMaxSize().padding(horizontal = 8.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            var menu by remember { mutableStateOf(false) }
            Box(Modifier.weight(1f)) {
                AssistChip(onClick = { menu = true }, label = { Text(model.location.label, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                    trailingIcon = { Icon(Icons.Filled.ArrowDropDown, null, Modifier.size(18.dp)) },
                    modifier = Modifier.padding(start = 8.dp).testTag("files_location"))
                DropdownMenu(menu, { menu = false }) {
                    DropdownMenuItem(text = { Text("Media") }, leadingIcon = { Icon(LtIcons.Folder, null) }, onClick = { menu = false; model.openLocation(FilesLocation("media")) })
                    if (model.jailbroken == true) DropdownMenuItem(text = { Text("Whole file system") }, leadingIcon = { Icon(LtIcons.Chip, null) },
                        onClick = { menu = false; model.openLocation(FilesLocation("root")) })
                    store.installedList.list?.takeIf { it.isNotEmpty() }?.let { list ->
                        HorizontalDivider()
                        for (app in list) DropdownMenuItem(text = { Text("${app.title} documents") }, leadingIcon = { Icon(LtIcons.Puzzle, null) },
                            onClick = { menu = false; model.openLocation(FilesLocation("app", app.bundleId, app.title)) })
                    }
                }
            }
            IconButton(onClick = { model.up() }, enabled = model.canGoUp && !busy) { Icon(LtIcons.ArrowUp, "Up a folder") }
            IconButton(onClick = { model.refresh() }, enabled = !busy) { Icon(Icons.Filled.Refresh, "Refresh") }
            IconButton(onClick = { newFolder = "New folder" }, enabled = !busy) { Icon(LtIcons.NewFolder, "New folder") }
            IconButton(onClick = actions::uploadFiles, enabled = !busy, modifier = Modifier.testTag("files_upload")) { Icon(LtIcons.Upload, "Copy files here") }
        }
        Text(model.path, Modifier.padding(horizontal = 12.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
        model.transfer?.let { (label, progress) ->
            Row(Modifier.padding(horizontal = 12.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(if (progress.second > 0) "$label · ${formatBytes(progress.first)} of ${formatBytes(progress.second)}" else label, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall)
                TextButton(onClick = { model.cancelTransfer() }) { Text("Cancel") }
            }
            if (progress.second > 0) LinearProgressIndicator({ progress.first.toFloat() / progress.second }, Modifier.fillMaxWidth().padding(horizontal = 12.dp))
            else LinearProgressIndicator(Modifier.fillMaxWidth().padding(horizontal = 12.dp))
        }
        (model.filesError ?: model.filesNotice)?.let {
            Text(it, Modifier.padding(horizontal = 12.dp, vertical = 4.dp), style = MaterialTheme.typography.bodySmall,
                color = if (model.filesError != null) colors.error else colors.onSurfaceVariant)
        }
        val entries = model.entries
        if (entries == null) { if (model.filesLoading) LinearProgressIndicator(Modifier.fillMaxWidth().padding(16.dp)); return@Column }
        if (entries.isEmpty()) Text("This folder is empty.", Modifier.padding(16.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
        // A tap opens a folder or selects a file; a long press starts picking several (taps then add and remove). Each
        // row's menu acts on it, or on the whole selection it's part of. Nothing above the list moves as the selection
        // changes.
        LazyColumn(Modifier.weight(1f).testTag("files_list")) {
            items(entries, key = { it.name }) { entry ->
                val selected = entry.name in model.selected
                val toggle = { if (selected) model.selected.remove(entry.name) else model.selected.add(entry.name) }
                Row(Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).background(if (selected) colors.primaryContainer else androidx.compose.ui.graphics.Color.Transparent)
                    .combinedClickable(onLongClick = { toggle() }) {
                        when {
                            model.selected.size > 1 || (model.selected.isNotEmpty() && !selected && !entry.directory) -> toggle()
                            entry.directory -> { model.selected.clear(); model.open(model.join(entry.name)) }
                            selected -> model.selected.clear()
                            else -> { model.selected.clear(); model.selected.add(entry.name) }
                        }
                    }.padding(start = 12.dp, top = 2.dp, bottom = 2.dp).testTag("files_entry"), verticalAlignment = Alignment.CenterVertically) {
                    Icon(if (entry.directory) LtIcons.Folder else fileIcon(entry.name), null, Modifier.size(20.dp), tint = if (entry.directory) colors.primary else colors.onSurfaceVariant)
                    Spacer(Modifier.width(12.dp))
                    Text(entry.name, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    if (!entry.directory) Text(formatBytes(entry.size), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                    val targets = if (selected && model.selected.size > 1) model.selected.toList() else listOf(entry.name)
                    var menu by remember { mutableStateOf(false) }
                    Box {
                        IconButton(onClick = { menu = true }, enabled = !busy, modifier = Modifier.testTag("files_entry_more")) { Icon(Icons.Filled.MoreVert, "Actions") }
                        DropdownMenu(menu, { menu = false }) {
                            val several = targets.size > 1
                            DropdownMenuItem(text = { Text(if (several) "Save ${targets.size} to this phone…" else "Save to this phone…") },
                                leadingIcon = { Icon(LtIcons.Download, null) }, onClick = { menu = false; actions.saveFiles(targets) })
                            if (!several) DropdownMenuItem(text = { Text("Rename…") }, leadingIcon = { Icon(Icons.Filled.Edit, null) },
                                onClick = { menu = false; renaming = entry.name })
                            DropdownMenuItem(text = { Text(if (several) "Delete ${targets.size}…" else "Delete…") }, leadingIcon = { Icon(Icons.Filled.Delete, null) },
                                onClick = { menu = false; confirmDelete = targets })
                        }
                    }
                }
            }
        }
    }
    confirmDelete?.let { names ->
        AlertDialog(onDismissRequest = { confirmDelete = null }, icon = { Icon(Icons.Filled.Delete, null) },
            title = { Text(if (names.size == 1) "Delete ${names[0]}?" else "Delete ${names.size} items?", style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center) },
            text = { Text("Folders are deleted with everything in them. This can't be undone.") },
            confirmButton = { Button(onClick = { model.delete(names); model.selected.clear(); confirmDelete = null }, colors = ButtonDefaults.buttonColors(containerColor = colors.error)) { Text("Delete") } },
            dismissButton = { TextButton(onClick = { confirmDelete = null }) { Text("Keep") } })
    }
    newFolder?.let { name ->
        NameDialog("New folder", name, "Make", { newFolder = null }) { model.makeFolder(it); newFolder = null }
    }
    renaming?.let { old ->
        NameDialog("Rename", old, "Rename", { renaming = null }) { if (it != old) model.rename(old, it); renaming = null }
    }
}

private fun fileIcon(name: String): ImageVector = when (MediaKind.fromName(name)) {
    MediaKind.SONG -> LtIcons.Music; MediaKind.VIDEO -> LtIcons.Movie; MediaKind.PHOTO -> LtIcons.Photo; null -> LtIcons.File
}

@Composable
private fun NameDialog(title: String, initial: String, confirm: String, onDismiss: () -> Unit, onConfirm: (String) -> Unit) {
    var text by remember { mutableStateOf(initial) }
    val valid = text.isNotBlank() && '/' !in text && text.trim() != "." && text.trim() != ".."
    AlertDialog(onDismissRequest = onDismiss, title = { Text(title, style = MaterialTheme.typography.titleMedium) },
        text = { OutlinedTextField(text, { text = it }, singleLine = true) },
        confirmButton = { Button(onClick = { onConfirm(text) }, enabled = valid) { Text(confirm) } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } })
}

// ---- Apps.

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun AppsTab(model: DeviceToolsModel, store: StoreModel, actions: ToolsActions) {
    val colors = MaterialTheme.colorScheme
    Column(Modifier.fillMaxSize()) {
        if (!model.running) { StoppedHint("Start the device to see its apps."); return@Column }
        LaunchedEffect(model.running) { store.installedList.refresh() }
        // The list follows installs and removals, which the Legacy Store's own list (user apps) sees.
        val userIds = store.installedList.list?.map { it.bundleId }
        var seen by remember { mutableStateOf<List<String>?>(null) }
        LaunchedEffect(userIds) { if (userIds != null && userIds != seen) { model.loadApps(force = seen != null); seen = userIds } }
        LaunchedEffect(model.running) { model.loadApps() }
        val result = model.deviceApps
        if (result == null) { LinearProgressIndicator(Modifier.fillMaxWidth().padding(16.dp)); return@Column }
        val list = result.getOrElse { e ->
            Text(e.message ?: "The device didn't list its apps.", Modifier.padding(16.dp), style = MaterialTheme.typography.bodySmall, color = colors.error)
            TextButton(onClick = { model.loadApps(force = true) }, Modifier.padding(start = 8.dp)) { Text("Try again") }
            return@Column
        }
        var removing by remember { mutableStateOf<DeviceApp?>(null) }
        model.openProblem?.let { Text(it, Modifier.padding(horizontal = 16.dp, vertical = 4.dp), style = MaterialTheme.typography.bodySmall, color = colors.error) }
        // Pulling the list down asks iOS for its apps again.
        var pulled by remember { mutableStateOf(false) }
        LaunchedEffect(result) { pulled = false }
        PullToRefreshBox(isRefreshing = pulled, onRefresh = { pulled = true; store.installedList.refresh(); model.loadApps(force = true) },
            modifier = Modifier.weight(1f)) {
            LazyColumn(Modifier.fillMaxSize().testTag("apps_list"), contentPadding = PaddingValues(horizontal = 8.dp)) {
                val (system, user) = list.partition { it.system }
                if (user.isNotEmpty()) item { AppsHeader("Installed") }
                items(user, key = { it.bundleId }) { app -> AppRow(app, model, store, actions) { removing = app } }
                if (system.isNotEmpty()) item { AppsHeader("Part of iOS") }
                items(system, key = { "system:" + it.bundleId }) { app -> AppRow(app, model, store, actions) {} }
            }
        }
        removing?.let { app ->
            AlertDialog(onDismissRequest = { removing = null }, icon = { Icon(Icons.Filled.Delete, null) },
                title = { Text("Remove ${app.name}?", style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center) },
                text = { Text("The app and its data are deleted from the device. You can install it again from the Legacy Store.") },
                confirmButton = { Button(onClick = { store.remove(app.bundleId); removing = null }, colors = ButtonDefaults.buttonColors(containerColor = colors.error)) { Text("Remove") } },
                dismissButton = { TextButton(onClick = { removing = null }) { Text("Cancel") } })
        }
    }
}

@Composable
private fun AppsHeader(text: String) = Text(text, Modifier.padding(start = 8.dp, top = 12.dp, bottom = 4.dp),
    style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)

/** An app: its icon, name, version (and "system" for iOS's own), bundle ID, and Open; documents and removal are for
 * apps the user installed. */
@Composable
private fun AppRow(app: DeviceApp, model: DeviceToolsModel, store: StoreModel, actions: ToolsActions, onRemove: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 6.dp).testTag("apps_entry"), verticalAlignment = Alignment.CenterVertically) {
        val icon = model.icon(app.bundleId)
        if (icon != null) Image(icon, null, Modifier.size(42.dp).clip(RoundedCornerShape(10.dp)))
        else Box(Modifier.size(42.dp).background(colors.surfaceContainerHighest, RoundedCornerShape(10.dp)), contentAlignment = Alignment.Center) {
            Text(app.name.take(1).uppercase(), style = MaterialTheme.typography.titleMedium, color = colors.onSurfaceVariant)
        }
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(app.name, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodyLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
                listOfNotNull(app.version, "system".takeIf { app.system }).forEach {
                    Text(it, Modifier.padding(start = 6.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant, maxLines = 1)
                }
            }
            Text(app.bundleId, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace, color = colors.onSurfaceVariant,
                maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        if (store.removing == app.bundleId || model.opening == app.bundleId) CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
        else TextButton(onClick = { actions.openApp(app.bundleId) }, enabled = model.opening == null) { Text("Open") }
        if (!app.system) {
            var menu by remember { mutableStateOf(false) }
            Box {
                IconButton(onClick = { menu = true }) { Icon(Icons.Filled.MoreVert, "More") }
                DropdownMenu(menu, { menu = false }) {
                    DropdownMenuItem(text = { Text("Show its documents") }, leadingIcon = { Icon(LtIcons.Folder, null) },
                        onClick = { menu = false; model.openLocation(FilesLocation("app", app.bundleId, app.name)); model.tab = ToolsTab.FILES })
                    DropdownMenuItem(text = { Text("Remove…") }, leadingIcon = { Icon(Icons.Filled.Delete, null) }, enabled = store.removing == null,
                        onClick = { menu = false; onRemove() })
                }
            }
        }
    }
}

// ---- Logs.

@Composable
private fun LogsTab(model: DeviceToolsModel, actions: ToolsActions) {
    val colors = MaterialTheme.colorScheme
    val kernel = model.logKernel
    // The filter is typed in a search field the magnifier opens in place of the log switch; closing it clears it.
    var searching by remember { mutableStateOf(false) }
    var filter by remember { mutableStateOf("") }
    if (!kernel && model.running) LaunchedEffect(model.running, model.logError) { model.followLog() }
    if (kernel) LaunchedEffect(Unit) { while (true) { model.refreshKernel(); kotlinx.coroutines.delay(2000) } }
    Column(Modifier.fillMaxSize().padding(horizontal = 16.dp)) {
        val lines = if (kernel) model.kernel.lines() else model.log
        val shown = lines.filter { filter.isBlank() || it.contains(filter.trim(), ignoreCase = true) }
        Row(Modifier.fillMaxWidth().padding(vertical = 8.dp).heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
            if (searching) {
                SearchField(filter, { filter = it }, if (kernel) "Search the kernel log" else "Search the device log", Modifier.weight(1f)) {
                    searching = false; filter = ""
                }
            } else {
                SingleChoiceSegmentedButtonRow {
                    SegmentedButton(!kernel, { model.logKernel = false }, SegmentedButtonDefaults.itemShape(0, 2), icon = {}) { Text("Device", maxLines = 1) }
                    SegmentedButton(kernel, { model.logKernel = true }, SegmentedButtonDefaults.itemShape(1, 2), icon = {}) { Text("Kernel", maxLines = 1) }
                }
                Spacer(Modifier.weight(1f))
                IconButton(onClick = { searching = true }, Modifier.testTag("logs_search")) { Icon(Icons.Filled.Search, "Search the log") }
            }
            if (!kernel) IconButton(onClick = { model.log.clear() }) { Icon(Icons.Filled.Delete, "Clear") }
            IconButton(onClick = { actions.saveLog(lines.joinToString("\n"), kernel) }) { Icon(LtIcons.Download, "Save the log") }
        }
        if (!kernel) model.logError?.let { Text(it, Modifier.padding(bottom = 4.dp), style = MaterialTheme.typography.bodySmall, color = colors.error) }
        if (!kernel && !model.running && model.log.isEmpty()) { StoppedHint("Start the device to follow its log."); return@Column }
        val state = rememberLazyListState()
        LaunchedEffect(shown.size) { if (shown.isNotEmpty()) state.scrollToItem(shown.size - 1) }
        SelectionContainer(Modifier.weight(1f).padding(bottom = 8.dp)) {
            LazyColumn(Modifier.fillMaxSize().clip(RoundedCornerShape(14.dp)).background(colors.surfaceContainerLowest).testTag("logs_text"),
                state = state, contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp)) {
                if (shown.isEmpty()) item {
                    Text(when {
                        filter.isNotBlank() -> "Nothing in the log matches \u201c${filter.trim()}\u201d."
                        kernel -> "No kernel log yet. It's written while the device runs."
                        else -> "Waiting for the device to log something…"
                    }, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                }
                items(shown) { line -> Text(line, fontFamily = FontFamily.Monospace, fontSize = 10.sp, lineHeight = 13.sp) }
            }
        }
    }
}

/** A compact search field: a pill with a magnifier, the text (it takes the keyboard as it opens) and a close button. */
@Composable
private fun SearchField(text: String, onChange: (String) -> Unit, hint: String, modifier: Modifier = Modifier, onClose: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val focus = remember { androidx.compose.ui.focus.FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    BackHandler(onBack = onClose)
    Row(modifier.height(44.dp).clip(RoundedCornerShape(22.dp)).background(colors.surfaceContainerHigh).padding(start = 12.dp),
        verticalAlignment = Alignment.CenterVertically) {
        Icon(Icons.Filled.Search, null, Modifier.size(20.dp), tint = colors.onSurfaceVariant)
        Spacer(Modifier.width(8.dp))
        Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
            if (text.isEmpty()) Text(hint, style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
            androidx.compose.foundation.text.BasicTextField(text, onChange, Modifier.fillMaxWidth().focusRequester(focus).testTag("logs_search_field"),
                singleLine = true, textStyle = MaterialTheme.typography.bodyMedium.copy(color = colors.onSurface),
                cursorBrush = androidx.compose.ui.graphics.SolidColor(colors.primary),
                keyboardOptions = KeyboardOptions(imeAction = androidx.compose.ui.text.input.ImeAction.Search))
        }
        IconButton(onClick = onClose, Modifier.testTag("logs_search_close")) { Icon(Icons.Filled.Close, "Close the search", Modifier.size(20.dp)) }
    }
}

// ---- SSH.

@Composable
private fun SshTab(model: DeviceToolsModel) {
    val colors = MaterialTheme.colorScheme
    if (!model.running) { StoppedHint("Start the device to reach it over SSH."); return }
    var port by remember { mutableStateOf("2222") }
    val clipboard = LocalClipboardManager.current
    Column(Modifier.fillMaxSize().padding(16.dp)) {
        Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(colors.surfaceContainer).padding(16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("Forward SSH", style = MaterialTheme.typography.bodyLarge)
                    Text("A port on this phone to the device's port 22, over the USB cable", style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                }
                Switch(model.forwardPort != null, { on ->
                    if (on) port.toIntOrNull()?.takeIf { it in 1024..65535 }?.let(model::startForward) ?: run { model.forwardError = "Pick a port from 1024 to 65535." }
                    else model.stopForward()
                }, Modifier.testTag("ssh_switch"))
            }
            OutlinedTextField(port, { port = it.filter(Char::isDigit).take(5) }, Modifier.padding(top = 8.dp).width(140.dp), label = { Text("Port") },
                singleLine = true, enabled = model.forwardPort == null, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number))
        }
        model.forwardError?.let { Text(it, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.bodySmall, color = colors.error) }
        model.forwardPort?.let { p ->
            Text("Listening on 127.0.0.1:$p" + when (model.forwardConnections) { 0 -> ""; 1 -> " · 1 connection"; else -> " · ${model.forwardConnections} connections" },
                Modifier.padding(top = 12.dp), style = MaterialTheme.typography.bodyMedium, color = colors.primary)
            val command = "ssh root@127.0.0.1 -p $p"
            Row(Modifier.padding(top = 8.dp).fillMaxWidth().clip(RoundedCornerShape(10.dp)).background(colors.surfaceContainerLowest).padding(start = 12.dp),
                verticalAlignment = Alignment.CenterVertically) {
                Text(command, Modifier.weight(1f), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium)
                IconButton(onClick = { clipboard.setText(AnnotatedString(command)) }) { Icon(LtIcons.Copy, "Copy") }
            }
            Text("Use it from a terminal app on this phone. Log in with the device's password (alpine unless you've changed it). Key logins aren't passed on.",
                Modifier.padding(top = 6.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
        }
        Text("The device needs an SSH server: open Cydia on it, search for OpenSSH and install it.",
            Modifier.padding(top = 16.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
    }
}
