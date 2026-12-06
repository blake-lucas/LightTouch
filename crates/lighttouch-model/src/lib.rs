//! Everything the LightTouch app does, without any UI toolkit: the device list, adding devices, running one,
//! settings and background work. A frontend renders the public state and calls the methods; `tick()` once per
//! frame applies background results. `Waker` lets background threads ask the frontend to redraw.
pub mod carrier;
pub mod crash;
pub mod details;
pub mod device_order;
pub mod diagnostics;
pub mod gamepad;
pub mod inspector;
pub mod library_move;
pub mod media;
pub mod media_commit;
pub mod network;
pub mod notices;
pub mod open_app;
pub mod prepare;
pub mod queue;
pub mod real_size;
pub mod rotation;
pub mod session;
pub mod settings;
mod states;
pub use states::Restoring;
pub mod store;
pub mod task;
pub mod tilt;
pub mod tools;
pub mod transfer;
pub mod typing;

use lighttouch_catalog::catalog::{device_subtitle, model_name};
use lighttouch_catalog::{Bootrom, GuestTools};
use lighttouch_core::app_log;
use lighttouch_core::library::{Library, Record};
use lighttouch_core::paths::{DataDirs, Resources};
use session::{Phase, Session, StartOptions};
use settings::Settings;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use task::{Progress, Task};

/// Results a background thread hands back to `tick`.
type Channel<T> = (std::sync::mpsc::Sender<T>, std::sync::mpsc::Receiver<T>);

/// Ask the frontend to redraw (called from background threads).
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// A saved device as the UI shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub board: String,
    pub build: String,
    /// "iPod touch 2G", or the board when the catalog does not know it.
    pub model: String,
    /// "iPod touch 2G · iOS 3.1.3".
    pub subtitle: String,
    pub selected: bool,
    /// Not shut down cleanly last time: starting it means recovering.
    pub dirty: bool,
    /// The boot ROM it needs is missing.
    pub missing_bootrom: bool,
    pub has_guest_tools: bool,
    pub record: Record,
}

impl Device {
    fn from_record(record: Record) -> Self {
        let needs_rom = Bootrom::for_board(&record.board).is_some();
        Self {
            id: record.id.clone(),
            name: record.name.clone(),
            board: record.board.clone(),
            build: record.build.clone(),
            model: model_name(&record.board, &record.build).map(str::to_string).unwrap_or_else(|| record.board.clone()),
            subtitle: device_subtitle(&record.board, &record.build),
            selected: record.selected,
            dirty: record.dirty,
            missing_bootrom: needs_rom && record.bootrom_path.is_none(),
            has_guest_tools: record.guest_package_path.is_some(),
            record,
        }
    }
}

/// What the current background operation is.
#[derive(Debug, Clone, PartialEq)]
pub enum Activity {
    /// Preparing a device from an IPSW (the firmware id).
    Preparing(String),
    /// Exporting a device (its name) to a device file.
    Exporting { name: String, dest: PathBuf },
    /// Importing a device file.
    Importing(PathBuf),
    /// Moving the devices to another folder (Settings → Storage).
    MovingLibrary { to: PathBuf },
}

/// A finished background operation, for the UI to react to (e.g. show "ready").
#[derive(Debug, Clone, PartialEq)]
pub enum Finished {
    /// `timings`: (stage, seconds) of a preparation, for its "Details".
    /// The new device is never selected here: whoever shows the result decides, when it finishes, whether it
    /// comes on screen (the user may have moved to another device while it was prepared).
    DeviceAdded {
        id: String,
        name: String,
        timings: Vec<(String, f64)>,
    },
    /// A device written to a device file (transfer.rs).
    DeviceExported {
        name: String,
        path: PathBuf,
        bytes: u64,
        seconds: f64,
    },
    /// A device file added as a new device.
    DeviceImported {
        id: String,
        name: String,
        selected: bool,
        seconds: f64,
    },
    /// The devices moved to `to` (library_move.rs); `library` is the setting saved for it (none: the data folder).
    LibraryMoved {
        to: PathBuf,
        library: Option<PathBuf>,
        bytes: u64,
        seconds: f64,
    },
    Failed {
        activity: Activity,
        message: String,
    },
}

pub struct Model {
    pub dirs: DataDirs,
    pub resources: Resources,
    pub settings: Settings,
    pub devices: Vec<Device>,
    pub session: Option<Session>,
    /// Devices left running while another is on screen: each still runs in its own worker, muted and without the
    /// microphone, until it is selected again (`select`) or stops.
    pub background: Vec<Session>,
    /// The devices `set_hidden` paused, to resume.
    paused_for_hidden: Vec<String>,
    /// Closing: every device stops, those installing an app once it finishes (`stop_all`).
    stopping_all: bool,
    /// A message to show briefly ("Renamed to …").
    pub notice: Option<(String, Instant)>,
    /// A problem to show until dismissed.
    pub error: Option<String>,
    /// The folder the devices are kept in isn't there (a drive that isn't plugged in): nothing is created in its
    /// place until the user chooses (Settings → Storage).
    pub missing_library: Option<PathBuf>,
    /// Legacy Store and app installs for the current device.
    pub store: store::Store,
    /// Game controllers and keyboard bindings (gamepad.rs).
    pub gamepads: gamepad::Gamepads,
    /// Each device's media import queue (media.rs); it outlives the Tools view.
    pub imports: media::Imports,
    /// The Tools view's state for the device on screen (tools.rs).
    pub tools: tools::Tools,
    library: Option<Library>,
    /// The carrier settings of the device last asked about (carrier.rs).
    carrier: carrier::Cache,
    task: Option<(Activity, Task<Finished>)>,
    finished: Option<Finished>,
    /// Screenshots being written: the folder, and whether it worked.
    screenshots: (std::sync::mpsc::Sender<Result<PathBuf, String>>, std::sync::mpsc::Receiver<Result<PathBuf, String>>),
    /// A preparation LightTouch closed during, to offer again (taken by the UI).
    pub interrupted: Option<prepare::PrepareRequest>,
    /// The GPU LightTouch's window draws with, for exported logs (set by the frontend).
    pub gpu: Option<String>,
    /// A log export in progress, and how the last one went (the zip, or why not).
    exporting: bool,
    exports: Channel<Result<PathBuf, String>>,
    /// The error last written to the app log, so each shows there once.
    logged_error: Option<String>,
    /// Save states (states.rs): the current device's, read when it changes, and a state to load once the running
    /// session has ended for it.
    states: states::Cache,
    waker: Waker,
}

impl Model {
    pub fn new(dirs: DataDirs, resources: Resources, waker: Waker) -> Self {
        let settings = Settings::load(&dirs.settings());
        let dirs = dirs.with_library(settings.library.clone());
        let store = store::Store::new(dirs.cache().join("store"), waker.clone());
        let gamepads = gamepad::Gamepads::new(
            dirs.root.join("controllers"),
            resources.dir.clone(),
            Some(dirs.logs().join("controllers.log")),
            waker.clone(),
            settings.controller_preset.as_deref(),
        );
        let imports = media::Imports::new(
            Arc::new(media::RealSteps {
                helper: lighttouch_core::paths::worker_exe().unwrap_or_else(|_| PathBuf::from("lighttouch")),
                engine: resources.engine(),
            }),
            dirs.cache().join("media-import"),
            waker.clone(),
        );
        let tools = tools::Tools::new(waker.clone());
        let mut model = Self {
            store,
            gamepads,
            imports,
            tools,
            dirs,
            resources,
            settings,
            devices: Vec::new(),
            session: None,
            background: Vec::new(),
            paused_for_hidden: Vec::new(),
            stopping_all: false,
            notice: None,
            error: None,
            missing_library: None,
            library: None,
            carrier: None,
            task: None,
            finished: None,
            screenshots: std::sync::mpsc::channel(),
            interrupted: None,
            gpu: None,
            exporting: false,
            exports: std::sync::mpsc::channel(),
            logged_error: None,
            states: Default::default(),
            waker,
        };
        remove_old_logs(&model.dirs.logs());
        if model.open_library() {
            model.interrupted = prepare::recover_interrupted(&model.dirs);
        }
        for d in &model.devices {
            app_log!(
                "device {}: {} ({} {}){}{}",
                &d.id[..8.min(d.id.len())],
                d.subtitle,
                d.board,
                d.build,
                if d.selected { ", selected" } else { "" },
                if d.dirty { ", not shut down cleanly" } else { "" }
            );
        }
        if let Some(request) = &model.interrupted {
            app_log!("a preparation of {} was interrupted when LightTouch last closed", request.firmware_id);
        }
        model
    }

    pub fn waker(&self) -> Waker {
        self.waker.clone()
    }

    /// Apply background results. Call once per frame.
    pub fn tick(&mut self) {
        while let Ok(result) = self.screenshots.1.try_recv() {
            match result {
                Ok(dir) => self.notify(format!("Screenshot saved to {}", dir.display())),
                Err(e) => self.error = Some(format!("Couldn't save the screenshot: {e}")),
            }
        }
        let mut ended = false;
        if let Some(session) = &mut self.session {
            session.poll();
            session.hold_storage_sync(self.store.uploading_or_installing());
            session.kill_if_overdue();
            session.keep_timing(self.settings.detailed_timing, &self.dirs.profiles());
            if let Some(error) = session.last_error.take() {
                self.notice = Some((error, Instant::now()));
            }
        }
        self.tick_states();
        if let Some(session) = &mut self.session {
            if let Phase::Ended { clean, dirty, message } = &session.phase {
                app_log!(
                    "{} ended after {:.0} s: clean={clean} dirty={dirty}{}",
                    session.name,
                    session.started_at.elapsed().as_secs_f64(),
                    if message.is_empty() { String::new() } else { format!(": {message}") }
                );
                if !*clean && !message.is_empty() && !session.discarded {
                    self.error = Some(message.clone());
                }
                ended = true;
            }
        }
        if self.stopping_all {
            self.stop_idle();
        }
        let mut background_ended = false;
        let syncing_held = self.store.uploading_or_installing();
        for session in &mut self.background {
            session.poll();
            session.hold_storage_sync(syncing_held);
            session.kill_if_overdue();
            if let Phase::Ended { clean, dirty, message } = &session.phase {
                app_log!(
                    "{} (in the background) ended after {:.0} s: clean={clean} dirty={dirty}{}",
                    session.name,
                    session.started_at.elapsed().as_secs_f64(),
                    if message.is_empty() { String::new() } else { format!(": {message}") }
                );
                if !*clean && !message.is_empty() {
                    self.error = Some(format!("{}: {message}", session.name));
                }
                background_ended = true;
            }
        }
        if background_ended {
            self.background.retain(|s| !matches!(s.phase, Phase::Ended { .. }));
            self.refresh();
        }
        if ended && !self.state_session_ended() {
            // Keep the ended session around only long enough to report; the record's dirty flag shows the rest.
            self.session = None;
            self.refresh();
        }
        if let Some((activity, task)) = &mut self.task {
            if let Some(result) = task.take_result() {
                let activity = activity.clone();
                self.task = None;
                let finished = result.unwrap_or_else(|message| Finished::Failed { activity, message });
                match &finished {
                    Finished::DeviceAdded { name, timings, .. } => {
                        app_log!("preparation done: added {name} in {:.0} s", timings.last().map_or(0.0, |(_, s)| *s))
                    }
                    Finished::Failed { activity: Activity::Preparing(id), message } => {
                        app_log!("preparation of {id} failed: {message}")
                    }
                    Finished::Failed { activity, message } => app_log!("{activity:?} failed: {message}"),
                    Finished::DeviceExported { .. } | Finished::DeviceImported { .. } => {}
                    Finished::LibraryMoved { .. } => {}
                }
                match &finished {
                    Finished::LibraryMoved { library, .. } => {
                        self.settings.library = library.clone();
                        self.dirs = self.dirs.clone().with_library(library.clone());
                        self.open_library();
                    }
                    Finished::Failed { activity: Activity::MovingLibrary { .. }, .. } => {
                        self.open_library();
                    }
                    _ => {}
                }
                self.finished = Some(finished);
                self.refresh();
            }
        }
        let current = self.current().map(|d| (d.id.clone(), d.board.clone(), d.build.clone()));
        let live = self.session.as_ref().filter(|s| s.phase.active());
        let socket = live.and_then(|s| s.usb_socket.clone());
        let usb_problem = live.and_then(|s| {
            s.usb_error.clone().or_else(|| {
                (!self.resources.usbmuxd().is_file())
                    .then(|| "App installs aren't included in this build (its USB bridge is missing).".to_string())
            })
        });
        self.store.follow(
            current.as_ref().map(|(i, b, v)| (i.as_str(), b.as_str(), v.as_str())),
            socket.as_deref(),
            usb_problem.as_deref(),
        );
        self.store.tick();
        self.tools.follow(current.as_ref().map_or("", |(id, _, _)| id.as_str()), socket.as_deref());
        self.tools.tick();
        let helpers = self.resources.guest_tools();
        self.imports.tick(self.session.iter_mut().chain(self.background.iter_mut()), &helpers);
        while let Ok(result) = self.exports.1.try_recv() {
            self.exporting = false;
            match result {
                Ok(path) => {
                    app_log!("logs exported");
                    self.notify(format!("Logs saved to {}", path.display()));
                }
                Err(e) => self.error = Some(e),
            }
        }
        if self.error != self.logged_error {
            if let Some(e) = &self.error {
                app_log!("error shown: {e}");
            }
            self.logged_error = self.error.clone();
        }
        if self.notice.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(4)) {
            self.notice = None;
        }
    }

    /// The last finished background operation, once.
    pub fn take_finished(&mut self) -> Option<Finished> {
        self.finished.take()
    }

    pub fn refresh(&mut self) {
        if let Some(library) = &self.library {
            match library.records() {
                Ok(records) => self.devices = records.into_iter().map(Device::from_record).collect(),
                Err(e) => self.error = Some(format!("Couldn't read your devices: {e}")),
            }
        }
    }

    pub fn selected(&self) -> Option<&Device> {
        self.devices.iter().find(|d| d.selected)
    }

    /// The device the session runs, else the selected one.
    pub fn current(&self) -> Option<&Device> {
        match &self.session {
            Some(s) => self.devices.iter().find(|d| d.id == s.record_id),
            None => self.selected(),
        }
    }

    /// The running device's emulator log (its session's) and serial console, for "why did the last app quit".
    pub fn device_logs(&self) -> crash::DeviceLogs {
        crash::DeviceLogs {
            engine: self.session.as_ref().map(|s| s.log_dir.clone()),
            serial: self.current().map(|d| d.record.state_path.join("serial.log")),
        }
    }

    /// Whether any device is running, on screen or in the background.
    pub fn any_running(&self) -> bool {
        self.session.is_some() || !self.background.is_empty()
    }

    /// The devices running (on screen or in the background) and their phases.
    pub fn running(&self) -> Vec<(String, Phase)> {
        let mut list: Vec<(String, Phase)> =
            self.session.iter().chain(&self.background).map(|s| (s.record_id.clone(), s.phase.clone())).collect();
        // A device a state is loading into stays running (states.rs, `restoring`).
        if let (Some(shown), Some(id)) = (self.shown_phase(), self.session.as_ref().map(|s| s.record_id.clone())) {
            if let Some(entry) = list.iter_mut().find(|(r, _)| *r == id) {
                entry.1 = shown;
            }
        }
        list
    }

    /// Stop every running device (closing the window). Whether any is still shutting down or refused (an app
    /// install is changing the device on screen).
    pub fn stop_all(&mut self) {
        self.stopping_all = true;
        self.stop_idle();
    }

    /// For `stop_all`: stop every running device that isn't installing an app; the rest stop once their installs end.
    fn stop_idle(&mut self) {
        for session in self.session.iter_mut().chain(&mut self.background) {
            if session.phase.active()
                && !session.stopping()
                && !self.store.mutating_on(session.usb_socket.as_deref())
                && !self.imports.adding(&session.record_id)
            {
                session.stop();
            }
        }
    }

    /// Pause every running device while the window is minimized (`pause_when_hidden`), and resume those it paused
    /// when the window comes back. Whether any was paused.
    pub fn set_hidden(&mut self, hidden: bool) -> bool {
        let sessions = self.session.iter_mut().chain(&mut self.background);
        if hidden {
            for session in sessions.filter(|s| matches!(s.phase, Phase::Running)) {
                session.set_paused(true);
                self.paused_for_hidden.push(session.record_id.clone());
            }
            !self.paused_for_hidden.is_empty()
        } else {
            let paused = std::mem::take(&mut self.paused_for_hidden);
            for session in sessions.filter(|s| paused.contains(&s.record_id)) {
                session.set_paused(false);
            }
            !paused.is_empty()
        }
    }

    /// iOS on the device on screen is changing its apps (an install it can't be stopped during).
    pub fn installing_on_screen(&self) -> bool {
        self.store.mutating_on(self.session.as_ref().and_then(|s| s.usb_socket.as_deref()))
            || self.session.as_ref().is_some_and(|s| self.imports.adding(&s.record_id))
    }

    /// Add files and folders to the current device's media import (the Tools view's Import, or a drop on the device).
    pub fn import_media(&mut self, paths: Vec<PathBuf>) {
        let Some(device) = self.current().cloned() else { return };
        app_log!("media import: {} path(s) for {}", paths.len(), device.name);
        self.imports.add(&device.id, &device.board, &device.build, &paths);
    }

    /// The current device's import queue.
    pub fn media_snapshot(&self) -> media::Snapshot {
        self.current().map(|d| self.imports.snapshot(&d.id)).unwrap_or_default()
    }

    /// Open an installed app on the device on screen (the Tools view's Apps tab).
    pub fn open_app(&mut self, bundle_id: &str) {
        if let Some(session) = self.session.as_mut().filter(|s| matches!(s.phase, Phase::Running)) {
            session.launch_app(bundle_id);
        }
    }

    /// Why the current device takes no media, if it doesn't.
    pub fn media_refusal(&self) -> Option<String> {
        self.current().and_then(|d| media::Imports::refusal(&d.board, &d.build))
    }

    pub fn session_active(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.phase.active())
    }

    pub fn busy(&self) -> Option<(&Activity, Progress)> {
        self.task.as_ref().map(|(a, t)| (a, t.progress()))
    }

    /// Whether the user cancelled the running background operation (it is winding down).
    pub fn task_cancelled(&self) -> bool {
        self.task.as_ref().is_some_and(|(_, t)| t.is_cancelled())
    }

    pub fn cancel_task(&mut self) {
        if let Some((_, task)) = &self.task {
            task.cancel();
        }
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }

    /// Open the device library where the settings keep it. A chosen folder that isn't there is left alone, so
    /// nothing lands on the disk a removable drive is mounted from. Whether it opened.
    fn open_library(&mut self) -> bool {
        self.library = None;
        self.missing_library = None;
        if let Some(custom) = self.dirs.missing_library() {
            app_log!("the devices folder {} isn't there", custom.display());
            self.missing_library = Some(custom.to_path_buf());
            self.devices.clear();
            return false;
        }
        match Library::open(&self.dirs.library()) {
            Ok(library) => self.library = Some(library),
            Err(e) => {
                self.error = Some(format!("Couldn't open your devices: {e}"));
                self.devices.clear();
                return false;
            }
        }
        self.refresh();
        true
    }

    /// Look for a missing devices folder again (its drive plugged in since).
    pub fn retry_library(&mut self) {
        if self.open_library() && self.interrupted.is_none() {
            self.interrupted = prepare::recover_interrupted(&self.dirs);
        }
    }

    /// Why the devices folder can't change now, if it can't.
    pub fn library_locked(&self) -> Option<String> {
        if self.any_running() {
            Some("Stop the running devices first".into())
        } else if self.task.is_some() {
            Some("Wait for the current task to finish".into())
        } else {
            None
        }
    }

    /// What choosing `picked` for the devices would do (Settings → Storage).
    pub fn library_choice(&self, picked: &Path) -> Result<library_move::Choice, String> {
        if let Some(reason) = self.library_locked() {
            return Err(reason);
        }
        library_move::plan(&self.dirs, picked)
    }

    /// Move the devices to `target` in the background ([`library_move::Choice::New`]).
    pub fn move_library(&mut self, target: PathBuf) {
        if let Some(reason) = self.library_locked() {
            self.error = Some(reason);
            return;
        }
        if self.missing_library.is_some() {
            return self.use_library(Some(target));
        }
        app_log!("moving the devices from {} to {}", self.dirs.library().display(), target.display());
        let m = library_move::Move::new(&self.dirs, &self.settings, &target);
        // The core keeps no files open between calls; dropped all the same, so nothing in the folder is in use.
        self.library = None;
        self.interrupted = None;
        let task = Task::spawn(self.waker.clone(), move |reporter| library_move::run(m, reporter));
        self.task = Some((Activity::MovingLibrary { to: target }, task));
    }

    /// Keep the devices in `target` from now on without moving any (none: the data folder's own library). The
    /// devices in the current folder stay there, to come back to.
    pub fn use_library(&mut self, target: Option<PathBuf>) {
        if let Some(reason) = self.library_locked() {
            self.error = Some(reason);
            return;
        }
        let default = self.dirs.default_library();
        let target = target.filter(|t| *t != default);
        app_log!(
            "devices are kept in {} now",
            target.as_deref().map_or_else(|| default.display().to_string(), |t| t.display().to_string())
        );
        if let Some(dir) = &target {
            if let Err(e) = std::fs::create_dir_all(dir.join("records")) {
                self.error = Some(format!("Couldn't use {}: {e}", dir.display()));
                return;
            }
        }
        self.settings.library = target.clone();
        self.dirs = self.dirs.clone().with_library(target);
        self.save_settings();
        self.interrupted = None;
        if self.open_library() {
            self.interrupted = prepare::recover_interrupted(&self.dirs);
        }
    }

    fn library(&self) -> Result<&Library, String> {
        self.library.as_ref().ok_or_else(|| "The device library is unavailable".to_string())
    }

    /// Move a device to the gap `gap` of the list (`device_order::gap_at`: 0 is above the first, `devices.len()` below
    /// the last), running or not. Saved in the library, so the order survives restarts and both apps share it.
    pub fn move_device(&mut self, id: &str, gap: usize) {
        let Some(from) = self.devices.iter().position(|d| d.id == id) else { return };
        let Some(to) = device_order::destination(from, gap, self.devices.len()) else { return };
        device_order::move_item(&mut self.devices, from, to);
        if let Err(e) = self.library().and_then(|l| l.move_to(id, to).map_err(|e| e.to_string())) {
            self.error = Some(format!("Couldn't reorder your devices: {e}"));
            self.refresh();
        }
    }

    /// Select a device, which is the one on screen. A device running on screen keeps running in the background, and
    /// a device already running in the background comes back on screen.
    pub fn select(&mut self, id: &str) {
        let result = self.library().and_then(|l| l.select(id).map_err(|e| e.to_string()));
        match result {
            Ok(()) => {
                self.bring_on_screen(id);
                self.refresh();
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Make `id`'s session (if it runs) the one on screen; the one there goes to the background, muted.
    fn bring_on_screen(&mut self, id: &str) {
        if self.session.as_ref().is_some_and(|s| s.record_id == id) {
            return;
        }
        if let Some(mut session) = self.session.take() {
            if session.phase.active() {
                // Only the device on screen is heard and hears the microphone.
                session.set_muted(true);
                session.set_microphone(false);
                session.set_paused(false);
                app_log!("{} keeps running in the background", session.name);
                self.background.push(session);
            }
        }
        if let Some(at) = self.background.iter().position(|s| s.record_id == id) {
            let mut session = self.background.remove(at);
            session.redraw();
            session.set_muted(self.settings.muted);
            session.set_microphone(self.settings.microphone);
            app_log!("{} is back on screen", session.name);
            self.session = Some(session);
        }
    }

    pub fn rename(&mut self, id: &str, name: &str) {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let result = self.library().and_then(|l| l.rename(id, &name).map_err(|e| e.to_string()));
        match result {
            Ok(()) => {
                for session in self.session.iter_mut().chain(&mut self.background) {
                    if session.record_id == id {
                        session.name = name.clone();
                    }
                }
                self.notify(format!("Renamed to {name}"));
                self.refresh();
            }
            Err(e) => self.error = Some(format!("Couldn't rename it: {e}")),
        }
    }

    pub fn remove(&mut self, id: &str) {
        if self.running().iter().any(|(r, _)| r == id) {
            return;
        }
        let result = self.library().and_then(|l| l.remove(id).map_err(|e| e.to_string()));
        match result {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(self.dirs.pairing(id));
                let _ = std::fs::remove_dir_all(self.dirs.network().join(id));
                self.notify("Device deleted");
                self.refresh();
            }
            Err(e) => self.error = Some(format!("Couldn't delete it: {e}")),
        }
    }

    /// Start the selected device. `recover` cold-boots state that was not shut down cleanly.
    pub fn start(&mut self, recover: bool) {
        self.start_with(recover, None);
    }

    /// Start the selected device, from a save state of it when one is given (its storage replaces the device's).
    fn start_with(&mut self, recover: bool, load_state: Option<String>) {
        if self.session_active() || matches!(self.task, Some((Activity::MovingLibrary { .. }, _))) {
            return;
        }
        let Some(device) = self.selected().cloned() else {
            self.error = Some("Select a device first".into());
            return;
        };
        // Hand over newer bundled guest tools; iOS installs them during this boot. Not to a save state: it runs the
        // guest tools it was saved with, and the record's must stay theirs for it to load.
        let tools = GuestTools::new(self.resources.guest_tools());
        if let Some(pack) = tools
            .newer_than(device.record.guest_package_path.as_deref(), &device.board, &device.build)
            .filter(|_| load_state.is_none())
        {
            if let Ok(library) = self.library() {
                match library.set_guest_package(&device.id, &pack) {
                    Ok(_) => app_log!("guest tools for {} updated to {}", device.name, pack.display()),
                    Err(e) => app_log!("guest tools update for {} failed: {e}", device.name),
                }
            }
        }
        // iOS's console starts over each boot: keep the one before, as the engine log does.
        let serial = device.record.state_path.join("serial.log");
        if serial.is_file() {
            let _ = std::fs::rename(&serial, device.record.state_path.join("serial.prev.log"));
        }
        app_log!(
            "{} {} ({} {} {})",
            if load_state.is_some() {
                "loading a save state of"
            } else if recover || device.dirty {
                "recovering"
            } else {
                "starting"
            },
            device.name,
            device.model,
            device.board,
            device.build
        );
        let options = StartOptions {
            library: self.dirs.library(),
            record_id: device.id.clone(),
            name: device.name.clone(),
            engine: self.resources.engine(),
            recover: recover || device.dirty,
            audio: true,
            headphones: self.settings.headphones,
            muted: self.settings.muted,
            microphone: self.settings.microphone,
            location: self.settings.location,
            // The engine log is one file: a device started while another runs logs in a folder of its own.
            log_dir: if self.background.is_empty() {
                self.dirs.logs()
            } else {
                self.dirs.logs().join(format!("device-{}", &device.id[..8.min(device.id.len())]))
            },
            // Settings → Fewer pauses when apps open: the engine's code-cache flushes as an app opens and once it
            // settles cost a pause each but are worth ~5% in games (docs/PERFORMANCE.md).
            extra_env: if self.settings.fewer_app_pauses {
                vec![("LT_FLUSH_ON_APP".into(), "off".into()), ("LT_FLUSH_SETTLE".into(), "off".into())]
            } else {
                Vec::new()
            },
            usb: usb_args(&self.dirs, &self.resources, &device.id),
            network: Some(network_args(&self.dirs, &self.resources, &device.id, self.settings.network.config())),
            load_state,
        };
        match Session::start(options, self.waker.clone()) {
            Ok(session) => {
                self.error = None;
                self.session = Some(session);
            }
            Err(e) => self.error = Some(e),
        }
        self.refresh();
    }

    /// Save LightTouch's logs as a zip at `dest` in the background (Settings › Diagnostics › Export logs, and the
    /// preparation pages' Save logs). A notice says where when it is done.
    pub fn export_logs(&mut self, dest: PathBuf) {
        if self.exporting {
            return;
        }
        let running = self
            .session
            .as_ref()
            .filter(|s| s.phase.active())
            .map(|s| (s.record_id.clone(), s.phase.label().to_string()));
        let request = diagnostics::ExportRequest {
            dirs: self.dirs.clone(),
            devices: self.devices.clone(),
            current: self.current().map(|d| d.id.clone()),
            running,
            settings: self.settings.clone(),
            gpu: self.gpu.clone(),
            guest_socket: self.store.guest_socket(),
        };
        self.exporting = true;
        self.notify("Saving the logs…");
        let (tx, waker) = (self.exports.0.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let _ = tx.send(diagnostics::export(&request, &dest).map(|_| dest));
            waker();
        });
    }

    /// Whether a log export is running.
    pub fn exporting_logs(&self) -> bool {
        self.exporting
    }

    pub fn stop(&mut self) {
        if self.store.mutating_on(self.session.as_ref().and_then(|s| s.usb_socket.as_deref())) {
            self.notify("An app is being installed; stop the device once it finishes.");
            return;
        }
        if self.session.as_ref().is_some_and(|s| self.imports.adding(&s.record_id)) {
            self.notify("iOS is adding an item to its library; stop the device once it finishes.");
            return;
        }
        if let Some(session) = &mut self.session {
            session.stop();
        }
    }

    pub fn force_stop(&mut self) {
        if let Some(session) = &mut self.session {
            session.force_stop();
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if let Some(session) = &mut self.session {
            session.set_paused(paused);
        }
    }

    /// Pause the guest and freeze its last two minutes of frames for the frame inspector. The flag says whether this
    /// paused it, so closing the inspector resumes it.
    pub fn inspect(&mut self) -> Option<(inspector::Snapshot, bool)> {
        let session = self.session.as_mut()?;
        let pause = matches!(session.phase, Phase::Running);
        if pause {
            session.pause_for_inspector();
        }
        let events = session.claim_timing();
        let mut snapshot = session.timeline.snapshot(&session.name, Some(session.log_dir.clone()));
        snapshot.events = events;
        Some((snapshot, pause))
    }

    /// Save an inspector range as a report folder; returns it.
    pub fn save_frame_report(&mut self, snapshot: &inspector::Snapshot, from: u64, to: u64) -> Option<PathBuf> {
        let app = self.session.as_ref().and_then(|s| s.frontmost.as_ref()).map(|(_, name)| name.clone());
        match inspector::save_report(snapshot, app.as_deref(), from, to, &self.dirs.reports(), &chrono_like_stamp()) {
            Ok(folder) => Some(folder),
            Err(e) => {
                self.error = Some(e);
                None
            }
        }
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.settings.muted = muted;
        self.save_settings();
        if let Some(session) = &mut self.session {
            session.set_muted(muted);
        }
    }

    pub fn set_microphone(&mut self, on: bool) {
        self.settings.microphone = on;
        self.save_settings();
        if let Some(session) = &mut self.session {
            session.set_microphone(on);
        }
    }

    /// Save Settings → Location and tell every running device, on screen or in the background: the position is the
    /// app's, not a device's. An out-of-range position is refused with a message.
    pub fn set_location(&mut self, location: lighttouch_core::location::Location) {
        if !location.valid() {
            self.error = Some("Latitude is -90 to 90 and longitude -180 to 180 degrees".into());
            return;
        }
        if location == self.settings.location {
            return;
        }
        self.settings.location = location;
        self.save_settings();
        for session in self.session.iter_mut().chain(&mut self.background) {
            session.set_location(location);
        }
    }

    /// Save Settings → Network and apply it to the running session, including turning networking on or off.
    pub fn set_network(&mut self, network: network::NetworkSettings) {
        if let Err(e) = network.validate(network::Day::today()) {
            self.error = Some(e);
            return;
        }
        if network == self.settings.network {
            return;
        }
        self.settings.network = network;
        self.save_settings();
        let config = self.settings.network.config();
        if let Some(session) = &mut self.session {
            session.set_network(config);
        }
    }

    /// How the keyboard reaches the device on screen, or `None` when it can't type into it.
    pub fn typing_backend(&self) -> Option<typing::Backend> {
        self.current().and_then(|d| typing::backend(&d.board, &d.build))
    }

    /// Whether the keyboard can type into the device on screen.
    pub fn typing_available(&self) -> bool {
        self.typing_backend().is_some()
    }

    /// Type keys into the running device, by whichever way reaches it.
    pub fn type_keys(&mut self, keys: &[typing::TypedKey]) {
        let backend = self.typing_backend();
        let Some(session) = &mut self.session else { return };
        match backend {
            Some(typing::Backend::UsbKeyboard) => session.type_usb(keys),
            Some(typing::Backend::GuestTools) => session.type_keys(keys),
            None => {}
        }
    }

    /// Plug the host keyboard into a device that takes a USB keyboard while `wanted` (keys type, and it is running
    /// and iOS is up), and take it out otherwise, which brings iOS's on-screen keyboard back for the mouse.
    pub fn sync_usb_keyboard(&mut self, wanted: bool) {
        if self.typing_backend() != Some(typing::Backend::UsbKeyboard) {
            return;
        }
        let Some(session) = &mut self.session else { return };
        let running = matches!(session.phase, session::Phase::Running);
        if wanted && running && !session.guest_up() {
            session.watch_frontmost();
        }
        // Not while a state is saved or loaded: it is taken out for the save, and loaded states have none
        session.set_usb_keyboard(wanted && running && session.guest_up() && session.state_job.is_none());
    }

    /// F2 and the Keyboard button: from typing to shortcuts and back, remembered. A device that can't be typed into
    /// has only its shortcuts, so there is nothing to switch.
    pub fn toggle_keyboard_mode(&mut self) {
        if self.typing_available() {
            self.settings.keyboard_mode = self.settings.keyboard_mode.other();
            self.save_settings();
        }
    }

    pub fn save_settings(&mut self) {
        if let Err(e) = self.settings.save(&self.dirs.settings()) {
            self.error = Some(format!("Couldn't save settings: {e}"));
        }
    }

    /// Install `pack` (an .itpack) into the selected device, as Android's "Update guest tools": iOS installs it at
    /// the device's next start.
    pub fn update_guest_tools(&mut self, pack: &Path) {
        let Some(device) = self.selected().cloned() else { return };
        if self.session_active() {
            self.error = Some(format!("Stop {} first", device.name));
            return;
        }
        let result =
            self.library().and_then(|library| library.set_guest_package(&device.id, pack).map_err(|e| e.to_string()));
        match result {
            Ok(_) => {
                app_log!("guest tools for {} replaced with {}", device.name, pack.display());
                self.notify("Guest tools updated; they install at the next start");
                self.refresh();
            }
            Err(e) => self.error = Some(format!("Couldn't update the guest tools: {e}")),
        }
    }

    /// Start or stop recording an engine profile of the running device (Settings > Diagnostics).
    pub fn toggle_recording(&mut self) {
        let Some(session) = &mut self.session else { return };
        if let Some(dir) = session.stop_recording() {
            self.notify(format!("Profile saved to {}", dir.display()));
        } else if let Err(e) = session.start_recording(&self.dirs.profiles(), &chrono_like_stamp()) {
            self.error = Some(format!("Couldn't record a profile: {e}"));
        }
    }

    /// While a profile records: how long, and how big so far.
    pub fn recording_status(&self) -> Option<String> {
        let (dir, started) = self.session.as_ref()?.recording.as_ref()?;
        let bytes = std::fs::metadata(dir.join("events.tsv")).map_or(0, |m| m.len());
        Some(format!("Recording… {} s, {:.1} MB", started.elapsed().as_secs(), bytes as f64 / 1e6))
    }

    /// Save the current guest screen into the Pictures folder.
    pub fn screenshot(&mut self) {
        let dir = self.dirs.screenshots();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.error = Some(format!("Couldn't save the screenshot: {e}"));
            return;
        }
        let stamp = chrono_like_stamp();
        let path = dir.join(format!("LightTouch {stamp}.png"));
        let Some(session) = &self.session else { return };
        let (tx, waker) = (self.screenshots.0.clone(), self.waker.clone());
        if let Err(e) = session.save_png(&path, move |result| {
            let _ = tx.send(result.map(|_| dir));
            waker();
        }) {
            self.error = Some(format!("Couldn't save the screenshot: {e}"));
        }
    }

    /// Prepare a device from an IPSW in the background.
    pub fn prepare(&mut self, request: prepare::PrepareRequest) {
        if self.task.is_some() {
            return;
        }
        if let Some(missing) = &self.missing_library {
            self.error = Some(format!("Your devices folder {} isn't there (Settings → Storage)", missing.display()));
            return;
        }
        let context = prepare::PrepareContext {
            dirs: self.dirs.clone(),
            resources: self.resources.clone(),
            devices: self.devices.clone(),
            waker: self.waker.clone(),
        };
        app_log!("preparing {} (jailbreak: {})", request.firmware_id, request.jailbreak);
        let activity = Activity::Preparing(request.firmware_id.clone());
        let task = Task::spawn(self.waker.clone(), move |reporter| prepare::run(context, request, reporter));
        self.task = Some((activity, task));
    }

    /// Export a stopped device to a device file at `dest` in the background (its right-click menu's Export…).
    pub fn export_device(&mut self, id: &str, dest: PathBuf) {
        if self.task.is_some() {
            return;
        }
        let Some(device) = self.devices.iter().find(|d| d.id == id).cloned() else { return };
        if self.running().iter().any(|(r, phase)| r == id && phase.active()) {
            self.error = Some(format!("Stop {} before exporting it", device.name));
            return;
        }
        app_log!("exporting {} to {}", device.name, dest.display());
        let activity = Activity::Exporting { name: device.name.clone(), dest: dest.clone() };
        let library = self.dirs.library();
        let task = Task::spawn(self.waker.clone(), move |reporter| {
            transfer::export(&library, &device.id, &device.name, &dest, reporter)
        });
        self.task = Some((activity, task));
    }

    /// Add the device in a device file (another LightTouch's export) in the background.
    pub fn import_device(&mut self, source: PathBuf) {
        if self.task.is_some() {
            return;
        }
        if let Some(missing) = &self.missing_library {
            self.error = Some(format!("Your devices folder {} isn't there (Settings → Storage)", missing.display()));
            return;
        }
        app_log!("importing a device from {}", source.display());
        let activity = Activity::Importing(source.clone());
        let library = self.dirs.library();
        let select = !self.session_active();
        let task =
            Task::spawn(self.waker.clone(), move |reporter| transfer::import(&library, &source, select, reporter));
        self.task = Some((activity, task));
    }

    pub fn dismiss_error(&mut self) {
        self.error = None;
    }
}

/// "2026-10-24 at 21.05.33" in local-ish time without a date library: UTC is fine for file names.
pub(crate) fn chrono_like_stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let (days, rem) = (secs / 86400, secs % 86400);
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if mo <= 2 { 1 } else { 0 };
    format!("{y:04}-{mo:02}-{d:02} at {h:02}.{m:02}.{s:02}")
}

/// Logs from before docs/LOGS.md: a session log per device start, and firmwarekit's own.
fn remove_old_logs(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if (name.starts_with("session-") && name.ends_with(".log")) || name == "firmwarekit.log" {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The data folder, with the device library where its settings keep it (for the command line; the app's `Model`
/// applies the setting itself).
pub fn data_dirs() -> DataDirs {
    data_dirs_in(lighttouch_core::paths::data_root())
}

fn data_dirs_in(root: PathBuf) -> DataDirs {
    let dirs = DataDirs::new(root);
    let library = Settings::load(&dirs.settings()).library;
    dirs.with_library(library)
}

/// The networking a session of `record` starts with: `config`, the device's proxy folder, and where its guest
/// helpers come from.
pub fn network_args(
    dirs: &DataDirs,
    resources: &Resources,
    record: &str,
    config: lighttouch_core::network::NetworkConfig,
) -> lighttouch_core::protocol::NetworkArgs {
    let info = lighttouch_core::library::Library::open(&dirs.library()).and_then(|l| l.record(record)).ok();
    lighttouch_core::protocol::NetworkArgs {
        config,
        directory: dirs.network().join(record),
        guest_tools: resources.guest_tools(),
        helpers_on_system: info.is_some_and(|r| r.board == "n42ap"),
    }
}

/// The USB link for a session of `record`, when this build has the bridge.
pub fn usb_args(dirs: &DataDirs, resources: &Resources, record: &str) -> Option<lighttouch_core::protocol::UsbArgs> {
    let daemon = resources.usbmuxd();
    let info = lighttouch_core::library::Library::open(&dirs.library()).and_then(|l| l.record(record)).ok();
    daemon.is_file().then(|| lighttouch_core::protocol::UsbArgs {
        daemon,
        pairing: dirs.pairing(record),
        log: dirs.logs().join(format!("usbmuxd-{}.log", &record[..8.min(record.len())])),
        app_pairs: info.as_ref().is_some_and(|r| r.board == "n42ap"),
        pairing_seed: info.as_ref().map(|r| r.base_path.join("pairing")).filter(|p| p.is_dir()),
    })
}
