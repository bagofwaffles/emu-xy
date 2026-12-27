//! The computer's keyboard while the file browser has it. The window maps the computer's keys to
//! the unit's (`docs/frontend.md`, "Keys"), so a name typed here would play notes there: while
//! [`super::StorageView::has_keys`] says so, a key goes to egui and to nothing else.
//!
//! The window sees each key twice: from winit ([`takes`]: the key is the browser's, not the
//! unit's) and from egui ([`passes`]: the event may reach egui's widgets).

use eframe::egui;

/// The letters the browser takes with Ctrl held where Ctrl is the shortcut key (not on macOS,
/// where Cmd is and every Ctrl key stays the window's hotkey): select all, copy, paste, cut (in
/// a name) and find.
const WITH_CTRL: [&str; 5] = ["A", "C", "V", "X", "F"];

/// Whether the key `name` (`crate::hostkeys`) pressed with these modifiers is the browser's,
/// when it has the keyboard. The window's other hotkeys keep working.
pub fn takes(has_keys: bool, name: &str, ctrl: bool, shift: bool, mac: bool) -> bool {
    has_keys && (!ctrl || (!mac && !shift && WITH_CTRL.contains(&name)))
}

/// Whether egui gets this event while the browser has the keyboard: what [`takes`] takes, but
/// not Tab, which would walk egui's focus over the window's buttons.
pub fn passes(e: &egui::Event, mac: bool) -> bool {
    match e {
        egui::Event::Key { key, modifiers, .. } => {
            *key != egui::Key::Tab && {
                let name = key.name();
                takes(true, name, modifiers.ctrl, modifiers.shift, mac)
            }
        }
        _ => true,
    }
}

/// Watches the browser take the keyboard.
#[derive(Clone, Copy, Debug, Default)]
pub struct Watch(bool);

impl Watch {
    /// Once when the browser has just taken the keyboard: the keys the unit holds are let go
    /// then, their releases being the browser's from now on.
    pub fn just_taken(&mut self, has_keys: bool) -> bool {
        let was = std::mem::replace(&mut self.0, has_keys);
        has_keys && !was
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::KeyMap;
    use crate::ui::{hotkey_with, route_key, KeyRoute};

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// Every key of the default map: the unit's until the browser has the keyboard, then never,
    /// then the unit's again.
    #[test]
    fn no_key_of_the_map_reaches_the_unit_while_the_browser_has_the_keyboard() {
        let names: Vec<String> = KeyMap::default_map(images::Model::OpXy)
            .host
            .into_keys()
            .collect();
        assert!(names.len() > 20, "{names:?}");
        for mac in [true, false] {
            for name in &names {
                for shift in [false, true] {
                    let unit = |has| {
                        !takes(has, name, false, shift, mac)
                            && route_key(name, false, shift, false, false) == KeyRoute::Device
                    };
                    assert!(unit(false), "{name}: the unit's before");
                    assert!(!unit(true), "{name}: not while typing here");
                    assert!(unit(false), "{name}: the unit's after");
                }
            }
        }
    }

    /// The window's Ctrl hotkeys stay the window's, but for the browser's own shortcuts where
    /// Ctrl is the shortcut key.
    #[test]
    fn the_hotkeys_keep_working() {
        for name in ["H", "K", "D", "S", "Q", "Space", "Z", "V"] {
            assert!(hotkey_with(name, false).is_some(), "{name} is a hotkey");
            assert!(!takes(true, name, true, false, true), "macOS: {name}");
        }
        for name in ["H", "K", "D", "S", "Q", "Space", "Z"] {
            assert!(!takes(true, name, true, false, false), "{name}");
        }
        for name in WITH_CTRL {
            assert!(takes(true, name, true, false, false), "{name}");
            assert!(!takes(true, name, true, true, false), "{name} with Shift");
            assert!(!takes(false, name, true, false, false), "{name} unfocused");
        }
    }

    #[test]
    fn egui_gets_what_the_browser_takes() {
        use egui::{Key, Modifiers};
        for mac in [true, false] {
            for k in [Key::A, Key::Enter, Key::Escape, Key::ArrowDown, Key::F2] {
                assert!(passes(&key(k, Modifiers::NONE), mac), "{k:?}");
            }
            assert!(!passes(&key(Key::Tab, Modifiers::NONE), mac));
            assert!(passes(&egui::Event::Text("a".into()), mac));
            assert!(!passes(&key(Key::S, Modifiers::CTRL), mac), "a hotkey");
            assert_eq!(passes(&key(Key::A, Modifiers::CTRL), mac), !mac);
            assert!(passes(&key(Key::A, Modifiers::MAC_CMD), mac));
        }
    }

    #[test]
    fn the_units_held_keys_go_once_when_the_browser_takes_over() {
        let mut w = Watch::default();
        let seen = [false, true, true, false, true].map(|h| w.just_taken(h));
        assert_eq!(seen, [false, true, false, false, true]);
    }
}
