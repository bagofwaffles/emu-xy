//! The window's keys by name. The key map (`crate::keymap`), its files (`--config`, the key
//! editor's `keymap.txt`) and the hotkeys name host keys as minifb, the window's first library,
//! named its `Key` variants (`Key1`, `NumPad1`, `LeftShift`, `Apostrophe`, ...), so existing
//! map files keep working. This module turns a winit physical key (the key's place on the
//! keyboard, whatever the layout) into that name.
//!
//! The window reads winit's raw key events rather than egui's: egui folds the keypad's digits
//! into the digit row's (`Numpad1` and `Digit1` are both `Num1`) and has no key for a Shift,
//! Control or Alt key alone, and the default map puts the encoder clicks on the keypad and
//! SHIFT on both Shift keys (`docs/frontend.md`, "Default host layout").

use winit::keyboard::{KeyCode, PhysicalKey};

/// The minifb name of a physical key, or `None` for one the map has no name for.
pub fn name_of(key: PhysicalKey) -> Option<&'static str> {
    let PhysicalKey::Code(k) = key else {
        return None;
    };
    name_of_code(k)
}

/// [`name_of`] for a known key code.
pub fn name_of_code(k: KeyCode) -> Option<&'static str> {
    use KeyCode as C;
    Some(match k {
        C::Digit0 => "Key0",
        C::Digit1 => "Key1",
        C::Digit2 => "Key2",
        C::Digit3 => "Key3",
        C::Digit4 => "Key4",
        C::Digit5 => "Key5",
        C::Digit6 => "Key6",
        C::Digit7 => "Key7",
        C::Digit8 => "Key8",
        C::Digit9 => "Key9",
        C::KeyA => "A",
        C::KeyB => "B",
        C::KeyC => "C",
        C::KeyD => "D",
        C::KeyE => "E",
        C::KeyF => "F",
        C::KeyG => "G",
        C::KeyH => "H",
        C::KeyI => "I",
        C::KeyJ => "J",
        C::KeyK => "K",
        C::KeyL => "L",
        C::KeyM => "M",
        C::KeyN => "N",
        C::KeyO => "O",
        C::KeyP => "P",
        C::KeyQ => "Q",
        C::KeyR => "R",
        C::KeyS => "S",
        C::KeyT => "T",
        C::KeyU => "U",
        C::KeyV => "V",
        C::KeyW => "W",
        C::KeyX => "X",
        C::KeyY => "Y",
        C::KeyZ => "Z",
        C::F1 => "F1",
        C::F2 => "F2",
        C::F3 => "F3",
        C::F4 => "F4",
        C::F5 => "F5",
        C::F6 => "F6",
        C::F7 => "F7",
        C::F8 => "F8",
        C::F9 => "F9",
        C::F10 => "F10",
        C::F11 => "F11",
        C::F12 => "F12",
        C::F13 => "F13",
        C::F14 => "F14",
        C::F15 => "F15",
        C::ArrowDown => "Down",
        C::ArrowLeft => "Left",
        C::ArrowRight => "Right",
        C::ArrowUp => "Up",
        C::Quote => "Apostrophe",
        C::Backquote => "Backquote",
        C::Backslash | C::IntlBackslash => "Backslash",
        C::Comma => "Comma",
        C::Equal => "Equal",
        C::BracketLeft => "LeftBracket",
        C::Minus => "Minus",
        C::Period => "Period",
        C::BracketRight => "RightBracket",
        C::Semicolon => "Semicolon",
        C::Slash => "Slash",
        C::Backspace => "Backspace",
        C::Delete => "Delete",
        C::End => "End",
        C::Enter => "Enter",
        C::Escape => "Escape",
        C::Home => "Home",
        C::Insert => "Insert",
        C::ContextMenu => "Menu",
        C::PageDown => "PageDown",
        C::PageUp => "PageUp",
        C::Pause => "Pause",
        C::Space => "Space",
        C::Tab => "Tab",
        C::NumLock => "NumLock",
        C::CapsLock => "CapsLock",
        C::ScrollLock => "ScrollLock",
        C::ShiftLeft => "LeftShift",
        C::ShiftRight => "RightShift",
        C::ControlLeft => "LeftCtrl",
        C::ControlRight => "RightCtrl",
        C::Numpad0 => "NumPad0",
        C::Numpad1 => "NumPad1",
        C::Numpad2 => "NumPad2",
        C::Numpad3 => "NumPad3",
        C::Numpad4 => "NumPad4",
        C::Numpad5 => "NumPad5",
        C::Numpad6 => "NumPad6",
        C::Numpad7 => "NumPad7",
        C::Numpad8 => "NumPad8",
        C::Numpad9 => "NumPad9",
        C::NumpadDecimal => "NumPadDot",
        C::NumpadDivide => "NumPadSlash",
        C::NumpadMultiply => "NumPadAsterisk",
        C::NumpadSubtract => "NumPadMinus",
        C::NumpadAdd => "NumPadPlus",
        C::NumpadEnter => "NumPadEnter",
        C::AltLeft => "LeftAlt",
        C::AltRight => "RightAlt",
        C::SuperLeft => "LeftSuper",
        C::SuperRight => "RightSuper",
        _ => return None,
    })
}

/// A key as the window took it from winit: its name, down or up, an auto-repeat, and the
/// modifiers held then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawKey {
    pub name: &'static str,
    pub down: bool,
    pub repeat: bool,
    /// The Control key (not Command on macOS: the hotkeys are Ctrl+, as before).
    pub ctrl: bool,
    pub shift: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_map_and_the_hotkeys_have_their_keys() {
        // every host key the built-in map binds has a winit key that names it
        let mut all = Vec::new();
        for &code in ALL {
            if let Some(n) = name_of_code(code) {
                all.push(n);
            }
        }
        let map = crate::keymap::KeyMap::default_map();
        for name in map.host.keys() {
            assert!(all.contains(&name.as_str()), "{name} has no winit key");
        }
        // the keypad is its own, and both Shifts
        assert_eq!(name_of_code(KeyCode::Numpad1), Some("NumPad1"));
        assert_eq!(name_of_code(KeyCode::Digit1), Some("Key1"));
        assert_eq!(name_of_code(KeyCode::ShiftRight), Some("RightShift"));
        // names are unique
        let mut sorted = all.clone();
        sorted.sort_unstable();
        sorted.dedup();
        // Backslash and IntlBackslash share a name on purpose
        assert_eq!(sorted.len(), all.len() - 1);
    }

    const ALL: &[KeyCode] = &{
        use KeyCode as C;
        [
            C::Digit0,
            C::Digit1,
            C::Digit2,
            C::Digit3,
            C::Digit4,
            C::Digit5,
            C::Digit6,
            C::Digit7,
            C::Digit8,
            C::Digit9,
            C::KeyA,
            C::KeyB,
            C::KeyC,
            C::KeyD,
            C::KeyE,
            C::KeyF,
            C::KeyG,
            C::KeyH,
            C::KeyI,
            C::KeyJ,
            C::KeyK,
            C::KeyL,
            C::KeyM,
            C::KeyN,
            C::KeyO,
            C::KeyP,
            C::KeyQ,
            C::KeyR,
            C::KeyS,
            C::KeyT,
            C::KeyU,
            C::KeyV,
            C::KeyW,
            C::KeyX,
            C::KeyY,
            C::KeyZ,
            C::F1,
            C::F2,
            C::F3,
            C::F4,
            C::F5,
            C::F6,
            C::F7,
            C::F8,
            C::F9,
            C::F10,
            C::F11,
            C::F12,
            C::F13,
            C::F14,
            C::F15,
            C::ArrowDown,
            C::ArrowLeft,
            C::ArrowRight,
            C::ArrowUp,
            C::Quote,
            C::Backquote,
            C::Backslash,
            C::IntlBackslash,
            C::Comma,
            C::Equal,
            C::BracketLeft,
            C::Minus,
            C::Period,
            C::BracketRight,
            C::Semicolon,
            C::Slash,
            C::Backspace,
            C::Delete,
            C::End,
            C::Enter,
            C::Escape,
            C::Home,
            C::Insert,
            C::ContextMenu,
            C::PageDown,
            C::PageUp,
            C::Pause,
            C::Space,
            C::Tab,
            C::NumLock,
            C::CapsLock,
            C::ScrollLock,
            C::ShiftLeft,
            C::ShiftRight,
            C::ControlLeft,
            C::ControlRight,
            C::Numpad0,
            C::Numpad1,
            C::Numpad2,
            C::Numpad3,
            C::Numpad4,
            C::Numpad5,
            C::Numpad6,
            C::Numpad7,
            C::Numpad8,
            C::Numpad9,
            C::NumpadDecimal,
            C::NumpadDivide,
            C::NumpadMultiply,
            C::NumpadSubtract,
            C::NumpadAdd,
            C::NumpadEnter,
            C::AltLeft,
            C::AltRight,
            C::SuperLeft,
            C::SuperRight,
            C::Fn,
            C::FnLock,
            C::PrintScreen,
            C::Help,
            C::Convert,
            C::NonConvert,
            C::Lang1,
            C::Lang2,
            C::Lang3,
            C::Lang4,
            C::Lang5,
            C::KanaMode,
        ]
    };
}
