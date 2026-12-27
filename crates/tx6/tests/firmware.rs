//! The unit's own firmware, from the folder in `$TX6_IMAGES` (`blackfin/bin`, `ble/bin`): it
//! starts, shows its pictures, keeps its settings, and does so the same way each time. Skipped
//! without the folder.

#![cfg(machine)]

use std::path::Path;
use std::process::Command;

use tx6::{Config, Firmware, Machine, HZ, OUTS, RATE};

/// The unit's run in this process, as text: pictures, lights, memories and sound.
fn run(folder: &Path) -> String {
    let f = Firmware::read(folder).unwrap();
    let c = Config {
        flash: f.flash().unwrap(),
        nordic: f.nordic_flash().unwrap(),
        ..Config::default()
    };
    let mut unit = Machine::open(&c).unwrap();
    let mut sum = 0xcbf2_9ce4_8422_2325u64;
    let mut add = |bytes: &[u8]| {
        for b in bytes {
            sum = (sum ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        }
    };
    let (mut picture, mut pictures, mut loudest) = (0, 0, 0.0f32);
    let mut frames = vec![[0.0f32; OUTS]; RATE as usize / 10];
    let mut angle = 0.0f32;
    unit.jack(0, true);
    for hundredth in 0..500 {
        match hundredth {
            // a tone at the first input, with its fader up
            200 => unit.fader(0, 200),
            300 => unit.button(7, true),
            306 => unit.button(7, false),
            // off and on again
            350 => unit.power_switch(false),
            420 => unit.power_switch(true),
            _ => (),
        }
        let tone: Vec<[f32; 2]> = (0..RATE / 100)
            .map(|_| {
                angle = (angle + 440.0 / RATE as f32).fract();
                // a triangle: the same numbers on every platform
                [0.5 - (angle - 0.5).abs() * 2.0; 2].map(|s| s * 0.5)
            })
            .collect();
        unit.sound_in(0, &tone);
        assert!(unit.run(HZ / 100), "{:?}", unit.halted());
        let shown = unit.shown();
        if shown.picture != picture {
            picture = shown.picture;
            pictures += 1;
            shown.pixel.iter().for_each(|row| add(row));
        }
        shown.row.iter().flatten().for_each(|dot| add(dot));
        let n = unit.sound_out(&mut frames);
        for s in frames[..n].iter().flatten() {
            loudest = loudest.max(s.abs());
            add(&s.to_bits().to_le_bytes());
        }
    }
    assert!(pictures >= 5, "{pictures} pictures");
    assert!(loudest > 0.01, "the tone does not come out: {loudest}");
    assert_eq!(unit.shown().display_on, 1);
    assert!(unit.flash() != c.flash, "it keeps its settings");
    add(unit.flash());
    add(unit.nordic_flash());
    format!("{pictures} pictures, loudest {loudest}, sum {sum:016x}")
}

#[test]
fn the_firmware_runs_and_runs_the_same_again() {
    let Some(folder) = std::env::var_os("TX6_IMAGES") else {
        eprintln!("skipped: TX6_IMAGES names no folder with a firmware");
        return;
    };
    const SECOND: &str = "TX6_SECOND_RUN";
    let first = run(Path::new(&folder));
    println!("{first}");
    if std::env::var_os(SECOND).is_some() {
        return;
    }
    // there is one machine to a process
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--nocapture", "the_firmware_runs"])
        .env(SECOND, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains(&first), "{first}\nthe second time:\n{text}");
}
