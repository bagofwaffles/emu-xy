//! The load-time walk (`docs/translator.md`, "The pinned-register tier"): after a restore, before
//! the first instruction runs, the translator discovers the code the restored state leads to and
//! compiles it straight into the pinned tier, so the milliseconds after the restore do not discover
//! and compile thousands of blocks one dispatch at a time.
//!
//! Seeds: the pc, the return registers (RETS, RETI, RETX, RETN, RETE), the loop tops and the
//! event vectors; then the words of the small RAM windows (the L1 and L2 memories) that point
//! into a 4 KiB page of the code found and begin a function there (`precompile::prologue`, the
//! pointer scan of `precompile`). From each seed the walk follows the static successors
//! (`precompile::successors`) through the translator's own discovery (`get_block`: the
//! loop-bottom rules, the trap ranges, the mode of the moment). A function is walked depth first,
//! its fall-through first and its calls queued for later, so the fast forms of a function's
//! blocks lie together in the code buffer in the order its code falls through (layout by
//! function).
//!
//! What it does not seed, by measurement (the report): saved return addresses (words after a
//! `CALL` on the stacks and in the small windows) found a few hundred more blocks for the first
//! millisecond but also "code" in pages the guest writes as data, whose stores then all took the
//! store barrier's slow path (the song's 6 s ran on 1.8x the host instructions); a scan of the
//! large window (DDR) cost most of a second and did not reach the task resumption points the
//! first milliseconds run.
//!
//! Not state: the walk adds blocks the dispatcher would otherwise discover at their first
//! dispatch, and every tier is exact, so a block found here runs as it would have run had it been
//! found then. It touches nothing the guest can see: its fetches put back the instruction CPLB
//! status and fault address a refused fetch records (`Mmu::check_fetch`), it reads only the plain
//! RAM the bus offers as windows (never a device-backed window, whose reads reach a device model),
//! and it does not run while anything observes fetches (a memory hook, a wait-loop witness).

use cpu_api::Bus;

use super::{precompile, AddrSet, Translator};
use crate::decode::{Flow, Target};

/// The longest block in bytes (`block::MAX_BLOCK` instructions of at most 8 bytes): a start is
/// walked only when all of it lies in one RAM window.
const MAX_BLOCK_BYTES: u32 = 64 * 8;

/// RAM windows at most this long are scanned for words pointing into the code found.
const SCAN_WINDOW_MAX: u32 = 4 << 20;

/// What a walk did (diagnostics: the `walk:` line of `EMU_XY_STATS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkReport {
    /// Seeds from the registers, and from the pointer scan.
    pub seeds: u64,
    pub pointer_seeds: u64,
    /// Starts looked at, blocks discovered, of them compiled into the pinned tier.
    pub starts: u64,
    pub blocks: u64,
    pub pinned: u64,
    /// Host time (diagnostics only).
    pub ns: u64,
}

impl Translator {
    /// Run the load-time walk now if one is due (`walk_due`, set by a restore) and allowed: the
    /// pinned tier would run the blocks, and nothing observes fetches.
    pub(crate) fn walk_if_due(&mut self, bus: &mut dyn Bus) {
        if !std::mem::take(&mut self.walk_due) {
            return;
        }
        if !self.walk_on
            || !self.pin_takes(false)
            || self.interp.hooks.mem.is_some()
            || self.interp.wit.is_some()
        {
            return;
        }
        let t0 = std::time::Instant::now();
        let tw = self.warm_t0();
        let (istat, ifault) = (self.interp.mmu.istat, self.interp.mmu.ifault);
        if let Some(w) = self.warm.as_mut() {
            w.nested = true;
        }
        let r = self.walk(bus);
        if let Some(w) = self.warm.as_mut() {
            w.nested = false;
        }
        self.interp.mmu.istat = istat;
        self.interp.mmu.ifault = ifault;
        self.warm_note(super::warm::Kind::Walk, tw);
        let ns = t0.elapsed().as_nanos() as u64;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(p) = self.pin.as_mut() {
            p.stats.walk_blocks += r.pinned;
            p.stats.walk_ns += ns;
        }
        // Host times, so only with `EMU_XY_STATS` (as the `pin:` line).
        if self.slow_ops.is_some() {
            let (hot, cold) = self.pin_code_hot_cold();
            eprintln!(
                "walk: {:?} code hot {hot} cold {cold} bytes",
                WalkReport { ns, ..r }
            );
        }
    }

    fn walk(&mut self, bus: &mut dyn Bus) -> WalkReport {
        let mut rep = WalkReport::default();
        let sup = self.interp.supervisor();
        let mut windows: Vec<(u32, u32)> = Vec::new();
        bus.ram_windows(&mut |w| windows.push((w.base(), w.len())));
        let inside = |pc: u32| {
            windows.iter().any(|&(b, l)| {
                pc >= b && u64::from(pc - b) + u64::from(MAX_BLOCK_BYTES) <= u64::from(l)
            })
        };
        let r = &self.interp.regs;
        let mut fns: std::collections::VecDeque<u32> =
            [r.pc, r.rets, r.reti, r.retx, r.retn, r.rete]
                .into_iter()
                .chain(r.lt)
                .chain(self.interp.cec.evt)
                .collect();
        rep.seeds = fns.len() as u64;
        let mut seen = AddrSet::default();
        let mut code_pages: Vec<u64> = vec![0; 1 << 14];
        let mut from_ptr = AddrSet::default();
        let mut stack: Vec<u32> = Vec::new();
        let mut local: Vec<u32> = Vec::new();
        let mut scanned = false;
        let mut walked: Vec<u32> = Vec::new();
        loop {
            while let Some(f) = fns.pop_front() {
                stack.push(f);
                while let Some(pc) = stack.pop() {
                    if pc & 1 != 0 || !seen.insert(pc) || !inside(pc) || self.interp.trapped(pc) {
                        continue;
                    }
                    rep.starts += 1;
                    // A pointer seed is taken where a function begins only (`precompile`).
                    if from_ptr.contains(&pc) {
                        let d = super::block::discover(
                            &mut self.interp,
                            bus,
                            pc,
                            super::block::MAX_BLOCK,
                            &self.known_bottoms,
                            sup,
                        );
                        if !d.is_some_and(|d| precompile::prologue(&d.insns)) {
                            continue;
                        }
                    }
                    let Some(id) = self.get_block(bus, pc, sup, false) else {
                        continue;
                    };
                    rep.blocks += 1;
                    walked.push(pc);
                    let page = (pc >> 12) as usize;
                    code_pages[page >> 6] |= 1 << (page & 63);
                    if self.walk_pin(id) {
                        rep.pinned += 1;
                    }
                    let Some(b) = self.blocks[id as usize].as_ref() else {
                        continue;
                    };
                    local.clear();
                    fns.extend(split_successors(&b.insns, &mut local));
                    // Pushed last, so walked next: the fall-through.
                    stack.extend(local.iter().rev());
                }
            }
            if scanned {
                break;
            }
            scanned = true;
            let small: Vec<(u32, u32)> = windows
                .iter()
                .copied()
                .filter(|&(_, l)| l <= SCAN_WINDOW_MAX)
                .collect();
            let more = pointer_words(&mut self.interp.ram, &small, &seen, &code_pages);
            rep.pointer_seeds = more.len() as u64;
            from_ptr.extend(more.iter().copied());
            fns.extend(more);
        }
        // Starts whose block a loop bottom found later split (`register_bottom` drops it): once
        // more, now that the bottoms are known.
        for pc in walked {
            if self.lookup(pc, sup, false).is_none() {
                if let Some(id) = self.get_block(bus, pc, sup, false) {
                    if self.walk_pin(id) {
                        rep.pinned += 1;
                    }
                }
            }
        }
        rep
    }

    /// Compile a walked block into the pinned tier unless it was offered to it before; whether
    /// the tier holds it.
    fn walk_pin(&mut self, id: u32) -> bool {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let tried = self.blocks[id as usize]
                .as_ref()
                .is_none_or(|b| b.pin_tried || b.func != 0);
            if tried {
                return self.pin.as_ref().is_some_and(|p| p.has(id));
            }
            self.promote_pin(id)
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            let _ = id;
            false
        }
    }

    /// The pinned tier's code bytes, hot and cold (diagnostics).
    pub(crate) fn pin_code_hot_cold(&self) -> (usize, usize) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            self.pin.as_ref().map_or((0, 0), |p| p.code_hot_cold())
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            (0, 0)
        }
    }
}

/// [`precompile::successors`] split by kind: the call targets (returned, walked as functions of
/// their own later) and the rest into `local` (the function's own code: the fall-through or a
/// call's return address first, then a branch target, then the loop tops).
fn split_successors(insns: &[super::ctx::Decoded], local: &mut Vec<u32>) -> Vec<u32> {
    let mut calls = Vec::new();
    let Some(last) = insns.last() else {
        return calls;
    };
    let flow = last
        .insn
        .slots()
        .iter()
        .map(|s| s.flow)
        .find(|f| !matches!(f, Flow::Seq))
        .unwrap_or(Flow::Seq);
    let stat = |t: Target| match t {
        Target::PcRel(o) => Some(last.pc.wrapping_add(o as u32)),
        Target::Abs(a) => Some(a),
        Target::Reg(_) | Target::PcPlusReg(_) => None,
    };
    match flow {
        Flow::Seq | Flow::Event | Flow::LoopSetup { .. } => local.push(last.next),
        Flow::Jump(t) => local.extend(stat(t)),
        Flow::CondJump { target, .. } => {
            local.push(last.next);
            local.extend(stat(target));
        }
        Flow::Call(t) => {
            local.push(last.next);
            calls.extend(stat(t));
        }
        Flow::Return(_) => {}
    }
    for d in insns {
        for s in d.insn.slots() {
            if let Flow::LoopSetup { top, .. } = s.flow {
                local.push(d.pc.wrapping_add(top as u32));
            }
        }
    }
    // The same set as `precompile::successors`.
    debug_assert!({
        let mut all = Vec::new();
        precompile::successors(insns, &mut all);
        let mut mine: Vec<u32> = local.iter().chain(calls.iter()).copied().collect();
        all.sort_unstable();
        all.dedup();
        mine.sort_unstable();
        mine.dedup();
        all == mine
    });
    calls
}

/// The aligned words of `windows` whose values are even addresses in a 4 KiB page whose bit is
/// set in `pages` and not in `seen` (each once, in address order): function pointers, as
/// `precompile`'s pointer scan finds them. Read through the run's RAM view (the plain RAM the
/// bus offers; no device).
fn pointer_words(
    ram: &mut crate::interp::ram::RamView,
    windows: &[(u32, u32)],
    seen: &AddrSet,
    pages: &[u64],
) -> Vec<u32> {
    let mut out = Vec::new();
    let mut picked = AddrSet::default();
    let mut ws = windows.to_vec();
    ws.sort_unstable();
    for (base, len) in ws {
        let end = u64::from(base) + u64::from(len);
        let mut a = u64::from(base.next_multiple_of(4));
        while a + 4 <= end {
            if let Some(v) = ram.read(a as u32, cpu_api::Width::B4) {
                let v = v as u32;
                let page = (v >> 12) as usize;
                if v & 1 == 0
                    && pages[page >> 6] & (1 << (page & 63)) != 0
                    && !seen.contains(&v)
                    && picked.insert(v)
                {
                    out.push(v);
                }
            }
            a += 4;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode;
    use crate::translate::ctx::Decoded;

    fn block(pc: u32, words: &[u16]) -> Vec<Decoded> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut at = 0usize;
        let mut out = Vec::new();
        while at < bytes.len() {
            let insn = decode(&bytes[at..]).expect("decodes");
            let a = pc + at as u32;
            out.push(Decoded {
                pc: a,
                next: a + u32::from(insn.len),
                insn,
                slow: false,
                par: None,
                event: false,
                term: false,
            });
            at += usize::from(insn.len);
        }
        out
    }

    // Encodings as in `precompile::tests` (PRM ch. 20): JUMP.S 0x2000 | pcrel12/2, IF CC JUMP
    // 0x1800 | pcrel10/2, CALL pcrel24/2 as 0xE3 and 16 bits, RTS 0x0010.

    #[test]
    fn a_call_is_a_function_of_its_own_and_its_return_address_local() {
        let b = block(0x2000, &[0xe300, 0x0080]);
        let mut local = Vec::new();
        let calls = split_successors(&b, &mut local);
        assert_eq!(calls, [0x2100]);
        assert_eq!(local, [0x2004]);
    }

    #[test]
    fn a_conditional_branch_falls_through_first() {
        let b = block(0x1000, &[0x1804]);
        let mut local = Vec::new();
        let calls = split_successors(&b, &mut local);
        assert!(calls.is_empty());
        assert_eq!(local, [0x1002, 0x1008]);
    }

    #[test]
    fn a_return_has_no_successor() {
        let b = block(0x1000, &[0x0010]);
        let mut local = Vec::new();
        assert!(split_successors(&b, &mut local).is_empty());
        assert!(local.is_empty());
    }
}
