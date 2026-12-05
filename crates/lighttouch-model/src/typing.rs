//! Typing on the computer's keyboard into the iOS guest: which devices can take it, how keys become the guest
//! tools' two operations (insert text, delete one character), and what a refusal means for the player.
//!
//! The guest side is `it_typein`, a library the guest tools load into the app in front; it inserts into the text
//! field that has focus there (the iPod touch 2G today; docs/DESKTOP.md lists the rest). The core runs one guest
//! request at a time, so the worker keeps a [`TypingQueue`] of what was typed, in order, and sends its next request
//! whenever the guest agent is free.
use lighttouch_core::sys;
use std::collections::VecDeque;

/// What the keyboard does while a device is on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardMode {
    /// What you type goes into the text field that has focus in iOS; the device shortcuts take Ctrl.
    #[default]
    Typing,
    /// Keys are shortcuts: H Home, P Sleep/Wake, + and - volume, the arrows tilt, and the keys of a controller layout.
    Shortcuts,
}

impl KeyboardMode {
    pub const ALL: [KeyboardMode; 2] = [KeyboardMode::Typing, KeyboardMode::Shortcuts];

    pub fn label(self) -> &'static str {
        match self {
            Self::Typing => "Typing",
            Self::Shortcuts => "Shortcuts",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Typing => Self::Shortcuts,
            Self::Shortcuts => Self::Typing,
        }
    }
}

/// Whether the guest tools of a device with this board and build type into it: it_typein is in the iPod touch 2G's
/// guest package (iPhone OS 2.x and 3.x). The other boards have no such library yet, so their keys stay shortcuts
/// rather than being dropped.
pub fn supported(board: &str, build: &str) -> bool {
    board == "n72ap" && matches!(build.chars().next(), Some('5' | '7'))
}

/// Why a device can't be typed into, for the badge's tooltip.
pub const UNSUPPORTED: &str = "Typing from this keyboard works on the iPod touch 2G so far; this device's guest tools \
                               can't insert text yet. Use its on-screen keyboard.";

/// One key, as the frontend saw it, in the order it was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedKey {
    Char(char),
    Backspace,
    Enter,
}

/// The worker's text for these keys: `\u{8}` for a Backspace, `\n` for Enter, the characters as typed (Shift and
/// AltGr already applied by the platform). Control characters are dropped: Ctrl+H and the like arrive as characters
/// on some platforms.
pub fn encode(keys: &[TypedKey]) -> String {
    keys.iter()
        .filter_map(|key| match *key {
            TypedKey::Char(c) if c.is_control() || c == '\u{7f}' => None,
            TypedKey::Char(c) => Some(c),
            TypedKey::Backspace => Some(BACKSPACE),
            TypedKey::Enter => Some('\n'),
        })
        .collect()
}

/// A Backspace in the text of a typing command.
pub const BACKSPACE: char = '\u{8}';

/// The most bytes one insert request carries: the core takes under 4096 for the whole argument.
const CHUNK: usize = 2000;

/// What to ask the guest agent next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// `LT_GUEST_TYPE_TEXT` with this text.
    Insert(String),
    /// `LT_GUEST_BACKSPACE`.
    Backspace,
}

impl Request {
    pub fn operation(&self) -> u32 {
        match self {
            Self::Insert(_) => sys::LT_GUEST_TYPE_TEXT,
            Self::Backspace => sys::LT_GUEST_BACKSPACE,
        }
    }

    pub fn argument(&self) -> &str {
        match self {
            Self::Insert(text) => text,
            Self::Backspace => "",
        }
    }
}

/// Typed text waiting for the guest agent, in order. Whatever piles up while a request is under way goes out together
/// in the next one, so fast typing (one keystroke per command) doesn't fall behind.
#[derive(Debug, Default)]
pub struct TypingQueue {
    text: VecDeque<char>,
}

impl TypingQueue {
    pub fn push(&mut self, text: &str) {
        self.text.extend(text.chars());
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Drop everything waiting (after a refusal: the rest was typed for a field that isn't there).
    pub fn clear(&mut self) {
        self.text.clear();
    }

    /// The next request: a run of characters up to a Backspace (never splitting a character), or the Backspace.
    pub fn next(&mut self) -> Option<Request> {
        if self.text.front() == Some(&BACKSPACE) {
            self.text.pop_front();
            return Some(Request::Backspace);
        }
        let mut run = String::new();
        while let Some(&c) = self.text.front() {
            if c == BACKSPACE || run.len() + c.len_utf8() > CHUNK {
                break;
            }
            run.push(c);
            self.text.pop_front();
        }
        (!run.is_empty()).then_some(Request::Insert(run))
    }
}

/// What a refused typing request means for the player. The guest reports Darwin errno values; `state` is the core's
/// result (3 rejected, 5 timed out).
pub fn problem(state: u32, status: i32) -> String {
    if state == 5 {
        return "iOS didn't answer in time. Try again.".into();
    }
    match -status {
        13 => "iOS is locked. Unlock it first.".into(),
        19 => "No text field has focus. Tap one in iOS first.".into(),
        35 => "The app in front isn't ready for input yet. Try again.".into(),
        3 => "No app is in front.".into(),
        78 => "The text field that has focus doesn't take typed text.".into(),
        60 => "The guest tools' typing library didn't answer. Prepare the device again to add it.".into(),
        _ => format!("The guest tools couldn't type (status {status})."),
    }
}

/// The note for a request the core wouldn't take.
pub const NOT_RUNNING: &str = "The guest tools aren't running yet.";

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(queue: &mut TypingQueue) -> Vec<Request> {
        std::iter::from_fn(|| queue.next()).collect()
    }

    #[test]
    fn keys_become_text_in_order() {
        let keys = [
            TypedKey::Char('H'),
            TypedKey::Char('i'),
            TypedKey::Backspace,
            TypedKey::Char('\u{8}'),
            TypedKey::Char('\u{7f}'),
            TypedKey::Char('\u{3}'),
            TypedKey::Char('@'),
            TypedKey::Enter,
            TypedKey::Char('é'),
        ];
        assert_eq!(encode(&keys), "Hi\u{8}@\né");
    }

    #[test]
    fn runs_and_backspaces_keep_their_order() {
        let mut queue = TypingQueue::default();
        queue.push("ab\u{8}\u{8}cd\n");
        assert_eq!(
            drain(&mut queue),
            vec![Request::Insert("ab".into()), Request::Backspace, Request::Backspace, Request::Insert("cd\n".into())]
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn long_text_is_chunked_on_character_boundaries() {
        let mut queue = TypingQueue::default();
        let text = "é".repeat(3000);
        queue.push(&text);
        let requests = drain(&mut queue);
        assert!(requests.len() > 1);
        let mut rebuilt = String::new();
        for request in &requests {
            let Request::Insert(part) = request else { panic!("insert only") };
            assert!(part.len() <= CHUNK);
            rebuilt += part;
        }
        assert_eq!(rebuilt, text);
    }

    #[test]
    fn refusals_have_reasons() {
        assert!(problem(3, -13).contains("locked"));
        assert!(problem(3, -19).contains("text field"));
        assert!(problem(5, 0).contains("in time"));
        assert!(problem(3, -999).contains("999"));
    }

    #[test]
    fn only_the_ipod_2g_has_the_typing_library() {
        assert!(supported("n72ap", "7E18"));
        assert!(supported("n72ap", "5F136"));
        assert!(!supported("n72ap", "8C148"));
        assert!(!supported("n81ap", "10B500"));
        assert!(!supported("n42ap", "14G61"));
    }
}
