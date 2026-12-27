//! Memories with what no firmware would do. The machine may refuse them or halt; the process goes
//! on. Each case has a process of its own, for there is one machine to a process.

#![cfg(machine)]

use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};
use tx6::{Config, Firmware, Machine, FLASH_SIZE, HZ, NORDIC_FLASH_SIZE};

/// In a child: the case to run.
const CASE: &str = "TX6_BAD_MEMORY";

/// The header of a boot block, its bytes made to come to 0.
fn block(flags: u32, target: u32, count: u32, argument: u32) -> Vec<u8> {
    let words = [0xad00_0000 | flags, target, count, argument];
    let mut b: Vec<u8> = words.iter().flat_map(|w: &u32| w.to_le_bytes()).collect();
    b[2] = b.iter().fold(0, |x, b| x ^ b);
    b
}

/// A flash that starts with the header of one block.
fn flash(flags: u32, target: u32, count: u32) -> Vec<u8> {
    let mut f = block(flags, target, count, 0);
    f.resize(FLASH_SIZE, 0);
    f
}

/// A flash whose blocks write words: to memory, or to registers.
fn words(list: &[(u32, u32)]) -> Vec<u8> {
    let mut f: Vec<u8> = list
        .iter()
        .flat_map(|(address, word)| block(0x0100, *address, 4, *word))
        .collect();
    f.resize(FLASH_SIZE, 0);
    f
}

/// MOVW and MOVT.
fn load(register: u16, value: u32) -> [u16; 4] {
    let half = |op: u16, v: u16| {
        [
            op | (v >> 11 & 1) << 10 | v >> 12,
            (v >> 8 & 7) << 12 | register << 8 | v & 0xff,
        ]
    };
    let [a, b] = half(0xf240, value as u16);
    let [c, d] = half(0xf2c0, (value >> 16) as u16);
    [a, b, c, d]
}

/// STR r0 to an address, by way of r7.
fn store(address: u32, value: u32) -> Vec<u16> {
    [&load(0, value)[..], &load(7, address), &[0x6038]].concat()
}

/// The Nordic's flash with a program in the place of its bootloader, which then stays where it is.
fn nordic(parts: &[&[u16]]) -> Vec<u8> {
    const AT: usize = 0x3000;
    let mut f = vec![0xff; NORDIC_FLASH_SIZE];
    let mut put = |at: usize, bytes: &[u8]| f[at..at + bytes.len()].copy_from_slice(bytes);
    put(AT, &0x2004_0000u32.to_le_bytes());
    for i in 1..64 {
        put(AT + i * 4, &(AT as u32 + 0x101).to_le_bytes());
    }
    let mut code = parts.concat();
    code.push(0xe7fe);
    let code: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
    put(AT + 0x100, &code);
    f
}

/// r2 as an address where nothing is, so that the messages tell it.
const TELL_R2: &[u16] = &[0x6010];

type Case = (&'static str, fn() -> (Vec<u8>, Vec<u8>), &'static str);

/// A name, the two memories, and what is said about them.
const CASES: &[Case] = &[
    (
        "a block that wraps around",
        || (flash(0, 0, 0xffff_fff0), Vec::new()),
        "it does not start: boot block payload beyond flash",
    ),
    (
        "a block to pass over that wraps around",
        || (flash(0x1000, 0, 0xffff_fff0), Vec::new()),
        "it does not start: boot block payload beyond flash",
    ),
    (
        "a fill of all addresses",
        || (flash(0x0100, 0, 0xffff_ffff), Vec::new()),
        "it does not start: a boot block for memory that is not there",
    ),
    (
        "a block for the flash's own window",
        || (flash(0, 0x4000_0000, 64), Vec::new()),
        "it does not start: a boot block for memory that is not there",
    ),
    (
        "a fill of addresses for registers that are not there",
        || (flash(0x0100, 0x2010_0000, 0x1000), Vec::new()),
        "it does not start: a boot block for memory that is not there",
    ),
    (
        "a flash full of blocks that fill all of the DDR",
        || {
            (
                block(0x0100, 0x8000_0000, 0x400_0000, 0).repeat(FLASH_SIZE / 16),
                Vec::new(),
            )
        },
        "it does not start: a boot stream that fills the memory again and again",
    ),
    (
        // from one word to CRC0_CTL, whose bit 0 starts the copy; then no block follows
        "a memory copy that starts itself",
        || {
            const FROM: u32 = 0x200a_0000;
            const TO: u32 = 0x200a_1000;
            let steps = [
                (0x11a0_1000, 1),
                (FROM + 0x04, 0x11a0_1000),
                (FROM + 0x0c, 0x10_0000),
                (FROM + 0x08, 0x221),
                (TO + 0x04, 0x200b_0000),
                (TO + 0x0c, 0x10_0000),
                (TO + 0x08, 0x223),
            ];
            (words(&steps), Vec::new())
        },
        "it does not start: bad boot block",
    ),
    (
        // R0 = 1; P0 = 0x20000000; [P0] = R0: the reset control unit
        "a program that resets the chip at once",
        || {
            let code = [0x6008, 0xe108, 0, 0xe148, 0x2000, 0x9300, 0, 0];
            (program(&code), Vec::new())
        },
        "HALT: a program that only resets the chip",
    ),
    (
        "more registers than the FPU has",
        || (good(), nordic(&[&load(0, 0), &[0xec90, 0x0aff]])),
        "undefined instruction ec900aff",
    ),
    (
        "a double that this FPU has not",
        || (good(), nordic(&[&load(0, 0), &[0xedd0, 0xfb00]])),
        "undefined instruction edd0fb00",
    ),
    (
        "a pair of registers past the last",
        || (good(), nordic(&[&[0xec41, 0x0a3f]])),
        "undefined instruction ec410a3f",
    ),
    (
        "a store across the end of the flash",
        || {
            let steps = [store(0x4001_e504, 1), store(0xf_fffe, 0)];
            (good(), nordic(&[&steps[0], &steps[1]]))
        },
        "bus error write 00100000",
    ),
    (
        "an event that leads to its own task",
        || {
            let steps = [
                store(0x4001_f510, 0x4001_4100),
                store(0x4001_f514, 0x4001_4000),
                store(0x4001_f518, 0x4001_4100),
                store(0x4001_f51c, 0x4001_4000),
                store(0x4001_f504, 3),
                // and again and again
                [&store(0x4001_4000, 1)[..], &[0xe7fd]].concat(),
            ];
            (good(), nordic(&steps.each_ref().map(|s| &s[..])))
        },
        "a chain without an end",
    ),
    (
        "a transfer around the end of all addresses",
        || {
            let steps = [store(0x4000_e504, 0xffff_fff0), store(0x4000_e000, 1)];
            (good(), nordic(&[&steps[0], &steps[1]]))
        },
        "moves 48 bytes at fffffff0",
    ),
    (
        "a serial transfer into the flash",
        || {
            let steps = [
                store(0x4002_3534, 0xf_fff8),
                store(0x4002_3538, u32::MAX),
                store(0x4002_3010, 1),
            ];
            (good(), nordic(&steps.each_ref().map(|s| &s[..])))
        },
        "moves 65535 bytes at 000ffff8",
    ),
    (
        // it sends, and then its state is written to
        "a radio that is told what it does",
        || {
            let begin = [store(0x4000_1200, 1), store(0x4000_1000, 1)];
            let ready = [&load(7, 0x4000_1100)[..], &[0x6839, 0x2900, 0xd0fc]].concat();
            let state = [store(0x4000_1550, 3), store(0x4000_1551, 3)];
            let parts = [&begin[0], &begin[1], &ready, &state[0], &state[1]];
            (good(), nordic(&parts.map(|p| &p[..])))
        },
        "",
    ),
    (
        // on some hosts this division is a trap
        "the lowest number divided by -1",
        || {
            let numbers = [load(1, 0x8000_0000), load(3, u32::MAX)];
            let divide = [0xfb91, 0xf2f3];
            (
                good(),
                nordic(&[&numbers[0], &numbers[1], &divide, TELL_R2]),
            )
        },
        "bus error write 80000000",
    ),
    (
        // s1 * s1 - s0 with a product that rounds to s0; r2 = that + 0x60000000
        "a product that is rounded before the sum",
        || {
            let numbers = [
                load(0, 0x3f80_1000),
                load(1, 0x3f80_0800),
                load(3, 0x6000_0000),
            ];
            let sum = [
                0xee00, 0x0a10, 0xee00, 0x1a90, 0xee10, 0x0aa0, 0xee10, 0x2a10, 0x18d2,
            ];
            let parts = [&numbers[0][..], &numbers[1], &numbers[2], &sum, TELL_R2];
            (good(), nordic(&parts))
        },
        "bus error write 60000000",
    ),
];

/// A flash whose bootloader is this program, in L1 memory.
fn program(code: &[u16]) -> Vec<u8> {
    let mut bootloader = flash(0xc000, 0x11a0_0000, code.len() as u32 * 2);
    bootloader.truncate(16);
    bootloader.extend(code.iter().flat_map(|w| w.to_le_bytes()));
    let firmware = Firmware {
        bootloader,
        os: vec![0],
        ..Firmware::default()
    };
    firmware.flash().unwrap()
}

/// IDLE, and back to it.
fn good() -> Vec<u8> {
    program(&[0x0020, 0x2fff, 0])
}

/// What the machine says about it.
fn run(memories: (Vec<u8>, Vec<u8>), name: &str) -> String {
    let file = format!(
        "{}/{}.txt",
        env!("CARGO_TARGET_TMPDIR"),
        name.replace(' ', "-")
    );
    let c = Config {
        flash: memories.0,
        nordic: memories.1,
        messages: Some(file.clone().into()),
        ..Config::default()
    };
    match Machine::open(&c) {
        Err(e) => e,
        Ok(mut unit) => {
            unit.run(HZ / 200);
            drop(unit);
            std::fs::read_to_string(file).unwrap()
        }
    }
}

#[test]
fn the_process_goes_on() {
    if let Ok(name) = std::env::var(CASE) {
        let (_, memories, wanted) = CASES.iter().find(|c| c.0 == name).unwrap();
        let said = run(memories(), &name);
        assert!(said.contains(wanted), "{name}: no {wanted:?} in\n{said}");
        return;
    }
    let me = std::env::current_exe().unwrap();
    let start = |c: &Case| {
        let mut child = Command::new(&me);
        child.env(CASE, c.0).stdout(Stdio::piped());
        (c.0, child.spawn().unwrap())
    };
    let end = Instant::now() + Duration::from_secs(30);
    let mut bad = Vec::new();
    for (name, mut child) in CASES.iter().map(start).collect::<Vec<_>>() {
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > end {
                child.kill().unwrap();
                break;
            }
            sleep(Duration::from_millis(5));
        }
        let o = child.wait_with_output().unwrap();
        if !o.status.success() {
            let said = String::from_utf8_lossy(&o.stdout);
            bad.push(format!("{name}: {}\n{said}", o.status));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
