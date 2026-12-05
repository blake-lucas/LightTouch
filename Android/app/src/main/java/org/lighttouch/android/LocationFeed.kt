package org.lighttouch.android

// Settings > Location in the :engine process: what position the running device's GPS reports, and the phone's own
// location (Live GPS) while iOS asks for fixes. It lives here, not in the UI process, because this process holds the
// signal that iOS is asking (the engine's GPS session, polled through the core) and feeds the engine directly: no
// round trip over Binder per fix, and nothing to tear down when the activity is recreated. The permission prompt is
// the activity's (MainActivity.enableLiveGps); location permission is per app, so this process sees the grant.

import android.content.Context
import android.content.pm.PackageManager
import android.location.Location
import android.location.LocationListener
import android.location.LocationManager
import android.os.Build
import android.os.Bundle
import android.os.HandlerThread
import android.os.SystemClock

/**
 * Feeds the device's position: the set coordinates, or with Live GPS the phone's fixes. Location updates are
 * requested only while [LocationFeed.decide] says so: Live GPS on, permission granted, the phone's location on, the
 * guest running and not paused, and iOS running a GPS session (an app asked for the position). A guest without a GPS
 * receiver (the iPods, the iPad, iPhone 4) never has one, so the phone's location is never used for it.
 */
internal class LocationFeed(
    private val context: Context,
    /** The guest runs: started, not stopping, not paused by the user or by LightTouch leaving the screen. */
    private val guestRunning: () -> Boolean,
) {
    enum class State(val label: String) {
        /** Live GPS is off: the set position. */
        OFF("Using the set position"),
        /** Live GPS is on and allowed; no device is asking for its position (or none has a GPS). */
        IDLE("On. Used while an app on the device asks for it"),
        /** iOS asks; no fix from the phone yet, so the device keeps its last position. */
        SEARCHING("Finding your location…"),
        /** iOS asks and gets the phone's fixes. */
        LIVE("Using your location"),
        /** Live GPS is on without the location permission: the set position. */
        DENIED("No location permission. Using the set position"),
        /** Live GPS is on but the phone's location is off: the set position. */
        DISABLED("Your phone's location is off. Using the set position"),
    }

    data class Inputs(
        val live: Boolean, val permitted: Boolean, val locationOn: Boolean, val running: Boolean, val session: Int,
    )
    data class Decision(val listen: Boolean, val state: State, val useSet: Boolean)

    companion object {
        /**
         * What to do: whether to listen to the phone, the state Settings shows, and whether the device should get the
         * set position (Live GPS off or unusable). session is [Native.locationSession]'s: 1 asking, 0 not, -1 no GPS,
         * -2 not known yet. With Live GPS usable but no session, the device keeps what it had: it isn't asking.
         */
        fun decide(i: Inputs): Decision = when {
            !i.live -> Decision(false, State.OFF, true)
            !i.permitted -> Decision(false, State.DENIED, true)
            !i.locationOn -> Decision(false, State.DISABLED, true)
            i.running && i.session == 1 -> Decision(true, State.SEARCHING, false)
            else -> Decision(false, State.IDLE, false)
        }

        /** A phone fix in the receiver's terms: unknown fields as the core takes them (< 0, or accuracy 0). */
        fun send(fix: Location): String = Native.setLocation(fix.latitude, fix.longitude,
            if (fix.hasAltitude()) fix.altitude else 0.0, fix.hasAltitude(),
            if (fix.hasSpeed()) fix.speed.toDouble() else -1.0, if (fix.hasBearing()) fix.bearing.toDouble() else -1.0,
            if (fix.hasAccuracy()) fix.accuracy.toDouble() else 0.0)

        /** How often a listening feed asks the phone for a fix; the receiver reports once a second. */
        private const val INTERVAL_MS = 1000L
        /** A last known fix no older than this stands in until the first new one. */
        private const val RECENT_MS = 120_000L
    }

    @Volatile private var latitude = AppSettings.APPLE_PARK.first
    @Volatile private var longitude = AppSettings.APPLE_PARK.second
    @Volatile private var live = false
    /** The set position changed since the device was last given it. */
    @Volatile private var setDirty = true
    @Volatile var state = State.OFF
        private set
    @Volatile private var lastFix: Location? = null
    /** What the device was last given: nothing yet, the set position, or a phone fix. */
    @Volatile private var gaveSet = false
    private val manager by lazy { context.getSystemService(LocationManager::class.java) }
    private val looperThread by lazy { HandlerThread("guest-location").apply { start() } }
    @Volatile private var listening = false
    // An object, not a lambda: before API 30 the provider callbacks are abstract, and Android 10 (minSdk 29) calls them.
    private val listener = object : LocationListener {
        override fun onLocationChanged(fix: Location) {
            lastFix = fix
            if (listening) { state = State.LIVE; gaveSet = false; send(fix) }
        }
        override fun onProviderEnabled(provider: String) {}
        override fun onProviderDisabled(provider: String) {}
        @Deprecated("Called before API 29 only") override fun onStatusChanged(provider: String?, status: Int, extras: Bundle?) {}
    }

    fun set(latitude: Double, longitude: Double, live: Boolean) {
        if (latitude != this.latitude || longitude != this.longitude || live != this.live) setDirty = true
        this.latitude = latitude; this.longitude = longitude; this.live = live
    }

    /** For Settings: the state, and the phone's last fix while listening. */
    fun describe(): Bundle = Bundle().apply {
        putString("state", state.name)
        lastFix?.takeIf { state == State.LIVE }?.let {
            putDouble("latitude", it.latitude); putDouble("longitude", it.longitude)
            putFloat("accuracy", if (it.hasAccuracy()) it.accuracy else 0f)
            putLong("ageMs", (SystemClock.elapsedRealtimeNanos() - it.elapsedRealtimeNanos) / 1_000_000)
        }
    }

    private fun permitted() = context.checkSelfPermission(android.Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED ||
        context.checkSelfPermission(android.Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED

    private fun locationOn() = manager?.let { if (Build.VERSION.SDK_INT >= 28) it.isLocationEnabled else true } ?: false

    /** The providers to ask: the fused one where the phone has it (API 31+), else GPS (only with precise location)
     *  and network, those that are on. */
    private fun providers(m: LocationManager): List<String> {
        if (Build.VERSION.SDK_INT >= 31 && m.hasProvider(LocationManager.FUSED_PROVIDER) && m.isProviderEnabled(LocationManager.FUSED_PROVIDER))
            return listOf(LocationManager.FUSED_PROVIDER)
        val fine = context.checkSelfPermission(android.Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
        return listOfNotNull(LocationManager.GPS_PROVIDER.takeIf { fine }, LocationManager.NETWORK_PROVIDER)
            .filter { runCatching { m.isProviderEnabled(it) }.getOrDefault(false) }
    }

    /** Ask [provider] for a fix a second. On API 31+ at high accuracy: the legacy call asks the fused provider for
     *  balanced power, which is network-only on AOSP's and gave a phone without a network location service nothing. */
    @Suppress("MissingPermission")  // permitted() is checked first
    private fun request(m: LocationManager, provider: String) {
        if (Build.VERSION.SDK_INT >= 31) {
            val handler = android.os.Handler(looperThread.looper)
            m.requestLocationUpdates(provider, android.location.LocationRequest.Builder(INTERVAL_MS)
                .setQuality(android.location.LocationRequest.QUALITY_HIGH_ACCURACY).build(), { handler.post(it) }, listener)
        } else m.requestLocationUpdates(provider, INTERVAL_MS, 0f, listener, looperThread.looper)
    }

    /** The newest fix any provider kept from the last [RECENT_MS], or null. */
    @Suppress("MissingPermission")  // only called with Live GPS usable (permitted)
    private fun recentFix(): Location? {
        val m = manager ?: return null
        return m.getProviders(true).mapNotNull { runCatching { m.getLastKnownLocation(it) }.getOrNull() }
            .filter { SystemClock.elapsedRealtimeNanos() - it.elapsedRealtimeNanos < RECENT_MS * 1_000_000 }
            .maxByOrNull { it.elapsedRealtimeNanos }
    }

    @Suppress("MissingPermission")  // permitted() is checked first
    private fun listen(on: Boolean) {
        val m = manager ?: return
        if (on == listening) return
        if (on) {
            // Each provider on its own: one the phone refuses leaves the others listening.
            val providers = providers(m).filter {
                try { request(m, it); true }
                catch (failure: RuntimeException) { AppLog.w("Live GPS: $it refused: ${failure.message}"); false }
            }
            if (providers.isEmpty()) { AppLog.w("Live GPS: no location provider is on"); return }
            listening = true
            AppLog.i("Live GPS: iOS asks for its position; listening to ${providers.joinToString()}")
            // A recent fix stands in until the phone's next one, so the device doesn't wait at its old position.
            val recent = recentFix()
            if (recent != null) { lastFix = recent; state = State.LIVE; gaveSet = false; send(recent) }
        } else {
            m.removeUpdates(listener)
            listening = false
            AppLog.i("Live GPS: stopped listening")
        }
    }

    /** One step, every half second from the engine's location thread. */
    fun tick() {
        val decision = decide(Inputs(live, permitted(), locationOn(), guestRunning(), if (live) Native.locationSession() else -1))
        listen(decision.listen)
        state = when {
            !decision.listen -> decision.state
            !listening -> State.DISABLED  // no provider would take the request
            state == State.LIVE -> State.LIVE
            else -> State.SEARCHING
        }
        // The set position when Live GPS is off or unusable, and with Live GPS before the phone's first fix (the device
        // isn't asking yet, or keeps it until the fix comes). A device that last got a phone fix keeps it while Live GPS
        // stays usable: it moves again with the next one.
        val wantSet = decision.useSet || lastFix == null
        if (wantSet && (setDirty || !gaveSet)) {
            setDirty = false
            gaveSet = true
            val error = Native.setLocation(latitude, longitude, 0.0, false, -1.0, -1.0, 0.0)
            if (error.isNotEmpty()) AppLog.w("Location: $error")
        }
    }

    fun close() {
        runCatching { listen(false) }
        looperThread.quitSafely()
    }
}
