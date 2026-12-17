//! The oracle fixture adapter (`interp::fixture`, `oracle::cpu::FixtureCpu`): registers by the
//! fixtures' register names, flat memory, one instruction per step with its data accesses
//! reported, a load's bytes replaceable, no CYCLES ticking of its own (the function oracle adds
//! cycles only through its rules), IDLE and EMUEXCPT as no-ops, an exception as a fault.
use cpu_bf::interp::fixture::FixtureInterp;
use oracle::cpu::{FixtureCpu, MemoryHooks, StepResult};

#[derive(Default)]
struct Log {
    reads: Vec<(u32, Vec<u8>)>,
    writes: Vec<(u32, Vec<u8>)>,
    replace: Option<(u32, Vec<u8>)>,
}

impl MemoryHooks for Log {
    fn read(&mut self, addr: u32, value: &mut [u8]) {
        if let Some((a, v)) = &self.replace {
            if *a == addr {
                value.copy_from_slice(&v[..value.len()]);
            }
        }
        self.reads.push((addr, value.to_vec()));
    }
    fn write(&mut self, addr: u32, value: &[u8]) {
        self.writes.push((addr, value.to_vec()));
    }
}

#[test]
fn registers_memory_and_steps() {
    let mut cpu = FixtureInterp::new();
    cpu.reset();
    cpu.set_reg("A1", 0xff_1234_5678).unwrap();
    assert_eq!(cpu.get_reg("A1"), Some(0xff_1234_5678));
    cpu.set_reg("CC", 1).unwrap();
    assert_eq!(cpu.get_reg("ASTAT"), Some(0x20));
    // The fixtures' ASTAT bits as registers (the te_c fixtures set AC0).
    cpu.set_reg("AC0", 1).unwrap();
    cpu.set_reg("AV1S", 1).unwrap();
    assert_eq!(cpu.get_reg("ASTAT"), Some(0x20 | 0x1000 | 0x8_0000));
    assert_eq!(cpu.get_reg("AC0"), Some(1));
    cpu.set_reg("AC0", 0).unwrap();
    assert_eq!(cpu.get_reg("ASTAT"), Some(0x20 | 0x8_0000));
    assert!(cpu.set_reg("ZSKIP0", 1).is_err());
    assert_eq!(cpu.get_reg("ZSKIP0"), None);
    // r0 = [p0]; [p1] = r0; nop; idle; emuexcpt; r0 = r0 + r0
    cpu.set_reg("P0", 0x8800_1000).unwrap();
    cpu.set_reg("P1", 0x8800_2000).unwrap();
    cpu.set_reg("SYSCFG", 2).unwrap();
    cpu.load(0x8800_1000, &[0x78, 0x56, 0x34, 0x12]);
    cpu.load(
        0x11a0_0000,
        &[
            0x00, 0x91, 0x08, 0x93, 0x00, 0x00, 0x20, 0x00, 0x25, 0x00, 0x00, 0x50,
        ],
    );
    cpu.set_reg("PC", 0x11a0_0000).unwrap();
    let mut log = Log {
        replace: Some((0x8800_1000, vec![1, 0, 0, 0])),
        ..Default::default()
    };
    assert_eq!(cpu.step(&mut log), StepResult::Ok);
    assert_eq!(cpu.get_reg("R0"), Some(1), "the hook replaced the load");
    assert_eq!(log.reads, vec![(0x8800_1000, vec![1, 0, 0, 0])]);
    assert_eq!(cpu.step(&mut log), StepResult::Ok);
    assert_eq!(log.writes, vec![(0x8800_2000, vec![1, 0, 0, 0])]);
    let mut b = [0u8; 4];
    cpu.read(0x8800_2000, &mut b);
    assert_eq!(b, [1, 0, 0, 0]);
    for _ in 0..3 {
        assert_eq!(cpu.step(&mut log), StepResult::Ok, "nop, idle, emuexcpt");
    }
    assert_eq!(cpu.get_reg("PC"), Some(0x11a0_000a));
    assert_eq!(cpu.get_reg("CYCLES"), Some(0), "no ticking in fixture mode");
    assert_eq!(cpu.step(&mut log), StepResult::Ok);
    assert_eq!(cpu.get_reg("R0"), Some(2));
    // an undecodable word is a fault
    cpu.load(0x11a0_000c, &[0x01, 0x00]);
    assert!(matches!(cpu.step(&mut log), StepResult::Fault(_)));
    cpu.reset();
    assert_eq!(cpu.get_reg("R0"), Some(0));
    cpu.read(0x8800_2000, &mut b);
    assert_eq!(b, [0, 0, 0, 0], "reset empties memory");
}
