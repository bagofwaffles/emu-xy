//! The machine with a program of six bytes in the bootloader's place, and the small stand-in for
//! the Nordic. No firmware is needed. One test, for there is one machine to a process.

#![cfg(machine)]

use tx6::{Config, Firmware, Machine, FLASH_SIZE, HZ, OUTS, RATE};

/// A boot stream of one block that goes to L1 instruction memory and starts there.
fn stream(code: &[u16]) -> Vec<u8> {
    let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
    let words = [0xad00_c000, 0x11a0_0000, bytes.len() as u32, 0u32];
    let mut head: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    // the header's bytes come to 0
    head[2] = head.iter().fold(0, |x, b| x ^ b);
    head.extend(bytes);
    head
}

#[test]
fn a_small_program_runs() {
    let firmware = Firmware {
        // IDLE, and back to it
        bootloader: stream(&[0x0020, 0x2fff, 0]),
        os: vec![0],
        ..Firmware::default()
    };
    let mut c = Config {
        flash: vec![0; 100],
        ..Config::default()
    };
    // what cannot be is told before the machine is made
    assert!(Machine::open(&c).is_err());
    c.flash = firmware.flash().unwrap();
    c.nordic = vec![0; 100];
    assert!(Machine::open(&c).is_err());
    c.nordic.clear();
    c.messages = Some("/no such folder/messages.txt".into());
    let e = Machine::open(&c).err().unwrap();
    assert!(e.starts_with("cannot write"), "{e}");
    c.messages = None;

    let mut unit = Machine::open(&c).unwrap();
    assert_eq!(
        Machine::open(&c).err().unwrap(),
        "this process has had its one TX-6 already"
    );
    unit.knob(2, 5, 200);
    unit.fader(1, 9);
    unit.button(11, true);
    unit.turn(-30);
    for _ in 0..10 {
        assert!(unit.run(HZ / 100), "{:?}", unit.halted());
    }
    let late = unit.cycles() - HZ / 10;
    assert!(late < 1000, "{late} cycles more than asked for");

    let mut frames = vec![[1.0; OUTS]; RATE as usize];
    let n = unit.sound_out(&mut frames);
    assert!(n.abs_diff(RATE as usize / 10) <= 1, "{n} frames in 100 ms");
    assert!(frames[..n].iter().flatten().all(|s| *s == 0.0));

    // an action that lacks something is refused, not done
    assert!(unit.act("usb audio play tone 440 -20"));
    for bad in [
        "usb audio play tone",
        "knob 4.1 0",
        "tone 7 1000 0",
        "wave 1",
        "",
        "\0",
    ] {
        assert!(!unit.act(bad), "{bad:?}");
    }

    let load = unit.load();
    assert!(load.busy < load.idle, "{load:?}: the program only waits");
    let hands = unit.hands();
    assert_eq!(
        (hands.knob[2][5], hands.fader[1], hands.button[11]),
        (200, 9, 1)
    );
    assert_eq!(hands.encoder, -30);
    assert_eq!(unit.shown().display_on, 0);
    assert_eq!(unit.flash().len(), FLASH_SIZE);
    assert!(unit.flash() == c.flash, "nobody wrote to the flash");
    assert!(unit.nordic_flash().is_empty());
}
