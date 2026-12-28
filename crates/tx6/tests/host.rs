//! What the machine takes from the computer it runs on (`machine/sys/host.c`), which each system
//! has in its own way: files with any name, and the second thread, which is the computer at the
//! USB port. No firmware is needed. One test, for there is one machine to a process.

#![cfg(machine)]

use tx6::{Config, Machine, FLASH_SIZE, HZ};

#[test]
fn files_have_any_name_and_the_usb_computer_has_its_thread() {
    // names in a script end at a space, so they are given from this folder
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("Größe 音");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_current_dir(&dir).unwrap();

    // one frame of silence: PCM, one channel, 48 kHz, 16 bits
    let mut wave =
        b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0"
            .to_vec();
    wave.extend(b"data\x02\0\0\0\0\0");
    std::fs::write("tön-音.wav", wave).unwrap();
    // the pull-up of the unit's USB, which a firmware would switch on; the lines end as Windows has it
    let script = "at 0 wave 1 tön-音.wav\r\nat 0 wave 2 kein-Ton-音.wav\r\n\
                  at 1 poke 200d0394 80\r\nat 1 poke 200d0001 60\r\nat 2 usb plug\r\n";
    std::fs::write("Skript ü.txt", script).unwrap();

    // a boot block that starts IDLE and the way back to it, in L1 memory
    let mut flash = vec![0; FLASH_SIZE];
    let words = [0xad00_c000u32, 0x11a0_0000, 6, 0];
    flash[..16].copy_from_slice(&words.map(u32::to_le_bytes).concat());
    flash[2] = flash[..16].iter().fold(0, |x, b| x ^ b);
    flash[16..22].copy_from_slice(&[0x20, 0, 0xff, 0x2f, 0, 0]);
    let c = Config {
        flash,
        script: Some("Skript ü.txt".into()),
        events: Some(dir.join("Ereignisse 音.txt")),
        messages: Some("Meldungen é.txt".into()),
        ..Config::default()
    };
    let mut unit = Machine::open(&c).unwrap();
    // it is patient for five seconds
    for _ in 0..600 {
        assert!(unit.run(HZ / 100), "{:?}", unit.halted());
    }
    drop(unit);

    let said = std::fs::read_to_string("Meldungen é.txt").unwrap();
    assert!(said.contains("kein-Ton-音.wav"), "{said}");
    assert!(!said.contains("tön-音.wav"), "{said}");
    // the computer finds the unit, where nobody answers it, and tries again
    let events = std::fs::read_to_string("Ereignisse 音.txt").unwrap();
    for what in ["usb attached\n", "speed\n", "usb no answer (time-out)\n"] {
        assert!(events.contains(what), "no {what:?} in\n{events}");
    }
    assert!(!events.contains('\r'), "the same bytes on every system");
}
