//! Acceptance test (b): decoder versus objdump on generated bit patterns ("valid or not", length
//! and normalised text). Skipped, not failed, when objdump is not available.
//!
//! Each candidate sits at the start of a 16-byte slot: 8 candidate bytes then 8 zero bytes, so
//! objdump's linear sweep is back in step at every slot (0x0000 is a 16-bit NOP and no
//! instruction is longer than 8 bytes). Only the instruction at the slot start is compared.

mod common;

use common::*;

/// Deterministic xorshift64* generator.
pub struct Rng(u64);
impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    pub fn hw(&mut self) -> u16 {
        (self.next_u64() >> 32) as u16
    }
}

fn push(buf: &mut Vec<u8>, parcels: [u16; 4]) {
    for p in parcels {
        buf.extend_from_slice(&p.to_le_bytes());
    }
    buf.extend_from_slice(&[0u8; 8]);
}

/// The candidate set: every 16-bit first parcel; every 32-bit-class first parcel twice with
/// random tails; every 64-bit-class first parcel four times; multi-issue bundles with random
/// 16-bit slots and with 16-bit slots drawn from parcels the decoder accepts.
pub fn candidates(seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    let mut buf = Vec::new();
    for h in 0..=0xffffu32 {
        push(&mut buf, [h as u16, rng.hw(), rng.hw(), rng.hw()]);
    }
    for h in 0xc000..=0xffffu32 {
        for _ in 0..2 {
            push(&mut buf, [h as u16, rng.hw(), rng.hw(), rng.hw()]);
        }
    }
    for h in 0xd800..=0xdfffu32 {
        for _ in 0..4 {
            push(&mut buf, [h as u16, rng.hw(), rng.hw(), rng.hw()]);
        }
    }
    // 16-bit parcels the decoder accepts, to fill bundle slots
    let good: Vec<u16> = (0..=0xffffu32)
        .map(|h| h as u16)
        .filter(|h| {
            cpu_bf::decode::parcel_len(*h) == 2 && cpu_bf::decode::decode(&h.to_le_bytes()).is_ok()
        })
        .collect();
    for h in 0xc800..=0xcfffu32 {
        for k in 0..8 {
            let (a, b) = if k < 2 {
                (rng.hw(), rng.hw())
            } else {
                (
                    good[rng.next_u64() as usize % good.len()],
                    good[rng.next_u64() as usize % good.len()],
                )
            };
            push(&mut buf, [h as u16, rng.hw(), a, b]);
        }
    }
    buf
}

pub fn run(buf: &[u8], tool: &std::path::PathBuf) -> Stats {
    let cuts: Vec<usize> = (0..buf.len()).step_by(16).collect();
    let (list, aborted) = objdump_pieces(tool, buf, 0, &cuts, "fuzz");
    let mut st = Stats::default();
    let mut it = list.iter().peekable();
    let aborted_at: std::collections::BTreeSet<usize> = aborted.iter().map(|r| r.0).collect();
    for slot in (0..buf.len()).step_by(16) {
        let a = slot as u32;
        if aborted_at.contains(&slot) {
            // objdump aborted on this slot: retry with only the leading instruction kept
            let keep = ours(&buf[slot..slot + 16], a)
                .map(|x| x.0 as usize)
                .unwrap_or(2);
            let mut one = buf[slot..slot + 16].to_vec();
            for b in one.iter_mut().skip(keep) {
                *b = 0;
            }
            match try_objdump(tool, &one, a, "fuzz1") {
                Some(v) => compare_one(&mut st, &one, a, &v[0]),
                None => abort_diff(&mut st, &one, a),
            }
            continue;
        }
        while it.peek().is_some_and(|x| x.addr < a) {
            it.next();
        }
        match it.peek() {
            Some(x) if x.addr == a => compare_one(&mut st, &buf[slot..slot + 16], a, x),
            _ => panic!("objdump lost step at slot 0x{a:x}"),
        }
    }
    st
}

#[test]
fn fuzz_against_objdump() {
    let Some(tool) = objdump() else {
        eprintln!("SKIPPED: bfin-elf-objdump not found (set BFIN_OBJDUMP)");
        return;
    };
    let buf = candidates(0x005e_ed0f_b1ac_f1d0);
    let st = run(&buf, &tool);
    let (disp, unknown) = dispose(&st);
    let mut rep = st.report("fuzz");
    rep += "dispositions:\n";
    rep += &disp;
    let u = Stats {
        diffs: unknown.clone(),
        ..Stats::default()
    };
    rep += &u.report("UNDISPOSITIONED");
    eprintln!("{rep}");
    if let Ok(p) = std::env::var("WP10_REPORT_DIR") {
        std::fs::write(std::path::Path::new(&p).join("fuzz.txt"), &rep).unwrap();
        dump(&st, &std::path::Path::new(&p).join("fuzz.tsv"));
    }
    assert!(
        unknown.is_empty(),
        "{} differences without a disposition",
        unknown.len()
    );
}
