package org.lighttouch.android

// Settings > Location: where the devices are, one position for the whole app. The iPhone 3GS's and iPhone 5's GPS
// report it to iOS. Live GPS follows the phone's own location instead, only while an app on the device asks for its
// position (EngineService's LocationFeed); without the permission or with the phone's location off, the set position.

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

private fun degrees(value: Double) = "%.6f".format(java.util.Locale.ROOT, value)

/** The Settings row's summary: "Live GPS", or the set position. */
internal fun locationSummary(s: AppSettings): String = if (s.liveGps) "Live GPS" else {
    val (latitude, longitude) = s.location
    "${degrees(latitude)}, ${degrees(longitude)}" + if (s.location == AppSettings.APPLE_PARK) " (Apple Park)" else ""
}

@OptIn(androidx.compose.ui.ExperimentalComposeUiApi::class)
@Composable
internal fun LocationScreen(host: GuestHost, onBack: () -> Unit) {
    BackHandler(onBack = onBack)
    val s = host.settings
    val saved = s.location
    var latitude by remember(saved) { mutableStateOf(degrees(saved.first)) }
    var longitude by remember(saved) { mutableStateOf(degrees(saved.second)) }
    val lat = latitude.trim().toDoubleOrNull()
    val lon = longitude.trim().toDoubleOrNull()
    val valid = lat != null && lon != null && AppSettings.locationValid(lat, lon)
    // How Live GPS stands in the running worker, once a second while the page is open.
    var live by remember { mutableStateOf<android.os.Bundle?>(null) }
    LaunchedEffect(s.liveGps) {
        while (true) {
            live = withContext(Dispatchers.IO) { host.locationState() }
            delay(1000)
        }
    }
    fun save(position: Pair<Double, Double>) { s.location = position; host.applySettings() }
    val context = androidx.compose.ui.platform.LocalContext.current
    fun permitted() = listOf(android.Manifest.permission.ACCESS_FINE_LOCATION, android.Manifest.permission.ACCESS_COARSE_LOCATION)
        .any { context.checkSelfPermission(it) == android.content.pm.PackageManager.PERMISSION_GRANTED }
    // Why LightTouch wants the location, before Android's own prompt.
    var explain by remember { mutableStateOf(false) }
    if (explain) AlertDialog(onDismissRequest = { explain = false }, icon = { Icon(LtIcons.Place, null) },
        title = { Text("Use your location?", style = MaterialTheme.typography.titleMedium) },
        text = { Text("With Live GPS, the emulated iPhone's GPS reports where your phone is, so apps on it such as Maps " +
            "find you. LightTouch reads your location only while an app on the device asks for it, and gives it to that " +
            "device only. Android asks you next.") },
        confirmButton = { TextButton(onClick = { explain = false; host.enableLiveGps() }, Modifier.testTag("live_gps_continue")) { Text("Continue") } },
        dismissButton = { TextButton(onClick = { explain = false }) { Text("Not now") } })
    Surface(Modifier.fillMaxSize().semantics { testTagsAsResourceId = true }, color = MaterialTheme.colorScheme.background) {
        Column(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
            Row(Modifier.fillMaxWidth().height(64.dp).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = onBack, modifier = Modifier.testTag("location_back")) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
                Text("Location", style = MaterialTheme.typography.titleLarge)
            }
            Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp).testTag("location_settings")) {
                SettingsGroup("Live GPS") {
                    SwitchRow(LtIcons.Place, "Use this phone's location", "The device's GPS follows where you are",
                        s.liveGps, "live_gps_toggle") {
                        when { !it -> { s.liveGps = false; host.applySettings() }; permitted() -> host.enableLiveGps(); else -> explain = true }
                    }
                    if (s.liveGps) {
                        val state = live?.getString("state")?.let { name -> LocationFeed.State.entries.firstOrNull { it.name == name } }
                        val fix = live?.takeIf { it.containsKey("latitude") }?.let {
                            "${degrees(it.getDouble("latitude"))}, ${degrees(it.getDouble("longitude"))}" +
                                (it.getFloat("accuracy").takeIf { a -> a > 0 }?.let { a -> " (±${a.toInt()} m)" } ?: "")
                        }
                        Text(listOfNotNull(state?.label ?: "On. LightTouch uses your location only while an app on the device asks for it", fix).joinToString("\n"),
                            style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.padding(start = 54.dp, end = 16.dp, bottom = 10.dp).testTag("live_gps_state"))
                        if (state == LocationFeed.State.DENIED)
                            TextButton({ explain = true }, Modifier.padding(start = 46.dp)) { Text("Allow location") }
                    }
                }
                SettingsGroup(if (s.liveGps) "Set position (when your location isn't available)" else "Set position") {
                    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) {
                        Text("Latitude and longitude, in degrees", style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            OutlinedTextField(latitude, { latitude = it }, label = { Text("Latitude") }, singleLine = true, isError = lat == null || !valid,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal), modifier = Modifier.weight(1f).testTag("location_latitude"))
                            Spacer(Modifier.width(8.dp))
                            OutlinedTextField(longitude, { longitude = it }, label = { Text("Longitude") }, singleLine = true, isError = lon == null || !valid,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal), modifier = Modifier.weight(1f).testTag("location_longitude"))
                        }
                        if (!valid) Text("Latitude is -90 to 90 and longitude -180 to 180 degrees", style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(top = 4.dp))
                        Row(Modifier.padding(top = 8.dp)) {
                            Button({ save(lat!! to lon!!) }, enabled = valid && (lat to lon) != saved, modifier = Modifier.testTag("location_set")) { Text("Set") }
                            Spacer(Modifier.width(8.dp))
                            TextButton({ save(AppSettings.APPLE_PARK) }, enabled = saved != AppSettings.APPLE_PARK,
                                modifier = Modifier.testTag("location_apple_park")) { Text("Apple Park") }
                        }
                    }
                }
                Text("One position for every device. The iPhone 3GS and iPhone 5 report it to apps that ask where they are, such as Maps and Compass; " +
                    "the other devices have no GPS. Changes reach a running device at once.",
                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 10.dp))
            }
        }
    }
}
