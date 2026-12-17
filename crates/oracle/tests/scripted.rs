//! Runner tests on hand-made fixtures (`tests/fixtures/*.json`, no code from the device) with a
//! scripted CPU: each "instruction" is a list of effects keyed by PC, and the bytes in the
//! fixture's image at those PCs are the Blackfin+ encodings the runner's system-instruction
//! decoder looks at (CLI, STI, SSYNC, IDLE, RTS, NOP: the PRM's own opcodes).

use std::collections::HashMap;
use std::path::PathBuf;

use oracle::cpu::{FixtureCpu, MemoryHooks, StepResult};
use oracle::fixture::{End, ResultFile};
use oracle::report::{compare_results, run_fixture};
use oracle::{load_fixture, load_program, Fixture, Program};

#[derive(Clone)]
enum Op {
    Set(&'static str, u64),
    /// R<reg> = the register named `src` (a copy)
    Copy(&'static str, &'static str),
    Load {
        reg: &'static str,
        addr: &'static str,
        size: usize,
    },
    StoreReg {
        addr: &'static str,
        reg: &'static str,
        size: usize,
    },
    Store {
        addr: u32,
        bytes: Vec<u8>,
    },
    Jump(u32),
    Call(u32),
    Fault(&'static str),
}

#[derive(Default)]
struct ScriptedCpu {
    regs: HashMap<String, u64>,
    mem: HashMap<u32, u8>,
    prog: HashMap<u32, (Vec<Op>, u32)>,
}

impl ScriptedCpu {
    fn at(&mut self, pc: u32, len: u32, ops: Vec<Op>) {
        self.prog.insert(pc, (ops, len));
    }

    fn addr_of(&self, a: &str) -> u32 {
        if let Some(h) = a.strip_prefix("0x") {
            u32::from_str_radix(h, 16).unwrap()
        } else {
            self.regs.get(a).copied().unwrap_or(0) as u32
        }
    }
}

impl FixtureCpu for ScriptedCpu {
    fn reset(&mut self) {
        self.regs.clear();
        self.mem.clear();
    }

    fn set_reg(&mut self, name: &str, value: u64) -> Result<(), String> {
        self.regs.insert(name.to_string(), value);
        Ok(())
    }

    fn get_reg(&self, name: &str) -> Option<u64> {
        Some(self.regs.get(name).copied().unwrap_or(0))
    }

    fn load(&mut self, addr: u32, bytes: &[u8]) {
        for (i, b) in bytes.iter().enumerate() {
            self.mem.insert(addr.wrapping_add(i as u32), *b);
        }
    }

    fn read(&self, addr: u32, buf: &mut [u8]) {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = self
                .mem
                .get(&addr.wrapping_add(i as u32))
                .copied()
                .unwrap_or(0);
        }
    }

    fn step(&mut self, hooks: &mut dyn MemoryHooks) -> StepResult {
        let pc = self.regs.get("PC").copied().unwrap_or(0) as u32;
        let Some((ops, len)) = self.prog.get(&pc).cloned() else {
            return StepResult::Fault(format!("no scripted instruction at {:x}", pc));
        };
        let mut next = pc + len;
        for op in ops {
            match op {
                Op::Set(r, v) => {
                    self.regs.insert(r.into(), v);
                }
                Op::Copy(dst, src) => {
                    let v = self.regs.get(src).copied().unwrap_or(0);
                    self.regs.insert(dst.into(), v);
                }
                Op::Load { reg, addr, size } => {
                    let a = self.addr_of(addr);
                    let mut v = vec![0u8; size];
                    self.read(a, &mut v);
                    hooks.read(a, &mut v);
                    let mut x = 0u64;
                    for b in v.iter().rev() {
                        x = x << 8 | *b as u64;
                    }
                    self.regs.insert(reg.into(), x);
                }
                Op::StoreReg { addr, reg, size } => {
                    let a = self.addr_of(addr);
                    let v = self.regs.get(reg).copied().unwrap_or(0);
                    let bytes: Vec<u8> = (0..size).map(|i| (v >> (8 * i)) as u8).collect();
                    self.load(a, &bytes);
                    hooks.write(a, &bytes);
                }
                Op::Store { addr, bytes } => {
                    self.load(addr, &bytes);
                    hooks.write(addr, &bytes);
                }
                Op::Jump(t) => next = t,
                Op::Call(t) => {
                    self.regs.insert("RETS".into(), (pc + len) as u64);
                    next = t;
                }
                Op::Fault(why) => return StepResult::Fault(why.into()),
            }
        }
        self.regs.insert("PC".into(), next as u64);
        StepResult::Ok
    }
}

fn fixture(name: &str) -> (Fixture, Program) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let fx = load_fixture(&dir.join(name)).unwrap();
    let program = load_program(&dir.join("program.json")).unwrap();
    (fx, program)
}

/// The CPU that behaves as `sys_and_mmr.json` recorded: CLI, a global store, an MMR read and
/// write, STI, a stub call whose recorded effect fills a buffer, a load of that buffer, return.
fn sys_and_mmr_cpu() -> ScriptedCpu {
    let mut cpu = ScriptedCpu::default();
    cpu.at(
        0x8800_0100,
        2,
        vec![Op::Copy("R0", "IMASK"), Op::Set("IMASK", 0x1f)],
    ); // CLI R0
    cpu.at(
        0x8800_0102,
        2,
        vec![Op::StoreReg {
            addr: "0x88001000",
            reg: "R1",
            size: 4,
        }],
    );
    cpu.at(
        0x8800_0104,
        2,
        vec![Op::Load {
            reg: "R2",
            addr: "0x20040000",
            size: 4,
        }],
    );
    cpu.at(
        0x8800_0106,
        2,
        vec![Op::Store {
            addr: 0x2004_0004,
            bytes: vec![0x34, 0x12, 0, 0],
        }],
    );
    cpu.at(0x8800_0108, 2, vec![Op::Copy("IMASK", "R0")]); // STI R0
    cpu.at(
        0x8800_010a,
        4,
        vec![Op::Set("R0", 1), Op::Call(0x8800_0200)],
    );
    cpu.at(
        0x8800_010e,
        2,
        vec![Op::Load {
            reg: "R0",
            addr: "0x88f00000",
            size: 4,
        }],
    );
    cpu.at(0x8800_0110, 2, vec![Op::Jump(0x8fff_fff0)]); // RTS back to the harness
    cpu
}

#[test]
fn sys_and_mmr_passes() {
    let (fx, program) = fixture("sys_and_mmr.json");
    let mut cpu = sys_and_mmr_cpu();
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert_eq!(rep.fail, 0, "{:?}", rep.lines);
    assert_eq!(rep.pass, 1);
    assert_eq!(rep.cov, 8);
    assert!(
        rep.summary()
            .starts_with("orig-vs-cand: pass=1 fail=0 skip=0 cfault=0 cov=8/8(100%)"),
        "{}",
        rep.summary()
    );
    // the sequence the runner derived is the oracle's, entry for entry
    let case = &fx.cases[0];
    let run = oracle::harness::run_case(&fx, &program, case, &mut cpu);
    assert_eq!(
        run.result.seq,
        vec![
            "sys cli imask=881f",
            "mmr r 20040000/4",
            "mmr w 20040004/4=1234",
            "sys masked r=20040000 w=20040004-20040007,88001000-88001003",
            "sys sti imask=881f",
            "sys call 88000200",
        ]
    );
    assert_eq!(run.result.r0, 0xddcc_bbaa);
    assert_eq!(
        run.result.mmr(),
        vec![
            "W@20040004=34",
            "W@20040005=12",
            "W@20040006=00",
            "W@20040007=00"
        ]
    );
    assert_eq!(run.result.calls.len(), 1);
    assert_eq!(run.result.calls[0].args, vec![1, 0x88f0_0000, 0]); // R2 holds the MMR read (0)
    assert_eq!(run.result.end, Some(End::Return));
}

#[test]
fn negative_control_mutated_cpu() {
    let (fx, program) = fixture("sys_and_mmr.json");
    // the MMR write's value changes: caught in the MMR final values and in the ordered sequence
    let mut cpu = sys_and_mmr_cpu();
    cpu.at(
        0x8800_0106,
        2,
        vec![Op::Store {
            addr: 0x2004_0004,
            bytes: vec![0x35, 0x12, 0, 0],
        }],
    );
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert_eq!(rep.fail, 1, "{:?}", rep.lines);
    assert!(
        rep.lines[0].contains(
            "mmr [W@20040004=34, W@20040005=12, W@20040006=00, W@20040007=00] vs [W@20040004=35"
        ),
        "{}",
        rep.lines[0]
    );
    assert!(rep.lines[0].contains("cache ops 6 vs 6, first difference at 2: mmr w 20040004/4=1234 vs mmr w 20040004/4=1235"), "{}", rep.lines[0]);
    assert!(
        rep.lines[0].contains("mem 20040004 52 vs 53"),
        "{}",
        rep.lines[0]
    );

    // the STI goes missing (the instruction becomes a plain move): the masked region never closes
    let mut cpu = sys_and_mmr_cpu();
    cpu.at(0x8800_0108, 2, vec![]);
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert_eq!(rep.fail, 1);
    assert!(
        rep.lines[0].contains("IMASK 881f vs 1f"),
        "{}",
        rep.lines[0]
    );

    // a wrong return value
    let mut cpu = sys_and_mmr_cpu();
    cpu.at(0x8800_010e, 2, vec![Op::Set("R0", 0x1234)]);
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert!(
        rep.lines[0].contains("R0 ddccbbaa vs 1234"),
        "{}",
        rep.lines[0]
    );

    // a call to the wrong callee: the run cannot continue (no recorded effect) and says so
    let mut cpu = sys_and_mmr_cpu();
    cpu.at(
        0x8800_010a,
        4,
        vec![Op::Set("R0", 1), Op::Call(0x8800_0300)],
    );
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert_eq!(rep.cfault, 1);
    assert!(
        rep.lines[0].contains("candidate: diverged: call 0 pc 88000300 vs 88000200"),
        "{}",
        rep.lines[0]
    );

    // a fault
    let mut cpu = sys_and_mmr_cpu();
    cpu.at(0x8800_0104, 2, vec![Op::Fault("unimplemented")]);
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert!(
        rep.lines[0].contains("candidate: fault at 88000104: unimplemented"),
        "{}",
        rep.lines[0]
    );
}

#[test]
fn negative_control_mutated_fixture() {
    // the recording itself changed (one expected byte): the correct CPU now differs from it
    let (mut fx, program) = fixture("sys_and_mmr.json");
    let rec = fx.cases[0].result.as_mut().unwrap();
    rec.writes.insert(0x8800_1001, 0x55);
    let rep = run_fixture(&fx, &program, &mut sys_and_mmr_cpu());
    assert_eq!(rep.fail, 1);
    assert!(
        rep.lines[0].contains("mem 88001001 85 vs 0"),
        "{}",
        rep.lines[0]
    );
}

#[test]
fn rom_call_and_spin_halt() {
    let (fx, program) = fixture("rom.json");
    let mut cpu = ScriptedCpu::default();
    // a ROM division: the runner applies the recorded result at the ROM entry; then RTS
    cpu.at(
        0x8800_0100,
        4,
        vec![Op::Set("R0", 100), Op::Set("R1", 7), Op::Call(0x0402_0610)],
    );
    cpu.at(0x8800_0104, 2, vec![Op::Jump(0x8fff_fff0)]);
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert_eq!((rep.pass, rep.fail, rep.skip), (1, 0, 1), "{:?}", rep.lines);
    assert!(
        rep.lines[1].starts_with("1\tSKIP\toriginal: runaway"),
        "{}",
        rep.lines[1]
    );
    let r0 = oracle::harness::run_case(&fx, &program, &fx.cases[0], &mut cpu).result;
    assert_eq!(r0.r0, 14);
    assert_eq!(r0.rom.len(), 1);
    assert_eq!(
        r0.rom[0].input,
        [100, 7, 0x5a5a_0007, 0x5a5a_0000, 0x5a5a_0005]
    );
    // the ROM routine called with another divisor: the stricter ROM-call check reports it
    cpu.at(
        0x8800_0100,
        4,
        vec![Op::Set("R0", 100), Op::Set("R1", 8), Op::Call(0x0402_0610)],
    );
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert_eq!(rep.fail, 1);
    assert!(
        rep.lines[0].contains("rom 0 04020610 u32_div in R1 7 vs 8"),
        "{}",
        rep.lines[0]
    );

    // JUMP.S 0 with nothing changing: a spin-forever halt on the second pass
    let (fx, program) = fixture("spin.json");
    let mut cpu = ScriptedCpu::default();
    cpu.at(0x8800_0200, 2, vec![Op::Jump(0x8800_0200)]);
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert_eq!((rep.pass, rep.fail), (1, 0), "{:?}", rep.lines);
    let r = oracle::harness::run_case(&fx, &program, &fx.cases[0], &mut cpu).result;
    assert_eq!(r.end, Some(End::Spin));
    assert_eq!(r.steps, 1);
    // the loop that also loads memory is not a provable halt: a runaway instead
    cpu.at(
        0x8800_0200,
        2,
        vec![
            Op::Load {
                reg: "R3",
                addr: "0x88001000",
                size: 4,
            },
            Op::Jump(0x8800_0200),
        ],
    );
    let rep = run_fixture(&fx, &program, &mut cpu);
    assert_eq!(rep.cfault, 1);
    assert!(
        rep.lines[0].contains("candidate: runaway after 50 steps at 88000200"),
        "{}",
        rep.lines[0]
    );
}

#[test]
fn compare_result_file_round_trip() {
    let (fx, program) = fixture("sys_and_mmr.json");
    let run = oracle::harness::run_case(&fx, &program, &fx.cases[0], &mut sys_and_mmr_cpu());
    let v = oracle::fixture::result_file_value(
        &fx.function,
        fx.entry,
        &[(0, Some(run.result.clone()))],
        &[fx.entry],
    );
    let rf: ResultFile =
        oracle::fixture::parse_result_file(&oracle::json::parse(&v.to_json()).unwrap()).unwrap();
    let rep = compare_results(&fx, &rf);
    assert_eq!((rep.pass, rep.fail), (1, 0), "{:?}", rep.lines);
    // a result file without the case
    let rf = ResultFile {
        function: fx.function.clone(),
        cases: vec![],
        coverage: vec![],
    };
    let rep = compare_results(&fx, &rf);
    assert_eq!((rep.fail, rep.cfault), (1, 1));
}

/// Regenerates the recorded results of the hand-made fixtures from the scripted CPUs above
/// (`cargo test -p oracle --test scripted regen -- --ignored --nocapture`), printing one JSON
/// result per case; the fixture files hold the output under "result".
#[test]
#[ignore]
fn regen() {
    let (fx, program) = fixture("sys_and_mmr.json");
    let mut case = fx.cases[0].clone();
    // the stub's recorded effect (what the fixture recorder captures from the oracle's stub: a
    // scripted return value and a side effect filling the buffer at the second argument)
    case.result = Some(oracle::fixture::RunResult {
        status: "ok".into(),
        calls: vec![oracle::fixture::CallRec {
            pc: 0x8800_0200,
            args: vec![1, 0x88f0_0000, 0],
            content: vec![None, None, None],
            effect: oracle::fixture::Effect {
                r0: Some(5),
                r1: Some(0),
                writes: vec![oracle::fixture::Range {
                    addr: 0x88f0_0000,
                    bytes: vec![0xaa, 0xbb, 0xcc, 0xdd],
                }],
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    });
    let run = oracle::harness::run_case(&fx, &program, &case, &mut sys_and_mmr_cpu());
    println!(
        "sys_and_mmr 0 {}",
        oracle::fixture::result_value(&run.result).to_json()
    );
    let (fx, program) = fixture("rom.json");
    let mut cpu = ScriptedCpu::default();
    cpu.at(
        0x8800_0100,
        4,
        vec![Op::Set("R0", 100), Op::Set("R1", 7), Op::Call(0x0402_0610)],
    );
    cpu.at(0x8800_0104, 2, vec![Op::Jump(0x8fff_fff0)]);
    let mut case = fx.cases[0].clone();
    // the ROM call's recorded effect, as the fixture recorder would have captured it from the
    // oracle's model
    case.result = Some(oracle::fixture::RunResult {
        status: "ok".into(),
        rom: vec![oracle::fixture::RomRec {
            pc: 0x0402_0610,
            op: "u32_div".into(),
            step: 1,
            input: [100, 7, 0x5a5a_0002, 0x5a5a_0003, 0x5a5a_0005],
            output: [14, 7, 0x5a5a_0007, 0x5a5a_0000, 0],
            next: 0x8800_0104,
            writes: vec![],
        }],
        ..Default::default()
    });
    let run = oracle::harness::run_case(&fx, &program, &case, &mut cpu);
    println!(
        "rom 0 {}",
        oracle::fixture::result_value(&run.result).to_json()
    );
    let (fx, program) = fixture("spin.json");
    let mut cpu = ScriptedCpu::default();
    cpu.at(0x8800_0200, 2, vec![Op::Jump(0x8800_0200)]);
    let run = oracle::harness::run_case(&fx, &program, &fx.cases[0], &mut cpu);
    println!(
        "spin 0 {}",
        oracle::fixture::result_value(&run.result).to_json()
    );
}
