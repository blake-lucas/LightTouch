package org.lighttouch.android

import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.KeyboardActions
import android.os.Build
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.awaitLongPressOrCancellation
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.zIndex
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp

/** Every device in the library: pick one, add another, rename or delete. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun DevicesSheet(host: GuestHost, onDismiss: () -> Unit) {
    var renaming by remember { mutableStateOf<DeviceSummary?>(null) }
    var deleting by remember { mutableStateOf<DeviceSummary?>(null) }
    ModalBottomSheet(onDismissRequest = onDismiss, containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true), modifier = DialogTags.testTag("devices_sheet")) {
        SheetSystemBars()
        Column(Modifier.navigationBarsPadding().padding(bottom = 16.dp)) {
            // No title: the sheet is plainly the device list, and a row dragged to the top has the room.
            if (host.active) Text("Stop ${host.selected?.name ?: "the running device"} to switch to or add another.",
                style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(horizontal = 24.dp, vertical = 4.dp))
            // A long press on a row lifts it to drag it to another place in the list (kept in the library).
            val listState = rememberLazyListState()
            val drag = remember(listState) { DeviceDrag(listState) }
            val devices = host.devices
            val shown = drag.order?.let { order -> order.mapNotNull { id -> devices.firstOrNull { it.id == id } } } ?: devices
            val shownIds by rememberUpdatedState(shown.map { it.id })
            val haptics = LocalHapticFeedback.current
            // Add device is the list's last item, so a row lifted at the end of the list is drawn (with its shadow)
            // over it rather than clipped at the list's edge; the top padding is that room above the first row.
            LazyColumn(Modifier.weight(1f, fill = false), state = listState, contentPadding = PaddingValues(top = 8.dp)) {
                itemsIndexed(shown, key = { _, device -> device.id }) { _, device ->
                    val lifted = drag.id == device.id
                    // The drag consumes every pointer event once the press is long, so the row's tap (select), its ⋮
                    // (outside this area) and the sheet's drag-to-dismiss never see it; before that a scroll or the
                    // sheet's drag takes the gesture and the press is no longer long.
                    val handle = Modifier.pointerInput(device.id) {
                        awaitEachGesture {
                            val down = awaitFirstDown(requireUnconsumed = false)
                            val press = awaitLongPressOrCancellation(down.id) ?: return@awaitEachGesture
                            haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                            if (!drag.begin(device.id, shownIds)) return@awaitEachGesture
                            press.consume()
                            var dropped = false
                            try {
                                while (true) {
                                    val event = awaitPointerEvent()
                                    val change = event.changes.firstOrNull { it.id == press.id }
                                    val dy = change?.positionChange()?.y ?: 0f
                                    event.changes.forEach { it.consume() }
                                    if (change == null || !change.pressed) break
                                    drag.by(dy)
                                }
                                dropped = true
                            } finally {
                                val to = drag.order?.indexOf(device.id) ?: -1
                                if (dropped && to >= 0) host.moveDevice(device.id, to)
                                drag.clear()
                            }
                        }
                    }
                    Box(if (lifted) Modifier.zIndex(1f).graphicsLayer { translationY = drag.offset } else Modifier.animateItem()) {
                    // A running device's record is marked in use, which is not a crash to recover from.
                    DeviceRow(device, lifted = lifted, handle = handle, switchable = !host.active && !host.busy, editable = !(host.active && device.selected),
                        needsRecovery = device.dirty && !(host.active && device.selected),
                        onSelect = { host.selectDevice(device.id); onDismiss() },
                        onDetails = { host.openTools(device, ToolsTab.INFO) }, importing = host.importing(device), onRename = { renaming = device }, onDelete = { deleting = device },
                        exportable = !(host.active && device.selected) && !host.busy && host.transfer == null,
                        onExport = { onDismiss(); host.exportDevice(device) })
                    }
                }
                // Add device, with a ⋮ for the other way in: a device exported by LightTouch on another phone or computer
                // (allowed while one runs, so the ⋮ stays live when Add device is dimmed).
                item(key = AddDeviceKey) {
                    val canImport = !host.busy && host.transfer == null
                    var addMenu by remember { mutableStateOf(false) }
                    Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp).clip(RoundedCornerShape(14.dp))
                        .clickable(enabled = !host.busy && !host.active) { onDismiss(); host.addDevice() }.padding(start = 12.dp, top = 12.dp, bottom = 12.dp)
                        .testTag("add_device"),
                        verticalAlignment = Alignment.CenterVertically) {
                        Row(Modifier.weight(1f).alpha(if (host.active) 0.38f else 1f), verticalAlignment = Alignment.CenterVertically) {
                            Box(Modifier.size(44.dp).background(MaterialTheme.colorScheme.primaryContainer, RoundedCornerShape(12.dp)), contentAlignment = Alignment.Center) {
                                Icon(Icons.Filled.Add, null, tint = MaterialTheme.colorScheme.onPrimaryContainer)
                            }
                            Spacer(Modifier.width(16.dp))
                            Column {
                                Text("Add device", style = MaterialTheme.typography.titleSmall)
                                Text("Prepared from an IPSW", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                        }
                        Box {
                            IconButton(onClick = { addMenu = true }, modifier = Modifier.testTag("add_device_more")) {
                                Icon(Icons.Filled.MoreVert, "More ways to add a device")
                            }
                            DropdownMenu(addMenu, { addMenu = false }) {
                                DropdownMenuItem(text = { Text("Import device") }, leadingIcon = { Icon(LtIcons.Download, null) }, enabled = canImport,
                                    onClick = { addMenu = false; onDismiss(); host.importDevice() }, modifier = Modifier.testTag("import_device"))
                            }
                        }
                    }
                }
            }
        }
    }
    renaming?.let { device -> RenameDialog(device, { renaming = null }) { host.renameDevice(device.id, it); renaming = null } }
    deleting?.let { device ->
        AlertDialog(onDismissRequest = { deleting = null }, modifier = DialogTags, icon = { Icon(Icons.Filled.Delete, null) },
            title = { Text("Delete ${device.name}?", style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center) },
            text = { Text("Its apps, settings and data are removed from this phone. This can't be undone.") },
            confirmButton = { Button(onClick = { host.deleteDevice(device.id); deleting = null },
                colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error), modifier = Modifier.testTag("confirm_delete")) { Text("Delete") } },
            dismissButton = { TextButton(onClick = { deleting = null }) { Text("Cancel") } })
    }
}

/** The device list's last item, Add device. */
private const val AddDeviceKey = "add_device"

/** A device row lifted by a long press and dragged to a new place in the list: the order shown while it moves (the
 *  others make room) and how far the row is drawn from where the list lays it out. */
private class DeviceDrag(private val list: LazyListState) {
    /** The laid-out device rows (the list's items but Add device). */
    private val rows get() = list.layoutInfo.visibleItemsInfo.filter { it.key != AddDeviceKey }

    var id by mutableStateOf<String?>(null)
        private set
    var order by mutableStateOf<List<String>?>(null)
        private set
    private var start = 0
    private var moved by mutableFloatStateOf(0f)

    /** Lift [id] (shown in the order [ids]); false when it isn't laid out. */
    fun begin(id: String, ids: List<String>): Boolean {
        val item = rows.firstOrNull { it.key == id } ?: return false
        this.id = id; order = ids; start = item.offset; moved = 0f
        return true
    }

    /** Follow the finger by [dy], within the list; once the row's middle is over another row, it takes its place.
     *  [moved] is the finger's whole travel, kept apart from where the row is drawn, so a finger that went past the
     *  list's end has to come back to the row before it moves again. */
    fun by(dy: Float) {
        val rows = rows
        val current = rows.firstOrNull { it.key == id } ?: return
        moved += dy
        val middle = (top(start + moved, current.size) + current.size / 2f).toInt()
        val target = rows.firstOrNull { it.key != id && middle in it.offset..(it.offset + it.size) } ?: return
        // The list keeps its first row in place by key: hold the scroll still when that row is part of the swap.
        if (current.index == list.firstVisibleItemIndex || target.index == list.firstVisibleItemIndex)
            list.requestScrollToItem(list.firstVisibleItemIndex, list.firstVisibleItemScrollOffset)
        order = order?.moved(current.index, target.index)
    }

    /** How far the lifted row is drawn from its laid-out place: under the finger. */
    val offset: Float get() = rows.firstOrNull { it.key == id }?.let { top(start + moved, it.size) - it.offset } ?: 0f

    /** [y] for a row [size] tall, kept whole inside the list (the list clips what it draws): from its top padding
     *  to the last row's foot (a list shorter than the sheet's room reports a viewport past it). */
    private fun top(y: Float, size: Int): Float {
        val layout = list.layoutInfo
        val first = layout.viewportStartOffset.toFloat()
        val end = minOf(layout.viewportEndOffset, rows.lastOrNull()?.let { it.offset + it.size } ?: layout.viewportEndOffset)
        return y.coerceIn(first, maxOf(first, (end - size).toFloat()))
    }

    fun clear() { id = null; order = null; moved = 0f }
}

@Composable
private fun DeviceRow(device: DeviceSummary, lifted: Boolean, handle: Modifier, switchable: Boolean, editable: Boolean, needsRecovery: Boolean, onSelect: () -> Unit, onDetails: () -> Unit, onRename: () -> Unit, onDelete: () -> Unit,
                      exportable: Boolean, onExport: () -> Unit, importing: Pair<Int, Int>? = null) {
    var menu by remember { mutableStateOf(false) }
    val rowColor = if (device.selected || lifted) MaterialTheme.colorScheme.surfaceContainerHighest else MaterialTheme.colorScheme.surfaceContainerLow
    Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp).shadow(if (lifted) 8.dp else 0.dp, RoundedCornerShape(14.dp)).clip(RoundedCornerShape(14.dp))
        .background(rowColor)
        .clickable(enabled = switchable && !device.selected, onClick = onSelect).padding(start = 12.dp, top = 10.dp, bottom = 10.dp)
        .testTag("device_row"), verticalAlignment = Alignment.CenterVertically) {
        // Long-pressed here, the row lifts to be dragged (DeviceDrag); the ⋮ stays outside.
        Row(Modifier.weight(1f).then(handle), verticalAlignment = Alignment.CenterVertically) {
        Box {
            Box(Modifier.size(44.dp).background(MaterialTheme.colorScheme.surfaceContainerHigh, RoundedCornerShape(12.dp)), contentAlignment = Alignment.Center) {
                Icon(LtIcons.Phone, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            // It didn't shut down cleanly: the home screen offers Recover and start.
            if (needsRecovery) Box(Modifier.align(Alignment.BottomEnd).offset(4.dp, 4.dp).size(20.dp).background(rowColor, CircleShape),
                contentAlignment = Alignment.Center) {
                Icon(Icons.Filled.Warning, "Needs recovery", Modifier.size(15.dp), tint = MaterialTheme.colorScheme.error)
            }
        }
        Spacer(Modifier.width(16.dp))
        Column(Modifier.weight(1f)) {
            Text(device.name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
            // An import running for it (with the Tools page closed too) says so in place of the subtitle.
            Text(importing?.let { (done, total) -> "Importing ${minOf(done + 1, total)} of $total…" } ?: device.subtitle, style = MaterialTheme.typography.bodySmall,
                color = if (importing != null) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        }
        if (device.selected) Icon(Icons.Filled.Check, "Selected", tint = MaterialTheme.colorScheme.primary)
        Box {
            IconButton(onClick = { menu = true }) { Icon(Icons.Filled.MoreVert, "Options for ${device.name}") }
            DropdownMenu(menu, { menu = false }) {
                DropdownMenuItem(text = { Text("Info") }, leadingIcon = { Icon(LtIcons.Info, null) }, onClick = { menu = false; onDetails() },
                    modifier = Modifier.testTag("device_details_item"))
                DropdownMenuItem(text = { Text("Rename") }, leadingIcon = { Icon(Icons.Filled.Edit, null) }, onClick = { menu = false; onRename() })
                DropdownMenuItem(text = { Text("Export") }, leadingIcon = { Icon(LtIcons.Upload, null) }, enabled = exportable,
                    onClick = { menu = false; onExport() }, modifier = Modifier.testTag("device_export_item"))
                DropdownMenuItem(text = { Text("Delete") }, leadingIcon = { Icon(Icons.Filled.Delete, null) }, enabled = editable,
                    onClick = { menu = false; onDelete() })
            }
        }
    }
    Spacer(Modifier.height(4.dp))
}

@Composable
internal fun RenameDialog(device: DeviceSummary, onDismiss: () -> Unit, onRename: (String) -> Unit) {
    // Opens with the whole name selected, so typing replaces it and a tap places the cursor.
    var name by remember { mutableStateOf(TextFieldValue(device.name, TextRange(0, device.name.length))) }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    val save = { if (name.text.isNotBlank()) onRename(name.text.trim()) }
    AlertDialog(onDismissRequest = onDismiss, modifier = DialogTags, title = { Text("Rename device", style = MaterialTheme.typography.titleMedium) },
        text = { OutlinedTextField(name, { if (fitsDeviceName(it.text)) name = it }, singleLine = true, label = { Text("Name") },
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done), keyboardActions = KeyboardActions(onDone = { save() }),
            modifier = Modifier.fillMaxWidth().focusRequester(focus).testTag("rename_field")) },
        confirmButton = { TextButton(onClick = save, enabled = name.text.isNotBlank(), modifier = Modifier.testTag("rename_save")) { Text("Save") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } })
}

/** The sheet's own window follows the system theme; match the app's instead, without the nav-bar scrim. */
@Composable
private fun SheetSystemBars() {
    val window = (LocalView.current.parent as? DialogWindowProvider)?.window ?: return
    val light = MaterialTheme.colorScheme.surface.luminance() > 0.5f
    SideEffect {
        if (Build.VERSION.SDK_INT >= 29) window.isNavigationBarContrastEnforced = false
        WindowCompat.getInsetsController(window, window.decorView).run { isAppearanceLightNavigationBars = light; isAppearanceLightStatusBars = light }
    }
}
