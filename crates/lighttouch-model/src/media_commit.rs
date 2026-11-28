//! The last step of a media import, run where the guest agent is (the desktop's worker): put the bundled `itmedia`
//! and `itphoto` into the guest once per session, make the staging folder mobile's, and run the helper on the
//! staged item. The helpers decide; their output ends in "imported" or "already-imported" when the item is in the
//! library. Only typed operations reach the guest (`LT_GUEST_MEDIA_*`): a staging ID, never a path.
use crate::network::GuestAgent;
use lighttouch_core::network::base64;
use lighttouch_core::sys;
use std::path::Path;

/// What a commit ended with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Committed {
    Imported,
    /// The library had it already (the same item imported before).
    Already,
}

/// The helpers this session has put into the guest (/tmp goes at every boot).
#[derive(Debug, Default)]
pub struct Helpers {
    music: bool,
    photo: bool,
}

/// How long a helper may run: the agent's own limit. iOS 3.1 on the iPhone 3GS and iPod touch 3G waits up to 30 s
/// for Music to let go of its library first.
const RUN_MS: u32 = 65_000;

/// Run one typed operation to its end, waiting while the agent is busy with another (network setup, the app's own
/// requests) for up to `admission_ms`.
fn operation(agent: &dyn GuestAgent, operation: u32, argument: &str, admission_ms: u64) -> Result<String, String> {
    let deadline = agent.now_ms() + admission_ms;
    let id = loop {
        if !agent.active() {
            return Err("The device stopped.".into());
        }
        match agent.request(operation, argument, RUN_MS) {
            Ok(id) if id != 0 => break id,
            Err(e) if (e.is(sys::LT_BUSY) || e.is(sys::LT_AGAIN)) && agent.now_ms() < deadline => {}
            Err(e) if e.is(sys::LT_BUSY) || e.is(sys::LT_AGAIN) => {
                return Err("The device's guest tools aren't answering. Restart the device and try again.".into());
            }
            Err(e) => return Err(e.to_string()),
            Ok(_) => return Err("The guest tools didn't accept the request.".into()),
        }
        agent.sleep_ms(100);
    };
    let result = loop {
        if !agent.active() {
            break Err("The device stopped.".into());
        }
        let (state, status, output) = match agent.poll(id) {
            Ok(r) => r,
            Err(e) => break Err(e.to_string()),
        };
        match state {
            1 => agent.sleep_ms(100),
            2 if status == 0 => break Ok(output),
            // The helper's own reason is its last line ("itmedia: …").
            2 | 3 if !output.trim().is_empty() => {
                break Err(output.trim().lines().last().unwrap_or_default().to_string());
            }
            5 => break Err("The device took too long to answer; its result isn't known.".into()),
            _ => break Err(format!("The guest tools refused the step ({status}).")),
        }
    };
    agent.cancel(id);
    result
}

/// Put a helper into the guest in 2 KiB chunks the agent assembles and renames into place.
fn put_helper(agent: &dyn GuestAgent, binary: &[u8], chunk_operation: u32) -> Result<(), String> {
    let mut offset = 0;
    while offset < binary.len() {
        let end = (offset + 2048).min(binary.len());
        let last = if end == binary.len() { 1 } else { 0 };
        let argument = format!("{offset} {last} {}", base64(&binary[offset..end]));
        operation(agent, chunk_operation, &argument, 30_000)?;
        offset = end;
    }
    Ok(())
}

/// Add the item staged as `LightTouch/<id>/` to the library: `photo` to Saved Photos, else to Music or Videos.
pub fn commit(
    agent: &dyn GuestAgent,
    helpers_dir: &Path,
    photo: bool,
    id: &str,
    helpers: &mut Helpers,
) -> Result<Committed, String> {
    let (name, chunk) = if photo {
        ("itphoto", sys::LT_GUEST_MEDIA_ITPHOTO_CHUNK)
    } else {
        ("itmedia", sys::LT_GUEST_MEDIA_ITMEDIA_CHUNK)
    };
    let pushed = if photo { &mut helpers.photo } else { &mut helpers.music };
    if !*pushed {
        let binary = std::fs::read(helpers_dir.join(name))
            .map_err(|_| format!("This build doesn't include the guest media helper ({name})."))?;
        if binary.is_empty() || binary.len() > 1 << 20 {
            return Err(format!("The bundled media helper {name} is invalid."));
        }
        // The agent may still be starting on a fresh boot.
        operation(agent, sys::LT_GUEST_PING, "", 120_000)?;
        put_helper(agent, &binary, chunk)?;
        *pushed = true;
    }
    operation(agent, sys::LT_GUEST_MEDIA_OWNER, "", 30_000)?;
    operation(agent, sys::LT_GUEST_MEDIA_OWNER, id, 30_000)?;
    let kind = if photo { "photo" } else { "music" };
    let output = match operation(agent, sys::LT_GUEST_MEDIA_IMPORT, &format!("{kind} {id}"), 30_000) {
        // itphoto reached this only past a receipt saying the photo was saved, but on iOS 4 its asset lookup never
        // answers: the photo was imported before.
        Err(e) if photo && e.contains("cannot inspect the saved photo") => return Ok(Committed::Already),
        other => other?,
    };
    let last = output.trim_end().lines().last().unwrap_or_default().trim();
    match last {
        "imported" => Ok(Committed::Imported),
        "already-imported" => Ok(Committed::Already),
        _ if photo => Err("Photos didn't confirm the import. Check Saved Photos before importing it again.".into()),
        _ => Err("The music library didn't confirm the import.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        requests: RefCell<Vec<(u32, String)>>,
        busy: RefCell<u32>,
        output: String,
    }

    impl GuestAgent for Fake {
        fn request(&self, operation: u32, argument: &str, _timeout_ms: u32) -> lighttouch_core::Result<u64> {
            let mut busy = self.busy.borrow_mut();
            if *busy > 0 {
                *busy -= 1;
                return Err(lighttouch_core::Error::new(sys::LT_BUSY, "busy"));
            }
            self.requests.borrow_mut().push((operation, argument.to_string()));
            Ok(self.requests.borrow().len() as u64)
        }
        fn poll(&self, _id: u64) -> lighttouch_core::Result<(u32, i32, String)> {
            let last = self.requests.borrow().last().map(|r| r.0);
            Ok((2, 0, if last == Some(sys::LT_GUEST_MEDIA_IMPORT) { self.output.clone() } else { String::new() }))
        }
        fn cancel(&self, _id: u64) {}
        fn active(&self) -> bool {
            true
        }
        fn now_ms(&self) -> u64 {
            0
        }
        fn sleep_ms(&self, _ms: u64) {}
    }

    fn helpers_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lt-media-commit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("itmedia"), vec![7u8; 5000]).unwrap();
        std::fs::write(dir.join("itphoto"), vec![9u8; 100]).unwrap();
        dir
    }

    #[test]
    fn puts_the_helper_once_then_runs_it() {
        let agent = Fake { requests: RefCell::default(), busy: RefCell::new(2), output: "notes\nimported\n".into() };
        let dir = helpers_dir();
        let mut helpers = Helpers::default();
        let id = "0123abcd-0000-4000-8000-00000000beef";
        assert_eq!(commit(&agent, &dir, false, id, &mut helpers), Ok(Committed::Imported));
        let ops: Vec<u32> = agent.requests.borrow().iter().map(|r| r.0).collect();
        // ping, three chunks of 2048, 2048 and 904 bytes, the two owners, the run.
        assert_eq!(ops[0], sys::LT_GUEST_PING);
        assert_eq!(ops.iter().filter(|o| **o == sys::LT_GUEST_MEDIA_ITMEDIA_CHUNK).count(), 3);
        assert!(agent.requests.borrow()[3].1.starts_with("4096 1 "));
        assert_eq!(agent.requests.borrow().last().unwrap().1, format!("music {id}"));
        agent.requests.borrow_mut().clear();
        assert_eq!(commit(&agent, &dir, false, id, &mut helpers), Ok(Committed::Imported));
        assert_eq!(agent.requests.borrow().len(), 3, "no second upload");
    }

    #[test]
    fn reads_the_verdict_from_the_last_line() {
        let dir = helpers_dir();
        let id = "0123abcd-0000-4000-8000-00000000beef";
        let already = Fake { requests: RefCell::default(), busy: RefCell::new(0), output: "already-imported\n".into() };
        assert_eq!(commit(&already, &dir, true, id, &mut Helpers::default()), Ok(Committed::Already));
        let silent = Fake { requests: RefCell::default(), busy: RefCell::new(0), output: "done\n".into() };
        assert!(commit(&silent, &dir, true, id, &mut Helpers::default()).unwrap_err().contains("Saved Photos"));
    }
}
