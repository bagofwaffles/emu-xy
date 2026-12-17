//! The run loop: drives a `FixtureCpu` through one case the way the function oracle's `run()`
//! drives the reference emulator through the original function, producing a `RunResult` in the
//! same vocabulary. Stubbed callees and modelled ROM routines take their effects from the
//! fixture's recording; everything else (the sequence of MMR, system-instruction, cache-op and
//! call entries, the masked-region access sets, the halt detection, the write tracking) is
//! computed here from the CPU's behaviour with the oracle's rules.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::cpu::{
    read_u16, read_u32, read_u8, read_vec, reg, FixtureCpu, MemoryHooks, StepResult, SNAPSHOT_REGS,
};
use crate::fixture::{
    is_mmr, CallRec, Case, Effect, End, Fixture, Program, Range, RomRec, RunResult,
};

const SYS_G6: [&str; 8] = [
    "LC0", "LT0", "LB0", "LC1", "LT1", "LB1", "CYCLES", "CYCLES2",
];
const SYS_G7: [&str; 8] = [
    "USP", "SEQSTAT", "SYSCFG", "RETI", "RETX", "RETN", "RETE", "EMUDAT",
];
const SYS_PREG: [&str; 8] = ["P0", "P1", "P2", "P3", "P4", "P5", "SP", "FP"];
const SAVED: [&str; 9] = ["R4", "R5", "R6", "R7", "P3", "P4", "P5", "FP", "SP"];

pub fn sys_core(a: u32) -> bool {
    (0x1fc0_0000..0x1fc0_4000).contains(&a)
}

fn sys_reg(g: u32, r: u32) -> Option<&'static str> {
    if g == 7 {
        Some(SYS_G7[r as usize])
    } else if g == 6 && r >= 6 {
        Some(SYS_G6[r as usize])
    } else {
        None
    }
}

/// The oracle's `hexs`: runs of consecutive addresses, "a-b,c".
pub fn hexs(s: &BTreeSet<u32>, step: u32) -> String {
    let mut out = String::new();
    let mut lo: Option<u32> = None;
    let mut prev = 0u32;
    let flush = |out: &mut String, lo: u32, prev: u32| {
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&format!("{:x}", lo));
        if lo != prev {
            out.push_str(&format!("-{:x}", prev));
        }
    };
    for &a in s {
        if let Some(l) = lo {
            if a == prev.wrapping_add(step) {
                prev = a;
                continue;
            }
            flush(&mut out, l, prev);
        }
        lo = Some(a);
        prev = a;
    }
    if let Some(l) = lo {
        flush(&mut out, l, prev);
    }
    out
}

/// The per-function constants the rules refer to.
#[derive(Clone, Copy)]
pub struct Geometry {
    pub stack_top: u32,
    pub frame_lo: u32,
    pub magic_ret: u32,
    pub blob: (u32, u32),
    pub body: (u32, u32),
}

impl Geometry {
    pub fn of(fx: &Fixture) -> Geometry {
        Geometry {
            stack_top: fx.stack_top,
            frame_lo: fx.frame_lo,
            magic_ret: fx.magic_ret,
            blob: fx.rules.blob_range,
            body: fx.body_range,
        }
    }

    /// A pointer into the function's own stack frame (the window the write comparison excludes).
    pub fn in_frame(&self, a: u32) -> bool {
        a >= self.frame_lo && a < self.stack_top.wrapping_add(12)
    }

    pub fn in_blob(&self, a: u32) -> bool {
        a >= self.blob.0 && a < self.blob.1
    }
}

/// The oracle's `readCStr`: NUL-terminated bytes at a plausible string pointer, else None.
pub fn read_cstr(cpu: &dyn FixtureCpu, fx: &Fixture, g: &Geometry, addr: u32) -> Option<Vec<u8>> {
    let r = &fx.rules;
    let extra = r
        .str_ranges
        .iter()
        .any(|(lo, hi)| addr >= *lo && addr < *hi);
    if !extra && (addr < 0x8000_0000 || addr >= g.stack_top) {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..r.str_max as u32 {
        let b = read_u8(cpu, addr.wrapping_add(i));
        if b == 0 {
            return if !out.is_empty() || (r.str_empty && (extra || g.in_blob(addr))) {
                Some(out)
            } else {
                None
            };
        }
        if i == 0 && !(0x09..=0x7e).contains(&b) {
            return None;
        }
        out.push(b);
    }
    Some(out)
}

/// The oracle's `fmtWords`: argument words a printf format consumes (capped at 16).
pub fn fmt_words(f: &[u8]) -> usize {
    let mut words = 0;
    let mut i = 0;
    while i < f.len() {
        if f[i] != b'%' {
            i += 1;
            continue;
        }
        i += 1;
        if i < f.len() && f[i] == b'%' {
            i += 1;
            continue;
        }
        let mut ll = 0;
        while i < f.len() {
            let ch = f[i];
            if ch == b'*' {
                words += 1;
            } else if ch == b'l' {
                ll += 1;
            } else if b"diouxXcspfFeEgGaAn".contains(&ch) {
                words += if ll >= 2 { 2 } else { 1 };
                break;
            } else if !b"-+ #0123456789.hjztqL".contains(&ch) {
                break;
            }
            i += 1;
        }
        i += 1;
    }
    words.min(16)
}

/// The hook state: what the memory accesses of executed instructions feed.
struct Hooks<'a> {
    fx: &'a Fixture,
    g: Geometry,
    seq: Vec<String>,
    written: BTreeSet<u32>,
    mem_acc: u64,
    pc: u32,
    sys_masked: bool,
    sys_rd: BTreeSet<u32>,
    sys_wr: BTreeSet<u32>,
    sys_events: u64,
    sys_args_hi: u32,
    read_seq: &'a HashMap<u32, Vec<Vec<u8>>>,
    read_pos: HashMap<u32, usize>,
    pending_cycles: u64,
    /// replay-style completeness check: data reads outside the loaded bytes (first few)
    loaded: Option<&'a Loaded>,
    unrecorded: Vec<String>,
    /// bytes a stub's side effect provided: readable without being "unrecorded", not written
    effect_bytes: HashSet<u32>,
}

/// The bytes the fixture loaded, for the completeness check and `same_value_writes_ok`.
pub struct Loaded {
    pub init: HashMap<u32, u8>,
}

impl Loaded {
    pub fn new(fx: &Fixture, case: &Case) -> Loaded {
        let mut init = HashMap::new();
        for r in fx.image.iter().chain(case.mem.iter()) {
            for (i, b) in r.bytes.iter().enumerate() {
                init.insert(r.addr.wrapping_add(i as u32), *b);
            }
        }
        Loaded { init }
    }
}

impl Hooks<'_> {
    fn logs_mmr(&self, a: u32) -> bool {
        is_mmr(a) || (self.fx.rules.mmr_log_core && (0x1fc0_0000..0x2000_0000).contains(&a))
    }

    fn sys_flush(&mut self) {
        if self.sys_rd.is_empty() && self.sys_wr.is_empty() {
            return;
        }
        self.seq.push(format!(
            "sys masked r={} w={}",
            hexs(&self.sys_rd, 4),
            hexs(&self.sys_wr, 1)
        ));
        self.sys_rd.clear();
        self.sys_wr.clear();
    }

    fn own_args(&self, a: u32) -> bool {
        a >= self.g.stack_top && a < self.sys_args_hi
    }
}

fn le_value(v: &[u8]) -> u64 {
    let mut x = 0u64;
    for k in (0..v.len().min(8)).rev() {
        x = x << 8 | v[k] as u64;
    }
    x
}

// Byte ranges are walked with wrapping offsets: `addr..addr.wrapping_add(size)` is empty when
// the access ends at the top of the address space (rt/fopen case 38 stores a halfword at
// 0xfffffffe), and the write would go untracked.
impl MemoryHooks for Hooks<'_> {
    fn read(&mut self, addr: u32, value: &mut [u8]) {
        let size = value.len() as u32;
        let fetch = addr >= self.pc && addr < self.pc.wrapping_add(8);
        if let Some(l) = self.loaded {
            if !fetch && self.unrecorded.len() < 8 {
                for q in (0..size).map(|k| addr.wrapping_add(k)) {
                    if !l.init.contains_key(&q)
                        && !self.written.contains(&q)
                        && !self.effect_bytes.contains(&q)
                    {
                        self.unrecorded.push(format!("{:x}/{}", addr, size));
                        break;
                    }
                }
            }
        }
        if !fetch {
            self.mem_acc += 1;
        }
        let r = &self.fx.rules;
        if r.sys_log && !fetch {
            if !r.mmr_log_core && sys_core(addr) {
                self.seq.push(format!("sys core r {:x}/{}", addr, size));
                self.sys_events += 1;
            }
            let mut own = !is_mmr(addr);
            for q in (0..size).map(|k| addr.wrapping_add(k)) {
                if !own {
                    break;
                }
                own = self.sys_wr.contains(&q);
            }
            if self.sys_masked
                && !own
                && !self.g.in_frame(addr)
                && !self.g.in_blob(addr)
                && !self.own_args(addr)
            {
                let mut q = addr & !3;
                while q < addr.wrapping_add(size) {
                    self.sys_rd.insert(q);
                    q = q.wrapping_add(4);
                }
            }
        }
        if let Some(seq) = self.read_seq.get(&addr) {
            if r.read_seq_log {
                self.seq.push(format!("seq r {:x}/{}", addr, size));
            }
            let k = *self.read_pos.get(&addr).unwrap_or(&0);
            if k < seq.len() {
                let v = &seq[k];
                let n = value.len().min(v.len());
                value[..n].copy_from_slice(&v[..n]);
                self.read_pos.insert(addr, k + 1);
            }
        }
        if r.mmr_log && self.logs_mmr(addr) {
            self.seq.push(format!("mmr r {:x}/{}", addr, size));
        }
        if let Some(n) = r.cycles_per_read.get(&addr) {
            self.pending_cycles += n;
        }
    }

    fn write(&mut self, addr: u32, value: &[u8]) {
        let size = value.len() as u32;
        for q in (0..size).map(|k| addr.wrapping_add(k)) {
            self.written.insert(q);
        }
        self.mem_acc += 1;
        let r = &self.fx.rules;
        if r.sys_log {
            if !r.mmr_log_core && sys_core(addr) {
                self.seq.push(format!(
                    "sys core w {:x}/{}={:x}",
                    addr,
                    size,
                    le_value(value)
                ));
                self.sys_events += 1;
            }
            if self.sys_masked
                && !self.g.in_frame(addr)
                && !self.g.in_blob(addr)
                && !self.own_args(addr)
            {
                for q in (0..size).map(|k| addr.wrapping_add(k)) {
                    self.sys_wr.insert(q);
                }
            }
        }
        if r.mmr_log && self.logs_mmr(addr) {
            self.seq
                .push(format!("mmr w {:x}/{}={:x}", addr, size, le_value(value)));
        }
    }
}

fn snapshot(cpu: &dyn FixtureCpu) -> Vec<u64> {
    SNAPSHOT_REGS
        .iter()
        .map(|r| cpu.get_reg(r).unwrap_or(0))
        .collect()
}

fn add_cycles(cpu: &mut dyn FixtureCpu, n: u64) {
    let cyc = (reg(cpu, "CYCLES2") << 32 | (reg(cpu, "CYCLES") & 0xffff_ffff)).wrapping_add(n);
    let _ = cpu.set_reg("CYCLES", cyc & 0xffff_ffff);
    let _ = cpu.set_reg("CYCLES2", (cyc >> 32) & 0xffff_ffff);
}

/// The oracle's `delayLoop`: the count of a software delay loop just entered at `pc`, else None.
fn delay_loop(cpu: &dyn FixtureCpu, pc: u32) -> Option<u64> {
    let w0 = read_u16(cpu, pc);
    if w0 & 0xff80 != 0xe080 {
        return None;
    }
    let u = (w0 >> 4) & 1;
    let lt = reg(cpu, &format!("LT{}", u)) as u32;
    let lb = reg(cpu, &format!("LB{}", u)) as u32;
    let lc = reg(cpu, &format!("LC{}", u));
    let npc = reg(cpu, "PC") as u32;
    if npc != lt || lc == 0 || reg(cpu, &format!("ZSKIP{}", u)) != 0 || lb < lt || lb - lt > 64 {
        return None;
    }
    let body = read_vec(cpu, lt, (lb - lt + 2) as usize);
    if body.iter().any(|b| *b != 0) {
        return None;
    }
    Some(lc)
}

/// The outcome of driving one case.
pub struct CaseRun {
    pub result: RunResult,
    pub covered: HashSet<u32>,
}

/// Drive `cpu` through `case` of `fx`. The CPU is reset and loaded here.
pub fn run_case(fx: &Fixture, program: &Program, case: &Case, cpu: &mut dyn FixtureCpu) -> CaseRun {
    let g = Geometry::of(fx);
    let rules = &fx.rules;
    let mut r = RunResult {
        status: "ok".into(),
        ..Default::default()
    };
    let mut covered = HashSet::new();
    let body: HashSet<u32> = fx.body.iter().copied().collect();

    cpu.reset();
    for rg in fx.image.iter().chain(case.mem.iter()) {
        cpu.load(rg.addr, &rg.bytes);
    }
    for (name, v) in &case.regs {
        if let Err(e) = cpu.set_reg(name, *v) {
            r.status = format!("setup: {}", e);
            return CaseRun { result: r, covered };
        }
    }
    let _ = cpu.set_reg("PC", fx.entry as u64);
    let loaded = Loaded::new(fx, case);

    // stubs: every function entry but the one under test and the case's (else the rules') real list
    let mut stubs: HashSet<u32> = program.entries.clone();
    stubs.remove(&fx.entry);
    for e in case.real.as_ref().unwrap_or(&rules.real) {
        stubs.remove(e);
    }
    let callee_args: HashMap<u32, usize> = rules
        .raw
        .get("callee_args")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, n)| {
                    u32::from_str_radix(k, 16)
                        .ok()
                        .map(|a| (a, n.as_u64().unwrap_or(3) as usize))
                })
                .collect()
        })
        .unwrap_or_default();
    let printf_args: HashMap<u32, usize> = rules
        .raw
        .get("printf_args")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, n)| {
                    u32::from_str_radix(k, 16)
                        .ok()
                        .map(|a| (a, n.as_u64().unwrap_or(0) as usize))
                })
                .collect()
        })
        .unwrap_or_default();

    let rec = case.result.as_ref();
    let mut hooks = Hooks {
        fx,
        g,
        seq: Vec::new(),
        written: BTreeSet::new(),
        mem_acc: 0,
        pc: 0,
        sys_masked: false,
        sys_rd: BTreeSet::new(),
        sys_wr: BTreeSet::new(),
        sys_events: 0,
        sys_args_hi: g
            .stack_top
            .wrapping_add(12 + 4 * case.args.saturating_sub(3) as u32),
        read_seq: &case.read_seq,
        read_pos: HashMap::new(),
        pending_cycles: 0,
        loaded: Some(&loaded),
        unrecorded: Vec::new(),
        effect_bytes: HashSet::new(),
    };
    let preserve_entry: Vec<u64> = rules
        .preserve_regs
        .iter()
        .map(|n| reg(cpu, n) & 0xffff_ffff)
        .collect();
    let mut spin_target: Option<u32> = None;
    let mut spin_acc = 0u64;
    let mut spin_snap: Vec<u64> = Vec::new();
    let mut idle_seen: HashMap<u32, (u64, Vec<u64>)> = HashMap::new();
    let mut call_ix = 0usize;
    let mut rom_ix = 0usize;
    let max_steps = case.max_steps;
    let mut n = 0u64;
    let finish = loop {
        let pc = reg(cpu, "PC") as u32;
        if pc == g.magic_ret {
            r.steps = n;
            break Some(End::Return);
        }
        if n >= max_steps {
            r.status = format!("runaway after {} steps at {:x}", n, pc);
            break None;
        }
        if body.contains(&pc) {
            covered.insert(pc);
        }
        if n > 0 && rules.rom_model && rules.rom_entries.contains_key(&pc) {
            let op = rules.rom_entries[&pc].clone();
            let input = [
                reg(cpu, "R0"),
                reg(cpu, "R1"),
                reg(cpu, "R2"),
                reg(cpu, "R3"),
                reg(cpu, "P0"),
            ]
            .map(|v| v as u32);
            spin_target = None;
            idle_seen.clear();
            let recorded = rec.and_then(|x| x.rom.get(rom_ix));
            let Some(ev) = recorded else {
                r.status = format!(
                    "diverged: rom call {} at {:x} beyond the recorded calls",
                    rom_ix, pc
                );
                break None;
            };
            if ev.pc != pc {
                r.status = format!("diverged: rom call {} pc {:x} vs {:x}", rom_ix, pc, ev.pc);
                break None;
            }
            rom_ix += 1;
            for w in &ev.writes {
                cpu.load(w.addr, &w.bytes);
                for q in 0..w.bytes.len() as u32 {
                    hooks.written.insert(w.addr.wrapping_add(q));
                }
            }
            for (i, name) in ["R0", "R1", "R2", "R3", "CC"].iter().enumerate() {
                let _ = cpu.set_reg(name, ev.output[i] as u64);
            }
            let _ = cpu.set_reg("PC", ev.next as u64);
            r.rom.push(RomRec {
                pc,
                op,
                step: n,
                input,
                output: ev.output,
                next: ev.next,
                writes: ev.writes.clone(),
            });
            continue;
        }
        if n > 0 && stubs.contains(&pc) {
            let csp = reg(cpu, "SP") as u32;
            let mut nargs = *callee_args.get(&pc).unwrap_or(&3);
            if let Some(&fi) = printf_args.get(&pc) {
                let fp = if fi < 3 {
                    reg(cpu, &format!("R{}", fi)) as u32
                } else {
                    read_u32(cpu, csp.wrapping_add(12 + 4 * (fi as u32 - 3)))
                };
                let words = read_cstr(cpu, fx, &g, fp)
                    .map(|f| fmt_words(&f))
                    .unwrap_or(0);
                nargs = nargs.max(fi + 1 + words);
            }
            let mut args = Vec::with_capacity(nargs);
            let mut content = Vec::with_capacity(nargs);
            for k in 0..nargs {
                let v = if k < 3 {
                    reg(cpu, &format!("R{}", k)) as u32
                } else {
                    read_u32(cpu, csp.wrapping_add(12 + 4 * (k as u32 - 3)))
                };
                args.push(v);
                content.push(read_cstr(cpu, fx, &g, v));
            }
            let mut call = CallRec {
                pc,
                args: args.clone(),
                content,
                ..Default::default()
            };
            let fsz = rules.frame_arg_bytes.get(&pc);
            for k in 0..nargs {
                let a = args[k];
                if !g.in_frame(a) || a < g.frame_lo {
                    continue;
                }
                let size = fsz.and_then(|s| s.get(k)).copied().unwrap_or(0);
                if size == 0 {
                    r.frame_ptrs += 1;
                    continue;
                }
                let fb = call.frame_bytes.get_or_insert_with(|| vec![None; nargs]);
                if size > 0 {
                    let mut bytes = read_vec(cpu, a, size as usize);
                    if let Some(derefs) = rules.frame_arg_deref.get(&pc) {
                        let mut extra = Vec::new();
                        for &(arg, off, n_bytes) in derefs {
                            let off = off as usize;
                            if arg != k as i64 || off + 4 > bytes.len() {
                                continue;
                            }
                            let w = u32::from_le_bytes([
                                bytes[off],
                                bytes[off + 1],
                                bytes[off + 2],
                                bytes[off + 3],
                            ]);
                            if !g.in_frame(w) {
                                continue;
                            }
                            let dn = if n_bytes < 0 {
                                let co = (-n_bytes - 1) as usize;
                                let cnt = if co + 4 <= bytes.len() {
                                    u32::from_le_bytes([
                                        bytes[co],
                                        bytes[co + 1],
                                        bytes[co + 2],
                                        bytes[co + 3],
                                    ]) as usize
                                } else {
                                    0
                                };
                                cnt.min(4096)
                            } else {
                                n_bytes as usize
                            };
                            for q in 0..4 {
                                bytes[off + q] = 0;
                            }
                            if dn > 0 {
                                extra.extend(read_vec(cpu, w, dn));
                            }
                        }
                        bytes.extend(extra);
                    }
                    fb[k] = Some(bytes);
                } else if size <= -2 {
                    let li = (-2 - size) as usize;
                    let flen = if li < nargs { args[li] as usize } else { 0 };
                    // The oracle reads `readMemory(addr, 0)` for a zero length, which the reference
                    // emulator answers with null, recorded as null (te/backplane_exit_bootloader
                    // case 15: arg1 = 0, the recording has no bytes for arg0).
                    fb[k] = (flen > 0).then(|| read_vec(cpu, a, flen.min(4096)));
                } else {
                    let mut s = Vec::new();
                    for q in 0..512u32 {
                        let ch = read_u8(cpu, a.wrapping_add(q));
                        if ch == 0 {
                            break;
                        }
                        s.push(ch);
                    }
                    fb[k] = Some(s);
                }
            }
            if rules.call_seq_log {
                hooks.seq.push(format!("call {:x}", pc));
            }
            if rules.sys_log {
                hooks.sys_flush();
                if !rules.call_seq_log {
                    hooks.seq.push(format!("sys call {:x}", pc));
                }
            }
            spin_target = None;
            idle_seen.clear();
            let recorded = rec.and_then(|x| x.calls.get(call_ix));
            let Some(rc) = recorded else {
                r.calls.push(call);
                r.status = format!(
                    "diverged: call {} at {:x} beyond the recorded calls",
                    call_ix, pc
                );
                break None;
            };
            if rc.pc != pc {
                r.calls.push(call);
                r.status = format!("diverged: call {} pc {:x} vs {:x}", call_ix, pc, rc.pc);
                break None;
            }
            call_ix += 1;
            let ef: &Effect = &rc.effect;
            if let Some(d) = &rc.data {
                call.data = Some(read_vec(
                    cpu,
                    if args.len() > 1 { args[1] } else { 0 },
                    d.len(),
                ));
            }
            call.effect = ef.clone();
            r.calls.push(call);
            if ef.noreturn {
                r.steps = n;
                break Some(End::Noreturn);
            }
            if ef.cycles != 0 {
                add_cycles(cpu, ef.cycles);
            }
            // A stub's side effect goes into memory without counting as written: the oracle
            // applies it with `writeMemory`, outside the tracked write set it compares, so a
            // recorded result has no `writes` entry for it (seen on cybt/CyBtldr_ReadLine case
            // 150, whose only recorded write is the function's own). ROM-model writes above are
            // different: the oracle adds them to the written set explicitly (`modelWrites`).
            for w in &ef.writes {
                cpu.load(w.addr, &w.bytes);
                for q in 0..w.bytes.len() as u32 {
                    hooks.effect_bytes.insert(w.addr.wrapping_add(q));
                }
            }
            if let Some(r0) = ef.r0 {
                let _ = cpu.set_reg("R0", r0 as u64);
            }
            if let Some(r1) = ef.r1 {
                let _ = cpu.set_reg("R1", r1 as u64);
            }
            let rets = reg(cpu, "RETS");
            let _ = cpu.set_reg("PC", rets);
            continue;
        }
        // the instruction's first word: system instructions (sys_log) and the no-op instructions
        // the oracle logs through callbacks (idle_log, emuexcpt_log, cache_ops_log)
        let w = read_u16(cpu, pc) as u32;
        let is_idle = w == 0x0020;
        let mut sys_post: Option<&'static str> = None;
        if rules.idle_log && is_idle {
            hooks.seq.push("idle".into());
        }
        if rules.emuexcpt_log && w == 0x0025 {
            hooks.seq.push("emuexcpt".into());
        }
        if rules.cache_ops_log && rules.cache_ops_nop && (w & 0xffc0) == 0x0240 {
            let op = ["prefetch", "flushinv", "flush", "iflush"][((w >> 3) & 3) as usize];
            hooks.seq.push(format!(
                "{} {:x}",
                op,
                reg(cpu, SYS_PREG[(w & 7) as usize]) & 0xffff_ffe0
            ));
        }
        if rules.sys_log {
            let mut ev: Option<String> = None;
            if w == 0x0020 {
                ev = if rules.idle_log {
                    None
                } else {
                    Some("idle".into())
                };
            } else if w == 0x0023 {
                ev = Some("csync".into());
            } else if w == 0x0024 {
                ev = Some("ssync".into());
            } else if w == 0x0025 {
                ev = if rules.emuexcpt_log {
                    None
                } else {
                    Some("emuexcpt".into())
                };
            } else if (0x0011..=0x0014).contains(&w) {
                ev = Some(["rti", "rtx", "rtn", "rte"][(w - 0x11) as usize].into());
            } else if w & 0xfff8 == 0x0030 {
                hooks.sys_flush();
                ev = Some(format!("cli imask={:x}", reg(cpu, "IMASK") & 0xffff_ffff));
                hooks.sys_masked = true;
            } else if w & 0xfff8 == 0x0040 {
                hooks.sys_flush();
                ev = Some(format!(
                    "sti imask={:x}",
                    reg(cpu, &format!("R{}", w & 7)) & 0xffff_ffff
                ));
                hooks.sys_masked = false;
            } else if w & 0xfff0 == 0x0090 {
                ev = Some(format!("raise {}", w & 15));
            } else if w & 0xfff0 == 0x00a0 {
                ev = Some(format!("excpt {}", w & 15));
            } else if w & 0xffc0 == 0x0240 && !rules.cache_ops_log {
                let op = ["prefetch", "flushinv", "flush", "iflush"][((w >> 3) & 3) as usize];
                ev = Some(format!(
                    "{} {:x}",
                    op,
                    reg(cpu, SYS_PREG[(w & 7) as usize]) & 0xffff_ffe0
                ));
            } else if w & 0xff80 == 0x0100 {
                let nm = sys_reg((w >> 3) & 7, w & 7);
                if let Some(nm) = nm {
                    if w & 0x40 != 0 {
                        ev = Some(format!("push {}", nm));
                    } else {
                        sys_post = Some(nm);
                    }
                }
            } else if w & 0xf000 == 0x3000 {
                let dn = sys_reg((w >> 9) & 7, (w >> 3) & 7);
                let sn = sys_reg((w >> 6) & 7, w & 7);
                if let Some(sn) = sn {
                    ev = Some(format!("={}", sn));
                }
                sys_post = dn;
            }
            if let Some(ev) = ev {
                hooks.seq.push(format!("sys {}", ev));
                hooks.sys_events += 1;
            }
        }
        hooks.pc = pc;
        hooks.pending_cycles = 0;
        let stepped = cpu.step(&mut hooks);
        if hooks.pending_cycles != 0 {
            add_cycles(cpu, hooks.pending_cycles);
        }
        if let StepResult::Fault(why) = stepped {
            r.status = format!("fault at {:x}: {}", pc, why);
            break None;
        }
        if let Some(nm) = sys_post {
            let v = reg(cpu, nm) & 0xffff_ffff;
            let vs = if g.in_blob(v as u32) || (v as u32 >= g.body.0 && (v as u32) < g.body.1) {
                "code".to_string()
            } else if g.in_frame(v as u32) {
                "frame".to_string()
            } else {
                format!("{:x}", v)
            };
            hooks.seq.push(format!("sys {}={}", nm, vs));
            hooks.sys_events += 1;
        }
        if rules.delay_loop_log {
            if let Some(dl) = delay_loop(cpu, pc) {
                hooks.seq.push(format!("delay {}", dl));
            }
        }
        if rules.spin_halt {
            let npc = reg(cpu, "PC") as u32;
            if npc <= pc {
                let snap = snapshot(cpu);
                if spin_target == Some(npc) && hooks.mem_acc == spin_acc && snap == spin_snap {
                    r.steps = n;
                    break Some(End::Spin);
                }
                spin_target = Some(npc);
                spin_acc = hooks.mem_acc;
                spin_snap = snap;
            }
        }
        if rules.idle_halt && is_idle {
            let snap = snapshot(cpu);
            if let Some((acc, prev)) = idle_seen.get(&pc) {
                if *acc == hooks.mem_acc && *prev == snap {
                    while hooks.seq.last().map(|s| s == "idle").unwrap_or(false) {
                        hooks.seq.pop();
                    }
                    hooks.seq.push("idle forever".into());
                    r.steps = n;
                    break Some(End::Idle);
                }
            }
            idle_seen.insert(pc, (hooks.mem_acc, snap));
        }
        n += 1;
    };
    r.unrecorded_reads = std::mem::take(&mut hooks.unrecorded);
    let Some(end) = finish else {
        r.seq = std::mem::take(&mut hooks.seq);
        return CaseRun { result: r, covered };
    };
    r.end = Some(end);
    if rules.sys_log {
        hooks.sys_flush();
        if hooks.sys_events == 0 {
            hooks.seq.retain(|e| !e.starts_with("sys call "));
        }
    }
    if let Some(want) = case.expect_ret {
        let got = reg(cpu, "R0") as u32;
        if want != got {
            r.oracle
                .push(format!("expect_ret {:x} got {:x}", want, got));
        }
    }
    for ex in &case.expect {
        let got = read_vec(cpu, ex.addr, ex.bytes.len());
        if let Some((k, (want, have))) = ex
            .bytes
            .iter()
            .zip(got.iter())
            .enumerate()
            .find(|(_, (w, h))| w != h)
        {
            r.oracle.push(format!(
                "expect {:08x}={:02x} got {:02x}",
                ex.addr.wrapping_add(k as u32),
                want,
                have
            ));
        }
    }
    r.r0 = reg(cpu, "R0") as u32;
    if rules.ret_str {
        r.r0str = read_cstr(cpu, fx, &g, r.r0);
    }
    r.r1 = reg(cpu, "R1") as u32;
    for s in SAVED {
        r.saved.push((s.into(), reg(cpu, s) & 0xffff_ffff));
    }
    for s in &rules.regs_compared {
        r.saved.push((s.clone(), reg(cpu, s) & 0xffff_ffff));
    }
    if rules.sys_imask {
        r.saved
            .push(("IMASK".into(), reg(cpu, "IMASK") & 0xffff_ffff));
    }
    if !r.noreturn() {
        for (k, name) in rules.preserve_regs.iter().enumerate() {
            let v = reg(cpu, name) & 0xffff_ffff;
            if v != preserve_entry[k] {
                r.preserve_bad
                    .push(format!("{} {:x}->{:x}", name, preserve_entry[k], v));
            }
        }
    }
    let mut writes: BTreeMap<u32, u8> = BTreeMap::new();
    for a in &hooks.written {
        writes.insert(*a, read_u8(cpu, *a));
    }
    // drop the function's own frame and the caller's R0-R2 area, and its own stack arguments
    let frame_hi = g.stack_top.wrapping_add(12);
    writes.retain(|a, _| !(*a >= g.frame_lo && *a < frame_hi));
    if rules.own_stack_args && case.args > 3 {
        let hi = frame_hi.wrapping_add(4 * (case.args as u32 - 3));
        writes.retain(|a, _| !(*a >= frame_hi && *a < hi));
    }
    if rules.mem_str_ptrs {
        for a in writes.keys().copied().collect::<Vec<_>>() {
            if a & 3 != 0 || !(1..4).all(|q| writes.contains_key(&a.wrapping_add(q))) {
                continue;
            }
            let v = u32::from_le_bytes([
                writes[&a],
                writes[&(a + 1)],
                writes[&(a + 2)],
                writes[&(a + 3)],
            ]);
            if let Some(s) = read_cstr(cpu, fx, &g, v) {
                r.str_words.insert(a, s);
            }
        }
    }
    if rules.same_value_writes_ok {
        writes.retain(|a, v| is_mmr(*a) || *v != *loaded.init.get(a).unwrap_or(&0));
    }
    r.writes = writes;
    r.seq = std::mem::take(&mut hooks.seq);
    CaseRun { result: r, covered }
}

/// The recorded effects of a case as `Range`s, for tests and tools.
pub fn effect_ranges(e: &Effect) -> &[Range] {
    &e.writes
}
