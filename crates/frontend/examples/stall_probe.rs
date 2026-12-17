//! How the window's emulation keeps up with real time on an OS board, by stretch of a fixed
//! input timeline (boot, idle, PLAY, a held chord, a different key every 250 ms, encoders).
//!
//! ```text
//! cargo run --release -p frontend --example stall_probe -- BOARD.toml
//! cargo run --release -p frontend --example stall_probe -- BOARD.toml --paced [--lead-ms N]
//!     [--period FRAMES] [--rate HZ] [--unthrottled] [--until-ms MS]
//! ```
//!
//! Without `--paced` it steps the window's engine (`runner::Engine`, 1 ms slices) as fast as it
//! goes and prints, per stretch, the speed, how many slices took over 1, 5 and 20 ms, the longest,
//! the worst backlog (how far behind real time a paced run would fall, with catch-up) and how long
//! it would be behind: the backlog an audio cushion has to cover.
//!
//! With `--paced` it runs the window's emulation thread itself (`runner::spawn`, paced, the
//! cushion `--lead-ms`, default 80; 0 is the pacing without a cushion) with a consumer thread in
//! place of the audio device: every `--period` frames (default 512) at `--rate` Hz (default
//! 48000) of real time it reads the ring through the cushion's gate, as the audio callback does.
//! It prints, per stretch, the speed, the underruns (gaps in the sound), the lowest fill a read
//! saw, and how much of the stretch was paced on the fill. `--unthrottled` runs the same without
//! pacing (for comparing host cycles: `python3 -I tools/cycles.py target/release/examples/...`).
//!
//! The inputs are an input script applied from power-on (`OsPlatform::apply_scenario`), so they
//! land at the same guest times in every mode. The board boots from reset (no fast start); set
//! `EMU_XY_CODE_CACHE` to a scratch directory and run once to warm the translator's cache.

use devices::script::Event;
use frontend::os::{load_board_file, OsPlatform};
use frontend::pacing::lead_frames;
use frontend::platform::{Frame, Input, Platform, PlatformError, Power, LEDS};
use frontend::ring::Ring;
use frontend::runner::{self, AudioSink, Command, Engine, Published, RunConfig};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MS: u64 = 1_000_000;

/// (guest ms at which a stretch starts, its name)
const MARKS: [(u64, &str); 7] = [
    (0, "boot from reset"),
    (6_000, "idle at the main screen"),
    (10_000, "PLAY"),
    (16_000, "PLAY + chord held"),
    (22_000, "PLAY + a different key every 250 ms"),
    (30_000, "PLAY + encoders turned"),
    (36_000, "end"),
];

/// The inputs, at guest times.
fn timeline() -> Vec<Event> {
    let mut v = Vec::new();
    let mut at = |ms: u64, input: Input| {
        v.push(Event {
            at_ns: ms * MS,
            input,
        })
    };
    let key = |index: u8, down: bool| Input::Key { index, down };
    at(10_000, key(0x33, true));
    at(10_060, key(0x33, false));
    for k in [0x21, 0x25, 0x28, 0x2c] {
        at(16_000, key(k, true));
    }
    for k in [0x21, 0x25, 0x28, 0x2c] {
        at(21_900, key(k, false));
    }
    // every key but REC, PLAY and STOP (0x32..0x34) in turn, held for 100 ms
    for t in (0..8_000).step_by(250) {
        let k = ((t / 250) % 72) as u8;
        if !(0x32..=0x34).contains(&k) {
            at(22_000 + t, key(k, true));
            at(22_000 + t + 100, key(k, false));
        }
    }
    for ms in (30_000..36_000).step_by(20) {
        let index = 1 + ((ms / 1500) % 4) as u8;
        at(ms, Input::Ctl { index, value: 1 });
    }
    v.sort_by_key(|e| e.at_ns);
    v
}

fn start(board: &str) -> OsPlatform {
    let file = load_board_file(board.as_ref()).expect("board file");
    let mut p = OsPlatform::start(&file, None).expect("board");
    p.apply_scenario(timeline()).expect("scenario");
    p
}

fn load_average() -> String {
    std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "?".into())
}

struct Seg {
    label: &'static str,
    n: u64,
    wall: f64,
    over1: u64,
    over5: u64,
    over20: u64,
    max: f64,
    lag: f64,
    lag_max: f64,
    starved_ms: f64,
}

impl Seg {
    fn new(label: &'static str) -> Seg {
        Seg {
            label,
            n: 0,
            wall: 0.0,
            over1: 0,
            over5: 0,
            over20: 0,
            max: 0.0,
            lag: 0.0,
            lag_max: 0.0,
            starved_ms: 0.0,
        }
    }

    /// One slice that took `d` seconds.
    fn add(&mut self, d: f64) {
        self.n += 1;
        self.wall += d;
        self.over1 += u64::from(d > 0.001);
        self.over5 += u64::from(d > 0.005);
        self.over20 += u64::from(d > 0.020);
        self.max = self.max.max(d);
        // seconds behind real time, with catch-up
        self.lag = (self.lag + d - 0.001).max(0.0);
        self.lag_max = self.lag_max.max(self.lag);
        if self.lag > 0.0 {
            self.starved_ms += 1.0;
        }
    }

    fn print(&self) {
        if self.n == 0 {
            return;
        }
        println!(
            "{:<36} {:5.2}x  slices >1ms {:5}  >5ms {:4}  >20ms {:3}  longest {:6.1} ms  \
             worst backlog {:6.1} ms  behind for {:6.0} ms of {} ms",
            self.label,
            self.n as f64 / 1000.0 / self.wall,
            self.over1,
            self.over5,
            self.over20,
            self.max * 1e3,
            self.lag_max * 1e3,
            self.starved_ms,
            self.n
        );
    }
}

/// Step the engine flat out; slice times per stretch.
fn unpaced(board: &str, until_ms: u64) {
    let ring = Arc::new(Ring::new(48_000));
    let sink = AudioSink {
        ring: ring.clone(),
        rate: 48_000,
    };
    let mut eng = Engine::new(start(board), RunConfig::default(), Some(sink));
    let mut seg = Seg::new(MARKS[0].1);
    let mut next = 1usize;
    let mut drained = vec![[0f32; 2]; 4096];
    for ms in 0..until_ms {
        if next < MARKS.len() && ms == MARKS[next].0 {
            seg.print();
            seg = Seg::new(MARKS[next].1);
            next += 1;
        }
        let t0 = Instant::now();
        if eng.run_slice().is_err() {
            println!("stopped: {:?}", eng.status().stopped);
            break;
        }
        let d = t0.elapsed().as_secs_f64();
        while !ring.is_empty() {
            ring.pop(&mut drained);
        }
        seg.add(d);
    }
    seg.print();
    // the engine drops the cores here, which writes the code cache
    drop(eng);
}

/// The OS board with each step timed into a shared [`Seg`] (paced mode).
struct Timed {
    p: OsPlatform,
    seg: Arc<Mutex<Seg>>,
}

impl Platform for Timed {
    fn name(&self) -> String {
        self.p.name()
    }
    fn guest_ns(&self) -> u64 {
        self.p.guest_ns()
    }
    fn step(&mut self, ns: u64) -> Result<(), PlatformError> {
        let t0 = Instant::now();
        let r = self.p.step(ns);
        let d = t0.elapsed().as_secs_f64();
        self.seg.lock().unwrap().add(d);
        r
    }
    fn frame(&self) -> Frame {
        self.p.frame()
    }
    fn leds(&self) -> [u16; LEDS] {
        self.p.leds()
    }
    fn power(&self) -> Power {
        self.p.power()
    }
    fn push_input(&mut self, input: Input) {
        self.p.push_input(input)
    }
    fn pull_audio(&mut self, out: &mut Vec<[f32; 2]>) -> u32 {
        self.p.pull_audio(out)
    }
    fn pull_midi_out(&mut self, out: &mut Vec<Vec<u8>>) {
        self.p.pull_midi_out(out)
    }
    fn pull_usb_midi(&mut self, out: &mut Vec<Vec<u8>>) {
        self.p.pull_usb_midi(out)
    }
    fn take_message(&mut self) -> Option<String> {
        self.p.take_message()
    }
}

struct Paced {
    lead_ms: u64,
    period: usize,
    rate: u32,
    throttled: bool,
    until_ms: u64,
}

/// The window's emulation thread against a consumer at the device rate.
fn paced(board: &str, o: &Paced) {
    let board = board.to_string();
    let ring = Arc::new(Ring::new(lead_frames(
        Duration::from_millis(250.max(2 * o.lead_ms + 100)),
        o.rate,
    )));
    let sink = AudioSink {
        ring: ring.clone(),
        rate: o.rate,
    };
    let cfg = RunConfig {
        throttled: o.throttled,
        audio_lead: Duration::from_millis(o.lead_ms),
        ..RunConfig::default()
    };
    let shared = Arc::new(Mutex::new(Published::default()));
    let (tx, rx) = channel::<Command>();
    // the consumer starts with the window's audio device, before the board is built
    let stop = Arc::new(AtomicBool::new(false));
    let min_fill = Arc::new(AtomicUsize::new(usize::MAX));
    let consumer = {
        let (ring, stop, min_fill) = (ring.clone(), stop.clone(), min_fill.clone());
        let (period, rate) = (o.period, o.rate);
        std::thread::Builder::new()
            .name("stall_probe consumer".into())
            .spawn(move || {
                let mut buf = vec![[0f32; 2]; period];
                let t0 = Instant::now();
                let mut k = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let due = t0
                        + Duration::from_nanos(k * period as u64 * 1_000_000_000 / u64::from(rate));
                    let now = Instant::now();
                    if due > now {
                        std::thread::sleep(due - now);
                    }
                    if ring.playing() {
                        min_fill.fetch_min(ring.len(), Ordering::Relaxed);
                    }
                    ring.play(&mut buf);
                    k += 1;
                }
            })
            .expect("consumer thread")
    };
    let seg = Arc::new(Mutex::new(Seg::new(MARKS[0].1)));
    let timed = seg.clone();
    let h = runner::spawn(
        move |_| {
            Ok(Timed {
                p: start(&board),
                seg: timed.clone(),
            })
        },
        cfg,
        Some(sink),
        shared.clone(),
        rx,
    )
    .expect("emulation thread");
    println!(
        "paced: {}, lead {} ms, consumer {} frames at {} Hz ({:.2} ms), load average {}",
        if o.throttled {
            "yes"
        } else {
            "no (unthrottled)"
        },
        o.lead_ms,
        o.period,
        o.rate,
        o.period as f64 * 1e3 / f64::from(o.rate),
        load_average()
    );
    let mut next = 1usize;
    let (mut seg_wall, mut seg_guest, mut seg_under) = (Instant::now(), 0u64, 0u64);
    let (mut samples, mut on_fill) = (0u64, 0u64);
    let mut total_under_after_boot = 0u64;
    let until_ns = o.until_ms * MS;
    loop {
        std::thread::sleep(Duration::from_millis(2));
        let (g, stopped, filling) = {
            let p = shared.lock().unwrap();
            (
                p.status.guest_ns,
                p.status.stopped.clone(),
                p.status.audio_paced,
            )
        };
        if let Some(s) = stopped {
            println!("stopped: {s}");
            break;
        }
        samples += 1;
        on_fill += u64::from(filling);
        let mark = MARKS.get(next).map_or(u64::MAX, |m| m.0 * MS).min(until_ns);
        if g >= mark {
            let dw = seg_wall.elapsed().as_secs_f64();
            let dg = (g - seg_guest) as f64 / 1e9;
            let under = ring.underruns() - seg_under;
            if next > 1 {
                total_under_after_boot += under;
            }
            let lowest = min_fill.swap(usize::MAX, Ordering::Relaxed);
            let sl = std::mem::replace(&mut *seg.lock().unwrap(), Seg::new(MARKS[next].1));
            println!(
                "{:<36} {:5.2}x  underruns {under:4}  lowest fill {}  fill-paced {:3.0} %  \
                 slices >1ms {:4.1} %  >20ms {:3}  longest {:5.1} ms  worst backlog {:5.1} ms",
                MARKS[next - 1].1,
                dg / dw,
                if lowest == usize::MAX {
                    "    -".to_string()
                } else {
                    format!("{:5.1} ms", lowest as f64 * 1e3 / f64::from(o.rate))
                },
                on_fill as f64 * 100.0 / samples.max(1) as f64,
                sl.over1 as f64 * 100.0 / sl.n.max(1) as f64,
                sl.over20,
                sl.max * 1e3,
                sl.lag_max * 1e3,
            );
            if g >= until_ns || next + 1 >= MARKS.len() {
                break;
            }
            seg_wall = Instant::now();
            seg_guest = g;
            seg_under = ring.underruns();
            samples = 0;
            on_fill = 0;
            next += 1;
        }
    }
    let _ = tx.send(Command::Quit);
    let _ = h.join();
    stop.store(true, Ordering::Relaxed);
    let _ = consumer.join();
    println!(
        "underruns after the boot {total_under_after_boot}, in all {}, overrun frames {}, \
         load average {}",
        ring.underruns(),
        ring.overrun_frames(),
        load_average()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: stall_probe BOARD.toml [--paced [--lead-ms N] [--period FRAMES] \
                 [--rate HZ] [--unthrottled]] [--until-ms MS]";
    let board = args.first().expect(usage).clone();
    let mut paced_run = false;
    let mut o = Paced {
        lead_ms: 80,
        period: 512,
        rate: 48_000,
        throttled: true,
        until_ms: 36_000,
    };
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        let mut num = || -> u64 { it.next().and_then(|v| v.parse().ok()).expect(usage) };
        match a.as_str() {
            "--paced" => paced_run = true,
            "--lead-ms" => o.lead_ms = num(),
            "--period" => o.period = num() as usize,
            "--rate" => o.rate = num() as u32,
            "--until-ms" => o.until_ms = num(),
            "--unthrottled" => o.throttled = false,
            _ => panic!("{usage}"),
        }
    }
    if paced_run {
        paced(&board, &o);
    } else {
        unpaced(&board, o.until_ms);
    }
}
