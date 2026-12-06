//! `lighttouch worker <args json>`: one device session in its own process. Opens and verifies the record, boots the
//! engine, copies each new frame into the UI's shared memory, plays guest audio, and speaks the line protocol in
//! `lighttouch_core::protocol` (commands on stdin, events on stdout, log on stderr).
use crate::audio;
use lighttouch_core::frames::{FrameMeta, FrameWriter};
use lighttouch_core::library::Library;
use lighttouch_core::network::{NetworkConfig, Proxy, SocketDir};
use lighttouch_core::protocol::{Command, Event, NetworkArgs, NetworkStatus, StatusEvent, WorkerArgs};
use lighttouch_core::runtime::{self, BootOptions, Device, NetworkBoot, NetworkMode, Runtime, State};
use lighttouch_core::{monotonic_ns, process_cpu_ns, sys};
use lighttouch_model::network::{self as guest_network, GuestAgent, NetworkSession};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub fn main(args: &[String]) -> i32 {
    let parsed: WorkerArgs = match args.first().map(|a| serde_json::from_str(a)) {
        Some(Ok(parsed)) => parsed,
        _ => {
            eprintln!("usage: lighttouch worker '<WorkerArgs json>'");
            return 64;
        }
    };
    // The USB bridge listens before the engine starts (the engine dials it when the guest brings USB up), and its
    // address goes into the environment before this process has other threads.
    let usb = parsed.usb.as_ref().map(|usb| {
        let bridge = lighttouch_services::bridge::Bridge::start(
            &usb.daemon,
            &usb.pairing,
            usb.pairing_seed.as_deref(),
            &usb.log,
            usb.app_pairs,
        );
        if let Ok(bridge) = &bridge {
            set_engine_env("IT_USB_TCP", &bridge.guest_socket.to_string_lossy());
        }
        bridge
    });
    // OpenSSL reads SSL_CERT_FILE when the proxy is made: the host's trusted roots, where its own defaults have none.
    // Set before any thread starts, since networking can be turned on later in the session.
    if let Some(network) = parsed.network.as_ref() {
        let cache = network.directory.parent().unwrap_or(&network.directory);
        if let Some(roots) = lighttouch_core::network::trust_roots(cache) {
            set_engine_env("SSL_CERT_FILE", &roots.to_string_lossy());
        }
    }
    let events = spawn_event_writer(take_stdout());
    let commands = spawn_command_reader();
    match run(parsed, &events, commands, usb) {
        Ok(outcome) => {
            let _ = events.send(Event::Exit { clean: outcome.clean, dirty: outcome.dirty, message: outcome.message });
            drop(events);
            // Give the writer a moment to flush the exit event.
            thread::sleep(Duration::from_millis(50));
            if outcome.clean { 0 } else { 2 }
        }
        Err(message) => {
            eprintln!("session failed: {message}");
            let _ = events.send(Event::Exit { clean: false, dirty: true, message });
            drop(events);
            thread::sleep(Duration::from_millis(50));
            2
        }
    }
}

/// Set a variable the engine reads with `getenv`. On Windows that is the C runtime's own copy of the environment,
/// made at startup, which `SetEnvironmentVariableW` (Rust's `set_var`) doesn't reach: msvcrt's `_putenv_s` does,
/// and the engine shares this process's msvcrt.
fn set_engine_env(name: &str, value: &str) {
    // SAFETY: called before the engine and the session's threads start.
    unsafe { std::env::set_var(name, value) };
    #[cfg(windows)]
    {
        unsafe extern "C" {
            fn _putenv_s(name: *const std::ffi::c_char, value: *const std::ffi::c_char) -> i32;
        }
        if let (Ok(n), Ok(v)) = (std::ffi::CString::new(name), std::ffi::CString::new(value)) {
            unsafe { _putenv_s(n.as_ptr(), v.as_ptr()) };
        }
    }
}

struct Outcome {
    clean: bool,
    dirty: bool,
    message: String,
}

/// Keep stdout for the protocol and send everything else written there (the engine's `printf`s, which would land
/// in the middle of events) to stderr, the log. On Windows this also takes the C runtime's stdout off a pipe, where
/// it is fully buffered and the engine's lines never arrive.
fn take_stdout() -> std::fs::File {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        // SAFETY: called before the session's threads start; fd 1 and 2 are the standard streams.
        unsafe {
            let fd = libc::dup(1);
            assert!(fd >= 0, "dup stdout");
            libc::dup2(2, 1);
            std::fs::File::from_raw_fd(fd)
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
        // msvcrt, which the engine shares: its descriptors, and `stdout` as the second entry of its FILE table.
        unsafe extern "C" {
            fn _dup(fd: i32) -> i32;
            fn _dup2(from: i32, to: i32) -> i32;
            fn _get_osfhandle(fd: i32) -> isize;
            fn __iob_func() -> *mut u8;
            fn setvbuf(file: *mut u8, buffer: *mut u8, mode: i32, size: usize) -> i32;
        }
        const FILE_SIZE: usize = 48;
        const IONBF: i32 = 4;
        // SAFETY: called before the session's threads start; the duplicate descriptor stays open for the process's
        // life, so the handle it owns outlives the File.
        unsafe {
            let fd = _dup(1);
            assert!(fd >= 0, "dup stdout");
            let protocol = std::fs::File::from_raw_handle(_get_osfhandle(fd) as _);
            _dup2(2, 1);
            setvbuf(__iob_func().add(FILE_SIZE), std::ptr::null_mut(), IONBF, 0);
            SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE));
            protocol
        }
    }
}

fn spawn_event_writer(mut out: std::fs::File) -> Sender<Event> {
    let (tx, rx) = mpsc::channel::<Event>();
    thread::Builder::new()
        .name("events".into())
        .spawn(move || {
            for event in rx {
                if out.write_all(event.to_line().as_bytes()).and_then(|_| out.flush()).is_err() {
                    break;
                }
            }
        })
        .expect("spawn event writer");
    tx
}

/// Commands from the UI. A closed stdin means the UI went away: treat it as Stop.
fn spawn_command_reader() -> Receiver<Command> {
    let (tx, rx) = mpsc::channel::<Command>();
    thread::Builder::new()
        .name("commands".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Command>(&line) {
                    Ok(command) => {
                        if tx.send(command).is_err() {
                            return;
                        }
                    }
                    Err(e) => eprintln!("ignoring malformed command ({e}): {line}"),
                }
            }
            let _ = tx.send(Command::Stop);
        })
        .expect("spawn command reader");
    rx
}

/// Wakes the frame thread from the runtime's publisher thread.
struct FrameSignal {
    pending: Mutex<bool>,
    ready: Condvar,
}

unsafe extern "C" fn frame_listener(opaque: *mut std::ffi::c_void, _sequence: u64) {
    let signal = unsafe { &*(opaque as *const FrameSignal) };
    *signal.pending.lock().unwrap() = true;
    signal.ready.notify_one();
}

fn run(
    args: WorkerArgs,
    events: &Sender<Event>,
    commands: Receiver<Command>,
    usb: Option<lighttouch_services::Result<lighttouch_services::bridge::Bridge>>,
) -> Result<Outcome, String> {
    let library = Library::open(&args.library).map_err(|e| format!("open the device library: {e}"))?;
    let record = library.record(&args.record).map_err(|e| e.to_string())?;
    eprintln!("session: {} ({} {}), recover={}", record.name, record.board, record.build, args.recover);

    // Admission: verify the device's files (fast when the digest cache is warm).
    // A previous session of this device may still be finishing its shutdown (its window closed moments ago):
    // wait for it briefly rather than failing.
    let busy_until = Instant::now() + Duration::from_secs(15);
    let device = loop {
        let mut last_report = Instant::now() - Duration::from_secs(1);
        // A state replaces the device's storage, clean or not.
        let recover = args.recover || args.load_state.is_some();
        let opened = Device::open(&library, &record.id, recover, &mut |done, total| {
            if last_report.elapsed() >= Duration::from_millis(100) || done == total {
                last_report = Instant::now();
                let _ = events.send(Event::Admission { done, total });
            }
            true
        });
        match opened {
            Err(e) if e.is(sys::LT_BUSY) && Instant::now() < busy_until => {
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) if e.is(sys::LT_BUSY) => {
                return Err("This device is still in use by another LightTouch session. Stop it there, or wait \
                            for it to finish shutting down."
                    .into());
            }
            Err(e) if e.is(sys::LT_DIRTY) => {
                return Err("This device wasn't shut down cleanly. Recover it to start it again.".into());
            }
            Err(e) => return Err(format!("Couldn't open the device: {e}")),
            Ok(device) => break device,
        }
    };
    drop(library);

    let board = runtime::board_info(&args.engine, &record.board).map_err(|e| format!("engine: {e}"))?;
    let _ = events.send(Event::Board { info: board.clone() });
    let headphones = args.headphones && board.has(runtime::BoardInfo::HEADPHONES);
    let mut network = args.network.as_ref().map(Networking::prepare);
    let mut media = MediaCommits::default();
    let mut opens = AppOpens::default();
    let options = BootOptions {
        engine: args.engine.clone(),
        bootrom: record.bootrom_path.clone(),
        guest_package: record.guest_package_path.clone(),
        serial_log: Some(record.state_path.join("serial.log")),
        audio: args.audio,
        headphones,
        network: network.as_ref().and_then(Networking::boot),
        load_state: args.load_state.clone(),
    };
    let _bridge = match usb {
        Some(Ok(bridge)) => {
            let _ = events.send(Event::Usb { socket: Some(bridge.mux_socket.clone()), error: None });
            Some(bridge)
        }
        Some(Err(e)) => {
            eprintln!("usb: {e}");
            let _ = events.send(Event::Usb { socket: None, error: Some(e.to_string()) });
            None
        }
        None => None,
    };
    let runtime = Arc::new(Runtime::create(device, &options).map_err(|e| format!("Couldn't start the engine: {e}"))?);

    let mut writer = FrameWriter::open(&args.frames).map_err(|e| format!("frame memory: {e}"))?;
    let signal = Arc::new(FrameSignal { pending: Mutex::new(false), ready: Condvar::new() });
    let frames_done = Arc::new(AtomicBool::new(false));
    unsafe { runtime.set_frame_listener(Some(frame_listener), Arc::as_ptr(&signal) as *mut _) }
        .map_err(|e| e.to_string())?;
    let frame_thread = {
        let (runtime, signal, done, events) = (runtime.clone(), signal.clone(), frames_done.clone(), events.clone());
        thread::Builder::new()
            .name("frames".into())
            .spawn(move || {
                let mut since = 0u64;
                while !done.load(Ordering::Relaxed) {
                    {
                        let mut pending = signal.pending.lock().unwrap();
                        if !*pending {
                            pending = signal.ready.wait_timeout(pending, Duration::from_millis(100)).unwrap().0;
                        }
                        if !*pending {
                            continue;
                        }
                        *pending = false;
                    }
                    let mut published = None;
                    writer.publish(|pixels| match runtime.copy_frame(pixels, &mut since) {
                        Ok(Some(info)) => {
                            published = Some((info.sequence, info.timestamp_ns));
                            Some(FrameMeta {
                                width: info.width,
                                height: info.height,
                                stride: info.stride,
                                sequence: info.sequence,
                                timestamp_ns: info.timestamp_ns,
                                published_ns: 0,
                            })
                        }
                        Ok(None) => None,
                        Err(e) => {
                            eprintln!("frame copy: {e}");
                            None
                        }
                    });
                    if let Some((sequence, timestamp_ns)) = published {
                        let published_ns =
                            if timestamp_ns > 0 { timestamp_ns } else { lighttouch_core::monotonic_ns() };
                        let _ = events.send(Event::Frame { sequence, published_ns });
                    }
                }
            })
            .expect("spawn frame thread")
    };

    let audio = if args.audio {
        match audio::Output::open() {
            Ok(output) => Some(output),
            Err(e) => {
                eprintln!("audio unavailable: {e}");
                None
            }
        }
    } else {
        None
    };

    // Settings → Location, before start: the GPS receiver takes it once the engine is ready.
    if let Err(e) = runtime.set_location(&args.location) {
        eprintln!("location: {e}");
    }
    lighttouch_core::network::set_wifi_location(&args.location);
    runtime.start().map_err(|e| format!("Couldn't start iOS: {e}"))?;
    let _ = events.send(Event::Started);

    let trace_input = std::env::var_os("LIGHTTOUCH_TRACE_INPUT").is_some();
    // LIGHTTOUCH_PCM_DUMP=FILE: every frame of guest audio the worker pulls, as raw 44.1 kHz stereo S16LE, whether or
    // not a host output plays it, to measure levels headless; FILE.times gets "<monotonic ns> <frames so far>" per pull.
    let mut pcm_dump = std::env::var_os("LIGHTTOUCH_PCM_DUMP").and_then(|path| {
        let mut times = path.clone();
        times.push(".times");
        Some((
            std::io::BufWriter::new(std::fs::File::create(&path).ok()?),
            std::io::BufWriter::new(std::fs::File::create(times).ok()?),
            0u64,
        ))
    });
    let mut pcm = vec![0i16; 4096 * 2];
    // The core reports LT_UNSUPPORTED (by a C++ throw) when the session runs without audio: ask once.
    let mut pcm_live = true;
    let mut stopping_since: Option<Instant> = None;
    // When iOS was asked to shut down (the core may first wait for a booting guest's agent): the grace counts from
    // then.
    let mut shutdown_asked: Option<Instant> = None;
    let mut last_status: Option<(StatusEvent, Instant)> = None;
    let mut reported_input = 0u64;
    // Motion samples sent and turned away, noted in the log every 10 s while they flow (errors aren't events: the
    // stream drops them), so a session log shows whether tilt reached the engine.
    let mut motion = MotionStats::default();
    // The newest motion sample the engine hasn't taken yet (see PendingMotion).
    let mut pending_motion: Option<PendingMotion> = None;
    let mut pending_guest: Option<u64> = None;
    // Typed text (Command::Type) waiting for the guest agent, the request under way, and one the core wasn't ready to
    // take yet. Typing has its own slot in the one-request-at-a-time guest channel, shared with `pending_guest`.
    let guest_serial = record
        .guest_package_path
        .as_deref()
        .and_then(|pack| lighttouch_catalog::guest_tools::serial(pack, &record.board, &record.build).ok());
    let mut typing = lighttouch_model::typing::TypingQueue::for_serial(guest_serial);
    let mut typing_held: Option<lighttouch_model::typing::Request> = None;
    let mut pending_typing: Option<u64> = None;
    // Keys for the USB keyboard (Command::Keys) the engine hasn't taken yet: its ring is bounded, and fills when a
    // paste or a held key outruns the guest.
    let mut usb_keys = UsbKeys::default();
    let mut usb_plugged = false;
    let mut microphone = Microphone { enabled: args.microphone, ..Default::default() };
    let mut gps = GpsSession::default();
    let mut modem = Modem { present: lighttouch_core::carrier::board_has_modem(&record.board), ..Default::default() };
    let mut ui_gone = false;
    // Ended on purpose without a shutdown (Command::Discard), to load a state over this session.
    let mut discarded = false;
    let mut load_reported = (Instant::now(), false);
    let grace = Duration::from_millis(sys::LT_SHUTDOWN_GRACE_MS as u64);
    let outcome = loop {
        // Commands.
        loop {
            let command = match commands.try_recv() {
                Ok(command) => command,
                Err(TryRecvError::Empty) => break,
                // The UI went away: stop, once, and carry on polling so the shutdown completes.
                Err(TryRecvError::Disconnected) if ui_gone => break,
                Err(TryRecvError::Disconnected) => {
                    ui_gone = true;
                    eprintln!("the app closed; shutting down");
                    Command::Stop
                }
            };
            let command = match command {
                Command::Motion { acceleration, gyro } => {
                    pending_motion = Some(PendingMotion { acceleration, gyro, since: Instant::now() });
                    continue;
                }
                // Anything else (a release, a pause) comes after the motion sent before it; one the engine turns
                // away for coming too soon is offered again after.
                command => {
                    flush_motion(&runtime, &mut pending_motion, &mut motion);
                    command
                }
            };
            let name = command_name(&command);
            let result = match command {
                Command::Touch { contacts } => {
                    if trace_input {
                        eprintln!("touch {contacts:?}");
                    }
                    let result = runtime.touch(monotonic_ns(), &contacts);
                    if trace_input {
                        // This batch's own result: the status poll below only sees the newest batch.
                        std::thread::sleep(Duration::from_millis(20));
                        eprintln!("touch result {result:?} {:?}", runtime.input_status());
                    }
                    result
                }
                Command::Button { button, down } => {
                    if trace_input {
                        eprintln!("button {button} {}", if down { "down" } else { "up" });
                    }
                    runtime.button(button, down)
                }
                Command::Pause { paused } => {
                    if let Some(a) = &audio {
                        a.clear();
                    }
                    runtime.pause(paused)
                }
                Command::Stop => {
                    if stopping_since.is_some() {
                        Ok(())
                    } else {
                        stopping_since = Some(Instant::now());
                        if let Some(network) = &network {
                            network.stop.store(true, Ordering::Relaxed);
                        }
                        runtime.request_shutdown()
                    }
                }
                Command::CancelInput => runtime.cancel_input(),
                Command::Motion { .. } => unreachable!("motion samples are taken above"),
                Command::Screenshot { path } => runtime.screenshot_bmp(&path).map(|_| {
                    let _ = events.send(Event::Screenshot { path });
                }),
                // Guest requests ask the guest tools questions (which app is in front); while iOS boots, or with
                // the tools missing, the engine turns them away. That is an answer ("rejected", state 3) the asker
                // copes with, not an error for the player: noted in the session log only.
                Command::Guest { operation, argument, timeout_ms } => {
                    match runtime.guest_request(operation, &argument, timeout_ms) {
                        Ok(id) => pending_guest = Some(id),
                        Err(e) => guest_rejected(events, 0, &e.to_string()),
                    }
                    Ok(())
                }
                Command::Type { text } => {
                    if stopping_since.is_none() {
                        typing.push(&text);
                    }
                    Ok(())
                }
                Command::Keyboard { attached } => {
                    // What waits for a keyboard that is going away is not for the next one
                    usb_keys.clear();
                    eprintln!("keyboard: {} the USB keyboard", if attached { "plugging in" } else { "taking out" });
                    usb_plugged = attached;
                    runtime.keyboard(attached)
                }
                Command::Keys { events: keys } => {
                    usb_keys.extend(keys);
                    Ok(())
                }
                Command::Profile { path } => runtime.profile(path.as_deref()),
                Command::Mute { muted } => {
                    if let Some(a) = &audio {
                        a.set_muted(muted);
                    }
                    Ok(())
                }
                Command::Microphone { on } => {
                    microphone.enabled = on;
                    Ok(())
                }
                Command::Location { location } => {
                    lighttouch_core::network::set_wifi_location(&location);
                    runtime.set_location(&location)
                }
                Command::Network { config } => {
                    if let Some(network) = &mut network {
                        network.session.request(config);
                    }
                    Ok(())
                }
                Command::ReloadCarrier => runtime.reload_carrier(),
                Command::HoldStorageSync { hold } => runtime.hold_storage_sync(hold),
                Command::Modem { action } => runtime.modem(&action).map(|_| modem.wrote()),
                Command::SaveState { name } => {
                    // A state saved with the USB keyboard plugged in won't load into a machine that boots without
                    // it: take it out first (the call returns once it is out); the app plugs it in again after.
                    if std::mem::take(&mut usb_plugged) {
                        usb_keys.clear();
                        eprintln!("keyboard: taking out the USB keyboard for the save");
                        let _ = runtime.keyboard(false);
                    }
                    save_state(&runtime, name, events);
                    Ok(())
                }
                Command::CheckState { id } => {
                    let problem = runtime.check_state(&id).err().map(|e| e.to_string());
                    let _ = events.send(Event::StateChecked { id, problem });
                    Ok(())
                }
                Command::Discard => {
                    discarded = true;
                    runtime.discard()
                }
                Command::ImportMedia { kind, id, helpers } => {
                    media.queue(&runtime, events, kind == "photo", id, helpers);
                    Ok(())
                }
                Command::OpenApp { bundle_id } => {
                    opens.queue(&runtime, events, bundle_id);
                    Ok(())
                }
            };
            if let Err(e) = result {
                let _ = events.send(Event::Error { command: name.into(), message: e.to_string() });
            }
        }

        flush_motion(&runtime, &mut pending_motion, &mut motion);
        motion.note();

        // Touch admission results: a rejected batch releases everything.
        if let Ok((id, state, result)) = runtime.input_status() {
            if id != 0 && state != 1 && id != reported_input {
                reported_input = id;
                if state == 3 {
                    let _ = runtime.cancel_input();
                    let _ = events.send(Event::InputRejected {
                        message: format!("touch rejected by the engine ({result}); all contacts released"),
                    });
                }
            }
        }

        if let Some(id) = pending_guest {
            match runtime.guest_poll(id) {
                Ok(result) if result.state == 1 => {}
                Ok(result) => {
                    pending_guest = None;
                    let _ = events.send(Event::GuestResult {
                        request_id: id,
                        state: result.state,
                        status: result.guest_status,
                        output: result.output,
                    });
                }
                Err(e) => {
                    pending_guest = None;
                    guest_rejected(events, id, &e.to_string());
                }
            }
        }

        pump_typing(&runtime, events, &mut typing, &mut typing_held, &mut pending_typing, pending_guest.is_none());
        usb_keys.pump(&runtime, events);

        if let Some(network) = &mut network {
            network.tick(&runtime, events);
        }
        microphone.tick(&runtime);
        gps.tick(&runtime);
        modem.tick(&runtime, events);

        // A state loading at start: its progress, ten times a second, and once more when it ends.
        if args.load_state.is_some() {
            if let Ok(progress) = runtime.state_progress() {
                if progress.active && load_reported.0.elapsed() >= Duration::from_millis(100) {
                    load_reported = (Instant::now(), true);
                    let _ = events.send(Event::StateProgress {
                        phase: progress.phase,
                        done: progress.done,
                        total: progress.total,
                    });
                }
            }
        }

        let status = match runtime.poll() {
            Ok(status) => status,
            Err(_) if discarded => {
                break Outcome { clean: false, dirty: true, message: "ended to load a save state".into() };
            }
            Err(e) if args.load_state.is_some() && e.to_string().contains("save state") => return Err(e.to_string()),
            Err(e) => return Err(format!("engine status: {e}")),
        };
        let diagnostics = runtime.diagnose().unwrap_or_default();
        let event = StatusEvent {
            state: status.state,
            dirty: status.dirty,
            frames: status.frames,
            engine_ready: diagnostics.engine_ready,
            display_sleeping: diagnostics.display_sleeping,
            shutdown_phase: diagnostics.shutdown_phase,
            guest_shutdown_confirmed: status.guest_shutdown_confirmed,
            storage_failed: status.storage_failed,
            cpu_ns: process_cpu_ns(),
            resident_bytes: lighttouch_core::process_resident_bytes(),
            storage: runtime.storage().ok(),
        };
        let changed = last_status.as_ref().is_none_or(|(previous, at)| {
            previous.state != event.state
                || previous.display_sleeping != event.display_sleeping
                || previous.engine_ready != event.engine_ready
                || previous.shutdown_phase != event.shutdown_phase
                || at.elapsed() >= Duration::from_millis(250)
        });
        if changed {
            let _ = events.send(Event::Status(event));
            last_status = Some((event, Instant::now()));
        }

        if stopping_since.is_some() && shutdown_asked.is_none() && diagnostics.shutdown_route != 0 {
            // Which way iOS was asked to shut down: the agent's halt, or Power held (slide to power off).
            shutdown_asked = Some(Instant::now());
            eprintln!(
                "shutdown: {} after {:.1} s (agent {})",
                if diagnostics.shutdown_route == 1 { "guest agent halt" } else { "power button" },
                stopping_since.unwrap().elapsed().as_secs_f64(),
                diagnostics.agent_status
            );
        }
        match status.state {
            State::Stopped => {
                break Outcome {
                    clean: status.guest_shutdown_confirmed && !status.storage_failed,
                    dirty: status.dirty,
                    message: if status.guest_shutdown_confirmed {
                        String::new()
                    } else {
                        "iOS stopped without confirming shutdown".into()
                    },
                };
            }
            State::Failed => {
                break Outcome {
                    clean: false,
                    dirty: true,
                    message: if discarded {
                        "ended to load a save state".into()
                    } else if status.storage_failed {
                        "iOS stopped unexpectedly: a storage write failed".into()
                    } else {
                        format!("iOS stopped unexpectedly (engine exit {})", status.engine_exit)
                    },
                };
            }
            _ => {}
        }

        // Audio.
        while pcm_live {
            match runtime.pcm(&mut pcm) {
                Err(e) if e.is(lighttouch_core::sys::LT_UNSUPPORTED) => pcm_live = false,
                Ok(0) | Err(_) => break,
                Ok(frames) => {
                    if let Some((dump, times, total)) = &mut pcm_dump {
                        use std::io::Write;
                        let bytes: Vec<u8> = pcm[..frames as usize * 2].iter().flat_map(|v| v.to_le_bytes()).collect();
                        let _ = dump.write_all(&bytes);
                        *total += frames as u64;
                        let _ = writeln!(times, "{} {total}", lighttouch_core::monotonic_ns());
                    }
                    if let Some(a) = &audio {
                        if status.state == State::Running {
                            a.push(&pcm[..frames as usize * 2]);
                        }
                    }
                }
            }
        }

        if let Some(since) = stopping_since {
            let overdue = match shutdown_asked {
                Some(asked) => asked.elapsed() > grace,
                None => since.elapsed() > grace + Duration::from_millis(sys::LT_SHUTDOWN_AGENT_WAIT_MS as u64),
            };
            if overdue {
                break Outcome {
                    clean: false,
                    dirty: true,
                    message: "iOS didn't finish shutting down in time; its data is kept, recover it to start again"
                        .into(),
                };
            }
        }
        thread::sleep(Duration::from_millis(4));
    };

    frames_done.store(true, Ordering::Relaxed);
    signal.ready.notify_one();
    let _ = frame_thread.join();
    let _ = unsafe { runtime.set_frame_listener(None, std::ptr::null_mut()) };
    if let Some(a) = &audio {
        a.clear();
    }
    drop(audio);
    if let Some(network) = &mut network {
        network.join_setup();
    }
    media.join();
    opens.join();
    match Arc::try_unwrap(runtime) {
        // A failed or timed-out engine may refuse; the process exits either way and the state stays dirty.
        Ok(runtime) => {
            if let Err((_, e)) = runtime.destroy() {
                eprintln!("runtime destroy: {e}");
            }
        }
        Err(_) => eprintln!("runtime still referenced at exit"),
    }
    // The proxy goes after the engine, which forwarded to it.
    drop(network);
    eprintln!("session ended: clean={} dirty={} {}", outcome.clean, outcome.dirty, outcome.message);
    Ok(outcome)
}

/// The session's guest networking: the socket the engine forwards to, the proxy listening there (made the first time
/// networking is on, at boot or live), what it applied, and the guest setup, which runs on its own thread once iOS
/// starts with networking on.
struct Networking {
    proxy: Option<Arc<Proxy>>,
    socket: Option<SocketDir>,
    /// The device's proxy identity folder.
    directory: PathBuf,
    session: NetworkSession,
    guest_tools: PathBuf,
    /// The device runs the network helpers on its system volume (NetworkArgs::helpers_on_system).
    helpers_on_system: bool,
    /// The guest setup's step, and whether it failed.
    setup: Arc<Mutex<(String, bool)>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
    last_try: Option<Instant>,
    sent: Option<(NetworkStatus, Instant)>,
}

impl Networking {
    /// Make the socket folder before boot (the engine forwards to it whatever the mode), and the proxy: with networking
    /// off one that answers only iOS's Wi-Fi location requests (Settings → Location for the iPhone 4, iPods and iPad).
    /// If the folder fails the session can't go online until a restart; if the proxy fails it starts offline and the
    /// status says why.
    fn prepare(args: &NetworkArgs) -> Self {
        let mut this = Self {
            proxy: None,
            socket: None,
            directory: args.directory.clone(),
            session: NetworkSession::begin(args.config.clone(), false),
            guest_tools: args.guest_tools.clone(),
            helpers_on_system: args.helpers_on_system,
            setup: Arc::new(Mutex::new(("Off".into(), false))),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            last_try: None,
            sent: None,
        };
        let off = NetworkConfig { mode: NetworkMode::Off, ..args.config.clone() };
        match SocketDir::create() {
            Ok(socket) => this.socket = Some(socket),
            Err(e) => {
                eprintln!("network: {e}");
                this.session = NetworkSession::begin(off, false);
                if args.config.mode != NetworkMode::Off {
                    *this.setup.lock().unwrap() = (format!("Couldn't start networking: {e}"), true);
                }
                return this;
            }
        }
        this.session = NetworkSession::begin(args.config.clone(), true);
        if let Err(e) = Self::listen(&mut this.proxy, this.socket.as_ref(), &this.directory, &args.config) {
            eprintln!("network: {e}");
            if args.config.mode != NetworkMode::Off {
                this.session = NetworkSession::begin(off, true);
                *this.setup.lock().unwrap() = (format!("Couldn't start networking: {e}"), true);
            }
        }
        this
    }

    /// Make the proxy (its identity is kept per device) and listen on the socket the engine forwards to.
    fn listen(
        proxy: &mut Option<Arc<Proxy>>,
        socket: Option<&SocketDir>,
        directory: &Path,
        config: &NetworkConfig,
    ) -> lighttouch_core::Result<()> {
        let Some(socket) = socket else { return Ok(()) };
        // An off proxy listening there goes first: it frees the socket.
        *proxy = None;
        let made = Proxy::create(directory, config)?;
        made.listen(&socket.socket)?;
        eprintln!("network: {:?} proxy at {} (CA {})", config.mode, socket.socket.display(), made.fingerprint());
        *proxy = Some(Arc::new(made));
        Ok(())
    }

    fn boot(&self) -> Option<NetworkBoot> {
        let socket = self.socket.as_ref()?;
        let config = self.session.active();
        Some(NetworkBoot {
            mode: config.mode,
            local_network: config.local_network,
            proxy_socket: socket.socket.clone(),
        })
    }

    /// Install the CA and Wi-Fi proxy in the guest when its tools answer (fixed typed operations only).
    fn start_guest_setup(&mut self, runtime: &Arc<Runtime>) {
        let Some(proxy) = &self.proxy else { return };
        let certificate = proxy.certificate();
        *self.setup.lock().unwrap() = ("Waiting for guest tools…".into(), false);
        let agent = RuntimeAgent { runtime: runtime.clone(), stop: self.stop.clone(), epoch: Instant::now() };
        let (setup, tools) = (self.setup.clone(), self.guest_tools.clone());
        let uploads = (!self.helpers_on_system).then_some(tools);
        self.thread = thread::Builder::new()
            .name("network-setup".into())
            .spawn(move || {
                let report = |step: &str| *setup.lock().unwrap() = (step.to_string(), false);
                match guest_network::configure_guest(&agent, uploads.as_deref(), &certificate, &report) {
                    Ok(outcome) => eprintln!("network setup: ready: {outcome}"),
                    Err(e) => {
                        eprintln!("network setup: {e}");
                        *setup.lock().unwrap() = (e, true);
                    }
                }
            })
            .ok();
    }

    /// Apply a pending live change (retried while the engine starts), set the guest up the first time networking is
    /// on, and report the status when it changes.
    fn tick(&mut self, runtime: &Arc<Runtime>, events: &Sender<Event>) {
        if self.session.pending() && self.last_try.is_none_or(|t| t.elapsed() >= Duration::from_millis(100)) {
            self.last_try = Some(Instant::now());
            let Self { proxy, socket, directory, session, .. } = self;
            session.refresh(|config| {
                // Turning networking on for the first time this session makes the proxy (replacing the off one).
                if config.mode != NetworkMode::Off && proxy.as_ref().is_none_or(|p| !p.secure()) {
                    Self::listen(proxy, socket.as_ref(), directory, config)?;
                }
                // NAT next, then the proxy: a refused policy leaves both as they were.
                runtime.network_policy(config.mode, config.local_network)?;
                match proxy {
                    Some(proxy) => proxy.configure(config),
                    None => Ok(()),
                }
            });
        }
        // Once per session: the guest keeps its certificate and proxy when networking is turned off and on again.
        if self.thread.is_none()
            && self.proxy.as_ref().is_some_and(|p| p.secure())
            && self.session.active().mode != NetworkMode::Off
        {
            self.start_guest_setup(runtime);
        }
        let setup = self.setup.lock().unwrap().clone();
        let status = guest_network::status(
            &self.session,
            (&setup.0, setup.1),
            // An off proxy only answers Wi-Fi location: no web activity to report.
            self.proxy.as_ref().filter(|p| p.secure()).map(|p| p.activity()),
        );
        let due = match &self.sent {
            None => true,
            Some((last, at)) => {
                *last != status
                    && (at.elapsed() >= Duration::from_millis(250)
                        || last.setup != status.setup
                        || last.notice != status.notice)
            }
        };
        if due {
            let _ = events.send(Event::Network(status.clone()));
            self.sent = Some((status, Instant::now()));
        }
    }

    fn join_setup(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Media imports (`Command::ImportMedia`), committed one at a time on a thread of their own: a helper's run can take
/// a minute, which the session's loop can't wait for.
#[derive(Default)]
struct MediaCommits {
    jobs: Option<Sender<(bool, String, PathBuf)>>,
    thread: Option<thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl MediaCommits {
    fn queue(&mut self, runtime: &Arc<Runtime>, events: &Sender<Event>, photo: bool, id: String, helpers: PathBuf) {
        if self.jobs.is_none() {
            let (tx, rx) = mpsc::channel::<(bool, String, PathBuf)>();
            let agent = RuntimeAgent { runtime: runtime.clone(), stop: self.stop.clone(), epoch: Instant::now() };
            let events = events.clone();
            self.thread = thread::Builder::new()
                .name("media-import".into())
                .spawn(move || {
                    let mut pushed = lighttouch_model::media_commit::Helpers::default();
                    for (photo, id, helpers) in rx {
                        let result = lighttouch_model::media_commit::commit(&agent, &helpers, photo, &id, &mut pushed);
                        eprintln!("media import {id}: {result:?}");
                        let (already, error) = match result {
                            Ok(c) => (c == lighttouch_model::media_commit::Committed::Already, None),
                            Err(e) => (false, Some(e)),
                        };
                        let _ = events.send(Event::MediaImported { id, already, error });
                    }
                })
                .ok();
            self.jobs = Some(tx);
        }
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send((photo, id, helpers));
        }
    }

    fn join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The Tools view's Opens (`Command::OpenApp`), on a thread of their own: each waits its turn at the guest agent and
/// for SpringBoard's answer, which the session's loop can't, and a media import's long run doesn't hold them up.
#[derive(Default)]
struct AppOpens {
    jobs: Option<Sender<String>>,
    thread: Option<thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl AppOpens {
    fn queue(&mut self, runtime: &Arc<Runtime>, events: &Sender<Event>, bundle_id: String) {
        if self.jobs.is_none() {
            let (tx, rx) = mpsc::channel::<String>();
            let agent = RuntimeAgent { runtime: runtime.clone(), stop: self.stop.clone(), epoch: Instant::now() };
            let events = events.clone();
            self.thread = thread::Builder::new()
                .name("open-app".into())
                .spawn(move || {
                    for bundle_id in rx {
                        let error = lighttouch_model::open_app::open(&agent, &bundle_id).err();
                        eprintln!("open {bundle_id}: {}", error.as_deref().unwrap_or("opened"));
                        let _ = events.send(Event::AppOpened { bundle_id, error });
                    }
                })
                .ok();
            self.jobs = Some(tx);
        }
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(bundle_id);
        }
    }

    fn join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The guest agent through the runtime, for the setup thread. The core serializes it with the session's own guest
/// requests: one is pending at a time, and a busy agent refuses before admission.
struct RuntimeAgent {
    runtime: Arc<Runtime>,
    stop: Arc<AtomicBool>,
    epoch: Instant,
}

impl GuestAgent for RuntimeAgent {
    fn request(&self, operation: u32, argument: &str, timeout_ms: u32) -> lighttouch_core::Result<u64> {
        self.runtime.guest_request(operation, argument, timeout_ms)
    }
    fn poll(&self, id: u64) -> lighttouch_core::Result<(u32, i32, String)> {
        self.runtime.guest_poll(id).map(|r| (r.state, r.guest_status, r.output))
    }
    fn cancel(&self, id: u64) {
        let _ = self.runtime.guest_cancel(id);
    }
    fn active(&self) -> bool {
        !self.stop.load(Ordering::Relaxed)
    }
    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }
    fn sleep_ms(&self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }
}

fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Touch { .. } => "touch",
        Command::Button { .. } => "button",
        Command::Pause { .. } => "pause",
        Command::Stop => "stop",
        Command::CancelInput => "cancel_input",
        Command::Motion { .. } => "motion",
        Command::Screenshot { .. } => "screenshot",
        Command::Guest { .. } => "guest",
        Command::Type { .. } => "type",
        Command::Keyboard { .. } => "keyboard",
        Command::Keys { .. } => "keys",
        Command::Profile { .. } => "profile",
        Command::Mute { .. } => "mute",
        Command::Microphone { .. } => "microphone",
        Command::Location { .. } => "location",
        Command::Network { .. } => "network",
        Command::ReloadCarrier => "reload_carrier",
        Command::HoldStorageSync { .. } => "hold_storage_sync",
        Command::Modem { .. } => "modem",
        Command::SaveState { .. } => "save_state",
        Command::CheckState { .. } => "check_state",
        Command::Discard => "discard",
        Command::ImportMedia { .. } => "import_media",
        Command::OpenApp { .. } => "open_app",
    }
}

/// Keys waiting for the engine's USB keyboard, in order. The engine paces them for the guest (one every 12 ms of
/// guest time) from a ring of 1024; what doesn't fit waits here and goes in as the ring drains.
#[derive(Default)]
struct UsbKeys {
    waiting: std::collections::VecDeque<(u32, bool)>,
    /// Since when the front key hasn't been taken: it is dropped, with a note, after a while.
    stuck_since: Option<Instant>,
}

impl UsbKeys {
    fn extend(&mut self, keys: Vec<(u32, bool)>) {
        self.waiting.extend(keys);
    }

    fn clear(&mut self) {
        self.waiting.clear();
        self.stuck_since = None;
    }

    fn pump(&mut self, runtime: &Runtime, events: &Sender<Event>) {
        while let Some(&(usage, down)) = self.waiting.front() {
            match runtime.key(usage, down) {
                Ok(()) => {
                    self.waiting.pop_front();
                    self.stuck_since = None;
                }
                // The ring is full, or no keyboard is plugged in (yet).
                Err(e) if e.is(sys::LT_AGAIN) => {
                    let since = *self.stuck_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_secs(8) {
                        eprintln!("typing: the USB keyboard took no key for 8 s; dropping {}", self.waiting.len());
                        let message = "iOS isn't taking keys from the keyboard.".to_string();
                        let _ = events.send(Event::Typing { message });
                        self.clear();
                    }
                    return;
                }
                Err(e) => {
                    eprintln!("typing: {e}");
                    let _ = events.send(Event::Typing { message: e.to_string() });
                    self.clear();
                    return;
                }
            }
        }
    }
}

/// Typing: the result of the request under way, then the next one when the guest agent is free. A refusal drops what
/// was queued (it was typed for a field that isn't there) and tells the player why. Nothing here waits, so frames,
/// touches and audio go on while the guest types.
fn pump_typing(
    runtime: &Runtime,
    events: &Sender<Event>,
    queue: &mut lighttouch_model::typing::TypingQueue,
    held: &mut Option<lighttouch_model::typing::Request>,
    pending: &mut Option<u64>,
    guest_free: bool,
) {
    use lighttouch_model::typing;
    let refuse = |message: String, queue: &mut typing::TypingQueue, held: &mut Option<typing::Request>| {
        eprintln!("typing: {message}");
        let _ = events.send(Event::Typing { message });
        queue.clear();
        *held = None;
    };
    if let Some(id) = *pending {
        match runtime.guest_poll(id) {
            Ok(result) if result.state == 1 => return,
            Ok(result) => {
                *pending = None;
                if result.state != 2 {
                    refuse(typing::problem(result.state, result.guest_status), queue, held);
                }
            }
            Err(e) => {
                *pending = None;
                refuse(e.to_string(), queue, held);
            }
        }
    }
    if pending.is_some() || !guest_free {
        return;
    }
    let Some(request) = held.take().or_else(|| queue.next()) else { return };
    match runtime.guest_request(request.operation(), &request.argument(), 10_000) {
        Ok(id) => *pending = Some(id),
        // Another request (the network setup, a question about the app in front) has the channel: next time.
        Err(e) if e.is(sys::LT_BUSY) => *held = Some(request),
        // iOS is starting, or the guest tools aren't there.
        Err(e) if e.is(sys::LT_AGAIN) => refuse(typing::NOT_RUNNING.into(), queue, held),
        Err(e) => refuse(e.to_string(), queue, held),
    }
}

/// Save a state on its own thread, so frames, audio and the session's status go on meanwhile (the guest is stopped for
/// the save itself). Progress, then the result, go out as events.
fn save_state(runtime: &Arc<Runtime>, name: Option<String>, events: &Sender<Event>) {
    let (runtime, sender) = (runtime.clone(), events.clone());
    let spawned = thread::Builder::new().name("save-state".into()).spawn(move || {
        let events = sender;
        let started = Instant::now();
        let app = lighttouch_model::transfer::app_name();
        let mut progress = |phase: &str, done: u64, total: u64| {
            let _ = events.send(Event::StateProgress { phase: phase.into(), done, total });
            true
        };
        match runtime.save_state(name.as_deref(), &app, &mut progress) {
            Ok(state) => {
                eprintln!(
                    "save state: {} ({} bytes) in {:.2} s",
                    state.id,
                    state.bytes,
                    started.elapsed().as_secs_f64()
                );
                let _ = events.send(Event::StateSaved { state });
            }
            Err(e) => {
                eprintln!("save state failed: {e}");
                let _ = events.send(Event::StateFailed { message: e.to_string() });
            }
        }
    });
    if let Err(e) = spawned {
        let _ = events.send(Event::StateFailed { message: format!("Couldn't save: {e}") });
    }
}

/// Whether iOS is asking the GPS receiver for fixes, noted in the session log when it changes. The desktop has no
/// position source of its own (the set one is always there), so nothing else follows it.
#[derive(Default)]
struct GpsSession {
    checked: Option<Instant>,
    /// None until the engine reports; Some(None) for a device without a receiver.
    active: Option<Option<bool>>,
}

impl GpsSession {
    fn tick(&mut self, runtime: &Runtime) {
        if self.active == Some(None) || self.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.checked = Some(Instant::now());
        let now = match runtime.location_session() {
            Ok(active) => Some(active),
            Err(e) if e.is(sys::LT_UNSUPPORTED) => None,
            Err(_) => return,
        };
        if self.active != Some(now) {
            if let Some(active) = now {
                eprintln!("location: iOS {} the GPS for fixes", if active { "is asking" } else { "is not asking" });
            }
            self.active = Some(now);
        }
    }
}

/// Settings → Microphone in the worker: the host microphone is open only while the setting is on and the guest's
/// capture port runs (an iOS app is recording), and what it records goes to the engine.
#[derive(Default)]
struct Microphone {
    enabled: bool,
    input: Option<audio::Input>,
    checked: Option<Instant>,
    wanted: bool,
    failed: bool,
    block: Vec<i16>,
}

impl Microphone {
    fn tick(&mut self, runtime: &Runtime) {
        if self.checked.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
            self.checked = Some(Instant::now());
            self.wanted = self.enabled && runtime.mic_capturing().unwrap_or(false);
            if !self.enabled {
                self.failed = false; // turned off and on again: try the device again
            }
        }
        if !self.wanted {
            if self.input.take().is_some() {
                let _ = runtime.mic_flush();
            }
            return;
        }
        if self.input.is_none() && !self.failed {
            match audio::Input::open() {
                Ok(input) => self.input = Some(input),
                Err(e) => {
                    eprintln!("microphone unavailable: {e}");
                    self.failed = true;
                }
            }
        }
        if let Some(input) = &self.input {
            input.drain(&mut self.block);
            for chunk in self.block.chunks(4410 * 2) {
                if runtime.mic_write(chunk).is_err() {
                    break;
                }
            }
        }
    }
}

/// A guest request the engine turned away or lost: answered as rejected, and noted in the session log.
fn guest_rejected(events: &Sender<Event>, request_id: u64, message: &str) {
    eprintln!("guest request {request_id} not answered: {message}");
    let _ = events.send(Event::GuestResult { request_id, state: 3, status: -1, output: String::new() });
}

/// A motion sample on its way to the engine. Samples are a stream, as on Android, and the engine holds the newest
/// one it took until the next arrives, so the one that matters is the newest: of the samples queued while the
/// worker was busy only that one goes, and when the engine turns it away for coming too soon after the last (its
/// limit is 200 a second, and two queued samples reach it microseconds apart) it goes again on the next pass, for a
/// little while. Dropped, the engine would keep reading the sample before it until the player moved again.
struct PendingMotion {
    acceleration: Option<[f64; 3]>,
    gyro: Option<[f64; 3]>,
    since: Instant,
}

/// How long a sample the engine turned away (too soon, paused, not started) is offered again before it's dropped.
const MOTION_RETRY: Duration = Duration::from_millis(100);

/// Send the pending motion sample, keeping it to offer again when the engine turns it away for now.
fn flush_motion(runtime: &Runtime, pending: &mut Option<PendingMotion>, stats: &mut MotionStats) {
    let Some(m) = pending.take() else { return };
    stats.last = m.acceleration;
    match runtime.motion(monotonic_ns(), m.acceleration, m.gyro) {
        Err(e) if e.is(sys::LT_AGAIN) && m.since.elapsed() < MOTION_RETRY => *pending = Some(m),
        result => stats.count(result.err().map(|e| e.to_string())),
    }
}

/// Motion samples over the last few seconds, for the session log.
#[derive(Default)]
struct MotionStats {
    sent: u32,
    rejected: u32,
    first_error: Option<String>,
    last: Option<[f64; 3]>,
    since: Option<Instant>,
}

impl MotionStats {
    fn count(&mut self, error: Option<String>) {
        self.since.get_or_insert_with(Instant::now);
        self.sent += 1;
        if let Some(e) = error {
            self.rejected += 1;
            self.first_error.get_or_insert(e);
        }
    }

    /// While samples flow: how many went, how many the engine turned away (and why), and the latest. Every 10 s
    /// when some were turned away, else every 5 minutes: the desktop sends the resting pose all the time, and a line
    /// every 10 s of that filled the engine log (docs/LOGS.md) with nothing.
    fn note(&mut self) {
        let Some(since) = self.since else { return };
        let every = if self.rejected > 0 { Duration::from_secs(10) } else { Duration::from_secs(300) };
        if since.elapsed() < every {
            return;
        }
        let last = self.last.map(|a| a.map(|x| (x * 100.0).round() / 100.0));
        eprintln!(
            "motion: {} samples in {:.0} s, {} turned away{}; latest acceleration {:?}",
            self.sent,
            since.elapsed().as_secs_f32(),
            self.rejected,
            self.first_error.as_ref().map(|e| format!(" ({e})")).unwrap_or_default(),
            last,
        );
        *self = MotionStats { last: self.last, ..Default::default() };
    }
}

/// The modem's state, polled twice a second on a device with one and sent when it changes; faster for a few seconds
/// after a call or text, so the UI follows the call it started.
#[derive(Default)]
struct Modem {
    present: bool,
    checked: Option<Instant>,
    busy_until: Option<Instant>,
    sent: Option<lighttouch_core::carrier::ModemStatus>,
}

impl Modem {
    fn wrote(&mut self) {
        self.busy_until = Some(Instant::now() + Duration::from_secs(3));
    }

    fn tick(&mut self, runtime: &Runtime, events: &Sender<Event>) {
        if !self.present {
            return;
        }
        let busy = self.busy_until.is_some_and(|until| Instant::now() < until);
        let every = Duration::from_millis(if busy { 150 } else { 500 });
        if self.checked.is_some_and(|at| at.elapsed() < every) {
            return;
        }
        self.checked = Some(Instant::now());
        let Some(status) =
            runtime.modem_status().ok().and_then(|json| lighttouch_core::carrier::ModemStatus::parse(&json))
        else {
            return;
        };
        if self.sent.as_ref() != Some(&status) {
            let _ = events.send(Event::Modem { status: status.clone() });
            self.sent = Some(status);
        }
    }
}
