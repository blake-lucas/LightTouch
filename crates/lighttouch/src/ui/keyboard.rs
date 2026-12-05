//! The keyboard's two roles on the device page: typing into iOS, or the device shortcuts (H, P, volume, tilt and a
//! controller layout's keys). Which one is on, the dock's Keyboard button that shows and switches it, what egui's
//! events type, and the notes on the screen when the mode changes or typed text is refused.
use super::{App, icons, widgets};
use eframe::egui::{self, Rect, Ui};
use lighttouch_model::Model;
use lighttouch_model::typing::{self, KeyboardMode, TypedKey};
use std::time::Instant;

/// What the keyboard does now, and why when that isn't what Settings says.
pub struct Role {
    pub mode: KeyboardMode,
    /// Set when `mode` is Shortcuts although Typing is chosen.
    pub because: Option<&'static str>,
}

/// The keyboard's role for the device on screen: the chosen mode, except that Typing gives way to the shortcuts
/// where the device can't be typed into (so H and P still work) and while the active controller layout binds keys
/// (they'd be dead otherwise).
pub fn role(model: &Model) -> Role {
    let chosen = model.settings.keyboard_mode;
    if chosen == KeyboardMode::Shortcuts {
        return Role { mode: KeyboardMode::Shortcuts, because: None };
    }
    if !model.typing_available() {
        return Role { mode: KeyboardMode::Shortcuts, because: Some(typing::UNSUPPORTED) };
    }
    if !super::controller::bound_keys(model).is_empty() || model.gamepads.mouse_look() {
        return Role {
            mode: KeyboardMode::Shortcuts,
            because: Some("The controller layout in use takes the keys and the mouse. Turn the layout off to type."),
        };
    }
    Role { mode: KeyboardMode::Typing, because: None }
}

/// Keys type into iOS now.
pub fn typing_now(model: &Model) -> bool {
    role(model).mode == KeyboardMode::Typing
}

/// What the events typed, in order: the characters (Shift and AltGr already applied by the platform), Backspace
/// (repeating while held) and Enter, and pasted text. Ctrl and Alt chords are shortcuts, not typing.
pub fn typed(events: &[egui::Event]) -> Vec<TypedKey> {
    let mut keys = Vec::new();
    for event in events {
        match event {
            egui::Event::Text(text) => keys.extend(text.chars().map(TypedKey::Char)),
            egui::Event::Paste(text) => keys.extend(text.chars().filter_map(|c| match c {
                '\n' => Some(TypedKey::Enter),
                '\r' | '\t' => None,
                c => Some(TypedKey::Char(c)),
            })),
            egui::Event::Key { key, pressed: true, modifiers, .. }
                if !modifiers.ctrl && !modifiers.command && !modifiers.alt =>
            {
                match key {
                    egui::Key::Backspace => keys.push(TypedKey::Backspace),
                    egui::Key::Enter => keys.push(TypedKey::Enter),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    keys
}

/// The modifier that makes a key a device shortcut while keys type: the Control key on every platform (a Mac's Cmd+H
/// is Hide, taken before the app sees it).
pub const MODIFIER: &str = "Ctrl";

/// F2: from typing to the shortcuts and back, where the device can be typed into.
pub fn toggle(app: &mut App) {
    if !app.model.typing_available() {
        return;
    }
    app.model.toggle_keyboard_mode();
    app.guest.mode_changed_at = Some(Instant::now());
}

/// The dock's Keyboard button: shows the mode and switches it.
pub fn dock_button(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    let role = role(&app.model);
    let typing = role.mode == KeyboardMode::Typing;
    let available = app.model.typing_available();
    let r = widgets::dock_button(ui, &p, icons::KEYBOARD, role.mode.label(), available, typing.then_some(p.primary));
    let tip = match (typing, available) {
        (true, _) => format!(
            "What you type goes into the text field that has focus in iOS. The device shortcuts take {MODIFIER}: \
             {MODIFIER}+H Home, {MODIFIER}+P Sleep/Wake. Click or press F2 for the shortcuts."
        ),
        (false, true) => match role.because {
            Some(reason) => reason.to_string(),
            None => "The keys are the device shortcuts: H Home, P Sleep/Wake, + and - volume, the arrows tilt. Click \
                     or press F2 to type into iOS."
                .to_string(),
        },
        (false, false) => typing::UNSUPPORTED.to_string(),
    };
    if r.on_hover_text(tip).clicked() {
        toggle(app);
    }
}

/// The notes over the screen: the mode after F2 or a click, and why typed text was refused.
#[derive(Default)]
pub struct Notes {
    refused: Option<(String, Instant)>,
}

impl Notes {
    pub fn show(&mut self, ui: &Ui, screen: Rect, model: &Model, mode_changed_at: Option<Instant>) {
        if let Some(at) = mode_changed_at {
            let role = role(model);
            let text = match role.mode {
                KeyboardMode::Typing => format!("Typing · the shortcuts take {MODIFIER} now ({MODIFIER}+H is Home)"),
                KeyboardMode::Shortcuts => "Shortcuts · F2 types into iOS again".to_string(),
            };
            super::guest::hint_at(ui, egui::pos2(screen.center().x, screen.top() + 22.0), at, &text);
        }
        let problem = model.session.as_ref().and_then(|s| s.typing_problem.clone());
        match problem {
            Some(text) if self.refused.as_ref().is_none_or(|(shown, _)| *shown != text) => {
                self.refused = Some((text, Instant::now()));
            }
            None => self.refused = None,
            _ => {}
        }
        if let Some((text, since)) = &self.refused {
            // The shortcuts are a key press away when what was meant was Home, not text.
            let text = if typing_now(model) { format!("{text} F2 switches to the shortcuts.") } else { text.clone() };
            super::guest::hint_at(ui, egui::pos2(screen.center().x, screen.bottom() - 28.0), *since, &text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers};

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    #[test]
    fn typing_keeps_the_order_of_events() {
        let events = [
            Event::Text("a@".into()),
            key(Key::Backspace, Modifiers::NONE),
            Event::Text("é".into()),
            key(Key::Enter, Modifiers::SHIFT),
            key(Key::Backspace, Modifiers::CTRL),
            key(Key::H, Modifiers::NONE),
            Event::Key {
                key: Key::Backspace,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
        ];
        assert_eq!(
            typed(&events),
            vec![TypedKey::Char('a'), TypedKey::Char('@'), TypedKey::Backspace, TypedKey::Char('é'), TypedKey::Enter]
        );
    }

    #[test]
    fn pasted_lines_are_enters() {
        assert_eq!(
            typed(&[Event::Paste("a\r\nb\tc".into())]),
            vec![TypedKey::Char('a'), TypedKey::Enter, TypedKey::Char('b'), TypedKey::Char('c')]
        );
    }
}
