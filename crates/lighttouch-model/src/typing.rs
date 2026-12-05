//! Typing on the computer's keyboard into the iOS guest: which devices can take it and how, how keys become what
//! reaches iOS, and what a refusal means for the player. Two ways in (`Backend`):
//!
//! - **A USB keyboard** (the iPod touch 4G, iPhone 4 and iPad, whose engine boards run a USB host controller beside
//!   the device side): the engine plugs a USB HID keyboard into the guest, and keys go in as USB usages, so every app
//!   and field takes them as iOS takes a real keyboard's (arrows, Shift, Return, shortcuts), with its on-screen
//!   keyboard hidden meanwhile. Characters are mapped to the keys of the US layout iOS assumes, so the host's own
//!   layout, AltGr and dead keys don't matter for what ends up typed (see `usb_events`).
//! - **The guest tools** (the iPod touch 2G): `it_typein`, a library loaded into the app in front, inserts text into
//!   the field that has focus there. The core runs one guest request at a time, so the worker keeps a
//!   [`TypingQueue`] of what was typed and sends its next request whenever the guest agent is free.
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

/// How typed keys reach iOS on a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// A USB HID keyboard plugged into the guest's USB host port (`Command::Keyboard`, `Command::Keys`).
    UsbKeyboard,
    /// The guest tools' `it_typein` (`Command::Type`).
    GuestTools,
}

/// How a device with this board and build takes typing, or `None`: the iPod touch 4G, iPhone 4 and iPad (every iOS
/// they run) take a USB keyboard; the iPod touch 2G's guest package has it_typein (iPhone OS 2.x and 3.x). The other
/// boards have neither, so their keys stay shortcuts rather than being dropped.
pub fn backend(board: &str, build: &str) -> Option<Backend> {
    match board {
        "n81ap" | "n90ap" | "k48ap" => Some(Backend::UsbKeyboard),
        "n72ap" if matches!(build.chars().next(), Some('5' | '7')) => Some(Backend::GuestTools),
        _ => None,
    }
}

/// Whether a device can be typed into at all.
pub fn supported(board: &str, build: &str) -> bool {
    backend(board, build).is_some()
}

/// Why a device can't be typed into, for the badge's tooltip.
pub fn unsupported(board: &str) -> &'static str {
    match board {
        "n18ap" | "n88ap" => {
            "This device has no USB host port to plug a keyboard into, and its guest tools have no typing library, so \
             it can't take typing from this keyboard. Use its on-screen keyboard."
        }
        "n72ap" => {
            "Typing from this keyboard reaches this iPod touch 2G only on iPhone OS 2 and 3. Use its on-screen keyboard."
        }
        "n42ap" => {
            "This iPhone 5 has no USB port a keyboard can use here, and its iOS won't load the guest typing library. \
             Use its on-screen keyboard."
        }
        _ => "This device can't take typing from this keyboard yet. Use its on-screen keyboard.",
    }
}

/// One key, as the frontend saw it, in the order it was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedKey {
    Char(char),
    Backspace,
    Enter,
    /// A key that moves or edits rather than types, with Shift and Alt (Option) held or not. A USB keyboard only.
    Nav {
        key: Nav,
        shift: bool,
        alt: bool,
    },
    /// Cmd and a letter in iOS (select all, copy, cut, undo...), for a host Ctrl+letter. A USB keyboard only.
    Command(char),
}

/// Keys that move or edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Tab,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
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
            // it_typein takes text and Backspace only
            TypedKey::Nav { .. } | TypedKey::Command(_) => None,
        })
        .collect()
}

/// USB HID usages (page 7) of the keys used here.
mod usage {
    pub const A: u32 = 0x04;
    pub const ENTER: u32 = 0x28;
    pub const BACKSPACE: u32 = 0x2a;
    pub const TAB: u32 = 0x2b;
    pub const SPACE: u32 = 0x2c;
    pub const DELETE: u32 = 0x4c;
    pub const HOME: u32 = 0x4a;
    pub const PAGE_UP: u32 = 0x4b;
    pub const END: u32 = 0x4d;
    pub const PAGE_DOWN: u32 = 0x4e;
    pub const RIGHT: u32 = 0x4f;
    pub const LEFT: u32 = 0x50;
    pub const DOWN: u32 = 0x51;
    pub const UP: u32 = 0x52;
    pub const LEFT_SHIFT: u32 = 0xe1;
    pub const LEFT_ALT: u32 = 0xe2;
    pub const LEFT_GUI: u32 = 0xe3;
}

/// The key of a US keyboard that types `c`, and whether Shift is held for it.
fn us_key(c: char) -> Option<(u32, bool)> {
    let digit_row = |n: u32| 0x1e + n - 1; // 1..9; 0 is the one after 9
    Some(match c {
        'a'..='z' => (usage::A + (c as u32 - 'a' as u32), false),
        'A'..='Z' => (usage::A + (c as u32 - 'A' as u32), true),
        '1'..='9' => (digit_row(c as u32 - '0' as u32), false),
        '0' => (0x27, false),
        '!' => (0x1e, true),
        '@' => (0x1f, true),
        '#' => (0x20, true),
        '$' => (0x21, true),
        '%' => (0x22, true),
        '^' => (0x23, true),
        '&' => (0x24, true),
        '*' => (0x25, true),
        '(' => (0x26, true),
        ')' => (0x27, true),
        ' ' => (usage::SPACE, false),
        '-' => (0x2d, false),
        '_' => (0x2d, true),
        '=' => (0x2e, false),
        '+' => (0x2e, true),
        '[' => (0x2f, false),
        '{' => (0x2f, true),
        ']' => (0x30, false),
        '}' => (0x30, true),
        '\\' => (0x31, false),
        '|' => (0x31, true),
        ';' => (0x33, false),
        ':' => (0x33, true),
        '\'' => (0x34, false),
        '"' => (0x34, true),
        '`' => (0x35, false),
        '~' => (0x35, true),
        ',' => (0x36, false),
        '<' => (0x36, true),
        '.' => (0x37, false),
        '>' => (0x37, true),
        '/' => (0x38, false),
        '?' => (0x38, true),
        '\t' => (usage::TAB, false),
        _ => return None,
    })
}

/// The keys that type `c` on iOS's hardware keyboard with Option held, as on a Mac's US layout: (Shift, Option, usage)
/// steps. Accents are a dead key (Option+E acute, Option+` grave, Option+I circumflex, Option+U diaeresis, Option+N
/// tilde) and then the letter, with Shift for a capital; the rest are single Option or Option+Shift keys.
fn option_steps(c: char) -> Option<Vec<(bool, bool, u32)>> {
    // (character, dead key, base letter)
    const ACCENTED: &[(&str, char, &str)] = &[
        ("áéíóú", 'e', "aeiou"),
        ("ÁÉÍÓÚ", 'e', "AEIOU"),
        ("àèìòù", '`', "aeiou"),
        ("ÀÈÌÒÙ", '`', "AEIOU"),
        ("âêîôû", 'i', "aeiou"),
        ("ÂÊÎÔÛ", 'i', "AEIOU"),
        ("äëïöüÿ", 'u', "aeiouy"),
        ("ÄËÏÖÜŸ", 'u', "AEIOUY"),
        ("ãñõ", 'n', "ano"),
        ("ÃÑÕ", 'n', "ANO"),
    ];
    for (accented, dead, base) in ACCENTED {
        if let Some(i) = accented.chars().position(|a| a == c) {
            let (dead_usage, _) = us_key(*dead)?;
            let (base_usage, shift) = us_key(base.chars().nth(i)?)?;
            return Some(vec![(false, true, dead_usage), (shift, false, base_usage)]);
        }
    }
    // (character, Shift, the US key struck with Option)
    const DIRECT: &[(char, bool, char)] = &[
        ('å', false, 'a'),
        ('Å', true, 'a'),
        ('ç', false, 'c'),
        ('Ç', true, 'c'),
        ('ø', false, 'o'),
        ('Ø', true, 'o'),
        ('æ', false, '\''),
        ('Æ', true, '\''),
        ('œ', false, 'q'),
        ('Œ', true, 'q'),
        ('ß', false, 's'),
        ('µ', false, 'm'),
        ('€', true, '2'),
        ('£', false, '3'),
        ('¢', false, '4'),
        ('¥', false, 'y'),
        ('©', false, 'g'),
        ('®', false, 'r'),
        ('™', false, '2'),
        ('°', true, '8'),
        ('•', false, '8'),
        ('§', false, '6'),
        ('¶', false, '7'),
        ('¡', false, '1'),
        ('¿', true, '/'),
        ('±', true, '='),
        ('÷', false, '/'),
        ('…', false, ';'),
        ('–', false, '-'),
        ('—', true, '-'),
        ('‘', false, ']'),
        ('’', true, ']'),
        ('“', false, '['),
        ('”', true, '['),
        ('«', false, '\\'),
        ('»', true, '\\'),
    ];
    let &(_, shift, key) = DIRECT.iter().find(|(d, _, _)| *d == c)?;
    // the plain key of the symbol rows is what Option reaches ('2' is the digit, not '@')
    let (usage, _) = us_key(key)?;
    Some(vec![(shift, true, usage)])
}

/// A key pressed and let go, inside the modifiers asked for.
fn tap(events: &mut Vec<(u32, bool)>, modifiers: &[u32], key: u32) {
    events.extend(modifiers.iter().map(|m| (*m, true)));
    events.push((key, true));
    events.push((key, false));
    events.extend(modifiers.iter().rev().map(|m| (*m, false)));
}

/// What typing these keys on a USB keyboard presses and lets go, in order, and the characters that no key of the US
/// layout types.
///
/// Characters (what the host's layout, Shift, AltGr and dead keys produced) are typed by the US key that makes them,
/// not by the physical key that was pressed: iOS reads the keyboard as a US one, so sending key positions would turn
/// a German Z into a Y and an AltGr+Q into an Option+Q. A character the US layout hasn't got (é, €, 日本) can't be
/// typed this way and comes back in `missing`. Keys that aren't text (Backspace, Enter, the arrows) are pressed as
/// they are, with Shift and Alt as held.
pub struct UsbTyping {
    pub events: Vec<(u32, bool)>,
    pub missing: Vec<char>,
}

pub fn usb_events(keys: &[TypedKey]) -> UsbTyping {
    let mut typing = UsbTyping { events: Vec::new(), missing: Vec::new() };
    for key in keys {
        let events = &mut typing.events;
        match *key {
            TypedKey::Char(c) if c.is_control() => {}
            TypedKey::Char(c) => match us_key(c) {
                Some((usage, true)) => tap(events, &[usage::LEFT_SHIFT], usage),
                Some((usage, false)) => tap(events, &[], usage),
                None => match option_steps(c) {
                    Some(steps) => {
                        for (shift, alt, key) in steps {
                            let held: Vec<u32> = [(alt, usage::LEFT_ALT), (shift, usage::LEFT_SHIFT)]
                                .iter()
                                .filter(|(on, _)| *on)
                                .map(|(_, m)| *m)
                                .collect();
                            tap(events, &held, key);
                        }
                    }
                    None => typing.missing.push(c),
                },
            },
            TypedKey::Backspace => tap(events, &[], usage::BACKSPACE),
            TypedKey::Enter => tap(events, &[], usage::ENTER),
            TypedKey::Nav { key, shift, alt } => {
                let usage = match key {
                    Nav::Tab => usage::TAB,
                    Nav::Delete => usage::DELETE,
                    Nav::Home => usage::HOME,
                    Nav::End => usage::END,
                    Nav::PageUp => usage::PAGE_UP,
                    Nav::PageDown => usage::PAGE_DOWN,
                    Nav::Left => usage::LEFT,
                    Nav::Right => usage::RIGHT,
                    Nav::Up => usage::UP,
                    Nav::Down => usage::DOWN,
                };
                let mut held = Vec::new();
                if shift {
                    held.push(usage::LEFT_SHIFT);
                }
                if alt {
                    held.push(usage::LEFT_ALT);
                }
                tap(events, &held, usage);
            }
            TypedKey::Command(c) if c.is_ascii_lowercase() => {
                tap(events, &[usage::LEFT_GUI], usage::A + (c as u32 - 'a' as u32))
            }
            TypedKey::Command(_) => {}
        }
    }
    typing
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
    /// `LT_GUEST_BACKSPACE`, this many times over (more than one only where the guest tools take a count).
    Backspace(u32),
}

impl Request {
    pub fn operation(&self) -> u32 {
        match self {
            Self::Insert(_) => sys::LT_GUEST_TYPE_TEXT,
            Self::Backspace(_) => sys::LT_GUEST_BACKSPACE,
        }
    }

    pub fn argument(&self) -> String {
        match self {
            Self::Insert(text) => text.clone(),
            Self::Backspace(1) => String::new(),
            Self::Backspace(count) => count.to_string(),
        }
    }
}

/// Typed text waiting for the guest agent, in order. Whatever piles up while a request is under way goes out together
/// in the next one, so fast typing (one keystroke per command) doesn't fall behind.
#[derive(Debug, Default)]
pub struct TypingQueue {
    text: VecDeque<char>,
    counts: bool,
}

/// The guest tools that take a count with Backspace: the package serial of the engine change that added it (54 while
/// provisional: it follows the reconciled serial, or a newer package from elsewhere without it would get counts and
/// delete one character per burst) and later, of the package a device runs. A device on
/// an older package deletes one character per request, so the queue sends them one at a time.
pub const BACKSPACE_COUNT_SERIAL: i64 = 54;

/// The most Backspaces one request carries.
const MAX_COUNT: u32 = 1000;

impl TypingQueue {
    /// A queue for guest tools of this package serial (`None`: unknown, assumed old).
    pub fn for_serial(serial: Option<i64>) -> Self {
        Self { text: VecDeque::new(), counts: serial.is_some_and(|s| s >= BACKSPACE_COUNT_SERIAL) }
    }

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
            let mut count = 0;
            while self.text.front() == Some(&BACKSPACE) && (count == 0 || (self.counts && count < MAX_COUNT)) {
                self.text.pop_front();
                count += 1;
            }
            return Some(Request::Backspace(count));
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
        // The guest's own timeout (Darwin 60), or the engine's, in its host's errno (Linux 110, Windows 138).
        60 | 110 | 138 => {
            "The typing library in iOS didn't answer. Update the device's guest tools or prepare it again.".into()
        }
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
        let mut queue = TypingQueue::for_serial(Some(48));
        queue.push("ab\u{8}\u{8}cd\n");
        assert_eq!(
            drain(&mut queue),
            vec![
                Request::Insert("ab".into()),
                Request::Backspace(1),
                Request::Backspace(1),
                Request::Insert("cd\n".into())
            ]
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn newer_guest_tools_take_a_count() {
        let mut queue = TypingQueue::for_serial(Some(54));
        queue.push("ab\u{8}\u{8}\u{8}c");
        let requests = drain(&mut queue);
        assert_eq!(requests, vec![Request::Insert("ab".into()), Request::Backspace(3), Request::Insert("c".into())]);
        assert_eq!(requests[1].argument(), "3");
        assert_eq!(Request::Backspace(1).argument(), "");
        queue.push(&"\u{8}".repeat(2500));
        assert_eq!(
            drain(&mut queue),
            vec![Request::Backspace(1000), Request::Backspace(1000), Request::Backspace(500)]
        );
    }

    #[test]
    fn long_text_is_chunked_on_character_boundaries() {
        let mut queue = TypingQueue::for_serial(None);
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
    fn boards_pick_their_way_in() {
        assert_eq!(backend("n72ap", "7E18"), Some(Backend::GuestTools));
        assert_eq!(backend("n72ap", "5F136"), Some(Backend::GuestTools));
        assert_eq!(backend("n72ap", "8C148"), None);
        assert_eq!(backend("n81ap", "10B500"), Some(Backend::UsbKeyboard));
        assert_eq!(backend("n90ap", "11D257"), Some(Backend::UsbKeyboard));
        assert_eq!(backend("k48ap", "9B206"), Some(Backend::UsbKeyboard));
        assert_eq!(backend("n18ap", "8C148"), None);
        assert_eq!(backend("n88ap", "9B206"), None);
        assert_eq!(backend("n42ap", "14G61"), None);
    }

    fn pressed(typing: &UsbTyping) -> Vec<(u32, bool)> {
        typing.events.clone()
    }

    #[test]
    fn characters_are_typed_by_the_us_key_that_makes_them() {
        // Shift+A, then "@" (Shift+2), then Return
        let typing = usb_events(&[TypedKey::Char('A'), TypedKey::Char('@'), TypedKey::Enter]);
        assert_eq!(
            pressed(&typing),
            vec![
                (0xe1, true),
                (0x04, true),
                (0x04, false),
                (0xe1, false),
                (0xe1, true),
                (0x1f, true),
                (0x1f, false),
                (0xe1, false),
                (0x28, true),
                (0x28, false),
            ]
        );
        assert!(typing.missing.is_empty());
    }

    #[test]
    fn what_no_layer_of_the_us_keyboard_types_is_reported_not_guessed() {
        let typing = usb_events(&[TypedKey::Char('日'), TypedKey::Char('a'), TypedKey::Char('Ж')]);
        assert_eq!(typing.missing, vec!['日', 'Ж']);
        assert_eq!(pressed(&typing), vec![(0x04, true), (0x04, false)]);
    }

    #[test]
    fn accents_and_symbols_use_the_option_layer() {
        // é: Option+E, then E; É: Option+E, then Shift+E
        let typing = usb_events(&[TypedKey::Char('é'), TypedKey::Char('É')]);
        assert_eq!(
            pressed(&typing),
            vec![
                (0xe2, true),
                (0x08, true),
                (0x08, false),
                (0xe2, false),
                (0x08, true),
                (0x08, false),
                (0xe2, true),
                (0x08, true),
                (0x08, false),
                (0xe2, false),
                (0xe1, true),
                (0x08, true),
                (0x08, false),
                (0xe1, false),
            ]
        );
        // €: Option+Shift+2
        let euro = usb_events(&[TypedKey::Char('€')]);
        assert_eq!(
            pressed(&euro),
            vec![(0xe2, true), (0xe1, true), (0x1f, true), (0x1f, false), (0xe1, false), (0xe2, false)]
        );
        assert!(typing.missing.is_empty() && euro.missing.is_empty());
        // the Latin-1 letters and symbols that are listed all resolve
        for c in "áéíóúàèìòùâêîôûäëïöüÿãñõåçøæœßÁÉÍÓÚÀÈÌÒÙÂÊÎÔÛÄËÏÖÜŸÃÑÕÅÇØÆŒµ€£¢¥©®™°•§¶¡¿±÷…–—‘’“”«»".chars()
        {
            assert!(option_steps(c).is_some(), "{c}");
        }
    }

    #[test]
    fn navigation_and_commands_hold_their_modifiers() {
        let typing = usb_events(&[
            TypedKey::Nav { key: Nav::Left, shift: true, alt: true },
            TypedKey::Command('a'),
            TypedKey::Backspace,
        ]);
        assert_eq!(
            pressed(&typing),
            vec![
                (0xe1, true),
                (0xe2, true),
                (0x50, true),
                (0x50, false),
                (0xe2, false),
                (0xe1, false),
                (0xe3, true),
                (0x04, true),
                (0x04, false),
                (0xe3, false),
                (0x2a, true),
                (0x2a, false),
            ]
        );
    }

    #[test]
    fn every_printable_ascii_character_has_a_us_key() {
        for c in (0x20u8..0x7f).map(char::from) {
            assert!(us_key(c).is_some(), "{c:?}");
        }
    }
}
