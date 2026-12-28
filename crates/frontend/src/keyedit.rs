//! The window's key editor (`docs/frontend.md`, "The key editor"): with it on, a click on a key,
//! knob or the volume of the face (or an entry of the panel's list) selects what to bind, and
//! the next computer key pressed is bound to it ([`KeyMap::assign`]); Escape cancels. The
//! keyboard reaches nothing else while it is on. What it changes is saved to the per-user map
//! file ([`crate::keymap::user_map_path`]) by the window.
//!
//! Also here: when the window sends its volume to a new boot ([`VolumeSync`]).

use images::Model;

use crate::face::Target;
use crate::keymap::{host_title, keys, Action, Bind, KeyMap};
use crate::runner::Status;

/// The editor's state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyEditor {
    /// The unit whose keys it edits.
    pub model: Model,
    /// The editor is on: the keyboard and face clicks are the editor's.
    pub on: bool,
    /// What the next computer key is bound to.
    pub selected: Option<Bind>,
    /// What the last action did, for the panel.
    pub note: String,
}

/// What a computer key did in the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    /// The map changed (save it).
    Changed,
    /// Nothing to do (no selection), or a cancel.
    Nothing,
}

/// What a computer key did.
fn describe(a: &Action, model: Model) -> String {
    match Bind::of(a) {
        Some(b) => b.title(model),
        None => format!("{a:?}"),
    }
}

/// The host keys' names, each once.
fn titles<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for n in names {
        let l = host_title(n);
        if !v.contains(&l) {
            v.push(l);
        }
    }
    v
}

impl KeyEditor {
    /// Turn the editor on or off; off drops the selection.
    pub fn set_on(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.selected = None;
        }
        self.note.clear();
    }

    /// Select `b`.
    pub fn select(&mut self, b: Bind) {
        self.selected = Some(b);
        self.note.clear();
    }

    /// What a click on the face's `t` selects: a key, an encoder's click (its knob), the volume
    /// up.
    pub fn target_bind(&self, t: Target) -> Bind {
        match t {
            Target::Key(k) => Bind::Key(k),
            Target::Encoder(n) => Bind::Key(keys(self.model).encoder_key(n)),
            Target::Volume => Bind::Volume { up: true },
        }
    }

    /// The face part to highlight for the selection (a key or knob index, or
    /// [`crate::platform::LEDS`] for the volume).
    pub fn highlight(&self) -> Option<usize> {
        match self.selected? {
            Bind::Key(k) => Some(usize::from(k)),
            Bind::Encoder { index, .. } => Some(usize::from(keys(self.model).encoder_key(index))),
            Bind::Volume { .. } => Some(crate::platform::LEDS),
            // the TX-6 shows it itself (`crate::gui::unit_view`)
            Bind::Fader { .. } => None,
        }
    }

    /// A computer key (minifb name) pressed while the editor is on.
    pub fn key(&mut self, map: &mut KeyMap, name: &str) -> KeyOutcome {
        if name == "Escape" {
            self.selected = None;
            self.note.clear();
            return KeyOutcome::Nothing;
        }
        let Some(b) = self.selected.take() else {
            self.note = format!(
                "{} is not set: click what it is for first",
                host_title(name)
            );
            return KeyOutcome::Nothing;
        };
        let a = map.assign(b, name);
        let mut note = format!("{} now has {}", b.title(self.model), host_title(name));
        if let Some(was) = a.was.filter(|w| *w != b.action()) {
            note.push_str(&format!(" (it was {})", describe(&was, self.model)));
        }
        let gone = titles(a.unbound.iter().filter(|n| *n != name));
        if !gone.is_empty() {
            note.push_str(&format!(", {} does nothing", gone.join(" and ")));
        }
        self.note = note + ".";
        KeyOutcome::Changed
    }

    /// Unbind the selection's keys.
    pub fn clear(&mut self, map: &mut KeyMap) -> KeyOutcome {
        let Some(b) = self.selected else {
            self.note = "Click what to clear first".into();
            return KeyOutcome::Nothing;
        };
        let gone = map.clear(b);
        self.note = if gone.is_empty() {
            format!("{} has no key.", b.title(self.model))
        } else {
            format!(
                "{} has no key now, {} does nothing.",
                b.title(self.model),
                titles(gone.iter()).join(" and ")
            )
        };
        KeyOutcome::Changed
    }

    /// Back to the built-in map.
    pub fn reset(&mut self, map: &mut KeyMap) -> KeyOutcome {
        *map = KeyMap::default_map(self.model);
        self.selected = None;
        self.note = "Every key is as it was built in.".into();
        KeyOutcome::Changed
    }

    /// The Keys tab: what is selected, what the last action did, and everything a computer key
    /// can be set for (as [`Bind::all`]) with its keys (`saved`: where the map is kept).
    pub fn view(&self, map: &KeyMap, saved: &str) -> KeysView {
        let entry = |b: Bind| {
            let keys = titles(map.bound(b).iter());
            KeyEntry {
                name: b.title(self.model),
                keys: if keys.is_empty() {
                    "–".into()
                } else {
                    keys.join(", ")
                },
                selected: self.selected == Some(b),
            }
        };
        let mut below = vec![format!("Saved in {saved}")];
        if map.wheel_encoder != 0 && self.model.on_the_board() {
            below.push(format!(
                "The mouse wheel turns encoder {}",
                map.wheel_encoder
            ));
        }
        KeysView {
            selected: self.selected.map(|b| b.title(self.model)),
            note: self.note.clone(),
            entries: Bind::all(self.model).into_iter().map(entry).collect(),
            below,
        }
    }
}

/// What the Keys tab shows ([`KeyEditor::view`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeysView {
    /// What the next computer key is set for.
    pub selected: Option<String>,
    /// What the last action did.
    pub note: String,
    pub entries: Vec<KeyEntry>,
    pub below: Vec<String>,
}

/// Something a computer key can be set for, and the keys it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyEntry {
    pub name: String,
    pub keys: String,
    pub selected: bool,
}

/// When the window sends its volume ([`crate::keymap::Mapper::volume_input`]) to the guest:
/// once each boot, when its guest time reaches the fast start's mark (`[os] fast_start_ms`,
/// the OS at its main screen and listening), so that a boot from reset that writes the
/// fast-start file is untouched until the file is written, and a fast start (which begins at
/// the mark) gets it at once. A boot is told by guest time going back (a restart, a reload, a
/// snapshot load or a rewind sends it again; an emulator process started again begins at 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeSync {
    /// The guest time to wait for, ns.
    pub mark_ns: u64,
    due: bool,
    last_ns: u64,
}

impl VolumeSync {
    /// Due at the first boot's `mark_ns`.
    pub fn new(mark_ns: u64) -> VolumeSync {
        VolumeSync {
            mark_ns,
            due: true,
            last_ns: 0,
        }
    }

    /// With the emulator's latest status: whether to send the volume now.
    pub fn update(&mut self, s: &Status) -> bool {
        if s.platform.is_empty() || s.stopped.is_some() {
            return false;
        }
        if s.guest_ns < self.last_ns {
            self.due = true;
        }
        self.last_ns = s.guest_ns;
        if self.due && s.guest_ns >= self.mark_ns {
            self.due = false;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{KEY_F3, KEY_SHIFT};

    #[test]
    fn the_editor_binds_the_next_key_and_escape_cancels() {
        let mut m = KeyMap::default_map(Model::OpXy);
        let mut e = KeyEditor::default();
        e.set_on(true);
        // nothing selected: a key does nothing to the map
        assert_eq!(e.key(&mut m, "Z"), KeyOutcome::Nothing);
        assert_eq!(m, KeyMap::default_map(Model::OpXy));
        // select PLAY on the face, press Escape: cancelled
        e.select(Bind::Key(0x33));
        assert_eq!(e.highlight(), Some(0x33));
        assert_eq!(e.key(&mut m, "Escape"), KeyOutcome::Nothing);
        assert_eq!(e.selected, None);
        assert_eq!(m, KeyMap::default_map(Model::OpXy));
        // select PLAY, press Z: Z is PLAY, F3 has no key, Space is unbound
        e.select(Bind::Key(0x33));
        assert_eq!(e.key(&mut m, "Z"), KeyOutcome::Changed);
        assert_eq!(m.host["Z"], Action::Key(0x33));
        assert!(m.bound(Bind::Key(KEY_F3)).is_empty());
        assert_eq!(e.note, "Play now has Z (it was F3), Space does nothing.");
        assert_eq!(e.selected, None);
        // a knob selects its click, the volume its up direction
        assert_eq!(e.target_bind(Target::Encoder(2)), Bind::Key(0x0b));
        assert_eq!(e.target_bind(Target::Key(0x33)), Bind::Key(0x33));
        assert_eq!(e.target_bind(Target::Volume), Bind::Volume { up: true });
        e.select(Bind::Volume { up: true });
        assert_eq!(e.highlight(), Some(crate::platform::LEDS));
        e.key(&mut m, "Escape");
        // clear and reset
        e.select(Bind::Key(KEY_SHIFT));
        assert_eq!(e.clear(&mut m), KeyOutcome::Changed);
        assert!(m.bound(Bind::Key(KEY_SHIFT)).is_empty());
        assert_eq!(e.note, "Shift has no key now, Shift does nothing.");
        e.reset(&mut m);
        assert_eq!(m, KeyMap::default_map(Model::OpXy));
        e.set_on(false);
        assert_eq!(e.selected, None);
    }

    #[test]
    fn the_list_is_every_bindable_thing() {
        let m = KeyMap::default_map(Model::OpXy);
        let mut e = KeyEditor::default();
        e.set_on(true);
        e.select(Bind::Key(0x0e));
        for model in Model::ALL {
            e.model = model;
            let v = e.view(&KeyMap::default_map(model), "/x/keymap.txt");
            let all = Bind::all(model);
            assert_eq!(v.entries.len(), all.len());
            // a name of its own for each
            let mut names: Vec<&str> = v.entries.iter().map(|e| e.name.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), all.len(), "{names:?}");
        }
        e.model = Model::OpXy;
        let v = e.view(&m, "/x/keymap.txt");
        let lit: Vec<&KeyEntry> = v.entries.iter().filter(|e| e.selected).collect();
        assert_eq!((lit.len(), lit[0].name.as_str()), (1, "Sound 1"));
        assert_eq!(lit[0].keys, "1");
        assert_eq!(v.selected.as_deref(), Some("Sound 1"));
        assert_eq!(v.below[0], "Saved in /x/keymap.txt");
    }

    fn status(platform: &str, guest_ns: u64) -> Status {
        Status {
            platform: platform.into(),
            guest_ns,
            ..Status::default()
        }
    }

    #[test]
    fn the_volume_goes_to_each_boot_at_the_mark() {
        let mark = 3_600_000_000;
        let mut v = VolumeSync::new(mark);
        // nothing before the emulator says what it is, nothing before the mark
        assert!(!v.update(&status("", 0)));
        assert!(!v.update(&status("OS BOARD", 1_000_000_000)));
        assert!(!v.update(&status("OS BOARD", 3_599_000_000)));
        // a boot from reset: at the mark, once
        assert!(v.update(&status("OS BOARD", 3_601_000_000)));
        assert!(!v.update(&status("OS BOARD", 5_000_000_000)));
        // a restart that fast-starts: it begins at the mark, so at once
        assert!(v.update(&status("OS BOARD (FAST START)", 3_600_000_000)));
        assert!(!v.update(&status("OS BOARD (FAST START)", 3_700_000_000)));
        // a restart from power-on (the bootloader): at the mark again
        assert!(!v.update(&status("OS BOARD", 2_000_000)));
        assert!(v.update(&status("OS BOARD", 3_600_000_000)));
        // a stopped emulator gets nothing
        let mut s = status("OS BOARD", 0);
        s.stopped = Some("ended".into());
        assert!(!v.update(&s));
        // the fake platform: mark 0, at once
        let mut f = VolumeSync::new(0);
        assert!(f.update(&status("FAKE", 0)));
        assert!(!f.update(&status("FAKE", 16_000_000)));
    }
}
