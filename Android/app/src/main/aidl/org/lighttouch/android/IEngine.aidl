package org.lighttouch.android;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.view.Surface;
interface IEngine {
    Bundle start(String recordId);
    String debugArmQmp();
    String debugSelectGraphicsProvider(int choice);
    Bundle debugQmpSnapshot();
    Bundle[] records();
    String select(String recordId);
    String importPrepared(String source, String displayName, String rom);
    /** importPrepared for this app's own firmwarekit output: moved in as the base, not copied or hashed again. */
    String adoptPrepared(String source, String displayName, String rom);
    Bundle importProgress();
    /** Write a stopped device to [destination] as a device file (a zip another LightTouch imports): the error or "".
     *  Progress through importProgress(); cancelTransfer() stops it. */
    String exportDevice(String recordId, in ParcelFileDescriptor destination, String app);
    /** Add the device in the device file [input] as a new device: error ("" when it worked), id and name. */
    Bundle importDevice(in ParcelFileDescriptor input);
    void cancelTransfer();
    String setGuestPackage(String recordId, String path);
    Bundle status();
    Bundle profile(boolean recording);
    long claimDisplay();
    String attachDisplay(long lease, in Surface surface);
    void detachDisplay(long lease);
    void releaseDisplay(long lease);
    void cancelDisplayInput(long lease);
    void backgroundDisplay(long lease);
    String touchDisplay(long lease, long inputGeneration, long timestampNanos, in int[] ids, in int[] phases, in float[] coordinates, int width, int height, int rotation);
    void pause(boolean paused);
    void stop();
    void button(int button, boolean down);
    String touch(long timestampNanos, in int[] ids, in int[] phases, in float[] coordinates, int width, int height, int rotation);
    void cancelInput();
    oneway void motion(int kind, long timestampNanos, in float[] xyz, int rotation);
    String screenshot(String path);
    Bundle guestRequest(int operation, String argument, int timeoutMs);
    Bundle guestPoll(long requestId);
    void guestCancel(long requestId);
    String debugEnableTouchTrace();
    Bundle recoverStart(String recordId);
    /** Save states (Portable/src/States.cpp). startState: this fresh worker starts from a state of the record. */
    Bundle startState(String recordId, String stateId);
    /** The record's states, newest first: id, name, app, createdMs, bytes, thumbnail (a PNG path), width, height. */
    Bundle[] states(String recordId);
    String deleteState(String recordId, String stateId);
    String renameState(String recordId, String stateId, String name);
    /** Save the running guest in the background: "" when it began, else why not. stateProgress follows it. */
    String saveState(String name, String app);
    /** A save or load under way (phase "saving", "restoring" or "loading", done, total; phase "" when none), and the
     *  last save's outcome once (saved: the state's name; failed: why). */
    Bundle stateProgress();
    /** Whether a state of the running record would load in a fresh worker: the reason, or "". */
    String checkState(String stateId);
    /** End the engine without an iOS shutdown to load a state over this session; the worker then disposes itself. */
    String discard();
    long displayInputGeneration(long lease);
    Bundle performance(long observationEpoch);
    String debugArmVcpuAccounting();
    Bundle debugShutdownProgress();
    String debugSelectTcgIrCache(boolean enabled);
    String rename(String recordId, String name);
    String remove(String recordId);
    /** Move a device to [index] in the device list (the library's order, kept across restarts): "" or the error. */
    String moveRecord(String recordId, int index);
    Bundle frameStats(long sinceSequence);
    void setPresentScale(int mode);
    void setPresentVisible(boolean visible);
    void setDetailedTiming(boolean enabled);
    /** Settings > Microphone, already checked against the RECORD_AUDIO permission. */
    void setMicrophone(boolean enabled);
    /** Settings > Vibration: the phone vibrates while the guest runs its vibration motor. */
    void setVibration(boolean enabled);
    /** Settings > Location: the set position, and whether to follow the phone's own (Live GPS) while iOS asks for
     *  one. The worker reads the location permission itself and falls back to the set position without it. */
    void setLocation(double latitude, double longitude, boolean live);
    /** How Live GPS stands, for Settings > Location: state (LocationFeed.State's name), and the last phone fix as
     *  latitude, longitude, accuracy and ageMs when there is one. */
    Bundle locationState();
    /** End the worker now, without waiting for iOS to shut down (the Stop deadline's disposal, early). */
    void forceStop();
    Bundle hitchSnapshot();
    /** The iOS app in front: bundleId and appName, both "" when the guest tools cannot say (a paused guest). */
    Bundle frontmostApp();
    /** Reload the atomic saved network document and apply to this session. */
    void applyNetworkSettings();
    /** A device's carrier settings (devices with a modem): carrier, mccMnc, registered, simPresent, bars, lastCaller,
     *  lastSender, and error ("" when read). */
    Bundle carrier(String recordId);
    /** Check and save them; this worker's running session takes what changed. Returns the error or "". */
    String setCarrier(String recordId, in Bundle settings);
    /** A network-side event for the running modem: incoming-call, remote-answer, remote-hangup, incoming-sms. */
    String modem(String action, String value);
    /** The running modem's state as JSON, "" when there is none. */
    String modemStatus();
    /** Hold the engine's periodic storage sync while an app installs (true), or release it: lighttouch.h. */
    oneway void holdStorageSync(boolean hold);
    /** Add the item staged as Media/LightTouch/<stagingId>/ to Music or Videos (photo false: its metadata.plist says
     *  which) or Saved Photos, through the guest's itmedia/itphoto (MediaCommit): imported, already (it was there), or
     *  error. Blocks until iOS answers, up to about 70 s. */
    Bundle mediaImport(boolean photo, String stagingId);
    /** Open an app in iOS, or bring it to the front (the Tools view's Open, OpenApp): "" when iOS opened it, else why
     *  not. Blocks until SpringBoard answers, up to about 30 s. */
    String openApp(String bundleId);
}
