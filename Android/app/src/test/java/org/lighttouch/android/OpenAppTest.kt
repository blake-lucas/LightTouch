package org.lighttouch.android

import org.junit.Assert.*
import org.junit.Test

class OpenAppTest {
    private class Guest {
        var clock = 0L
        var requests = 0
        val cancelled = mutableListOf<Long>()
        var admit: () -> Array<String> = { arrayOf("41", "", "0") }
        var replies = ArrayDeque(listOf(arrayOf("1", "0", "", ""), arrayOf("2", "0", "", "")))
        val open = OpenApp(
            { op, arg, _ -> assertEquals(11, op); assertEquals("com.apple.mobilenotes", arg); requests++; admit() },
            { id -> assertEquals(41L, id); replies.removeFirstOrNull() ?: arrayOf("1", "0", "", "") },
            { cancelled += it }, { true }, { clock }, { clock += it })
    }

    @Test fun waitsItsTurnThenPollsToTheEnd() {
        val guest = Guest()
        guest.admit = { if (guest.requests < 4) arrayOf("0", "guest operation already pending", "3") else arrayOf("41", "", "0") }
        assertNull(guest.open.open("com.apple.mobilenotes"))
        assertEquals(4, guest.requests)
        assertEquals(listOf(41L), guest.cancelled)
    }

    @Test fun asksAgainWhileAnotherAppIsStillComingIn() {
        val guest = Guest().apply { replies = ArrayDeque(listOf(arrayOf("3", "6", "", ""), arrayOf("3", "6", "", ""), arrayOf("2", "0", "", ""))) }
        assertNull(guest.open.open("com.apple.mobilenotes"))
        assertEquals(3, guest.cancelled.size)
        val stuck = Guest().apply { replies = ArrayDeque(List(40) { arrayOf("3", "6", "", "") }) }
        assertTrue(stuck.open.open("com.apple.mobilenotes")!!.contains("still opening"))
    }

    @Test fun saysWhyWhenTheAgentStaysBusyOrAbsent() {
        val busy = Guest().apply { admit = { arrayOf("0", "guest operation already pending", "3") } }
        assertTrue(busy.open.open("com.apple.mobilenotes")!!.contains("busy"))
        assertEquals(5_000L, busy.clock)
        val absent = Guest().apply { admit = { arrayOf("0", "guest agent is absent or stale", "8") } }
        assertTrue(absent.open.open("com.apple.mobilenotes")!!.contains("aren't running"))
    }

    @Test fun reportsSpringBoardAndAgentRefusals() {
        val refused = Guest().apply { replies = ArrayDeque(listOf(arrayOf("3", "9", "", ""))) }
        assertEquals("SpringBoard didn't open it (error 9).", refused.open.open("com.apple.mobilenotes"))
        val explained = Guest().apply { replies = ArrayDeque(listOf(arrayOf("3", "9", "Application not found\n", ""))) }
        assertEquals("iOS didn't open it: Application not found.", explained.open.open("com.apple.mobilenotes"))
        assertTrue(OpenApp.problem(5, 0, "")!!.contains("in time"))
        assertTrue(OpenApp.problem(3, -13, "")!!.contains("locked"))
        assertTrue(OpenApp.problem(3, 3, "")!!.contains("locked"))
        assertTrue(OpenApp.problem(3, 7, "")!!.contains("doesn't have"))
        assertNull(OpenApp.problem(2, 0, ""))
    }
}
