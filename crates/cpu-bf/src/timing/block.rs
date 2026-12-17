//! The static per-block cost summary the translator tier charges per executed block.
//!
//! A block is a straight-line run of decoded instructions ending at a change of flow (or at a
//! loop bottom). [`block_cost`] issues it through the same [`PipeState`] the interpreter uses,
//! starting from an empty scoreboard, and adds the exit cost for each way the last instruction
//! can leave. What the static figure cannot know, and therefore where the two tiers may differ
//! (the tiers' `cycles()` may differ "only by the amount the timing model documents",
//! `cpu-api`):
//!
//! 1. hazards whose producer is in an earlier block (the scoreboard starts empty);
//! 2. costs that depend on run-time state, flagged by [`BlockCost::dynamic`]: LT/LB writes
//!    when LOOP-REG-LTLB-ACTIVE and -IDLE differ (the static figure charges IDLE), the first
//!    loop-back after an LSETUP with a start
//!    offset, CSYNC/SSYNC draining loads from earlier blocks, and every memory-side cost
//!    (MMR rules, and with the features on, fetch, cache and DMA rules), since addresses are
//!    unknown statically.
//!
//! With the default rule values (unknown latencies at 0) item 1 is always 0 cycles, and a block
//! with `dynamic == false` costs exactly what the interpreter charges for it instruction by
//! instruction (a test checks this).

use crate::decode::{Flow, Insn, Op, Reg, Target};

use super::pipe::{self, PipeState, SyncKind};
use super::rules::RuleId;
use super::TimingConfig;

/// The static cost of one block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BlockCost {
    pub insns: u32,
    /// Cycles from the first instruction's issue to the end of the last one's issue: base
    /// costs plus intra-block operand stalls, plus the LC-write replays (LOOP-REG-LC).
    pub issue: u64,
    /// Of `issue`, the operand stalls.
    pub stall: u64,
    /// Added when the last instruction falls through (a conditional branch not taken; 0 for
    /// a non-branch, including a loop bottom that loops back: LOOP-BACK is 0).
    pub exit_fall: u64,
    /// Added when the last instruction's change of flow is taken.
    pub exit_taken: u64,
    /// The block has run-time-dependent costs the static figure leaves out (module docs).
    pub dynamic: bool,
}

impl BlockCost {
    /// The block's cost for one execution with the given exit.
    pub fn cycles(&self, taken: bool) -> u64 {
        self.issue
            + if taken {
                self.exit_taken
            } else {
                self.exit_fall
            }
    }
}

/// The static cost of `block` (instructions in execution order) under `cfg`, with SYSCFG.BPEN
/// off.
pub fn block_cost(cfg: &TimingConfig, block: &[Insn]) -> BlockCost {
    let refs: Vec<&Insn> = block.iter().collect();
    block_cost_at(cfg, &refs, false, &mut |_| {})
}

/// What the timed translator charges for a block: the cycles through each instruction from the
/// block's start (`cum[k]`, instruction `k` included) and the exit costs, indexed by SYSCFG.BPEN
/// (0 off, 1 on: the forms the branch predictor takes, `TimingModel::post`), which the firmware
/// may change between two blocks.
#[derive(Clone, Debug, PartialEq, Eq, Default, Hash)]
pub struct Timeline {
    pub cum: Vec<u64>,
    pub exit_fall: [u64; 2],
    pub exit_taken: [u64; 2],
    /// Sixteenths of a cycle charged at the block's entry (the timed translator's fetch
    /// estimate, EST-FETCH); 0 from [`timeline`].
    pub entry_ticks: u64,
    /// The timed translator's data estimate, sixteenths of a cycle an access whose line the
    /// recent-line table holds and one whose line it does not (EST-DATA-HIT, EST-DATA-MISS);
    /// 0 from [`timeline`].
    pub data_ticks: [u64; 2],
    /// Per load (its index in the block), the cycles from its issue to the first instruction
    /// that reads its result or the result of a later load (loads complete in order), less that
    /// read's hazard latency (`TimingModel::note_slack`): a line fill whose data comes later
    /// stalls by the difference. A result the block does not
    /// read counts as read at the block's end; in a loop of one block ([`timeline_loop`]) the
    /// next pass is read as well, and a result no pass reads gets `u16::MAX`. Loads whose
    /// result the block may not show (`complete` false, a capped block) have no entry.
    pub slack: Vec<(u32, u16)>,
}

impl Timeline {
    /// The cycles of the first `done` instructions (no exit cost).
    pub fn upto(&self, done: usize) -> u64 {
        if done == 0 {
            0
        } else {
            self.cum[done - 1]
        }
    }

    /// The exit cost with BPEN as `bp_on`, taken or not.
    pub fn exit(&self, bp_on: bool, taken: bool) -> u64 {
        let k = usize::from(bp_on);
        if taken {
            self.exit_taken[k]
        } else {
            self.exit_fall[k]
        }
    }
}

/// Whether `insn` is a branch of a form the BP predicts (PRM Table 4-6): a conditional jump,
/// a JUMP or CALL to an immediate target, or RTS.
pub fn bp_form(insn: &Insn) -> bool {
    match insn.flow() {
        Flow::CondJump { .. } => true,
        Flow::Jump(t) | Flow::Call(t) => !matches!(t, Target::Reg(_) | Target::PcPlusReg(_)),
        Flow::Return(r) => r == Reg::Rets,
        _ => false,
    }
}

/// The block's [`Timeline`] (module docs: the scoreboard starts empty at the block's start).
pub fn timeline(cfg: &TimingConfig, block: &[&Insn]) -> Timeline {
    let mut cum = Vec::with_capacity(block.len());
    let off = block_cost_at(cfg, block, false, &mut |t| cum.push(t));
    let on = block_cost_at(cfg, block, true, &mut |_| {});
    Timeline {
        cum,
        exit_fall: [off.exit_fall, on.exit_fall],
        exit_taken: [off.exit_taken, on.exit_taken],
        entry_ticks: 0,
        data_ticks: [0; 2],
        slack: Vec::new(),
    }
}

/// [`timeline`] for a block that may be a loop of its own (`wrap`: its last instruction is a
/// loop bottom whose top is the block's first), with the loads' slack (`Timeline::slack`;
/// `complete`: the block ends at a terminator or a loop bottom, not at a cap). A loop of one
/// block pays, before its first instruction, the stalls a pass takes from the previous pass's
/// producers, which the block's own timeline starts without: the block issued twice, the
/// second pass less the first. The first pass after the `LSETUP` pays it as well.
pub fn timeline_loop(cfg: &TimingConfig, block: &[&Insn], wrap: bool, complete: bool) -> Timeline {
    let mut t = timeline(cfg, block);
    let n = block.len();
    let twice: Vec<&Insn> = if wrap {
        block.iter().chain(block.iter()).copied().collect()
    } else {
        block.to_vec()
    };
    let v = |r: RuleId| cfg.value(r);
    let mut p = PipeState::default();
    let mut at = Vec::with_capacity(twice.len());
    let mut end_first = 0;
    for (k, insn) in twice.iter().enumerate() {
        let is = p.issue(insn, &v, &mut |_| {});
        at.push(is.at);
        if k + 1 == n {
            end_first = p.now;
        }
    }
    if wrap {
        let first = end_first;
        let second = p.now - end_first;
        let w = second.saturating_sub(first);
        for c in &mut t.cum {
            *c += w;
        }
    }
    // Per load of `twice`, the cycle its result is first needed (`None`: not in the block).
    let mut need: Vec<Option<Option<u64>>> = vec![None; twice.len()];
    for (i, item) in need.iter_mut().enumerate() {
        let mut dests: Vec<Reg> = Vec::new();
        for slot in twice[i].slots() {
            for r in pipe::regs_of(slot.writes) {
                if pipe::producer(slot, r) == pipe::Producer::Load && !dests.contains(&r) {
                    dests.push(r);
                }
            }
        }
        if dests.is_empty() {
            continue;
        }
        let mut slack = None;
        'scan: for j in i + 1..twice.len() {
            for slot in twice[j].slots() {
                for r in pipe::regs_of(slot.reads) {
                    if dests.contains(&r) {
                        let rule =
                            pipe::hazard_rule_for(pipe::Producer::Load, pipe::role(slot, r), r);
                        let s = (at[j] - at[i]).saturating_sub(v(rule));
                        slack = Some(slack.map_or(s, |x: u64| x.min(s)));
                    }
                }
            }
            if slack.is_some() {
                break 'scan;
            }
            // A later write ends the result's life.
            for slot in twice[j].slots() {
                dests.retain(|&r| !slot.writes.contains(r));
            }
            if dests.is_empty() {
                break 'scan;
            }
        }
        *item = Some(slack.map(|s| at[i] + s));
    }
    for i in 0..n {
        let Some(own) = need[i] else {
            continue;
        };
        // Loads complete in order: a later load's result waits for this one's data too, so
        // this load's data is needed by the first use of its own result or of a later load's.
        let first = need[i..]
            .iter()
            .filter_map(|x| x.flatten())
            .chain(own)
            .min();
        let s = match first {
            Some(u) => u.saturating_sub(at[i]),
            None if wrap => u64::from(u16::MAX),
            None if complete => end_first - at[i],
            None => continue,
        };
        t.slack.push((i as u32, s.min(u64::from(u16::MAX)) as u16));
    }
    t
}

fn block_cost_at(
    cfg: &TimingConfig,
    block: &[&Insn],
    bp_on: bool,
    at: &mut dyn FnMut(u64),
) -> BlockCost {
    let mut p = PipeState::default();
    let mut c = BlockCost::default();
    let v = |r: RuleId| cfg.value(r);
    let dyn_mem = cfg.value(RuleId::MmrCoreRead) != 0
        || cfg.value(RuleId::MmrCoreOrder) != 0
        || cfg.value(RuleId::MmrSysRead) != 0
        || cfg.value(RuleId::MmrSysWrite) != 0
        || cfg!(any(
            feature = "timing-fetch",
            feature = "timing-data",
            feature = "timing-dma"
        ));
    for (k, &insn) in block.iter().enumerate() {
        let start = p.now;
        let is = p.issue(insn, &v, &mut |_| {});
        c.insns += 1;
        c.stall += is.stall;
        let mut replay = 0;
        if insn.slots()[0].op != Op::LoopSetup {
            for r in [Reg::Lc0, Reg::Lc1] {
                if insn.writes.contains(r) {
                    replay += v(RuleId::LoopRegLc);
                }
            }
            // LT/LB replay while the matching LC is non-zero (LOOP-REG-LTLB-ACTIVE), else
            // LOOP-REG-LTLB-IDLE: the idle price, run-time-dependent only when they differ.
            for r in [Reg::Lt0, Reg::Lb0, Reg::Lt1, Reg::Lb1] {
                if insn.writes.contains(r) {
                    replay += v(RuleId::LoopRegIdle);
                    c.dynamic |= v(RuleId::LoopRegActive) != v(RuleId::LoopRegIdle);
                }
            }
        }
        for s in insn.slots() {
            if s.mem.is_some() && dyn_mem {
                c.dynamic = true;
            }
            if pipe::sync_kind(s) != SyncKind::Other {
                c.dynamic = true;
            }
        }
        p.delay(replay);
        c.issue += p.now - start;
        if let Flow::LoopSetup { .. } = insn.flow() {
            c.dynamic |= pipe::loop_setup_soff(&insn.slots()[0]);
            if k + 1 < block.len() {
                // an LSETUP inside the block falls through into its loop
                c.issue += v(RuleId::LoopSetup);
            }
        }
        at(c.issue);
    }
    let Some(&last) = block.last() else {
        return c;
    };
    let (fall, taken) = match last.flow() {
        Flow::CondJump { bp, .. } => match (bp_on, bp) {
            (false, true) => (v(RuleId::CondNtMiss), v(RuleId::CondTOk)),
            (false, false) => (v(RuleId::CondNtOk), v(RuleId::CondTMiss)),
            (true, true) => (v(RuleId::BpCondNtBp), v(RuleId::BpCondTBp)),
            (true, false) => (v(RuleId::CondNtOk), v(RuleId::BpCondT)),
        },
        Flow::Jump(t) | Flow::Call(t) => {
            let r = if matches!(t, Target::Reg(_) | Target::PcPlusReg(_)) {
                RuleId::Indirect
            } else if !bp_on {
                RuleId::Uncond
            } else if last.len == 2 && matches!(last.flow(), Flow::Jump(_)) {
                RuleId::BpJumpS
            } else {
                RuleId::BpJump
            };
            (0, v(r))
        }
        Flow::Return(r) => (
            0,
            v(if r != Reg::Rets {
                RuleId::Rtx
            } else if bp_on {
                RuleId::BpRts
            } else {
                RuleId::Rts
            }),
        ),
        Flow::LoopSetup { .. } => (
            v(RuleId::LoopSetup),
            v(RuleId::LoopSetup) + v(RuleId::LoopSkip),
        ),
        _ => (0, 0),
    };
    c.exit_fall = fall;
    c.exit_taken = taken;
    c
}
