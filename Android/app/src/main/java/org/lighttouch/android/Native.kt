package org.lighttouch.android

import android.view.Surface

/** Loaded only in :engine. UI never loads QEMU or constructs boot arguments. */
internal object Native {
    init { System.loadLibrary("lighttouch_jni") }
    external fun importBase(source: String, libraryRoot: String, displayName: String, rom: String, guest: String, sha256: String = ""): String
    /** A firmwarekit output folder in this app's storage, moved in as a new record's base (lt_library_adopt_prepared). */
    external fun adoptPrepared(source: String, libraryRoot: String, displayName: String, rom: String): String
    /** The running import's phase, bytes done and bytes total; an empty phase when none runs. */
    external fun importProgress(): Array<String>
    /** Write a stopped device to [fd] as a device file (Transfer.cpp); the error or "". Progress through importProgress. */
    external fun exportDevice(libraryRoot: String, id: String, fd: Int, app: String): String
    /** Add the device in the device file on [fd]: [error, id, name]. */
    external fun importDevice(libraryRoot: String, fd: Int): Array<String>
    /** Stop the running export or import (it cleans up after itself). */
    external fun cancelTransfer()
    external fun setGuestPackage(libraryRoot: String, id: String, path: String): String
    external fun records(libraryRoot: String): Array<Array<String>>
    external fun select(libraryRoot: String, id: String): String
    external fun rename(libraryRoot: String, id: String, name: String): String
    external fun remove(libraryRoot: String, id: String): String
    /** Move a device to [index] in the library's order, which the device list follows: "" or the error. */
    external fun move(libraryRoot: String, id: String, index: Int): String
    /** A device's carrier settings: [error, carrier, mccMnc, registered, simPresent, bars, lastCaller, lastSender]
     *  ("1"/"0" for flags; error "" when it worked). */
    external fun carrierGet(libraryRoot: String, id: String): Array<String>
    /** Check and save them (the same fields without the error); returns the error or "". */
    external fun carrierSet(libraryRoot: String, id: String, fields: Array<String>): String
    external fun reloadCarrier(): String
    /** A network-side event: incoming-call, remote-answer, remote-hangup, incoming-sms ("number|text"). */
    external fun modem(action: String, value: String): String
    /** The modem's state as JSON, "" when there is none yet. */
    external fun modemStatus(): String
    external fun frameTimeline(since: Long): LongArray
    external fun storageStats(): LongArray
    external fun setPresentScale(mode: Int)
    external fun setPresentVisible(visible: Boolean)
    external fun networkPrepare(root: String, record: String, mode: Int, date: String, local: Boolean, roots: String): String
    external fun networkUpdate(mode: Int, date: String, local: Boolean): Array<String>
    external fun networkCertificate(): ByteArray
    external fun networkStatus(): Array<String>
    external fun start(libraryRoot: String, id: String, headphones: Boolean): String
    external fun recoverStart(libraryRoot: String, id: String, headphones: Boolean): String
    /** Start from a save state of the record (Portable/src/States.cpp): its storage replaces the device's. */
    external fun startState(libraryRoot: String, id: String, state: String, headphones: Boolean): String
    /** The record's save states, newest first: [id, name, app, createdMs, bytes, thumbnail, width, height], or one
     *  row ["", error]. */
    external fun states(libraryRoot: String, id: String): Array<Array<String>>
    external fun deleteState(libraryRoot: String, id: String, state: String): String
    external fun renameState(libraryRoot: String, id: String, state: String, name: String): String
    /** Save the running guest (blocking): [error, id, name, bytes]. */
    external fun saveState(name: String, app: String): Array<String>
    /** A save or load under way: [phase, done, total], phase "" when none. */
    external fun stateProgress(): Array<String>
    /** Whether a state of the running record would load in a fresh worker: the reason, or "". */
    external fun checkState(state: String): String
    /** End the engine at once, without an iOS shutdown, to load a state over this session. */
    external fun discard(): String
    external fun status(): Array<String>
    external fun guestFrameBuckets(): IntArray
    external fun claimDisplay(): Long
    external fun ownsDisplay(lease: Long): Boolean
    external fun displayInputGeneration(lease: Long): Long
    external fun attachDisplay(lease: Long, surface: Surface): String
    external fun detachDisplay(lease: Long)
    external fun releaseDisplay(lease: Long)
    external fun cancelDisplayInput(lease: Long, inputGeneration: Long): String
    external fun backgroundDisplay(lease: Long): String
    external fun touchDisplay(lease: Long, inputGeneration: Long, time: Long, ids: IntArray, phases: IntArray, xy: FloatArray, width: Int, height: Int, rotation: Int): String
    external fun pause(paused: Boolean): String
    external fun stop(): String
    external fun shutdownGraceMillis(): Int
    external fun debugArmQmp(): String
    external fun debugEnableTouchTrace(): String
    external fun debugArmVcpuAccounting(): String
    external fun debugSelectTcgIrCache(enabled: Boolean): String
    external fun debugSelectGraphicsProvider(choice: Int): String
    external fun debugQmpSnapshot(): Array<String>
    external fun button(button: Int, down: Boolean): String
    external fun touch(time: Long, ids: IntArray, phases: IntArray, xy: FloatArray, width: Int, height: Int, rotation: Int): String
    external fun cancelInput()
    external fun motion(kind: Int, time: Long, xyz: FloatArray, rotation: Int): String
    external fun capture(): android.graphics.Bitmap?
    external fun observations(): LongArray
    external fun audioInfo(): IntArray
    external fun profile(path: String): String
    external fun profileStatus(): Int
    /** Request id (zero if unaccepted), error text, and portable lt_status code. */
    external fun guestRequest(operation: Int, argument: String, timeoutMs: Int): Array<String>
    external fun guestPoll(requestId: Long): Array<String>
    external fun guestCancel(requestId: Long)
    external fun audio(buffer: ShortArray): Int
    /** [count] stereo frames of [frames] to the guest's capture port: 0 taken, 1 dropped (not recording), else -lt_status. */
    external fun micWrite(frames: ShortArray, count: Int): Int
    /** Whether the guest has its microphone input running. */
    external fun micCapturing(): Boolean
    /** Where the device is (Settings > Location): kept for the next start and given to a running device at once.
     *  speed, course < 0 and accuracy <= 0 are unknown. Returns the error or "". */
    external fun setLocation(latitude: Double, longitude: Double, altitude: Double, hasAltitude: Boolean, speed: Double,
        course: Double, accuracy: Double): String
    /** Whether iOS is asking the GPS for fixes: 1 yes, 0 no, -1 the device has none (or isn't running), -2 not known
     *  yet (lt_runtime_location_session). */
    external fun locationSession(): Int
    external fun micFlush()
    /** capturing, port rate, queued, pushed, dropped; empty when the engine has no microphone input. */
    external fun micInfo(): LongArray
    /** The guest's vibration motor: on (0 or 1) and how many times it has started; empty without a running engine. */
    external fun vibrator(): LongArray
    /** Holds or releases the engine's periodic storage sync (lt_runtime_hold_storage_sync); nothing without an engine. */
    external fun holdStorageSync(hold: Boolean)
}
