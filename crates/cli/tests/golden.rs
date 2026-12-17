//! Golden scenarios: the two bootloader scenarios run by `emu-xy run` on `cpu-bf`,
//! compared with the reference boot emulator's runs by the maintainers' `boot_compare.py` (the
//! comparison is that script's, unchanged, and never loosened).
//!
//! One written rule is applied before it, the one `devices`' `refboot_replay` applies:
//! `devices::refboot::spi_fifo_derived`. Our SPI0 and SPI2 `STAT` have the FIFO fields of HRM
//! Table 29-31 (RFE, TFF, and RFS on SPI0), which the reference does not model. A `STAT` read of
//! ours that differs from the reference's same line exactly as that rule derives from the
//! reference's own value and state is written as the reference's line in the `mmr.log` that
//! `boot_compare.py` reads (ours is kept beside it as `mmr.raw.log`), up to the first
//! difference the rule does not derive. From there on the log is ours, unchanged, so that
//! difference is reported as before. The count is printed per run.
//!
//! A second rule, for `L1DM_DCTL` and `L1IM_ICTL` ([`l1_ctl_derived`]): their bit 0 has no
//! field and reads 1 (its reset value, PRM Figures 7-12 and 7-19, and a unit's reading), where
//! the reference reads 0. A read of ours that is the reference's with bit 0 set, and the write
//! of such a value back, are written as the reference's line and counted the same way.
//!
//! - `hold_ui3/orig`: the original image through the slave boot, the bridge and the UI hold-off;
//! - `boot_real5/spliced`: the spliced image with its `patches.json`.
//!
//! Needs `OPXY_REF_DIR` (the maintainers' reference tools, which are not public) and the reference
//! runs (`M1_HOLD_REF`, `M1_BOOT_REF`, defaulting to directories under `$OPXY_REF_DIR`),
//! and a core with the step controller
//! (`cpu_api::Cpu::set_step_controller`), which the reference board needs (`docs/board.md`).
//! Both `cpu-bf` tiers have it; a tier without it prints `SKIPPED: <reason>` and returns: a
//! skip, which is not a pass. Nothing derived from TE's images is committed here: the
//! references stay outside the repository.

use cli::run::{build_core, execute, has_step_controller, missing_step_controller, RunArgs};
use devices::refboot::{spi0_waiting_after, spi_fifo_derived};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const TIERS: [board::Tier; 2] = [board::Tier::Interp, board::Tier::Translator];

fn ref_root() -> Option<PathBuf> {
    let Some(d) = std::env::var_os("OPXY_REF_DIR").map(PathBuf::from) else {
        eprintln!("SKIPPED: OPXY_REF_DIR is not set");
        return None;
    };
    if !d.join("tools/rebuild/splice/boot_compare.py").is_file() {
        eprintln!("SKIPPED: {} has no boot_compare.py", d.display());
        return None;
    }
    Some(d)
}

fn reference(root: &Path, var: &str, dflt: &str) -> Option<PathBuf> {
    let p = std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(dflt));
    if !p.join("mmr.log").is_file() || !p.with_extension("json").is_file() {
        eprintln!(
            "SKIPPED: reference run {} (mmr.log and <run>.json) not found",
            p.display()
        );
        return None;
    }
    Some(p)
}

/// The board file for the reference tools' layout, with the scenario and the tier.
fn board_file(root: &Path, reference: &Path, tier: board::Tier, out: &Path) -> PathBuf {
    let p = out.join("board.toml");
    let d = root.display();
    std::fs::write(
        &p,
        format!(
            "[images]\nregions = \"{d}/work/bootloader/regions.tsv\"\n\n[names]\nfunctions = \"{d}/tools/bootloader/functions.tsv\"\nrom = \"{d}/tools/rom/bf70x_rom.tsv\"\n\n[paths]\nroot = \"{d}\"\n\n[rom]\ni64_div_remainder = false\n\n[cpu]\ntier = \"{}\"\n\n[scenario]\nrun = \"{}\"\n",
            tier.name(),
            reference.display()
        ),
    )
    .unwrap();
    p
}

/// Runs the scenario with `emu-xy run`'s code and `boot_compare.py`; fails the test on any
/// difference the comparison reports.
fn compare(root: &Path, reference: &Path, tier: board::Tier, patches: Option<&str>) {
    let name = reference
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("run");
    let out = std::env::temp_dir().join(format!(
        "emu-xy-golden-{}-{name}-{}",
        std::process::id(),
        tier.name()
    ));
    std::fs::create_dir_all(&out).unwrap();
    let board = board_file(root, reference, tier, &out);
    let run = out.join("run");
    let o = execute(&RunArgs {
        board,
        out: Some(run.clone()),
        ..RunArgs::default()
    })
    .unwrap();
    eprint!("{name} ({}): {}", tier.name(), cli::run::summary(&o));
    let raw = run.join("mmr.raw.log");
    std::fs::rename(run.join("mmr.log"), &raw).unwrap();
    let (n, ctl) = derive(
        BufReader::new(std::fs::File::open(reference.join("mmr.log")).unwrap()),
        BufReader::new(std::fs::File::open(&raw).unwrap()),
        BufWriter::new(std::fs::File::create(run.join("mmr.log")).unwrap()),
    )
    .unwrap();
    eprintln!(
        "{name} ({}): SPI STAT FIFO fields the reference does not model (spi_fifo_derived): {n} reads; \
         L1 control bit 0 (l1_ctl_derived): {ctl} accesses",
        tier.name()
    );
    let mut cmd = Command::new("python3");
    cmd.arg("-I")
        .arg(root.join("tools/rebuild/splice/boot_compare.py"))
        .arg(reference)
        .arg(&run);
    if let Some(p) = patches {
        cmd.arg("--patches").arg(root.join(p));
    }
    let o = cmd.current_dir(root).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    eprintln!("{text}");
    // The exit status is not the verdict (it is 1 whenever a guard.log has a blob-pointer
    // line); a script error prints a traceback instead.
    assert!(
        o.stderr.is_empty(),
        "boot_compare.py failed: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let lines: Vec<&str> = text.lines().collect();
    // The two end lines must agree in everything but the name and the step count.
    let end: Vec<String> = lines
        .iter()
        .take(2)
        .map(|l| {
            let (_, rest) = l.split_once(": ").unwrap_or(("", l));
            rest.split("; ")
                .flat_map(|p| p.split(", "))
                .filter(|p| !p.starts_with("steps "))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .collect();
    assert_eq!(end.len(), 2, "no end lines in:\n{text}");
    assert_eq!(end[0], end[1], "the runs ended differently:\n{text}");
    assert!(
        lines.iter().any(|l| l.starts_with("mmr.log: identical")),
        "mmr.log differs:\n{text}"
    );
    for l in &lines[2..] {
        let bad = l.contains("DIFFERS")
            || l.contains("differing ranges")
            || l.contains("FIRST DIFFERENCE")
            || l.contains("bytes differ")
            || l.starts_with("END DIFFERS");
        assert!(!bad, "difference reported: {l}\n{text}");
    }
    let guards: Vec<&str> = lines
        .iter()
        .filter(|l| l.contains(": guard.log "))
        .map(|l| l.split_once(": ").map_or(*l, |(_, r)| r))
        .collect();
    assert_eq!(guards.len(), 2, "no guard.log lines in:\n{text}");
    assert_eq!(guards[0], guards[1], "guard.log differs:\n{text}");
    // A passing run's output (~160 MB) is not needed; a failing one stays for inspection.
    let _ = std::fs::remove_dir_all(&out);
}

/// One `mmr.log` access line: `r`/`w`, the address and the value (`r 20055040/4=800`).
fn access(line: &str) -> Option<(bool, u32, u64)> {
    let (op, rest) = line.split_once(' ')?;
    let (addr, value) = rest.split_once('=')?;
    let addr = u32::from_str_radix(addr.split_once('/')?.0, 16).ok()?;
    let value = u64::from_str_radix(value.trim_end(), 16).ok()?;
    match op {
        "r" => Some((false, addr, value)),
        "w" => Some((true, addr, value)),
        _ => None,
    }
}

/// Whether an `L1DM_DCTL` or `L1IM_ICTL` access of ours differs from the reference's only in bit 0
/// being set, which the register reads as 1 and the reference as 0 (the module doc).
fn l1_ctl_derived(addr: u32, reference: u64, ours: u64) -> bool {
    const ICTL: u32 = 0x1fc0_1004;
    const DCTL: u32 = 0x1fc0_0004;
    matches!(addr, ICTL | DCTL) && reference & 1 == 0 && ours == reference | 1
}

/// Writes our `mmr.log` with each `STAT` read that `spi_fifo_derived` derives from the
/// reference's same line, and each access that `l1_ctl_derived` does, written as the reference's
/// line, up to the first difference neither derives (the module doc); returns how many of each
/// were written so. SPI0's answer latch is
/// followed through the reference's own accesses, as the replay follows it.
fn derive(
    reference: impl BufRead,
    ours: impl BufRead,
    mut out: impl Write,
) -> std::io::Result<(usize, usize)> {
    let mut ctl = 0;
    let (mut n, mut waiting, mut deriving) = (0, false, true);
    let mut reference = reference.lines();
    for line in ours.lines() {
        let line = line?;
        let r = reference.next().transpose()?;
        let mut text: &str = &line;
        if deriving {
            match r.as_deref().map(|r| (r, access(r), access(&line))) {
                Some((r, _, _)) if r == line => {}
                Some((r, Some((false, ra, rv)), Some((false, oa, ov))))
                    if ra == oa
                        && r.split('=').next() == line.split('=').next()
                        && spi_fifo_derived(ra, rv, ov, waiting) =>
                {
                    text = r;
                    n += 1;
                }
                Some((r, Some((rw, ra, rv)), Some((ow, oa, ov))))
                    if rw == ow
                        && ra == oa
                        && r.split('=').next() == line.split('=').next()
                        && l1_ctl_derived(ra, rv, ov) =>
                {
                    text = r;
                    ctl += 1;
                }
                _ => deriving = false,
            }
            if let Some((w, a, _)) = r.as_deref().and_then(access) {
                waiting = spi0_waiting_after(waiting, w, a);
            }
        }
        writeln!(out, "{text}")?;
    }
    out.flush()?;
    Ok((n, ctl))
}

/// The rule's application: derived reads are written as the reference's, the SPI0 latch
/// follows the reference, and after the first underived difference nothing is touched.
#[test]
fn derive_spi_fifo_stops_at_the_first_real_difference() {
    use devices::{spi0, spi2};
    let (s0, t0, f0, s2) = (spi0::STAT, spi0::TFIFO, spi0::RFIFO, spi2::STAT);
    let reference = format!(
        "r {s0:08x}/4=800\nw {t0:08x}/4=3\nr {s0:08x}/4=800\nr {f0:08x}/4=ff\nr {s0:08x}/4=800\nr {s2:08x}/4=40c00\nx model line\nr {s0:08x}/4=800\nr {s0:08x}/4=800\n"
    );
    let ours = format!(
        "r {s0:08x}/4=400800\nw {t0:08x}/4=3\nr {s0:08x}/4=1800\nr {f0:08x}/4=ff\nr {s0:08x}/4=400800\nr {s2:08x}/4=440c00\nx model line\nr {s0:08x}/4=1800\nr {s0:08x}/4=400800\n"
    );
    let mut out = Vec::new();
    let (n, _) = derive(reference.as_bytes(), ours.as_bytes(), &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    let refs: Vec<&str> = reference.lines().collect();
    // RFE with nothing waiting, RFS 1 after the TFIFO write, RFE again after RFIFO, SPI2's RFE
    assert_eq!(n, 4, "{out}");
    assert_eq!(lines[..7], refs[..7]);
    // RFS 1 with nothing waiting is not derived; it stays, and so does everything after it
    assert_eq!(lines[7], format!("r {s0:08x}/4=1800"));
    assert_eq!(lines[8], format!("r {s0:08x}/4=400800"));
    // a reference that is shorter leaves ours as it is
    let mut out = Vec::new();
    assert_eq!(
        derive("".as_bytes(), ours.as_bytes(), &mut out).unwrap(),
        (0, 0)
    );
    assert_eq!(String::from_utf8(out).unwrap(), ours);
}

/// The L1 control rule takes bit 0 of those two registers and nothing else: another register,
/// another bit, or a reference with the bit set stops it.
#[test]
fn derive_takes_only_bit_0_of_the_l1_control_registers() {
    let run = |reference: &str, ours: &str| {
        let mut out = Vec::new();
        let n = derive(reference.as_bytes(), ours.as_bytes(), &mut out).unwrap();
        (n.1, String::from_utf8(out).unwrap())
    };
    let reference = "r 1fc01004/4=0\nw 1fc01004/4=0\nr 1fc00004/4=206\nw 1fc00004/4=10206\n";
    let ours = "r 1fc01004/4=1\nw 1fc01004/4=1\nr 1fc00004/4=207\nw 1fc00004/4=10207\n";
    assert_eq!(run(reference, ours), (4, reference.to_string()));
    for (r, o) in [
        ("r 1fc00008/4=0\n", "r 1fc00008/4=1\n"),
        ("r 1fc00004/4=0\n", "r 1fc00004/4=3\n"),
        ("r 1fc00004/4=1\n", "r 1fc00004/4=0\n"),
        ("r 1fc00004/4=0\n", "w 1fc00004/4=1\n"),
    ] {
        assert_eq!(run(r, o), (0, o.to_string()));
    }
}

/// Each tier that can run the scenario runs it; a tier without the step controller is a
/// skip, and `emu-xy run` must say so rather than run (checked against `execute`).
fn scenario(var: &str, dflt: &str, patches: Option<&str>) {
    let Some(root) = ref_root() else {
        return;
    };
    let Some(reference) = reference(&root, var, dflt) else {
        return;
    };
    for tier in TIERS {
        if !has_step_controller(build_core(tier).as_mut()) {
            let out = std::env::temp_dir().join(format!(
                "emu-xy-golden-skip-{}-{var}-{}",
                std::process::id(),
                tier.name()
            ));
            std::fs::create_dir_all(&out).unwrap();
            let board = board_file(&root, &reference, tier, &out);
            let e = execute(&RunArgs {
                board,
                out: Some(out.join("run")),
                ..RunArgs::default()
            })
            .unwrap_err();
            assert_eq!(e, missing_step_controller(tier));
            assert!(!out.join("run").exists(), "nothing is written");
            eprintln!(
                "SKIPPED: {} on cpu-bf ({}): core lacks step controller",
                reference.display(),
                tier.name()
            );
            continue;
        }
        compare(&root, &reference, tier, patches);
    }
}

#[test]
fn hold_ui3_orig_matches_refboot() {
    // The regenerated reference run (reference b6a764d); the older `hold_ui3/orig` run is stale.
    scenario("M1_HOLD_REF", "work/emu-ref/hold_ui3_orig", None);
}

#[test]
fn boot_real5_spliced_matches_refboot() {
    scenario(
        "M1_BOOT_REF",
        "work/splice/runs/boot_real5/spliced",
        Some("work/splice/all3/patches.json"),
    );
}
