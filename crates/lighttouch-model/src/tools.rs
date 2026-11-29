//! The Tools view's behaviour for the device on screen, with no UI in it: the Files tab (browsing over AFC: the media
//! area, an app's Documents through house_arrest, the whole file system when the device is jailbroken), the Apps
//! tab's list (every app, iOS's own included), the Info tab's live values from iOS, the Logs tab (the device's system log as it comes, its kernel console from the
//! record), app icons from SpringBoard, and the SSH forward (a local port to the guest's port 22 over the USB cable,
//! as iproxy does). Guest work runs on threads; `tick` applies their results. The import queue is `media.rs`.
use lighttouch_services::apps::Guest;
use lighttouch_services::files::{self, Entry};
use lighttouch_services::instproxy::GuestApp;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CONNECT: Duration = Duration::from_secs(30);

/// Which tree the Files tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Location {
    /// `/var/mobile/Media`, what AFC shows any device.
    Media,
    /// `/`, through afc2 (jailbroken devices).
    Root,
    /// An app's own folder, through house_arrest.
    App { bundle_id: String, name: String },
}

impl Location {
    pub fn label(&self) -> String {
        match self {
            Location::Media => "Media".into(),
            Location::Root => "Whole file system".into(),
            Location::App { name, .. } => format!("{name} documents"),
        }
    }

    /// Where it opens: an app's files are in its Documents folder.
    pub fn home(&self) -> String {
        match self {
            Location::App { .. } => "/Documents".into(),
            _ => "/".into(),
        }
    }
}

/// A copy in or out, as it goes.
#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub label: String,
    pub done: u64,
    pub total: u64,
}

#[derive(Default)]
pub struct Files {
    pub location: Option<Location>,
    pub path: String,
    pub entries: Option<Vec<Entry>>,
    pub loading: bool,
    pub error: Option<String>,
    /// A notice for the last operation ("Saved 3 items to …").
    pub notice: Option<String>,
    pub transfer: Option<Transfer>,
    transfer_progress: Arc<(AtomicU64, AtomicU64)>,
    cancel: Arc<AtomicBool>,
    generation: u64,
}

/// The system log, kept while the Logs tab follows it.
#[derive(Default)]
pub struct Logs {
    pub lines: VecDeque<String>,
    pub following: bool,
    pub error: Option<String>,
    /// The kernel console (the record's serial.log), its end.
    pub kernel: String,
    kernel_read: Option<Instant>,
    stop: Arc<AtomicBool>,
    incoming: Option<Receiver<Result<String, String>>>,
}

const LOG_LINES: usize = 5000;
const KERNEL_BYTES: u64 = 256 << 10;

/// The command that reaches the device through the forward. Cydia's OpenSSH is old and offers only `ssh-rsa` and
/// `ssh-dss` host keys, which current clients refuse unless asked, so the options re-enable them (an unknown name in a
/// `+` list is ignored, so clients without DSA or with newer defaults still run it). The known-hosts file is skipped
/// because every device and every reset answers on the same 127.0.0.1 port with a different key.
pub fn ssh_command(port: u16) -> String {
    format!(
        "ssh -o HostKeyAlgorithms=+ssh-rsa,ssh-dss -o PubkeyAcceptedKeyTypes=+ssh-rsa \
-o KexAlgorithms=+diffie-hellman-group14-sha1,diffie-hellman-group1-sha1 -o Ciphers=+aes128-cbc,aes256-cbc \
-o UserKnownHostsFile=/dev/null -o StrictHostKeyChecking=no root@127.0.0.1 -p {port}"
    )
}

/// The SSH forward's state.
#[derive(Debug, Clone, PartialEq)]
pub enum Forward {
    Off,
    Listening { port: u16, connections: usize },
    Failed(String),
}

enum Message {
    Listed { generation: u64, path: String, result: Result<Vec<Entry>, String> },
    Done { generation: u64, result: Result<String, String> },
    Facts { socket: PathBuf, result: Result<Vec<(String, String)>, String> },
    Apps { socket: PathBuf, result: Result<Vec<GuestApp>, String> },
    Jailbroken { socket: PathBuf, root: bool },
    Icon { bundle_id: String, png: Option<Vec<u8>> },
}

/// Everything the Tools view holds for the device on screen; reset when another one comes on screen.
pub struct Tools {
    record: String,
    socket: Option<PathBuf>,
    pub files: Files,
    pub logs: Logs,
    /// iOS's own values (Info), once asked.
    pub facts: Option<Result<Vec<(String, String)>, String>>,
    facts_asked: bool,
    /// Every app on the device (Apps), once asked.
    pub apps: Option<Result<Vec<GuestApp>, String>>,
    apps_asked: bool,
    /// Whether the running device has afc2 (a jailbreak): `None` until known.
    pub jailbroken: Option<bool>,
    jailbreak_asked: bool,
    /// App icons from SpringBoard by bundle ID (`None`: none to give).
    pub icons: HashMap<String, Option<Vec<u8>>>,
    icons_asked: Vec<String>,
    /// Icons still to fetch, and whether a thread fetches them: one SpringBoard connection, one icon at a time, so a
    /// long list of apps doesn't open a session per icon at once.
    icon_queue: Arc<Mutex<(VecDeque<String>, bool)>>,
    pub forward: Forward,
    forwarder: Option<lighttouch_services::forward::Forwarder>,
    forward_state: Arc<Mutex<Forward>>,
    tx: Sender<Message>,
    rx: Receiver<Message>,
    waker: crate::Waker,
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(work);
}

impl Tools {
    pub fn new(waker: crate::Waker) -> Self {
        let (tx, rx) = channel();
        Self {
            record: String::new(),
            socket: None,
            files: Files { path: "/".into(), ..Default::default() },
            logs: Logs::default(),
            facts: None,
            facts_asked: false,
            apps: None,
            apps_asked: false,
            jailbroken: None,
            jailbreak_asked: false,
            icons: HashMap::new(),
            icons_asked: Vec::new(),
            icon_queue: Arc::default(),
            forward: Forward::Off,
            forwarder: None,
            forward_state: Arc::new(Mutex::new(Forward::Off)),
            tx,
            rx,
            waker,
        }
    }

    fn send(&self) -> (Sender<Message>, crate::Waker) {
        (self.tx.clone(), self.waker.clone())
    }

    /// Follow the device on screen (`record`) and its running guest's usbmux socket.
    pub fn follow(&mut self, record: &str, socket: Option<&Path>) {
        if record != self.record {
            self.record = record.to_string();
            self.files = Files { path: "/".into(), ..Default::default() };
            self.stop_logs();
            self.logs = Logs::default();
            self.icons.clear();
            self.icons_asked.clear();
            self.icon_queue.lock().unwrap().0.clear();
            self.stop_forward();
            self.jailbroken = None;
        }
        if socket != self.socket.as_deref() {
            self.socket = socket.map(Path::to_path_buf);
            self.facts = None;
            self.facts_asked = false;
            self.apps = None;
            self.apps_asked = false;
            self.jailbreak_asked = false;
            self.files.generation += 1;
            self.files.entries = None;
            self.files.loading = false;
            self.files.error = None;
            self.files.transfer = None;
            if self.socket.is_none() {
                self.stop_logs();
                self.stop_forward();
            }
        }
    }

    pub fn running(&self) -> bool {
        self.socket.is_some()
    }

    pub fn tick(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Listed { generation, path, result } if generation == self.files.generation => {
                    self.files.loading = false;
                    match result {
                        Ok(entries) => {
                            self.files.path = path;
                            self.files.entries = Some(entries);
                            self.files.error = None;
                        }
                        Err(e) => self.files.error = Some(e),
                    }
                }
                Message::Done { generation, result } if generation == self.files.generation => {
                    self.files.transfer = None;
                    match result {
                        Ok(notice) => self.files.notice = (!notice.is_empty()).then_some(notice),
                        Err(e) => self.files.error = Some(e),
                    }
                    self.list_again();
                }
                Message::Listed { .. } | Message::Done { .. } => {}
                Message::Facts { socket, result } if Some(&socket) == self.socket.as_ref() => self.facts = Some(result),
                Message::Jailbroken { socket, root } if Some(&socket) == self.socket.as_ref() => {
                    self.jailbroken = Some(root)
                }
                Message::Apps { socket, result } if Some(&socket) == self.socket.as_ref() => self.apps = Some(result),
                Message::Facts { .. } | Message::Jailbroken { .. } | Message::Apps { .. } => {}
                Message::Icon { bundle_id, png } => {
                    self.icons.insert(bundle_id, png);
                }
            }
        }
        if let Some(t) = &mut self.files.transfer {
            t.done = self.files.transfer_progress.0.load(Ordering::Relaxed);
            t.total = self.files.transfer_progress.1.load(Ordering::Relaxed);
        }
        if let Some(rx) = &self.logs.incoming {
            let mut ended = false;
            loop {
                match rx.try_recv() {
                    Ok(Ok(line)) => {
                        self.logs.lines.push_back(line);
                        if self.logs.lines.len() > LOG_LINES {
                            self.logs.lines.pop_front();
                        }
                    }
                    Ok(Err(e)) => {
                        self.logs.error = Some(e);
                        ended = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        ended = true;
                        break;
                    }
                }
            }
            if ended {
                self.logs.incoming = None;
                self.logs.following = false;
            }
        }
        self.forward = self.forward_state.lock().unwrap().clone();
    }

    // ---- Whether the device is jailbroken (afc2 answers), asked once per session.

    pub fn check_jailbreak(&mut self) {
        let Some(socket) = self.socket.clone().filter(|_| !self.jailbreak_asked) else { return };
        self.jailbreak_asked = true;
        let (tx, waker) = self.send();
        spawn("tools-jailbreak", move || {
            let root = Guest::connect(&socket, CONNECT).ok().and_then(|mut g| g.root().ok()).flatten().is_some();
            let _ = tx.send(Message::Jailbroken { socket, root });
            waker();
        });
    }

    // ---- Info.

    /// Ask the device for its values; `board` names the emulated machine.
    pub fn load_facts(&mut self, force: bool, board: &str) {
        let Some(socket) = self.socket.clone() else { return };
        if self.facts_asked && !force {
            return;
        }
        self.facts_asked = true;
        if force {
            self.facts = None;
        }
        let (tx, waker) = self.send();
        let board = board.to_string();
        spawn("tools-facts", move || {
            let result = Guest::connect(&socket, CONNECT)
                .and_then(|mut g| lighttouch_services::facts::device_facts(&mut g, Some(&board)))
                .map_err(|e| e.to_string());
            let _ = tx.send(Message::Facts { socket, result });
            waker();
        });
    }

    // ---- Apps.

    /// List every app on the device (again when `force`; the list shown stays until the new one comes).
    pub fn load_apps(&mut self, force: bool) {
        let Some(socket) = self.socket.clone() else { return };
        if self.apps_asked && !force {
            return;
        }
        self.apps_asked = true;
        let (tx, waker) = self.send();
        spawn("tools-apps", move || {
            let result = Guest::connect(&socket, CONNECT).and_then(|mut g| g.all_apps()).map_err(|e| e.to_string());
            let _ = tx.send(Message::Apps { socket, result });
            waker();
        });
    }

    // ---- App icons.

    pub fn icon(&mut self, bundle_id: &str) -> Option<&Vec<u8>> {
        if !self.icons.contains_key(bundle_id) && !self.icons_asked.iter().any(|b| b == bundle_id) {
            if let Some(socket) = self.socket.clone() {
                self.icons_asked.push(bundle_id.to_string());
                let start = {
                    let mut queue = self.icon_queue.lock().unwrap();
                    queue.0.push_back(bundle_id.to_string());
                    !std::mem::replace(&mut queue.1, true)
                };
                if start {
                    let (tx, waker) = self.send();
                    let queue = self.icon_queue.clone();
                    spawn("tools-icons", move || {
                        let mut guest: Option<Guest> = None;
                        loop {
                            let Some(bundle_id) = ({
                                let mut q = queue.lock().unwrap();
                                let next = q.0.pop_front();
                                q.1 = next.is_some();
                                next
                            }) else {
                                break;
                            };
                            if guest.is_none() {
                                guest = Guest::connect(&socket, CONNECT).ok();
                            }
                            let png = match guest.as_mut().map(|g| g.icon_png(&bundle_id)) {
                                Some(Ok(png)) => png,
                                // A dropped session is opened again for the next one.
                                Some(Err(_)) => {
                                    guest = None;
                                    None
                                }
                                None => None,
                            };
                            let _ = tx.send(Message::Icon { bundle_id, png });
                            waker();
                        }
                    });
                }
            }
        }
        self.icons.get(bundle_id).and_then(Option::as_ref)
    }

    // ---- Files.

    /// Open a location at its home folder.
    pub fn open_location(&mut self, location: Location) {
        let home = location.home();
        self.files.location = Some(location);
        self.files.notice = None;
        self.open(&home);
    }

    /// Show `path` in the current location.
    pub fn open(&mut self, path: &str) {
        let Some(socket) = self.socket.clone() else { return };
        let location = self.files.location.clone().unwrap_or(Location::Media);
        self.files.location = Some(location.clone());
        self.files.generation += 1;
        self.files.loading = true;
        self.files.error = None;
        let generation = self.files.generation;
        let (tx, waker) = self.send();
        let path = path.to_string();
        spawn("tools-list", move || {
            let result = with_afc(&socket, &location, |afc| files::list(afc, &path));
            let _ = tx.send(Message::Listed { generation, path, result });
            waker();
        });
    }

    pub fn list_again(&mut self) {
        let path = self.files.path.clone();
        self.open(&path);
    }

    /// The folder above, if any.
    pub fn up(&mut self) {
        let path = self.files.path.trim_end_matches('/').to_string();
        if let Some((parent, _)) = path.rsplit_once('/') {
            let parent = if parent.is_empty() { "/".to_string() } else { parent.to_string() };
            self.open(&parent);
        }
    }

    pub fn can_go_up(&self) -> bool {
        let home = self.files.location.as_ref().map(Location::home).unwrap_or_else(|| "/".into());
        self.files.path != "/" && self.files.path != home
    }

    fn operation(
        &mut self,
        label: &str,
        work: impl FnOnce(&mut lighttouch_services::afc::Afc, &dyn Fn(u64, u64) -> bool) -> Result<String, String>
        + Send
        + 'static,
    ) {
        let Some(socket) = self.socket.clone() else { return };
        if self.files.transfer.is_some() {
            return;
        }
        let location = self.files.location.clone().unwrap_or(Location::Media);
        self.files.notice = None;
        self.files.error = None;
        self.files.transfer = Some(Transfer { label: label.into(), done: 0, total: 0 });
        self.files.transfer_progress = Arc::default();
        self.files.cancel = Arc::default();
        let (progress, cancel) = (self.files.transfer_progress.clone(), self.files.cancel.clone());
        let generation = self.files.generation;
        let (tx, waker) = self.send();
        spawn("tools-files", move || {
            let tick = waker.clone();
            let last = Mutex::new(Instant::now());
            let report = move |done: u64, total: u64| {
                progress.0.store(done, Ordering::Relaxed);
                progress.1.store(total, Ordering::Relaxed);
                let mut last = last.lock().unwrap();
                if last.elapsed() > Duration::from_millis(100) {
                    *last = Instant::now();
                    tick();
                }
                !cancel.load(Ordering::Relaxed)
            };
            let result = with_afc(&socket, &location, |afc| work(afc, &report).map_err(lighttouch_services::Error));
            let _ = tx.send(Message::Done { generation, result });
            waker();
        });
    }

    pub fn cancel_transfer(&self) {
        self.files.cancel.store(true, Ordering::Relaxed);
    }

    pub fn make_folder(&mut self, name: &str) {
        if !files::valid_name(name) {
            self.files.error = Some("A folder name can't be empty or hold a slash.".into());
            return;
        }
        let path = files::join(&self.files.path, name.trim());
        self.operation("Making the folder", move |afc, _| afc.make_dir(&path).map(|_| String::new()).map_err(|e| e.0));
    }

    pub fn rename(&mut self, from: &str, to: &str) {
        if !files::valid_name(to) {
            self.files.error = Some("A name can't be empty or hold a slash.".into());
            return;
        }
        let (old, new) = (files::join(&self.files.path, from), files::join(&self.files.path, to.trim()));
        self.operation("Renaming", move |afc, _| afc.rename(&old, &new).map(|_| String::new()).map_err(|e| e.0));
    }

    pub fn delete(&mut self, names: &[String]) {
        let paths: Vec<String> = names.iter().map(|n| files::join(&self.files.path, n)).collect();
        self.operation("Deleting", move |afc, _| {
            for path in &paths {
                files::remove_tree(afc, path).map_err(|e| e.0)?;
            }
            Ok(String::new())
        });
    }

    /// Copy local files and folders into the folder shown.
    pub fn upload(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let into = self.files.path.clone();
        let count = paths.len();
        self.operation("Copying to the device", move |afc, report| {
            files::upload(afc, &paths, &into, &mut |d, t| report(d, t)).map_err(|e| e.0)?;
            Ok(format!("Copied {count} item{} to the device", if count == 1 { "" } else { "s" }))
        });
    }

    /// Copy entries of the folder shown into a local folder.
    pub fn download(&mut self, names: &[String], into: PathBuf) {
        let paths: Vec<String> = names.iter().map(|n| files::join(&self.files.path, n)).collect();
        self.operation("Saving to this computer", move |afc, report| {
            let written = files::download(afc, &paths, &into, &mut |d, t| report(d, t)).map_err(|e| e.0)?;
            Ok(format!(
                "Saved {} item{} to {}",
                written.len(),
                if written.len() == 1 { "" } else { "s" },
                into.display()
            ))
        });
    }

    // ---- Logs.

    /// Follow the device's system log (started when the Logs tab shows it).
    pub fn follow_log(&mut self) {
        let Some(socket) = self.socket.clone() else { return };
        if self.logs.incoming.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        self.logs.stop = stop.clone();
        self.logs.incoming = Some(rx);
        self.logs.following = true;
        self.logs.error = None;
        let waker = self.waker.clone();
        spawn("tools-syslog", move || {
            use std::io::Read;
            let conn = Guest::connect(&socket, CONNECT).and_then(|mut g| g.system_log_conn(Duration::from_millis(500)));
            let mut conn = match conn {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(Err(format!("The device's log isn't available ({e}).")));
                    waker();
                    return;
                }
            };
            let mut pending = Vec::new();
            let mut chunk = [0u8; 16 << 10];
            while !stop.load(Ordering::Relaxed) {
                match conn.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        pending.extend_from_slice(&chunk[..n]);
                        let mut sent = false;
                        while let Some(end) = pending.iter().position(|b| *b == b'\n' || *b == 0) {
                            let line: Vec<u8> = pending.drain(..=end).collect();
                            let text = String::from_utf8_lossy(&line[..line.len() - 1]).trim_end().to_string();
                            if !text.is_empty() {
                                if tx.send(Ok(text)).is_err() {
                                    return;
                                }
                                sent = true;
                            }
                        }
                        if sent {
                            waker();
                        }
                    }
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    Err(e) => {
                        let _ = tx.send(Err(format!("The device's log stopped ({e}).")));
                        break;
                    }
                }
            }
            waker();
        });
    }

    pub fn stop_logs(&mut self) {
        self.logs.stop.store(true, Ordering::Relaxed);
        self.logs.incoming = None;
        self.logs.following = false;
    }

    pub fn clear_log(&mut self) {
        self.logs.lines.clear();
    }

    /// Read the end of the record's kernel console again (at most every 2 s).
    pub fn refresh_kernel(&mut self, serial: &Path) {
        if self.logs.kernel_read.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.logs.kernel_read = Some(Instant::now());
        self.logs.kernel = read_tail(serial, KERNEL_BYTES).unwrap_or_default();
    }

    // ---- SSH forward.

    /// Listen on 127.0.0.1:`port` and pass each connection to the guest's port 22.
    pub fn start_forward(&mut self, port: u16) {
        let Some(socket) = self.socket.clone() else { return };
        self.stop_forward();
        let state = self.forward_state.clone();
        let waker = self.waker.clone();
        let on_change = move |connections: usize| {
            if let Forward::Listening { connections: c, .. } = &mut *state.lock().unwrap() {
                *c = connections;
            }
            waker();
        };
        match lighttouch_services::forward::start(socket, port, Arc::new(on_change)) {
            Ok(forwarder) => {
                *self.forward_state.lock().unwrap() = Forward::Listening { port, connections: 0 };
                self.forwarder = Some(forwarder);
            }
            Err(e) => *self.forward_state.lock().unwrap() = Forward::Failed(e),
        }
        self.forward = self.forward_state.lock().unwrap().clone();
    }

    pub fn stop_forward(&mut self) {
        self.forwarder = None;
        *self.forward_state.lock().unwrap() = Forward::Off;
        self.forward = Forward::Off;
    }
}

/// An AFC session for `location`, kept for the call.
fn with_afc<T>(
    socket: &Path,
    location: &Location,
    work: impl FnOnce(&mut lighttouch_services::afc::Afc) -> lighttouch_services::Result<T>,
) -> Result<T, String> {
    let mut guest = Guest::connect(socket, CONNECT).map_err(|e| e.to_string())?;
    let mut afc = match location {
        Location::Media => guest.media(),
        Location::Root => guest.root().and_then(|r| r.ok_or_else(|| "This device isn't jailbroken.".into())),
        Location::App { bundle_id, .. } => guest.app_documents(bundle_id),
    }
    .map_err(|e| e.to_string())?;
    work(&mut afc).map_err(|e| e.to_string())
}

/// The last `limit` bytes of a text file, from a line start.
pub fn read_tail(path: &Path, limit: u64) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(limit);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(if start > 0 { text.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or(text) } else { text })
}

/// Whether a prepared device carries the jailbreak (afc2 and Cydia), from its lock file: known without starting it.
pub fn prepared_jailbroken(record: &lighttouch_core::library::Record) -> bool {
    std::fs::read_to_string(record.base_path.join("device.lock.json"))
        .map(|t| {
            let t = t.to_ascii_lowercase();
            t.contains("cydia") || t.contains("\"jailbreak\"")
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tails_start_at_a_line() {
        let dir = std::env::temp_dir().join(format!("lt-tools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("serial.log");
        std::fs::write(&file, "first line\nsecond line\nthird\n").unwrap();
        assert_eq!(read_tail(&file, 1000).unwrap(), "first line\nsecond line\nthird\n");
        assert_eq!(read_tail(&file, 10).unwrap(), "third\n");
    }

    #[test]
    fn locations_open_at_home() {
        assert_eq!(Location::Media.home(), "/");
        assert_eq!(Location::App { bundle_id: "a".into(), name: "A".into() }.home(), "/Documents");
        assert_eq!(Location::App { bundle_id: "a".into(), name: "Notes+".into() }.label(), "Notes+ documents");
    }
}
