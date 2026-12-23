//! The memory report as text and as tab-separated values. Everything is sorted by numbers and
//! then by address, so one window always prints the same.

use std::fmt::Write as _;

use cpu_bf::timing::waits::{Miss, Wait};

use super::analyse::{why_missed, Advice, CoreRun, Move, Pool};
use super::map::{Kind, Map, Mem, Thing};
use super::{Assumed, Window};

/// What the text and the table are made of.
pub struct Report<'a> {
    pub map: &'a Map,
    pub elf: Option<String>,
    pub window: &'a Window,
    /// The cores that ran the program, which the pools and the advice are for.
    pub users: &'a [CoreRun],
    pub pools: &'a [Pool],
    pub advice: &'a Advice,
    pub top: usize,
}

fn reason(w: Wait) -> &'static str {
    match w {
        Wait::Fetch => "fetching code",
        Wait::Load => "for a value whose cache line was still on its way",
        Wait::Uncached => "for reads that do not go through the cache",
        Wait::Busy => "with too many cache lines on their way at once",
        Wait::Store => "with the write buffer full",
        Wait::Bank => "for two accesses in one cycle to one bank of L1",
        Wait::Split => "for accesses across an 8-byte boundary in L1",
        Wait::Dma => "for a DMA using the same bank of L1",
        Wait::Flush => "flushing cache lines",
    }
}

fn short(w: Wait) -> &'static str {
    match w {
        Wait::Fetch => "code",
        Wait::Load => "data",
        Wait::Uncached => "uncached",
        Wait::Busy => "queue",
        Wait::Store => "stores",
        Wait::Bank => "bank",
        Wait::Split => "split",
        Wait::Dma => "dma",
        Wait::Flush => "flush",
    }
}

fn key(w: Wait) -> &'static str {
    short(w)
}

fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "-".into();
    }
    // Two decimals from integers, so no rounding depends on the host.
    let x = (u128::from(part) * 10_000 + u128::from(whole) / 2) / u128::from(whole);
    format!("{}.{:02} %", x / 100, x % 100)
}

/// A number with a space every three digits.
fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (k, c) in s.chars().enumerate() {
        if k > 0 && (s.len() - k).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn size(bytes: u32) -> String {
    match bytes {
        0..=9999 => format!("{bytes} B"),
        _ if bytes < 10 << 20 => format!("{} KB", bytes.div_ceil(1024)),
        _ => format!("{} MB", bytes.div_ceil(1 << 20)),
    }
}

fn ms(ns: u64) -> String {
    let us = (ns + 500) / 1000;
    if us.is_multiple_of(1000) {
        format!("{} ms", us / 1000)
    } else {
        format!("{}.{:03} ms", us / 1000, us % 1000)
    }
}

/// The ids of `run` with what they waited, most first.
fn ranked(run: &CoreRun) -> Vec<(u32, u64)> {
    let mut v: Vec<_> = run
        .counts
        .objects
        .iter()
        .map(|(&id, o)| (id, o.waited()))
        .filter(|x| x.1 > 0)
        .collect();
    v.sort_by_key(|&(id, c)| (std::cmp::Reverse(c), id));
    v
}

/// Who waited for `id` most.
fn who(map: &Map, run: &CoreRun, id: u32) -> String {
    let mut v: Vec<_> = run
        .counts
        .pairs
        .iter()
        .filter(|(k, p)| k.1 == id && p.cycles > 0)
        .map(|(k, p)| (k.0, p.cycles))
        .collect();
    v.sort_by_key(|&(w, c)| (std::cmp::Reverse(c), w));
    let all: u64 = v.iter().map(|x| x.1).sum();
    let Some(&(w, c)) = v.first() else {
        return "-".into();
    };
    if v.len() == 1 {
        map.name(w).to_string()
    } else {
        format!(
            "{} ({}), {} more",
            map.name(w),
            percent(c, all),
            v.len() - 1
        )
    }
}

fn main_reason(o: &cpu_bf::timing::waits::ObjectStat) -> &'static str {
    let mut best = Wait::Fetch;
    for w in Wait::ALL {
        if o.waits[w as usize] > o.waits[best as usize] {
            best = w;
        }
    }
    short(best)
}

/// The savings of a move, a core each: `master 1.20 %, slave 3.40 %` of their busy cycles.
fn per_core(runs: &[CoreRun], cycles: &[u64]) -> String {
    let v: Vec<String> = runs
        .iter()
        .zip(cycles)
        .filter(|(_, &c)| c > 0)
        .map(|(r, &c)| format!("{} {} ({})", r.name, group(c), percent(c, r.busy)))
        .collect();
    if v.is_empty() {
        "nothing".into()
    } else {
        v.join(", ")
    }
}

/// How a move is written after `--assume`.
fn option(map: &Map, id: u32, to: Mem) -> String {
    let place = match to {
        Mem::L1Code | Mem::L1Data => "l1",
        Mem::L2 => "l2",
        _ => "ddr",
    };
    format!("--assume {}={place}", map.name(id))
}

fn options(map: &Map, m: &Move) -> String {
    let mut v = vec![option(map, m.id, m.to)];
    v.extend(m.out.iter().map(|(id, _)| option(map, *id, Mem::Ddr)));
    v.join(" ")
}

pub fn text(r: &Report) -> String {
    let mut s = String::new();
    let w = r.window;
    let _ = writeln!(
        s,
        "Memory report: {} of guest time from {}, after {} of warm-up",
        ms(w.to_ns - w.from_ns),
        ms(w.from_ns),
        ms(w.warm_up_ns)
    );
    let _ = writeln!(
        s,
        "Names, sizes and sections: {}",
        r.elf
            .as_deref()
            .unwrap_or("no ELF file, so a plain ranking and no suggestions ([names] elf or --elf)")
    );
    let _ = writeln!(
        s,
        "\nCycles are the cycles a core really stood still for memory in this window, charged to \
         the\nfunction or variable whose bytes it waited for. A cache miss the program does not \
         have to wait\nfor costs nothing here."
    );
    for run in &w.cores {
        core(&mut s, r, run);
    }
    if r.map.sized {
        fast_memory(&mut s, r);
        suggestions(&mut s, r);
    }
    trust(&mut s, r);
    s
}

fn core(s: &mut String, r: &Report, run: &CoreRun) {
    let _ = writeln!(
        s,
        "\n== {} ==\nBusy {} of the time. Of its {} busy cycles, {} ({}) were waits for memory:",
        run.name,
        percent(run.busy, run.window),
        group(run.busy),
        group(run.waited),
        percent(run.waited, run.busy),
    );
    if run.other_program {
        let _ = writeln!(
            s,
            "  This core holds another program than the ELF file: the names below are not its own."
        );
    }
    let mut why: Vec<_> = Wait::ALL.map(|w| (w, run.waited_by(w))).to_vec();
    why.retain(|x| x.1 > 0);
    why.sort_by_key(|x| (std::cmp::Reverse(x.1), x.0));
    for (k, c) in why {
        let _ = writeln!(
            s,
            "  {:>14}  {:>8}  {} ({})",
            group(c),
            percent(c, run.busy),
            reason(k),
            short(k)
        );
    }
    let all = ranked(run);
    let _ = writeln!(
        s,
        "\nWaited for (top {} of {}):\n  {:>12} {:>8}  {:<34} {:<8} {:>8} {:<8} {:>9} {:<15} who waited",
        r.top.min(all.len()),
        all.len(),
        "cycles",
        "of busy",
        "what",
        "in",
        "size",
        "wait",
        "misses",
        "missed for"
    );
    for &(id, c) in all.iter().take(r.top) {
        let o = run.object(id);
        let t = r.map.thing(id);
        let _ = writeln!(
            s,
            "  {:>12} {:>8}  {:<34} {:<8} {:>8} {:<8} {:>9} {:<15} {}",
            group(c),
            percent(c, run.busy),
            r.map.name(id),
            t.map_or("-", |t| t.mem.name()),
            t.map_or("-".into(), |t| size(t.size)),
            main_reason(&o),
            group(o.missed()),
            why_missed(&o),
            who(r.map, run, id)
        );
    }
    let rest: u64 = all.iter().skip(r.top).map(|x| x.1).sum();
    if rest > 0 {
        let _ = writeln!(
            s,
            "  {:>12} {:>8}  (the other {})",
            group(rest),
            percent(rest, run.busy),
            all.len() - r.top
        );
    }

    let mut by: std::collections::BTreeMap<u32, (u64, u32, u64)> = Default::default();
    for (&(w, what), p) in &run.counts.pairs {
        let e = by.entry(w).or_insert((0, what, 0));
        e.0 += p.cycles;
        if (p.cycles, std::cmp::Reverse(what)) > (e.2, std::cmp::Reverse(e.1)) {
            (e.1, e.2) = (what, p.cycles);
        }
    }
    let mut by: Vec<_> = by.into_iter().filter(|x| x.1 .0 > 0).collect();
    by.sort_by_key(|x| (std::cmp::Reverse(x.1 .0), x.0));
    let _ = writeln!(
        s,
        "\nWho waited (top {} of {}):\n  {:>12} {:>8} {:>10}  {:<34} mostly for",
        r.top.min(by.len()),
        by.len(),
        "cycles",
        "of busy",
        "of its own",
        "function"
    );
    for (id, (c, what, most)) in by.iter().take(r.top) {
        let own = run.object(*id).cycles;
        let what = if what == id {
            "its own code".to_string()
        } else {
            r.map.name(*what).to_string()
        };
        let _ = writeln!(
            s,
            "  {:>12} {:>8} {:>10}  {:<34} {} ({})",
            group(*c),
            percent(*c, run.busy),
            percent(*c, own),
            r.map.name(*id),
            what,
            percent(*most, *c)
        );
    }
}

fn fast_memory(s: &mut String, r: &Report) {
    let _ = writeln!(s, "\n== Fast memory ==");
    for p in r.pools {
        let mut parts = Vec::new();
        if p.cache > 0 {
            parts.push(format!("cache {}", size(p.cache)));
        }
        for (n, b) in &p.sections {
            parts.push(format!("{n} {}", size(*b)));
        }
        if p.unnamed > 0 {
            parts.push(format!("in use but in no section {}", size(p.unnamed)));
        }
        let free = if p.free.is_empty() {
            "none".to_string()
        } else {
            let v: Vec<String> = p
                .free
                .iter()
                .map(|(a, b)| format!("{a:#010x}-{b:#010x}"))
                .collect();
            format!("{} ({})", size(p.free_bytes()), v.join(", "))
        };
        parts.push(format!("free {free}"));
        let _ = writeln!(
            s,
            "  {:<11} {:>6}: {}",
            p.name,
            size(p.size),
            parts.join("; ")
        );
    }
    let _ = writeln!(
        s,
        "  Free means: not set up as cache (read from each core's cache control registers), in no \
         section\n  of the ELF file, and not touched by a core or a DMA since the warm-up began. \
         The linker script,\n  a bootloader or a stack that did not grow in this window may still \
         have a claim on it."
    );
    if r.users.len() > 1 {
        let _ = writeln!(
            s,
            "  Both cores ran this program, so what is moved is moved on both, each into its own \
             L1 and L2."
        );
    } else if let Some(u) = r.users.first() {
        let _ = writeln!(
            s,
            "  Only the {} ran this program, so this is about its memory.",
            u.name
        );
    }
    if !r.advice.idle.is_empty() {
        let _ = writeln!(
            s,
            "  Hardly used in this window, so candidates to give up their place (size, uses, cost \
             from DDR2):"
        );
        for (id, bytes, uses, cost) in r.advice.idle.iter().take(r.top) {
            let _ = writeln!(
                s,
                "    {:<34} {:<8} {:>8} {:>9}  {}",
                r.map.name(*id),
                r.map.thing(*id).map_or("-", |t| t.mem.name()),
                size(*bytes),
                group(*uses),
                per_core(r.users, cost)
            );
        }
    }
}

fn notes(r: &Report, m: &Move) -> Vec<String> {
    let mut v = Vec::new();
    let Some(t) = r.map.thing(m.id) else { return v };
    let loaded = t
        .section
        .and_then(|k| r.map.sections.get(k))
        .is_some_and(|s| s.loaded);
    match t.kind {
        Kind::Code => {
            v.push(if m.calls.iter().any(|&c| c > 0) {
                format!(
                    "longer calls already taken off: {}",
                    per_core(r.users, &m.calls)
                )
            } else {
                "calls to and from it need the long form".to_string()
            });
            if m.to == Mem::L2 {
                v.push("the most it can save, see the end".into());
            }
        }
        _ if loaded => {
            v.push("it has initial values, which something must copy there".into());
        }
        _ => {
            v.push("it starts as zeros: check that its new section is cleared".into());
        }
    }
    v
}

fn one_move(s: &mut String, r: &Report, n: usize, m: &Move) {
    let runs = r.users;
    let from = r.map.thing(m.id).map_or("-", |t| t.mem.name());
    let _ = writeln!(
        s,
        "  {n:>2}. {} to {} (from {from}, {}): saves about {}",
        r.map.name(m.id),
        m.to.name(),
        size(m.bytes),
        per_core(runs, &m.saves)
    );
    for (id, cost) in &m.out {
        let t = r.map.thing(*id);
        let what = r.map.name(*id);
        let bytes = size(t.map_or(0, |t| t.size));
        let _ = if cost.iter().all(|&c| c == 0) {
            writeln!(
                s,
                "      in the place of {what} ({bytes}), not used in this window"
            )
        } else {
            writeln!(
                s,
                "      in the place of {what} ({bytes}), which would cost about {} from DDR2",
                per_core(runs, cost)
            )
        };
    }
    let _ = writeln!(
        s,
        "      {} cycles per KB; {}. Try: {}",
        group(m.gain().saturating_sub(m.cost()) * 1024 / u64::from(m.bytes.max(1))),
        notes(r, m).join("; "),
        options(r.map, m)
    );
}

fn suggestions(s: &mut String, r: &Report) {
    let a = r.advice;
    let runs = r.users;
    let _ = writeln!(
        s,
        "\n== Suggestions ==\nEach estimate is the thing's own waits in this window that would be \
         gone, in cycles and as a\nshare of the core's busy cycles. Moves interact: a wait taken \
         away can uncover another one behind\nit, and what leaves the cache leaves room for \
         others, so the savings do not simply add up.\nA short call does \
         not reach from L1 or L2 to DDR2 or back: what longer calls cost is\ntaken off the code that \
         needs them. The options after \"Try\" price a move\nwithout making it: add \
         them to the same command."
    );
    if a.moves.is_empty()
        && a.swaps.is_empty()
        && a.held.is_empty()
        && a.clashes.is_empty()
        && a.orders.is_empty()
    {
        let _ = writeln!(s, "\nNothing here would win a thousandth of a core's time.");
        return;
    }
    let mut n = 0;
    let shown = |k: usize| k < r.top;
    if !a.moves.is_empty() {
        let _ = writeln!(
            s,
            "\nMoves that fit in what is free, most cycles per byte first:"
        );
        for (k, m) in a.moves.iter().enumerate() {
            n += 1;
            if shown(k) {
                one_move(s, r, n, m);
            }
        }
        more(s, a.moves.len(), r.top);
        let first: Vec<String> = a
            .moves
            .iter()
            .take(r.top)
            .map(|m| options(r.map, m))
            .collect();
        if first.len() > 1 {
            let _ = writeln!(s, "  All of these at once: {}", first.join(" "));
        }
    }
    if !a.swaps.is_empty() {
        let _ = writeln!(
            s,
            "\nSwaps: something hardly used in this window must leave first. Another workload may \
             need it more,\nand code that sets up the caches or runs before DDR2 works has to stay:"
        );
        for (k, m) in a.swaps.iter().enumerate() {
            n += 1;
            if shown(k) {
                one_move(s, r, n, m);
            }
        }
        more(s, a.swaps.len(), r.top);
    }
    if !a.clashes.is_empty() {
        let _ = writeln!(
            s,
            "\nPushing each other out of the cache, which has room for both (at most these cycles \
             to win):"
        );
        for (k, c) in a.clashes.iter().enumerate() {
            n += 1;
            if !shown(k) {
                continue;
            }
            let cache = if c.code { "instruction" } else { "data" };
            let misses: u64 = c.misses.iter().sum();
            if c.a == c.b {
                let _ = writeln!(
                    s,
                    "  {n:>2}. {} pushes itself out of the {cache} cache {} times: {}\n      Parts \
                     used together lie a multiple of the cache's set span apart; split or reorder \
                     it, or move\n      the busy part to L1.",
                    r.map.name(c.a),
                    group(misses),
                    per_core(runs, &c.cycles)
                );
            } else {
                let _ = writeln!(
                    s,
                    "  {n:>2}. {} and {} in the {cache} cache, {} times: {}\n      Move the \
                     smaller one to L1 or L2, or place them so they do not share cache sets \
                     (address bits 5-{}).",
                    r.map.name(c.a),
                    r.map.name(c.b),
                    group(misses),
                    per_core(runs, &c.cycles),
                    if c.code { 11 } else { 12 }
                );
            }
        }
        more(s, a.clashes.len(), r.top);
    }
    if !a.orders.is_empty() {
        let _ = writeln!(
            s,
            "\nRead in wide steps, so each 32-byte line brings mostly bytes nobody uses. Reading in \
             order, or\nkeeping what one loop reads side by side, would fetch fewer lines:"
        );
        for (k, o) in a.orders.iter().enumerate() {
            n += 1;
            if !shown(k) {
                continue;
            }
            let run = &runs[o.core];
            let _ = writeln!(
                s,
                "  {n:>2}. {} on the {}: {} of 32 bytes used per line; the load at {:#010x} in {} \
                 steps {} bytes\n      Side by side it would take {} as many lines and save about {} \
                 cycles ({}) of the {}\n      such loads waited. No --assume can check this one.",
                r.map.name(o.id),
                run.name,
                tenths(4 * o.words, o.lines),
                o.pc,
                r.map
                    .spans
                    .iter()
                    .find(|x| (x.start..x.end).contains(&o.pc))
                    .map_or("(elsewhere)", |x| r.map.name(x.id)),
                o.step,
                percent(o.words, 8 * o.lines),
                group(o.saves),
                percent(o.saves, run.busy),
                group(o.waited)
            );
        }
        more(s, a.orders.len(), r.top);
    }
    if !a.held.is_empty() {
        let _ = writeln!(s, "\nWould pay, but not suggested as it is:");
        for (m, why) in a.held.iter().take(r.top) {
            let _ = writeln!(
                s,
                "      {} ({}, {}) in {}: {}\n        {why}",
                r.map.name(m.id),
                r.map.thing(m.id).map_or("-", |t| t.mem.name()),
                size(m.bytes),
                m.to.name(),
                per_core(runs, &m.saves)
            );
            if m.calls.iter().any(|&c| c > 0) {
                let _ = writeln!(
                    s,
                    "        long calls would cost {}",
                    per_core(runs, &m.calls)
                );
            }
        }
        more(s, a.held.len(), r.top);
    }
}

fn more(s: &mut String, all: usize, top: usize) {
    if all > top {
        let _ = writeln!(s, "      ... and {} more (--top)", all - top);
    }
}

fn tenths(a: u64, b: u64) -> String {
    let x = (a * 10 + b / 2) / b.max(1);
    format!("{}.{}", x / 10, x % 10)
}

fn trust(s: &mut String, r: &Report) {
    let _ = writeln!(s, "\n== How far to trust this ==");
    let _ = writeln!(
        s,
        "  The waits come from emu-xy's timing model (docs/timing_model.md), whose costs were \
         mostly measured\n  on a unit. They add up to the model's own total for memory on both \
         cores."
    );
    let mut soft: std::collections::BTreeMap<&str, (&str, &str, Vec<String>)> = Default::default();
    for run in &r.window.cores {
        for u in run.rules.iter().filter(|u| !u.measured) {
            soft.entry(u.key)
                .or_insert((u.status, u.title, Vec::new()))
                .2
                .push(format!("{} {}", run.name, group(u.times)));
        }
    }
    if soft.is_empty() {
        let _ = writeln!(s, "  Every cost that applied here was measured on a unit.");
    } else {
        let _ = writeln!(s, "  These applied here and were not measured on a unit:");
        for (k, (status, title, times)) in soft {
            let _ = writeln!(
                s,
                "    {k}: {title}. Status: {status}{}; times: {}",
                if status == "unknown" {
                    ", so it costs nothing here"
                } else {
                    ""
                },
                times.join(", ")
            );
        }
    }
    let l2_code =
        |m: &Move| m.to == Mem::L2 && r.map.thing(m.id).is_some_and(|t| t.kind == Kind::Code);
    if r.advice.moves.iter().chain(&r.advice.swaps).any(l2_code) {
        let _ = writeln!(
            s,
            "  Code in L2: a jump to code that is not in the cache yet was never measured there and \
             costs nothing\n  here, so what code moved to L2 saves is the most it can."
        );
    }
    let _ = writeln!(
        s,
        "  A DMA slows DDR2 down here by its average traffic, not transfer by transfer, and its \
         accesses to\n  L1 hold up no core. One window is one workload: compare with another before moving \
         much.\n  In a real build everything behind a moved thing shifts too, and with it which lines share a \
         cache\n  set. That can win or lose more than a small move, so judge several moves together."
    );
}

/// The report as tab-separated lines, each named by its first field.
pub fn tsv(r: &Report) -> String {
    let mut s = String::from(
        "# emu-xy memory-report 1. Cycles are core cycles in the window.\n\
         # window\tfrom_ns\tto_ns\twarm_up_ns\n\
         # core\tcore\twindow_cycles\tbusy_cycles\tinstructions\twaited_cycles\n\
         # reason\tcore\treason\tcycles\n\
         # thing\tcore\tname\tkind\tmemory\taddress\tsize\twaited\tsaved_in_l1\tsaved_in_l2\t\
         reads\twrites\tfetches\tfirst_use\ttoo_small\tpushed_out\tflushed\tlines_out\twords_used\t\
         cost_in_ddr\tcycles_run\n\
         # pair\tcore\twho\twhat\twaited\tmisses\n\
         # memory\tname\tsize\tcache\tunnamed\tfree\n\
         # move\tkind (free|swap|held)\tname\tto\tbytes\tsaves (all cores)\tof that per core\t\
         long_calls_cost\tout\tout_cost\twhy_held\n\
         # clash\ta\tb\tcache\tmisses\tcycles\n\
         # order\tcore\tname\tpc\tstep\tlines\twords\twaited\tsaves\n\
         # rule\tcore\tkey\tstatus\ttimes\n",
    );
    let w = r.window;
    let _ = writeln!(s, "window\t{}\t{}\t{}", w.from_ns, w.to_ns, w.warm_up_ns);
    for run in &w.cores {
        let c = run.name;
        let _ = writeln!(
            s,
            "core\t{c}\t{}\t{}\t{}\t{}",
            run.window, run.busy, run.insns, run.waited
        );
        for k in Wait::ALL {
            let _ = writeln!(s, "reason\t{c}\t{}\t{}", key(k), run.waited_by(k));
        }
        let mut ids: Vec<u32> = run.counts.objects.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let o = run.object(id);
            let t = r.map.thing(id);
            let kind = match t.map(|t| t.kind) {
                Some(Kind::Code) => "code",
                Some(Kind::Data) => "data",
                _ => "unnamed",
            };
            let _ = writeln!(
                s,
                "thing\t{c}\t{}\t{kind}\t{}\t{:#010x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                r.map.name(id),
                t.map_or("-", |t| t.mem.name()),
                t.map_or(0, |t| t.addr),
                t.map_or(0, |t| t.size),
                o.waited(),
                o.saved_in_l1,
                run.saved_in_l2(&o),
                o.reads,
                o.writes,
                o.fetches,
                o.misses[Miss::First as usize],
                o.misses[Miss::Capacity as usize],
                o.misses[Miss::Conflict as usize],
                o.misses[Miss::Flushed as usize],
                o.lines_out,
                o.words_used,
                o.cost_in_ddr,
                o.cycles
            );
        }
        let mut pairs: Vec<_> = run.counts.pairs.iter().collect();
        pairs.sort_by_key(|x| (std::cmp::Reverse(x.1.cycles), *x.0));
        for (&(a, b), p) in pairs {
            let _ = writeln!(
                s,
                "pair\t{c}\t{}\t{}\t{}\t{}",
                r.map.name(a),
                r.map.name(b),
                p.cycles,
                p.misses
            );
        }
    }
    if r.map.sized {
        for p in r.pools {
            let _ = writeln!(
                s,
                "memory\t{}\t{}\t{}\t{}\t{}",
                p.name,
                p.size,
                p.cache,
                p.unnamed,
                p.free_bytes()
            );
        }
    }
    let a = r.advice;
    let mut put = |kind: &str, m: &Move, why: &str| {
        let out: Vec<&str> = m.out.iter().map(|o| r.map.name(o.0)).collect();
        let _ = writeln!(
            s,
            "move\t{kind}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{why}",
            r.map.name(m.id),
            m.to.name(),
            m.bytes,
            m.gain(),
            m.saves
                .iter()
                .zip(r.users)
                .map(|(c, u)| format!("{}={c}", u.name))
                .collect::<Vec<_>>()
                .join(","),
            m.calls.iter().sum::<u64>(),
            if out.is_empty() {
                "-".into()
            } else {
                out.join(",")
            },
            m.cost()
        );
    };
    for m in &a.moves {
        put("free", m, "-");
    }
    for m in &a.swaps {
        put("swap", m, "-");
    }
    for (m, why) in &a.held {
        put("held", m, why);
    }
    for c in &a.clashes {
        let _ = writeln!(
            s,
            "clash\t{}\t{}\t{}\t{}\t{}",
            r.map.name(c.a),
            r.map.name(c.b),
            if c.code { "code" } else { "data" },
            c.misses.iter().sum::<u64>(),
            c.cycles.iter().sum::<u64>()
        );
    }
    for o in &a.orders {
        let _ = writeln!(
            s,
            "order\t{}\t{}\t{:#010x}\t{}\t{}\t{}\t{}\t{}",
            w.cores[o.core].name,
            r.map.name(o.id),
            o.pc,
            o.step,
            o.lines,
            o.words,
            o.waited,
            o.saves
        );
    }
    for run in &w.cores {
        for u in &run.rules {
            let _ = writeln!(
                s,
                "rule\t{}\t{}\t{}\t{}",
                run.name, u.key, u.status, u.times
            );
        }
    }
    s
}

/// Two runs of one window: as it is, and with some things priced elsewhere.
pub struct Comparison<'a> {
    pub map: &'a Map,
    pub assumed: &'a [Assumed],
    pub pools: &'a [Pool],
    pub plain: &'a Window,
    pub tried: &'a Window,
}

impl Comparison<'_> {
    /// What the plain run said the moves would save on a core (negative: cost).
    fn estimate(&self, run: &CoreRun) -> i64 {
        let mut sum = 0;
        for x in self.assumed {
            for (id, t) in self.map.things.iter().enumerate() {
                if t.addr < x.start || t.addr + t.size > x.end || t.kind == Kind::Unnamed {
                    continue;
                }
                let o = run.object(id as u32);
                sum += match (t.mem, x.to) {
                    (Mem::Ddr | Mem::L2, Mem::L1Code | Mem::L1Data) => o.saved_in_l1 as i64,
                    (Mem::Ddr, Mem::L2) => run.saved_in_l2(&o) as i64,
                    (Mem::L1Code | Mem::L1Data | Mem::L2, Mem::Ddr) => -(o.cost_in_ddr as i64),
                    _ => 0,
                };
            }
        }
        sum
    }
}

fn signed(n: i64) -> String {
    let sign = if n < 0 { "-" } else { "" };
    format!("{sign}{}", group(n.unsigned_abs()))
}

fn share(n: i64, whole: u64) -> String {
    let sign = if n < 0 { "-" } else { "" };
    format!("{sign}{}", percent(n.unsigned_abs(), whole))
}

pub fn comparison(c: &Comparison) -> String {
    let mut s =
        String::from("== What if ==\nThe same window run twice, the second time priced as if");
    for x in c.assumed {
        let _ = write!(
            s,
            "\n  {} ({}) were in {}",
            x.what,
            size(x.end - x.start),
            x.to.name()
        );
    }
    let _ = writeln!(
        s,
        "\n\n  {:<8} {:>14} {:>14} {:>14} {:>9} {:>14} {:>16}",
        "core", "busy before", "busy after", "saved", "of busy", "estimate", "instructions"
    );
    for (p, t) in c.plain.cores.iter().zip(&c.tried.cores) {
        let saved = p.busy as i64 - t.busy as i64;
        let _ = writeln!(
            s,
            "  {:<8} {:>14} {:>14} {:>14} {:>9} {:>14} {:>16}",
            p.name,
            group(p.busy),
            group(t.busy),
            signed(saved),
            share(saved, p.busy),
            signed(c.estimate(p)),
            signed(t.insns as i64 - p.insns as i64)
        );
    }
    let _ = writeln!(
        s,
        "  \"estimate\" is what the first run alone would have said. \"instructions\" is how many \
         more the\n  second run executed: the program sees the time that passes, so it need not do \
         exactly the same work.\n  A program that waits in a loop instead of IDLE is always busy, \
         and shows no saving here."
    );
    // What a build would add: neither run made a call longer.
    let calls: Vec<u64> = c
        .plain
        .cores
        .iter()
        .map(|run| {
            let moved = |x: &&Assumed, t: &Thing| {
                t.kind == Kind::Code && t.addr >= x.start && t.addr + t.size <= x.end
            };
            let far = |(id, t): (usize, &Thing)| {
                let x = c.assumed.iter().find(|x| moved(x, t))?;
                Some(run.far_calls(c.map, id as u32, x.to) * run.far_call)
            };
            c.map.things.iter().enumerate().filter_map(far).sum()
        })
        .collect();
    if calls.iter().any(|&c| c > 0) {
        let _ = writeln!(
            s,
            "  Not in either run: in a build, calls between the moved code and code elsewhere need \
             the long\n  form, at most about {} more.",
            per_core(&c.plain.cores, &calls)
        );
    }
    // Do they fit?
    for mem in [Mem::L1Code, Mem::L1Data, Mem::L2] {
        let bytes: u32 = c
            .assumed
            .iter()
            .filter(|x| x.to == mem)
            .map(|x| (x.end - x.start).next_multiple_of(4))
            .sum();
        if bytes == 0 {
            continue;
        }
        let free: u32 = c
            .pools
            .iter()
            .filter(|p| p.mem == mem)
            .map(Pool::free_bytes)
            .sum();
        // What leaves it makes room.
        let left: u32 = c
            .assumed
            .iter()
            .filter(|x| x.to == Mem::Ddr && Mem::of(x.start) == mem)
            .map(|x| x.end - x.start)
            .sum();
        let free = free + left;
        let _ = writeln!(
            s,
            "  {}: {} wanted, {} free{}",
            mem.name(),
            size(bytes),
            size(free),
            if bytes > free && c.map.sized {
                ". It does not fit without giving something up"
            } else {
                ""
            }
        );
    }
    s
}

pub fn comparison_tsv(c: &Comparison) -> String {
    let mut s = String::from(
        "# assumed\twhat\tstart\tend\tmemory\n\
         # what_if\tcore\tbusy_before\tbusy_after\testimate\tinstructions_before\tinstructions_after\n",
    );
    for x in c.assumed {
        let _ = writeln!(
            s,
            "assumed\t{}\t{:#010x}\t{:#010x}\t{}",
            x.what,
            x.start,
            x.end,
            x.to.name()
        );
    }
    for (p, t) in c.plain.cores.iter().zip(&c.tried.cores) {
        let _ = writeln!(
            s,
            "what_if\t{}\t{}\t{}\t{}\t{}\t{}",
            p.name,
            p.busy,
            t.busy,
            c.estimate(p),
            p.insns,
            t.insns
        );
    }
    s
}
