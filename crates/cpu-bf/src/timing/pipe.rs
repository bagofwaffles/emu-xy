//! The pipeline state the interpreter advances per instruction, and the classification of each
//! instruction's operands and results the hazard rules key on.
//!
//! The model is a scoreboard over the PRM's ten-stage pipeline (Table 4-2, p. 4-4). It keeps one
//! clock, `now`: the cycle at which the next instruction may enter the decoder. An instruction
//! issues at `now` plus the largest stall its operands impose, occupies the decoder for its base
//! cost, and then leaves `now` at the end of its issue plus whatever change-of-flow or memory
//! penalty its outcome adds. For each register the model remembers when it was last written and
//! by which kind of producer; a read waits until `written + 1 + latency(producer, consumer)`,
//! where the latency is the value of the hazard rule for that pair (`H-*` in
//! [`super::rules`]). Every such latency is `Unknown` in the PRM and is 0 unless overridden, so
//! by default the scoreboard records and never stalls; the machinery is what measured numbers
//! plug into.

use crate::decode::{Flow, Insn, MemKind, Op, Operand, Reg, Slot, Target, TimingClass, NREG};

use super::rules::RuleId;

/// What produced a register's value (the producer side of a hazard rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Producer {
    /// A data memory load (including pops and UNLINK).
    Load = 0,
    /// DAG arithmetic, including pointer post-modify of a load or store.
    Dag = 1,
    /// ALU, shifter, video ALU, register move, immediate load, CC operation, divide step.
    Compute = 2,
    /// Multiplier result to a data register.
    Mac = 3,
    /// An accumulator write.
    Acc = 4,
    /// A sequencer or system register write.
    SysReg = 5,
}

impl Producer {
    fn from_u8(v: u8) -> Producer {
        match v {
            0 => Producer::Load,
            1 => Producer::Dag,
            3 => Producer::Mac,
            4 => Producer::Acc,
            5 => Producer::SysReg,
            _ => Producer::Compute,
        }
    }
}

/// How an operand is consumed (the consumer side of a hazard rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// An operand of an ALU, shifter or video unit.
    Compute,
    /// An operand of a multiplier (MAC), read in EX1 (p. 4-5).
    Mac,
    /// An address, index, modify or pointer-arithmetic operand (DAG, the AC stage).
    Dag,
    /// The data of a store.
    StoreData,
    /// CC read by a conditional branch.
    Branch,
    /// A sequencer or system register read (RETS by RTS, LC, SYSCFG, ...).
    SysReg,
}

/// Registers of the DAG register file (p. 6-1: P, SP, FP, I, M, B, L).
pub fn is_dag_reg(r: Reg) -> bool {
    (r as u8) >= Reg::P0 as u8 && (r as u8) <= Reg::L3 as u8
}

/// Sequencer and system registers (RETx, LCx/LTx/LBx, CYCLES, USP, SEQSTAT, SYSCFG, EMUDAT,
/// IMASK).
pub fn is_sys_reg(r: Reg) -> bool {
    (r as u8) >= Reg::Rets as u8
}

fn is_acc(r: Reg) -> bool {
    matches!(r, Reg::A0x | Reg::A0w | Reg::A1x | Reg::A1w)
}

fn is_load(slot: &Slot) -> bool {
    matches!(
        slot.mem.map(|m| m.kind),
        Some(MemKind::Load | MemKind::LoadExcl | MemKind::ReadModifyWrite)
    )
}

fn is_store(slot: &Slot) -> bool {
    matches!(
        slot.mem.map(|m| m.kind),
        Some(MemKind::Store | MemKind::StoreExcl)
    )
}

fn indirect_target(f: Flow) -> bool {
    matches!(
        f,
        Flow::Jump(Target::Reg(_) | Target::PcPlusReg(_))
            | Flow::Call(Target::Reg(_) | Target::PcPlusReg(_))
    )
}

/// The consumer role of register `r` read by `slot`.
pub fn role(slot: &Slot, r: Reg) -> Role {
    if r == Reg::Cc && matches!(slot.flow, Flow::CondJump { .. }) {
        return Role::Branch;
    }
    if is_sys_reg(r) {
        return Role::SysReg;
    }
    // The registers a push stores are its data; only SP addresses it (timing suite pushpop7:
    // a pop of p5:3 then their push costs no load-to-pointer stall).
    if is_store(slot)
        && matches!(
            slot.timing,
            TimingClass::PushPop | TimingClass::PushPopMulti
        )
        && r != Reg::Sp
    {
        return Role::StoreData;
    }
    if is_dag_reg(r) {
        if slot.mem.is_some()
            || slot.timing == TimingClass::Dag
            || indirect_target(slot.flow)
            || matches!(slot.flow, Flow::LoopSetup { .. })
        {
            return Role::Dag;
        }
        return Role::Compute;
    }
    if is_store(slot) && !is_acc(r) && !r.is_astat_bit() {
        return Role::StoreData;
    }
    if matches!(
        slot.timing,
        TimingClass::Mac16 | TimingClass::Mac32 | TimingClass::MacCmplx
    ) && !is_acc(r)
    {
        return Role::Mac;
    }
    Role::Compute
}

/// The producer kind of register `r` written by `slot`.
pub fn producer(slot: &Slot, r: Reg) -> Producer {
    if is_load(slot) {
        if is_dag_reg(r) && slot.reads.contains(r) && slot.operands[0] != Some(Operand::Reg(r)) {
            // the pointer of a post-modify (`r0 = [p0++]`), not the loaded value; a load into
            // its own pointer (`p0 = [p0]`) produces the loaded value
            return Producer::Dag;
        }
        return Producer::Load;
    }
    if is_store(slot) {
        // push, LINK and post-modified stores write only their pointer
        return if is_dag_reg(r) {
            Producer::Dag
        } else {
            Producer::Compute
        };
    }
    if is_sys_reg(r) {
        return Producer::SysReg;
    }
    match slot.timing {
        TimingClass::Dag => Producer::Dag,
        TimingClass::Mac16 | TimingClass::Mac32 | TimingClass::MacCmplx => {
            if is_acc(r) {
                Producer::Acc
            } else {
                Producer::Mac
            }
        }
        _ if is_acc(r) => Producer::Acc,
        _ => Producer::Compute,
    }
}

/// The hazard rule for a producer/consumer pair.
pub fn hazard_rule(p: Producer, c: Role) -> RuleId {
    match (p, c) {
        (_, Role::Branch) => RuleId::CcBranch,
        (_, Role::SysReg) | (Producer::SysReg, _) => RuleId::SysRegRaw,
        (Producer::Load, Role::Dag) => RuleId::LoadDag,
        (Producer::Load, _) => RuleId::LoadUse,
        (Producer::Dag, Role::Dag) => RuleId::DagDag,
        (Producer::Dag, _) => RuleId::DagData,
        (_, Role::Dag) => RuleId::DagRaw,
        (Producer::Mac | Producer::Compute, Role::Mac) => RuleId::ToMac,
        (Producer::Mac, _) => RuleId::MacResult,
        (Producer::Acc, _) => RuleId::AccResult,
        (Producer::Compute, _) => RuleId::ComputeRaw,
    }
}

/// The register-specific form of a hazard rule: H-DAG-RAW for an I, B or L register is
/// H-DAG-RAW-I, for an M register H-DAG-RAW-M (measured apart; P registers keep H-DAG-RAW).
pub fn hazard_rule_for(p: Producer, c: Role, r: Reg) -> RuleId {
    let rule = hazard_rule(p, c);
    if rule != RuleId::DagRaw {
        return rule;
    }
    let n = r as u8;
    if (Reg::M0 as u8..=Reg::M3 as u8).contains(&n) {
        RuleId::DagRawM
    } else if (Reg::I0 as u8..=Reg::L3 as u8).contains(&n) {
        RuleId::DagRawI
    } else {
        RuleId::DagRaw
    }
}

/// Every rule [`hazard_rule_for`] can return.
pub const HAZARD_RULES: [RuleId; 13] = [
    RuleId::LoadUse,
    RuleId::LoadDag,
    RuleId::DagRaw,
    RuleId::DagRawI,
    RuleId::DagRawM,
    RuleId::ToMac,
    RuleId::DagDag,
    RuleId::DagData,
    RuleId::ComputeRaw,
    RuleId::MacResult,
    RuleId::AccResult,
    RuleId::CcBranch,
    RuleId::SysRegRaw,
];

/// Registers moved by a push or pop multiple (`r7:n`, `p5:n`).
pub fn multi_count(slot: &Slot) -> u32 {
    slot.operands()
        .map(|o| match *o {
            Operand::DRange(n) => 8u32.saturating_sub(u32::from(n)),
            Operand::PRange(n) => 6u32.saturating_sub(u32::from(n)),
            _ => 0,
        })
        .sum::<u32>()
        .max(1)
}

/// Whether a loop setup's loop top is not the next sequential instruction (LOOP-FIRST-SOFF):
/// p. 4-28 charges the first loop-back of an LSETUP "with a non-zero start offset", and the
/// LSETUP page (p. 8-131, NOTE) makes the condition precise: "When the Begin_Loop address is the
/// next sequential address after the LSETUP instruction, the loop has zero overhead". The decoder
/// gives the top as a byte offset from the LSETUP, with 0 for the next instruction (p. 8-132);
/// the assembler encodes the next instruction as offset 4, and the immediate-count form always
/// starts at the next instruction.
pub fn loop_setup_soff(slot: &Slot) -> bool {
    match slot.flow {
        Flow::LoopSetup { top, .. } => top != 0 && top != i64::from(slot.len),
        _ => false,
    }
}

/// The sync kind of an `Op::Sync` slot, from its syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncKind {
    Csync,
    Ssync,
    Other,
}

pub fn sync_kind(slot: &Slot) -> SyncKind {
    if slot.op != Op::Sync {
        return SyncKind::Other;
    }
    match slot.syntax {
        crate::decode::Syntax::Template(t) if t.starts_with("csync") => SyncKind::Csync,
        crate::decode::Syntax::Template(t) if t.starts_with("ssync") => SyncKind::Ssync,
        _ => SyncKind::Other,
    }
}

/// The registers of a set, by bit scan (cheaper than `ResSet::iter` on the per-instruction
/// path).
pub(crate) fn regs_of(set: crate::decode::ResSet) -> impl Iterator<Item = Reg> {
    let mut bits = set.0;
    std::iter::from_fn(move || {
        if bits == 0 {
            return None;
        }
        let i = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        Some(Reg::from_index(i))
    })
}

/// When a register was last written, and by what.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Ready {
    /// The cycle the producer issued (its last decode cycle); `None` before any write.
    pub at: Option<u64>,
    pub kind: u8,
}

/// A data cache line fill in flight (MEM-DDR-FILL, MEM-BURST-BEAT).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fill {
    /// The 32-byte line (address >> 5).
    pub line: u32,
    /// The cycle the critical word arrives.
    pub data: u64,
    /// The cycles between beats.
    pub beat: u64,
    /// The critical word's 64-bit beat in the line (address bits 4:3): the burst wraps from it.
    pub crit: u8,
}

impl Fill {
    /// The cycle the beat holding `addr` arrives.
    pub fn arrival(&self, addr: u32) -> u64 {
        let k = ((addr >> 3) as u8).wrapping_sub(self.crit) & 3;
        self.data + u64::from(k) * self.beat
    }

    /// The cycle the last beat arrives.
    pub fn end(&self) -> u64 {
        self.data + 3 * self.beat
    }
}

/// A Read/Write buffer entry holding stores to system memory (D-WRITE-BUFFER).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteEntry {
    /// The 8-byte aligned block (address >> 3).
    pub block: u32,
    /// The last cycle a store to another word of the block gathers into it
    /// (D-WRITE-WINDOW-DDR, -L2).
    pub open: u64,
    /// The block's 32-bit words it holds (bit 0 the lower): a store to one of them merges into
    /// the entry until it starts to drain.
    pub words: u8,
    /// The cycle it starts to drain.
    pub start: u64,
    /// The cycle it has drained.
    pub end: u64,
}

/// The per-core pipeline state (part of the core's snapshot).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipeState {
    /// The cycle at which the next instruction may enter the decoder.
    pub now: u64,
    pub ready: [Ready; NREG],
    /// LOOP-FIRST-SOFF armed for loop unit 0 / 1.
    pub first_loop: [bool; 2],
    /// Issue cycle of the last MMR write (H-MMR-CORE-ORDER).
    pub mmr_write: Option<u64>,
    /// Last issue cycle of the last store (H-SYNC-STORE).
    pub last_store: Option<u64>,
    /// One cycle before the end of the last system MMR write's charge (H-SSYNC-MMR).
    pub last_mmr_write: Option<u64>,
    /// Loop unit 0 / 1 has not looped back since its LSETUP (LOOP-EXIT-FIRST).
    pub first_pass: [bool; 2],
    /// The data cache line fills in flight, oldest first (D-FILL-BUFFERS).
    pub fills: Vec<Fill>,
    /// The cycle the L2 and the DDR interface take the next line fill (MEM-L2-LINE,
    /// MEM-DDR-LINE).
    pub bus_free: [u64; 2],
    /// The 2 KB DDR row of the last line fill from DDR (MEM-DDR-PAGE).
    pub ddr_row: Option<u32>,
    /// The Read/Write buffer's entries of stores to system memory, oldest first
    /// (D-WRITE-BUFFER).
    pub wbuf: Vec<WriteEntry>,
    /// The cycle the last block-mode leader ended at: stalls from producers before it are the
    /// ones block mode forgets (`Stats::cross_block`).
    pub leader_at: u64,
}

impl Default for PipeState {
    fn default() -> Self {
        PipeState {
            now: 0,
            ready: [Ready::default(); NREG],
            first_loop: [false; 2],
            mmr_write: None,
            last_store: None,
            last_mmr_write: None,
            first_pass: [false; 2],
            fills: Vec::new(),
            bus_free: [0; 2],
            ddr_row: None,
            wbuf: Vec::new(),
            leader_at: 0,
        }
    }
}

/// The result of issuing one instruction: when it entered the decoder, the stall before it and
/// the rule responsible, and its base cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Issue {
    /// What block mode would charge as the stall (producers before the last leader ignored).
    pub block_stall: u64,
    pub at: u64,
    pub stall: u64,
    pub stall_rule: Option<RuleId>,
    pub base: u64,
    /// Which rule supplied the base beyond one cycle, if any.
    pub base_rule: Option<RuleId>,
}

impl PipeState {
    /// The stall `insn` incurs at `self.now` from its operands, sync semantics included, with
    /// `latency` giving each hazard rule's value.
    ///
    /// `exposed` is told every hazard rule whose producer is the previous issue cycle's
    /// instruction (a back-to-back pair), whatever the rule charges: with unknown latencies at
    /// 0 that count is what shows where a number would matter.
    pub fn operand_stall(
        &self,
        insn: &Insn,
        latency: &dyn Fn(RuleId) -> u64,
        exposed: &mut dyn FnMut(RuleId),
    ) -> (u64, Option<RuleId>, u64) {
        let mut best: (u64, Option<RuleId>) = (0, None);
        // The stall block mode would give the same instruction: producers before the last
        // leader do not count.
        let mut block = 0u64;
        // A read can stall only if its producer is within the largest hazard latency in force;
        // older producers (and, with every latency 0, all but back-to-back pairs) are skipped.
        let reach = HAZARD_RULES.iter().map(|&r| latency(r)).max().unwrap_or(0);
        for slot in insn.slots() {
            for r in regs_of(slot.reads) {
                let rd = self.ready[r as usize];
                let Some(at) = rd.at else { continue };
                if at + 1 + reach <= self.now && at + 1 != self.now {
                    continue;
                }
                let rule = hazard_rule_for(Producer::from_u8(rd.kind), role(slot, r), r);
                if at + 1 == self.now {
                    exposed(rule);
                }
                let need = at + 1 + latency(rule);
                if need > self.now && need - self.now > best.0 {
                    best = (need - self.now, Some(rule));
                }
                if at >= self.leader_at && need > self.now {
                    block = block.max(need - self.now);
                }
            }
            let sk = sync_kind(slot);
            if sk != SyncKind::Other {
                // CSYNC/SSYNC wait for every pending load (p. 7-29) and then cost their own
                // (unknown) fixed amount.
                let mut drain = 0u64;
                let mut drain_block = 0u64;
                for rd in &self.ready {
                    if let Some(at) = rd.at {
                        if Producer::from_u8(rd.kind) == Producer::Load {
                            // A sync right after a load costs one more (csync_after_load).
                            let need = at + 2 + latency(RuleId::LoadUse);
                            drain = drain.max(need.saturating_sub(self.now));
                            if at >= self.leader_at {
                                drain_block = drain_block.max(need.saturating_sub(self.now));
                            }
                        }
                    }
                }
                let rule = if sk == SyncKind::Csync {
                    RuleId::Csync
                } else {
                    RuleId::Ssync
                };
                // A store still draining (H-SYNC-STORE), and for SSYNC a posted system MMR
                // write still unacknowledged (H-SSYNC-MMR): measured back to back only.
                if let Some(at) = self.last_store {
                    let need = at + 1 + latency(RuleId::SyncStore);
                    drain = drain.max(need.saturating_sub(self.now));
                    if at >= self.leader_at {
                        drain_block = drain_block.max(need.saturating_sub(self.now));
                    }
                }
                if sk == SyncKind::Ssync {
                    if let Some(at) = self.last_mmr_write {
                        let need = at + 1 + latency(RuleId::SsyncMmr);
                        drain = drain.max(need.saturating_sub(self.now));
                        if at >= self.leader_at {
                            drain_block = drain_block.max(need.saturating_sub(self.now));
                        }
                    }
                }
                let mut fixed = latency(RuleId::Csync);
                if sk == SyncKind::Ssync {
                    fixed += latency(RuleId::Ssync);
                }
                let s = drain + fixed;
                if s > best.0 {
                    best = (s, Some(rule));
                }
                block = block.max(drain_block + fixed);
            }
        }
        (best.0, best.1, block.min(best.0))
    }

    /// The base cost of `insn` (B-* rules; a bundle costs its slowest slot).
    pub fn base_cost(insn: &Insn, value: &dyn Fn(RuleId) -> u64) -> (u64, Option<RuleId>) {
        let mut best: (u64, Option<RuleId>) = (1, None);
        for slot in insn.slots() {
            let one = value(RuleId::BaseOne).max(1);
            let c = match slot.timing {
                TimingClass::PushPopMulti => (
                    value(RuleId::BasePushPopMulti).max(1) * u64::from(multi_count(slot))
                        + value(RuleId::BasePushPop),
                    Some(RuleId::BasePushPopMulti),
                ),
                // A push or pop of one register: any load or store that moves SP (`[--SP] = R0`,
                // `R0 = [SP++]`), whatever class the decoder gives it.
                TimingClass::PushPop | TimingClass::Load | TimingClass::Store
                    if slot.mem.is_some() && slot.writes.contains(Reg::Sp) =>
                {
                    (one + value(RuleId::BasePushPop), Some(RuleId::BasePushPop))
                }
                TimingClass::Linkage => {
                    (one + value(RuleId::BaseLinkage), Some(RuleId::BaseLinkage))
                }
                TimingClass::Mac32 | TimingClass::MacCmplx => {
                    (one + value(RuleId::BaseMac32), Some(RuleId::BaseMac32))
                }
                TimingClass::TestSet => {
                    (one + value(RuleId::BaseTestSet), Some(RuleId::BaseTestSet))
                }
                TimingClass::Exclusive => (
                    one + value(RuleId::BaseExclusive),
                    Some(RuleId::BaseExclusive),
                ),
                _ => (one, None),
            };
            if c.0 > best.0 || (best.1.is_none() && c.0 == best.0 && c.1.is_some() && c.0 > one) {
                best = c;
            }
        }
        if best.0 <= value(RuleId::BaseOne).max(1) {
            best.1 = None;
        }
        best
    }

    /// Issue `insn` now: compute the stall and base, record its results in the scoreboard,
    /// advance `now` past its issue cycles. Returns what happened.
    pub fn issue(
        &mut self,
        insn: &Insn,
        value: &dyn Fn(RuleId) -> u64,
        exposed: &mut dyn FnMut(RuleId),
    ) -> Issue {
        let (stall, stall_rule, block_stall) = self.operand_stall(insn, value, exposed);
        let (base, base_rule) = Self::base_cost(insn, value);
        let at = self.now + stall;
        let last = at + base - 1;
        for slot in insn.slots() {
            for r in regs_of(slot.writes) {
                self.ready[r as usize] = Ready {
                    at: Some(last),
                    kind: producer(slot, r) as u8,
                };
            }
            if is_store(slot) {
                self.last_store = Some(last);
            }
        }
        self.now = at + base;
        Issue {
            at,
            stall,
            stall_rule,
            base,
            base_rule,
            block_stall,
        }
    }

    /// The data of `insn`'s loads arrives at cycle `data` (a line fill's critical word,
    /// MEM-DDR-FILL): their registers are ready then, as if loaded from L1 by an instruction
    /// whose last issue cycle is `data - 1`.
    pub fn load_arrives(&mut self, insn: &Insn, data: u64) {
        for slot in insn.slots() {
            for r in regs_of(slot.writes) {
                if producer(slot, r) == Producer::Load {
                    let rd = &mut self.ready[r as usize];
                    rd.at = Some(rd.at.unwrap_or(0).max(data.saturating_sub(1)));
                    rd.kind = Producer::Load as u8;
                }
            }
        }
    }

    /// Block mode: forget what hazards are pending (the scoreboard, the store and MMR writes in
    /// flight). The memory state (fills, the DDR row, the last store's address) and the loop
    /// state stay: a translator holds those at run time too.
    pub fn forget_hazards(&mut self) {
        self.ready = [Ready::default(); NREG];
        self.last_store = None;
        self.last_mmr_write = None;
        self.mmr_write = None;
    }

    /// Add `cycles` after the current instruction (a change of flow or memory penalty).
    pub fn delay(&mut self, cycles: u64) {
        self.now += cycles;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode;

    fn insn(bytes: &[u8]) -> Insn {
        decode(bytes).unwrap()
    }

    // Encodings below were produced by bfin-elf-as from the source in each comment.

    #[test]
    fn classification_of_a_load_with_post_modify() {
        // r0 = [p0++];
        let i = insn(&[0x00, 0x90]);
        let s = &i.slots()[0];
        assert_eq!(producer(s, Reg::R0), Producer::Load);
        assert_eq!(producer(s, Reg::P0), Producer::Dag);
        assert_eq!(role(s, Reg::P0), Role::Dag);
    }

    #[test]
    fn classification_of_a_store_and_an_alu_op() {
        // [p0] = r1;
        let st = insn(&[0x01, 0x93]);
        assert_eq!(role(&st.slots()[0], Reg::R1), Role::StoreData);
        assert_eq!(role(&st.slots()[0], Reg::P0), Role::Dag);
        // r0 = r1 + r2;
        let add = insn(&[0x11, 0x50]);
        assert_eq!(producer(&add.slots()[0], Reg::R0), Producer::Compute);
        assert_eq!(role(&add.slots()[0], Reg::R1), Role::Compute);
    }

    #[test]
    fn hazard_pairs_map_to_their_rules() {
        assert_eq!(hazard_rule(Producer::Load, Role::Compute), RuleId::LoadUse);
        assert_eq!(hazard_rule(Producer::Load, Role::Dag), RuleId::LoadDag);
        assert_eq!(hazard_rule(Producer::Compute, Role::Dag), RuleId::DagRaw);
        assert_eq!(hazard_rule(Producer::Mac, Role::Compute), RuleId::MacResult);
        assert_eq!(hazard_rule(Producer::Acc, Role::Compute), RuleId::AccResult);
        assert_eq!(
            hazard_rule(Producer::Compute, Role::Branch),
            RuleId::CcBranch
        );
        assert_eq!(hazard_rule(Producer::Load, Role::SysReg), RuleId::SysRegRaw);
        assert_eq!(hazard_rule(Producer::Dag, Role::Dag), RuleId::DagDag);
        let kinds = [
            Producer::Load,
            Producer::Dag,
            Producer::Compute,
            Producer::Mac,
            Producer::Acc,
            Producer::SysReg,
        ];
        let roles = [
            Role::Compute,
            Role::Dag,
            Role::StoreData,
            Role::Branch,
            Role::SysReg,
        ];
        for p in kinds {
            for c in roles {
                assert!(HAZARD_RULES.contains(&hazard_rule(p, c)), "{p:?} {c:?}");
            }
        }
    }
}
