package org.lighttouch.android

import org.junit.Assert.*
import org.junit.Test

/** Live GPS listens to the phone only while it is usable and iOS asks; otherwise the set position or nothing new. */
class LocationFeedTest {
    private fun decide(live: Boolean = true, permitted: Boolean = true, on: Boolean = true, running: Boolean = true, session: Int = 1) =
        LocationFeed.decide(LocationFeed.Inputs(live, permitted, on, running, session))

    @Test fun listensOnlyWhileARunningGuestAsks() {
        assertEquals(LocationFeed.Decision(true, LocationFeed.State.SEARCHING, false), decide())
        assertFalse(decide(session = 0).listen)       // no app asks
        assertFalse(decide(session = -1).listen)      // no GPS on this device (iPods, iPad, iPhone 4)
        assertFalse(decide(session = -2).listen)      // the engine hasn't said yet
        assertFalse(decide(running = false).listen)   // paused, stopping or in the background
        assertEquals(LocationFeed.State.IDLE, decide(session = 0).state)
        assertFalse(decide(session = 0).useSet)       // the device keeps its last position: it isn't asking
    }

    @Test fun unusableLiveGpsFallsBackToTheSetPosition() {
        assertEquals(LocationFeed.Decision(false, LocationFeed.State.OFF, true), decide(live = false))
        assertEquals(LocationFeed.Decision(false, LocationFeed.State.DENIED, true), decide(permitted = false))
        assertEquals(LocationFeed.Decision(false, LocationFeed.State.DISABLED, true), decide(on = false))
        // Off wins over a missing permission: nothing to explain.
        assertEquals(LocationFeed.State.OFF, decide(live = false, permitted = false).state)
    }

    @Test fun theSetPositionMustBeInRange() {
        assertTrue(AppSettings.locationValid(AppSettings.APPLE_PARK.first, AppSettings.APPLE_PARK.second))
        assertTrue(AppSettings.locationValid(-90.0, 180.0))
        assertFalse(AppSettings.locationValid(90.5, 0.0))
        assertFalse(AppSettings.locationValid(0.0, Double.NaN))
    }
}
