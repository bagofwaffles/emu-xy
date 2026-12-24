//! The model against what a unit's boot ROM returned (`unit_results.tsv`; how it was measured:
//! `docs/rom.md`, "Measured on a unit"). Every row is compared, bit for bit where the model is
//! exact and within a bound of units in the last place for the libm entries, whose rows that
//! differ are also counted: a change of the model that moves either number fails here.

mod common;

use common::*;
use cpu_api::{Bus, Regs, Width};
use rom::routines::ASTAT_CC;
use rom::{Outcome, RomModel};
use std::collections::BTreeMap;

const ROWS: &str = include_str!("unit_results.tsv");

/// Where a routine that takes a pointer finds its cell here.
const CELL: u32 = 0x1180_0020;

/// A row's inputs and results.
type Row = (Vec<u32>, Vec<u32>);

/// Which registers a row's inputs and results are.
#[derive(Clone, Copy, Debug)]
enum Abi {
    /// The inputs in R0.., the results in R0..
    Regs,
    /// Two inputs in R0 and R1, the answer in `ASTAT.CC`.
    Cc,
    /// The input in R0, the cell's address in R1; the results are R0 and the cell.
    CellInR1,
    /// The inputs are the cell R0 points at, then R1; the results are R0 and the cell.
    CellInR0,
}

/// How far the model is from the unit.
#[derive(Clone, Copy, Debug)]
enum Class {
    /// The same bits in every row.
    Exact,
    /// The worst distance in units in the last place, and how many rows differ at all.
    Ulp(u32, usize),
}

use Abi::{Cc, CellInR0, CellInR1, Regs as InRegs};
use Class::{Exact, Ulp};

/// (routine, name in the model's table, registers, distance, rows).
const TABLE: &[(u32, &str, Abi, Class, usize)] = &[
    (0x0401_0d54, "rom_asinf", InRegs, Ulp(2, 22), 45),
    (0x0401_1354, "rom_atan2f", InRegs, Ulp(1, 16), 45),
    (0x0401_1830, "rom_atanf", InRegs, Ulp(1, 17), 45),
    (0x0401_5188, "rom_cosf", InRegs, Ulp(1, 16), 56),
    (0x0401_6a40, "rom_expf", InRegs, Ulp(1, 7), 48),
    (0x0401_75a4, "rom_floorf", InRegs, Exact, 10),
    (0x0401_7760, "rom_fmodf", InRegs, Ulp(1, 1), 20),
    (0x0401_7868, "rom_frexpf", CellInR1, Exact, 14),
    (0x0401_a450, "rom_log10f", InRegs, Ulp(2, 21), 50),
    (0x0401_a76c, "rom_logf", InRegs, Ulp(2, 16), 120),
    (0x0401_adec, "rom_modff", CellInR1, Exact, 14),
    (0x0401_cfb8, "rom_sinf", InRegs, Ulp(1, 11), 56),
    (0x0401_d7e0, "rom_sqrtf", InRegs, Ulp(1, 77), 294),
    (0x0401_dc0c, "rom_tanf", InRegs, Ulp(3, 23), 44),
    (0x0402_04ec, "rom_fn_040204ec", InRegs, Exact, 57),
    (0x0402_058c, "rom_i32_div", InRegs, Exact, 68),
    (0x0402_0610, "rom_u32_div", InRegs, Exact, 68),
    (0x0402_0860, "rom_i32_recip", InRegs, Exact, 10),
    (0x0402_0920, "rom_fn_04020920", InRegs, Exact, 16),
    (0x0402_0a70, "rom_i32_divmod", InRegs, Exact, 68),
    (0x0402_0b22, "rom_i64_div", InRegs, Exact, 133),
    (0x0402_0b84, "rom_u32_divmod", InRegs, Exact, 68),
    (0x0402_0c02, "rom_u64_div", InRegs, Exact, 146),
    (0x0402_0f84, "rom_f32_to_f64", InRegs, Exact, 63),
    (0x0402_0fd8, "rom_f32_to_i32", InRegs, Exact, 63),
    (0x0402_101c, "rom_f32_to_u32", InRegs, Exact, 63),
    (0x0402_12cc, "rom_f32_to_fr32", InRegs, Exact, 63),
    (0x0402_1310, "rom_f32_to_fr16", InRegs, Exact, 63),
    (0x0402_173c, "rom_u64_to_f32", InRegs, Exact, 14),
    (0x0402_17d0, "rom_f32_cmp_040217d0", Cc, Exact, 379),
    (0x0402_17fc, "rom_f32_cmp_040217fc", Cc, Exact, 379),
    (0x0402_1854, "rom_i32_to_f32", InRegs, Exact, 19),
    (0x0402_18a0, "rom_u32_to_f32", InRegs, Exact, 19),
    (0x0402_18e0, "rom_f32_sub", InRegs, Exact, 479),
    (0x0402_18e2, "rom_f32_add", InRegs, Exact, 479),
    (0x0402_19e4, "rom_f32_div", InRegs, Exact, 479),
    (0x0402_1ac0, "rom_f32_mul", InRegs, Exact, 479),
    (0x0402_2340, "rom_i64_shl", InRegs, Exact, 57),
    (0x0402_24a2, "rom_fn64_040224a2", InRegs, Exact, 16),
    (0x0402_279c, "rom_i32_mod", InRegs, Exact, 68),
    (0x0402_287c, "rom_u32_mod", InRegs, Exact, 68),
    (0x0402_2e6c, "rom_fdtest", CellInR0, Exact, 24),
    (0x0402_3434, "rom_fdscale", CellInR0, Exact, 110),
    (0x0402_3564, "rom_fdnorm", CellInR0, Exact, 6),
];

/// Distance in units in the last place between two finite binary32 values.
fn ulps(a: u32, b: u32) -> u32 {
    let ord = |v: u32| {
        let m = i64::from(v & 0x7fff_ffff);
        if v >> 31 != 0 {
            -m
        } else {
            m
        }
    };
    (ord(a) - ord(b)).unsigned_abs() as u32
}

/// The model's results for one row, as many as the row has.
fn model(addr: u32, abi: Abi, inputs: &[u32], results: usize) -> Vec<u32> {
    let mut bus = bus_with(Vec::new(), 0x100, 0x1000).0;
    let mut regs = Regs::reset(addr);
    regs.rets = 0x11a0_0040;
    match abi {
        InRegs | Cc => regs.r[..inputs.len()].copy_from_slice(inputs),
        CellInR1 => {
            regs.r[0] = inputs[0];
            regs.r[1] = CELL;
        }
        CellInR0 => {
            regs.r[0] = CELL;
            if let Some(&n) = inputs.get(1) {
                regs.r[1] = n;
            }
            bus.write(CELL, Width::B4, u64::from(inputs[0])).unwrap();
        }
    }
    let o = RomModel::new().service_regs(&mut regs, &mut bus);
    assert_eq!(o, Outcome::Continue, "{addr:08x}");
    match abi {
        InRegs => regs.r[..results].to_vec(),
        Cc => vec![u32::from(regs.astat & ASTAT_CC != 0)],
        CellInR0 | CellInR1 => vec![regs.r[0], bus.read(CELL, Width::B4).unwrap() as u32],
    }
}

fn words(field: &str) -> Vec<u32> {
    field
        .split(' ')
        .map(|w| u32::from_str_radix(w, 16).expect("a hex word"))
        .collect()
}

#[test]
fn the_model_returns_what_the_unit_returned() {
    let mut rows: BTreeMap<u32, Vec<Row>> = BTreeMap::new();
    for line in ROWS.lines().filter(|l| !l.starts_with('#')) {
        let f: Vec<&str> = line.split('\t').collect();
        let [addr, inputs, results] = f[..] else {
            panic!("a row has three fields: {line}");
        };
        rows.entry(u32::from_str_radix(addr, 16).unwrap())
            .or_default()
            .push((words(inputs), words(results)));
    }
    let mut wrong = Vec::new();
    for &(addr, name, abi, class, n) in TABLE {
        assert_eq!(rom::routines::find(addr).map(|r| r.name), Some(name));
        let rows = rows.remove(&addr).unwrap_or_default();
        assert_eq!(rows.len(), n, "{name}: rows");
        let (mut worst, mut differ) = (0, 0);
        for (inputs, unit) in &rows {
            let ours = model(addr, abi, inputs, unit.len());
            if ours == *unit {
                continue;
            }
            differ += 1;
            match class {
                Exact => wrong.push(format!(
                    "{name} {inputs:x?}: unit {unit:x?}, model {ours:x?}"
                )),
                Ulp(..) => worst = worst.max(ulps(ours[0], unit[0])),
            }
        }
        if let Ulp(w, d) = class {
            if (worst, differ) != (w, d) {
                wrong.push(format!(
                    "{name}: {differ} rows differ by up to {worst} ulp, not {d} by up to {w}"
                ));
            }
        }
    }
    assert!(rows.is_empty(), "routines without a line in TABLE");
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}
