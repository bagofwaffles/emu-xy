//! Each kind of suggestion on a small program whose right answer is known: a few instructions
//! driven through the timing model, with the caches on.

use board::names::SymKind::{Data, Func};
use cpu_api::regs::Regs;
use cpu_bf::decode::{decode, Insn};
use cpu_bf::interp::cplb::Mmu;
use cpu_bf::timing::waits::Assume;
use cpu_bf::timing::Outcome;

use super::analyse::{advise, pools, Advice, Pool};
use super::map::tests::{section, sym};
use super::*;

const TEXT: u32 = 0x8d00_0000;
const BSS: u32 = 0x8d10_0000;
/// `_loop`, in L1 code, so that a test of data waits for data alone.
const LOOP: u32 = 0x11a0_0000;

// r0 = [p0];   r1 = r0 + r0;   nop;
const LOAD: [u8; 2] = [0x00, 0x91];
const USE: [u8; 2] = [0x40, 0x50];
const NOP: [u8; 2] = [0x00, 0x00];

struct Run {
    map: Map,
    t: TimingModel,
    mmu: Mmu,
    dma: Vec<(u32, u32)>,
}

fn ins(b: &[u8]) -> Insn {
    decode(b).unwrap()
}

fn cached() -> Mmu {
    let mut mmu = Mmu::default();
    mmu.dctl = 2 | (1 << 2); // block A as cache
    mmu.ictl = 2 | (1 << 2);
    mmu.dcplb_dflt = 1; // everything cacheable
    mmu.icplb_dflt = 1;
    mmu
}

/// An image with 1 KB of `.l1.text` (`_loop`, `_unused`), `_far` and `_again` in DDR2, and data
/// in DDR2 of which each test uses its own.
fn map(l1_text: u32, l1_bss: u32) -> Map {
    let mut s = vec![
        section(".l1.text", LOOP, l1_text, true),
        section(".text", TEXT, 0x4000, true),
        section(".bss", BSS, 0x8_0000, false),
    ];
    // Block A's lower half (the upper is cache), all of B and the scratch memory.
    if l1_bss > 0 {
        s.push(section(".l1.bss", 0x1180_0000, l1_bss, false));
        s.push(section(".l1b.bss", 0x1190_0000, 0x8000, false));
        s.push(section(".l1s.bss", 0x11b0_0000, 0x2000, false));
    }
    Map::from_elf(
        s,
        &[
            sym("_loop", LOOP, 0x100, Func),
            sym("_unused", LOOP + 0x100, l1_text - 0x100, Func),
            sym("_far", TEXT, 0x200, Func),
            sym("_again", TEXT + 0x2000, 0x200, Func),
            sym("_table", BSS, 0x400, Data),
            sym("_big", BSS + 0x1_0000, 0x1_0000, Data),
            sym("_twin", BSS + 0x2_0000, 0x400, Data),
        ],
    )
}

impl Run {
    fn new(map: Map) -> Run {
        Run::assuming(map, &[])
    }

    fn assuming(map: Map, what: &[&str]) -> Run {
        let mut t = TimingModel::default();
        t.record_waits(map.spans.clone());
        let ranges: Vec<_> = what
            .iter()
            .map(|s| parse_assume(&map, s).unwrap())
            .map(|x| (x.start, x.end, x.to.place()))
            .collect();
        if !ranges.is_empty() {
            let (l2, data, code) = likes(&map);
            t.assume(Some(Assume::new(&ranges, l2, data, code).unwrap()));
        }
        Run {
            map,
            t,
            mmu: cached(),
            dma: Vec::new(),
        }
    }

    fn one(&mut self, pc: u32, code: &[u8], read: Option<u32>) {
        let (i, regs) = (ins(code), Regs::reset(pc));
        self.t.pre(pc, &i, &regs, &self.mmu);
        if let Some(a) = read {
            self.t.note_access(a, 4, false);
        }
        self.t.post(pc, &i, Outcome::Fall, &regs, &self.mmu);
    }

    /// Read a word at `a` and use it at once, from `_loop`.
    fn read(&mut self, a: u32) {
        self.one(LOOP, &LOAD, Some(a));
        self.one(LOOP + 2, &USE, None);
    }

    /// Run `bytes` of code from `pc` on.
    fn code(&mut self, pc: u32, bytes: u32) {
        for k in 0..bytes / 2 {
            self.one(pc + 2 * k, &NOP, None);
        }
    }

    fn core(&self) -> CoreRun {
        let cycles = self.t.stats().cycles;
        let c = collect(
            "master",
            &self.t,
            cycles,
            CacheSetup::of(&self.mmu),
            true,
            self.dma.clone(),
        )
        .unwrap();
        assert_eq!(c.waited, c.model_waited, "the waits add up");
        c
    }

    fn advice(&self) -> (Vec<CoreRun>, Vec<Pool>, Advice) {
        let runs = vec![self.core()];
        let p = pools(&self.map, &runs);
        let a = advise(&self.map, &runs, &p);
        (runs, p, a)
    }

    fn id(&self, name: &str) -> u32 {
        self.map.things.iter().position(|t| t.name == name).unwrap() as u32
    }
}

/// `f` as it is and with `what` assumed: the cycles that saves.
fn saved(map: Map, what: &[&str], f: &dyn Fn(&mut Run)) -> u64 {
    let mut a = Run::new(map.clone());
    f(&mut a);
    let mut b = Run::assuming(map, what);
    f(&mut b);
    b.core();
    a.t.stats().cycles - b.t.stats().cycles
}

/// Every line of `_table`, once.
fn walk_table(r: &mut Run) {
    for k in 0..32 {
        r.read(BSS + k * 32);
    }
}

#[test]
fn data_that_is_waited_for_goes_to_l1() {
    let mut r = Run::new(map(0x400, 0));
    walk_table(&mut r);
    let (runs, _, a) = r.advice();
    assert_eq!(a.moves.len(), 1, "{a:?}");
    let m = &a.moves[0];
    assert_eq!((m.id, m.to, m.bytes), (r.id("_table"), Mem::L1Data, 0x400));
    assert_eq!(m.gain(), runs[0].waited);
    assert!(a.swaps.is_empty() && a.held.is_empty());
    assert_eq!(
        saved(map(0x400, 0), &["_table=l1"], &walk_table),
        m.gain(),
        "the estimate, had it been there"
    );
}

#[test]
fn data_goes_to_l2_when_l1_is_full() {
    let mut r = Run::new(map(0x400, 0x4000));
    walk_table(&mut r);
    // The three L1 sections are in use, so nothing can leave them.
    for a in [0x1180_0000, 0x1190_0000, 0x11b0_0000] {
        r.read(a);
    }
    let (runs, p, a) = r.advice();
    for name in ["L1 data A", "L1 data B", "L1 scratch"] {
        let p = p.iter().find(|p| p.name == name).unwrap();
        assert_eq!(p.free_bytes(), 0, "{name}");
    }
    assert_eq!((a.moves.len(), a.swaps.len()), (1, 0), "{a:?}");
    let m = &a.moves[0];
    assert_eq!((m.id, m.to), (r.id("_table"), Mem::L2));
    assert!(0 < m.gain() && m.gain() < runs[0].waited);
    let won = saved(map(0x400, 0x4000), &["_table=l2"], &walk_table);
    assert!(won.abs_diff(m.gain()) * 20 <= won, "{won}, {}", m.gain());
}

/// `_far` and then code far enough away to push it out, a few times.
fn far_code(r: &mut Run) {
    for _ in 0..4 {
        r.code(TEXT, 0x200);
        r.code(TEXT + 0x1000, 0x1000);
        r.code(TEXT + 0x3000, 0x1000);
    }
}

#[test]
fn code_goes_to_free_l1() {
    let mut r = Run::new(map(0x400, 0));
    far_code(&mut r);
    let (_, p, a) = r.advice();
    assert_eq!(p[0].cache, 16 * 1024, "the instruction cache is not free");
    assert_eq!(p[0].free, [(LOOP + 0x400, LOOP + 0xc000)]);
    let m = a.moves.iter().find(|m| m.id == r.id("_far")).unwrap();
    assert_eq!((m.to, m.bytes), (Mem::L1Code, 0x200));
    let won = saved(map(0x400, 0), &["_far=l1"], &far_code);
    assert!(won.abs_diff(m.gain()) * 20 <= won, "{won}, {}", m.gain());
}

#[test]
fn unused_code_makes_room_in_a_full_l1() {
    let mut r = Run::new(map(0xc000, 0));
    far_code(&mut r);
    let (_, p, a) = r.advice();
    assert_eq!(p[0].free_bytes(), 0);
    let unused = r.id("_unused");
    assert_eq!(a.idle[0].0, unused);
    let m = a.swaps.iter().find(|m| m.id == r.id("_far")).unwrap();
    assert_eq!(m.out, [(unused, vec![0])]);
    // One that runs all the time stays, and L2 is what is left.
    r.code(LOOP, 0xc000);
    let (_, _, a) = r.advice();
    assert!(a.idle.is_empty() && a.swaps.is_empty(), "{a:?}");
    assert!(a.moves.iter().all(|m| m.to == Mem::L2));
}

#[test]
fn long_calls_are_taken_off_what_moved_code_saves() {
    // `_far` calls `_again` once a pass: from L1 that call loads the address first.
    let calls = |r: &mut Run, n: u32| {
        for _ in 0..4 {
            r.code(TEXT, 0x200);
            for _ in 0..n {
                let call = ins(&[0xff, 0xe3, 0xfb, 0xff]);
                let (pc, regs) = (TEXT + 0x100, Regs::reset(TEXT));
                r.t.pre(pc, &call, &regs, &r.mmu);
                r.t.post(pc, &call, Outcome::Taken(TEXT + 0x2000), &regs, &r.mmu);
            }
            r.code(TEXT + 0x1000, 0x1000);
            r.code(TEXT + 0x3000, 0x1000);
        }
    };
    let far = |n| {
        let mut r = Run::new(map(0x400, 0));
        calls(&mut r, n);
        let (runs, _, a) = r.advice();
        let id = r.id("_far");
        let cost = runs[0].far_call * u64::from(n) * 4;
        // Two loads of half an address and what they hold up, at the least.
        assert!(runs[0].far_call >= 2);
        let gross = runs[0].object(id).saved_in_l1;
        (a, id, cost, gross)
    };
    let (a, id, cost, gross) = far(1);
    let m = a.moves.iter().find(|m| m.id == id).unwrap();
    assert_eq!((m.gain(), m.calls[0]), (gross - cost, cost));
    let (a, id, cost, gross) = far(2000);
    assert!(cost > gross);
    assert!(a.moves.iter().all(|m| m.id != id));
    assert!(a
        .held
        .iter()
        .any(|(m, why)| m.id == id && why.contains("calls")));
}

#[test]
fn what_a_dma_moves_is_held_back() {
    let mut r = Run::new(map(0x400, 0));
    walk_table(&mut r);
    r.dma = vec![(BSS + 0x3f0, BSS + 0x800)];
    let (_, _, a) = r.advice();
    assert!(a.moves.is_empty() && a.swaps.is_empty());
    assert_eq!(a.held.len(), 1);
    assert_eq!(a.held[0].0.id, r.id("_table"));
    assert!(a.held[0].1.contains("DMA"));
}

#[test]
fn code_read_as_data_is_held_back() {
    let mut r = Run::new(map(0x400, 0));
    far_code(&mut r);
    r.read(TEXT + 0x1f0);
    let (_, _, a) = r.advice();
    let far = r.id("_far");
    assert!(a.moves.iter().all(|m| m.id != far));
    assert!(a
        .held
        .iter()
        .any(|(m, why)| m.id == far && why.contains("as data")));
}

#[test]
fn what_is_larger_than_l1_is_said_to_be() {
    let mut r = Run::new(map(0x400, 0));
    // Uses 64 KB: more than L1 has beside the cache, so L2 it is.
    for k in 0..0x800 {
        r.read(BSS + 0x1_0000 + k * 32);
    }
    let (_, _, a) = r.advice();
    assert_eq!(a.moves.len(), 1);
    assert_eq!((a.moves[0].id, a.moves[0].to), (r.id("_big"), Mem::L2));
}

#[test]
fn things_that_push_each_other_out_are_paired() {
    let mut r = Run::new(map(0x400, 0));
    // Two ways of 8 KB: three lines a multiple of 8 KB apart cannot stay together.
    for _ in 0..50 {
        for a in [BSS, BSS + 0x2_0000, BSS + 0x1_0000] {
            r.read(a);
        }
    }
    let (runs, _, a) = r.advice();
    let (table, big, twin) = (r.id("_table"), r.id("_big"), r.id("_twin"));
    let pairs: Vec<_> = a.clashes.iter().map(|c| (c.a, c.b)).collect();
    for (x, y) in [(table, big), (table, twin), (big, twin)] {
        assert!(
            pairs.contains(&(x.min(y), x.max(y))) || pairs.len() < 3,
            "{pairs:?}"
        );
    }
    assert!(!pairs.is_empty());
    assert!(a.clashes.iter().all(|c| !c.code));
    let cycles: u64 = a.clashes.iter().flat_map(|c| &c.cycles).sum();
    assert!(cycles * 10 > runs[0].waited * 9);
    // The cache is far from full: with one of them elsewhere, the others stay.
    let three = |r: &mut Run| {
        for _ in 0..50 {
            for a in [BSS, BSS + 0x2_0000, BSS + 0x1_0000] {
                r.read(a);
            }
        }
    };
    let won = saved(map(0x400, 0), &["_twin=l1"], &three);
    assert!(won * 10 > runs[0].waited * 9, "{won}");
}

#[test]
fn wide_steps_through_an_array_are_seen() {
    let wide = |r: &mut Run| {
        for column in 0..16 {
            for row in 0..0x400 {
                r.read(BSS + 0x1_0000 + row * 64 + column * 4);
            }
        }
    };
    let in_order = |r: &mut Run| {
        for k in 0..0x4000 {
            r.read(BSS + 0x1_0000 + k * 4);
        }
    };
    let mut r = Run::new(map(0x400, 0));
    wide(&mut r);
    let (runs, _, a) = r.advice();
    assert_eq!(a.orders.len(), 1, "{:?}", a.orders);
    let o = &a.orders[0];
    assert_eq!((o.id, o.pc, o.step), (r.id("_big"), LOOP, 64));
    assert_eq!(o.lines, o.words, "one word of each line");
    // One word in eight: seven in eight of the lines, and of their waits, would go.
    assert_eq!(o.saves, o.waited - o.waited / 8);
    let mut r = Run::new(map(0x400, 0));
    in_order(&mut r);
    let (better, _, a) = r.advice();
    assert!(a.orders.is_empty(), "{:?}", a.orders);
    let won = runs[0].waited - better[0].waited;
    assert!(
        won * 100 >= o.saves * 90 && won * 100 <= o.saves * 110,
        "{won}, {}",
        o.saves
    );
}

#[test]
fn a_stack_in_no_section_is_not_free() {
    let mut r = Run::new(map(0x400, 0));
    walk_table(&mut r);
    r.read(0x1190_7ffc);
    r.dma = vec![(0x0800_0000, 0x0800_0100)];
    let (_, p, _) = r.advice();
    let pool = |name: &str| p.iter().find(|p| p.name == name).unwrap();
    assert_eq!(pool("L1 data A").free_bytes(), 0x4000, "beside the cache");
    assert_eq!(pool("L1 data B").free_bytes(), 0);
    assert_eq!(pool("L1 data B").unnamed, 0x8000);
    assert_eq!(pool("L2").free_bytes(), 0, "a DMA wrote there");
}

#[test]
fn a_move_must_pay() {
    let mut r = Run::new(map(0x400, 0));
    r.read(BSS);
    r.code(LOOP, 0x100);
    for _ in 0..2000 {
        r.code(LOOP, 0x100);
    }
    let (runs, _, a) = r.advice();
    assert!(runs[0].waited > 0);
    assert!(
        a.moves.is_empty() && a.swaps.is_empty() && a.held.is_empty(),
        "{a:?}"
    );
}

#[test]
fn the_report_reads_and_repeats() {
    let make = || {
        let mut r = Run::new(map(0xc000, 0));
        walk_table(&mut r);
        far_code(&mut r);
        let core = r.core();
        let w = Window {
            from_ns: 20_000_000,
            to_ns: 120_000_000,
            warm_up_ns: 10_000_000,
            cores: vec![core],
        };
        let p = pools(&r.map, &w.cores);
        let a = advise(&r.map, &w.cores, &p);
        let rep = print::Report {
            map: &r.map,
            elf: Some("app.elf".into()),
            window: &w,
            users: &w.cores,
            pools: &p,
            advice: &a,
            top: 5,
        };
        (print::text(&rep), print::tsv(&rep), w.cores[0].waited)
    };
    let (text, tsv, waited) = make();
    assert_eq!((text.clone(), tsv.clone(), waited), make());
    for part in [
        "100 ms of guest time from 20 ms, after 10 ms of warm-up",
        "_table to L1 data (from DDR2, 1024 B)",
        "Try: --assume _table=l1",
        "in the place of _unused",
        "L1 code      64 KB: cache 16 KB; .l1.text 48 KB; free none",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    // The table's lines add up to the core's total.
    let sum: u64 = tsv
        .lines()
        .filter(|l| l.starts_with("thing\t"))
        .map(|l| l.split('\t').nth(7).unwrap().parse::<u64>().unwrap())
        .sum();
    assert_eq!(sum, waited);
}

#[test]
fn assume_takes_names_and_ranges() {
    let m = map(0x400, 0);
    let to = |s: &str| parse_assume(&m, s).map(|a| (a.start, a.end, a.to));
    assert_eq!(to("_table=l1"), Ok((BSS, BSS + 0x400, Mem::L1Data)));
    assert_eq!(to("far=l1"), Ok((TEXT, TEXT + 0x200, Mem::L1Code)));
    assert_eq!(
        to("0x8d100000-0x8d100040=l2"),
        Ok((BSS, BSS + 0x40, Mem::L2))
    );
    assert!(to("_table").is_err());
    assert!(to("_table=l3").unwrap_err().contains("l1, l2 or ddr"));
    assert!(to("_nothing=l1").is_err());
}
