//! Where the reference boot emulator's register model has less than ours: the written rules by
//! which the oracle comparisons (the `refboot_replay` test in this crate and `cli`'s `golden` test,
//! which runs the maintainers' `boot_compare.py`) accept a read that differs from the reference's
//! log. Each rule derives our value exactly from the log's own value and state; anything else stays
//! a difference. Shared so that both comparisons apply the same rule, never a looser copy.

use crate::{spi0, spi2};

/// Whether the log's SPI0 register path holds an answer not yet read, after one access: a
/// `TFIFO` write latches one, an `RFIFO` read takes it (the reference's SPI0, as
/// [`spi_fifo_derived`] uses it).
pub fn spi0_waiting_after(waiting: bool, write: bool, addr: u32) -> bool {
    match (write, addr) {
        (true, spi0::TFIFO) => true,
        (false, spi0::RFIFO) => false,
        _ => waiting,
    }
}

/// A SPI0 or SPI2 `STAT` read that differs from the log only in the FIFO fields the
/// reference does not model, with ours exactly the value the HRM fields give from the log's own
/// state (HRM Table 29-31: RFE bit 22 "RFIFO empty", TFF bit 23 "TFIFO full", RFS bits 14:12).
///
/// - SPI2: the reference's `STAT` is `TF | RF | RFS | TFS`, with RFS its RX FIFO's occupancy in
///   halves (0 only when empty) and no RFE or TFF. Ours must be the log's value with RFE set
///   exactly when the log's RFS is 0. A TFF difference is not covered: it would mean our TX FIFO
///   filled where the reference's did not.
/// - SPI0: the reference's `STAT` is what was written with TF set (its source, lines 289–291). Its
///   register path latches one answer per `TFIFO` write, which `RFIFO` reads. `waiting`
///   follows that from the log's own accesses. Ours must be the log's value with RFS, RFE and
///   TFF replaced: RFS 1 while an answer waits, else RFE; TFF 0.
///
/// Any other difference, or these bits otherwise, stays a model bug.
pub fn spi_fifo_derived(addr: u32, log: u64, ours: u64, waiting: bool) -> bool {
    let (rfe, tff) = (u64::from(spi2::STAT_RFE), u64::from(spi2::STAT_TFF));
    let rfs = u64::from(spi0::STAT_RFS);
    let want = match addr {
        spi2::STAT if log & (rfe | tff) == 0 => {
            if log & rfs == 0 {
                log | rfe
            } else {
                log
            }
        }
        spi0::STAT => (log & !(rfs | rfe | tff)) | if waiting { 1 << 12 } else { rfe },
        _ => return false,
    };
    ours != log && ours == want
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `spi_fifo_derived` rule and its negative controls: outside it a SPI `STAT` mismatch is
    /// a model bug.
    #[test]
    fn spi_fifo_rule_is_narrow() {
        let rfe = u64::from(spi2::STAT_RFE);
        let tff = u64::from(spi2::STAT_TFF);
        // SPI2: RFE exactly where the log's RFS says empty
        assert!(spi_fifo_derived(spi2::STAT, 0x40c00, 0x40c00 | rfe, false));
        assert!(
            !spi_fifo_derived(spi2::STAT, 0x41c00, 0x41c00 | rfe, false),
            "RFE with a word in the log's FIFO"
        );
        assert!(
            !spi_fifo_derived(spi2::STAT, 0x40c00, 0x40c00, false),
            "no difference is not derived"
        );
        assert!(
            !spi_fifo_derived(spi2::STAT, 0x40c00, 0x40400 | rfe, false),
            "TF differs as well"
        );
        assert!(
            !spi_fifo_derived(spi2::STAT, 0x41c00, 0x41c00 | tff, false),
            "TFF is not covered"
        );
        // SPI0: RFS 1 while the log's answer waits, RFE otherwise; the rest as logged
        assert!(spi_fifo_derived(spi0::STAT, 0x800, 0x1800, true));
        assert!(spi_fifo_derived(spi0::STAT, 0x800, 0x800 | rfe, false));
        assert!(spi_fifo_derived(spi0::STAT, 0xffff_ffff, 0xff3f_9fff, true));
        assert!(
            !spi_fifo_derived(spi0::STAT, 0x800, 0x800 | rfe, true),
            "RFE while an answer waits"
        );
        assert!(
            !spi_fifo_derived(spi0::STAT, 0x800, 0x1800, false),
            "RFS with nothing waiting"
        );
        assert!(
            !spi_fifo_derived(spi0::STAT, 0x800, 0x1800 | tff, true),
            "TFF set"
        );
        assert!(
            !spi_fifo_derived(spi0::STAT, 0x800, 0x1000, true),
            "TF lost"
        );
        assert!(
            !spi_fifo_derived(spi0::RFIFO, 0xff, 0xff | rfe, false),
            "not STAT"
        );
    }

    /// The SPI0 answer latch follows `TFIFO` writes and `RFIFO` reads only.
    #[test]
    fn spi0_waiting_follows_tfifo_and_rfifo() {
        assert!(spi0_waiting_after(false, true, spi0::TFIFO));
        assert!(!spi0_waiting_after(true, false, spi0::RFIFO));
        assert!(
            spi0_waiting_after(true, false, spi0::STAT),
            "a STAT read keeps it"
        );
        assert!(
            !spi0_waiting_after(false, false, spi0::TFIFO),
            "a TFIFO read is not a write"
        );
        assert!(
            spi0_waiting_after(true, true, spi0::RFIFO),
            "an RFIFO write is not a read"
        );
    }
}
