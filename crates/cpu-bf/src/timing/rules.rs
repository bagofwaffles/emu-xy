//! The rule table: every timing rule the model applies, with its PRM reference, its number (or
//! none) and its calibration status. `docs/timing_model.md` is the prose version of this table
//! and a test keeps the two in step (every key below appears there).
//!
//! Policy (see `docs/timing_model.md`, "Numbers"):
//! - `value: Some(n)` where the PRM states the number (`Documented`) or a unit measured it.
//! - A rule the PRM describes without a number has `value: None` and status `Unknown`; the
//!   model charges **0 extra cycles** for it unless an override supplies a value
//!   ([`super::TimingConfig::set_override`]). Numbers one could derive from the pipeline stage
//!   table (Table 4-2) are hypotheses to measure and appear only in the documentation, never as
//!   defaults here.
//! - Structural rules (how costs combine, which unit stalls) have `value: None` and status
//!   `Documented` when the PRM states the structure.
//! - A rule measured on a unit (the timing suite, `tools/timing-suite/`) carries the measured
//!   number as its value, status `MeasuredMatches` (the PRM's number held) or
//!   `MeasuredCorrected` (it did not, or the PRM had none), and its note names the benchmark
//!   and the figure. Overrides still replace any value.

/// How far a rule is calibrated against hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CalibrationStatus {
    /// The PRM states the rule (and its number, where it has one); not yet measured.
    Documented,
    /// Measured on hardware and the documented value matched.
    MeasuredMatches,
    /// Measured on hardware and the value was corrected to the measurement.
    MeasuredCorrected,
    /// The PRM gives no number (or no rule); charged 0 unless overridden.
    Unknown,
    /// An average for the timed translator's cheap path, calibrated against the full model on
    /// the stress scenarios (item 7), not measured on a unit.
    Estimated,
}

impl CalibrationStatus {
    pub fn name(self) -> &'static str {
        match self {
            CalibrationStatus::Documented => "documented",
            CalibrationStatus::MeasuredMatches => "measured-matches",
            CalibrationStatus::MeasuredCorrected => "measured-corrected",
            CalibrationStatus::Unknown => "unknown",
            CalibrationStatus::Estimated => "estimated",
        }
    }
}

/// The item of the model a rule belongs to (1: classes and base costs, 2: hazards, 3: branches and
/// loops, 4: fetch, 5: data memory, 6: DMA, 7: the timed translator's estimates).
pub type RuleItem = u8;

/// One rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    pub id: RuleId,
    /// Stable key, used in the documentation, the cost report and override files.
    pub key: &'static str,
    pub item: RuleItem,
    pub title: &'static str,
    /// PRM page references (the PRM's own numbering, `4-14`; PDF page = chapter page + offset,
    /// see `docs/decoder.md`). "HRM" marks a dependency on the unavailable Hardware Reference.
    pub prm: &'static str,
    /// The documented number, if the PRM states one.
    pub value: Option<u32>,
    /// What the number counts.
    pub unit: &'static str,
    pub status: CalibrationStatus,
    /// The Cargo feature that switches the mechanism on, for items 4 to 6.
    pub feature: Option<&'static str>,
    pub note: &'static str,
}

macro_rules! rules {
    ($( $id:ident = $key:literal, $item:literal, $title:literal, $prm:literal, $value:expr,
        $unit:literal, $status:ident, $feature:expr, $note:literal; )*) => {
        /// Rule identifiers, one per row of [`RULES`].
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(u8)]
        pub enum RuleId { $( $id, )* }

        /// The rule table, in [`RuleId`] order.
        pub const RULES: &[Rule] = &[ $( Rule {
            id: RuleId::$id,
            key: $key,
            item: $item,
            title: $title,
            prm: $prm,
            value: $value,
            unit: $unit,
            status: CalibrationStatus::$status,
            feature: $feature,
            note: $note,
        }, )* ];
    };
}

const FETCH: Option<&str> = Some("timing-fetch");
const DATA: Option<&str> = Some("timing-data");
const DMA: Option<&str> = Some("timing-dma");

rules! {
    // ---- 1. Instruction classes and base costs ----
    BaseOne = "B-ONE", 1, "One instruction per cycle", "4-5, 7-25", Some(1), "cycles",
        Documented, None,
        "Every class without its own rule issues in one cycle: the pipeline accepts one instruction per cycle (p. 4-5 'provide an instruction every cycle'; p. 7-25 'execute one instruction per clock cycle'). The PRM has no per-instruction cycle table (chapter 8 has none).";
    BasePushPopMulti = "B-PUSHPOP-MULTI", 1, "Push/pop multiple: one decode cycle per register", "4-6", Some(1), "cycles per register",
        MeasuredMatches, None,
        "'the instruction remains in the decode stage for a number of clock cycles equal to the number of registers being accessed'. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): one cycle per register (pushpop4 10, pushpop7 16 a pair), plus B-PUSHPOP.";
    BasePushPop = "B-PUSHPOP", 1, "Push or pop, single or multiple: one cycle more", "4-6", Some(1), "cycles beyond the registers",
        MeasuredCorrected, None,
        "Not in the PRM. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): a single push or pop costs 2 (pushpop1: a pair 4), a multiple one its registers plus 1 (pushpop4, pushpop7).";
    BaseLinkage = "B-LINKAGE", 1, "LINK/UNLINK extra cycles", "4-10, 8-146", Some(3), "cycles beyond one",
        MeasuredCorrected, None,
        "'multi-cycle instructions' equivalent to four operations (Table 4-3); the count is not given. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): LINK and UNLINK together cost 8 (link, link16); split evenly, 4 each (assumed: the pair is all that was measured).";
    BaseMac32 = "B-MAC32", 1, "32 x 32 and complex MAC extra cycles", "1-1, 2-24, 4-5", Some(0), "cycles beyond one",
        MeasuredCorrected, None,
        "The Blackfin+ 32-bit MAC; the PRM does not say whether it issues in one cycle. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): R0 = R1 * R2 issues in one cycle (mult32); the accumulator forms are not measured.";
    BaseTestSet = "B-TESTSET", 1, "TESTSET bus-locked transaction", "7-37, 8-162", Some(7), "cycles beyond one",
        MeasuredCorrected, None,
        "'all pending memory transactions are completed before the read portion of the TESTSET is initiated'; no number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 8 cycles to L1, L2 and DDR alike (testset_l1, _l2, _ddr).";
    BaseExclusive = "B-EXCL", 1, "Exclusive load/store transaction", "7-31, 7-37", None, "cycles beyond one",
        Unknown, None,
        "Exclusive bus transactions; no number.";
    BaseBundle = "B-BUNDLE", 1, "Multi-issue: the slowest slot sets the cost", "4-6", None, "-",
        Documented, None,
        "'All three instructions execute in the same number of cycles as the slowest of the three.' The bundle's base is the maximum of its slots' bases; its stall is the maximum over all slots' operands.";

    BaseRomDiv = "B-ROM-DIV", 1, "Boot ROM integer division routine served by the ROM model", "-", Some(42), "cycles",
        MeasuredCorrected, None,
        "The ROM model serves the boot ROM's routines without running them (docs/rom.md): this is what one call of the 32-bit division and remainder routines (0x0402058c, 0x04020610, 0x0402279c, 0x0402287c, 0x04020a70, 0x04020b84) takes besides its CALL, its RTS included. Measured on a unit (OP-XY master and slave, the unit bench's calibration round): a C loop of unsigned divisions costs 65.3 a division against 17.3 with the routine at no cost (udiv_c); the second round's calls from volatile operands, less an integer add's loop, 44.3 (rom_i32_div), 50.3 (rom_u32_div) and 46.3 (rom_i32_mod) against 3 to 10 for the call alone. memcpy, memmove and memset are B-ROM-MEM-*.";
    BaseRomF32Mul = "B-ROM-F32-MUL", 1, "Boot ROM single-precision multiply served by the ROM model", "-", Some(39), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-DIV, for 0x04021ac0. Measured on a unit (OP-XY master and slave, the unit bench's calibration round, second part): a call from volatile operands, less an integer add's loop, 48.6 (rom_f32_mul) against 10 for the call and its operands alone.";
    BaseRomF32Add = "B-ROM-F32-ADD", 1, "Boot ROM single-precision add or subtract served by the ROM model", "-", Some(51), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-F32-MUL, for 0x040218e2 and 0x040218e0 (subtract, assumed the same). Measured on the same rows: 60.6 (rom_f32_add) against 10.";
    BaseRomF32Div = "B-ROM-F32-DIV", 1, "Boot ROM single-precision divide served by the ROM model", "-", Some(223), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-F32-MUL, for 0x040219e4. Measured on the same rows: 233.3 (rom_f32_div) against 10.";
    BaseRomF32Cmp = "B-ROM-F32-CMP", 1, "Boot ROM single-precision compare served by the ROM model", "-", Some(8), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-F32-MUL, for 0x040217fc and 0x040217d0 (assumed the same). Measured on the same rows: 22.5 (rom_f32_lt) against 15.";
    BaseRomToF32 = "B-ROM-TO-F32", 1, "Boot ROM conversion of an integer to single precision served by the ROM model", "-", Some(19), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-F32-MUL, for 0x04021854 (from a signed word) and 0x040218a0, 0x0402173c, 0x040216d8 (unsigned and 64-bit, assumed the same). Measured on the same rows: 22.4 (rom_i32_to_f32) against 3.";
    BaseRomFromF32 = "B-ROM-FROM-F32", 1, "Boot ROM conversion of single precision to an integer or fraction served by the ROM model", "-", Some(17), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-F32-MUL, for 0x04020fd8 (to a signed word) and 0x0402101c, 0x040212cc, 0x04021310, 0x04020f84 (unsigned, fractions and widening, assumed the same). Measured on the same rows: 14.4 (rom_f32_to_i32) against 0; the emulator's row reads this less 3 (the conversion's result needs no add the base loop's does), so 17.";
    BaseRomDiv64 = "B-ROM-DIV64", 1, "Boot ROM 64-bit division routine served by the ROM model", "-", Some(219), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-F32-MUL, for 0x04020c02 and 0x04020b22 (signed, assumed the same). Measured on the same rows: 232.3 (rom_u64_div) against 13.";
    BaseRomMemCall = "B-ROM-MEM-CALL", 1, "Boot ROM memcpy, memmove or memset: a call's own cycles", "-", Some(16), "cycles",
        MeasuredCorrected, None,
        "The ROM model serves memcpy (0x040201c4, 0x040230c4), memmove (0x04020218) and memset (0x04022ea8) without running them; the model prices each call as this, then its loop (B-ROM-MEM-WORD, B-ROM-MEM-BYTE) with every load and store through the data side (the cache's tags, line fills, the Read/Write buffer), a load's data needed by its store at once. Measured on a unit (OP-XY master and slave, the unit bench's calibration round, second part): memset of 64, 256 and 1024 bytes in L1 costs 44, 92 and 284 a call (memset_l1_*), the copy from cached DDR into L1 47, 95 and 287 (memcpy_l1_ddr_*), less the 10 to 13 cycles the caller's own instructions take.";
    BaseRomMemWord = "B-ROM-MEM-WORD", 1, "Boot ROM memcpy, memmove or memset: issue cycles a word", "-", Some(1), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-MEM-CALL. Measured on the same rows: one cycle a word in L1 (memset_l1_*, memcpy_l1_ddr_*); a copy within one L1 block also pays D-SUBBANK when a word's load selects the sub-bank of the previous word's store (memcpy_l1_* 1.5 a word on the unit; the model's 1.0 there, the collision being finer than it prices, is left). To DDR the stores set the rate: about 4 cycles a word (memset_ddr_*, memcpy_ddr_*), 3.2 a byte with the source missing (memcpy_ddr_cold_*).";
    BaseRomMemByte = "B-ROM-MEM-BYTE", 1, "Boot ROM memcpy or memmove: issue cycles a byte when source and destination are not word aligned alike", "-", Some(3), "cycles",
        MeasuredCorrected, None,
        "As B-ROM-MEM-CALL, for a copy whose source and destination differ in their offsets within a word, and for the bytes before and after the words of an aligned one. Measured on the same rows: 3.0 a byte (memcpy_ddr_mis_1024 to _4096).";

    // ---- 2. Pipeline hazards ----
    LoadUse = "H-LOAD-USE", 2, "Load result used by a compute or store-data operand", "4-5, 4-6, 7-26, 7-34", Some(0), "stall cycles, back to back",
        MeasuredCorrected, None,
        "Interlocked: 'the target register ... is marked as busy until the value is returned' (p. 7-26); load data returns in EX1 (p. 7-34). No number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): no stall to an ALU, multiplier or store-data operand, back to back or later (load_use_*).";
    LoadDag = "H-LOAD-DAG", 2, "Load result used as an address (DAG) operand", "4-6, 7-26, 7-34", Some(3), "stall cycles, back to back",
        MeasuredCorrected, None,
        "DAG stalls occur between DEC and AC (p. 4-6); the loaded value returns in EX1. No number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 3 back to back, 2, 1, 0 at distances 1-3 (load_dag_d0-d4): the stage-table hypothesis.";
    DagRaw = "H-DAG-RAW", 2, "Data-side write of a DAG register, then DAG use", "4-6, 9-30", Some(4), "stall cycles, back to back",
        MeasuredCorrected, None,
        "PMU event 16 'DAG register read-after-write stall' confirms the hazard exists. No number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): a P register: 4 back to back, falling by one per instruction between (dag_raw_p_d0-d4). I and M registers have their own rules.";
    DagRawI = "H-DAG-RAW-I", 2, "Data-side write of an I, B or L register, then DAG use", "4-6, 9-30", Some(5), "stall cycles, back to back",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 5 for an I register (dag_raw_i). B and L assumed the same.";
    DagRawM = "H-DAG-RAW-M", 2, "Data-side write of an M register, then DAG use", "4-6, 9-30", Some(1), "stall cycles, back to back",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 1 (dag_raw_m, 1.14).";
    DagDag = "H-DAG-DAG", 2, "DAG arithmetic result, then DAG use", "4-4, 4-6", Some(0), "stall cycles, back to back",
        MeasuredCorrected, None,
        "Address calculation in AC (Table 4-2). No number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 (dag_dag, dag_dag_i).";
    DagData = "H-DAG-DATA", 2, "DAG register written, then read by a data-side operand", "4-6", Some(0), "stall cycles, back to back",
        MeasuredCorrected, None,
        "No statement in the PRM. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 (dag_data).";
    ComputeRaw = "H-COMPUTE-RAW", 2, "ALU, shifter or move result used by a compute operand", "4-5, 4-6, 9-30", Some(0), "stall cycles, back to back",
        MeasuredCorrected, None,
        "PMU event 19 'stall cycles due to compute register read-after-write hazards' confirms the hazard exists. ALUs and shifter in EX2, MACs in EX1 (p. 4-5). No number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 to an ALU or shifter operand (compute_raw_alu, _shift); to a multiplier operand see H-TO-MAC.";
    MacResult = "H-MAC-RESULT", 2, "Multiplier result used by a later operand", "4-5", Some(0), "stall cycles, back to back",
        MeasuredCorrected, None,
        "MACs and video units active in EX1 (p. 4-5). No number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 to an ALU operand (mac_result_alu, mult32_result); to a multiplier operand see H-TO-MAC.";
    ToMac = "H-TO-MAC", 2, "ALU, shifter or multiplier result used by a multiplier operand", "4-5", Some(1), "stall cycles, back to back",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 1 from an ALU result and from a multiplier result (compute_raw_mac, mac_result_mac, mult32_chain); a load result: H-LOAD-USE (0). Multipliers read in EX1, ALU results come in EX2 (p. 4-5).";
    AccResult = "H-ACC-RESULT", 2, "Accumulator written, then read", "4-5", Some(0), "stall cycles, back to back",
        MeasuredCorrected, None,
        "'The accumulators are written at the end of the EX2 stage' (p. 4-5). No number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 (acc_read, acc_chain).";
    CcBranch = "H-CC-BRANCH", 2, "CC written, then a conditional branch", "4-14", Some(0), "stall cycles, back to back",
        MeasuredCorrected, None,
        "The sequencer compares CC with the prediction in EX2 (p. 4-14); the misprediction cost is BR-COND-*-MISS. No separate number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 (cc_branch, cc_branch_t).";
    SysRegRaw = "H-SYSREG", 2, "Sequencer or system register written, then read", "4-3", Some(0), "stall cycles, back to back",
        MeasuredCorrected, None,
        "RETS before RTS, ASTAT, SYSCFG, SEQSTAT and the like. No number. Loop registers have their own rules (LOOP-REG-*). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 for ASTAT and RETS (sysreg_astat, sysreg_rets).";
    Csync = "H-CSYNC", 2, "CSYNC: drain pending core operations", "7-29, 8-158, 9-30", Some(14), "cycles",
        MeasuredCorrected, None,
        "Waits for pending loads (the ready times the model holds), speculative state and the core store buffer. The waiting on modelled loads is applied; the fixed cost is unknown. PMU event 10 counts these stalls. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): CSYNC costs 15 cycles, 14 beyond its issue (csync); right after a load one more (csync_after_load); after a store see H-SYNC-STORE.";
    Ssync = "H-SSYNC", 2, "SSYNC: CSYNC plus system write-buffer flush and acknowledgement", "7-29, 8-158", Some(11), "cycles",
        MeasuredCorrected, None,
        "'requires an acknowledgement by the system before completing'; depends on the system fabric (HRM unverified). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): SSYNC costs 26, CSYNC's 15 plus 11 (ssync); after a system MMR write see H-SSYNC-MMR.";
    SyncStore = "H-SYNC-STORE", 2, "CSYNC or SSYNC right after a store", "7-29", Some(7), "stall cycles, back to back",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): CSYNC costs 22 right after an L1 store against 15 alone, SSYNC 33 against 26 (csync_after_store, ssync_after_store, each against a NOP): 7 more. Only back to back measured; the model waits until the store's issue + 1 + 7.";
    SsyncMmr = "H-SSYNC-MMR", 2, "SSYNC right after a system MMR write", "7-29, 7-37", Some(12), "stall cycles, back to back",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): SSYNC right after PORTA_DATA_SET costs 38 against 26 alone (ssync_after_mmr_write, against a NOP: 37.4), MPWEN set: the posted write's acknowledgement.";
    MmrCoreRead = "H-MMR-CORE", 2, "Core MMR read", "7-36", Some(0), "extra cycles",
        MeasuredMatches, None,
        "'Reads of core MMR registers ... use the same timing as L1 memory reads.' Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 (mmr_core_read).";
    MmrCoreOrder = "H-MMR-CORE-ORDER", 2, "Core MMR read waits for prior MMR writes to commit", "7-36", Some(3), "stall cycles, back to back",
        MeasuredCorrected, None,
        "'Core MMR reads are stalled in pipe stage G (DF2) until all prior MMR writes have committed.' Behaviour documented, number not. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 3 back to back (mmr_core_order): the stage-table hypothesis.";
    MmrSysRead = "H-MMR-SYS-READ", 2, "System MMR read (non-speculative, SCB, clock-domain crossing)", "7-30, 7-36, 7-37, 3-10", Some(47), "cycles",
        MeasuredCorrected, None,
        "The sequencer stalls the pipeline below the read, then issues it across the clock-domain synchronisers (bypassable, SYSCFG.MMRSBYP). Latency depends on SYSCLK and the fabric: HRM unverified. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 47 beyond an L1 load, PORTA_DATA, used at once or not (mmr_sys_read_port, _use), SYSCFG.MMRSBYP clear.";
    MmrSysWrite = "H-MMR-SYS-WRITE", 2, "System MMR write", "7-37, 3-11", Some(22), "cycles",
        MeasuredCorrected, None,
        "Only one system MMR transaction at a time; with SYSCFG.MPWEN writes are posted, otherwise the core waits for each response. HRM unverified. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 22 a write with MPWEN set, the same in a burst of 32 (mmr_sys_write, _burst); MPWEN clear not measured. With MPWEN clear: H-MMR-SYS-WRITE-WAIT.";
    MmrSysWriteWait = "H-MMR-SYS-WRITE-WAIT", 2, "System MMR write with SYSCFG.MPWEN clear", "7-37, 3-11", Some(43), "cycles",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite, second session): 42.6 a write, the same in a burst (mmr_sys_write, _burst, mode mpwen-off: 'the processor waits for each response'); an SSYNC right after costs 16 (ssync_after_mmr_write), not modelled apart.";

    MmrCoreTimer = "H-MMR-CORE-TIMER", 2, "Core timer register read or write", "7-36", Some(2), "extra cycles",
        MeasuredCorrected, None,
        "The core timer's registers (TCNTL to TCOUNT, 0x1FC03000) are core MMRs but slower than the L1 memory controller's. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): eight reads of TCOUNT or eight writes of TSCALE back to back cost 3 each (mmr_core_read_timer, mmr_core_write_timer), against 1 for L1DM_DCTL (mmr_core_read).";
    MmrSecRead = "H-MMR-SEC-READ", 2, "System MMR read of the SEC", "7-36, 3-10", Some(35), "cycles",
        MeasuredCorrected, None,
        "Charged instead of H-MMR-SYS-READ for the SEC's registers (0x20004000). Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): eight reads of SEC0_GSTAT back to back cost 36 each (mmr_sys_read_sec), against 48 for a DMA channel's DMA_STAT (mmr_sys_read_dma, H-MMR-SYS-READ).";
    MmrDmaWrite = "H-MMR-DMA-WRITE", 2, "Posted system MMR write to a DMA channel's registers", "7-37, 3-11", Some(27), "cycles",
        MeasuredCorrected, None,
        "Charged instead of H-MMR-SYS-WRITE (SYSCFG.MPWEN set) for the DMA channels' registers (0x2007C000, 0x200A0000). Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): eight writes of a memory DMA's DMA_ADDRSTART back to back cost 28.2 each on the master (mmr_sys_write_dma), against 22 for PORTA_DATA_SET; with MPWEN clear (the slave) 45, H-MMR-SYS-WRITE-WAIT.";

    // ---- 3. Branches and hardware loops ----
    CondNtOk = "BR-COND-NT-OK", 3, "Conditional branch predicted not taken, not taken", "4-14", Some(0), "cycles beyond one",
        MeasuredMatches, None,
        "Static prediction (bp bit clear). Branch latencies are read as cycles added to the branch's own issue cycle: 'correctly predicts a non-taken branch: 0 CCLK cycles' only makes sense that way. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), SYSCFG.BPEN clear: 0 (br_nt_ok).";
    CondNtMiss = "BR-COND-NT-MISS", 3, "Conditional branch predicted taken (bp), not taken", "4-14", Some(8), "cycles beyond one",
        MeasuredMatches, None,
        "'Mispredicts a non-taken branch: 8 CCLK cycles.' Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), BPEN clear: 8 (br_nt_miss).";
    CondTOk = "BR-COND-T-OK", 3, "Conditional branch predicted taken (bp), taken", "4-14", Some(4), "cycles beyond one",
        MeasuredMatches, None,
        "'Correctly predicts a taken branch: 4 CCLK cycles.' Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), BPEN clear: 4 (br_t_ok).";
    CondTMiss = "BR-COND-T-MISS", 3, "Conditional branch predicted not taken, taken", "4-14", Some(8), "cycles beyond one",
        MeasuredMatches, None,
        "'Mispredicts a taken branch: 8 CCLK cycles.' Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), BPEN clear: 8 (br_t_miss).";
    Uncond = "BR-UNCOND", 3, "Unconditional direct JUMP or CALL", "4-14", Some(4), "cycles beyond one",
        MeasuredMatches, None,
        "'All statically predicted unconditional branches have a latency of 4 CCLK cycles.' Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), BPEN clear: 4 (jump_s, jump_l, call_next).";
    Indirect = "BR-INDIRECT", 3, "Indirect JUMP/CALL through a P register", "4-8, 4-14", Some(4), "cycles beyond one",
        MeasuredMatches, None,
        "Reading: 'for all unconditional branches' covers the indirect forms (target from a P register, computed in AC). The target register is a DAG operand (H-*-DAG rules). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), BPEN clear: 4 (jump_pc_p, call_pc_p; call_p_rts with BR-RTS).";
    Rts = "BR-RTS", 3, "RTS", "4-6, 4-14", Some(4), "cycles beyond one",
        MeasuredMatches, None,
        "Reading: a return is an unconditional change of flow, so 'all unconditional branches' covers it. RETS is a sequencer-register operand (H-SYSREG). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), BPEN clear: CALL + RTS 10 (call_rts).";
    Rtx = "BR-RTX", 3, "RTI, RTX, RTN, RTE", "4-6, 4-14", Some(4), "cycles beyond one",
        Documented, None,
        "Same reading as BR-RTS. Event return side effects (IPEND) are not separately costed.";
    Dynamic = "BR-DYNAMIC", 3, "Dynamic branch prediction (SYSCFG.BPEN)", "4-13 to 4-26, 3-11", None, "cycles",
        Unknown, None,
        "Not modelled: the BPEN bit position is not legible in the PRM text extraction and no header on disk names it. The PRM's 'savings of five cycles for static branches' is inconsistent with the 4-cycle unconditional latency. The model applies static prediction whatever SYSCFG holds. With BPEN set the model now charges the BR-BP-* table instead of the static rules for the forms the BP predicts (Table 4-6: conditional jumps, JUMP and CALL to an immediate, RTS); the predictor's table (learning, capacity, aliasing) is modelled with timing-fetch only (BR-BP-TABLE).";
    BpJump = "BR-BP-JUMP", 3, "With BPEN: JUMP.L, JUMP.A or CALL to an immediate", "4-13 to 4-17", Some(1), "cycles beyond one",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), SYSCFG.BPEN set, BP_CFG 0x02778001, eight copies a loop trip, the least of five runs: 2.4 a jump or call (jump_l, call_next) against 5 static. A table of steady-state costs, not a predictor: no first-execution or capacity effects.";
    BpJumpS = "BR-BP-JUMP-S", 3, "With BPEN: JUMP.S", "4-13 to 4-17", Some(1), "cycles beyond one",
        MeasuredCorrected, None,
        "Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round, a branch and a NOP eight times a loop trip, the branch to the next instruction): 1.94 (jump_s). The earlier measurement (tools/timing-suite) packed four two-byte branches into each 64-bit line, where the BP holds two (p. 4-15, 'designed to predict two possible branches for each line'): 3.85 there. The table's capacity is BR-BP-TABLE's (timing-fetch); a second taken branch in one line costs no more here.";
    BpRts = "BR-BP-RTS", 3, "With BPEN: RTS", "4-13 to 4-17", Some(1), "cycles beyond one",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite), SYSCFG.BPEN set, BP_CFG 0x02778001, eight copies a loop trip, the least of five runs: CALL + RTS 4.65 (call_rts), CALL (P2) + RTS 7 (call_p_rts): RTS 2.2.";
    BpCondTBp = "BR-BP-COND-T-BP", 3, "With BPEN: conditional branch with (bp), taken", "4-13 to 4-17", Some(1), "cycles beyond one",
        MeasuredCorrected, None,
        "Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round, a branch and a NOP eight times a loop trip, the branch to the next instruction): 2.27 on the master, 2.01 on the slave (br_taken_bp). The earlier measurement (tools/timing-suite) packed four two-byte branches into each 64-bit line, where the BP holds two (p. 4-15, 'designed to predict two possible branches for each line'): 3.47 (br_t_ok) there. The table's capacity is BR-BP-TABLE's (timing-fetch); a second taken branch in one line costs no more here.";
    BpCondT = "BR-BP-COND-T", 3, "With BPEN: conditional branch without (bp), taken", "4-13 to 4-17", Some(1), "cycles beyond one",
        MeasuredCorrected, None,
        "Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round, a branch and a NOP eight times a loop trip, the branch to the next instruction): 1.57 (br_taken); one alternating taken and not taken after CC = !CC 2.0 the branch (br_alternate). The earlier measurement (tools/timing-suite) packed four two-byte branches into each 64-bit line, where the BP holds two (p. 4-15, 'designed to predict two possible branches for each line'): 5.47 (br_t_miss) there. The table's capacity is BR-BP-TABLE's (timing-fetch); a second taken branch in one line costs no more here.";
    BpCondNtBp = "BR-BP-COND-NT-BP", 3, "With BPEN: conditional branch with (bp), not taken", "4-13 to 4-17", Some(3), "cycles beyond one",
        MeasuredCorrected, None,
        "Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round, a branch and a NOP eight times a loop trip, the branch to the next instruction): 3.53 (br_untaken_bp). The earlier measurement (tools/timing-suite) packed four two-byte branches into each 64-bit line, where the BP holds two (p. 4-15, 'designed to predict two possible branches for each line'): 6 (br_nt_miss) there. The table's capacity is BR-BP-TABLE's (timing-fetch); a second taken branch in one line costs no more here.";
    BpTable = "BR-BP-TABLE", 3, "With BPEN: a predicted form's branch the BP table does not hold takes its static cost", "4-15 to 4-19", Some(128), "rows of two branches",
        MeasuredCorrected, None,
        "Built with timing-fetch. The BP table is a 2 KB RAM, two-way: 128 rows selected by bits 9:3 of the branch's address, each holding two branches with their full source address (TAG[31:10] and the offset in the line), and an LRU bit naming the set a learn replaces (pp. 4-15, 4-16, 4-18). A taken branch of a form the BP predicts (Table 4-6) that the table holds costs its BR-BP-* rule; one it does not hold costs the static rule (BR-COND-T-MISS, BR-COND-T-OK, BR-UNCOND, BR-RTS) and is learned (BR-BP-REPLACE); a branch not taken costs its BR-BP-* or static not-taken rule either way. Measured on a unit (OP-XY master and slave, the unit bench's calibration round, second part): taken branches one a 64-bit line cost 2.0 up to 256 lines (2 KB: two a row), then 4.88, 5.90, 6.94 and 7.43 at 384, 512, 768 and 1024 lines (bp_lines_*), against 9.0 unpredicted (bp_off); 64 branches 64 and 128 bytes apart, four and eight a row, 6.30 and 7.38 (bp_stride_64, _128); three and four JUMP.L 1 KB apart, one row, a miss and two misses a pass (bp_alias_d1024_m3, _m4). A BP_CFG write with CLRBP set clears the table at once. Not modelled: the BP_CFG enables and the clear's 150 cycles, the prediction strength (a held conditional branch not taken costs as one not held), the return stack, and a second taken branch in a line (bp_per_line_2_taken 3.08 against 2.0); bp_lines_192 reads 4.46 on the unit, unexplained.";
    BpReplace = "BR-BP-REPLACE", 3, "With BPEN: learns of a branch into a full BP row for each one that replaces a held branch", "4-18", Some(8), "learns",
        MeasuredCorrected, None,
        "Built with timing-fetch (the table is fetch-side state; without it every predicted form takes its BR-BP-* rule). A learn into a row whose two sets are taken replaces the set the LRU bit names (p. 4-15), but the table takes management accesses only between instruction fetches (p. 4-18) and the unit replaces far less often than it misses: with three to eight branches cycling through one row, two of them stay held (bp_lines_384 to _1024, bp_stride_64, _128, bp_alias_d1024_m3, _m4 all read about 1 - 2/k misses). Measured on those rows and fitted: one learn in 8 into a full row replaces (counted per row, so other rows' learns do not evict a row's branches), the rest are dropped (the model then reads 4.48, 5.73, 6.96 and 7.47 for bp_lines_384 to _1024 against the unit's 4.88, 5.90, 6.94 and 7.43). A learn into an empty set always lands (bp_warm 1.95).";
    BpConfirm = "BR-BP-CONFIRM", 3, "With BPEN: lookups of a newly learned branch before the BP predicts it", "4-15", Some(1), "lookups",
        MeasuredCorrected, None,
        "Built with timing-fetch. A branch the table has just learned is not predicted at its next fetch: its entry's prediction starts weak (p. 4-15) and takes this many further lookups to predict the branch, which in the meantime costs its static rule. Measured on a unit (OP-XY master and slave, the unit bench's calibration round, second part): 64 taken branches after a table clear cost 9.0 each on the first pass (bp_cold) and still 8.5 on the second (bp_pass2), 2.0 once warm (bp_warm); 32 a 64-bit line pair (bp_dense_pass2) 8.6 on the second pass.";
    LoopBack = "LOOP-BACK", 3, "Hardware loop-back (zero overhead)", "4-27", Some(0), "cycles",
        MeasuredMatches, None,
        "'there are no cycle penalties when wrapping from the loop bottom to the loop top'; 'Hardware loops are zero-latency without the BP' (p. 4-17). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 with BPEN clear and set (inner_loop8, inner_loop1x4).";
    LoopFirstSoff = "LOOP-FIRST-SOFF", 3, "First loop-back after an LSETUP whose loop top is not the next instruction", "4-28, 8-131", Some(3), "cycles",
        MeasuredCorrected, None,
        "'a four-cycle latency occurs on the first loopback if the LSETUP specifies a non-zero start offset' (p. 4-28); 'When the Begin_Loop address is the next sequential address after the LSETUP instruction, the loop has zero overhead' (p. 8-131): the condition is a loop top beyond the next instruction, not a non-zero SOFF field (the assembler encodes the next instruction as SOFF 2). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 3, not 4 (inner_loop8_gap).";
    LoopSetup = "LOOP-SETUP", 3, "LSETUP extra cycles", "4-28, 9-30", Some(0), "cycles beyond one",
        MeasuredCorrected, None,
        "PMU events 2/3 ('loop buffer not optimized ... a stall when the loop is not initialized efficiently') show a stall exists in some cases; no number. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): LSETUP issues in one cycle (inner_loop8, inner_loop1x4).";
    LoopExit = "LOOP-EXIT", 3, "Hardware loop exit (fall-through at the bottom with LC = 1)", "4-28", Some(0), "cycles",
        MeasuredCorrected, None,
        "Not stated. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 after a loop-back (inner_loop8); a loop that ends on its first pass: LOOP-EXIT-FIRST.";
    LoopExitFirst = "LOOP-EXIT-FIRST", 3, "Hardware loop that ends on its first pass (LC 1 from the LSETUP)", "4-28", Some(4), "cycles",
        MeasuredCorrected, None,
        "Not in the PRM. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): a one-trip loop costs 3.7 more than its body (inner_loop1); a loop that has looped back exits for nothing (LOOP-EXIT).";
    LoopExitFirstOne = "LOOP-EXIT-FIRST-ONE", 3, "Hardware loop of one instruction that ends on its first pass", "4-28", Some(10), "cycles",
        MeasuredCorrected, None,
        "Charged instead of LOOP-EXIT-FIRST when the loop's top is its bottom. Not in the PRM. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): LSETUP (L, L) LC1 = P2 with P2 = 1, L: NOP, inside an outer loop, costs 11.4 more than one cycle an instruction (loop_setup, against the LC0 loop of two NOPs' 3.7, inner_loop1). It looks like the LC-write replay of LOOP-REG-LC: the bottom arrives before the new count does.";
    LoopSkip = "LOOP-SKIP", 3, "LSETUPZ/LSETUPLEZ skipping the loop", "4-27, 8-130", None, "cycles beyond one",
        Unknown, None,
        "'jumps to the instruction after the LOOP_END'; no latency stated.";
    LoopRegLc = "LOOP-REG-LC", 3, "Write or pop of LC0/LC1: replay", "4-31", Some(10), "cycles",
        MeasuredMatches, None,
        "'Restoring LC0 and LC1 registers always re-initializes the loop hardware and causes a ten-cycle replay penalty.' Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 10 (lc0_write).";
    LoopRegActive = "LOOP-REG-LTLB-ACTIVE", 3, "Write of LT/LB while the matching LC is non-zero: replay", "4-31", Some(10), "cycles",
        MeasuredMatches, None,
        "'If LCx is non-zero, every write to the LTx and LBx registers also attempts to re-initialize the loop hardware and causes a ten-cycle penalty.' Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 10 (lt1_write_active).";
    LoopRegIdle = "LOOP-REG-LTLB-IDLE", 3, "Write of LT/LB while the matching LC is zero", "4-31", Some(10), "extra cycles",
        MeasuredCorrected, None,
        "'performs in a single cycle, if the corresponding loop counter register is zero'. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 10 with LC zero as well, not 0 (lt0_write_idle, lb0_write_idle).";
    EventEntry = "EVT-ENTRY", 3, "Interrupt or exception entry (pipeline abort and vector fetch)", "4-40, 4-46", Some(13), "cycles",
        MeasuredCorrected, None,
        "'most instructions currently in the pipeline are aborted'; no number. A faulting fetch is charged one issue cycle so the run always advances. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite, second session): an exception: EXCPT 0 to a handler that is only RTX and back costs 18 (excpt_rtx), EXCPT 1 + entry + RTX 5 - the control's NOP 1: entry 13. Interrupts: EVT-IRQ-ENTRY.";
    EventIrq = "EVT-IRQ-ENTRY", 3, "Interrupt entry (taken between instructions, vector fetch)", "4-40", Some(15), "cycles",
        MeasuredCorrected, None,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite, second session): RAISE 14 at IVG15 to a handler that is only RTI and back costs 20 (raise14_rti): RAISE 1 + entry + RTI 5 - the control's NOP 1: entry 15. Charged when the interpreter takes an interrupt.";
    IrqLatency = "EVT-IRQ-LATENCY", 3, "Interrupt input edge to IPEND, minimum", "4-40", Some(3), "cycles",
        Documented, None,
        "Documented but not applied by the core: interrupt delivery timing belongs to the board (bus quantum).";

    // ---- 4. Instruction fetch (feature timing-fetch) ----
    FetchL1 = "F-L1-SRAM", 4, "Fetch from L1 instruction SRAM", "4-5, 7-3", Some(0), "extra cycles",
        Documented, FETCH,
        "64-bit fetches; 'the IAU ensures that the alignment buffers have enough valid instructions to be able to provide an instruction every cycle'.";
    FetchCacheHit = "F-ICACHE-HIT", 4, "Instruction cache hit", "7-38", Some(0), "extra cycles",
        MeasuredMatches, FETCH,
        "'the access timing is identical to a standard L1 memory access'. Cache: 16 KB, 4-way, 128 sets, 32-byte lines, round-robin with the priority bit (pp. 7-4 to 7-7). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 (fetch_ddr_nops_warm).";
    FetchCacheMiss = "F-ICACHE-MISS", 4, "Instruction cache miss: core halts until the target word returns", "7-6, 7-37", None, "-",
        Documented, FETCH,
        "Structural: the line fill (four 64-bit beats, critical word first) costs MEM-*-READ for the first word; the core halts until then.";
    FetchMissL2 = "F-FETCH-L2", 4, "Instruction cache line fill from L2, sequential fetch", "7-6", Some(0), "cycles",
        MeasuredCorrected, FETCH,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite, second session): 64 NOPs from L2 once, the range flushed first, cost one cycle each (fetch_l2_cold): the fill keeps up. A branch to a cold line is not measured.";
    FetchMissDdr = "F-FETCH-DDR", 4, "Instruction cache line fill from DDR, sequential fetch", "7-6", Some(12), "cycles",
        MeasuredCorrected, FETCH,
        "Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite, second session): 512 NOPs (1 KB) from DDR once, flushed first, cost 1.73 each (fetch_ddr_cold_long): 11.7 a 32-byte line, not a data miss's 27. A branch to a cold line is not measured.";
    FetchMissDdrJump = "F-FETCH-DDR-JUMP", 4, "Instruction cache line fill from DDR that does not follow the last fill", "7-6", Some(64), "cycles",
        MeasuredCorrected, FETCH,
        "A miss on a line other than the one after the line last filled (a branch to cold code, a conflict miss) starts a new fill and waits for the critical word, as a data fill does (MEM-DDR-FILL), plus MEM-DDR-PAGE in a new DDR row. Measured on a unit (OP-XY master and slave, the unit bench's calibration round, second part): jump-chained blocks one a line 128 bytes apart through a cold cache cost 69.0 a block against 4.9 warm (ic_line_s128_cold, ic_line_s32_warm); five lines 4 KB apart in one set of the 4-way cache, each a new DDR row, 97.2 against 15.75 for four (ic_way_s4096_m5, _m4). Lines one after another stream (F-FETCH-DDR, ic_line_s32_cold 27.75); 64 bytes apart read 45.9 (ic_line_s64_cold), between the two, which the model does not reproduce (the stream is not timed: a line that follows the last fill streams however long after it).";
    FetchUncached = "F-UNCACHED", 4, "Fetch outside L1 without the cache", "7-37", None, "-",
        Documented, FETCH,
        "Structural: one INCR transaction per 64-bit fetch, each costing MEM-*-READ of its region.";
    FetchTrailer = "F-TRAILER", 4, "Taken branch to an instruction spanning two 64-bit fetch lines", "4-26, 7-3", None, "cycles",
        Unknown, FETCH,
        "The 'trailer' fetch; no number.";
    LoopBuffer = "F-LOOP-BUFFER", 4, "Loop buffer: loops of up to four instructions fetch nothing", "4-29", None, "-",
        Documented, FETCH,
        "Structural: inside a loop body of at most four instructions, after the first iteration, fetch costs are not charged.";

    // ---- 5. Data memory (feature timing-data) ----
    DataL1 = "D-L1-SRAM", 5, "Load/store to L1 data SRAM", "7-8, 7-33", Some(0), "extra cycles",
        MeasuredMatches, DATA,
        "'Core accesses are performed with no stalls, so long as access collisions are avoided.' Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 (load_l1, store_l1, load_scratch).";
    SubBank = "D-SUBBANK", 5, "Two accesses in one cycle to the same L1 sub-bank", "7-33, 7-34, 7-8, 9-8", Some(1), "cycles",
        MeasuredMatches, DATA,
        "'The losers receive a stall and try again in the next cycle'; the PMU example (p. 9-8) shows one cycle. Sub-bank from address bits 31:20 (block), 19:15, 13, 12 and 2 (p. 7-34); the PMU example names bit 16 instead of 19:15, an inconsistency recorded in the documentation. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 1 (subbank_same).";
    Crossed = "D-CROSSED", 5, "Misaligned access crossing the 8-byte datapath", "7-35, 7-26", Some(1), "cycles",
        Documented, DATA,
        "'aside from the extra cycle required to retrieve all the data'.";
    DataCacheHit = "D-DCACHE-HIT", 5, "Data cache hit", "7-38", Some(0), "extra cycles",
        MeasuredMatches, DATA,
        "Identical to L1. Cache per block: 16 KB, 2-way, 256 sets, 32-byte lines, round-robin; block select by address bit 14 or 23 (DCBS) (pp. 7-8 to 7-11). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 0 (load_ddr_same, load_l2).";
    DataCacheMiss = "D-DCACHE-MISS", 5, "Data cache read miss: line fill, critical word first", "7-42, 7-37", None, "-",
        Documented, DATA,
        "Structural: a read miss always fills (write-back and write-through); a write miss fills only in write-back mode. The load waits MEM-*-READ for the critical word.";
    Victim = "D-VICTIM", 5, "Write-back victim: DAG0 port stalled while the dirty line is read out", "7-42", None, "cycles",
        Unknown, DATA,
        "No number.";
    WriteBuffer = "D-WRITE-BUFFER", 5, "Read/Write buffer entries stores to system memory may hold", "7-35, 9-31", Some(6), "entries",
        MeasuredCorrected, DATA,
        "Each entry holds one 8-byte aligned block; a store to the block of the newest entry, before that entry starts to drain, gathers into it (p. 7-35, 'write gathering'); else it takes a new entry, waiting for the oldest to drain when all are taken (PMU event 144 counts these stalls). Entries drain one after another (D-WRITE-DDR, D-WRITE-L2). Depth and rates are not in the PRM. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 32 sequential word stores to write-through DDR cost 2.6 each (store_ddr_burst), what about six entries absorb of the steady rate below.";
    WriteDdr = "D-WRITE-DDR", 5, "Drain of a Read/Write buffer entry of one word to DDR", "7-35", Some(7), "cycles",
        MeasuredCorrected, DATA,
        "Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): word stores one a 32-byte line cost 6.9 to 7.2 each (st32_ddr_4k, st32_ddr_32k); sequential ones 3.94 to 4.0 a store, 8 an entry of two (st_ddr_4k, st_ddr_32k): D-WRITE-GATHER.";
    WriteGather = "D-WRITE-GATHER", 5, "Each further word a DDR Read/Write buffer entry gathers adds to its drain", "7-35", Some(1), "cycles",
        MeasuredCorrected, DATA,
        "Measured with D-WRITE-DDR (see there).";
    WriteWindowDdr = "D-WRITE-WINDOW-DDR", 5, "Cycles after a DDR Read/Write buffer entry is taken that a store to its 8-byte block still gathers into it", "7-35, 7-37", Some(2), "cycles",
        MeasuredCorrected, DATA,
        "Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): sequential word stores gather in pairs one (st_ddr, 3.94 a store) and two cycles apart (copy_ddr, 3.9 to 4.6 an iteration), not three (rmw_ddr, 6.7 to 6.8, the cost of an entry a store).";
    WriteWindowL2 = "D-WRITE-WINDOW-L2", 5, "As D-WRITE-WINDOW-DDR, an L2 entry", "7-35, 7-37", Some(1), "cycles",
        MeasuredCorrected, DATA,
        "Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): sequential word stores gather in pairs one cycle apart (st_l2, 1.49 a store), not two (copy_l2, 2.85 to 3.0 an iteration, the cost of an entry a store) or three (rmw_l2, 3.25).";
    WriteL2 = "D-WRITE-L2", 5, "Drain of a Read/Write buffer entry to L2", "7-35", Some(3), "cycles",
        MeasuredCorrected, DATA,
        "Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): word stores one a line cost 2.98 each (st32_l2_4k), sequential ones 1.49 to 1.53 (st_l2_4k, st_l2_32k), two to an entry. From a cold cache 2.0 (dc_miss_st_l2), not modelled apart. Earlier (tools/timing-suite, second session): 1.8 a store to a new line beyond one cycle (store_l2_line).";
    SysLoad = "D-SYS-LOAD", 5, "Uncached load from L2, ROM, DDR or a memory window", "7-36", None, "-",
        Documented, DATA,
        "Structural: each system load allocates a Read/Write entry and waits MEM-*-READ of its region.";
    MemL2 = "MEM-L2-READ", 5, "L2 SRAM (and boot ROM) read latency, first 64-bit word", "7-3, 7-37", Some(9), "cycles",
        MeasuredCorrected, DATA,
        "'the access latency is higher' than L1; number in the HRM (unverified). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite, second session): 9 to the first word of an L2 line fill (load_l2_cold, 9.16; L2 is write-through cacheable on the unit, CPROPS 5).";
    MemL2Beat = "MEM-L2-BEAT", 5, "Each further 64-bit beat of a line fill from L2", "7-37", Some(4), "cycles",
        MeasuredCorrected, DATA,
        "As MEM-BURST-BEAT, for L2. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): eight sequential loads a line from a cold cache cost 36 a line (dc_miss_seq_l2 4.5 a load): MEM-L2-FILL's 22 and about 4 a beat.";
    MemDdr = "MEM-DDR-READ", 5, "DDR2 read latency, first 64-bit word", "7-3, 7-37", Some(27), "cycles",
        MeasuredCorrected, DATA,
        "Depends on the DMC configuration and page state (HRM DMC chapter, unverified). Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite): 27 to the first word of a line fill from DDR (load_ddr_line, 26.5).";
    MemWindow = "MEM-WINDOW-READ", 5, "SPI2 flash window and SMC read latency", "7-37", None, "cycles",
        Unknown, DATA,
        "Device-dependent (HRM unverified).";
    MemBeat = "MEM-BURST-BEAT", 5, "Each further 64-bit beat of a 32-byte line fill from DDR", "7-37", Some(2), "cycles",
        MeasuredCorrected, DATA,
        "'Cache transactions are 256 bits and result in a burst of four 64-bit words', the critical word first (WRAP). A load that hits a line still filling waits for its own beat: MEM-DDR-FILL after the fill starts, plus this per beat after the critical one. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): eight sequential loads a line from a cold cache cost 77.9 a line (dc_miss_seq_ddr 9.74 a load), MEM-DDR-FILL's 71 and about 2 a beat.";
    DdrPage = "MEM-DDR-PAGE", 5, "DDR page hit versus miss", "HRM", Some(13), "cycles",
        MeasuredCorrected, DATA,
        "The DMC chapter is not on disk. A data cache line fill outside the 2 KB DDR row of the previous one: added to its latency and to the time it holds the interface. Measured on a unit (OP-XY master and slave, the unit bench's calibration round, second part): a chain of dependent loads through cold lines costs 67.1 a load 32 bytes apart, 70.4 256 apart and 79.6 to 80.4 2 KB and 8 KB apart (dc_cold_chase_s*): 13 for every new row. Earlier (tools/timing-suite) uncached loads: 4 (load_ddr_page 30.8 against 26.5).";

    MemDdrFill = "MEM-DDR-FILL", 5, "Data cache line fill from DDR: the critical word reaches the load's register", "7-36, 7-42", Some(64), "cycles after the fill starts",
        MeasuredCorrected, DATA,
        "A read miss allocates a Fill/Victim buffer entry and the core goes on (p. 7-42: the buffer 'can stall the L1 memory pipeline if buffers are not available'); the loaded register is ready when the critical word arrives, so a load whose result is not needed soon costs only the fill's start (MEM-DDR-LINE, D-FILL-BUFFERS). Loads complete in order: a later load's result, even from L1, waits for the data of a load before it. Measured on a unit (OP-XY master and slave, the unit bench's calibration round, second part): a chain of loads through cold lines 32 bytes apart, within a DDR row, costs 67.1 a load (dc_cold_chase_s32): 1 to issue, 3 the load-to-address hazard and 64 this, less the cycle the hazard overlaps; a list of addresses in L1, each loaded and then loaded through, one new line each, 67.8 (dc_indep_miss) though no loaded value is used: the next address's load completes after the miss. Earlier (the first part): 78.9 through shuffled lines (dc_miss_chase_ddr), mostly new rows (MEM-DDR-PAGE).";
    MemL2Fill = "MEM-L2-FILL", 5, "Data cache line fill from L2: the critical word reaches the load's register", "7-36, 7-42", Some(22), "cycles after the fill starts",
        MeasuredCorrected, DATA,
        "As MEM-DDR-FILL, for L2. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): the chain of loads through cold L2 lines costs 26 a load (dc_miss_chase_l2): 1 + 3 + 22.";
    MemDdrLine = "MEM-DDR-LINE", 5, "A data cache line fill holds the DDR interface", "7-37", Some(23), "cycles",
        MeasuredCorrected, DATA,
        "The next fill from DDR starts no sooner. Measured on a unit (OP-XY master and slave, the unit bench's calibration round): loads one a line through a cold cache cost 23.9 a load (dc_miss_line_ddr), whatever the latency: the fills overlap; the second part's 22.4 to 22.8 one a line, 64 and 128 bytes apart (dc_line_s32_cold to _s128_cold).";
    MemL2Line = "MEM-L2-LINE", 5, "A data cache line fill holds the L2 interface", "7-37", Some(9), "cycles",
        MeasuredCorrected, DATA,
        "As MEM-DDR-LINE, for L2. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): 9.32 a load one a line through a cold cache (dc_miss_line_l2).";
    FillBuffers = "D-FILL-BUFFERS", 5, "Data cache line fills in flight at once (Fill/Victim buffer entries)", "7-42", Some(4), "fills",
        MeasuredCorrected, DATA,
        "The PRM gives no count. A miss when every entry holds a fill not yet complete waits for the oldest to complete. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): loads one a line cost MEM-DDR-LINE, not the fill's whole time, so at least three fills overlap (78 / 24); four assumed.";
    DataFlushInv = "D-FLUSHINV", 5, "FLUSHINV of a data cache line the cache holds", "7-12", Some(4), "cycles beyond one",
        MeasuredCorrected, DATA,
        "'If the line is not in the cache, FLUSHINV functions like a NOP': charged only for a line the tags hold. No number in the PRM. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): invalidating 512 cached write-through lines one FLUSHINV [P0++] each, in a one-instruction hardware loop, costs 5.23 a line (dc_flushinv_line). FLUSH and PREFETCH are not measured and cost one cycle.";

    // ---- 6. DMA contention (feature timing-dma) ----
    DmaRead = "DMA-L1-READ", 6, "DMA read of L1 occupies the sub-bank", "7-34", Some(3), "cycles",
        Documented, DMA,
        "'DMA accesses use the same timing as DAG reads and writes, which is three cycles for reads and two cycles for writes.' Read as the occupancy of the sub-bank.";
    DmaWrite = "DMA-L1-WRITE", 6, "DMA write of L1 occupies the sub-bank", "7-34", Some(2), "cycles",
        Documented, DMA,
        "As DMA-L1-READ.";
    DmaCollision = "DMA-COLLISION", 6, "Core access to a sub-bank a DMA access holds", "7-33", Some(1), "cycles per retry",
        Documented, DMA,
        "Losers stall and retry the next cycle. 'DMA accesses are also usually delayed behind core accesses, but after some delay a fairness algorithm ensures that the DMA gets access' (p. 7-8): the core wins unless the DMA has waited DMA-FAIRNESS cycles.";
    DmaFairness = "DMA-FAIRNESS", 6, "Delay after which DMA wins arbitration against the core", "7-8", None, "cycles",
        Unknown, DMA,
        "No number. With 0 (the default) the DMA wins every collision: the conservative reading. Measured 2026-12-02 on a unit (OP-XY master, tools/timing-suite, second session): MDMA1 DDR to L1 block A at full rate did not slow core loads from block A or B (dma_l1_same_bank 0.04, dma_l1_other_block 0): no collision cost visible at memory-DMA rates.";
    DmaSystem = "DMA-SYSTEM", 6, "DMA contention on DDR: a line fill's latency", "HRM", Some(87), "cycles",
        MeasuredCorrected, DMA,
        "System fabric arbitration (HRM unverified). Applied scaled by the DMA's DDR traffic against DMA-DDR-FULL: x min(1, rate / full), the rate the paced memory DMA streams' now (Cpu::note_ddr_streams, devices::dma::DmaPacing) plus the other engines' bytes (Cpu::note_ddr_dma) averaged over 10 ms. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round, MDMA0 copying 256 KB DDR to DDR with 16-byte accesses at 3.0 cycles a byte): sequential loads from a cold cache cost 165 a line against 78 quiet (ddr_miss_seq_dma, _quiet): the critical word 87 later. Earlier (tools/timing-suite, second and third sessions): 42 with 4-byte accesses, 66 with 16-byte ones (dma_ddr_core_ddr, _w16), a different reading of the same effect.";
    DmaSystemLine = "DMA-SYSTEM-LINE", 6, "DMA contention on DDR: the time a line fill holds the interface", "HRM", Some(38), "cycles",
        MeasuredCorrected, DMA,
        "As DMA-SYSTEM. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round, MDMA0 copying 256 KB DDR to DDR with 16-byte accesses at 3.0 cycles a byte): loads one a line from a cold cache cost 62 a line against 23 quiet (ddr_miss_line_dma, _quiet).";
    DmaSystemStore = "DMA-SYSTEM-STORE", 6, "DMA contention on DDR: a Read/Write buffer entry's drain", "HRM", Some(18), "cycles",
        MeasuredCorrected, DMA,
        "As DMA-SYSTEM. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round, MDMA0 copying 256 KB DDR to DDR with 16-byte accesses at 3.0 cycles a byte): sequential word stores cost 12.9 against 3.9 quiet (ddr_store_seq_dma, _quiet): 18 more an entry of two words (D-WRITE-DDR).";
    DmaDdrFull = "DMA-DDR-FULL", 6, "DDR traffic of the memory DMA copy the DMA-SYSTEM rules were measured with", "HRM", Some(267), "bytes a microsecond",
        MeasuredCorrected, DMA,
        "The scale of the DMA-SYSTEM rules. Measured 2026-12-11 on a unit (OP-XY master and slave, the unit bench's calibration round): MDMA0 copying DDR to DDR at 3.0 cycles a byte reads and writes 2 bytes every 3 cycles, 267 bytes a microsecond at 400 MHz (mdma_copy). The scaling is assumed linear: only this rate is measured. Earlier (tools/timing-suite, third session): MDMA1 copies 16 KB DDR to DDR in 26,200 cycles with 16-byte accesses, 501 bytes a microsecond (dma_ddr_rate_w16).";

    // ---- 7. The timed translator's estimates (without timing-data and timing-fetch) ----
    EstHit = "EST-DATA-HIT", 7, "Timed translator: a data access to a cacheable page outside L1 whose line the recent-line table holds, master core", "-", Some(12), "sixteenths of a cycle",
        Estimated, None,
        "The timed translator's stand-in for the data cache (docs/translator.md, Timed translation): a direct-mapped table of the last 1024 32-byte lines accessed. A hit costs this, a miss EST-DATA-MISS. Fitted with EST-DATA-MISS and EST-FETCH so the timed tier's loads match the full model (fetch and data) on the stress scenarios machine, engine-organ and engine-dissolve (pinned tier); engine-axis and project held out. On the slave the table barely separates the costs (hits and misses near one average). The fit gave 0 on the master; the default is 12, a stopgap: at 0 the master wins the bridge race after the bootloader's RELEASE and the OS board does not boot (docs/devices/bridge.md, \"The quantum near the bridge\"). The outcome is not monotonic in this value (6, 12 and 20 boot; 2, 4, 8 and 16 do not), so it is a chosen working point, not a measurement.";
    EstMiss = "EST-DATA-MISS", 7, "As EST-DATA-HIT, the line not in the table, master core", "-", Some(1136), "sixteenths of a cycle",
        Estimated, None,
        "As EST-DATA-HIT.";
    EstHitSlave = "EST-DATA-HIT-SLAVE", 7, "As EST-DATA-HIT, slave core", "-", Some(19), "sixteenths of a cycle",
        Estimated, None,
        "As EST-DATA-HIT.";
    EstMissSlave = "EST-DATA-MISS-SLAVE", 7, "As EST-DATA-MISS, slave core", "-", Some(64), "sixteenths of a cycle",
        Estimated, None,
        "As EST-DATA-HIT.";
    EstFetch = "EST-FETCH", 7, "Timed translator: an instruction outside L1 instruction memory, master core", "-", Some(11), "256ths of a cycle",
        Estimated, None,
        "Charged per block from its instruction count instead of the instruction cache's tags; fitted with EST-DATA-HIT and EST-DATA-MISS.";
    EstFetchSlave = "EST-FETCH-SLAVE", 7, "As EST-FETCH, slave core", "-", Some(2), "256ths of a cycle",
        Estimated, None,
        "As EST-FETCH, slave.";
}

// The model keeps a per-instruction bit mask over rule ids (`TimingModel::pre`).
const _: () = assert!(RULES.len() <= 128, "rule ids must fit a u128 mask");

impl RuleId {
    /// The table row.
    pub fn rule(self) -> &'static Rule {
        &RULES[self as usize]
    }
    pub fn key(self) -> &'static str {
        self.rule().key
    }
    /// Number of rules.
    pub const COUNT: usize = RULES.len();
    pub fn from_index(i: usize) -> RuleId {
        RULES[i].id
    }
    /// Look a rule up by its key.
    pub fn from_key(key: &str) -> Option<RuleId> {
        RULES.iter().find(|r| r.key == key).map(|r| r.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_in_id_order_with_unique_keys() {
        for (i, r) in RULES.iter().enumerate() {
            assert_eq!(r.id as usize, i, "{}", r.key);
            assert_eq!(RuleId::from_key(r.key), Some(r.id));
            assert!((1..=7).contains(&r.item), "{}", r.key);
        }
    }

    #[test]
    fn numbers_only_where_documented_or_measured() {
        for r in RULES {
            if r.status == CalibrationStatus::Unknown {
                assert!(
                    r.value.is_none(),
                    "{}: an unknown rule carries no number",
                    r.key
                );
            }
            if matches!(
                r.status,
                CalibrationStatus::MeasuredMatches | CalibrationStatus::MeasuredCorrected
            ) {
                assert!(
                    r.value.is_some(),
                    "{}: a measured rule has its number",
                    r.key
                );
                assert!(
                    r.note.contains("Measured"),
                    "{}: names its measurement",
                    r.key
                );
            }
        }
    }

    #[test]
    fn flagged_items_carry_their_feature() {
        for r in RULES {
            let want = match r.item {
                4 => Some("timing-fetch"),
                5 => Some("timing-data"),
                6 => Some("timing-dma"),
                _ => None,
            };
            assert_eq!(r.feature, want, "{}", r.key);
        }
    }
}
