//! Block discovery: decode from an address until a block boundary, planning each instruction.
//!
//! A block ends after an instruction that changes control flow or may change the event or mode
//! state (`plan::terminates`), at an instruction whose address is a known loop bottom (the
//! loop logic is compiled there), before an instruction in the trap range, before one that
//! does not fetch or decode (the dispatcher runs it on the interpreter, which raises the
//! exception), and at `MAX_BLOCK` instructions.

use cpu_api::Bus;

use super::ctx::Decoded;
use super::plan::{event_exit, event_sensitive, plan, plan_bundle, terminates, Plan};
use crate::decode::Flow;
use crate::interp::Interp;

pub const MAX_BLOCK: usize = 64;

pub struct Discovered {
    pub insns: Vec<Decoded>,
    pub plans: Vec<Plan>,
    /// The last instruction is a known loop bottom.
    pub bottom: bool,
    /// Loop bottoms the `LSETUP`s in the block name.
    pub new_bottoms: Vec<u32>,
    /// The same `LSETUP`s' loops, (bottom, top).
    pub loops: Vec<(u32, u32)>,
}

/// `p`, an `LSETUPZ` or `LSETUPLEZ`, with the address its skip goes to: after the bottom
/// instruction, whose first parcel says how long it is, as the interpreter reads it at each skip
/// (`Interp::exec_lsetup`). The block depends on that parcel too (`BlockData::extents`).
/// `None`, and the interpreter runs it: the parcel does not fetch (a skip raises then), a hook
/// wants to see each fetch, or the exact data-side pricing prices the set-up at run time.
fn resolve_skip(interp: &Interp, bus: &mut dyn Bus, mut p: Plan) -> Option<Plan> {
    let exact = interp.static_timing && crate::translate::timed::EXACT_DATA;
    if exact || interp.hooks.mem.is_some() {
        return None;
    }
    if let Plan::Lsetup {
        bottom,
        skip: Some(k),
        ..
    } = &mut p
    {
        let hw0 = bus.fetch(*bottom, cpu_api::Width::B2).ok()? as u16;
        k.to = bottom.wrapping_add(u32::from(crate::decode::parcel_len(hw0)));
    }
    Some(p)
}

/// Decode a block starting at `pc`. `None` when the first instruction does not fetch or
/// decode. `max` bounds the length (1 for the single-instruction blocks of budget tails).
pub fn discover(
    interp: &mut Interp,
    bus: &mut dyn Bus,
    pc: u32,
    max: usize,
    known_bottoms: &super::AddrSet,
    sup: bool,
) -> Option<Discovered> {
    // Room for a typical block up front: a `Decoded` is over a kilobyte, so a `Vec`
    // grown from empty starts at one element and reallocates, moving every instruction, at 2, 4,
    // 8 and 16 (`block::discover` was the main `realloc` caller in the OS run). The block keeps
    // `insns`, so it is trimmed once at the end.
    let mut insns = Vec::with_capacity(max.min(16));
    let mut plans = Vec::new();
    let mut new_bottoms = Vec::new();
    let mut loops = Vec::new();
    let mut bottom = false;
    let mut at = pc;
    loop {
        let insn = match interp.fetch_decode(bus, at) {
            Ok(i) => i,
            Err(_) if insns.is_empty() => return None,
            Err(_) => break,
        };
        let next = at.wrapping_add(u32::from(insn.len));
        let (p, par) = if insn.bundle {
            match plan_bundle(&insn, at, sup) {
                Some((p, par)) => (p, Some(par)),
                None => (Plan::Slow, None),
            }
        } else {
            (plan(&insn.slots[0], at, sup), None)
        };
        // With the data cache modelled, a cache instruction runs on the interpreter, which
        // reports it to the bus (`Interp::dc_cache_op`).
        let p = if interp.dc_on
            && insn
                .slots()
                .iter()
                .any(|s| s.op == crate::decode::Op::CacheCtrl)
        {
            Plan::Slow
        } else {
            p
        };
        let p = match p {
            Plan::Lsetup { skip: Some(_), .. } => {
                resolve_skip(interp, bus, p).unwrap_or(Plan::Slow)
            }
            p => p,
        };
        let event = if insn.bundle {
            insn.slots().iter().any(event_sensitive)
        } else {
            event_exit(&insn.slots[0], &p)
        };
        let term = insn.slots().iter().any(terminates);
        // The timed translator's exact pricing prices a cache-control instruction and an
        // `LSETUP` at run time in the interpreter (`TimingModel::cache_op`,
        // `TimingModel::lsetup_cost`); the estimate keeps them compiled.
        let p = if interp.static_timing
            && crate::translate::timed::EXACT_DATA
            && matches!(p, Plan::Cache { .. } | Plan::Lsetup { .. })
        {
            Plan::Slow
        } else {
            p
        };
        for s in insn.slots() {
            if let Flow::LoopSetup { bottom, top, .. } = s.flow {
                let b = at.wrapping_add(bottom as u32);
                new_bottoms.push(b);
                // A start offset of 0 is the instruction after the LSETUP (`exec_lsetup`).
                let t = if top == 0 {
                    at.wrapping_add(4)
                } else {
                    at.wrapping_add(top as u32)
                };
                loops.push((b, t));
            }
        }
        insns.push(Decoded {
            pc: at,
            next,
            insn,
            slow: p == Plan::Slow,
            par,
            event,
            term,
        });
        plans.push(p);
        if known_bottoms.contains(&at) {
            bottom = true;
            break;
        }
        if term || insns.len() >= max {
            break;
        }
        if interp.trapped(next) {
            break;
        }
        at = next;
    }
    insns.shrink_to_fit();
    Some(Discovered {
        insns,
        plans,
        bottom,
        new_bottoms,
        loops,
    })
}
