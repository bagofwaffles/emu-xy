//! The machine that runs the TX-6's firmware, made as the board file's `[tx6]` says.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::kept::{made_from, same_unit};
use super::unit::{Unit, OUTS};
use super::Look;
use board::{BoardFile, Tx6Section};

/// The files of what it keeps without power: the Blackfin's flash and the Nordic's.
const FLASH: &str = "flash.bin";
const NORDIC: &str = "nordic.bin";

/// Whether this process has had its TX-6: it can hold one, once.
static SPENT: AtomicBool = AtomicBool::new(false);

/// Whether [`open`] can only fail, for this process had its TX-6 before.
pub fn spent() -> bool {
    SPENT.load(Ordering::SeqCst)
}

/// The unit of `file`, before its first moment. What its memories hold is in `folder` when it ran
/// before with the same firmware; else they are made from the firmware or the flash dump.
pub fn open(file: &BoardFile, folder: Option<&Path>) -> Result<Box<dyn Unit>, String> {
    let t = file.tx6.as_ref().ok_or("the board file has no [tx6]")?;
    let (flash, nordic) = memories(t, folder)?;
    if SPENT.swap(true, Ordering::SeqCst) {
        return Err("this process had its TX-6 already; start the window again".into());
    }
    let config = tx6::Config {
        flash,
        nordic,
        ..tx6::Config::default()
    };
    Ok(Box::new(Real(tx6::Machine::open(&config)?)))
}

/// What the two flash memories hold at the start; the second is empty without a firmware folder,
/// and the machine then puts a small stand-in in that chip's place.
fn memories(t: &Tx6Section, folder: Option<&Path>) -> Result<(Vec<u8>, Vec<u8>), String> {
    let made_from = made_from(t)?;
    let kept = match folder {
        Some(f) if same_unit(f, &made_from)? => Some(f),
        _ => None,
    };
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
    // a memory that the unit never changed has no file
    let left = |name: &str, size: usize| {
        let Some(p) = kept.map(|f| f.join(name)).filter(|p| p.exists()) else {
            return Ok(None);
        };
        let data = read(&p)?;
        if data.len() != size {
            return Err(format!(
                "{} has {} bytes and not {size}",
                p.display(),
                data.len()
            ));
        }
        Ok(Some(data))
    };
    let firmware = match &t.firmware {
        Some(f) => Some(tx6::Firmware::read(f)?),
        None => None,
    };
    let flash = match (left(FLASH, tx6::FLASH_SIZE)?, &t.flash, &firmware) {
        (Some(data), ..) => data,
        (None, Some(dump), _) => read(dump)?,
        (None, None, Some(f)) => f.flash()?,
        (None, None, None) => return Err("[tx6] has neither a firmware nor a flash".into()),
    };
    let nordic = match (left(NORDIC, tx6::NORDIC_FLASH_SIZE)?, &firmware) {
        (Some(data), Some(_)) => data,
        (None, Some(f)) => f.nordic_flash()?,
        (_, None) => Vec::new(),
    };
    Ok((flash, nordic))
}

struct Real(tx6::Machine);

impl Unit for Real {
    fn run(&mut self, cycles: u64) -> bool {
        self.0.run(cycles)
    }

    fn halted(&self) -> Option<String> {
        self.0.halted()
    }

    fn cycles(&self) -> u64 {
        self.0.cycles()
    }

    fn reset(&mut self) {
        self.0.reset();
    }

    fn button(&mut self, index: usize, down: bool) {
        self.0.button(index, down);
    }

    fn knob(&mut self, row: usize, track: usize, value: u8) {
        self.0.knob(row, track, value);
    }

    fn fader(&mut self, track: usize, value: u8) {
        self.0.fader(track, value);
    }

    fn turn(&mut self, counts: i32) {
        self.0.turn(counts);
    }

    fn jack(&mut self, index: usize, there: bool) {
        self.0.jack(index, there);
    }

    fn power_switch(&mut self, on: bool) {
        self.0.power_switch(on);
    }

    fn battery(&mut self, percent: i32, temp_c: i32, milliamp: i32, millivolt: i32) {
        self.0.battery(percent, temp_c, milliamp, millivolt);
    }

    fn charger(&mut self, there: bool) {
        self.0.charger(there);
    }

    fn computer(&mut self, there: bool) {
        self.0.computer(there);
    }

    fn look(&self) -> Look {
        let (s, h) = (self.0.shown(), self.0.hands());
        Look {
            knob: h.knob,
            fader: h.fader,
            held: h.button.map(|b| b != 0),
            encoder: h.encoder,
            row: s.row,
            track: s.track,
            side: s.side,
            pixel: s.pixel,
            display_on: s.display_on != 0,
            contrast: s.contrast.clamp(0, 255) as u8,
            adapter: h.main_jack != 0,
            power: h.power_switch != 0,
        }
    }

    fn sound_out(&mut self, frames: &mut [[f32; OUTS]]) -> usize {
        self.0.sound_out(frames)
    }

    fn sound_in(&mut self, track: usize, frames: &[[f32; 2]]) {
        self.0.sound_in(track, frames);
    }

    fn midi_in(&mut self, bytes: &[u8]) {
        self.0.midi_in(bytes);
    }

    fn midi_out(&mut self, bytes: &mut [u8]) -> usize {
        self.0.midi_out(bytes)
    }

    fn memories(&self) -> Vec<(&'static str, &[u8])> {
        let mut all = vec![(FLASH, self.0.flash())];
        if !self.0.nordic_flash().is_empty() {
            all.push((NORDIC, self.0.nordic_flash()));
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with files in a firmware's places that are no firmware.
    fn made(name: &str) -> (std::path::PathBuf, Tx6Section) {
        let d = std::env::temp_dir().join(format!("emu-xy-tx6-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (f, n) in [
            ("blackfin/bin/bootloader.ldr", 100),
            ("blackfin/bin/os.ldr", 200),
            ("ble/bin/nordic_bootloader_0.bin", 30),
            ("ble/bin/nordic_bootloader_1.bin", 40),
            ("ble/bin/ble.bin", 50),
        ] {
            let p = d.join("firmware").join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, vec![7; n]).unwrap();
        }
        let t = Tx6Section {
            firmware: Some(d.join("firmware")),
            flash: None,
        };
        (d, t)
    }

    #[test]
    fn the_memories_are_those_of_the_last_run() {
        let (d, t) = made("kept");
        let kept = d.join("unit");
        let new = memories(&t, Some(&kept)).unwrap();
        assert_eq!(new.0.len(), tx6::FLASH_SIZE);
        assert_eq!(new.1.len(), tx6::NORDIC_FLASH_SIZE);
        // only the first one was changed
        let changed = vec![3; tx6::FLASH_SIZE];
        std::fs::write(kept.join(FLASH), &changed).unwrap();
        assert_eq!(memories(&t, Some(&kept)).unwrap(), (changed, new.1.clone()));
        // another firmware: a new unit
        std::fs::write(d.join("firmware/ble/bin/ble.bin"), [8; 50]).unwrap();
        assert_eq!(memories(&t, Some(&kept)).unwrap().0, new.0);
        assert!(kept.join("before").join(FLASH).exists());
        // a file cut short is an error, not a unit
        std::fs::write(kept.join(FLASH), [0; 10]).unwrap();
        let e = memories(&t, Some(&kept)).unwrap_err();
        assert!(e.contains("10 bytes"), "{e}");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_dump_goes_before_the_firmware_and_needs_none() {
        let (d, mut t) = made("dump");
        let dump = vec![5; tx6::FLASH_SIZE];
        std::fs::write(d.join("dump.bin"), &dump).unwrap();
        t.flash = Some(d.join("dump.bin"));
        let (flash, nordic) = memories(&t, None).unwrap();
        assert!(flash == dump && nordic.len() == tx6::NORDIC_FLASH_SIZE);
        t.firmware = None;
        let (flash, nordic) = memories(&t, None).unwrap();
        assert!(flash == dump && nordic.is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }
}
