//! The TX-6 in the window (`docs/frontend.md`, "The TX-6"): the numbers its controls have as
//! [`Input`]s, what the window is told of it ([`State`]), the machine behind it ([`unit::Unit`])
//! and the [`platform::Tx6Platform`] that runs that machine on the emulation thread.
//!
//! Its controls are the inputs the other units have. An [`Input::Key`] is a button, or one of two
//! things that go there and back at each press ([`MAIN_PLUG`], [`POWER`]). An [`Input::Ctl`]
//! turns the encoder ([`TURN`], [`TURN_FINE`]), moves a fader or a knob to a place ([`FADERS`],
//! [`KNOBS`]), or changes what is plugged in ([`SOCKET`], [`LISTEN`], [`BATTERY`], [`SOURCES`]).
//! So the key map, MIDI and the messages between the processes carry them as they are.

use std::ops::Range;

use devices::script::Input;
use tx6_face::face::{BUTTONS, KNOB_ROWS};
pub use tx6_face::{Control, Finish, Look};

pub mod kept;
pub mod machine;
pub mod midi_stream;
pub mod platform;
pub mod source;
pub mod unit;
pub mod wave;

/// How many tracks it has.
pub const TRACKS: u8 = tx6_face::face::TRACKS as u8;

/// The keys: the tracks' buttons are 0 to 5.
pub const ENCODER: u8 = tx6_face::face::ENCODER as u8;
pub const FX_1: u8 = tx6_face::face::FX_1 as u8;
pub const FX_2: u8 = tx6_face::face::FX_2 as u8;
pub const SHIFT: u8 = tx6_face::face::SHIFT as u8;
pub const AUX: u8 = tx6_face::face::AUX as u8;
pub const CUE: u8 = tx6_face::face::CUE as u8;
/// Puts the adapter into the main output, or takes it out.
pub const MAIN_PLUG: u8 = BUTTONS as u8;
/// Moves the power switch.
pub const POWER: u8 = MAIN_PLUG + 1;
/// How many keys there are.
pub const KEYS: u8 = POWER + 1;

/// The control that turns the encoder by steps, clockwise when positive.
pub const TURN: u8 = 1;
/// The same by the encoder's own counts, 1024 to a turn.
pub const TURN_FINE: u8 = 2;
/// What is in the USB-C socket: [`Socket`] by its number.
pub const SOCKET: u8 = 20;
/// Which output is heard: [`Listen`] by its number.
pub const LISTEN: u8 = 21;
/// The battery's charge, percent.
pub const BATTERY: u8 = 22;
/// What is at the first track's input, the others' after it: [`Plug`] by its number.
pub const SOURCE: u8 = 24;
/// The tracks' inputs.
pub const SOURCES: Range<u8> = SOURCE..SOURCE + TRACKS;
/// The first track's fader; the others' follow it. 0 is the lowest place, 255 the highest.
pub const FADER: u8 = 32;
/// The faders.
pub const FADERS: Range<u8> = FADER..FADER + TRACKS;
/// The first track's topmost knob: a row of tracks after the other.
pub const KNOB: u8 = 40;
/// The knobs.
pub const KNOBS: Range<u8> = KNOB..KNOB + TRACKS * KNOB_ROWS as u8;

/// The faders, then the knobs.
pub const CONTROLS: [u8; 24] = {
    let mut all = [0; 24];
    let mut i = 0;
    while i < all.len() {
        all[i] = if i < TRACKS as usize {
            FADER + i as u8
        } else {
            KNOB + i as u8 - TRACKS
        };
        i += 1;
    }
    all
};

/// The encoder's counts in one of its steps.
pub const STEP_COUNTS: i32 = 26;

/// The control of a knob.
pub fn knob(row: usize, track: usize) -> u8 {
    KNOB + row as u8 * TRACKS + track as u8
}

/// What is in the USB-C socket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Socket {
    #[default]
    Empty,
    Charger,
    /// A computer, which has the unit as a disk, a sound card and a MIDI device.
    Computer,
}

impl Socket {
    pub const ALL: [Socket; 3] = [Socket::Empty, Socket::Charger, Socket::Computer];

    pub fn name(self) -> &'static str {
        match self {
            Socket::Empty => "empty",
            Socket::Charger => "charger",
            Socket::Computer => "computer",
        }
    }

    pub fn of(n: u16) -> Option<Socket> {
        Socket::ALL.get(usize::from(n)).copied()
    }
}

/// The output that is heard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Listen {
    #[default]
    Main,
    Aux,
    Cue,
}

impl Listen {
    pub const ALL: [Listen; 3] = [Listen::Main, Listen::Aux, Listen::Cue];

    pub fn name(self) -> &'static str {
        match self {
            Listen::Main => "main",
            Listen::Aux => "aux",
            Listen::Cue => "cue",
        }
    }

    pub fn of(n: u16) -> Option<Listen> {
        Listen::ALL.get(usize::from(n)).copied()
    }
}

/// What is at a track's input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Plug {
    /// Nothing.
    #[default]
    Nothing,
    /// A plug, and silence.
    Silence,
    /// A plug with a tone, another one for each track ([`source::tone_hz`]).
    Tone,
    /// A plug with a sound file, over and over.
    File,
}

impl Plug {
    pub const ALL: [Plug; 4] = [Plug::Nothing, Plug::Silence, Plug::Tone, Plug::File];

    pub fn name(self) -> &'static str {
        match self {
            Plug::Nothing => "nothing",
            Plug::Silence => "silence",
            Plug::Tone => "tone",
            Plug::File => "file",
        }
    }

    pub fn of(n: u16) -> Option<Plug> {
        Plug::ALL.get(usize::from(n)).copied()
    }
}

/// How the unit is and what is plugged in, for the window.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub look: Look,
    pub socket: Socket,
    pub listen: Listen,
    pub plugs: [Plug; TRACKS as usize],
    /// Percent.
    pub battery: u8,
}

impl Default for State {
    fn default() -> State {
        State {
            look: Look::default(),
            socket: Socket::default(),
            listen: Listen::default(),
            plugs: Default::default(),
            battery: 80,
        }
    }
}

impl State {
    /// How a fader or a knob stands.
    pub fn place(&self, control: u8) -> Option<u8> {
        if FADERS.contains(&control) {
            return Some(self.look.fader[usize::from(control - FADER)]);
        }
        let i = usize::from(control.checked_sub(KNOB)?);
        let row = self.look.knob.get(i / usize::from(TRACKS))?;
        Some(row[i % usize::from(TRACKS)])
    }
}

/// The key a control of the face is, or the control that is moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Works {
    Key(u8),
    /// A knob or a fader.
    Moves(u8),
    /// The encoder: it turns, and is the key [`ENCODER`].
    Turns,
}

/// What a control of the drawing is as an input.
pub fn works(c: Control) -> Works {
    match c {
        Control::Knob { row, track } => Works::Moves(knob(row, track)),
        Control::Fader(track) => Works::Moves(FADER + track as u8),
        Control::Button(i) => Works::Key(i as u8),
        Control::Encoder => Works::Turns,
        Control::Power => Works::Key(POWER),
        Control::Main => Works::Key(MAIN_PLUG),
    }
}

/// The control of the drawing that the key or control `index` is.
pub fn control_of(works: Works) -> Option<Control> {
    Some(match works {
        Works::Key(ENCODER) | Works::Turns => Control::Encoder,
        Works::Key(POWER) => Control::Power,
        Works::Key(MAIN_PLUG) => Control::Main,
        Works::Key(i) if i < MAIN_PLUG => Control::Button(usize::from(i)),
        Works::Moves(c) if FADERS.contains(&c) => Control::Fader(usize::from(c - FADER)),
        Works::Moves(c) if KNOBS.contains(&c) => {
            let i = usize::from(c - KNOB);
            Control::Knob {
                row: i / usize::from(TRACKS),
                track: i % usize::from(TRACKS),
            }
        }
        _ => return None,
    })
}

/// `look` with an input done to it: what the window shows until the unit's own state comes.
pub fn show(look: &mut Look, input: &Input) {
    match *input {
        Input::Key { index, down } => {
            if let Some(h) = look.held.get_mut(usize::from(index)) {
                *h = down;
            }
            look.adapter ^= down && index == MAIN_PLUG;
            look.power ^= down && index == POWER;
        }
        Input::Ctl { index, value } if index == TURN || index == TURN_FINE => {
            let by = if index == TURN { STEP_COUNTS } else { 1 };
            look.encoder += i32::from(value as i16) * by;
        }
        Input::Ctl { index, value } => match control_of(Works::Moves(index)) {
            Some(Control::Fader(t)) => look.fader[t] = value.min(255) as u8,
            Some(Control::Knob { row, track }) => look.knob[row][track] = value.min(255) as u8,
            _ => {}
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_of_the_drawing_is_an_input_and_back() {
        let mut all = vec![Control::Encoder, Control::Power, Control::Main];
        all.extend((0..BUTTONS).filter(|&i| i != 6).map(Control::Button));
        for track in 0..6 {
            all.push(Control::Fader(track));
            all.extend((0..KNOB_ROWS).map(|row| Control::Knob { row, track }));
        }
        for c in all {
            assert_eq!(control_of(works(c)), Some(c));
            if let Works::Moves(i) = works(c) {
                assert!(CONTROLS.contains(&i));
                assert!(State::default().place(i).is_some(), "{c:?}");
            }
        }
        assert_eq!(control_of(Works::Key(KEYS)), None);
        assert_eq!(control_of(Works::Moves(KNOBS.end)), None);
        assert_eq!(State::default().place(KNOBS.end), None);
    }

    #[test]
    fn an_input_shows_at_once() {
        let mut l = Look::default();
        show(
            &mut l,
            &Input::Key {
                index: CUE,
                down: true,
            },
        );
        show(
            &mut l,
            &Input::Ctl {
                index: knob(2, 5),
                value: 9,
            },
        );
        show(
            &mut l,
            &Input::Ctl {
                index: FADER + 1,
                value: 255,
            },
        );
        show(
            &mut l,
            &Input::Ctl {
                index: SOCKET,
                value: 1,
            },
        );
        assert!(l.held[11] && l.knob[2][5] == 9 && l.fader[1] == 255);
    }
}
