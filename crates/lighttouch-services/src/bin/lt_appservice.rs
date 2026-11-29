//! Android's guest app-services helper (liblt_appservice.so in the APK): a short-lived, private child of the app
//! that talks only to the app's own usbmuxd-qemu (`--socket`, an owner-only Unix socket), never to a system usbmuxd
//! or a real device. The same services as the desktop app, from this crate.
//!
//! ```text
//! lt_appservice info|list|crashlog --socket MUX.sock
//! lt_appservice install --socket MUX.sock --ipa PATH --bundle-id ID
//! lt_appservice uninstall --socket MUX.sock --bundle-id ID
//! lt_appservice syslog --socket MUX.sock --seconds 1..600
//! lt_appservice media-prepare --engine LIB --in FILE --out DIR --profile sd|hd
//! lt_appservice media-staged --socket MUX.sock --id ID [--photo 1]
//! lt_appservice media-stage --socket MUX.sock --id ID (--file PATH --name NAME)…
//! lt_appservice facts --socket MUX.sock [--board BOARD]
//! lt_appservice apps|jailbroken --socket MUX.sock
//! lt_appservice icon --socket MUX.sock --bundle-id ID
//! lt_appservice serve|syslog-follow --socket MUX.sock
//! lt_appservice forward --socket MUX.sock --port N --key HOSTKEY
//! ```
//!
//! The Tools view's commands (lighttouch_services' media, files, facts and forward, shared with the desktop):
//! `media-prepare` converts one import item (`{"progress":F}`, then its result); `media-stage` copies it onto the
//! device (`{"phase":"upload","sent","total"}`); `serve` is the Files tab's session, a JSON request per stdin line
//! (`{"id","op":"list|mkdir|rename|delete|upload|download|cancel",…}`, answered by `{"id","result"|"error"}` and
//! `{"id","progress":[done,total]}`); `syslog-follow` streams `{"line":…}`; `forward` is an SSH server on 127.0.0.1:N that logs in to the
//! guest's port 22 (`{"listening":N}`, `{"connections":K}`). The long-running ones end when stdin closes.
//!
//! Output is JSON lines on stdout (`GuestApps.kt` reads them):
//! - `{"target":{"product_type":"iPod2,1","ios":"3.1.3"}}`, always first;
//! - install: `{"phase":"upload","percent":N}`, `{"phase":"mutation","status":…}` just before the guest's
//!   installer starts, `{"phase":"install","status":…,"percent":N|null}` (plus `unpacked`/`unpacked_total` while
//!   it unpacks);
//! - syslog: `{"syslog_start":{…}}`, then `{"syslog_chunk":{"begin_ns","end_ns","bytes","hex"}}` per read;
//! - `{"result":{…}}` and exit 0, or `{"error":"…"}` and exit 1.
//!
//! The IPA is already checked by the app (architecture, permissions), as the desktop's `ipa::prepare` does.
//! `LT_PARENT_DEATH_SIGNAL=1` (with `LT_PARENT_PID`) ends the helper when the app process dies.
#[cfg(unix)]
fn main() -> std::process::ExitCode {
    helper::main()
}

/// Only Android runs the helper; elsewhere the app calls the crate directly.
#[cfg(not(unix))]
fn main() {
    eprintln!("lt_appservice runs on Android and other Unix systems only");
    std::process::exit(1);
}

#[cfg(unix)]
mod helper {
    use lighttouch_services::apps::{Guest, InstallProgress};
    use serde_json::{Value, json};
    use std::io::{Read, Write};
    use std::path::Path;
    use std::process::ExitCode;
    use std::time::{Duration, Instant};

    /// How long the guest may take to come up (attach, pair, answer lockdown) before the request fails.
    const CONNECT_WINDOW: Duration = Duration::from_secs(20);

    fn emit(value: Value) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{value}");
        let _ = out.flush();
    }

    fn fail(message: impl Into<String>) -> ExitCode {
        emit(json!({ "error": message.into() }));
        ExitCode::from(1)
    }

    fn usage(detail: &str) -> ExitCode {
        fail(format!(
            "{detail} Usage: info|list|crashlog --socket PATH, install --socket PATH --ipa PATH --bundle-id ID, uninstall \
             --socket PATH --bundle-id ID, or syslog --socket PATH --seconds 1..600"
        ))
    }

    /// CLOCK_MONOTONIC in ns: the clock the app's frame logs use, so syslog chunks line up with them.
    #[allow(clippy::useless_conversion)] // time_t and long are 32-bit on 32-bit targets
    fn monotonic_ns() -> i64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime writes the timespec it is given.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        i64::from(ts.tv_sec) * 1_000_000_000 + i64::from(ts.tv_nsec)
    }

    /// What iOS accepts as a bundle identifier and a command line carries without quoting.
    fn bundle_id_valid(id: &str) -> bool {
        !id.is_empty() && id.len() < 256 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }

    /// The socket must be ours alone: absolute, a socket owned by us with no group or other bits, in a folder that is
    /// ours alone too.
    fn socket_private(path: &str) -> bool {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let path = Path::new(path);
        let uid = unsafe { libc::geteuid() };
        let mine = |m: &std::fs::Metadata| m.uid() == uid && m.mode() & 0o077 == 0;
        path.is_absolute()
            && path.as_os_str().len() < 108
            && std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket() && mine(&m))
            && path.parent().and_then(|p| std::fs::metadata(p).ok()).is_some_and(|m| m.is_dir() && mine(&m))
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn parent_death_guard() {
        if std::env::var("LT_PARENT_DEATH_SIGNAL").as_deref() != Ok("1") {
            return;
        }
        // SAFETY: prctl and getppid have no memory effects here.
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                std::process::exit(1);
            }
            let parent = libc::getppid();
            let expected = std::env::var("LT_PARENT_PID").ok().and_then(|p| p.parse::<i32>().ok());
            if parent == 1 || expected.is_some_and(|p| p != parent) {
                std::process::exit(1);
            }
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn parent_death_guard() {}

    struct Args {
        action: String,
        socket: Option<String>,
        ipa: Option<String>,
        bundle_id: Option<String>,
        seconds: Option<String>,
    }

    fn parse(argv: &[String]) -> Result<Args, ExitCode> {
        let Some(action) = argv.first() else { return Err(usage("Missing action.")) };
        let mut a = Args { action: action.clone(), socket: None, ipa: None, bundle_id: None, seconds: None };
        let mut i = 1;
        while i < argv.len() {
            let slot = match argv[i].as_str() {
                "--socket" => &mut a.socket,
                "--ipa" => &mut a.ipa,
                "--bundle-id" => &mut a.bundle_id,
                "--seconds" => &mut a.seconds,
                "--verbose" => {
                    i += 1;
                    continue;
                }
                _ => return Err(usage("Unknown argument.")),
            };
            if i + 1 >= argv.len() || slot.is_some() {
                return Err(usage("Missing or repeated option value."));
            }
            *slot = Some(argv[i + 1].clone());
            i += 2;
        }
        Ok(a)
    }

    pub fn main() -> ExitCode {
        parent_death_guard();
        let argv: Vec<String> = std::env::args().skip(1).collect();
        if let Some(code) = tools::run(&argv) {
            return code;
        }
        let a = match parse(&argv) {
            Ok(a) => a,
            Err(code) => return code,
        };
        let action = a.action.as_str();
        if !["info", "list", "crashlog", "install", "uninstall", "syslog"].contains(&action) {
            return usage("Unknown action.");
        }
        let Some(socket) = a.socket.as_deref() else { return usage("--socket is required.") };
        match action {
            "install" if a.ipa.as_deref().is_none_or(str::is_empty) => return fail("Choose an IPA."),
            "install" if a.bundle_id.as_deref().is_none_or(str::is_empty) => {
                return fail("The app's bundle identifier is required.");
            }
            "uninstall" if a.ipa.is_some() || a.bundle_id.is_none() => {
                return usage("uninstall requires --bundle-id and takes no --ipa.");
            }
            "uninstall" if !bundle_id_valid(a.bundle_id.as_deref().unwrap_or("")) => {
                return usage("Invalid bundle identifier.");
            }
            "install" | "uninstall" => {}
            _ if a.ipa.is_some() || a.bundle_id.is_some() => {
                return usage("--ipa/--bundle-id apply to install and uninstall only.");
            }
            _ => {}
        }
        let seconds = match (action, a.seconds.as_deref()) {
            ("syslog", Some(text)) => match text.parse::<u64>() {
                Ok(s @ 1..=600) if text.bytes().all(|b| b.is_ascii_digit()) => s,
                _ => return usage("syslog requires --seconds 1..600."),
            },
            ("syslog", None) => return usage("syslog requires --seconds 1..600."),
            (_, Some(_)) => return usage("--seconds applies to syslog only."),
            _ => 0,
        };
        if !socket_private(socket) {
            return fail("A private owner-only guest usbmux socket is required.");
        }

        let mut guest = match Guest::connect(Path::new(socket), CONNECT_WINDOW) {
            Ok(guest) => guest,
            Err(e) => return fail(e.0),
        };
        match guest.product() {
            Ok((product, ios)) => emit(json!({ "target": { "product_type": product, "ios": ios } })),
            Err(e) => return fail(format!("{} Try again after iOS finishes starting.", e.0)),
        }
        let result = match action {
            "info" => Ok(json!({ "ready": true })),
            "list" => list(&mut guest),
            "crashlog" => crashlog(&mut guest),
            "uninstall" => uninstall(&mut guest, a.bundle_id.as_deref().unwrap_or("")),
            "install" => {
                install(&mut guest, Path::new(a.ipa.as_deref().unwrap_or("")), a.bundle_id.as_deref().unwrap_or(""))
            }
            _ => syslog(&mut guest, seconds),
        };
        match result {
            Ok(result) => {
                emit(json!({ "result": result }));
                ExitCode::SUCCESS
            }
            Err(message) => fail(message),
        }
    }

    fn list(guest: &mut Guest) -> Result<Value, String> {
        let apps = guest.installed().map_err(|e| format!("Listing the installed apps failed: {}", e.0))?;
        let apps: Vec<Value> = apps
            .into_iter()
            .map(|app| {
                let mut entry = json!({ "bundle_id": app.bundle_id, "name": app.name, "version": app.version });
                if let Some(short) = app.short_version {
                    entry["short_version"] = json!(short);
                }
                entry
            })
            .collect();
        Ok(json!({ "apps": apps }))
    }

    fn crashlog(guest: &mut Guest) -> Result<Value, String> {
        match guest.last_crash() {
            Ok(Some((name, text))) => Ok(json!({ "name": name, "text": text })),
            Ok(None) => Ok(json!({ "name": null })),
            Err(e) => Err(format!("Reading the crash reports failed: {}", e.0)),
        }
    }

    /// The guest's installer answers once the app and its data are gone; the app's deadline bounds a guest that never
    /// answers.
    fn uninstall(guest: &mut Guest, bundle_id: &str) -> Result<Value, String> {
        emit(json!({ "phase": "mutation", "status": "uninstalling" }));
        guest.uninstall(bundle_id).map_err(|e| format!("Removing {bundle_id} failed: {}", e.0))?;
        Ok(json!({ "bundle_id": bundle_id, "uninstalled": true }))
    }

    fn install(guest: &mut Guest, ipa: &Path, bundle_id: &str) -> Result<Value, String> {
        match std::fs::metadata(ipa) {
            Ok(m) if m.is_file() && m.len() > 0 => {}
            Ok(_) => return Err("The IPA cannot be read: not a non-empty regular file".into()),
            Err(e) => return Err(format!("The IPA cannot be read: {e}")),
        }
        // Unpacking progress follows the guest's free space against this; without it the bar has no total.
        let unpacked = lighttouch_catalog::ipa::unpacked_size(ipa).ok().filter(|&n| n > 0);
        let mut last_percent = None;
        let app = guest
            .install(ipa, bundle_id, unpacked, &mut |p| {
                match p {
                    InstallProgress::Uploading { sent, total } => {
                        let percent = sent * 100 / total.max(1);
                        if last_percent != Some(percent) {
                            last_percent = Some(percent);
                            emit(json!({ "phase": "upload", "percent": percent }));
                        }
                    }
                    InstallProgress::Submitted => emit(
                        json!({ "phase": "mutation", "status": "Installing; wait for completion before stopping iOS" }),
                    ),
                    InstallProgress::Installing { status, percent } => {
                        emit(json!({ "phase": "install", "status": status, "percent": percent }))
                    }
                    InstallProgress::Unpacking { done, total } => emit(json!({
                        "phase": "install", "status": "ExtractingPackage", "percent": null,
                        "unpacked": done, "unpacked_total": total,
                    })),
                }
                true
            })
            .map_err(|e| e.0)?;
        Ok(json!({ "bundle_id": app.bundle_id, "version": app.version, "installed": true }))
    }

    /// Up to `seconds` of the guest's system log as it comes, hex-encoded (its lines are NUL-separated), each chunk
    /// stamped with the monotonic times around its read.
    fn syslog(guest: &mut Guest, seconds: u64) -> Result<Value, String> {
        let mut conn = guest
            .system_log_conn(Duration::from_secs(1))
            .map_err(|e| format!("Connecting to the system log failed: {}", e.0))?;
        let started = monotonic_ns();
        let deadline = Instant::now() + Duration::from_secs(seconds);
        emit(json!({ "syslog_start": { "monotonic_ns": started, "seconds": seconds } }));
        let (mut chunks, mut bytes) = (0u64, 0u64);
        let mut data = [0u8; 8192];
        while Instant::now() < deadline {
            let before = monotonic_ns();
            match conn.read(&mut data) {
                Ok(0) => return Err("The system log relay closed; the capture is incomplete.".into()),
                Ok(n) => {
                    let hex: String = data[..n].iter().map(|b| format!("{b:02x}")).collect();
                    emit(
                        json!({ "syslog_chunk": { "begin_ns": before, "end_ns": monotonic_ns(), "bytes": n, "hex": hex } }),
                    );
                    chunks += 1;
                    bytes += n as u64;
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => return Err(format!("Reading the system log failed ({e}); the capture is incomplete.")),
            }
        }
        Ok(json!({ "complete": true, "begin_ns": started, "end_ns": monotonic_ns(), "chunks": chunks, "bytes": bytes }))
    }

    /// The Tools view's commands; `None` for the actions above.
    mod tools {
        use super::{CONNECT_WINDOW, emit, fail, socket_private};
        use lighttouch_services::apps::Guest;
        use lighttouch_services::{files, media};
        use serde_json::{Value, json};
        use std::io::BufRead;
        use std::path::{Path, PathBuf};
        use std::process::ExitCode;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        fn values(argv: &[String], name: &str) -> Vec<String> {
            argv.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).collect()
        }

        fn value(argv: &[String], name: &str) -> Option<String> {
            values(argv, name).into_iter().next()
        }

        fn base64(bytes: &[u8]) -> String {
            const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
            for chunk in bytes.chunks(3) {
                let n = (chunk[0] as u32) << 16
                    | (*chunk.get(1).unwrap_or(&0) as u32) << 8
                    | *chunk.get(2).unwrap_or(&0) as u32;
                for i in 0..4 {
                    if i <= chunk.len() {
                        out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                    } else {
                        out.push('=');
                    }
                }
            }
            out
        }

        fn connect(argv: &[String]) -> Result<Guest, ExitCode> {
            let Some(socket) = value(argv, "--socket") else { return Err(fail("--socket is required.")) };
            if !socket_private(&socket) {
                return Err(fail("A private owner-only guest usbmux socket is required."));
            }
            Guest::connect(Path::new(&socket), CONNECT_WINDOW).map_err(|e| fail(e.0))
        }

        fn done(result: Result<Value, String>) -> ExitCode {
            match result {
                Ok(v) => {
                    emit(json!({ "result": v }));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        /// Stdin closing (the app ending the helper) sets the flag.
        fn stdin_closed() -> Arc<AtomicBool> {
            let closed = Arc::new(AtomicBool::new(false));
            let flag = closed.clone();
            std::thread::spawn(move || {
                let mut sink = String::new();
                while std::io::stdin().lock().read_line(&mut sink).is_ok_and(|n| n > 0) {
                    sink.clear();
                }
                flag.store(true, Ordering::Relaxed);
            });
            closed
        }

        pub fn run(argv: &[String]) -> Option<ExitCode> {
            let action = argv.first()?.as_str();
            Some(match action {
                "media-prepare" => ExitCode::from(media::run_prepare(&argv[1..]) as u8),
                "media-staged" => {
                    let mut guest = match connect(argv) {
                        Ok(g) => g,
                        Err(c) => return Some(c),
                    };
                    let id = value(argv, "--id").unwrap_or_default();
                    let photo = value(argv, "--photo").as_deref() == Some("1");
                    let name = if photo { ".photo-receipt" } else { "metadata.plist" };
                    done(
                        guest
                            .media()
                            .and_then(|mut afc| afc.stat(&format!("{}/{id}/{name}", media::ROOT)))
                            .map(|info| json!({ "staged": info.is_some() }))
                            .map_err(|e| e.0),
                    )
                }
                "media-stage" => {
                    let mut guest = match connect(argv) {
                        Ok(g) => g,
                        Err(c) => return Some(c),
                    };
                    let id = value(argv, "--id").unwrap_or_default();
                    let files: Vec<(PathBuf, String)> =
                        values(argv, "--file").into_iter().map(PathBuf::from).zip(values(argv, "--name")).collect();
                    if id.len() != 36 || files.is_empty() {
                        return Some(fail("media-stage needs --id and --file/--name pairs."));
                    }
                    let mut last = Instant::now() - Duration::from_secs(1);
                    done(
                        guest
                            .stage_media(&id, &files, &mut |sent, total| {
                                if last.elapsed() >= Duration::from_millis(200) || sent == total {
                                    last = Instant::now();
                                    emit(json!({ "phase": "upload", "sent": sent, "total": total }));
                                }
                                true
                            })
                            .map(|()| json!({ "staged": true }))
                            .map_err(|e| e.0),
                    )
                }
                "facts" => {
                    let mut guest = match connect(argv) {
                        Ok(g) => g,
                        Err(c) => return Some(c),
                    };
                    let board = value(argv, "--board");
                    done(
                        lighttouch_services::facts::device_facts(&mut guest, board.as_deref())
                            .map(|rows| json!({ "rows": rows }))
                            .map_err(|e| e.0),
                    )
                }
                "apps" => {
                    let mut guest = match connect(argv) {
                        Ok(g) => g,
                        Err(c) => return Some(c),
                    };
                    done(
                        guest
                            .all_apps()
                            .map(|apps| {
                                let apps: Vec<Value> = apps
                                    .into_iter()
                                    .map(|a| {
                                        json!({ "bundle_id": a.bundle_id, "name": a.name, "version": a.version,
                                                "system": a.system })
                                    })
                                    .collect();
                                json!({ "apps": apps })
                            })
                            .map_err(|e| e.0),
                    )
                }
                "jailbroken" => {
                    let mut guest = match connect(argv) {
                        Ok(g) => g,
                        Err(c) => return Some(c),
                    };
                    done(guest.root().map(|r| json!({ "root": r.is_some() })).map_err(|e| e.0))
                }
                "icon" => {
                    let mut guest = match connect(argv) {
                        Ok(g) => g,
                        Err(c) => return Some(c),
                    };
                    let bundle = value(argv, "--bundle-id").unwrap_or_default();
                    done(guest.icon_png(&bundle).map(|png| json!({ "png": png.map(|p| base64(&p)) })).map_err(|e| e.0))
                }
                "syslog-follow" => {
                    use std::io::Read;
                    let mut guest = match connect(argv) {
                        Ok(g) => g,
                        Err(c) => return Some(c),
                    };
                    let closed = stdin_closed();
                    let mut conn = match guest.system_log_conn(Duration::from_millis(500)) {
                        Ok(c) => c,
                        Err(e) => return Some(fail(format!("The device's log isn't available ({}).", e.0))),
                    };
                    let (mut pending, mut chunk) = (Vec::new(), [0u8; 16 << 10]);
                    while !closed.load(Ordering::Relaxed) {
                        match conn.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => {
                                pending.extend_from_slice(&chunk[..n]);
                                while let Some(end) = pending.iter().position(|b| *b == b'\n' || *b == 0) {
                                    let line: Vec<u8> = pending.drain(..=end).collect();
                                    let text = String::from_utf8_lossy(&line[..line.len() - 1]).trim_end().to_string();
                                    if !text.is_empty() {
                                        emit(json!({ "line": text }));
                                    }
                                }
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                                ) => {}
                            Err(e) => return Some(fail(format!("The device's log stopped ({e})."))),
                        }
                    }
                    ExitCode::SUCCESS
                }
                "forward" => {
                    let Some(socket) = value(argv, "--socket").filter(|s| socket_private(s)) else {
                        return Some(fail("A private owner-only guest usbmux socket is required."));
                    };
                    let Some(port) = value(argv, "--port").and_then(|p| p.parse::<u16>().ok()).filter(|p| *p >= 1024)
                    else {
                        return Some(fail("Pick a port from 1024 to 65535."));
                    };
                    let Some(key) = value(argv, "--key") else {
                        return Some(fail("A file for the SSH host key is required."));
                    };
                    let closed = stdin_closed();
                    let report = |n: usize| emit(json!({ "connections": n }));
                    let forwarder = match lighttouch_services::forward::start(
                        PathBuf::from(socket),
                        port,
                        PathBuf::from(key),
                        Arc::new(report),
                    ) {
                        Ok(f) => f,
                        Err(e) => return Some(fail(e)),
                    };
                    emit(json!({ "listening": port }));
                    while !closed.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    drop(forwarder);
                    ExitCode::SUCCESS
                }
                "serve" => serve(argv),
                _ => return None,
            })
        }

        /// The Files tab's session: requests on stdin, one at a time; `cancel` stops a running copy.
        fn serve(argv: &[String]) -> ExitCode {
            let mut guest = match connect(argv) {
                Ok(g) => g,
                Err(c) => return c,
            };
            emit(json!({ "ready": true }));
            let cancel = Arc::new(AtomicBool::new(false));
            let (tx, rx) = std::sync::mpsc::channel::<Value>();
            let flag = cancel.clone();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                    let Ok(request) = serde_json::from_str::<Value>(&line) else { continue };
                    if request["op"] == "cancel" {
                        flag.store(true, Ordering::Relaxed);
                    } else if tx.send(request).is_err() {
                        break;
                    }
                }
            });
            for request in rx {
                cancel.store(false, Ordering::Relaxed);
                let id = request["id"].clone();
                let text = |key: &str| request[key].as_str().unwrap_or_default().to_string();
                let list = |key: &str| -> Vec<String> {
                    request[key]
                        .as_array()
                        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                        .unwrap_or_default()
                };
                let afc = match text("location").as_str() {
                    "root" => guest.root().and_then(|r| r.ok_or_else(|| "This device isn't jailbroken.".into())),
                    "app" => guest.app_documents(&text("bundle_id")),
                    _ => guest.media(),
                };
                let mut afc = match afc {
                    Ok(a) => a,
                    Err(e) => {
                        emit(json!({ "id": id, "error": e.0 }));
                        continue;
                    }
                };
                let mut last = Instant::now() - Duration::from_secs(1);
                let cancel = cancel.clone();
                let id_progress = id.clone();
                let mut progress = move |d: u64, t: u64| {
                    if last.elapsed() >= Duration::from_millis(150) || d == t {
                        last = Instant::now();
                        emit(json!({ "id": id_progress, "progress": [d, t] }));
                    }
                    !cancel.load(Ordering::Relaxed)
                };
                let result: lighttouch_services::Result<Value> = match text("op").as_str() {
                    "list" => files::list(&mut afc, &text("path")).map(|entries| {
                        json!({ "entries": entries.iter().map(|e| json!({
                            "name": e.name, "size": e.size, "directory": e.directory, "modified": e.modified,
                        })).collect::<Vec<_>>() })
                    }),
                    "mkdir" => afc.make_dir(&text("path")).map(|_| json!({})),
                    "rename" => afc.rename(&text("from"), &text("to")).map(|_| json!({})),
                    "delete" => list("paths").iter().try_for_each(|p| files::remove_tree(&mut afc, p)).map(|_| json!({})),
                    "upload" => {
                        let paths: Vec<PathBuf> = list("paths").into_iter().map(PathBuf::from).collect();
                        files::upload(&mut afc, &paths, &text("into"), &mut progress).map(|_| json!({}))
                    }
                    "download" => files::download(&mut afc, &list("paths"), Path::new(&text("into")), &mut progress)
                        .map(|written| json!({ "written": written.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>() })),
                    other => Err(format!("unknown op {other}").into()),
                };
                match result {
                    Ok(v) => emit(json!({ "id": id, "result": v })),
                    Err(e) => emit(json!({ "id": id, "error": e.0 })),
                }
            }
            ExitCode::SUCCESS
        }
    }
}
