//! Acceptance test (a): decode the code in the bootloader and OS boot streams linearly and
//! compare with objdump on the same bytes (addresses, lengths, normalised text).
//!
//! The images are read at test time from `$OPXY_IMAGES/blackfin/bin/{bootloader,os}.ldr`; the
//! test reports itself skipped without `OPXY_IMAGES` or objdump. Nothing from the images is
//! written anywhere except objdump's temporary input under the target directory.
//!
//! A minimal private LDR reader is used (the `images` crate has the real parser): 16-byte block
//! headers, little endian, `0xAD` in the top byte of the block code, flags in its low 16 bits (FILL
//! 0x100 carries no payload, IGNORE 0x1000 is skipped), then target address, byte count, argument.

mod common;

use common::*;

/// A payload block of a boot stream.
pub struct Block {
    pub addr: u32,
    pub data: Vec<u8>,
}

pub fn ldr_blocks(ldr: &[u8]) -> Vec<Block> {
    let mut v = Vec::new();
    let mut off = 0usize;
    let rd = |o: usize| u32::from_le_bytes([ldr[o], ldr[o + 1], ldr[o + 2], ldr[o + 3]]);
    while off + 16 <= ldr.len() {
        let code = rd(off);
        if code >> 24 != 0xad {
            // padding between streams: step to the next word
            off += 4;
            continue;
        }
        let (addr, count) = (rd(off + 4), rd(off + 8) as usize);
        let flags = code & 0xffff;
        off += 16;
        if flags & 0x100 != 0 {
            continue; // FILL: no payload
        }
        let end = (off + count).min(ldr.len());
        if flags & 0x1000 == 0 && count > 0 {
            v.push(Block {
                addr,
                data: ldr[off..end].to_vec(),
            });
        }
        off = end;
    }
    v
}

/// L1 instruction SRAM (PRM chapter 7, "L1 Instruction Memory"; the BF70x maps it at
/// 0x11A00000): blocks loaded there are code only.
fn is_l1_code(a: u32) -> bool {
    (0x11a0_0000..0x11b0_0000).contains(&a)
}
/// L1 data and scratchpad (0x11800000 to 0x119FFFFF, 0x11B00000): data only, not compared.
fn is_l1_data(a: u32) -> bool {
    (0x1180_0000..0x11a0_0000).contains(&a) || (0x11b0_0000..0x11c0_0000).contains(&a)
}

/// Linear comparison of one block. Returns (stats, our instruction count, objdump-only starts,
/// our-only starts, aborted bytes).
pub fn compare_block(
    tool: &std::path::PathBuf,
    b: &Block,
    st: &mut Stats,
    cov: &mut Coverage,
    tg: &mut Targets,
) {
    let bytes = &b.data;
    // our instruction starts
    let mut cuts = Vec::new();
    let mut pc = 0usize;
    while pc + 1 < bytes.len() {
        cuts.push(pc);
        let n = ours(&bytes[pc..], b.addr.wrapping_add(pc as u32))
            .map(|x| x.0 as usize)
            .unwrap_or(2);
        pc += n;
    }
    if cuts.is_empty() {
        return;
    }
    targets(b, &cuts, tg);
    let (list, aborted) = objdump_pieces(tool, bytes, b.addr, &cuts, "img");
    for (lo, hi) in &aborted {
        cov.aborted_bytes += (hi - lo) as u64;
        let a = b.addr.wrapping_add(*lo as u32);
        abort_diff(st, &bytes[*lo..], a);
    }
    // objdump lines without text where objdump's own (out of step) decode runs past the end of a
    // piece are not instruction starts
    let list: Vec<ObjInsn> = list
        .into_iter()
        .filter(|x| x.text != "<truncated>")
        .collect();
    let theirs: std::collections::BTreeMap<u32, &ObjInsn> =
        list.iter().map(|x| (x.addr, x)).collect();
    let mine: std::collections::BTreeSet<usize> = cuts.iter().copied().collect();
    for &c in &cuts {
        let a = b.addr.wrapping_add(c as u32);
        cov.ours += 1;
        match theirs.get(&a) {
            Some(t) => compare_one(st, &bytes[c..], a, t),
            None => cov.ours_only += 1,
        }
    }
    for x in &list {
        let off = x.addr.wrapping_sub(b.addr) as usize;
        if !mine.contains(&off) {
            cov.theirs_only += 1;
        }
    }
    cov.bytes += bytes.len() as u64;
}

/// Branch-target consistency of the decoder's own operand decoding: for each kind of direct
/// branch (and the two LoopSetup targets), (targets inside the same block, targets that land on
/// one of the decoder's instruction starts).
#[derive(Default, Debug)]
pub struct Targets(pub std::collections::BTreeMap<&'static str, (u64, u64)>);

fn targets(b: &Block, cuts: &[usize], t: &mut Targets) {
    use cpu_bf::decode::{decode, Flow, Target};
    let starts: std::collections::BTreeSet<usize> = cuts.iter().copied().collect();
    let len = b.data.len() as i64;
    for &c in cuts {
        let Ok(i) = decode(&b.data[c..]) else {
            continue;
        };
        let s = &i.slots[0];
        let kind: &'static str = match (s.group, s.op.name()) {
            ("64", "Call") => "Jump32 call",
            ("64", _) => "Jump32 jump",
            ("32", "Call") => "CallA call",
            ("32", _) => "CallA jump.l",
            ("16", "JumpAbs") => "UJump jump.s",
            ("16", "BrCC") => "BrCC",
            ("LoopSetup", _) => "LoopSetup",
            _ => continue,
        };
        let mut offs: Vec<i64> = Vec::new();
        match i.flow() {
            Flow::Jump(Target::PcRel(o)) | Flow::Call(Target::PcRel(o)) => offs.push(c as i64 + o),
            Flow::CondJump {
                target: Target::PcRel(o),
                ..
            } => offs.push(c as i64 + o),
            Flow::Jump(Target::Abs(a)) | Flow::Call(Target::Abs(a)) => {
                offs.push(i64::from(a.wrapping_sub(b.addr)))
            }
            Flow::LoopSetup { top, bottom, .. } => {
                offs.push(c as i64 + top);
                offs.push(c as i64 + bottom);
            }
            _ => {}
        }
        for o in offs {
            if (0..len).contains(&o) {
                let e = t.0.entry(kind).or_default();
                e.0 += 1;
                if starts.contains(&(o as usize)) {
                    e.1 += 1;
                }
            }
        }
    }
}

#[derive(Default, Debug)]
pub struct Coverage {
    pub bytes: u64,
    pub ours: u64,
    pub ours_only: u64,
    pub theirs_only: u64,
    pub aborted_bytes: u64,
}

fn run_image(tool: &std::path::PathBuf, name: &str, path: &std::path::Path) -> String {
    let ldr = std::fs::read(path).expect("read image");
    let blocks = ldr_blocks(&ldr);
    let mut out = String::new();
    for (title, sel) in [
        ("L1 instruction blocks (code only)", 0),
        ("L2 and DDR blocks (code and data)", 1),
    ] {
        let mut st = Stats::default();
        let mut cov = Coverage::default();
        let mut tg = Targets::default();
        for b in &blocks {
            let take = match sel {
                0 => is_l1_code(b.addr),
                _ => !is_l1_code(b.addr) && !is_l1_data(b.addr),
            };
            if take {
                compare_block(tool, b, &mut st, &mut cov, &mut tg);
            }
        }
        out += &format!(
            "{name}: {title}: {} bytes, {} instructions decoded, {} at addresses objdump also starts at, {} only ours, {} only objdump's, {} bytes where objdump aborted\n",
            cov.bytes, cov.ours, cov.ours - cov.ours_only, cov.ours_only, cov.theirs_only, cov.aborted_bytes
        );
        out += &st.report(&format!("{name} {title}"));
        out += "  branch targets inside the block (decoder only): kind, in block, at an instruction start\n";
        for (k, (n, hit)) in &tg.0 {
            out += &format!(
                "    {k:<14} {n:8} {hit:8} ({:.2}%)\n",
                100.0 * *hit as f64 / (*n).max(1) as f64
            );
        }
        let (disp, unknown) = dispose(&st);
        out += "  dispositions:\n";
        out += &disp;
        if !unknown.is_empty() {
            let u = Stats {
                diffs: unknown,
                ..Stats::default()
            };
            out += &u.report("  UNDISPOSITIONED");
        }
    }
    out
}

#[test]
fn images_against_objdump() {
    let Ok(img) = std::env::var("OPXY_IMAGES") else {
        eprintln!("SKIPPED: OPXY_IMAGES is not set");
        return;
    };
    let Some(tool) = objdump() else {
        eprintln!("SKIPPED: bfin-elf-objdump not found (set BFIN_OBJDUMP)");
        return;
    };
    let base = std::path::PathBuf::from(img).join("blackfin/bin");
    let mut rep = String::new();
    for name in ["bootloader.ldr", "os.ldr"] {
        let p = base.join(name);
        if !p.is_file() {
            eprintln!("SKIPPED: {} not found", p.display());
            return;
        }
        rep += &run_image(&tool, name, &p);
    }
    eprintln!("{rep}");
    if let Ok(p) = std::env::var("WP10_REPORT_DIR") {
        std::fs::write(std::path::Path::new(&p).join("images.txt"), &rep).unwrap();
    }
    assert!(
        !rep.contains("UNDISPOSITIONED"),
        "differences without a disposition"
    );
}
