//! A stand-in machine so the window, audio and input paths run before the real adapter exists.
//!
//! - **Display:** a test pattern drawn in UI coordinates and written to the GRAM through the
//!   same mapping the view reads with (`MADCTL 0x98`, the firmware's): a "FAKE PLATFORM" label
//!   anchored at the top left (a wrong rotation or mirror shows), colour bars, a grey ramp, a
//!   cursor moving with guest time, and a square per held key.
//! - **Audio:** 48 kHz stereo; each held key plays a sine (220 Hz × 2^(index/12)); control 5
//!   (`0x45` index 5, the OS's volume; 0..0x7fff, [`crate::keymap::control_spec`]) is the level;
//!   encoder 1 pans.
//! - **LEDs:** a chase over the 72 indices (channel A), held keys lit on channel B and blinking.
//! - **Power:** whatever `Power` and `Battery` inputs last said.
//!
//! Snapshot and record/replay are the trait's defaults (unsupported). Optionally each step
//! costs wall time (`with_speed`) to imitate a machine slower than real time.

use std::f64::consts::TAU;
use std::time::Duration;

use devices::display::{GRAM_H, GRAM_W};

use crate::font;
use crate::platform::{Frame, Input, Platform, PlatformError, Power, LEDS};
use crate::view::{ui_to_gram, UI_H, UI_W};

/// The fake's audio rate.
pub const FAKE_AUDIO_RATE: u32 = 48_000;
/// The `MADCTL` the fake reports (the firmware's `display_init` value).
pub const FAKE_MADCTL: u8 = 0x98;

/// The fake machine.
#[derive(Clone, Debug)]
pub struct FakePlatform {
    t_ns: u64,
    produced: u64,
    audio: Vec<[f32; 2]>,
    phase: Vec<f64>,
    keys: [bool; LEDS],
    level: u16,
    pan: i32,
    power: Power,
    speed: Option<f64>,
}

impl Default for FakePlatform {
    fn default() -> Self {
        FakePlatform::new()
    }
}

/// RGB888 to RGB565.
pub fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(b >> 3)
}

fn key_freq(k: usize) -> f64 {
    220.0 * 2f64.powf(k as f64 / 12.0)
}

impl FakePlatform {
    /// A fake at guest time 0, level at control 5's rest value (full).
    pub fn new() -> FakePlatform {
        FakePlatform {
            t_ns: 0,
            produced: 0,
            audio: Vec::new(),
            phase: vec![0.0; LEDS],
            keys: [false; LEDS],
            level: crate::keymap::control_spec(5).map_or(0, |c| c.rest as u16),
            pan: 0,
            power: Power {
                mode: 0x10,
                ..Power::default()
            },
            speed: None,
        }
    }

    /// Make each step cost `ns / ratio` of wall time (ratio 1/28: 28 times slower than real
    /// time). A ratio that is not positive and finite means no cost.
    pub fn with_speed(mut self, ratio: f64) -> FakePlatform {
        self.speed = (ratio.is_finite() && ratio > 0.0).then_some(ratio);
        self
    }

    /// Whether key `k` is held.
    pub fn key_down(&self, k: usize) -> bool {
        self.keys.get(k).copied().unwrap_or(false)
    }

    /// The level (control 5).
    pub fn level(&self) -> u16 {
        self.level
    }

    /// The pan position (encoder 1's accumulated deltas).
    pub fn pan(&self) -> i32 {
        self.pan
    }

    fn sample(&mut self) -> [f32; 2] {
        let amp = 0.15 * f64::from((self.level as i16).max(0)) / 32767.0;
        let mut s = 0.0;
        for (k, held) in self.keys.iter().enumerate() {
            if *held {
                s += self.phase[k].sin() * amp;
                self.phase[k] =
                    (self.phase[k] + TAU * key_freq(k) / f64::from(FAKE_AUDIO_RATE)) % TAU;
            }
        }
        let p = (f64::from(self.pan.clamp(-16, 16)) / 16.0 + 1.0) / 2.0;
        [(s * (1.0 - p).sqrt()) as f32, (s * p.sqrt()) as f32]
    }
}

impl Platform for FakePlatform {
    fn name(&self) -> String {
        "fake".into()
    }

    /// One made-up core at half load (1 GHz, one instruction a cycle), a pc walking a loop,
    /// 64 KiB of RAM a page of which each held key "writes": enough to show the panel working.
    fn metrics(&mut self, out: &mut crate::metrics::Metrics) {
        use crate::metrics::{CoreMetrics, Place, RegionUse};
        let half = self.t_ns / 2;
        let held = self.keys.iter().filter(|&&k| k).count() as u64;
        out.guest_ns = self.t_ns;
        out.cores = vec![CoreMetrics {
            name: "fake".into(),
            hz: 1_000_000_000,
            executed: half,
            instructions: Some(half),
            pc: 0x1000 + ((self.t_ns / 1_000_000) % 64) as u32 * 4,
            sp: 0xff00,
            ipend: 0x8000,
            // half load: half the samples idle
            top: vec![
                Place {
                    name: "fake_loop".into(),
                    at: "+0x8".into(),
                    samples: 500,
                },
                Place {
                    name: "(idle)".into(),
                    at: String::new(),
                    samples: 500,
                },
            ],
            samples: 1000,
            regions: vec![RegionUse {
                name: "ram".into(),
                base: 0,
                size: 0x1_0000,
                written: Some(held * 4096),
            }],
            ..CoreMetrics::default()
        }];
        out.io = vec![("keys held".into(), held.to_string())];
    }

    fn guest_ns(&self) -> u64 {
        self.t_ns
    }

    fn step(&mut self, ns: u64) -> Result<(), PlatformError> {
        if let Some(r) = self.speed {
            std::thread::sleep(Duration::from_secs_f64(ns as f64 / 1e9 / r));
        }
        self.t_ns += ns;
        let target = (u128::from(self.t_ns) * u128::from(FAKE_AUDIO_RATE) / 1_000_000_000) as u64;
        while self.produced < target {
            let s = self.sample();
            self.audio.push(s);
            self.produced += 1;
        }
        // Nobody pulling: keep the last second.
        let cap = FAKE_AUDIO_RATE as usize;
        if self.audio.len() > cap {
            let extra = self.audio.len() - cap;
            self.audio.drain(..extra);
        }
        Ok(())
    }

    fn frame(&self) -> Frame {
        let mut pixels = vec![0u16; (GRAM_W * GRAM_H) as usize];
        let mut put = |x: u32, y: u32, c: u16| {
            if x < UI_W && y < UI_H {
                if let Some(i) = ui_to_gram(FAKE_MADCTL, x, y) {
                    pixels[i] = c;
                }
            }
        };
        let white = rgb565(255, 255, 255);
        font::for_each_pixel("FAKE PLATFORM", 3, |x, y| put(4 + x, 4 + y, white));
        let secs = format!("T {:.2}", self.t_ns as f64 / 1e9);
        font::for_each_pixel(&secs, 2, |x, y| put(330 + x, 6 + y, rgb565(255, 255, 0)));
        let bars = [
            (255, 255, 255),
            (255, 255, 0),
            (0, 255, 255),
            (0, 255, 0),
            (255, 0, 255),
            (255, 0, 0),
            (0, 0, 255),
            (0, 0, 0),
        ];
        for y in 30..140 {
            for x in 0..UI_W {
                let (r, g, b) = bars[(x / 60) as usize];
                put(x, y, rgb565(r, g, b));
            }
        }
        for y in 140..160 {
            for x in 0..UI_W {
                let v = (x * 255 / (UI_W - 1)) as u8;
                put(x, y, rgb565(v, v, v));
            }
        }
        let cursor = ((self.t_ns / 10_000_000) % u64::from(UI_W)) as u32;
        for y in 160..UI_H {
            put(cursor, y, white);
        }
        for (k, _) in self.keys.iter().enumerate().filter(|(_, h)| **h) {
            let (cx, cy) = ((k as u32 % 36) * 13 + 2, 166 + (k as u32 / 36) * 13);
            for y in cy..cy + 10 {
                for x in cx..cx + 10 {
                    put(x, y, rgb565(0, 255, 0));
                }
            }
        }
        Frame {
            width: GRAM_W,
            height: GRAM_H,
            pixels,
            madctl: FAKE_MADCTL,
            display_on: true,
            sleeping: false,
            inverted: false,
            te_pulses: self.t_ns / 16_666_667,
        }
    }

    fn leds(&self) -> [u16; LEDS] {
        let mut l = [0u16; LEDS];
        let lit = ((self.t_ns / 50_000_000) % LEDS as u64) as usize;
        l[lit] = 0x7f00;
        l[(lit + LEDS - 1) % LEDS] = 0x2000;
        for (k, held) in self.keys.iter().enumerate() {
            if *held {
                l[k] |= 0x80ff;
            }
        }
        l
    }

    fn power(&self) -> Power {
        self.power
    }

    fn push_input(&mut self, input: Input) {
        match input {
            Input::Key { index, down } => {
                if let Some(k) = self.keys.get_mut(usize::from(index)) {
                    *k = down;
                }
            }
            Input::Ctl { index: 1, value } => self.pan += i32::from(value as i16),
            Input::Ctl { index: 5, value } => self.level = value,
            Input::Power { mode } => self.power.mode = mode,
            Input::Battery(b) => self.power.battery = b,
            _ => {}
        }
    }

    fn pull_audio(&mut self, out: &mut Vec<[f32; 2]>) -> u32 {
        out.append(&mut self.audio);
        FAKE_AUDIO_RATE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{render, ViewOpts};

    #[test]
    fn audio_follows_keys_and_time() {
        let mut f = FakePlatform::new();
        let mut a = Vec::new();
        f.step(1_000_000).unwrap();
        assert_eq!(f.pull_audio(&mut a), 48_000);
        assert_eq!(a.len(), 48);
        assert!(a.iter().all(|s| *s == [0.0, 0.0]));
        f.push_input(Input::Key {
            index: 9,
            down: true,
        });
        a.clear();
        f.step(10_000_000).unwrap();
        f.pull_audio(&mut a);
        assert_eq!(a.len(), 480);
        let peak = a.iter().map(|s| s[0].abs()).fold(0.0, f32::max);
        assert!(peak > 0.03, "{peak}");
        // Level 0 silences it; pan hard right silences the left.
        f.push_input(Input::Ctl {
            index: 1,
            value: 16,
        });
        a.clear();
        f.step(1_000_000).unwrap();
        f.pull_audio(&mut a);
        assert!(a.iter().all(|s| s[0].abs() < 1e-6) && a.iter().any(|s| s[1] != 0.0));
        f.push_input(Input::Ctl { index: 5, value: 0 });
        a.clear();
        f.step(1_000_000).unwrap();
        f.pull_audio(&mut a);
        assert!(a.iter().all(|s| *s == [0.0, 0.0]));
        assert_eq!(f.guest_ns(), 13_000_000);
    }

    #[test]
    fn leds_chase_and_show_keys() {
        let mut f = FakePlatform::new();
        assert_eq!(f.leds()[0], 0x7f00);
        f.step(50_000_000 * 3).unwrap();
        assert_eq!(f.leds()[3], 0x7f00);
        f.push_input(Input::Key {
            index: 40,
            down: true,
        });
        assert_eq!(f.leds()[40], 0x80ff);
        f.push_input(Input::Key {
            index: 40,
            down: false,
        });
        assert_eq!(f.leds()[40], 0);
    }

    #[test]
    fn frame_label_is_top_left_in_the_view() {
        let f = FakePlatform::new();
        let (w, _, px) = render(&f.frame(), &ViewOpts::default());
        // The F of "FAKE" is drawn at scale 3 from (4, 4): its top-left pixel is white.
        assert_eq!(px[(4 * w + 4) as usize], 0x00ff_ffff);
        assert_eq!(px[(4 * w + 3) as usize], 0);
        // The top-right of the UI is not lit by the label.
        assert_eq!(px[(4 * w + 478) as usize], 0);
        // A colour bar: x 60..120 is yellow.
        assert_eq!(px[(50 * w + 90) as usize], 0x00ff_ff00);
    }

    #[test]
    fn power_and_battery_inputs() {
        let mut f = FakePlatform::new();
        assert_eq!(f.power().mode, 0x10);
        f.push_input(Input::Power { mode: 0x16 });
        let b = devices::psoc::Battery {
            charge: 42,
            ..Default::default()
        };
        f.push_input(Input::Battery(b));
        assert_eq!(
            f.power(),
            Power {
                mode: 0x16,
                battery: b
            }
        );
        assert!(f.save_snapshot(std::path::Path::new("x")).is_err());
    }
}
