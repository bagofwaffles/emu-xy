//! The window's side of a TX-6 with the unit's own firmware, from the folder in `$TX6_IMAGES`
//! (`blackfin/bin`, `ble/bin`): what is plugged in is heard, and what the unit keeps is there
//! again. Skipped without the folder. One test, for there is one machine to a process.

use board::BoardFile;
use devices::script::Input;
use frontend::platform::Platform;
use frontend::tx6::{machine, platform::Tx6Platform, Plug, Socket, FADER, POWER, SOCKET, SOURCE};

const MS: u64 = 1_000_000;

#[test]
fn a_unit_is_heard_and_keeps_its_memories() {
    let Some(images) = std::env::var_os("TX6_IMAGES") else {
        eprintln!("skipped: TX6_IMAGES names no folder with a firmware");
        return;
    };
    let dir = std::env::temp_dir().join(format!("emu-xy-tx6-firmware-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let toml = format!(
        "[board]\ndevice = \"tx-6\"\n[tx6]\nfirmware = {:?}\n",
        images.to_str().unwrap()
    );
    let board = BoardFile::parse(&toml, &dir).unwrap();
    let kept = dir.join("kept");
    let unit = machine::open(&board, Some(&kept)).unwrap();
    let new = unit.memories()[0].1.to_vec();
    let mut p = Tx6Platform::new(unit, "TX-6", Some(&kept));
    p.step(2500 * MS).unwrap();
    let state = p.unit_state().unwrap();
    assert!(state.look.display_on, "it has started");
    assert_eq!(state.look.row[0], [[0; 2]; 5], "nobody plays");

    let loudest = |p: &mut Tx6Platform| {
        let mut out = Vec::new();
        p.pull_audio(&mut out);
        out.clear();
        p.step(100 * MS).unwrap();
        assert_eq!(p.pull_audio(&mut out), 48_000);
        assert!((4700..=4900).contains(&out.len()), "{} frames", out.len());
        out.iter().map(|f| f[0].abs()).fold(0.0, f32::max)
    };
    let set = |p: &mut Tx6Platform, index: u8, value: u16| {
        p.push_input(Input::Ctl { index, value });
        p.step(600 * MS).unwrap();
    };
    assert_eq!(loudest(&mut p), 0.0);
    set(&mut p, SOURCE, Plug::Tone as u16);
    let open = loudest(&mut p);
    assert!(open > 0.01, "the tone is heard: {open}");
    let look = p.unit_state().unwrap().look.clone();
    assert_ne!(look.row[0], [[0; 2]; 5], "and seen above its fader");
    assert_eq!(look.row[1], [[0; 2]; 5]);
    set(&mut p, FADER, 0);
    let closed = loudest(&mut p);
    assert!(closed < open / 1000.0, "its fader is down: {closed}");

    // the computer finds the unit's MIDI, and the battery is charged
    set(&mut p, SOCKET, Socket::Computer as u16);
    p.step(1500 * MS).unwrap();
    assert!(p.power().battery.current_ma > 0);

    // it writes its settings down when it is switched off
    set(&mut p, SOCKET, Socket::Empty as u16);
    p.push_input(Input::Key {
        index: POWER,
        down: true,
    });
    p.step(2000 * MS).unwrap();
    assert!(!p.unit_state().unwrap().look.display_on);
    assert_eq!(p.leave(true), None);
    let flash = std::fs::read(kept.join("flash.bin")).unwrap();
    assert_eq!(flash.len(), new.len());
    assert!(flash != new);
    std::fs::remove_dir_all(&dir).unwrap();
}
