//! What is plugged into the tracks' inputs.

use std::path::PathBuf;
use std::sync::Arc;

use super::unit::{Unit, HZ, RATE};
use super::wave::Wave;
use super::Plug;

/// What stands at a track's input.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Source {
    /// No plug.
    #[default]
    Nothing,
    /// A plug, and silence.
    Silence,
    /// A tone, for each track another ([`tone_hz`]).
    Tone,
    /// A sound, over and over, and the file it is from.
    Wave(Arc<Wave>, PathBuf),
}

impl Source {
    /// Which of the kinds it is.
    pub fn plug(&self) -> Plug {
        match self {
            Source::Nothing => Plug::Nothing,
            Source::Silence => Plug::Silence,
            Source::Tone => Plug::Tone,
            Source::Wave(..) => Plug::File,
        }
    }
}

/// The tone of a track (0 to 5): 220 Hz and its next multiples, so that each can be told apart.
pub fn tone_hz(track: usize) -> f64 {
    220.0 * (track + 1) as f64
}

/// How loud the tones are: -18 dB against the most.
pub const TONE_LEVEL: f32 = 0.125_892_5;

/// How far ahead of the unit an input is filled, in frames: more than a piece of its time.
const AHEAD: u64 = 480;

/// One input: its source and how far that has been given to the unit.
#[derive(Debug, Default)]
struct Input {
    source: Source,
    /// The frame of the unit's clock up to which it has been given.
    given: u64,
    /// The next frame of the source.
    at: u64,
}

impl Input {
    /// The next frames up to `until`, the unit being at `now`.
    fn next(&mut self, track: usize, now: u64, until: u64, out: &mut Vec<[f32; 2]>) {
        out.clear();
        self.given = self.given.max(now);
        let n = until.saturating_sub(self.given);
        match &self.source {
            Source::Nothing | Source::Silence => {}
            Source::Tone => {
                let step = tone_hz(track) / f64::from(RATE) * std::f64::consts::TAU;
                out.extend((self.at..self.at + n).map(|i| {
                    // a whole number of its periods is in a second
                    let i = (i % u64::from(RATE)) as f64;
                    [(step * i).sin() as f32 * TONE_LEVEL; 2]
                }));
            }
            Source::Wave(w, _) => {
                let len = w.frames.len() as u64;
                out.extend((self.at..self.at + n).map(|i| w.frames[(i % len) as usize]));
            }
        }
        self.given += n;
        self.at += n;
    }
}

/// The six inputs.
#[derive(Debug, Default)]
pub struct Inputs {
    all: [Input; 6],
    buffer: Vec<[f32; 2]>,
}

impl Inputs {
    /// Puts something else at a track's input, with its plug.
    pub fn set(&mut self, m: &mut dyn Unit, track: usize, source: Source) {
        let there = |s: &Source| *s != Source::Nothing;
        let Some(input) = self.all.get_mut(track) else {
            return;
        };
        if there(&input.source) != there(&source) {
            m.jack(track, there(&source));
        }
        input.source = source;
        input.at = 0;
    }

    /// What is at each input.
    pub fn plugs(&self) -> [Plug; 6] {
        std::array::from_fn(|i| self.all[i].source.plug())
    }

    /// Gives every input its next frames: before each piece of the unit's time.
    pub fn feed(&mut self, m: &mut dyn Unit) {
        let now = m.cycles() * u64::from(RATE) / HZ;
        for (track, input) in self.all.iter_mut().enumerate() {
            input.next(track, now, now + AHEAD, &mut self.buffer);
            if !self.buffer.is_empty() {
                m.sound_in(track, &self.buffer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(n: usize) -> Source {
        let frames = (0..n).map(|i| [i as f32, -(i as f32)]).collect();
        Source::Wave(Arc::new(Wave { frames }), PathBuf::new())
    }

    #[test]
    fn a_sound_goes_on_from_piece_to_piece_and_begins_again() {
        let mut input = Input {
            source: wave(7),
            ..Input::default()
        };
        let (mut out, mut all) = (Vec::new(), Vec::new());
        for now in [0, 3, 5, 5, 11] {
            input.next(0, now, now + 6, &mut out);
            all.extend(out.iter().map(|f| f[0] as usize));
        }
        assert_eq!(all.len(), 17, "each frame of the clock once");
        assert!(all.iter().enumerate().all(|(i, &v)| v == i % 7));
        // the unit went on without it: it goes on from there, and nothing is made up for
        input.next(0, 1000, 1006, &mut out);
        assert_eq!(out.len(), 6);
    }

    #[test]
    fn a_tone_has_no_step_at_the_second() {
        let mut input = Input {
            source: Source::Tone,
            ..Input::default()
        };
        let mut out = Vec::new();
        input.next(2, 0, u64::from(RATE) + 100, &mut out);
        let most = out
            .windows(2)
            .map(|w| (w[1][0] - w[0][0]).abs())
            .fold(0.0, f32::max);
        let step = (tone_hz(2) / f64::from(RATE) * std::f64::consts::TAU) as f32 * TONE_LEVEL;
        assert!(most <= step * 1.001, "{most} {step}");
    }
}
