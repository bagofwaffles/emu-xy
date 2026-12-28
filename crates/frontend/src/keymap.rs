//! Host input to OP-XY input: keyboard, mouse wheel and MIDI to [`Input`]s.
//!
//! What the guest understands (`devices::psoc`; the OS's `psoc_poll` 8d5b0884):
//!
//! - **72 keys** (`0x42` bitmap, key id 0–0x47). Which key each id is comes from the OS's key-id
//!   enum (`Key`, named from the key-name table that
//!   `key_name` indexes; [`KEY_LABELS`]), `// observed:`; the note test `key - 0x1a < 0x18`
//!   (at 0x8d5b698c) and the main screen's note on 0x21 confirm 0x1a–0x31 = F3–E5.
//! - **`0x45` entries** `{index, value}` (`psoc_poll` 8d5b08e8, three bytes each, value big-endian):
//!   indices 0–4 take the path at 0x8d5b09a2 (calls into `key_handler.cpp`, 0x8c0b7000 and
//!   0x8c0b6e6c); 1–4 are the four encoders with signed deltas ([`ENCODERS`]; how 0 is told from
//!   1–4 at 0x8d5b0902 is not decoded); index 5 is squared before use (0x8d5b0994, then
//!   0x8d4db358); 6 and 7 are kept as a pair and combined into one signed value (0x8d5b0916);
//!   8–13 go to `key_value_event(index − 8, value)` (0x8d5b0988 → 0x8c0b6f74), which accepts
//!   0–5 and acts on 0–2, i.e. 8–10 ([`CONTROLS`]). Physical names for 5–13 are not evidenced
//!   (a squared control is typical of a volume knob, a signed pair of a bender; unconfirmed).
//!
//! The OP-1 Field sends the same messages for its 58 keys, numbered otherwise ([`keys`] has each
//! unit's numbers), and its `0x45` indices are the same.
//!
//! The default host layout ([`KeyMap::default_map`], `docs/frontend.md` "Default host layout"):
//! the piano rooted at F on the bottom letter row with its black keys on the home row
//! (Z S X D C F V B H N J M , L . ; / ' = F3–A#4) and B4–E5 above at the right (O P - [ = ]);
//! the tracks on 1–8, M1–M4 on F1–F4, the 16 steps on F5–F12 and Q–I, the named buttons on
//! the keys left, encoders on the mouse wheel and key pairs. Escape is not mapped.
//!
//! Mapping file: one `name = value` per line, `#` comments, numbers decimal or `0x` hex. The
//! file is applied over the defaults unless it starts with `clear = true`.
//!
//! ```text
//! key.Q = 0x0c          # host key (minifb name) -> OP-XY key index
//! enc.Up = 1:+1         # host key -> encoder (0x45 index 1-4) : delta per press
//! knob.F2 = 8:+2048     # host key -> control (0x45 index 5-13) : step per press
//! key.Tab = none        # remove a host key's mapping
//! wheel = 1             # mouse wheel -> encoder index (0: off)
//! midi.note_base = 53   # MIDI note base.. base+23 -> the 24 note keys (none: off)
//! midi.note.60 = 0x37   # one note -> one key (overrides note_base)
//! midi.cc.74 = 9        # CC number -> control 5-13; CC 0-127 scales over its range (assumed)
//! ```
//!
//! Controls driven from keys or CCs start at their rest value and stay within their range
//! ([`control_spec`]), both read from what `psoc_poll` does with each index.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use devices::script::Input;
use images::Model;

use crate::tx6;

/// The first and last encoder index of `0x45`.
pub const ENCODERS: std::ops::RangeInclusive<u8> = 1..=4;
/// The `0x45` indices that carry absolute 16-bit values (see the module doc).
pub const CONTROLS: std::ops::RangeInclusive<u8> = 5..=13;
/// Rest value and range of one `0x45` control, as signed 16-bit values: `psoc_poll` sign-extends
/// the entry's high byte (`R1 = B[P3++] (X)`, 8d5b08f2), so every control is an `i16`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlSpec {
    /// The value a control starts at in the front end.
    pub rest: i16,
    /// The lowest value keys and CCs send.
    pub min: i16,
    /// The highest value keys and CCs send.
    pub max: i16,
}

/// The rest value and range of control `index` (5–13, and the TX-6's faders and knobs, which stand
/// where they are set, 0 to 255: `crate::tx6`); `None` for another index.
///
/// - 5, the volume: `psoc_poll` squares it as a signed Q15 fraction (`R0.H = R1.L * R1.L (T)`,
///   8d5b0994), so 0..0x7fff is silence..full and 0x8000..0xffff (negative) rises again from
///   full to silence. Range 0..0x7fff, rest 0x7fff, the full level the OS keeps when no event
///   has come (`// observed:` `cli/tests/os_controls.rs`).
/// - 6, 7, pitch bend down and up: stored as `i32` and the larger of the pair taken
///   (0x8d5b0916..0x8d5b0940), less a per-input calibration (at 0x8d5b031e). Range 0..0x7fff
///   (`// observed:` 0x1000 bends about two semitones). Rest 0, `// assumed:` no bend; the
///   calibration table at 0x86bdf378 is not decoded.
/// - 8–10: `key_value_event(index − 8, value)` (8c0b6f74) multiplies by −64, −64 and shifts left
///   by 6, all saturating (8c0b6fd8, 8c0b6fc0, 8c0b6fa8): 8 and 9 clip outside −511..512, 10
///   outside −512..511. Rest 0, range −511..511, unclipped for all three.
/// - 11–13: `key_value_event` returns without using them (8c0b6f9c). Rest 0, whole `i16` range.
pub fn control_spec(index: u8) -> Option<ControlSpec> {
    let (rest, min, max) = match index {
        5 => (i16::MAX, 0, i16::MAX),
        6 | 7 => (0, 0, i16::MAX),
        8..=10 => (0, -511, 511),
        11..=13 => (0, i16::MIN, i16::MAX),
        _ if tx6::FADERS.contains(&index) => (0, 0, 255),
        _ if tx6::KNOBS.contains(&index) => (128, 0, 255),
        _ => return None,
    };
    Some(ControlSpec { rest, min, max })
}

/// The volume (control 5) the window starts at and sends to each boot: 70 % of the knob's
/// travel, 0x5999 of 0x7fff. The guest squares it (above), so the level is 0.49 of full,
/// about -6.2 dB. [`control_spec`]'s rest value stays the OS's own (full, no event).
pub const DEFAULT_VOLUME: u16 = 0x5999;
/// The volume step of a host key bound to the volume ([`Bind::Volume`]): 16 presses from
/// silence to full.
pub const VOLUME_STEP: i32 = 2048;

/// Number of keys.
pub const KEYS: u8 = 72;
/// SHIFT. `// observed:` the OS's key enum.
pub const KEY_SHIFT: u8 = 0x37;
/// The first note key, F3 (`// observed:` the OS's note test `key - 0x1a < 0x18`, at 0x8d5b698c).
pub const KEY_F3: u8 = 0x1a;
/// C4. `// observed:` the main screen plays it.
pub const KEY_C4: u8 = 0x21;
/// Number of note keys (F3–E5).
pub const NOTE_KEYS: u8 = 24;
/// The MIDI note of F3 (MIDI 60 = C4).
pub const MIDI_F3: u8 = 53;

/// A short label per key id (the front end's own abbreviations of the OS's key names:
/// `// observed:` the key-id enum, OS key-name table at 0x88a25584).
pub const KEY_LABELS: [&str; KEYS as usize] = [
    "HELP", "TMPO", "SYN", "DRUM", "TAPE", "MIX", // 0x00-0x05
    "T1", "T2", "T3", "T4", // 0x06-0x09 track 1-4
    "E1", "E2", "E3", "E4", // 0x0a-0x0d encoder clicks
    "S1", "S2", "S3", "S4", "S5", "S6", "S7", "S8", // 0x0e-0x15 sound 1-8
    "SEQ", "MIC", "USB", "BAR", // 0x16-0x19
    "F3", "F#3", "G3", "G#3", "A3", "A#3", "B3", "C4", "C#4", "D4", "D#4", "E4", // 0x1a-0x25
    "F4", "F#4", "G4", "G#4", "A4", "A#4", "B4", "C5", "C#5", "D5", "D#5", "E5", // 0x26-0x31
    "REC", "PLAY", "STOP", "<", ">", "SHFT", // 0x32-0x37
    "1", "2", "3", "4", "5", "6", "7", "8", // 0x38-0x3f step 1-8
    "9", "10", "11", "12", "13", "14", "15", "16", // 0x40-0x47 step 9-16
];

/// The default host keys for OP-XY keys (minifb `Key` names; `docs/frontend.md`, "Default host
/// layout", has the rows drawn).
const DEFAULT_KEYS: &[(&str, u8)] = &[
    // The piano, F3-A#4 in one stretch: white keys on the bottom letter row from Z, black keys
    // on the home row above them, each between its two white keys as on a piano (A, G and K
    // stand over no black key and are not notes).
    ("Z", 0x1a),
    ("S", 0x1b),
    ("X", 0x1c),
    ("D", 0x1d),
    ("C", 0x1e),
    ("F", 0x1f),
    ("V", 0x20),
    ("B", 0x21),
    ("H", 0x22),
    ("N", 0x23),
    ("J", 0x24),
    ("M", 0x25),
    ("Comma", 0x26),
    ("L", 0x27),
    ("Period", 0x28),
    ("Semicolon", 0x29),
    ("Slash", 0x2a),
    ("Apostrophe", 0x2b),
    // ... and B4-E5 one row up at the right: white keys O P [ ], black keys - = over them
    // (0, over O and P, is the B-C gap).
    ("O", 0x2c),
    ("P", 0x2d),
    ("Minus", 0x2e),
    ("LeftBracket", 0x2f),
    ("Equal", 0x30),
    ("RightBracket", 0x31),
    // The eight tracks (sound 1-8) on the digits 1-8, M1-M4 on F1-F4.
    ("Key1", 0x0e),
    ("Key2", 0x0f),
    ("Key3", 0x10),
    ("Key4", 0x11),
    ("Key5", 0x12),
    ("Key6", 0x13),
    ("Key7", 0x14),
    ("Key8", 0x15),
    ("F1", 0x06),
    ("F2", 0x07),
    ("F3", 0x08),
    ("F4", 0x09),
    // Steps 1-8 on F5-F12, 9-16 on Q W E R T Y U I.
    ("F5", 0x38),
    ("F6", 0x39),
    ("F7", 0x3a),
    ("F8", 0x3b),
    ("F9", 0x3c),
    ("F10", 0x3d),
    ("F11", 0x3e),
    ("F12", 0x3f),
    ("Q", 0x40),
    ("W", 0x41),
    ("E", 0x42),
    ("R", 0x43),
    ("T", 0x44),
    ("Y", 0x45),
    ("U", 0x46),
    ("I", 0x47),
    // Named buttons: the top-left pair at the keyboard's top left, the four pages on the
    // home row's three gaps and the backslash, SEQ and MIC after the tracks' digits.
    ("Backquote", 0x00),
    ("Tab", 0x01),
    ("A", 0x02),
    ("G", 0x03),
    ("K", 0x04),
    ("Backslash", 0x05),
    ("Key9", 0x16),
    ("Key0", 0x17),
    // Transport and navigation.
    ("Enter", 0x32),
    ("Space", 0x33),
    ("Backspace", 0x34),
    ("Left", 0x35),
    ("Right", 0x36),
    ("LeftShift", KEY_SHIFT),
    ("RightShift", KEY_SHIFT),
    // The rest on the keypad (and the mouse): the encoder clicks, USB, BAR.
    ("NumPad1", 0x0a),
    ("NumPad2", 0x0b),
    ("NumPad3", 0x0c),
    ("NumPad4", 0x0d),
    ("NumPad5", 0x18),
    ("NumPad6", 0x19),
];

/// One unit's keys: how many, and which index each is.
#[derive(Debug)]
pub struct Keys {
    /// How many; the indices are `0..count`.
    pub count: u8,
    /// A short label per key.
    pub labels: &'static [&'static str],
    /// The default host keys (minifb names) and the key each holds.
    defaults: &'static [(&'static str, u8)],
    /// The 24 note keys, F3 up; none on the TX-6.
    pub notes: &'static [u8],
    /// The first encoder's click; the others follow it.
    pub encoders: u8,
    /// How many encoders there are.
    pub encoder_count: u8,
    /// The host keys that turn encoders and move controls by default.
    moves: &'static [(&'static str, Action)],
    /// The controls that MIDI CCs from 70 on move by default.
    controls: &'static [u8],
    /// SHIFT.
    pub shift: u8,
}

impl Keys {
    /// The click key of encoder `n` (1-4).
    pub fn encoder_key(&self, n: u8) -> u8 {
        self.encoders + n - 1
    }

    /// The encoder (from 1) whose click key is `key`.
    pub fn encoder_of(&self, key: u8) -> Option<u8> {
        (self.encoders..self.encoders + self.encoder_count)
            .contains(&key)
            .then(|| key - self.encoders + 1)
    }
}

/// The keys of `model`.
pub fn keys(model: Model) -> &'static Keys {
    match model {
        Model::OpXy => &OP_XY,
        Model::Op1Field => &OP_1_FIELD,
        Model::Tx6 => &TX_6,
    }
}

static OP_XY: Keys = Keys {
    count: KEYS,
    labels: &KEY_LABELS,
    defaults: DEFAULT_KEYS,
    notes: &[
        0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, // F3-E4
        0x26, 0x27, 0x28, 0x29, 0x2a, 0x2b, 0x2c, 0x2d, 0x2e, 0x2f, 0x30, 0x31, // F4-E5
    ],
    encoders: 0x0a,
    encoder_count: 4,
    moves: ENCODER_KEYS,
    controls: &KNOB_CONTROLS,
    shift: KEY_SHIFT,
};

/// The default host keys of the four encoders.
const ENCODER_KEYS: &[(&str, Action)] = &[
    ("Up", turn(1, 1)),
    ("Down", turn(1, -1)),
    ("PageUp", turn(2, 1)),
    ("PageDown", turn(2, -1)),
    ("Home", turn(3, 1)),
    ("End", turn(3, -1)),
    ("Insert", turn(4, 1)),
    ("Delete", turn(4, -1)),
];

const fn turn(index: u8, delta: i16) -> Action {
    Action::Encoder { index, delta }
}

/// [`CONTROLS`], one by one.
const KNOB_CONTROLS: [u8; 9] = [5, 6, 7, 8, 9, 10, 11, 12, 13];

/// The OP-1 Field's keys, `// observed:` in its OS 1.7.6: what each index does (its screens, the
/// tape, the notes) and the names of its key events.
static OP_1_FIELD: Keys = Keys {
    count: devices::psoc::OP1F_KEYS as u8,
    labels: &[
        "HELP", "TMPO", "SYN", "DRUM", "TAPE", "MIX", // 0x00-0x05
        "T1", "T2", "T3", "T4", // 0x06-0x09 track 1-4
        "LIFT", "DROP", "SPLT", // 0x0a-0x0c
        "F#3", "G#3", "A#3", // 0x0d-0x0f
        "4", "5", "6", "7", "8", "SEQ", // 0x10-0x15
        "D#4", "F#4", "G#4", "A#4", "C#5", "D#5", // 0x16-0x1b
        "C4", "D4", "E4", "F4", "C#4", // 0x1c-0x20
        "REC", "PLAY", "STOP", "<", ">", "SHFT", // 0x21-0x26
        "F3", "G3", "A3", "B3", // 0x27-0x2a
        "MIC", "COM", "1", "2", "3", // 0x2b-0x2f
        "G4", "A4", "B4", "C5", "D5", "E5", // 0x30-0x35
        "E1", "E2", "E3", "E4", // 0x36-0x39 encoder clicks
    ],
    // as on the OP-XY, with the tape's lift, drop and split where its steps begin
    defaults: &[
        ("Z", 0x27),
        ("S", 0x0d),
        ("X", 0x28),
        ("D", 0x0e),
        ("C", 0x29),
        ("F", 0x0f),
        ("V", 0x2a),
        ("B", 0x1c),
        ("H", 0x20),
        ("N", 0x1d),
        ("J", 0x16),
        ("M", 0x1e),
        ("Comma", 0x1f),
        ("L", 0x17),
        ("Period", 0x30),
        ("Semicolon", 0x18),
        ("Slash", 0x31),
        ("Apostrophe", 0x19),
        ("O", 0x32),
        ("P", 0x33),
        ("Minus", 0x1a),
        ("LeftBracket", 0x34),
        ("Equal", 0x1b),
        ("RightBracket", 0x35),
        ("Key1", 0x2d),
        ("Key2", 0x2e),
        ("Key3", 0x2f),
        ("Key4", 0x10),
        ("Key5", 0x11),
        ("Key6", 0x12),
        ("Key7", 0x13),
        ("Key8", 0x14),
        ("F1", 0x06),
        ("F2", 0x07),
        ("F3", 0x08),
        ("F4", 0x09),
        ("F5", 0x0a),
        ("F6", 0x0b),
        ("F7", 0x0c),
        ("Backquote", 0x00),
        ("Tab", 0x01),
        ("A", 0x02),
        ("G", 0x03),
        ("K", 0x04),
        ("Backslash", 0x05),
        ("Key9", 0x15),
        ("Key0", 0x2b),
        ("Enter", 0x21),
        ("Space", 0x22),
        ("Backspace", 0x23),
        ("Left", 0x24),
        ("Right", 0x25),
        ("LeftShift", 0x26),
        ("RightShift", 0x26),
        ("NumPad1", 0x36),
        ("NumPad2", 0x37),
        ("NumPad3", 0x38),
        ("NumPad4", 0x39),
        ("NumPad5", 0x2c),
    ],
    notes: &[
        0x27, 0x0d, 0x28, 0x0e, 0x29, 0x0f, 0x2a, 0x1c, 0x20, 0x1d, 0x16, 0x1e, // F3-E4
        0x1f, 0x17, 0x30, 0x18, 0x31, 0x19, 0x32, 0x33, 0x1a, 0x34, 0x1b, 0x35, // F4-E5
    ],
    encoders: 0x36,
    encoder_count: 4,
    moves: ENCODER_KEYS,
    controls: &KNOB_CONTROLS,
    shift: 0x26,
};

/// The TX-6's buttons ([`tx6`] has the numbers), and the two things that are pushed there and back:
/// the plug in the main output and the power switch.
static TX_6: Keys = Keys {
    count: tx6::KEYS,
    labels: &[
        "TRACK 1", "TRACK 2", "TRACK 3", "TRACK 4", "TRACK 5", "TRACK 6", "PRESS", "FX I", "FX II",
        "SHFT", "AUX", "CUE", "MAIN", "PWR",
    ],
    defaults: &[
        ("Key1", 0),
        ("Key2", 1),
        ("Key3", 2),
        ("Key4", 3),
        ("Key5", 4),
        ("Key6", 5),
        ("Enter", tx6::ENCODER),
        ("Comma", tx6::FX_1),
        ("Period", tx6::FX_2),
        // the computer's shift makes a drag finer
        ("Space", tx6::SHIFT),
        ("Z", tx6::AUX),
        ("X", tx6::CUE),
        ("M", tx6::MAIN_PLUG),
        ("P", tx6::POWER),
    ],
    notes: &[],
    encoders: tx6::ENCODER,
    encoder_count: 1,
    moves: &[
        ("Right", turn(1, 1)),
        ("Left", turn(1, -1)),
        ("Up", turn(1, 1)),
        ("Down", turn(1, -1)),
        // the two rows of letters under the digits: a column for each track's fader
        ("Q", slide(0, FADER_STEP)),
        ("W", slide(1, FADER_STEP)),
        ("E", slide(2, FADER_STEP)),
        ("R", slide(3, FADER_STEP)),
        ("T", slide(4, FADER_STEP)),
        ("Y", slide(5, FADER_STEP)),
        ("A", slide(0, -FADER_STEP)),
        ("S", slide(1, -FADER_STEP)),
        ("D", slide(2, -FADER_STEP)),
        ("F", slide(3, -FADER_STEP)),
        ("G", slide(4, -FADER_STEP)),
        ("H", slide(5, -FADER_STEP)),
    ],
    controls: &tx6::CONTROLS,
    shift: tx6::SHIFT,
};

/// How far a key moves a fader of the TX-6, each time it is pressed or repeats while it is held:
/// 32 times for all of its way.
pub const FADER_STEP: i32 = 8;

const fn slide(track: u8, step: i32) -> Action {
    Action::Knob {
        index: tx6::FADER + track,
        step,
    }
}

/// What a host key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Hold a key of the unit.
    Key(u8),
    /// Turn an encoder by `delta` per press.
    Encoder {
        /// `0x45` index, 1–4.
        index: u8,
        /// Signed delta.
        delta: i16,
    },
    /// Move a knob by `step` per press.
    Knob {
        /// `0x45` index, 5–13.
        index: u8,
        /// Signed step.
        step: i32,
    },
}

/// The mapping tables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyMap {
    /// The unit whose keys these are.
    pub model: Model,
    /// Host key name (minifb's `Key` variant name) to action.
    pub host: BTreeMap<String, Action>,
    /// Encoder the mouse wheel turns (0: none).
    pub wheel_encoder: u8,
    /// MIDI notes `base..base + 24` map to the note keys F3–E5 ([`Keys::notes`]).
    pub midi_note_base: Option<u8>,
    /// Explicit MIDI note to key.
    pub midi_notes: BTreeMap<u8, u8>,
    /// MIDI CC to control index (5–13).
    pub midi_cc: BTreeMap<u8, u8>,
}

/// A mapping-file error with its line (1-based).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapError {
    /// Line.
    pub line: usize,
    /// What is wrong.
    pub msg: String,
}

impl std::fmt::Display for MapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.msg)
    }
}

fn num(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let v = match body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        Some(h) => i64::from_str_radix(h, 16),
        None => body.parse::<i64>(),
    }
    .map_err(|_| format!("not a number: {s}"))?;
    Ok(if neg { -v } else { v })
}

fn ranged(s: &str, lo: i64, hi: i64, what: &str) -> Result<i64, String> {
    let v = num(s)?;
    if v < lo || v > hi {
        return Err(format!("{what} {v} outside {lo}..={hi}"));
    }
    Ok(v)
}

fn pair(s: &str) -> Result<(&str, &str), String> {
    s.split_once(':')
        .ok_or_else(|| format!("expected index:amount, got {s}"))
}

impl KeyMap {
    /// The unit's keys.
    pub fn keys(&self) -> &'static Keys {
        keys(self.model)
    }

    /// The built-in table for `model` (see the module doc; a placeholder layout).
    pub fn default_map(model: Model) -> KeyMap {
        let mut m = KeyMap {
            model,
            wheel_encoder: 1,
            midi_note_base: (!keys(model).notes.is_empty()).then_some(MIDI_F3),
            ..KeyMap::default()
        };
        for &(name, key) in keys(model).defaults {
            m.host.insert(name.into(), Action::Key(key));
        }
        for &(name, action) in keys(model).moves {
            m.host.insert(name.into(), action);
        }
        for (cc, &index) in (70u8..).zip(keys(model).controls) {
            m.midi_cc.insert(cc, index);
        }
        m
    }

    /// Parse a mapping file for `model` over its defaults (or over nothing after
    /// `clear = true`).
    pub fn parse(text: &str, model: Model) -> Result<KeyMap, MapError> {
        let mut m = KeyMap::default_map(model);
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let err = |msg: String| MapError { line: n + 1, msg };
            let (k, v) = line
                .split_once('=')
                .ok_or_else(|| err(format!("expected name = value: {line}")))?;
            let (k, v) = (k.trim(), v.trim());
            m.apply(k, v).map_err(err)?;
        }
        Ok(m)
    }

    fn apply(&mut self, k: &str, v: &str) -> Result<(), String> {
        let none = v.eq_ignore_ascii_case("none");
        let last_key = i64::from(keys(self.model).count) - 1;
        if k == "clear" {
            if v == "true" {
                *self = KeyMap {
                    model: self.model,
                    ..KeyMap::default()
                };
            }
            return Ok(());
        }
        if k == "wheel" {
            self.wheel_encoder = ranged(v, 0, self.encoders(), "encoder")? as u8;
            return Ok(());
        }
        if k == "midi.note_base" {
            self.midi_note_base = if none {
                None
            } else {
                Some(ranged(v, 0, 127, "note")? as u8)
            };
            return Ok(());
        }
        if let Some(note) = k.strip_prefix("midi.note.") {
            let note = ranged(note, 0, 127, "note")? as u8;
            if none {
                self.midi_notes.remove(&note);
            } else {
                let key = ranged(v, 0, last_key, "key")? as u8;
                self.midi_notes.insert(note, key);
            }
            return Ok(());
        }
        if let Some(cc) = k.strip_prefix("midi.cc.") {
            let cc = ranged(cc, 0, 127, "cc")? as u8;
            if none {
                self.midi_cc.remove(&cc);
            } else {
                let knob = self.control(v)?;
                self.midi_cc.insert(cc, knob);
            }
            return Ok(());
        }
        let (kind, name) = k
            .split_once('.')
            .ok_or_else(|| format!("unknown setting {k}"))?;
        if name.is_empty() {
            return Err(format!("no host key name in {k}"));
        }
        if none {
            self.host.remove(name);
            return Ok(());
        }
        let action = match kind {
            "key" => Action::Key(ranged(v, 0, last_key, "key")? as u8),
            "enc" => {
                let (i, d) = pair(v)?;
                Action::Encoder {
                    index: ranged(i, 1, self.encoders(), "encoder")? as u8,
                    delta: ranged(d, -32768, 32767, "delta")? as i16,
                }
            }
            "knob" => {
                let (i, s) = pair(v)?;
                Action::Knob {
                    index: self.control(i)?,
                    step: ranged(s, -65535, 65535, "step")? as i32,
                }
            }
            _ => return Err(format!("unknown setting {k}")),
        };
        self.host.insert(name.into(), action);
        Ok(())
    }

    fn encoders(&self) -> i64 {
        i64::from(self.keys().encoder_count)
    }

    /// The control `s` names, if the unit has it.
    fn control(&self, s: &str) -> Result<u8, String> {
        let all = self.keys().controls;
        let v = num(s)?;
        let known = u8::try_from(v).ok().filter(|v| all.contains(v));
        known.ok_or_else(|| {
            let (lo, hi) = (all.iter().min(), all.iter().max());
            format!(
                "control {v} outside {}..={}",
                lo.unwrap_or(&0),
                hi.unwrap_or(&0)
            )
        })
    }

    /// The tables as a mapping file that [`KeyMap::parse`] reads back to the same map.
    pub fn to_text(&self) -> String {
        let mut s = String::from("clear = true\n");
        let _ = writeln!(s, "wheel = {}", self.wheel_encoder);
        match self.midi_note_base {
            Some(b) => {
                let _ = writeln!(s, "midi.note_base = {b}");
            }
            None => s.push_str("midi.note_base = none\n"),
        }
        for (n, k) in &self.midi_notes {
            let _ = writeln!(s, "midi.note.{n} = {k:#04x}");
        }
        for (c, k) in &self.midi_cc {
            let _ = writeln!(s, "midi.cc.{c} = {k}");
        }
        for (name, a) in &self.host {
            let _ = match a {
                Action::Key(i) => writeln!(s, "key.{name} = {i:#04x}"),
                Action::Encoder { index, delta } => writeln!(s, "enc.{name} = {index}:{delta:+}"),
                Action::Knob { index, step } => writeln!(s, "knob.{name} = {index}:{step:+}"),
            };
        }
        s
    }
}

/// A short label for a minifb key name, for the legend: `Key2` is `2`, `NumPad1` `KP1`,
/// punctuation its character, long names abbreviated; other names as they are.
pub fn host_label(name: &str) -> String {
    let short = match name {
        "Backquote" => "`",
        "Minus" => "-",
        "Equal" => "=",
        "LeftBracket" => "[",
        "RightBracket" => "]",
        "Semicolon" => ";",
        "Apostrophe" => "'",
        "Backslash" => "\\",
        "Comma" => ",",
        "Period" => ".",
        "Slash" => "/",
        "Enter" => "ENT",
        "Space" => "SPC",
        "Backspace" => "BKSP",
        "LeftShift" | "RightShift" => "SHFT",
        "LeftCtrl" | "RightCtrl" => "CTRL",
        "LeftAlt" | "RightAlt" => "ALT",
        "Left" => "LEFT",
        "Right" => "RGHT",
        "Up" => "UP",
        "Down" => "DOWN",
        "PageUp" => "PGUP",
        "PageDown" => "PGDN",
        "Insert" => "INS",
        "Delete" => "DEL",
        "Escape" => "ESC",
        "CapsLock" => "CAPS",
        _ => {
            if let Some(d) = name.strip_prefix("Key") {
                return d.to_string();
            }
            if let Some(d) = name.strip_prefix("NumPad") {
                return format!("KP{}", d.to_ascii_uppercase());
            }
            name
        }
    };
    short.to_ascii_uppercase()
}

/// A minifb key's name in full, for a list: `Space`, `Left`, `Keypad 1`, punctuation its
/// character.
pub fn host_title(name: &str) -> String {
    let long = match name {
        "Enter" | "Space" | "Backspace" | "Left" | "Right" | "Up" | "Down" | "Insert"
        | "Delete" | "Escape" => name,
        "LeftShift" | "RightShift" => "Shift",
        "LeftCtrl" | "RightCtrl" => "Ctrl",
        "LeftAlt" | "RightAlt" => "Alt",
        "PageUp" => "Page Up",
        "PageDown" => "Page Down",
        "CapsLock" => "Caps Lock",
        "Home" | "End" | "Tab" | "Pause" | "Menu" => name,
        n => match n.strip_prefix("NumPad") {
            Some(k) => return format!("Keypad {k}"),
            None => return host_label(n),
        },
    };
    long.to_string()
}

impl KeyMap {
    /// The host keys (as [`host_label`]s, without repeats) that hold the unit's key `key`.
    pub fn key_labels(&self, key: u8) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for (name, a) in &self.host {
            if *a == Action::Key(key) {
                let l = host_label(name);
                if !v.contains(&l) {
                    v.push(l);
                }
            }
        }
        v.sort_by_key(|l| l.len());
        v
    }

    /// The host keys that turn encoder `index`, as (label, delta), positive deltas first.
    pub fn encoder_labels(&self, index: u8) -> Vec<(String, i16)> {
        let mut v: Vec<(String, i16)> = self
            .host
            .iter()
            .filter_map(|(name, a)| match *a {
                Action::Encoder { index: i, delta } if i == index => {
                    Some((host_label(name), delta))
                }
                _ => None,
            })
            .collect();
        v.sort_by_key(|(_, d)| std::cmp::Reverse(*d));
        v
    }
}

/// What a host key can be bound to from the window's key editor: a key, one direction
/// of an encoder, or one direction of the volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Bind {
    /// Hold a key.
    Key(u8),
    /// Turn encoder `index` (1–4) one step up (`up`) or down per press.
    Encoder {
        /// 1–4.
        index: u8,
        /// Clockwise.
        up: bool,
    },
    /// Move the volume (control 5) by [`VOLUME_STEP`] up or down per press.
    Volume {
        /// Louder.
        up: bool,
    },
    /// Move a fader of the TX-6 by [`FADER_STEP`].
    Fader {
        /// The track, 0-5.
        track: u8,
        /// Up.
        up: bool,
    },
}

impl Bind {
    /// Every bindable thing of `model`, in the editor's order: the keys by id, then the
    /// encoders, the volume or the faders.
    pub fn all(model: Model) -> Vec<Bind> {
        let mut v: Vec<Bind> = (0..keys(model).count).map(Bind::Key).collect();
        let both = [true, false];
        for index in 1..=keys(model).encoder_count {
            v.extend(both.map(|up| Bind::Encoder { index, up }));
        }
        if model == Model::Tx6 {
            for track in 0..tx6::TRACKS {
                v.extend(both.map(|up| Bind::Fader { track, up }));
            }
        } else {
            v.extend(both.map(|up| Bind::Volume { up }));
        }
        v
    }

    /// The action a host key bound to it does.
    pub fn action(self) -> Action {
        match self {
            Bind::Key(k) => Action::Key(k),
            Bind::Encoder { index, up } => Action::Encoder {
                index,
                delta: if up { 1 } else { -1 },
            },
            Bind::Volume { up } => Action::Knob {
                index: 5,
                step: if up { VOLUME_STEP } else { -VOLUME_STEP },
            },
            Bind::Fader { track, up } => slide(track, if up { FADER_STEP } else { -FADER_STEP }),
        }
    }

    /// What `a` is bound to, if the editor shows it (a knob other than the volume, or an
    /// encoder delta of 0, is only in a mapping file).
    pub fn of(a: &Action) -> Option<Bind> {
        match *a {
            Action::Key(k) if k < KEYS => Some(Bind::Key(k)),
            Action::Encoder { index, delta } if ENCODERS.contains(&index) && delta != 0 => {
                Some(Bind::Encoder {
                    index,
                    up: delta > 0,
                })
            }
            Action::Knob { index: 5, step } if step != 0 => Some(Bind::Volume { up: step > 0 }),
            Action::Knob { index, step } if tx6::FADERS.contains(&index) && step != 0 => {
                Some(Bind::Fader {
                    track: index - tx6::FADER,
                    up: step > 0,
                })
            }
            _ => None,
        }
    }

    /// A short name: the key's label on `model` ([`Keys::labels`]), `E1+` / `E1-`, `VOL+` /
    /// `VOL-`.
    pub fn label(self, model: Model) -> String {
        let sign = |up: bool| if up { '+' } else { '-' };
        match self {
            Bind::Key(k) => keys(model)
                .labels
                .get(usize::from(k))
                .map_or_else(|| format!("{k:#04x}"), |l| (*l).to_string()),
            Bind::Encoder { up, .. } if model == Model::Tx6 => format!("TURN{}", sign(up)),
            Bind::Encoder { index, up } => format!("E{index}{}", sign(up)),
            Bind::Volume { up } => format!("VOL{}", sign(up)),
            Bind::Fader { track, up } => format!("FADER {}{}", track + 1, sign(up)),
        }
    }
}

impl Bind {
    /// [`Bind::label`] in full, for a list: `Play`, `Track 1`, `Encoder 2, right`.
    pub fn title(self, model: Model) -> String {
        let way = |up: bool| if up { "right" } else { "left" };
        let move_ = |up: bool| if up { "up" } else { "down" };
        let encoder = |n: u8| match model {
            Model::Tx6 => "Encoder".to_string(),
            _ => format!("Encoder {n}"),
        };
        let k = match self {
            Bind::Key(k) => k,
            Bind::Encoder { index, up } => return format!("{}, {}", encoder(index), way(up)),
            Bind::Volume { up } => return format!("Volume {}", move_(up)),
            Bind::Fader { track, up } => return format!("Fader {} {}", track + 1, move_(up)),
        };
        let all = keys(model);
        if (all.encoders..all.encoders + all.encoder_count).contains(&k) {
            return format!("{}, press", encoder(k - all.encoders + 1));
        }
        let label = self.label(model);
        if all.notes.contains(&k) {
            return label;
        }
        let long = match label.as_str() {
            "HELP" => "Help",
            "TMPO" => "Tempo",
            "SYN" => "Synth",
            "DRUM" => "Drum",
            "TAPE" => "Tape",
            "MIX" => "Mix",
            "SEQ" => "Sequencer",
            "MIC" => "Microphone",
            "BAR" => "Bar",
            "COM" => "Com",
            "LIFT" => "Lift",
            "DROP" => "Drop",
            "SPLT" => "Split",
            "REC" => "Record",
            "PLAY" => "Play",
            "STOP" => "Stop",
            "<" if model == Model::OpXy => "Minus",
            ">" if model == Model::OpXy => "Plus",
            "<" => "Left",
            ">" => "Right",
            "SHFT" => "Shift",
            "AUX" => "Aux",
            "CUE" => "Cue",
            "MAIN" => "Main plug",
            "PWR" => "Power switch",
            l => {
                let numbered = |p: &str| {
                    let n = l.strip_prefix(p)?.trim();
                    n.parse::<u8>().ok()
                };
                return match (
                    numbered(""),
                    numbered("TRACK"),
                    numbered("T"),
                    numbered("S"),
                ) {
                    (Some(n), ..) if model == Model::OpXy => format!("Step {n}"),
                    (Some(n), ..) | (_, _, _, Some(n)) => format!("Sound {n}"),
                    (_, Some(n), ..) | (_, _, Some(n), _) => format!("Track {n}"),
                    _ => l.to_string(),
                };
            }
        };
        long.to_string()
    }
}

/// What [`KeyMap::assign`] changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Assigned {
    /// What the host key did before (its old binding, now gone), if anything.
    pub was: Option<Action>,
    /// The host keys the thing was bound to before, now unbound.
    pub unbound: Vec<String>,
}

impl KeyMap {
    /// The host keys (minifb names, sorted) bound to `b`.
    pub fn bound(&self, b: Bind) -> Vec<String> {
        self.host
            .iter()
            .filter(|(_, x)| Bind::of(x) == Some(b))
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// Bind host key `host` to `b` alone: whatever `host` did before is replaced, and the host
    /// keys `b` had are unbound (so one computer key is one of the unit's keys, as the editor shows it).
    pub fn assign(&mut self, b: Bind, host: &str) -> Assigned {
        let was = self.host.remove(host);
        let unbound = self.clear(b);
        self.host.insert(host.to_string(), b.action());
        Assigned { was, unbound }
    }

    /// Unbind every host key of `b`; returns them.
    pub fn clear(&mut self, b: Bind) -> Vec<String> {
        let names = self.bound(b);
        for n in &names {
            self.host.remove(n);
        }
        names
    }
}

/// The per-user key map file (`keymap.txt` in the mapping-file format, [`KeyMap::to_text`]):
/// `$EMU_XY_CONFIG_DIR/keymap.txt` when that is set; else on macOS
/// `~/Library/Application Support/emu-xy/keymap.txt`, on Windows `%APPDATA%\emu-xy\keymap.txt`,
/// elsewhere `$XDG_CONFIG_HOME/emu-xy/keymap.txt` or `~/.config/emu-xy/keymap.txt`. `None`
/// without a home directory. This is the OP-XY's; [`map_path_of`] has each unit's.
pub fn user_map_path() -> Option<std::path::PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    user_map_path_from(&var)
}

/// [`user_map_path`] from the environment `var` gives (tests).
pub fn user_map_path_from(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    // the per-user folder the board's downloaded waffle-boot shares (`board::boot::config_dir`)
    Some(board::boot::config_dir_from(var)?.join("keymap.txt"))
}

/// The per-user key map file of `model`: `keymap.txt` for the OP-XY, `keymap-NAME.txt` beside it
/// for another unit, whose keys are numbered otherwise.
pub fn map_path_of(model: Model) -> Option<std::path::PathBuf> {
    let p = user_map_path()?;
    Some(match model {
        Model::OpXy => p,
        m => p.with_file_name(format!("keymap-{}.txt", m.name())),
    })
}

/// Write `map` to `path` in the mapping-file format, creating its directory; written to a
/// temporary file beside it and renamed, so a reader never sees half a file.
pub fn save_map(path: &std::path::Path, map: &KeyMap) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let text = format!(
        "# emu-xy key map, written by the window's key editor (docs/frontend.md, \"Keys\").\n{}",
        map.to_text()
    );
    let tmp = path.with_extension("txt.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Read a mapping file for `model` (over the defaults, as [`KeyMap::parse`]); `Ok(None)` when there is no
/// file.
pub fn load_map(path: &std::path::Path, model: Model) -> Result<Option<KeyMap>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => KeyMap::parse(&t, model)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Applies a [`KeyMap`] and keeps the knob positions keys and CCs move.
#[derive(Clone, Debug)]
pub struct Mapper {
    /// The tables.
    pub map: KeyMap,
    /// How the controls stand, by their index.
    knobs: [u16; 64],
    /// Wheel remainders per encoder (index 1-4; 0 unused).
    wheel_acc: [f32; 5],
}

impl Mapper {
    /// A mapper with every knob at its rest value ([`control_spec`]), the volume at
    /// [`DEFAULT_VOLUME`].
    pub fn new(map: KeyMap) -> Mapper {
        let mut knobs: [u16; 64] =
            std::array::from_fn(|i| control_spec(i as u8).map_or(0, |c| c.rest as u16));
        knobs[5] = DEFAULT_VOLUME;
        Mapper {
            map,
            knobs,
            wheel_acc: [0.0; 5],
        }
    }

    /// The volume as the window has it, as an input: what the window sends to a new boot
    /// (the guest otherwise keeps its own full level until the knob moves).
    pub fn volume_input(&self) -> Input {
        Input::Ctl {
            index: 5,
            value: self.knobs[5],
        }
    }

    /// The position of control `index` ([`control_spec`]) as last sent.
    pub fn knob(&self, index: u8) -> Option<u16> {
        control_spec(index)?;
        self.knobs.get(usize::from(index)).copied()
    }

    /// Store and send control `index`; nothing for an index that is none ([`control_spec`]: the
    /// map's fields are public, so one can arrive without going through `parse`).
    fn set_knob(&mut self, index: u8, value: u16) -> Option<Input> {
        control_spec(index)?;
        *self.knobs.get_mut(usize::from(index))? = value;
        Some(Input::Ctl { index, value })
    }

    /// Control `index` stands at `value` already: nothing is sent.
    pub fn place(&mut self, index: u8, value: u16) {
        let _ = self.set_knob(index, value);
    }

    /// A host key (minifb `Key` variant name) went down or up.
    pub fn host_key(&mut self, name: &str, down: bool) -> Option<Input> {
        match *self.map.host.get(name)? {
            Action::Key(index) => Some(Input::Key { index, down }),
            Action::Encoder { index, delta } if down => Some(Input::Ctl {
                index,
                value: delta as u16,
            }),
            Action::Knob { index, step } if down => {
                let c = control_spec(index)?;
                let cur = i32::from(self.knob(index)? as i16);
                let v = (cur + step).clamp(i32::from(c.min), i32::from(c.max));
                self.set_knob(index, v as i16 as u16)
            }
            _ => None,
        }
    }

    /// The mouse wheel moved by `dy` (minifb units; positive away from the user): turns the
    /// map's wheel encoder ([`Mapper::turn`]).
    pub fn wheel(&mut self, dy: f32) -> Option<Input> {
        self.turn(self.map.wheel_encoder, dy)
    }

    /// Turn encoder `index` (1-4) by `dy` wheel units: one encoder step per whole unit, the
    /// remainder carried per encoder. Nothing for another index.
    pub fn turn(&mut self, index: u8, dy: f32) -> Option<Input> {
        if !ENCODERS.contains(&index) {
            return None;
        }
        let acc = &mut self.wheel_acc[usize::from(index)];
        *acc += dy;
        let steps = acc.trunc();
        if steps == 0.0 {
            return None;
        }
        *acc -= steps;
        let d = steps.clamp(-32768.0, 32767.0) as i16;
        Some(Input::Ctl {
            index,
            value: d as u16,
        })
    }

    /// Set control `index` (5-13) to `value`, clamped to its range ([`control_spec`]); nothing
    /// for another index or when it is already there.
    pub fn set_control(&mut self, index: u8, value: i32) -> Option<Input> {
        let c = control_spec(index)?;
        let v = value.clamp(i32::from(c.min), i32::from(c.max)) as i16 as u16;
        if self.knob(index)? == v {
            return None;
        }
        self.set_knob(index, v)
    }

    fn note_key(&self, note: u8) -> Option<u8> {
        if let Some(&k) = self.map.midi_notes.get(&note) {
            return Some(k);
        }
        let k = note.checked_sub(self.map.midi_note_base?)?;
        keys(self.map.model).notes.get(usize::from(k)).copied()
    }

    /// One MIDI message (any channel). Note on with velocity 0 is note off.
    pub fn midi(&mut self, msg: &[u8]) -> Option<Input> {
        let (&status, rest) = msg.split_first()?;
        match (status & 0xf0, rest) {
            (0x90, [note, vel, ..]) => Some(Input::Key {
                index: self.note_key(*note)?,
                down: *vel != 0,
            }),
            (0x80, [note, ..]) => Some(Input::Key {
                index: self.note_key(*note)?,
                down: false,
            }),
            (0xb0, [cc, val, ..]) => {
                let index = *self.map.midi_cc.get(cc)?;
                let c = control_spec(index)?;
                let span = i32::from(c.max) - i32::from(c.min);
                let v = i32::from(c.min) + span * i32::from(*val & 0x7f) / 127;
                self.set_knob(index, v as i16 as u16)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_follow_the_os_key_enum() {
        // observed: key-id enum (OS key-name table 0x88a25584); note keys F3..E5 from 0x1a.
        assert_eq!(KEY_LABELS[0x00], "HELP");
        assert_eq!(KEY_LABELS[0x06], "T1");
        assert_eq!(KEY_LABELS[0x0a], "E1");
        assert_eq!(KEY_LABELS[0x0e], "S1");
        assert_eq!(KEY_LABELS[0x19], "BAR");
        assert_eq!(KEY_LABELS[usize::from(KEY_F3)], "F3");
        assert_eq!(KEY_LABELS[usize::from(KEY_C4)], "C4");
        assert_eq!(KEY_LABELS[0x31], "E5");
        assert_eq!(KEY_LABELS[0x33], "PLAY");
        assert_eq!(KEY_LABELS[usize::from(KEY_SHIFT)], "SHFT");
        assert_eq!(KEY_LABELS[0x38], "1");
        assert_eq!(KEY_LABELS[0x47], "16");
    }

    #[test]
    fn default_table_covers_every_key_once() {
        let m = KeyMap::default_map(Model::OpXy);
        // Every key id 0..72 has exactly one host key, except SHIFT on both shifts.
        let mut seen = std::collections::BTreeMap::new();
        for (n, a) in &m.host {
            if let Action::Key(i) = a {
                if let Some(prev) = seen.insert(*i, n.clone()) {
                    assert!(n.contains("Shift") && prev.contains("Shift"), "{n} {prev}");
                }
            }
        }
        assert_eq!(seen.len(), usize::from(KEYS));
        // The tracks (sound 1-8) on the digits 1-8, M1-M4 on F1-F4.
        for t in 0..8u8 {
            assert_eq!(m.host[&format!("Key{}", t + 1)], Action::Key(0x0e + t));
        }
        for i in 0..4u8 {
            assert_eq!(m.host[&format!("F{}", i + 1)], Action::Key(0x06 + i));
            assert!(KEY_LABELS[usize::from(0x06 + i)].starts_with('T'));
        }
        // Steps 1-8 on F5-F12, 9-16 on Q..I.
        for s in 0..8u8 {
            assert_eq!(m.host[&format!("F{}", s + 5)], Action::Key(0x38 + s));
        }
        for (s, k) in ["Q", "W", "E", "R", "T", "Y", "U", "I"].iter().enumerate() {
            assert_eq!(m.host[*k], Action::Key(0x40 + s as u8), "{k}");
        }
        // Escape is free (it no longer quits; the key editor's cancel).
        assert!(!m.host.contains_key("Escape"));
        assert_eq!(m.host["Space"], Action::Key(0x33));
        assert_eq!(m.host["LeftShift"], Action::Key(KEY_SHIFT));
        assert_eq!(m.host["Up"], Action::Encoder { index: 1, delta: 1 });
        assert_eq!(
            m.host["Delete"],
            Action::Encoder {
                index: 4,
                delta: -1
            }
        );
        // Encoders 1-4 each have an up and a down key.
        for e in ENCODERS {
            for d in [1, -1] {
                let want = Action::Encoder { index: e, delta: d };
                assert!(m.host.values().any(|a| *a == want), "{e} {d}");
            }
        }
    }

    /// A host key's place on a US keyboard: (row, centre in key widths from the left edge),
    /// rows 0 (digits) to 3 (bottom letters), as the keys are staggered.
    fn place(name: &str) -> (u8, f32) {
        let rows: [(&[&str], f32); 4] = [
            (
                &[
                    "Backquote",
                    "Key1",
                    "Key2",
                    "Key3",
                    "Key4",
                    "Key5",
                    "Key6",
                    "Key7",
                    "Key8",
                    "Key9",
                    "Key0",
                    "Minus",
                    "Equal",
                ],
                0.5,
            ),
            (
                &[
                    "Q",
                    "W",
                    "E",
                    "R",
                    "T",
                    "Y",
                    "U",
                    "I",
                    "O",
                    "P",
                    "LeftBracket",
                    "RightBracket",
                ],
                2.0,
            ),
            (
                &[
                    "A",
                    "S",
                    "D",
                    "F",
                    "G",
                    "H",
                    "J",
                    "K",
                    "L",
                    "Semicolon",
                    "Apostrophe",
                ],
                2.25,
            ),
            (
                &[
                    "Z", "X", "C", "V", "B", "N", "M", "Comma", "Period", "Slash",
                ],
                2.75,
            ),
        ];
        for (r, (keys, first)) in rows.iter().enumerate() {
            if let Some(i) = keys.iter().position(|k| *k == name) {
                return (r as u8, first + i as f32);
            }
        }
        panic!("{name} is not on the letter or digit rows");
    }

    #[test]
    fn the_piano_is_continuous_and_shaped_like_a_piano() {
        let m = KeyMap::default_map(Model::OpXy);
        let host_of = |key: u8| {
            let v: Vec<&String> = m
                .host
                .iter()
                .filter(|(_, a)| **a == Action::Key(key))
                .map(|(n, _)| n)
                .collect();
            assert_eq!(v.len(), 1, "note {key:#x}");
            v[0].clone()
        };
        // semitones from F: F# G# A# C# D# are black
        let black = |n: u8| matches!(n % 12, 1 | 3 | 5 | 8 | 10);
        let notes: Vec<(u8, String)> = (0..NOTE_KEYS).map(|n| (n, host_of(KEY_F3 + n))).collect();
        // Z = F3, B = C4, ] = E5.
        assert_eq!(notes[0].1, "Z");
        assert_eq!(host_of(KEY_C4), "B");
        assert_eq!(notes[23].1, "RightBracket");
        // Two stretches: F3-A#4 (white keys on the bottom row, black on the home row) and
        // B4-E5 (white on the top row, black on the digit row).
        for (n, h) in &notes {
            let (row, _) = place(h);
            let want = match (*n < 18, black(*n)) {
                (true, false) => 3,
                (true, true) => 2,
                (false, false) => 1,
                (false, true) => 0,
            };
            assert_eq!(row, want, "note {n} on {h}");
        }
        // In each stretch the white keys are adjacent keys of their row, left to right, and
        // each black key stands between the white keys either side of it.
        for (lo, hi) in [(0usize, 18usize), (18, 24)] {
            let whites: Vec<f32> = notes[lo..hi]
                .iter()
                .filter(|(n, _)| !black(*n))
                .map(|(_, h)| place(h).1)
                .collect();
            for w in whites.windows(2) {
                assert_eq!(w[1] - w[0], 1.0, "white keys adjacent in {lo}..{hi}");
            }
            for (n, h) in &notes[lo..hi] {
                if black(*n) {
                    let x = place(h).1;
                    let below = place(&notes[usize::from(*n) - 1].1).1;
                    // (the last black key of a stretch: where the next white key would be)
                    let above = match usize::from(*n) + 1 {
                        i if i < hi => place(&notes[i].1).1,
                        _ => below + 1.0,
                    };
                    assert!(below < x && x < above, "{h} between its white keys");
                }
            }
        }
    }

    #[test]
    fn the_volume_starts_at_70_percent() {
        // 0x5999 of 0x7fff is 70 % of the knob's travel; the guest squares it (0.49, -6.2 dB).
        let m = Mapper::new(KeyMap::default_map(Model::OpXy));
        assert_eq!(m.knob(5), Some(DEFAULT_VOLUME));
        assert_eq!((u32::from(DEFAULT_VOLUME) * 100 + 16383) / 32767, 70);
        let g = (f64::from(DEFAULT_VOLUME) / 32768.0).powi(2);
        assert!((20.0 * g.log10() + 6.2).abs() < 0.05, "{g}");
        assert_eq!(
            m.volume_input(),
            Input::Ctl {
                index: 5,
                value: DEFAULT_VOLUME
            }
        );
        // the OS's own rest value is unchanged
        assert_eq!(control_spec(5).unwrap().rest, i16::MAX);
    }

    #[test]
    fn the_editor_assigns_and_clears() {
        let mut m = KeyMap::default_map(Model::OpXy);
        // Bind Escape to PLAY: Space (PLAY's key) is unbound, Escape did nothing before.
        let a = m.assign(Bind::Key(0x33), "Escape");
        assert_eq!(a.was, None);
        assert_eq!(a.unbound, vec!["Space".to_string()]);
        assert_eq!(m.host["Escape"], Action::Key(0x33));
        assert!(!m.host.contains_key("Space"));
        assert_eq!(m.bound(Bind::Key(0x33)), vec!["Escape".to_string()]);
        // Bind Z (F3) to SHIFT: Z's F3 goes, both shifts are unbound.
        let a = m.assign(Bind::Key(KEY_SHIFT), "Z");
        assert_eq!(a.was, Some(Action::Key(KEY_F3)));
        assert_eq!(
            a.unbound,
            vec!["LeftShift".to_string(), "RightShift".to_string()]
        );
        assert!(m.bound(Bind::Key(KEY_F3)).is_empty());
        // Encoder and volume directions.
        let a = m.assign(
            Bind::Encoder {
                index: 2,
                up: false,
            },
            "Space",
        );
        assert_eq!(a.unbound, vec!["PageDown".to_string()]);
        assert_eq!(
            m.host["Space"],
            Action::Encoder {
                index: 2,
                delta: -1
            }
        );
        m.assign(Bind::Volume { up: true }, "PageDown");
        assert_eq!(
            m.host["PageDown"],
            Action::Knob {
                index: 5,
                step: VOLUME_STEP
            }
        );
        assert_eq!(
            Bind::of(&m.host["PageDown"]),
            Some(Bind::Volume { up: true })
        );
        // Clearing removes every key of the thing.
        assert_eq!(m.clear(Bind::Key(0x33)), vec!["Escape".to_string()]);
        assert!(m.bound(Bind::Key(0x33)).is_empty());
        // Labels and the list.
        assert_eq!(Bind::Key(0x0e).label(Model::OpXy), "S1");
        assert_eq!(
            Bind::Encoder { index: 3, up: true }.label(Model::OpXy),
            "E3+"
        );
        assert_eq!(Bind::Volume { up: false }.label(Model::OpXy), "VOL-");
        assert_eq!(Bind::all(Model::OpXy).len(), usize::from(KEYS) + 8 + 2);
        assert_ne!(m, KeyMap::default_map(Model::OpXy));
    }

    #[test]
    fn the_user_map_persists_in_the_mapping_file_format() {
        let dir = std::env::temp_dir().join(format!("emu-xy-keymap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("sub").join("keymap.txt");
        assert_eq!(load_map(&path, Model::OpXy), Ok(None));
        let mut m = KeyMap::default_map(Model::OpXy);
        m.assign(Bind::Key(0x33), "Escape");
        m.clear(Bind::Key(0x00));
        save_map(&path, &m).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with('#') && text.contains("clear = true\n"));
        assert!(text.contains("key.Escape = 0x33\n"));
        assert_eq!(load_map(&path, Model::OpXy).unwrap(), Some(m));
        std::fs::write(&path, "key.A = 72\n").unwrap();
        assert!(load_map(&path, Model::OpXy).unwrap_err().contains("line 1"));
        let _ = std::fs::remove_dir_all(&dir);
        // Where it goes.
        fn env(
            pairs: &'static [(&'static str, &'static str)],
        ) -> impl Fn(&str) -> Option<std::ffi::OsString> {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| std::ffi::OsString::from(*v))
            }
        }
        assert_eq!(
            user_map_path_from(&env(&[("EMU_XY_CONFIG_DIR", "/c"), ("HOME", "/h")])),
            Some("/c/keymap.txt".into())
        );
        // (Windows reads APPDATA, the others HOME)
        let home = user_map_path_from(&env(&[("HOME", "/h"), ("APPDATA", "/h")])).unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(
                home,
                std::path::PathBuf::from("/h/Library/Application Support/emu-xy/keymap.txt")
            );
        } else if cfg!(windows) {
            assert_eq!(home, std::path::PathBuf::from("/h/emu-xy/keymap.txt"));
        } else {
            assert_eq!(
                home,
                std::path::PathBuf::from("/h/.config/emu-xy/keymap.txt")
            );
        }
        assert_eq!(user_map_path_from(&env(&[])), None);
    }

    #[test]
    fn keys_encoders_knobs() {
        let mut m = Mapper::new(KeyMap::default_map(Model::OpXy));
        assert_eq!(
            m.host_key("B", true),
            Some(Input::Key {
                index: KEY_C4,
                down: true
            })
        );
        assert_eq!(
            m.host_key("B", false),
            Some(Input::Key {
                index: KEY_C4,
                down: false
            })
        );
        // Encoders: one signed delta per press, nothing on release; CCW is 0xffff.
        assert_eq!(
            m.host_key("Up", true),
            Some(Input::Ctl { index: 1, value: 1 })
        );
        assert_eq!(m.host_key("Up", false), None);
        assert_eq!(
            m.host_key("Down", true),
            Some(Input::Ctl {
                index: 1,
                value: 0xffff
            })
        );
        // Controls: absolute values, clamped to their range; 5 starts at 70 % (0x5999).
        m.map.host.insert(
            "Tab".into(),
            Action::Knob {
                index: 5,
                step: 2048,
            },
        );
        m.map.host.insert(
            "CapsLock".into(),
            Action::Knob {
                index: 5,
                step: -2048,
            },
        );
        assert_eq!(
            m.host_key("Tab", true),
            Some(Input::Ctl {
                index: 5,
                value: 0x6199
            })
        );
        assert_eq!(
            m.host_key("CapsLock", true),
            Some(Input::Ctl {
                index: 5,
                value: 0x5999
            })
        );
        for _ in 0..40 {
            m.host_key("Tab", true);
        }
        assert_eq!(m.knob(5), Some(0x7fff));
        for _ in 0..40 {
            m.host_key("CapsLock", true);
        }
        assert_eq!(
            m.host_key("CapsLock", true),
            Some(Input::Ctl { index: 5, value: 0 })
        );
        assert_eq!(m.knob(13), Some(0));
        assert_eq!(m.knob(4), None);
        // A control index outside 5-13 sends nothing and leaves control 5 alone.
        m.map
            .host
            .insert("Tab".into(), Action::Knob { index: 4, step: 1 });
        assert_eq!(m.host_key("Tab", true), None);
        assert_eq!(m.knob(5), Some(0));
        m.map.midi_cc.insert(1, 14);
        assert_eq!(m.midi(&[0xb0, 1, 64]), None);
        assert_eq!(m.knob(14), None);
        assert_eq!(m.host_key("NumLock", true), None);
    }

    #[test]
    fn controls_rest_and_ranges() {
        // Rest values: volume at the window's 70 %, no bend, the 8-10 values at 0, 11-13 at 0; never 0x8000,
        // which psoc_poll reads as -32768 (full volume by the square, a saturated 8-10 value).
        let mut m = Mapper::new(KeyMap::default_map(Model::OpXy));
        let rest: Vec<_> = CONTROLS.map(|i| m.knob(i).unwrap()).collect();
        assert_eq!(rest, [DEFAULT_VOLUME, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(control_spec(4), None);
        assert_eq!(control_spec(14), None);
        // 8-10 stop at the range key_value_event does not saturate.
        m.map.host.insert(
            "Tab".into(),
            Action::Knob {
                index: 8,
                step: -100,
            },
        );
        m.map.host.insert(
            "CapsLock".into(),
            Action::Knob {
                index: 10,
                step: 100,
            },
        );
        for _ in 0..10 {
            m.host_key("Tab", true);
            m.host_key("CapsLock", true);
        }
        assert_eq!(m.knob(8), Some((-511i16) as u16));
        assert_eq!(m.knob(10), Some(511));
        assert_eq!(
            m.host_key("Tab", true),
            Some(Input::Ctl {
                index: 8,
                value: (-511i16) as u16
            })
        );
        // CCs scale over each control's range: 0 -> min, 127 -> max.
        m.map.midi_cc.insert(1, 6);
        m.map.midi_cc.insert(2, 9);
        assert_eq!(
            m.midi(&[0xb0, 1, 0]),
            Some(Input::Ctl { index: 6, value: 0 })
        );
        assert_eq!(
            m.midi(&[0xb0, 1, 127]),
            Some(Input::Ctl {
                index: 6,
                value: 0x7fff
            })
        );
        assert_eq!(
            m.midi(&[0xb0, 2, 0]),
            Some(Input::Ctl {
                index: 9,
                value: (-511i16) as u16
            })
        );
        assert_eq!(
            m.midi(&[0xb0, 2, 127]),
            Some(Input::Ctl {
                index: 9,
                value: 511
            })
        );
    }

    #[test]
    fn turn_keeps_a_remainder_per_encoder() {
        let mut m = Mapper::new(KeyMap::default_map(Model::OpXy));
        assert_eq!(m.turn(2, 0.6), None);
        assert_eq!(m.turn(3, 0.6), None);
        assert_eq!(m.turn(2, 0.6), Some(Input::Ctl { index: 2, value: 1 }));
        assert_eq!(
            m.turn(3, -2.0),
            Some(Input::Ctl {
                index: 3,
                value: (-1i16) as u16
            })
        );
        assert_eq!(m.turn(0, 5.0), None);
        assert_eq!(m.turn(5, 5.0), None);
    }

    #[test]
    fn set_control_clamps_and_skips_repeats() {
        let mut m = Mapper::new(KeyMap::default_map(Model::OpXy));
        // The volume starts at 70 %: setting it there again sends nothing.
        assert_eq!(m.set_control(5, i32::from(DEFAULT_VOLUME)), None);
        assert_eq!(
            m.set_control(5, 0x4000),
            Some(Input::Ctl {
                index: 5,
                value: 0x4000
            })
        );
        assert_eq!(m.knob(5), Some(0x4000));
        assert_eq!(
            m.set_control(5, -9),
            Some(Input::Ctl { index: 5, value: 0 })
        );
        assert_eq!(m.set_control(5, -9), None);
        assert_eq!(m.set_control(4, 1), None);
    }

    #[test]
    fn legend_labels_from_the_live_map() {
        let mut m = KeyMap::default_map(Model::OpXy);
        assert_eq!(m.key_labels(KEY_C4), vec!["B"]);
        assert_eq!(m.key_labels(KEY_SHIFT), vec!["SHFT"]);
        assert_eq!(m.key_labels(0x27), vec!["L"]);
        assert_eq!(m.key_labels(0x0e), vec!["1"]);
        assert_eq!(m.key_labels(0x05), vec!["\\"]);
        assert_eq!(m.key_labels(0x0d), vec!["KP4"]);
        assert_eq!(m.key_labels(0x06), vec!["F1"]);
        assert_eq!(m.key_labels(0x34), vec!["BKSP"]);
        assert_eq!(
            m.encoder_labels(1),
            vec![("UP".to_string(), 1), ("DOWN".to_string(), -1)]
        );
        m.host.insert("Tab".into(), Action::Key(KEY_C4));
        assert_eq!(m.key_labels(KEY_C4), vec!["B", "TAB"]);
        assert_eq!(host_label("F12"), "F12");
        // Every default label fits a key button at scale 1 (28 pixels).
        for k in 0..KEYS {
            for l in KeyMap::default_map(Model::OpXy).key_labels(k) {
                assert!(crate::font::text_width(&l, 1) <= 28, "{l}");
            }
        }
    }

    #[test]
    fn wheel_carries_fractions() {
        let mut m = Mapper::new(KeyMap::default_map(Model::OpXy));
        assert_eq!(m.wheel(0.5), None);
        assert_eq!(m.wheel(0.6), Some(Input::Ctl { index: 1, value: 1 }));
        assert_eq!(
            m.wheel(-3.0),
            Some(Input::Ctl {
                index: 1,
                value: (-2i16) as u16
            })
        );
        m.map.wheel_encoder = 0;
        assert_eq!(m.wheel(5.0), None);
    }

    #[test]
    fn midi_notes_and_ccs() {
        let mut m = Mapper::new(KeyMap::default_map(Model::OpXy));
        // MIDI 60 (C4) is key 0x21; 53 (F3) is 0x1a, 76 (E5) is 0x31.
        assert_eq!(
            m.midi(&[0x90, 60, 100]),
            Some(Input::Key {
                index: KEY_C4,
                down: true
            })
        );
        // Velocity 0 is a note off; channel is ignored.
        assert_eq!(
            m.midi(&[0x93, 60, 0]),
            Some(Input::Key {
                index: KEY_C4,
                down: false
            })
        );
        assert_eq!(
            m.midi(&[0x80, 53, 64]),
            Some(Input::Key {
                index: KEY_F3,
                down: false
            })
        );
        assert_eq!(
            m.midi(&[0x90, 76, 1]),
            Some(Input::Key {
                index: 0x31,
                down: true
            })
        );
        // Outside F3..E5 nothing is sent (never a non-note key).
        assert_eq!(m.midi(&[0x90, 52, 100]), None);
        assert_eq!(m.midi(&[0x90, 77, 100]), None);
        assert_eq!(
            m.midi(&[0xb0, 70, 127]),
            Some(Input::Ctl {
                index: 5,
                value: 0x7fff
            })
        );
        assert_eq!(
            m.midi(&[0xb0, 78, 0]),
            Some(Input::Ctl {
                index: 13,
                value: 0x8000
            })
        );
        assert_eq!(
            m.midi(&[0xb0, 73, 64]),
            Some(Input::Ctl { index: 8, value: 4 })
        );
        // CC 64 is -511 + 1022 * 64 / 127 = 4, next to control 8's rest value 0.
        assert_eq!(m.knob(8), Some(4));
        assert_eq!(m.midi(&[0xb0, 79, 64]), None);
        assert_eq!(m.midi(&[0xf8]), None);
        assert_eq!(m.midi(&[]), None);
        m.map.midi_notes.insert(60, KEY_SHIFT);
        assert_eq!(
            m.midi(&[0x90, 60, 1]),
            Some(Input::Key {
                index: KEY_SHIFT,
                down: true
            })
        );
    }

    #[test]
    fn the_tx6_has_its_own_keys_controls_and_ccs() {
        let k = keys(Model::Tx6);
        assert_eq!(k.labels.len(), usize::from(k.count));
        let mut m = Mapper::new(KeyMap::default_map(Model::Tx6));
        for i in 0..k.count {
            assert_eq!(m.map.bound(Bind::Key(i)).len(), 1, "{i}");
        }
        for b in Bind::all(Model::Tx6) {
            assert_eq!(Bind::of(&b.action()), Some(b));
            assert!(!m.map.bound(b).is_empty(), "{b:?}");
        }
        // a fader by its key and by MIDI, a knob by MIDI; no note is a key
        let ctl = |index, value| Some(Input::Ctl { index, value });
        assert_eq!(m.host_key("W", true), ctl(33, 8));
        assert_eq!(m.host_key("S", true), ctl(33, 0));
        assert_eq!(m.host_key("S", false), None);
        assert_eq!(m.midi(&[0xb0, 71, 127]), ctl(33, 255));
        assert_eq!(m.midi(&[0xb0, 76, 0]), ctl(40, 0));
        assert_eq!(m.midi(&[0xb0, 93, 127]), ctl(57, 255));
        assert_eq!(m.midi(&[0x90, 60, 100]), None);
        // its map file reads back, and says no to what the unit does not have
        let t = m.map.to_text();
        assert_eq!(KeyMap::parse(&t, Model::Tx6), Ok(m.map));
        assert!(KeyMap::parse("midi.cc.20 = 5", Model::Tx6).is_err());
        assert!(KeyMap::parse("midi.cc.20 = 32", Model::OpXy).is_err());
    }

    #[test]
    fn the_op1_fields_keys() {
        let k = keys(Model::Op1Field);
        assert_eq!(k.labels.len(), usize::from(k.count));
        // each key has a host key, SHIFT two
        let m = KeyMap::default_map(Model::Op1Field);
        for i in 0..k.count {
            let n = if i == k.shift { 2 } else { 1 };
            assert_eq!(m.bound(Bind::Key(i)).len(), n, "{i:#x}");
        }
        // the piano is on the same host keys as the OP-XY's, note for note
        let xy = KeyMap::default_map(Model::OpXy);
        for (a, b) in k.notes.iter().zip(keys(Model::OpXy).notes) {
            assert_eq!(m.bound(Bind::Key(*a)), xy.bound(Bind::Key(*b)));
            let label = |m, k| Bind::Key(k).label(m);
            assert_eq!(label(Model::Op1Field, *a), label(Model::OpXy, *b));
        }
        for n in 1..=4u8 {
            assert_eq!(k.labels[usize::from(k.encoder_key(n))], format!("E{n}"));
            assert_eq!(k.encoder_of(k.encoder_key(n)), Some(n));
        }
        // MIDI plays them by note, and nothing outside the two octaves
        let mut p = Mapper::new(m.clone());
        for (n, &index) in k.notes.iter().enumerate() {
            let want = Input::Key { index, down: true };
            assert_eq!(p.midi(&[0x90, MIDI_F3 + n as u8, 1]), Some(want));
        }
        assert_eq!(p.midi(&[0x90, MIDI_F3 + NOTE_KEYS, 1]), None);
        // a file for it: its own numbers, and no key it does not have
        assert_eq!(KeyMap::parse(&m.to_text(), Model::Op1Field), Ok(m));
        assert!(KeyMap::parse("key.A = 57\n", Model::Op1Field).is_ok());
        assert!(KeyMap::parse("key.A = 58\n", Model::Op1Field).is_err());
    }

    #[test]
    fn mapping_file() {
        let m = KeyMap::parse(
            "# over the defaults\n key.Tab = 0x40\nenc.W = 3:-5 # comment\nknob.X = 0xd:+100\n\
             key.Q = none\nwheel = 0\nmidi.note_base = none\nmidi.note.36 = 0x37\nmidi.cc.74 = 9\n",
            Model::OpXy,
        )
        .unwrap();
        assert_eq!(m.host["Tab"], Action::Key(0x40));
        assert_eq!(
            m.host["W"],
            Action::Encoder {
                index: 3,
                delta: -5
            }
        );
        assert_eq!(
            m.host["X"],
            Action::Knob {
                index: 13,
                step: 100
            }
        );
        assert!(!m.host.contains_key("Q"));
        assert!(m.host.contains_key("E"));
        assert_eq!(
            KeyMap::parse("knob.A = 5:1\n", Model::OpXy).unwrap().host["A"],
            Action::Knob { index: 5, step: 1 }
        );
        assert_eq!((m.wheel_encoder, m.midi_note_base), (0, None));
        assert_eq!(m.midi_notes[&36], 0x37);
        assert_eq!(m.midi_cc[&74], 9);
        let c = KeyMap::parse("clear = true\nkey.A = 1\n", Model::OpXy).unwrap();
        assert_eq!(c.host.len(), 1);
        for bad in [
            "key.A = 72",
            "enc.A = 5:1",
            "knob.A = 4:1",
            "knob.A = 14:1",
            "midi.cc.1 = 4",
            "nonsense",
            "foo = 1",
            "key. = 1",
        ] {
            let e = KeyMap::parse(&format!("\n{bad}\n"), Model::OpXy).unwrap_err();
            assert_eq!(e.line, 2, "{bad}");
        }
    }

    #[test]
    fn to_text_round_trips() {
        let d = KeyMap::default_map(Model::OpXy);
        assert_eq!(KeyMap::parse(&d.to_text(), Model::OpXy).unwrap(), d);
        let mut e = d.clone();
        e.midi_note_base = None;
        e.midi_notes.insert(1, 2);
        assert_eq!(KeyMap::parse(&e.to_text(), Model::OpXy).unwrap(), e);
    }
}
