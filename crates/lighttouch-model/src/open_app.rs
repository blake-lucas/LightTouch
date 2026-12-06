//! The Tools view's Open: ask SpringBoard, through the guest agent's `launch`, to open an app or bring it to the
//! front, and say why when it doesn't. Run where the guest agent is (the desktop's worker); Android's `OpenApp.kt`
//! does the same steps. The agent takes one request at a time, so Open waits its turn behind network setup, imports
//! or a question about the app in front, and every request is polled to its end so the slot is free again after.
use crate::network::GuestAgent;
use lighttouch_core::sys;

/// How long Open waits for the guest agent to be free, and how long SpringBoard may take to answer (iOS 10 on the
/// iPhone 5 answers only once the app is up, 5 s on a desktop).
const ADMISSION_MS: u64 = 5_000;
const LAUNCH_MS: u32 = 20_000;

/// How long Open keeps asking while SpringBoard is still bringing another app in (its error 6).
const SETTLE_MS: u64 = 4_000;

/// Open `bundle_id` in iOS; `Err` is a short sentence for the player.
pub fn open(agent: &dyn GuestAgent, bundle_id: &str) -> Result<(), String> {
    let settle = agent.now_ms() + SETTLE_MS;
    loop {
        let (state, status, output) = launch(agent, bundle_id)?;
        // SpringBoard turns a launch away with 6 while the previous one is still on its way in (an Open right after
        // another): a refusal, so asking again is safe.
        if (state, status) == (3, 6) && agent.now_ms() < settle {
            agent.sleep_ms(300);
            continue;
        }
        return problem(state, status, &output).map_or(Ok(()), Err);
    }
}

/// One `launch` request, admitted when the agent is free and polled to its end: (core state, agent status, output).
fn launch(agent: &dyn GuestAgent, bundle_id: &str) -> Result<(u32, i32, String), String> {
    let deadline = agent.now_ms() + ADMISSION_MS;
    let id = loop {
        if !agent.active() {
            return Err("The device stopped.".into());
        }
        match agent.request(sys::LT_GUEST_LAUNCH_APP, bundle_id, LAUNCH_MS) {
            Ok(id) if id != 0 => break id,
            Err(e) if (e.is(sys::LT_BUSY) || e.is(sys::LT_AGAIN)) && agent.now_ms() < deadline => {}
            Err(e) if e.is(sys::LT_AGAIN) => {
                return Err("The guest tools aren't running yet. Try again once iOS is up.".into());
            }
            Err(e) if e.is(sys::LT_BUSY) => return Err("The guest tools are busy. Try again in a moment.".into()),
            Err(e) => return Err(e.to_string()),
            Ok(_) => return Err("The guest tools didn't take the request.".into()),
        }
        agent.sleep_ms(100);
    };
    let result = loop {
        if !agent.active() {
            break Err("The device stopped.".into());
        }
        match agent.poll(id) {
            Ok((1, _, _)) => agent.sleep_ms(100),
            Ok(done) => break Ok(done),
            Err(e) => break Err(e.to_string()),
        }
    };
    agent.cancel(id);
    result
}

/// Why a finished `launch` (core state, agent status, its output) didn't open the app, or `None` when it did.
pub fn problem(state: u32, status: i32, output: &str) -> Option<String> {
    // The agent's own explanation (SpringBoard's reason, from guest tools that send one) is its last line.
    let said = output.trim().lines().last().map(str::trim).filter(|l| !l.is_empty());
    match (state, status) {
        (2, 0) => None,
        (5, _) => Some("iOS didn't answer in time. Try again.".into()),
        (4, _) => Some("Open was cancelled.".into()),
        _ if said.is_some() => Some(format!("iOS didn't open it: {}.", said.unwrap().trim_end_matches('.'))),
        // Darwin errno from the agent.
        (_, -13) => Some("iOS is locked. Unlock it first.".into()),
        (_, -60) => Some("SpringBoard didn't answer. Try again.".into()),
        (_, -78) => Some("This iOS version's guest tools can't open apps.".into()),
        (_, s) if s < 0 => Some(format!("The guest tools couldn't ask SpringBoard (error {}).", -s)),
        // SpringBoard's own launch errors, the same from iOS 3.1 to 10.3: 3 while the device is locked, 7 for an app
        // it doesn't have (removed since the list was read), 6 while another launch is still under way.
        (_, 3) => Some("iOS is locked. Unlock it first.".into()),
        (_, 7) => Some("iOS doesn't have that app any more. Refresh the list.".into()),
        (_, 6) => Some("iOS is still opening another app. Try again.".into()),
        (_, s) => Some(format!("SpringBoard didn't open it (error {s}).")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        busy: RefCell<u32>,
        polls: RefCell<Vec<(u32, i32, String)>>,
        cancelled: RefCell<Vec<u64>>,
        clock: RefCell<u64>,
        refusal: i32,
    }

    impl Fake {
        fn new(busy: u32, polls: Vec<(u32, i32, &str)>) -> Self {
            Fake {
                busy: RefCell::new(busy),
                polls: RefCell::new(polls.into_iter().map(|(a, b, c)| (a, b, c.to_string())).rev().collect()),
                cancelled: RefCell::default(),
                clock: RefCell::new(0),
                refusal: sys::LT_BUSY,
            }
        }
    }

    impl GuestAgent for Fake {
        fn request(&self, operation: u32, argument: &str, _timeout_ms: u32) -> lighttouch_core::Result<u64> {
            assert_eq!((operation, argument), (sys::LT_GUEST_LAUNCH_APP, "com.apple.mobilenotes"));
            let mut busy = self.busy.borrow_mut();
            if *busy > 0 {
                *busy -= 1;
                return Err(lighttouch_core::Error::new(self.refusal, "busy"));
            }
            Ok(7)
        }
        fn poll(&self, _id: u64) -> lighttouch_core::Result<(u32, i32, String)> {
            Ok(self.polls.borrow_mut().pop().unwrap_or((1, 0, String::new())))
        }
        fn cancel(&self, id: u64) {
            self.cancelled.borrow_mut().push(id);
        }
        fn active(&self) -> bool {
            true
        }
        fn now_ms(&self) -> u64 {
            *self.clock.borrow()
        }
        fn sleep_ms(&self, ms: u64) {
            *self.clock.borrow_mut() += ms;
        }
    }

    #[test]
    fn waits_its_turn_then_polls_to_the_end() {
        let agent = Fake::new(3, vec![(1, 0, ""), (1, 0, ""), (2, 0, "")]);
        assert_eq!(open(&agent, "com.apple.mobilenotes"), Ok(()));
        assert_eq!(*agent.cancelled.borrow(), vec![7], "the finished request is let go of");
    }

    #[test]
    fn asks_again_while_another_app_is_still_coming_in() {
        let agent = Fake::new(0, vec![(3, 6, ""), (3, 6, ""), (2, 0, "")]);
        assert_eq!(open(&agent, "com.apple.mobilenotes"), Ok(()));
        assert_eq!(agent.cancelled.borrow().len(), 3, "each refused request is let go of");
        let stuck = Fake::new(0, vec![(3, 6, ""); 40]);
        assert!(open(&stuck, "com.apple.mobilenotes").unwrap_err().contains("still opening"));
    }

    #[test]
    fn says_why_when_the_agent_stays_busy_or_absent() {
        let busy = Fake::new(u32::MAX, vec![]);
        assert!(open(&busy, "com.apple.mobilenotes").unwrap_err().contains("busy"));
        let absent = Fake { refusal: sys::LT_AGAIN, ..Fake::new(u32::MAX, vec![]) };
        assert!(open(&absent, "com.apple.mobilenotes").unwrap_err().contains("aren't running"));
    }

    #[test]
    fn reports_springboard_and_agent_refusals() {
        assert!(open(&Fake::new(0, vec![(3, 3, "")]), "com.apple.mobilenotes").unwrap_err().contains("locked"));
        assert!(problem(3, 7, "").unwrap().contains("doesn't have"));
        let refused = Fake::new(0, vec![(3, 9, "")]);
        assert_eq!(open(&refused, "com.apple.mobilenotes").unwrap_err(), "SpringBoard didn't open it (error 9).");
        let explained = Fake::new(0, vec![(3, 9, "Application not found\n")]);
        assert_eq!(
            open(&explained, "com.apple.mobilenotes").unwrap_err(),
            "iOS didn't open it: Application not found."
        );
        assert!(problem(5, 0, "").unwrap().contains("in time"));
        assert!(problem(3, -13, "").unwrap().contains("locked"));
        assert_eq!(problem(2, 0, ""), None);
    }
}
