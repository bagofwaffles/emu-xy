//! The pinned tier's counters (`pin/mod.rs`), outside that module so that
//! [`super::Translator::pin_stats`] has the same signature on every host: hosts without the
//! tier (all but macOS on AArch64) return `None` from it.

/// Counters (diagnostics; no guest-visible effect).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PinStats {
    pub blocks: u64,
    pub refused: u64,
    pub entries_fast: u64,
    pub entries_precise: u64,
    pub declines: u64,
    pub hot_words: u64,
    pub guest_insns: u64,
    pub links: u64,
    /// Guest instructions completed inside pinned code (call-outs included).
    pub executed: u64,
    /// Instructions run by `pin::p_insn`: in all, after a map miss of a compiled instruction, and
    /// of them those the plan calls slow.
    pub callouts: u64,
    pub callouts_miss: u64,
    pub callouts_slow: u64,
    /// Call-outs that left the pinned code.
    pub callout_leaves: u64,
    /// Guest instructions the translator ran while the tier was on (all tiers).
    pub total: u64,
    /// Instructions compiled as a call-out (static).
    pub insns_callout: u64,
    /// Exits by code (0 to 6, 7 any other), and the `EXIT_OK` ones to a pc this tier holds.
    pub exits: [u64; 8],
    pub ok_to_pinned: u64,
    /// Host time in `compile` (diagnostics: never guest-visible).
    pub compile_ns: u64,
    /// Loads and stores of compiled instructions the call-out ran on the interpreter (the
    /// counterpart of the Cranelift tier's `stats.mem_calls` for them; a multiple push or
    /// pop counts as its first and last access).
    pub exec_mem: [u64; 2],
    /// `pin::p_entry` calls (the `func_entry` hook of a pinned `CALL`).
    pub entry_calls: u64,
    /// Map misses of lone plain accesses served by `pin::p_mem` (counted in `callouts` and
    /// `callouts_miss` too, as the call-out counted them before).
    pub mem_lean: u64,
    /// Of them, MMR accesses that ended a turn, with the next one begun there.
    pub mmr_turns: u64,
    /// `pin::p_sys` calls (a compiled `RTI` or `RAISE`).
    pub sys_calls: u64,
    /// `pin::p_rom`: calls; of them those that left before the service (the dispatcher's loop
    /// would have done something else first), those after which the run went on in pinned code,
    /// and those that served and then left for the dispatcher.
    pub rom_calls: u64,
    pub rom_before: u64,
    pub rom_on: u64,
    pub rom_after: u64,
    /// Precise forms compiled (at a block's first budget tail) and refused.
    pub precise_compiled: u64,
    pub refused_precise: u64,
    /// Blocks compiled by the load-time walk, and its host time.
    pub walk_blocks: u64,
    pub walk_ns: u64,
}
