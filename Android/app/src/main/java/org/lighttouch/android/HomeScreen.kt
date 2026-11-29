package org.lighttouch.android

import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.fadeOut
import androidx.compose.animation.fadeIn
import androidx.compose.animation.expandVertically
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.geometry.Offset
import androidx.compose.foundation.interaction.MutableInteractionSource
import kotlinx.coroutines.launch
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.zIndex
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.sp

/**
 * The default view: the selected device drawn life-size-ish with its guest screen, a top bar for
 * switching devices and reaching the Store and Settings, and a dock with the session controls.
 */
@OptIn(androidx.compose.ui.ExperimentalComposeUiApi::class)
@Composable
internal fun HomeScreen(host: GuestHost, guestSurface: @Composable (Modifier) -> Unit) {
    var confirmStop by remember { mutableStateOf(false) }
    var dockHeight by remember { mutableStateOf(0) }
    val dark = MaterialTheme.colorScheme.background.luminance() < 0.5f
    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background).semantics { testTagsAsResourceId = true }) {
        // A soft spotlight behind the device.
        Box(Modifier.fillMaxSize().background(Brush.radialGradient(
            listOf(MaterialTheme.colorScheme.primary.copy(alpha = if (dark) 0.07f else 0.10f), Color.Transparent))))
        Column(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
            TopBar(host)
            // The device fits this room, but its drawing runs on under the dock and off the screen's sides and
            // bottom; only the top stays clear, cut where the top bar ends.
            Box(Modifier.weight(1f).fillMaxWidth().drawWithContent {
                val big = 10_000f
                clipRect(left = -big, top = -8.dp.toPx(), right = size.width + big, bottom = size.height + big) { this@drawWithContent.drawContent() }
            }.padding(horizontal = 20.dp, vertical = 8.dp), contentAlignment = Alignment.Center) {
                DeviceFrame(DeviceSkin.forBoard(host.selected?.board), enabled = host.running, button = host::button,
                    screen = { modifier -> GuestScreen(host, guestSurface, modifier, overlayScale = 0.85f, inDeviceView = true) },
                    modifier = Modifier.fillMaxSize(), haptics = host.settings.haptics,
                    pixels = screenPixels(host.selected?.board).takeIf { host.settings.scaling == ScreenScaling.PIXEL_PERFECT },
                    multiple = host.settings.integerScale, realPxPerMm = host.settings.realPxPerMm(host.selected?.board))
            }
            // Stopped, the screen itself offers Start or Recover; the dock is for a running session. Tucked away, it
            // leaves its room to the device and waits as a tab at the right edge.
            val docked = host.active && !host.settings.dockHidden
            // The dock's height as last laid out, so its tab sits level with where it was.
            // In from the right edge, where the tab waits; out after Dock has slid it off that way.
            AnimatedVisibility(docked, modifier = Modifier.zIndex(1f), enter = expandVertically() + slideInHorizontally { it } + fadeIn(),
                exit = shrinkVertically() + fadeOut()) {
                Dock(host, onHeight = { dockHeight = it }, onHide = { host.settings.dockHidden = true }) { confirmStop = true }
            }
            if (!docked) Spacer(Modifier.height(16.dp))
        }
        AnimatedVisibility(host.active && host.settings.dockHidden, modifier = Modifier.align(Alignment.BottomEnd).zIndex(2f)
            .windowInsetsPadding(WindowInsets.safeDrawing),
            enter = slideInHorizontally { it } + fadeIn(), exit = slideOutHorizontally { it } + fadeOut()) {
            // Centred on the dock's middle: its 12dp margin plus half its height (68dp before it was ever laid out).
            val middle = 12.dp + with(LocalDensity.current) { if (dockHeight > 0) (dockHeight / 2).toDp() else 34.dp }
            DockTab(middle) { host.settings.dockHidden = false }
        }
        // Floats over the device under the top bar, so a message never resizes the guest screen.
        ErrorBanner(host.error, host::dismissError, Modifier.align(Alignment.TopCenter).windowInsetsPadding(WindowInsets.safeDrawing)
            .padding(start = 16.dp, end = 16.dp, top = 64.dp))
        // For automation (tools/perf): the raw session state as text.
        Text(host.shownStatus, Modifier.align(Alignment.TopStart).size(1.dp).testTag("session_status"), color = Color.Transparent, fontSize = 1.sp)
    }
    if (confirmStop) StopDialog(host) { confirmStop = false }
}

@Composable
private fun TopBar(host: GuestHost) {
    Row(Modifier.fillMaxWidth().height(64.dp).padding(start = 12.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        val device = host.selected
        Box(Modifier.weight(1f)) { Row(Modifier.clip(RoundedCornerShape(12.dp)).clickable { host.openDevices() }
            .padding(horizontal = 8.dp, vertical = 6.dp).testTag("device_selector"), verticalAlignment = Alignment.CenterVertically) {
            StatusDot(host.shownStatus)
            Spacer(Modifier.width(10.dp))
            Column(Modifier.weight(1f, fill = false)) {
                Text(device?.name ?: "No device", style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(listOfNotNull(device?.subtitle, statusLabel(host.shownStatus)).joinToString(" · "), style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            Icon(Icons.Filled.KeyboardArrowDown, "Devices", Modifier.padding(start = 4.dp).size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        } }
        IconButton(onClick = { host.openTools(null) }, enabled = device != null, modifier = Modifier.testTag("open_tools")) { Icon(LtIcons.Toolbox, "Tools") }
        IconButton(onClick = { host.navigate(Screen.STORE) }, modifier = Modifier.testTag("open_store")) { Icon(LtIcons.Bag, "Legacy Store") }
        IconButton(onClick = { host.navigate(Screen.SETTINGS) }, modifier = Modifier.testTag("open_settings")) { Icon(Icons.Filled.Settings, "Settings") }
    }
}

@Composable
internal fun StatusDot(status: String) {
    val color = when (status) {
        "running" -> LtColors.Accent; "starting", "stopping" -> LtColors.Warning; "paused" -> Color(0xFF9AA2A6)
        "failed" -> LtColors.Danger; else -> MaterialTheme.colorScheme.outline
    }
    Box(Modifier.size(10.dp).background(color, CircleShape))
}

/**
 * The guest surface plus whatever belongs on top of it: the performance overlay and, when the
 * guest is not simply running, a state card (start, starting, paused, asleep, failed).
 */
@Composable
internal fun GuestScreen(host: GuestHost, guestSurface: @Composable (Modifier) -> Unit, modifier: Modifier,
                         overlayScale: Float, inDeviceView: Boolean) {
    Box(modifier.background(Color.Black).testTag("guest_screen")) {
        guestSurface(Modifier.fillMaxSize())
        val s = host.settings
        if (host.running && (!inDeviceView || s.overlayInDeviceView))
            PerformanceOverlay(host.perf, s.overlay, s.overlayGraph, s.overlayOpacity, s.detailedTiming,
                Modifier.align(Alignment.of(s.overlayCorner)).padding(6.dp), scale = overlayScale)
        val job = host.saveStates.job
        val state = when {
            host.restoring != null -> "restoring"
            job != null -> if (job.loading) "loading-state" else "saving-state"
            host.booting -> "starting"
            host.shownStatus == "running" && host.displayAsleep -> "asleep"
            host.shownStatus == "running" -> null
            else -> host.shownStatus
        }
        // An asleep display is black, as on the device and on every board: the engine sends no frames while it is
        // off, and the iPod touch 3G's and iPhone 3GS's models don't dim the last one with the backlight.
        AnimatedContent(state, Modifier.matchParentSize(), label = "guest-state") { shown ->
            if (shown == "restoring") RestoringOverlay(host, Modifier.fillMaxSize())
            else if (shown != null) Box(Modifier.fillMaxSize().background(if (shown == "asleep") Color.Black else Color.Black.copy(alpha = 0.7f)),
                contentAlignment = Alignment.Center) {
                when (shown) {
                    "starting" -> Busy("Starting iOS…")
                    "saving-state", "loading-state" -> Busy(job?.let { j -> "${j.label}…" + (j.fraction?.let { " ${(it * 100).toInt()}%" } ?: "") } ?: "")
                    "stopping" -> Busy("Shutting down…")
                    "paused" -> ScreenAction(LtIcons.Play, "Paused · tap to resume", { host.setPaused(false) }, tag = "resume_overlay")
                    "asleep" -> ScreenAction(LtIcons.Power, "Screen off · tap to wake", { host.pulse(GuestButton.HOME) }, tag = "guest_screen_asleep")
                    "failed" -> Column(horizontalAlignment = Alignment.CenterHorizontally, modifier = Modifier.padding(16.dp)) {
                        Icon(Icons.Filled.Warning, null, tint = LtColors.Warning, modifier = Modifier.size(32.dp))
                        Spacer(Modifier.height(8.dp))
                        Text("iOS stopped unexpectedly", color = Color.White, style = MaterialTheme.typography.titleSmall, textAlign = TextAlign.Center)
                        Spacer(Modifier.height(12.dp))
                        if (host.sessionOwned) TextButton(onClick = host::stop) { Text("Close session") }
                        else ScreenAction(LtIcons.History, "Recover", host::recover, tag = "recover_guest")
                    }
                    else -> if (host.selected == null) ScreenAction(LtIcons.Phone, "Add a device", host::addDevice, tag = "add_device")
                        else Column(horizontalAlignment = Alignment.CenterHorizontally) {
                            if (host.selected?.dirty == true) ScreenAction(LtIcons.History, "Recover and start", { if (!host.busy) host.recover() }, tag = "recover_guest")
                            else ScreenAction(LtIcons.Play, "Start", { if (!host.busy) host.start() }, tag = "start_guest")
                            // A stopped device's save states: the dock's sheet, Load starting the device into one.
                            if (host.settings.statesButton) { Spacer(Modifier.height(18.dp)); StatesScreenButton(host) }
                        }
                }
            }
        }
    }
}

@Composable
private fun Busy(label: String) {
    Column(horizontalAlignment = Alignment.CenterHorizontally) {
        CircularProgressIndicator(color = Color.White, strokeWidth = 3.dp, modifier = Modifier.size(36.dp))
        Spacer(Modifier.height(14.dp))
        Text(label, color = Color.White.copy(alpha = 0.85f), style = MaterialTheme.typography.labelLarge)
    }
}

@Composable
private fun Dock(host: GuestHost, onHeight: (Int) -> Unit, onHide: () -> Unit, onStop: () -> Unit) {
    // Dragged right it follows the finger; let go past a sixth of its width, or flick it, (or tap its arrow) and it
    // slides the rest of the way off before it's hidden, so it never jumps back first. Short of that it springs back.
    val slide = remember { Animatable(0f) }
    val scope = rememberCoroutineScope()
    var width by remember { mutableStateOf(1) }
    val tuck: () -> Unit = {
        scope.launch {
            slide.animateTo(width * 1.1f, tween(160))
            onHide()
        }
    }
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, shape = RoundedCornerShape(24.dp), tonalElevation = 2.dp,
        modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp).onSizeChanged { width = it.width.coerceAtLeast(1); onHeight(it.height) }
            .graphicsLayer { translationX = slide.value; alpha = 1f - (slide.value / width).coerceIn(0f, 1f) * 0.6f }
            .pointerInput(Unit) {
                // The finger's travel, not its position: the dock moves under it.
                val tracker = VelocityTracker()
                var travel = 0f
                detectHorizontalDragGestures(
                    onDragStart = { tracker.resetTracking(); travel = 0f },
                    onDragEnd = {
                        val flick = tracker.calculateVelocity().x > 400.dp.toPx()
                        if (flick || slide.value > width / 6f) tuck() else scope.launch { slide.animateTo(0f) }
                    },
                    onDragCancel = { scope.launch { slide.animateTo(0f) } }) { change, dx ->
                    change.consume()
                    travel += dx
                    tracker.addPosition(change.uptimeMillis, Offset(travel, 0f))
                    scope.launch { slide.snapTo((slide.value + dx).coerceAtLeast(0f)) }
                }
            }.testTag("dock")) {
        Row(Modifier.padding(start = 8.dp, end = 0.dp, top = 4.dp, bottom = 4.dp), horizontalArrangement = Arrangement.SpaceEvenly,
            verticalAlignment = Alignment.CenterVertically) {
            val canControl = host.shownStatus in listOf("running", "paused")
            DockButton(if (host.paused) LtIcons.Play else LtIcons.Pause, if (host.paused) "Resume" else "Pause",
                { host.setPaused(!host.paused) }, Modifier.weight(1f), enabled = canControl, tag = "pause_guest")
            DockButton(LtIcons.Fullscreen, "Full screen", { host.navigate(Screen.FULLSCREEN) }, Modifier.weight(1f), tag = "fullscreen_button")
            if (host.settings.screenshotButton) DockButton(LtIcons.Camera, "Screenshot", host::screenshot, Modifier.weight(1f), enabled = canControl, tag = "screenshot_button")
            if (host.settings.hitchButton) DockButton(LtIcons.Timeline, "Inspect", host::openHitch, Modifier.weight(1f), enabled = canControl, tag = "hitch_button")
            if (host.carrierButton) CarrierDockButton(host, Modifier.weight(1f))
            if (host.settings.statesButton) StatesDockButton(host, Modifier.weight(1f))
            // While a shutdown is under way the same button forces it.
            DockButton(LtIcons.Stop, if (host.shownStatus == "stopping") "Force stop" else "Stop", onStop, Modifier.weight(1f),
                enabled = host.sessionOwned, tint = LtColors.Danger, tag = "stop_guest")
            // Tuck the dock away (or drag it right).
            Box(Modifier.width(32.dp).height(56.dp).clip(RoundedCornerShape(topStart = 12.dp, bottomStart = 12.dp)).clickable(onClick = tuck)
                .testTag("dock_hide"), contentAlignment = Alignment.Center) {
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, "Hide the controls", tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

/**
 * The tucked-away dock: a small tab at the right edge, its middle [middle] above the bottom (level with the dock's),
 * where a tap, or a drag left, brings the dock back. A taller band around it is kept out of the system's edge-swipe
 * Back gesture (which would otherwise take the drag) and takes the same tap and drag, so it's forgiving to hit.
 */
@Composable
private fun DockTab(middle: Dp, onShow: () -> Unit) {
    Box(Modifier.systemGestureExclusion().pointerInput(Unit) {
        var pulled = 0f
        detectHorizontalDragGestures(onDragEnd = { if (pulled < -16f) onShow(); pulled = 0f }, onDragCancel = { pulled = 0f }) { change, dx ->
            change.consume(); pulled += dx
        }
    }.clickable(interactionSource = remember { MutableInteractionSource() }, indication = null, onClick = onShow)
        .padding(start = 24.dp, top = 80.dp, bottom = (middle - 32.dp).coerceAtLeast(0.dp)).testTag("dock_show"), contentAlignment = Alignment.CenterEnd) {
        Surface(color = MaterialTheme.colorScheme.surfaceContainer, shape = RoundedCornerShape(topStart = 22.dp, bottomStart = 22.dp), tonalElevation = 2.dp,
            shadowElevation = 2.dp, onClick = onShow) {
            Box(Modifier.size(width = 44.dp, height = 64.dp), contentAlignment = Alignment.Center) {
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowLeft, "Show the controls", tint = MaterialTheme.colorScheme.onSurface)
            }
        }
    }
}

/** Shutting down is slow and closes every app, so it is confirmed; Save & Stop keeps the session. */
@Composable
internal fun StopDialog(host: GuestHost, onDismiss: () -> Unit) {
    if (host.shownStatus == "stopping" || host.storeInstalling) return ForceStopDialog(host, onDismiss)
    AlertDialog(onDismissRequest = onDismiss, modifier = DialogTags,
        icon = { Icon(LtIcons.Power, null) },
        title = { Text("Stop ${host.selected?.name ?: "device"}?", style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center) },
        text = {
            Column {
                Text(if (host.canSaveState) "Save & Stop keeps everything as it is, open apps included, and picks up right here next time."
                    else "iOS shuts down like holding the power button: apps close and the device turns off. Your apps and data are kept.",
                    style = MaterialTheme.typography.bodyMedium)
            }
        },
        confirmButton = {
            if (host.canSaveState) Button(onClick = { onDismiss(); host.saveAndStop() }, modifier = Modifier.testTag("save_and_stop")) { Text("Save & Stop") }
            else Button(onClick = { onDismiss(); host.stop() }, modifier = Modifier.testTag("confirm_stop"),
                colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error)) { Text("Shut down") }
        },
        dismissButton = {
            Row {
                if (host.canSaveState) TextButton(onClick = { onDismiss(); host.stop() }, modifier = Modifier.testTag("confirm_stop")) { Text("Shut down") }
                TextButton(onClick = onDismiss) { Text("Cancel") }
            }
        })
}

/** Stop has been asked for and iOS hasn't finished, or an app install would hold the shutdown up: end it now. */
@Composable
private fun ForceStopDialog(host: GuestHost, onDismiss: () -> Unit) {
    AlertDialog(onDismissRequest = onDismiss, modifier = DialogTags,
        icon = { Icon(LtIcons.Stop, null) },
        title = { Text("Force stop ${host.selected?.name ?: "device"}?", style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center) },
        text = { Text(if (host.shownStatus != "stopping" && host.storeInstalling)
                "iOS is installing an app or adding an imported item, so it can't shut down until that finishes. Force stop ends it now, like pulling the battery: what it was adding is lost, along with anything else iOS hadn't saved, and the next start checks the device's storage first."
                else "iOS hasn't finished shutting down. Force stop ends it now, like pulling the battery: anything it hadn't saved is lost, and the next start checks the device's storage first.",
            style = MaterialTheme.typography.bodyMedium) },
        confirmButton = { Button(onClick = { onDismiss(); host.forceStop() }, modifier = Modifier.testTag("confirm_force_stop"),
            colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error)) { Text("Force stop") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text(if (host.shownStatus != "stopping" && host.storeInstalling) "Keep installing" else "Keep waiting") } })
}

internal fun Color.luminance() = 0.2126f * red + 0.7152f * green + 0.0722f * blue
