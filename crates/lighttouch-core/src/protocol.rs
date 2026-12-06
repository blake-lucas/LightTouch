//! The worker protocol: one JSON object per line. Commands go to the worker's stdin, events come from its stdout,
//! and its stderr is the session log. Frames travel separately through shared memory (`frames`).
use crate::carrier::{ModemAction, ModemStatus};
use crate::library::SaveState;
use crate::network::NetworkConfig;
use crate::runtime::{BoardInfo, Contact, State, StorageCounters};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How the UI starts a worker: `lighttouch worker <json WorkerArgs>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerArgs {
    pub library: PathBuf,
    pub record: String,
    pub engine: PathBuf,
    /// Shared-memory segment the UI created for frames.
    pub frames: String,
    /// Cold boot state that was not shut down cleanly.
    #[serde(default)]
    pub recover: bool,
    #[serde(default = "yes")]
    pub audio: bool,
    #[serde(default)]
    pub headphones: bool,
    /// iOS apps that record hear the host's microphone (Settings → Microphone); changed live with
    /// `Command::Microphone`.
    #[serde(default)]
    pub microphone: bool,
    /// Where the device is (Settings → Location), for a modem with a GPS receiver; changed live with
    /// `Command::Location`.
    #[serde(default)]
    pub location: crate::location::Location,
    /// The guest's USB link for app services; `None` boots without a cable.
    #[serde(default)]
    pub usb: Option<UsbArgs>,
    /// Guest networking; `None` boots offline and reports nothing about it.
    #[serde(default)]
    pub network: Option<NetworkArgs>,
    /// A save state of the record to start from instead of booting (the device's storage becomes the state's).
    #[serde(default)]
    pub load_state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkArgs {
    /// As saved; off makes no proxy, and turning it on then needs a restart.
    pub config: NetworkConfig,
    /// This device's private proxy folder (its CA).
    pub directory: PathBuf,
    /// The bundled guest helpers (`ittrust`, `itproxy`) the worker installs.
    pub guest_tools: PathBuf,
    /// The device's system volume carries its own helpers (the iPhone 5's, put there at preparation), so none are
    /// uploaded: iOS 10 runs no armv6 code and its agent executes nothing from /tmp.
    #[serde(default)]
    pub helpers_on_system: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsbArgs {
    /// The QEMU-only usbmuxd.
    pub daemon: PathBuf,
    /// This device record's pairing folder.
    pub pairing: PathBuf,
    pub log: PathBuf,
    /// The app pairs with the guest, not the daemon (`usbmuxd -p`): the iPhone 5 (iOS 10) never sends the
    /// notification the daemon's pairing waits for once Trust is tapped.
    #[serde(default)]
    pub app_pairs: bool,
    /// The prepared record's own pairing (`base/pairing`, the iPhone 5's): copied into `pairing` where missing,
    /// so the guest trusts the app without asking.
    #[serde(default)]
    pub pairing_seed: Option<PathBuf>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// One touch batch; the worker stamps it on arrival.
    Touch {
        contacts: Vec<Contact>,
    },
    /// 0 Home, 1 Power, 2 Volume up, 3 Volume down.
    Button {
        button: u32,
        down: bool,
    },
    Pause {
        paused: bool,
    },
    /// Shut iOS down cleanly.
    Stop,
    /// Release every held contact and button (focus loss, resize).
    CancelInput,
    Motion {
        acceleration: Option<[f64; 3]>,
        gyro: Option<[f64; 3]>,
    },
    /// Write the current frame as a BMP.
    Screenshot {
        path: PathBuf,
    },
    /// A typed guest-agent request (see `lighttouch_sys::LT_GUEST_*`).
    Guest {
        operation: u32,
        argument: String,
        timeout_ms: u32,
    },
    /// Type text into the text field that has focus in iOS, through the guest tools: the characters as typed, `\u{8}`
    /// for Backspace, `\n` for Enter. Queued and sent in order as the guest agent is free; a refusal drops the rest
    /// and comes back as `Typing`.
    Type {
        text: String,
    },
    /// Plug the host keyboard into the guest as a USB keyboard, or take it out (boards with
    /// `BoardInfo::USB_KEYBOARD`). iOS hides its on-screen keyboard while it is plugged in.
    Keyboard {
        attached: bool,
    },
    /// Keys of that keyboard, in order: (USB HID usage, down). Refused with `Typing` while it isn't plugged in.
    Keys {
        events: Vec<(u32, bool)>,
    },
    /// Start (with a path) or stop (without) an engine profile recording.
    Profile {
        path: Option<PathBuf>,
    },
    /// Mute or unmute host audio output without pausing the guest.
    Mute {
        muted: bool,
    },
    /// Let the guest hear the host's microphone while it records, or not.
    Microphone {
        on: bool,
    },
    /// Where the device is now (Settings → Location).
    Location {
        location: crate::location::Location,
    },
    /// Change the route, archive date or LAN access live (the settings were saved already).
    Network {
        config: NetworkConfig,
    },
    /// The device's carrier settings changed (saved already): write what changed to the modem.
    ReloadCarrier,
    /// Hold the engine's periodic storage sync while the app installs apps, or release it.
    HoldStorageSync {
        hold: bool,
    },
    /// A network-side event for the modem: a call, the other end answering or hanging up, a text.
    Modem {
        action: ModemAction,
    },
    /// Save the running guest as a new state of its record (`None`: named after the date and time). Answered by
    /// `StateProgress` events, then `StateSaved` or `StateFailed`.
    SaveState {
        #[serde(default)]
        name: Option<String>,
    },
    /// Would this state of the record load in a fresh worker? Answered by `StateChecked`.
    CheckState {
        id: String,
    },
    /// End the engine at once without shutting iOS down, to load a state over this session; the worker then exits.
    Discard,
    /// Add a staged item (`LightTouch/<id>/` in the media area) to Music or Videos (`kind` "music": its
    /// metadata.plist says which) or Saved Photos ("photo") through the guest helpers in `helpers` (the bundled
    /// guest tools). Answered by `MediaImported`; items are added one at a time, in order.
    ImportMedia {
        kind: String,
        id: String,
        helpers: PathBuf,
    },
    /// Open an app in iOS, or bring it to the front (the Tools view's Open), through the guest agent. Answered by
    /// `AppOpened`, once SpringBoard has answered or the wait ran out.
    OpenApp {
        bundle_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Verifying the device's files before boot: bytes hashed so far and in total.
    Admission {
        done: u64,
        total: u64,
    },
    Board {
        info: BoardInfo,
    },
    /// The engine started.
    Started,
    /// The guest USB link: the usbmux socket app services connect to, or why there is none.
    Usb {
        socket: Option<PathBuf>,
        error: Option<String>,
    },
    Status(StatusEvent),
    /// A new frame is in shared memory.
    Frame {
        sequence: u64,
        /// When the engine published it (`clock::monotonic_ns`), for the frame inspector's timeline.
        #[serde(default)]
        published_ns: u64,
    },
    /// A command failed; the session continues.
    Error {
        command: String,
        message: String,
    },
    /// The newest touch batch was rejected and every contact released.
    InputRejected {
        message: String,
    },
    GuestResult {
        request_id: u64,
        state: u32,
        status: i32,
        output: String,
    },
    Screenshot {
        path: PathBuf,
    },
    /// Typed text was refused (`Type`): why, for the player. The rest of what was queued is dropped.
    Typing {
        message: String,
    },
    /// The session's networking, sent when it changes.
    Network(NetworkStatus),
    /// The modem's state (devices with one), sent when it changes.
    Modem {
        status: ModemStatus,
    },
    /// A save (`SaveState`) or a load at start (`WorkerArgs::load_state`) under way: "saving", "restoring" (the
    /// storage) or "loading" (the machine), with bytes done and an estimated total.
    StateProgress {
        phase: String,
        done: u64,
        total: u64,
    },
    StateSaved {
        state: SaveState,
    },
    StateFailed {
        message: String,
    },
    /// The answer to `CheckState`: `None` when it would load, else why not, for the user.
    StateChecked {
        id: String,
        problem: Option<String>,
    },
    /// The answer to `ImportMedia`: added (`already`: it was there from an earlier import), or why not.
    MediaImported {
        id: String,
        #[serde(default)]
        already: bool,
        #[serde(default)]
        error: Option<String>,
    },
    /// The answer to `OpenApp`: opened, or why not (a sentence for the player).
    AppOpened {
        bundle_id: String,
        #[serde(default)]
        error: Option<String>,
    },
    /// The worker is about to exit. `clean` means iOS confirmed shutdown and the state is clean.
    Exit {
        clean: bool,
        dirty: bool,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct StatusEvent {
    pub state: State,
    pub dirty: bool,
    pub frames: u64,
    pub engine_ready: bool,
    pub display_sleeping: bool,
    pub shutdown_phase: u32,
    pub guest_shutdown_confirmed: bool,
    pub storage_failed: bool,
    /// Process CPU time of the worker, for the performance overlay.
    pub cpu_ns: u64,
    /// The worker's resident memory, for the performance overlay.
    #[serde(default)]
    pub resident_bytes: u64,
    /// The guest's storage traffic so far, for the performance overlay; `None` from engines without the counters.
    #[serde(default)]
    pub storage: Option<StorageCounters>,
}

/// What this session's networking is doing, apart from the saved settings: the route it applied, the guest's setup,
/// and the proxy's activity (like Android's Current session).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStatus {
    /// The engine forwards to a proxy socket, so every network setting applies live.
    pub proxy: bool,
    pub applied: NetworkConfig,
    /// "Waiting for guest tools…", "Ready", or what went wrong.
    pub setup: String,
    pub setup_error: bool,
    pub activity: String,
    pub connections: u64,
    pub completed: u64,
    pub failed: u64,
    pub last_result: String,
    pub last_result_error: bool,
    /// About a requested change: waiting for the engine, needs a restart, or failed.
    pub notice: String,
}

impl Command {
    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).expect("commands serialize");
        line.push('\n');
        line
    }
}

impl Event {
    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).expect("events serialize");
        line.push('\n');
        line
    }

    pub fn parse(line: &str) -> Option<Self> {
        serde_json::from_str(line).ok()
    }
}
