//! Runs a firmware without a window, as fast as it goes, and says how fast that was.
//!
//!     cargo run --release -p tx6 --example unit -- FOLDER MS [SCRIPT] [--events FILE]
//!         [--messages FILE] [--memories FOLDER]
//!
//! FOLDER has `blackfin/bin` and `ble/bin`; SCRIPT is a file with timed actions. With
//! `--memories` the unit starts from the memories in that folder when they are there, and
//! they are written back at the end.

use std::path::{Path, PathBuf};
use std::time::Instant;

use tx6::{Config, Firmware, Machine, HZ};

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let (mut given, mut c, mut memories) = (Vec::new(), Config::default(), None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut file = || args.next().map(PathBuf::from).ok_or("a file is missing");
        match a.as_str() {
            "--events" => c.events = Some(file()?),
            "--messages" => c.messages = Some(file()?),
            "--memories" => memories = Some(file()?),
            _ => given.push(a),
        }
    }
    let [folder, ms, script @ ..] = given.as_slice() else {
        return Err("unit FOLDER MS [SCRIPT] [--events F] [--messages F] [--memories DIR]".into());
    };
    let ms: u64 = ms.parse().map_err(|_| "MS is a number")?;
    c.script = script.first().map(PathBuf::from);
    let firmware = Firmware::read(Path::new(folder))?;
    let kept = |name: &str| {
        let file = memories.as_ref()?.join(name);
        std::fs::read(file).ok()
    };
    c.flash = kept("flash.bin").map_or_else(|| firmware.flash(), Ok)?;
    c.nordic = kept("nordic-flash.bin").map_or_else(|| firmware.nordic_flash(), Ok)?;

    let mut unit = Machine::open(&c)?;
    let began = Instant::now();
    let mut sound = vec![[0.0f32; tx6::OUTS]; 4096];
    let mut loudest = 0.0f32;
    while unit.cycles() < ms * (HZ / 1000) && unit.run(HZ / 100) {
        let n = unit.sound_out(&mut sound);
        loudest = sound[..n]
            .iter()
            .flatten()
            .fold(loudest, |l, s| l.max(s.abs()));
    }
    let (host, own) = (
        began.elapsed().as_secs_f64(),
        unit.cycles() as f64 / HZ as f64,
    );
    println!(
        "{own:.3} s in {host:.2} s: {:.2} times as fast as a unit; loudest {loudest:.4}",
        own / host
    );
    for row in unit.shown().pixel.chunks(2) {
        let line = (0..48).map(|x| match (row[0][x], row[1][x]) {
            (0, 0) => ' ',
            (0, _) => '▄',
            (_, 0) => '▀',
            _ => '█',
        });
        println!("|{}|", line.collect::<String>());
    }
    if let Some(folder) = &memories {
        for (name, data) in [
            ("flash.bin", unit.flash()),
            ("nordic-flash.bin", unit.nordic_flash()),
        ] {
            std::fs::write(folder.join(name), data).map_err(|e| format!("{name}: {e}"))?;
        }
    }
    unit.halted()
        .map_or(Ok(()), |why| Err(format!("halted: {why}")))
}
