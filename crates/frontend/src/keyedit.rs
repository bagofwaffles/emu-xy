//! The window's key editor (`docs/frontend.md`, "The key editor"): with it on, a click on a key,
//! knob or the volume of the face (or an entry of the panel's list) selects what to bind, and
//! the next computer key pressed is bound to it ([`KeyMap::assign`]); Escape cancels. The
//! keyboard reaches nothing else while it is on. What it changes is saved to the per-user map
//! file ([`crate::keymap::user_map_path`]) by the window.
//!
//! Also here: when the window sends its volume to a new boot ([`VolumeSync`]).

use images::Model;

use crate::face::Target;
use crate::keymap::{host_label, keys, Action, Bind, KeyMap};
use crate::runner::Status;
use crate::ui::{Button, PanelButton, Row, Section};

/// The key list's columns in the panel.
pub const LIST_COLUMNS: usize = 3;
/// The key list's section title (a click in it selects an entry).
pub const LIST_TITLE: &str = "Key map";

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

/// A host key's description for the panel: its label and what it did.
fn describe(a: &Action, model: Model) -> String {
    match Bind::of(a) {
        Some(b) => b.label(model),
        None => format!("{a:?}"),
    }
}

/// The host keys' labels, each once.
fn labels<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for n in names {
        let l = host_label(n);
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
        self.note = if on {
            if self.model.on_the_board() {
                "click a key, knob or the volume (or an entry below), then press a computer key"
            } else {
                "click a button, a fader or the encoder (or an entry below), then press a computer key"
            }
            .into()
        } else {
            String::new()
        };
    }

    /// Select `b`.
    pub fn select(&mut self, b: Bind) {
        self.selected = Some(b);
        self.note = format!(
            "{}: press a computer key (Escape cancels)",
            b.label(self.model)
        );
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
            if let Some(b) = self.selected.take() {
                self.note = format!("{}: cancelled", b.label(self.model));
            }
            return KeyOutcome::Nothing;
        }
        let Some(b) = self.selected.take() else {
            self.note = format!("{}: select a key first", host_label(name));
            return KeyOutcome::Nothing;
        };
        let a = map.assign(b, name);
        let mut note = format!("{} = {}", b.label(self.model), host_label(name));
        if let Some(was) = a.was.filter(|w| *w != b.action()) {
            note.push_str(&format!(
                " ({} was {})",
                host_label(name),
                describe(&was, self.model)
            ));
        }
        let gone = labels(a.unbound.iter().filter(|n| *n != name));
        if !gone.is_empty() {
            note.push_str(&format!("; {} unbound", gone.join(", ")));
        }
        self.note = note;
        KeyOutcome::Changed
    }

    /// Unbind the selection's keys.
    pub fn clear(&mut self, map: &mut KeyMap) -> KeyOutcome {
        let Some(b) = self.selected else {
            self.note = "select a key to clear".into();
            return KeyOutcome::Nothing;
        };
        let gone = map.clear(b);
        self.note = if gone.is_empty() {
            format!("{}: no key to clear", b.label(self.model))
        } else {
            format!(
                "{}: {} unbound",
                b.label(self.model),
                labels(gone.iter()).join(", ")
            )
        };
        KeyOutcome::Changed
    }

    /// Back to the built-in map.
    pub fn reset(&mut self, map: &mut KeyMap) -> KeyOutcome {
        *map = KeyMap::default_map(self.model);
        self.selected = None;
        self.note = "the built-in map again".into();
        KeyOutcome::Changed
    }

    /// The entry at row `row` of the key list, `fx` across it.
    pub fn list_entry(&self, row: usize, fx: f32) -> Option<Bind> {
        let col = ((fx * LIST_COLUMNS as f32) as usize).min(LIST_COLUMNS - 1);
        Bind::all(self.model).get(row * LIST_COLUMNS + col).copied()
    }

    /// The editor's sections for the panel (in place of the monitors): what is selected and
    /// the last action, its buttons, and the whole map (`saved`: where it is kept).
    pub fn sections(&self, map: &KeyMap, saved: &str) -> Vec<Section> {
        let sel = self
            .selected
            .map_or_else(|| "nothing".to_string(), |b| b.label(self.model));
        let mut rows = vec![
            Row::Kv("selected".into(), sel, 0x00ff_d060),
            Row::Text(self.note.clone(), 0x00e4_e4e2),
            Row::Buttons(vec![
                Button::new(PanelButton::ClearKey, "Clear key", self.selected.is_some()),
                Button::new(PanelButton::ResetKeys, "Reset to defaults", true),
                Button::new(PanelButton::EditKeys, "Done", true).lit(true),
            ]),
            Row::Text(format!("saved to {saved}"), 0x0090_9398),
        ];
        if map.wheel_encoder != 0 && self.model.on_the_board() {
            rows.push(Row::Text(
                format!("mouse wheel: encoder {}", map.wheel_encoder),
                0x0090_9398,
            ));
        }
        let all = Bind::all(self.model);
        let list: Vec<Row> = all
            .chunks(LIST_COLUMNS)
            .map(|c| {
                Row::Cells(
                    c.iter()
                        .map(|b| {
                            let keys = labels(map.bound(*b).iter());
                            let mark = if self.selected == Some(*b) { "> " } else { "" };
                            let v = if keys.is_empty() {
                                "-".to_string()
                            } else {
                                keys.join(" ")
                            };
                            (format!("{mark}{}", b.label(self.model)), v)
                        })
                        .collect(),
                )
            })
            .collect();
        vec![
            Section {
                title: "Keys".into(),
                rows,
                beside: false,
                fold: None,
            },
            Section {
                title: LIST_TITLE.into(),
                rows: list,
                beside: false,
                fold: None,
            },
        ]
    }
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
        assert_eq!(e.note, "PLAY = Z (Z was F3); SPC unbound");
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
        assert_eq!(e.note, "SHFT: SHFT unbound");
        e.reset(&mut m);
        assert_eq!(m, KeyMap::default_map(Model::OpXy));
        e.set_on(false);
        assert_eq!(e.selected, None);
    }

    #[test]
    fn the_list_is_every_bindable_thing_and_a_click_selects_one() {
        let m = KeyMap::default_map(Model::OpXy);
        let mut e = KeyEditor::default();
        e.set_on(true);
        e.select(Bind::Key(0x0e));
        let s = e.sections(&m, "/x/keymap.txt");
        assert_eq!(s[1].title, LIST_TITLE);
        let n: usize = s[1]
            .rows
            .iter()
            .map(|r| match r {
                Row::Cells(c) => c.len(),
                _ => 0,
            })
            .sum();
        assert_eq!(n, Bind::all(Model::OpXy).len());
        // row 4 is ids 12..15: 0x0e (S1) is its third cell, bound to the digit 1, marked
        match &s[1].rows[4] {
            Row::Cells(c) => assert_eq!(c[2], ("> S1".to_string(), "1".to_string())),
            r => panic!("{r:?}"),
        }
        assert_eq!(e.list_entry(4, 0.9), Some(Bind::Key(0x0e)));
        assert_eq!(e.list_entry(0, 0.0), Some(Bind::Key(0)));
        assert_eq!(
            e.list_entry(24, 0.0),
            Some(Bind::Encoder { index: 1, up: true })
        );
        assert_eq!(e.list_entry(99, 0.0), None);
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
