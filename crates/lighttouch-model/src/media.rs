//! The media import (the Tools view's Import tab), with no UI in it: files and folders in, each file routed by kind
//! to Music, Videos or Photos, and one queue per device that keeps going while the Tools view is closed or the
//! device runs in the background. Each item is checked (its staging ID from its content, so a file imported before
//! goes straight to the library's own duplicate check), converted in a helper process, copied onto the device over
//! AFC, and added by the guest's `itmedia`/`itphoto` through the device's worker (`media_commit`). Up to `PARALLEL`
//! items are checked, converted and copied at once; iOS adds them one at a time. Anything that
//! isn't music, video or a photo is skipped and counted. iPhone OS 1.x, 2.x and 3.0 and the iPhone 5 on iOS 10 are
//! refused from the catalog's `media` field, as LightTouchMac's MediaSupport does.
use crate::media_commit::Committed;
use lighttouch_services::media::{self, Kind, Prepared, Profile};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Waiting,
    /// Reading the file for its staging ID (and asking the device whether it has it).
    Checking,
    Converting,
    Copying,
    /// iOS is adding it: no longer cancellable.
    Adding,
    Done,
    Failed,
}

/// One file in the queue, as the Import tab shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: u64,
    pub path: PathBuf,
    /// The file's name until its tags give a title.
    pub name: String,
    pub kind: Kind,
    pub state: State,
    /// The current phase's share done, when known.
    pub progress: Option<f32>,
    /// "Converting", "Copying · 3.1 of 8.2 MB", "Added to Music", or why it failed.
    pub status: String,
    /// A failure Retry can't fix (the iOS version doesn't take this kind).
    pub final_failure: bool,
}

impl Item {
    pub fn active(&self) -> bool {
        !matches!(self.state, State::Done | State::Failed)
    }

    pub fn cancellable(&self) -> bool {
        self.active() && self.state != State::Adding
    }
}

/// A device's queue as the UI shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub items: Vec<Item>,
    /// Files of the last batch that weren't music, video or photos.
    pub skipped: usize,
}

impl Snapshot {
    pub fn active(&self) -> bool {
        self.items.iter().any(Item::active)
    }

    /// (finished, total) of the items still listed, for "Importing 3 of 7".
    pub fn count(&self) -> (usize, usize) {
        (self.items.iter().filter(|i| !i.active()).count(), self.items.len())
    }
}

/// What a running device offers the queue's thread; `None` while it isn't running.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub socket: PathBuf,
}

/// The steps that touch the outside world, so tests can stand in for them.
pub trait Steps: Send + Sync + 'static {
    fn staging_id(
        &self,
        path: &Path,
        profile: Profile,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<String, String>;
    /// Whether the device has this item staged whole already (an earlier import of it reached the commit).
    fn staged(&self, link: &Link, id: &str, photo: bool) -> Result<bool, String>;
    fn prepare(
        &self,
        path: &Path,
        profile: Profile,
        out: &Path,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Prepared, String>;
    fn stage(
        &self,
        link: &Link,
        id: &str,
        files: &[(PathBuf, String)],
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), String>;
}

/// A commit the model hands to the device's worker; the queue's thread waits for `reply`.
pub struct CommitRequest {
    pub record: String,
    pub photo: bool,
    pub id: String,
    pub reply: Sender<Result<Committed, String>>,
}

struct Entry {
    item: Item,
    cancelled: Arc<AtomicBool>,
}

/// Items worked on at once. Conversion takes a core each and copying waits on the guest's replies, so a few overlap
/// well; more only slow the device down.
pub const PARALLEL: usize = 4;

#[derive(Default)]
struct Shared {
    entries: Vec<Entry>,
    skipped: usize,
    next_id: u64,
    /// Threads working through the queue.
    workers: usize,
    /// Staging IDs being worked on: the same content twice (copies of one file) waits for the first.
    in_flight: HashSet<String>,
    link: Option<Link>,
    /// The device runs (its link may still be coming up).
    alive: bool,
}

/// One device's queue.
pub struct Queue {
    record: String,
    profile: Profile,
    /// Kinds this device's iOS refuses, with the words why.
    refusals: HashMap<Kind, String>,
    shared: Arc<(Mutex<Shared>, Condvar)>,
    steps: Arc<dyn Steps>,
    scratch: PathBuf,
    commits: Sender<CommitRequest>,
    /// Held while iOS adds an item: the guest takes one at a time.
    adding: Arc<Mutex<()>>,
    waker: crate::Waker,
}

fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1e6)
}

impl Queue {
    fn snapshot(&self) -> Snapshot {
        let shared = self.shared.0.lock().unwrap();
        Snapshot { items: shared.entries.iter().map(|e| e.item.clone()).collect(), skipped: shared.skipped }
    }

    fn set_link(&self, alive: bool, link: Option<Link>) {
        let mut shared = self.shared.0.lock().unwrap();
        if shared.link != link || shared.alive != alive {
            shared.link = link;
            shared.alive = alive;
            self.shared.1.notify_all();
        }
    }

    /// Add files and folders (folders searched all the way down): media joins the queue, the rest is counted.
    fn add(&self, paths: &[PathBuf]) {
        let mut files = Vec::new();
        for path in paths {
            collect(path, &mut files);
        }
        {
            let mut shared = self.shared.0.lock().unwrap();
            if !shared.entries.iter().any(|e| e.item.active()) {
                shared.skipped = 0;
            }
            for path in files {
                let Some(kind) = media::kind_from_name(&path) else {
                    shared.skipped += 1;
                    continue;
                };
                if shared.entries.iter().any(|e| e.item.path == path && e.item.active()) {
                    continue;
                }
                shared.entries.retain(|e| e.item.path != path);
                shared.next_id += 1;
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut item = Item {
                    id: shared.next_id,
                    path,
                    name,
                    kind,
                    state: State::Waiting,
                    progress: None,
                    status: "Waiting".into(),
                    final_failure: false,
                };
                if let Some(refusal) = self.refusals.get(&kind) {
                    item.state = State::Failed;
                    item.status = refusal.clone();
                    item.final_failure = true;
                }
                shared.entries.push(Entry { item, cancelled: Arc::new(AtomicBool::new(false)) });
            }
        }
        self.pump();
    }

    fn pump(&self) {
        let start = {
            let mut shared = self.shared.0.lock().unwrap();
            let waiting = shared.entries.iter().filter(|e| e.item.state == State::Waiting).count();
            let start = waiting.min(PARALLEL.saturating_sub(shared.workers));
            shared.workers += start;
            self.shared.1.notify_all();
            start
        };
        (self.waker)();
        for _ in 0..start {
            let queue = self.clone_parts();
            if std::thread::Builder::new().name("media-import".into()).spawn(move || queue.run()).is_err() {
                self.shared.0.lock().unwrap().workers -= 1;
            }
        }
    }

    fn clone_parts(&self) -> Worker {
        Worker {
            record: self.record.clone(),
            profile: self.profile,
            shared: self.shared.clone(),
            steps: self.steps.clone(),
            scratch: self.scratch.clone(),
            commits: self.commits.clone(),
            adding: self.adding.clone(),
            waker: self.waker.clone(),
        }
    }

    fn cancel(&self, id: u64) {
        let mut shared = self.shared.0.lock().unwrap();
        if let Some(index) = shared.entries.iter().position(|e| e.item.id == id && e.item.cancellable()) {
            let entry = &shared.entries[index];
            if entry.item.state == State::Waiting {
                shared.entries.remove(index);
            } else {
                entry.cancelled.store(true, Ordering::SeqCst);
            }
        }
        drop(shared);
        (self.waker)();
    }

    fn retry(&self, id: u64) {
        {
            let mut shared = self.shared.0.lock().unwrap();
            let Some(index) = shared
                .entries
                .iter()
                .position(|e| e.item.id == id && e.item.state == State::Failed && !e.item.final_failure)
            else {
                return;
            };
            let mut entry = shared.entries.remove(index);
            entry.cancelled = Arc::new(AtomicBool::new(false));
            entry.item.state = State::Waiting;
            entry.item.status = "Waiting".into();
            entry.item.progress = None;
            shared.entries.push(entry);
        }
        self.pump();
    }

    fn clear_finished(&self) {
        let mut shared = self.shared.0.lock().unwrap();
        shared.entries.retain(|e| e.item.active());
        if shared.entries.is_empty() {
            shared.skipped = 0;
        }
        drop(shared);
        (self.waker)();
    }
}

/// Every file under `path` (itself, if it's a file), in name order; hidden files and folders are left out.
fn collect(path: &Path, out: &mut Vec<PathBuf>) {
    let hidden = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.'));
    if hidden {
        return;
    }
    if path.is_dir() {
        let Ok(read) = std::fs::read_dir(path) else { return };
        let mut children: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        for child in children {
            collect(&child, out);
        }
    } else if path.is_file() {
        out.push(path.to_path_buf());
    }
}

/// One of the queue's threads: it takes the next waiting item until none is left.
struct Worker {
    record: String,
    profile: Profile,
    shared: Arc<(Mutex<Shared>, Condvar)>,
    steps: Arc<dyn Steps>,
    scratch: PathBuf,
    commits: Sender<CommitRequest>,
    adding: Arc<Mutex<()>>,
    waker: crate::Waker,
}

impl Worker {
    fn update(&self, id: u64, change: impl FnOnce(&mut Item)) {
        if let Some(e) = self.shared.0.lock().unwrap().entries.iter_mut().find(|e| e.item.id == id) {
            change(&mut e.item);
        }
        (self.waker)();
    }

    fn run(&self) {
        loop {
            let next = {
                let mut shared = self.shared.0.lock().unwrap();
                // Taken under the lock, so no other thread takes it too.
                match shared.entries.iter_mut().find(|e| e.item.state == State::Waiting) {
                    Some(e) => {
                        e.item.state = State::Checking;
                        e.item.status = "Checking".into();
                        e.item.progress = Some(0.0);
                        (e.item.id, e.item.path.clone(), e.item.kind, e.cancelled.clone())
                    }
                    None => {
                        shared.workers -= 1;
                        break;
                    }
                }
            };
            let (id, path, kind, cancelled) = next;
            let result = self.import(id, &path, kind, &cancelled);
            let mut shared = self.shared.0.lock().unwrap();
            if let Some(index) = shared.entries.iter().position(|e| e.item.id == id) {
                if cancelled.load(Ordering::SeqCst) && shared.entries[index].item.state != State::Adding {
                    shared.entries.remove(index);
                } else {
                    let item = &mut shared.entries[index].item;
                    item.progress = None;
                    match result {
                        Ok(text) => {
                            item.state = State::Done;
                            item.status = text;
                        }
                        Err(e) => {
                            lighttouch_core::app_log!("media import of {} failed: {e}", item.name);
                            item.state = State::Failed;
                            item.status = e;
                        }
                    }
                }
            }
            drop(shared);
            (self.waker)();
        }
        (self.waker)();
    }

    /// Hold `staging` for this thread while another works on the same content, which then lands as a duplicate.
    fn claim(&self, staging: &str, cancelled: &AtomicBool) -> Result<Claim, String> {
        let mut shared = self.shared.0.lock().unwrap();
        while shared.in_flight.contains(staging) {
            if cancelled.load(Ordering::SeqCst) {
                return Err("Cancelled.".into());
            }
            shared = self.shared.1.wait_timeout(shared, std::time::Duration::from_millis(250)).unwrap().0;
        }
        shared.in_flight.insert(staging.to_string());
        Ok(Claim { shared: self.shared.clone(), staging: staging.to_string() })
    }

    /// The device's link, waiting while the device starts (its USB link comes up once iOS has).
    fn link(&self, cancelled: &AtomicBool) -> Result<Link, String> {
        let mut shared = self.shared.0.lock().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        // A moment for the model's next frame to say whether the device runs at all.
        let grace = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while shared.link.is_none() && !cancelled.load(Ordering::SeqCst) {
            let now = std::time::Instant::now();
            if now >= deadline || (!shared.alive && now >= grace) {
                break;
            }
            shared = self.shared.1.wait_timeout(shared, std::time::Duration::from_millis(250)).unwrap().0;
        }
        shared.link.clone().ok_or_else(|| "Start the device to import, then retry.".to_string())
    }

    fn import(&self, id: u64, path: &Path, kind: Kind, cancelled: &AtomicBool) -> Result<String, String> {
        let stop = || cancelled.load(Ordering::SeqCst);
        let check = |e: String| if stop() { "Cancelled.".to_string() } else { e };
        let link = self.link(cancelled)?;
        let staging = self
            .steps
            .staging_id(path, self.profile, &mut |done, total| {
                self.update(id, |i| i.progress = Some(if total > 0 { done as f32 / total as f32 } else { 0.0 }));
                !stop()
            })
            .map_err(check)?;
        let _claim = self.claim(&staging, cancelled)?;
        let photo = kind == Kind::Photo;
        let mut kind_now = kind;
        // Until iOS has started its services (a device just started), this waits for them.
        self.update(id, |i| {
            i.status = "Connecting to the device".into();
            i.progress = None;
        });
        if !self.steps.staged(&link, &staging, photo)? {
            let out = self.scratch.join(format!("{}-{id}", self.record));
            let _ = std::fs::remove_dir_all(&out);
            std::fs::create_dir_all(&out).map_err(|e| format!("Couldn't make room for the conversion ({e})."))?;
            let result = (|| {
                self.update(id, |i| {
                    i.state = State::Converting;
                    i.status = "Converting".into();
                    i.progress = Some(0.0);
                });
                let prepared = self
                    .steps
                    .prepare(path, self.profile, &out, &mut |f| {
                        self.update(id, |i| i.progress = Some(f));
                        !stop()
                    })
                    .map_err(check)?;
                if stop() {
                    return Err("Cancelled.".into());
                }
                kind_now = prepared.kind;
                let title = prepared.title.clone();
                self.update(id, |i| {
                    i.name = title;
                    i.kind = prepared.kind;
                    i.state = State::Copying;
                    i.status = "Copying".into();
                    i.progress = Some(0.0);
                });
                self.steps
                    .stage(&link, &staging, &prepared.files, &mut |sent, total| {
                        self.update(id, |i| {
                            i.progress = Some(if total > 0 { sent as f32 / total as f32 } else { 0.0 });
                            i.status = format!("Copying · {} of {} MB", mb(sent), mb(total));
                        });
                        !stop()
                    })
                    .map_err(check)
            })();
            // The converted copy is on the device now (or failed): it doesn't stay on this computer or phone.
            let _ = std::fs::remove_dir_all(&out);
            result?;
        }
        if stop() {
            return Err("Cancelled.".into());
        }
        let destination = kind_now.destination();
        self.update(id, |i| {
            i.state = State::Adding;
            i.status = format!("Waiting to add to {destination}");
            i.progress = None;
        });
        let _adding = self.adding.lock().unwrap_or_else(|e| e.into_inner());
        self.update(id, |i| i.status = format!("Adding to {destination}"));
        let (reply, answer) = std::sync::mpsc::channel();
        self.commits
            .send(CommitRequest { record: self.record.clone(), photo, id: staging, reply })
            .map_err(|_| "LightTouch is closing.".to_string())?;
        match answer.recv() {
            Ok(Ok(Committed::Imported)) => Ok(format!("Added to {destination}")),
            Ok(Ok(Committed::Already)) => Ok(format!("Already in {destination}")),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("The device stopped before iOS confirmed it; retry to check.".into()),
        }
    }
}

/// A staging ID held by one thread, let go when dropped.
struct Claim {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    staging: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).in_flight.remove(&self.staging);
        self.shared.1.notify_all();
    }
}

/// The steps for real: the staging ID here, the conversion in a helper process (`lighttouch media-prepare`, which
/// loads the engine library), the copy over AFC.
pub struct RealSteps {
    /// The helper executable (this one) and the engine library it loads.
    pub helper: PathBuf,
    pub engine: PathBuf,
}

impl Steps for RealSteps {
    fn staging_id(
        &self,
        path: &Path,
        profile: Profile,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<String, String> {
        media::staging_id(path, profile.name(), progress).map_err(|e| {
            if e.kind() == std::io::ErrorKind::Interrupted {
                "Cancelled.".to_string()
            } else {
                format!("The file couldn't be read ({e}).")
            }
        })
    }

    fn staged(&self, link: &Link, id: &str, photo: bool) -> Result<bool, String> {
        let mut guest = lighttouch_services::apps::Guest::connect(&link.socket, std::time::Duration::from_secs(60))
            .map_err(|e| e.to_string())?;
        let mut afc = guest.media().map_err(|e| e.to_string())?;
        let name = if photo { ".photo-receipt" } else { "metadata.plist" };
        Ok(afc.stat(&format!("{}/{id}/{name}", media::ROOT)).map_err(|e| e.to_string())?.is_some())
    }

    fn prepare(
        &self,
        path: &Path,
        profile: Profile,
        out: &Path,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Prepared, String> {
        use std::io::BufRead;
        let mut command = std::process::Command::new(&self.helper);
        command
            .arg("media-prepare")
            .arg("--engine")
            .arg(&self.engine)
            .arg("--in")
            .arg(path)
            .arg("--out")
            .arg(out)
            .arg("--profile")
            .arg(profile.name())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn().map_err(|e| format!("The converter didn't start ({e})."))?;
        let stdout = child.stdout.take().unwrap();
        let mut outcome: Option<Result<Prepared, String>> = None;
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            if let Some(f) = value.get("progress").and_then(|v| v.as_f64()) {
                if !progress(f as f32) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("Cancelled.".into());
                }
            } else if let Some(e) = value.get("error").and_then(|v| v.as_str()) {
                outcome = Some(Err(e.to_string()));
            } else if let Some(prepared) = media::parse_prepared(&value) {
                outcome = Some(Ok(prepared));
            }
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        outcome.unwrap_or_else(|| {
            Err(format!("The converter stopped unexpectedly ({status}). The file may be damaged or unsupported."))
        })
    }

    fn stage(
        &self,
        link: &Link,
        id: &str,
        files: &[(PathBuf, String)],
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), String> {
        let mut guest = lighttouch_services::apps::Guest::connect(&link.socket, std::time::Duration::from_secs(60))
            .map_err(|e| e.to_string())?;
        guest.stage_media(id, files, progress).map_err(|e| e.to_string())
    }
}

/// Every device's queue, and the commits waiting for a worker.
pub struct Imports {
    queues: HashMap<String, Queue>,
    steps: Arc<dyn Steps>,
    scratch: PathBuf,
    commits: (Sender<CommitRequest>, Receiver<CommitRequest>),
    /// Commits sent to a worker: (record, staging ID) → who waits.
    waiting: Vec<(String, String, Sender<Result<Committed, String>>)>,
    waker: crate::Waker,
}

impl Imports {
    pub fn new(steps: Arc<dyn Steps>, scratch: PathBuf, waker: crate::Waker) -> Self {
        // Converted copies left by a run that ended mid-item.
        let _ = std::fs::remove_dir_all(&scratch);
        Self { queues: HashMap::new(), steps, scratch, commits: std::sync::mpsc::channel(), waiting: Vec::new(), waker }
    }

    fn queue(&mut self, record: &str, board: &str, build: &str) -> &Queue {
        if !self.queues.contains_key(record) {
            let firmware = lighttouch_catalog::catalog::Catalog::get().find_build(board, build);
            let refusals = [Kind::Song, Kind::Video, Kind::Photo]
                .into_iter()
                .filter_map(|k| {
                    let why = match firmware {
                        Some(f) => f.media_refusal(k.destination()),
                        None => Some(format!("Adding {} isn't supported on this iOS yet.", k.noun())),
                    };
                    why.map(|w| (k, w))
                })
                .collect();
            let queue = Queue {
                record: record.to_string(),
                profile: Profile::for_board(board),
                refusals,
                shared: Arc::default(),
                steps: self.steps.clone(),
                scratch: self.scratch.clone(),
                commits: self.commits.0.clone(),
                adding: Arc::default(),
                waker: self.waker.clone(),
            };
            self.queues.insert(record.to_string(), queue);
        }
        &self.queues[record]
    }

    /// Why this device takes no media at all, or `None` when it takes some.
    pub fn refusal(board: &str, build: &str) -> Option<String> {
        let firmware = lighttouch_catalog::catalog::Catalog::get().find_build(board, build);
        let refusals: Vec<String> = ["Music", "Videos", "Photos"]
            .iter()
            .map(|d| match firmware {
                Some(f) => f.media_refusal(d),
                None => Some("Adding media isn't supported on this iOS yet.".into()),
            })
            .collect::<Option<Vec<_>>>()?;
        let version = firmware.map(|f| f.version.as_str()).unwrap_or_default();
        Some(if version.is_empty() {
            refusals.into_iter().next().unwrap_or_default()
        } else {
            format!("Adding music, videos and photos isn't supported on iOS {version} yet.")
        })
    }

    pub fn add(&mut self, record: &str, board: &str, build: &str, paths: &[PathBuf]) {
        self.queue(record, board, build).add(paths);
    }

    pub fn snapshot(&self, record: &str) -> Snapshot {
        self.queues.get(record).map(Queue::snapshot).unwrap_or_default()
    }

    pub fn cancel(&self, record: &str, id: u64) {
        if let Some(q) = self.queues.get(record) {
            q.cancel(id);
        }
    }

    pub fn retry(&self, record: &str, id: u64) {
        if let Some(q) = self.queues.get(record) {
            q.retry(id);
        }
    }

    pub fn clear_finished(&self, record: &str) {
        if let Some(q) = self.queues.get(record) {
            q.clear_finished();
        }
    }

    /// Whether iOS on this device is adding an item now (it shouldn't be stopped meanwhile).
    pub fn adding(&self, record: &str) -> bool {
        self.waiting.iter().any(|(r, _, _)| r == record)
    }

    /// `tick` for one device without a `Session` (the CLI's `run --import`): its link, `commit` to start each commit
    /// on its worker, and the worker's answers since the last call. The same queue and steps as the app's.
    pub fn drive(
        &mut self,
        record: &str,
        link: Option<Link>,
        commit: &mut dyn FnMut(bool, &str),
        answers: Vec<(String, Result<Committed, String>)>,
    ) {
        if let Some(queue) = self.queues.get(record) {
            queue.set_link(link.is_some(), link);
        }
        while let Ok(request) = self.commits.1.try_recv() {
            commit(request.photo, &request.id);
            self.waiting.push((request.record, request.id, request.reply));
        }
        for (id, result) in answers {
            if let Some(index) = self.waiting.iter().position(|(r, i, _)| r == record && *i == id) {
                let (_, _, reply) = self.waiting.remove(index);
                let _ = reply.send(result);
            }
        }
    }

    /// Once a frame: give each queue its device's link, hand new commits to the workers, and answer finished ones.
    /// `sessions` are the running devices (on screen and in the background).
    pub fn tick<'a>(&mut self, sessions: impl Iterator<Item = &'a mut crate::session::Session>, helpers: &Path) {
        let mut sessions: Vec<&mut crate::session::Session> = sessions.collect();
        for (record, queue) in &self.queues {
            let session = sessions.iter().find(|s| &s.record_id == record && s.phase.active() && !s.stopping());
            let link = session.and_then(|s| s.usb_socket.clone()).map(|socket| Link { socket });
            queue.set_link(session.is_some(), link);
        }
        while let Ok(request) = self.commits.1.try_recv() {
            match sessions.iter_mut().find(|s| s.record_id == request.record && s.phase.active() && !s.stopping()) {
                Some(session) => {
                    session.import_media(request.photo, &request.id, helpers);
                    self.waiting.push((request.record, request.id, request.reply));
                }
                None => {
                    let _ = request.reply.send(Err("The device stopped; start it and retry.".into()));
                }
            }
        }
        for session in sessions.iter_mut() {
            for (id, result) in std::mem::take(&mut session.media_results) {
                if let Some(index) = self.waiting.iter().position(|(r, i, _)| *r == session.record_id && *i == id) {
                    let (_, _, reply) = self.waiting.remove(index);
                    let _ = reply.send(result);
                }
            }
        }
        // A worker that went away answers nothing more.
        self.waiting.retain(|(record, _, reply)| {
            let alive = sessions.iter().any(|s| &s.record_id == record && s.phase.active());
            if !alive {
                let _ = reply.send(Err("The device stopped before iOS confirmed it; retry to check.".into()));
            }
            alive
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct Fake {
        staged: bool,
        fail_prepare: bool,
    }

    impl Steps for Fake {
        fn staging_id(
            &self,
            path: &Path,
            _: Profile,
            progress: &mut dyn FnMut(u64, u64) -> bool,
        ) -> Result<String, String> {
            progress(1, 1);
            Ok(media::uuid(&[path.to_string_lossy().len() as u8; 32]))
        }
        fn staged(&self, _: &Link, _: &str, _: bool) -> Result<bool, String> {
            Ok(self.staged)
        }
        fn prepare(
            &self,
            path: &Path,
            _: Profile,
            out: &Path,
            progress: &mut dyn FnMut(f32) -> bool,
        ) -> Result<Prepared, String> {
            progress(0.5);
            if self.fail_prepare {
                return Err("The file couldn't be read.".into());
            }
            let kind = media::kind_from_name(path).unwrap();
            std::fs::write(out.join("x"), b"x").unwrap();
            Ok(Prepared { kind, title: "Tone".into(), files: vec![(out.join("x"), "audio.m4a".into())] })
        }
        fn stage(
            &self,
            _: &Link,
            _: &str,
            _: &[(PathBuf, String)],
            progress: &mut dyn FnMut(u64, u64) -> bool,
        ) -> Result<(), String> {
            progress(5, 10);
            Ok(())
        }
    }

    fn setup(fake: Fake) -> (Imports, PathBuf) {
        let dir = std::env::temp_dir().join(format!("lt-media-queue-{}-{}", std::process::id(), rand_suffix()));
        std::fs::create_dir_all(dir.join("in/sub")).unwrap();
        for name in ["a.mp3", "b.txt", "sub/c.jpg", "sub/.hidden.mp3", "d.m4v"] {
            std::fs::write(dir.join("in").join(name), b"data").unwrap();
        }
        let imports = Imports::new(Arc::new(fake), dir.join("scratch"), Arc::new(|| {}));
        (imports, dir)
    }

    fn rand_suffix() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos() as u64
    }

    /// Run the model's side until the queue settles, answering commits as a worker would.
    fn settle(imports: &mut Imports, record: &str, answer: impl Fn(&str) -> Result<Committed, String>) {
        for _ in 0..500 {
            if let Some(q) = imports.queues.get(record) {
                q.set_link(true, Some(Link { socket: PathBuf::from("/nowhere") }));
            }
            while let Ok(request) = imports.commits.1.try_recv() {
                let _ = request.reply.send(answer(&request.id));
            }
            if !imports.snapshot(record).active() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("queue never settled: {:?}", imports.snapshot(record));
    }

    #[test]
    fn folders_are_searched_and_other_files_counted() {
        let (mut imports, dir) = setup(Fake { staged: false, fail_prepare: false });
        // The iPod touch 2G on 3.1.3 takes all three.
        imports.add("r", "n72ap", "7E18", &[dir.join("in")]);
        settle(&mut imports, "r", |_| Ok(Committed::Imported));
        let snap = imports.snapshot("r");
        assert_eq!(snap.skipped, 1, "b.txt");
        assert_eq!(snap.items.len(), 3, "a.mp3, d.m4v, sub/c.jpg; the hidden file is left out");
        assert!(snap.items.iter().all(|i| i.state == State::Done), "{snap:?}");
        assert!(snap.items.iter().any(|i| i.status == "Added to Photos"));
        assert!(snap.items.iter().any(|i| i.status == "Added to Music"));
    }

    #[test]
    fn already_staged_items_skip_the_conversion_and_report_duplicates() {
        let (mut imports, dir) = setup(Fake { staged: true, fail_prepare: true });
        imports.add("r", "n72ap", "7E18", &[dir.join("in/a.mp3")]);
        settle(&mut imports, "r", |_| Ok(Committed::Already));
        let snap = imports.snapshot("r");
        assert_eq!(snap.items[0].status, "Already in Music");
    }

    /// Counts the conversions running at once, and those of one staging ID.
    #[derive(Default)]
    struct Slow {
        now: Mutex<(usize, HashMap<String, usize>)>,
        most: Mutex<(usize, usize)>,
    }

    impl Steps for Slow {
        fn staging_id(&self, path: &Path, _: Profile, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<String, String> {
            // Files named "same*" have one content.
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            Ok(if name.starts_with("same") { "same".into() } else { name })
        }
        fn staged(&self, _: &Link, _: &str, _: bool) -> Result<bool, String> {
            Ok(false)
        }
        fn prepare(
            &self,
            path: &Path,
            _: Profile,
            out: &Path,
            _: &mut dyn FnMut(f32) -> bool,
        ) -> Result<Prepared, String> {
            let id = self.staging_id(path, Profile::Sd, &mut |_, _| true)?;
            {
                let mut now = self.now.lock().unwrap();
                now.0 += 1;
                *now.1.entry(id.clone()).or_default() += 1;
                let mut most = self.most.lock().unwrap();
                most.0 = most.0.max(now.0);
                most.1 = most.1.max(now.1[&id]);
            }
            std::thread::sleep(Duration::from_millis(40));
            {
                let mut now = self.now.lock().unwrap();
                now.0 -= 1;
                *now.1.get_mut(&id).unwrap() -= 1;
            }
            std::fs::write(out.join("x"), b"x").unwrap();
            Ok(Prepared { kind: Kind::Song, title: "Tone".into(), files: vec![(out.join("x"), "audio.m4a".into())] })
        }
        fn stage(
            &self,
            _: &Link,
            _: &str,
            _: &[(PathBuf, String)],
            _: &mut dyn FnMut(u64, u64) -> bool,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn items_overlap_up_to_the_limit_but_one_content_goes_once() {
        let slow = Arc::new(Slow::default());
        let dir = std::env::temp_dir().join(format!("lt-media-par-{}-{}", std::process::id(), rand_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for name in ["1.mp3", "2.mp3", "3.mp3", "4.mp3", "5.mp3", "6.mp3", "same-a.mp3", "same-b.mp3"] {
            std::fs::write(dir.join(name), b"data").unwrap();
            paths.push(dir.join(name));
        }
        let mut imports = Imports::new(slow.clone(), dir.join("scratch"), Arc::new(|| {}));
        imports.add("r", "n72ap", "7E18", &paths);
        settle(&mut imports, "r", |_| Ok(Committed::Imported));
        let snap = imports.snapshot("r");
        assert!(snap.items.iter().all(|i| i.state == State::Done), "{snap:?}");
        let most = *slow.most.lock().unwrap();
        assert!(most.0 > 1 && most.0 <= PARALLEL, "{most:?}");
        assert_eq!(most.1, 1, "one content is converted by one thread at a time");
        // The threads end once they find nothing left.
        let gone = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(5));
            imports.queues["r"].shared.0.lock().unwrap().workers == 0
        });
        assert!(gone);
    }

    #[test]
    fn failures_can_be_retried_but_refusals_cant() {
        let (mut imports, dir) = setup(Fake { staged: false, fail_prepare: true });
        imports.add("r", "n72ap", "7E18", &[dir.join("in/a.mp3")]);
        settle(&mut imports, "r", |_| Ok(Committed::Imported));
        let item = imports.snapshot("r").items[0].clone();
        assert_eq!(item.state, State::Failed);
        assert!(!item.final_failure);
        // The iPhone 5 on iOS 10.3.4 takes nothing.
        imports.add("p", "n42ap", "14G61", &[dir.join("in/a.mp3")]);
        let refused = imports.snapshot("p").items[0].clone();
        assert!(refused.final_failure && refused.status.contains("isn't supported on iOS 10.3.4"), "{refused:?}");
        assert!(Imports::refusal("n42ap", "14G61").is_some());
        assert!(Imports::refusal("n72ap", "7E18").is_none());
    }
}
