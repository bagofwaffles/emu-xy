//! The machine that is a TX-6: what the platform asks of it. `tx6::Machine` is the one that runs
//! the firmware; [`FakeUnit`] shows what is done to it, for the tests and `--fake-device tx-6`.

use tx6_face::face::{BUTTONS, DOTS, KNOB_ROWS};
use tx6_face::Look;

const TRACKS: usize = tx6_face::face::TRACKS;

/// The machine's clock: its time goes in the Blackfin's cycles.
pub const HZ: u64 = 400_000_000;
/// Frames of sound a second, in and out.
pub const RATE: u32 = 48_000;
/// Channels that come out: left and right of main, aux and cue.
pub const OUTS: usize = 6;

/// The sockets' numbers for [`Unit::jack`] after the tracks' inputs.
pub const MAIN_JACK: usize = 6;

/// The Blackfin's cycles since the last look, and whether the unit is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Load {
    pub busy: u64,
    pub idle: u64,
}

/// A TX-6. It stays on the thread that made it.
pub trait Unit {
    /// Lets about so many cycles go by; `false` when the machine has halted.
    fn run(&mut self, cycles: u64) -> bool;
    /// Why it has halted, if it has.
    fn halted(&self) -> Option<String>;
    fn cycles(&self) -> u64;
    /// The supply off and on; what the flash holds stays.
    fn reset(&mut self);
    /// Tracks 0 to 5, then the encoder, FX I, FX II, shift, aux, cue.
    fn button(&mut self, index: usize, down: bool);
    fn knob(&mut self, row: usize, track: usize, value: u8);
    fn fader(&mut self, track: usize, value: u8);
    /// The encoder, 1024 counts to a turn.
    fn turn(&mut self, counts: i32);
    /// A plug: 0 to 5 the tracks' inputs, 6 main, 7 cue, 8 aux.
    fn jack(&mut self, index: usize, there: bool);
    fn power_switch(&mut self, on: bool);
    /// What the fuel gauge says.
    fn battery(&mut self, percent: i32, temp_c: i32, milliamp: i32, millivolt: i32);
    /// A charger in the USB-C socket, or none.
    fn charger(&mut self, there: bool);
    /// A computer in the USB-C socket, or none.
    fn computer(&mut self, there: bool);
    /// How it looks, its controls included.
    fn look(&self) -> Look;
    /// Takes the frames that have come out since the last time, as many as fit.
    fn sound_out(&mut self, frames: &mut [[f32; OUTS]]) -> usize;
    /// Gives a track's input its next frames.
    fn sound_in(&mut self, track: usize, frames: &[[f32; 2]]);
    /// MIDI from the computer in the socket.
    fn midi_in(&mut self, bytes: &[u8]);
    fn midi_out(&mut self, bytes: &mut [u8]) -> usize;
    /// What it keeps without power: each memory's file name and what it holds.
    fn memories(&self) -> Vec<(&'static str, &[u8])>;
    fn load(&mut self) -> Load;
}

/// A stand-in without a firmware: its lights and its display show its controls, and a track's
/// tone or sound comes out at the volume of its fader.
#[derive(Default)]
pub struct FakeUnit {
    cycles: u64,
    look: Look,
    switch: bool,
    computer: bool,
    /// Which jacks have a plug.
    pub jacks: [bool; 9],
    pub charging: bool,
    /// Percent.
    pub charge: i32,
    /// How often it was started again.
    pub resets: u32,
    fed: [std::collections::VecDeque<[f32; 2]>; TRACKS],
    out: Vec<[f32; OUTS]>,
    midi: Vec<u8>,
    memory: Vec<u8>,
    load: Load,
}

impl FakeUnit {
    /// It is switched on.
    pub fn new() -> FakeUnit {
        FakeUnit {
            switch: true,
            memory: vec![0xff; 64],
            ..FakeUnit::default()
        }
    }

    fn draw(&mut self) {
        let l = &mut self.look;
        l.display_on = self.switch;
        l.side = if self.charging {
            [90, 40, 0]
        } else {
            [0, 60, 0]
        };
        l.pixel = Look::default().pixel;
        for track in 0..TRACKS {
            let v = l.fader[track];
            let lit = usize::from(v).div_ceil(52);
            l.row[track] = std::array::from_fn(|dot| [0, if DOTS - dot <= lit { 50 } else { 0 }]);
            l.track[track] = if self.jacks[track] {
                [40, 40, 40]
            } else {
                [0; 3]
            };
            // a bar for each fader, and a point for each knob
            let tall = usize::from(v) * 40 / 255;
            for y in 62 - tall..63 {
                for x in 0..5 {
                    l.pixel[y][2 + track * 8 + x] = 1;
                }
            }
            for row in 0..KNOB_ROWS {
                let x = usize::from(l.knob[row][track]) * 5 / 255;
                l.pixel[3 + row * 5][1 + track * 8 + x] = 1;
            }
        }
        if !self.switch {
            l.row = Default::default();
            l.track = Default::default();
            l.side = [0; 3];
        }
    }
}

impl Unit for FakeUnit {
    fn run(&mut self, cycles: u64) -> bool {
        let frames = |c: u64| c * u64::from(RATE) / HZ;
        let n = frames(self.cycles + cycles) - frames(self.cycles);
        self.cycles += cycles;
        self.load.busy += cycles / 2;
        self.load.idle += cycles - cycles / 2;
        for _ in 0..n {
            let mut f = [0.0; OUTS];
            for (track, fed) in self.fed.iter_mut().enumerate() {
                let s = fed.pop_front().unwrap_or_default();
                let g = f32::from(self.look.fader[track]) / 255.0;
                for side in 0..2 {
                    if self.switch {
                        f[side] += s[side] * g;
                        f[4 + side] += s[side];
                    }
                }
            }
            self.out.push(f);
        }
        let last = self.out.len().saturating_sub(RATE as usize);
        self.out.drain(..last);
        self.draw();
        true
    }

    fn halted(&self) -> Option<String> {
        None
    }

    fn cycles(&self) -> u64 {
        self.cycles
    }

    fn reset(&mut self) {
        self.resets += 1;
    }

    fn button(&mut self, index: usize, down: bool) {
        if index < BUTTONS {
            self.look.held[index] = down;
            self.memory[index] = u8::from(down);
        }
    }

    fn knob(&mut self, row: usize, track: usize, value: u8) {
        self.look.knob[row][track] = value;
    }

    fn fader(&mut self, track: usize, value: u8) {
        self.look.fader[track] = value;
    }

    fn turn(&mut self, counts: i32) {
        self.look.encoder += counts;
    }

    fn jack(&mut self, index: usize, there: bool) {
        self.jacks[index] = there;
        if index == MAIN_JACK {
            self.look.adapter = there;
        }
    }

    fn power_switch(&mut self, on: bool) {
        self.switch = on;
        self.look.power = on;
    }

    fn battery(&mut self, percent: i32, _temp_c: i32, _milliamp: i32, _millivolt: i32) {
        self.charge = percent;
    }

    fn charger(&mut self, there: bool) {
        self.charging = there;
    }

    fn computer(&mut self, there: bool) {
        self.computer = there;
    }

    fn look(&self) -> Look {
        self.look.clone()
    }

    fn sound_out(&mut self, frames: &mut [[f32; OUTS]]) -> usize {
        let n = self.out.len().min(frames.len());
        frames[..n].copy_from_slice(&self.out[..n]);
        self.out.drain(..n);
        n
    }

    fn sound_in(&mut self, track: usize, frames: &[[f32; 2]]) {
        self.fed[track].extend(frames);
    }

    /// It says what it hears.
    fn midi_in(&mut self, bytes: &[u8]) {
        if self.computer {
            self.midi.extend_from_slice(bytes);
        }
    }

    fn midi_out(&mut self, bytes: &mut [u8]) -> usize {
        let n = self.midi.len().min(bytes.len());
        bytes[..n].copy_from_slice(&self.midi[..n]);
        self.midi.drain(..n);
        n
    }

    fn memories(&self) -> Vec<(&'static str, &[u8])> {
        vec![("flash.bin", &self.memory)]
    }

    fn load(&mut self) -> Load {
        std::mem::take(&mut self.load)
    }
}
