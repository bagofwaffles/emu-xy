//! Test harness for the interpreter: assembles a program with the Blackfin+ GNU toolchain into a
//! flat binary, loads it into a RAM-backed test bus and runs it. Tests report themselves
//! skipped (and pass vacuously) when the toolchain is not reachable.
//!
//! Toolchain lookup: `$EMU_XY_BFIN_BIN`, then `$OPXY_IMAGES/../tools/blackfin-plus-gnu/install/bin`
//! (a toolchain beside the images directory); otherwise none.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

use cpu_api::{Budget, Bus, BusFault, Cpu, Exit, HaltReason, IrqLines, RamWindow, Width};
use cpu_bf::interp::Interp;
use cpu_bf::translate::Translator;

pub const CODE_BASE: u32 = 0x11a0_0000;
pub const CODE_LEN: u32 = 0x1_0000;
pub const DATA_BASE: u32 = 0x1180_0000;
pub const DATA_LEN: u32 = 0x8000;
pub const L2_BASE: u32 = 0x0800_0000;
pub const L2_LEN: u32 = 0x4_0000;
pub const STACK_TOP: u32 = DATA_BASE + DATA_LEN - 16;
/// MMR space as the harness routes it: 0x1FC00000 to 0x30000000.
pub const MMR_BASE: u32 = 0x1fc0_0000;
pub const MMR_END: u32 = 0x3000_0000;

/// One RAM region of the test bus: a [`bus::RamBuf`], committed in a [`bus::GuestArena`] at its
/// guest address like the system bus's, so the translator's page-flag map covers it.
/// Reads and writes as a byte slice.
#[derive(Debug, Default)]
pub struct Mem(bus::RamBuf);

impl Mem {
    /// The three regions of a test bus in one fresh arena (each on the heap if the host refuses
    /// the reservation).
    fn regions() -> [Mem; 3] {
        let arena = bus::GuestArena::new();
        [
            (CODE_BASE, CODE_LEN),
            (DATA_BASE, DATA_LEN),
            (L2_BASE, L2_LEN),
        ]
        .map(|(b, l)| {
            Mem(arena
                .as_ref()
                .and_then(|a| a.region(b, l))
                .unwrap_or_else(|| bus::RamBuf::zeroed(l as usize)))
        })
    }

    fn base(&self) -> *mut u8 {
        self.0.base()
    }
}

impl PartialEq for Mem {
    fn eq(&self, other: &Mem) -> bool {
        **self == **other
    }
}

impl std::ops::Deref for Mem {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.0.bytes()
    }
}

impl std::ops::DerefMut for Mem {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.0.bytes_mut()
    }
}

pub fn toolchain_bin() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("EMU_XY_BFIN_BIN") {
        return Some(PathBuf::from(d));
    }
    if let Some(img) = std::env::var_os("OPXY_IMAGES") {
        let p = PathBuf::from(img).join("../tools/blackfin-plus-gnu/install/bin");
        if p.join("bfin-elf-as").is_file() {
            return Some(p);
        }
    }
    None
}

pub struct Program {
    pub bytes: Vec<u8>,
    pub symbols: HashMap<String, u32>,
}

impl Program {
    pub fn sym(&self, name: &str) -> u32 {
        *self
            .symbols
            .get(name)
            .unwrap_or_else(|| panic!("no symbol {name}"))
    }
}

/// Assemble and link `tests/asm/interp/<name>.s` at `CODE_BASE` into a flat binary.
pub fn assemble(name: &str) -> Result<Program, String> {
    let bin = toolchain_bin().ok_or("toolchain not configured")?;
    let asm_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/asm/interp");
    let src = asm_dir.join(format!("{name}.s"));
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("cpu-bf-interp-{}-{seq}-{name}", std::process::id()));
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let obj = out.join("a.o");
    let elf = out.join("a.elf");
    let flat = out.join("a.bin");
    let run = |cmd: &mut Command| -> Result<String, String> {
        let o = cmd
            .output()
            .map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
        if !o.status.success() {
            return Err(format!(
                "{:?} failed:\n{}",
                cmd.get_program(),
                String::from_utf8_lossy(&o.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    };
    run(Command::new(bin.join("bfin-elf-as"))
        .arg("-mcpu=bf706")
        .arg("-I")
        .arg(&asm_dir)
        .arg("-o")
        .arg(&obj)
        .arg(&src))?;
    run(Command::new(bin.join("bfin-elf-ld"))
        .arg(format!("-Ttext={CODE_BASE:#x}"))
        .arg("-e")
        .arg("_start")
        .arg("-o")
        .arg(&elf)
        .arg(&obj))?;
    run(Command::new(bin.join("bfin-elf-objcopy"))
        .arg("-O")
        .arg("binary")
        .arg("-j")
        .arg(".text")
        .arg(&elf)
        .arg(&flat))?;
    let nm = run(Command::new(bin.join("bfin-elf-nm")).arg(&elf))?;
    let mut symbols = HashMap::new();
    for line in nm.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() == 3 {
            if let Ok(v) = u32::from_str_radix(f[0], 16) {
                symbols.insert(f[2].to_owned(), v);
            }
        }
    }
    let bytes = std::fs::read(&flat).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&out);
    Ok(Program { bytes, symbols })
}

/// A test bus: three RAM regions, MMR space answered from a map of last-written values (or
/// 0), every MMR access logged, addresses at or above `fail_from` refused, interrupt lines the
/// test drives. With `windows` set (and no `fail_from`), its three regions are offered as
/// writable RAM windows (the paths through host pointers).
#[derive(Debug, Default)]
pub struct RamBus {
    pub code: Mem,
    pub data: Mem,
    pub l2: Mem,
    pub log: Vec<BusAccess>,
    pub values: BTreeMap<u32, u64>,
    pub fail_from: Option<u32>,
    pub windows: bool,
    /// The progress the core has reported (`Bus::elapse`), and its value at each MMR access.
    pub elapsed: u64,
    pub elapsed_at: Vec<u64>,
    /// Offer the steady-loop record (`Bus::steady_begin`, `docs/wait-loops.md`): every MMR read is
    /// stable except those of `counter_mmr`, which reads a count that each read advances (a
    /// register whose read has an effect).
    pub steady: bool,
    pub counter_mmr: Option<u32>,
    pub counter: u64,
    /// The number of logged MMR accesses from which a run of several turns is over
    /// (`Bus::turns_over`); 0: always, as a bus that does not know says.
    pub turns_until: usize,
    /// The record: open, every access stable so far, the reads.
    rec: Option<(bool, bool, Vec<SteadyRead>)>,
    lines: u16,
    rose: u16,
    dirty: bool,
}

/// A read the steady record holds: (address, width, value).
pub type SteadyRead = (u32, Width, u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusAccess {
    Read { addr: u32, width: Width },
    Write { addr: u32, width: Width, value: u64 },
}

impl RamBus {
    pub fn new() -> RamBus {
        let [code, data, l2] = Mem::regions();
        RamBus {
            code,
            data,
            l2,
            ..Default::default()
        }
    }

    /// Move all three regions to a fresh arena, contents kept: new window pointers, one new
    /// `host - guest`. The old memory is leaked, still mapped, so a store through a stale
    /// pointer lands there and shows as a difference.
    pub fn move_memories(&mut self) {
        let [mut code, mut data, mut l2] = Mem::regions();
        code.copy_from_slice(&self.code);
        data.copy_from_slice(&self.data);
        l2.copy_from_slice(&self.l2);
        std::mem::forget(std::mem::replace(&mut self.code, code));
        std::mem::forget(std::mem::replace(&mut self.data, data));
        std::mem::forget(std::mem::replace(&mut self.l2, l2));
    }

    pub fn set_irq(&mut self, line: u8, asserted: bool) {
        let bit = 1u16 << line;
        if asserted && self.lines & bit == 0 {
            self.rose |= bit;
        }
        if asserted {
            self.lines |= bit;
        } else {
            self.lines &= !bit;
        }
        self.dirty = true;
    }

    fn region(&self, addr: u32, n: u32) -> Option<(usize, bool)> {
        let inside = |base: u32, len: u32| {
            addr >= base && u64::from(addr) + u64::from(n) <= u64::from(base) + u64::from(len)
        };
        if inside(CODE_BASE, CODE_LEN) {
            Some(((addr - CODE_BASE) as usize, true))
        } else if inside(DATA_BASE, DATA_LEN) {
            Some(((addr - DATA_BASE) as usize, false))
        } else {
            None
        }
    }

    fn mem(&self, addr: u32) -> Option<(&[u8], usize)> {
        let in_range = |base: u32, len: u32| addr >= base && addr < base + len;
        if in_range(CODE_BASE, CODE_LEN) {
            Some((&*self.code, (addr - CODE_BASE) as usize))
        } else if in_range(DATA_BASE, DATA_LEN) {
            Some((&*self.data, (addr - DATA_BASE) as usize))
        } else if in_range(L2_BASE, L2_LEN) {
            Some((&*self.l2, (addr - L2_BASE) as usize))
        } else {
            None
        }
    }

    fn mem_mut(&mut self, addr: u32) -> Option<(&mut [u8], usize)> {
        let in_range = |base: u32, len: u32| addr >= base && addr < base + len;
        if in_range(CODE_BASE, CODE_LEN) {
            Some((&mut *self.code, (addr - CODE_BASE) as usize))
        } else if in_range(DATA_BASE, DATA_LEN) {
            Some((&mut *self.data, (addr - DATA_BASE) as usize))
        } else if in_range(L2_BASE, L2_LEN) {
            Some((&mut *self.l2, (addr - L2_BASE) as usize))
        } else {
            None
        }
    }

    pub fn write_mem(&mut self, addr: u32, bytes: &[u8]) {
        let (m, off) = self.mem_mut(addr).expect("address in a RAM region");
        m[off..off + bytes.len()].copy_from_slice(bytes);
    }

    pub fn read_u32(&self, addr: u32) -> u32 {
        let (m, off) = self.mem(addr).expect("address in a RAM region");
        u32::from_le_bytes([m[off], m[off + 1], m[off + 2], m[off + 3]])
    }

    pub fn read_u16(&self, addr: u32) -> u16 {
        let (m, off) = self.mem(addr).expect("address in a RAM region");
        u16::from_le_bytes([m[off], m[off + 1]])
    }

    pub fn read_u8(&self, addr: u32) -> u8 {
        let (m, off) = self.mem(addr).expect("address in a RAM region");
        m[off]
    }

    fn is_mmr(addr: u32) -> bool {
        (MMR_BASE..MMR_END).contains(&addr)
    }

    fn check(&self, addr: u32, width: Width) -> Result<(), BusFault> {
        if self.fail_from.is_some_and(|f| addr >= f) {
            return Err(BusFault::Unmapped { addr });
        }
        if Self::is_mmr(addr) && !addr.is_multiple_of(u32::from(width.bytes())) {
            return Err(BusFault::Misaligned { addr, width });
        }
        Ok(())
    }
}

impl Bus for RamBus {
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.check(addr, width)?;
        if Self::is_mmr(addr) {
            self.log.push(BusAccess::Read { addr, width });
            self.elapsed_at.push(self.elapsed);
            let v = if self.counter_mmr == Some(addr) {
                self.counter += 1;
                self.counter & width.mask()
            } else {
                self.values.get(&addr).copied().unwrap_or(0) & width.mask()
            };
            if let Some((true, ok, reads)) = self.rec.as_mut() {
                *ok &= self.counter_mmr != Some(addr);
                reads.push((addr, width, v));
            }
            return Ok(v);
        }
        let n = usize::from(width.bytes());
        let (m, off) = self.mem(addr).ok_or(BusFault::Unmapped { addr })?;
        if off + n > m.len() {
            return Err(BusFault::Unmapped { addr });
        }
        let mut b = [0u8; 8];
        b[..n].copy_from_slice(&m[off..off + n]);
        Ok(u64::from_le_bytes(b))
    }

    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.check(addr, width)?;
        if Self::is_mmr(addr) {
            if let Some((true, ok, _)) = self.rec.as_mut() {
                *ok = false;
            }
            self.log.push(BusAccess::Write { addr, width, value });
            self.elapsed_at.push(self.elapsed);
            self.values.insert(addr, value & width.mask());
            return Ok(());
        }
        let n = usize::from(width.bytes());
        let (m, off) = self.mem_mut(addr).ok_or(BusFault::Unmapped { addr })?;
        if off + n > m.len() {
            return Err(BusFault::Unmapped { addr });
        }
        m[off..off + n].copy_from_slice(&value.to_le_bytes()[..n]);
        Ok(())
    }

    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        if Self::is_mmr(addr) {
            return Err(BusFault::Unmapped { addr });
        }
        self.read(addr, width)
    }

    #[allow(unsafe_code)]
    fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
        // `read` and `write` of these regions only copy bytes (no log, no refusal: `fail_from`
        // unset), so a pointer may stand in for them. The buffers are never resized, and not
        // touched while the core runs: the bus is borrowed by `Cpu::run` for the whole call.
        if !self.windows || self.fail_from.is_some() {
            return;
        }
        for (base, m) in [
            (CODE_BASE, &mut self.code),
            (DATA_BASE, &mut self.data),
            (L2_BASE, &mut self.l2),
        ] {
            // SAFETY: `m` is `len` bytes owned by this bus, which outlives the run (see above);
            // `base()` is the buffer's own raw pointer, not one derived from a reference.
            sink(unsafe { RamWindow::new(base, m.len() as u32, m.base(), true) });
        }
    }

    fn elapse(&mut self, cycles: u64) {
        self.elapsed += cycles;
    }

    fn turns_over(&mut self) -> bool {
        self.log.len() >= self.turns_until
    }

    fn steady_begin(&mut self) -> bool {
        if !self.steady {
            return false;
        }
        self.rec = Some((true, true, Vec::new()));
        true
    }

    fn steady_end(&mut self) -> Option<u32> {
        let (open, ok, reads) = self.rec.as_mut()?;
        let was = std::mem::replace(open, false);
        (was && *ok).then_some(reads.len() as u32)
    }

    /// The log sees a replayed read as the access it stands for (its `elapsed_at` is the
    /// progress reported so far: no device saw the read, so no time is attached to it).
    fn steady_replay(&mut self, first: u32, count: u32) {
        if let Some((_, _, reads)) = self.rec.as_ref() {
            let r: Vec<_> = reads
                .iter()
                .skip(first as usize)
                .take(count as usize)
                .copied()
                .collect();
            for (addr, width, _) in r {
                self.log.push(BusAccess::Read { addr, width });
                self.elapsed_at.push(self.elapsed);
            }
        }
    }

    fn poll_irq(&mut self) -> Option<IrqLines> {
        if self.dirty {
            self.dirty = false;
            let rose = std::mem::take(&mut self.rose);
            Some(IrqLines {
                level: self.lines,
                rose,
            })
        } else {
            None
        }
    }
}

/// A program loaded into a fresh interpreter, PC at its start, SP and FP at the stack top;
/// `None` (after printing why) when the toolchain is not reachable.
pub fn load(name: &str) -> Option<(Interp, RamBus, Program)> {
    let prog = match assemble(name) {
        Ok(p) => p,
        Err(e) if toolchain_bin().is_none() => {
            eprintln!("SKIPPED: {e}");
            return None;
        }
        Err(e) => panic!("{name}: {e}"),
    };
    let mut bus = RamBus::new();
    bus.write_mem(CODE_BASE, &prog.bytes);
    let mut cpu = Interp::new();
    cpu.reset(CODE_BASE);
    cpu.regs_mut().sp = STACK_TOP;
    cpu.regs_mut().fp = STACK_TOP;
    Some((cpu, bus, prog))
}

/// As [`load`], on the translator tier, compiling every block on its first dispatch.
pub fn load_translator(name: &str) -> Option<(Translator, RamBus, Program)> {
    load_translator_tier(name, 1)
}

/// As [`load_translator`], compiling a block on its `tier_after`th dispatch and interpreting it
/// from its decode before that (`Translator::set_tier_after`).
pub fn load_translator_tier(name: &str, tier_after: u32) -> Option<(Translator, RamBus, Program)> {
    let prog = match assemble(name) {
        Ok(p) => p,
        Err(e) if toolchain_bin().is_none() => {
            eprintln!("SKIPPED: {e}");
            return None;
        }
        Err(e) => panic!("{name}: {e}"),
    };
    let mut bus = RamBus::new();
    bus.write_mem(CODE_BASE, &prog.bytes);
    let mut cpu = Translator::new();
    cpu.set_tier_after(tier_after);
    // `EMU_XY_CODE_CACHE=DIR`: every translator of the suite uses the persistent code cache
    // there (run twice, cold then warm: `docs/translator.md`).
    if let Some(dir) = std::env::var_os("EMU_XY_CODE_CACHE").filter(|v| v != "off") {
        cpu.set_code_cache(std::path::Path::new(&dir), "master")
            .expect("code cache");
    }
    cpu.reset(CODE_BASE);
    cpu.regs_mut().sp = STACK_TOP;
    cpu.regs_mut().fp = STACK_TOP;
    Some((cpu, bus, prog))
}

/// Run until the program ends with `EMUEXCPT` (the `END` marker); panics on any other exit.
pub fn run_to_end(cpu: &mut dyn Cpu, bus: &mut RamBus, budget: u64) -> u64 {
    let (n, exit) = cpu.run(bus, Budget::instructions(budget));
    assert_eq!(
        exit,
        Exit::Halt(HaltReason::Emulation),
        "unexpected exit at pc={:#x} after {n} instructions",
        cpu.regs().pc
    );
    n
}

pub fn regs(cpu: &Interp) -> Vec<u32> {
    cpu.regs().r.to_vec()
}
