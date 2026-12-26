//! The one-instruction multiply loop with its state in host registers: a dual or single 16-bit
//! MAC into the accumulators with one or two loads, the inner loop of a filter
//! (`docs/translator.md`, "Multiply loops held in registers").
//!
//! The specialised loop's pass (`E::block`) keeps the accumulators and the index registers in
//! `Regs`, so that each pass waits for the stores of the one before, and extracts, saturates
//! and sets flags that the next pass overwrites. Here a pass holds them in registers. It runs
//! only where it does what that pass would have done on its hot path alone: every line is
//! allowed and priced as at the entry, the budget covers the pass, no accumulator can leave
//! its 40 bits. Anything else stores the state and goes on at the ordinary pass, before any
//! effect or charge of the pass in question. The instruction stores nothing and calls nothing,
//! so the map and the budget are nobody else's meanwhile.

use super::*;

/// One load of the instruction.
struct Load {
    /// The pinned register it loads.
    dst: R,
    /// The host's load of its width and extension.
    op: Mem,
    ptr: Ptr,
}

/// A load's pointer.
#[derive(Clone, Copy)]
enum Ptr {
    /// A pinned register, and what it goes up by.
    Pinned(R, i32),
    /// Index register `n`, circular, modified by the `Regs` word at the offset or a constant.
    Dag(usize, Result<u32, i32>),
}

/// A loop [`E::held`] takes.
pub(super) struct Held {
    /// (unit, subtracts, the halves of the sources, the pinned register written if any).
    units: Vec<(usize, bool, u32, u32, Option<R>)>,
    src: [R; 2],
    loads: Vec<Load>,
}

/// A circular pointer in registers.
struct Ring {
    n: usize,
    /// The index.
    i: R,
    /// The modifier, sign-extended, or a constant.
    m: Result<R, i32>,
    /// 0 or, for a negative modifier, all ones (a register's only).
    neg: R,
    /// What the index must stay below (B + L), or for a negative modifier not go below (B).
    bound: R,
}

/// The host registers of a loop's state.
struct Hosts {
    /// The accumulators, by unit of the loop.
    accs: Vec<R>,
    /// The accumulators' bits that say a value did not fit 32 bits, or `ZR`: nothing is written.
    over: R,
    rings: Vec<Ring>,
    /// The address of each load.
    at: Vec<R>,
    /// The guest registers (every other one) whose pairs of host registers are used.
    lent: Vec<usize>,
}

fn r(n: u32) -> R {
    RMAP[n as usize]
}

impl Held {
    /// The block's loop, if it is one of these.
    pub(super) fn of(b: &BlockIn) -> Option<Held> {
        // The exact data-side pricing prices each access from the cache's state.
        if b.charge.is_some() && crate::translate::timed::EXACT_DATA {
            return None;
        }
        let ([Plan::Mac { word: w, kind: 1 }], Some(par)) = (b.plans, b.insns[0].par) else {
            return None;
        };
        let w = *w;
        if !mac16_ok(w, 1) {
            return None;
        }
        let bit = |n: u32| (w >> n) & 1;
        let dst = (w >> 6) & 7;
        let mut units = Vec::new();
        for (u, op, ha, hb, wr, d) in [
            (1, (w >> 16) & 3, bit(15), bit(14), bit(18), dst + 1),
            (0, (w >> 11) & 3, bit(10), bit(9), bit(13), dst),
        ] {
            match op {
                3 if wr == 0 => {}
                1 | 2 => units.push((u, op == 2, ha, hb, (wr != 0).then(|| r(d)))),
                _ => return None,
            }
        }
        let src = [r((w >> 3) & 7), r(w & 7)];
        let mut loads = Vec::new();
        for p in par.iter() {
            let (dst, op, addr) = match *p {
                Plan::Nop => continue,
                Plan::Load {
                    dst: Opnd::Reg(Loc::Off(o)),
                    addr,
                    width: width @ (2 | 4),
                    signed,
                } => {
                    let op = match (width, signed) {
                        (4, _) => Mem::LdrW,
                        (_, true) => Mem::Ldrsh,
                        _ => Mem::Ldrh,
                    };
                    (pinned(o)?, op, addr)
                }
                _ => return None,
            };
            let AddrPlan::Post(Loc::Off(o), post) = addr else {
                return None;
            };
            let index = |n: usize| (o == rgo(offset_of!(Regs, i), n)).then_some(n);
            let ptr = match post {
                Post::Plain(l, k) if loc_off(l) == Some(o) => Ptr::Pinned(pinned(o)?, k),
                Post::Dag(n, k) => Ptr::Dag(index(n)?, Err(k)),
                Post::DagReg(n, m) => {
                    let m = loc_off(m)?;
                    if pinned(m).is_some() {
                        return None;
                    }
                    Ptr::Dag(index(n)?, Ok(m))
                }
                _ => return None,
            };
            loads.push(Load { dst, op, ptr });
        }
        if units.is_empty() || !(1..=2).contains(&loads.len()) {
            return None;
        }
        let h = Held { units, src, loads };
        // Nothing but the loads' own destinations feeds the next pass: no register is written
        // twice, and what the multiply writes nobody reads.
        let mut w = h.written();
        w.sort_unstable();
        let twice = w.windows(2).any(|p| p[0] == p[1]);
        let read = h
            .units
            .iter()
            .filter_map(|u| u.4)
            .any(|d| h.src.contains(&d));
        let same_ring = matches!(
            (h.loads[0].ptr, h.loads.last()?.ptr),
            (Ptr::Dag(a, _), Ptr::Dag(b, _)) if a == b && h.loads.len() == 2
        );
        (!twice && !read && !same_ring).then_some(h)
    }

    /// Host registers for the state: scratch ones, then those of guest registers the loop does not
    /// touch, in pairs. x0, x1 and the two temporaries are the emitter's.
    fn assign(&self) -> Option<Hosts> {
        let mut used = self.written();
        used.extend(self.src);
        let mut pairs = (0..16).step_by(2).filter(|&k| {
            let free = |k: usize| !used.contains(&RMAP[k]);
            reg_off(k + 1) == reg_off(k) + 4 && free(k) && free(k + 1)
        });
        let mut lent: Vec<usize> = Vec::new();
        let mut spare: Vec<R> = vec![30, 3, 2];
        let mut get = || {
            if spare.is_empty() {
                let k = pairs.next()?;
                lent.push(k);
                spare.extend([RMAP[k + 1], RMAP[k]]);
            }
            spare.pop()
        };
        let mut accs = Vec::new();
        for _ in &self.units {
            accs.push(get()?);
        }
        let writes = self.units.iter().any(|u| u.4.is_some());
        let over = if writes { get()? } else { ZR };
        let (mut rings, mut at) = (Vec::new(), Vec::new());
        for l in &self.loads {
            at.push(match l.ptr {
                Ptr::Pinned(p, _) => p,
                Ptr::Dag(n, m) => {
                    let i = get()?;
                    let (m, neg) = match m {
                        Ok(_) => (Ok(get()?), get()?),
                        Err(k) => (Err(k), ZR),
                    };
                    let bound = get()?;
                    rings.push(Ring {
                        n,
                        i,
                        m,
                        neg,
                        bound,
                    });
                    i
                }
            });
        }
        Some(Hosts {
            accs,
            over,
            rings,
            at,
            lent,
        })
    }

    /// The pinned registers the instruction writes.
    fn written(&self) -> Vec<R> {
        let mut v: Vec<R> = self.units.iter().filter_map(|u| u.4).collect();
        for l in &self.loads {
            v.push(l.dst);
            if let Ptr::Pinned(p, _) = l.ptr {
                v.push(p);
            }
        }
        v
    }
}

/// The accumulators' bits (as signed numbers) a loop is entered with, and the passes it is
/// entered for: a pass adds at most 2^31, so 130 of them stay inside the 40 bits.
const ACC_BITS: u32 = 38;
const PASSES: std::ops::RangeInclusive<u32> = 3..=130;

impl E<'_> {
    /// The host address registers' map bytes, the second load's shifted by 8, in T0.
    fn held_bytes(&mut self, at: &[R]) {
        let shift = if self.b.charge.is_some() {
            map::LINE_SHIFT
        } else {
            map::PAGE_SHIFT
        };
        for (&p, t) in at.iter().zip([T0, T1]) {
            self.a.lsr_imm(false, t, p, shift);
            self.a.mem_reg(Mem::Ldrb, t, MAP, t);
        }
        if at.len() == 2 {
            self.a.logic_sh(false, 1, false, T0, T0, T1, Sh::Lsl, 8);
        }
    }

    /// The held form of the specialised loop of `h`, at the top of a pass with LC in [`LCREG`]:
    /// on at `out` with every pass run and LC 0, or through to what follows, the ordinary pass.
    pub(super) fn held(&mut self, h: &Held, out: Label) {
        let Some(Hosts {
            accs,
            over,
            rings,
            at,
            lent,
        }) = h.assign()
        else {
            return;
        };
        let writes = over != ZR;
        let (kinds, cost) = (0, 1);

        let ordinary = self.a.label();
        self.a.set_tag(cat::ENTRY);
        // The guard, with nothing changed yet: the passes left, the accumulators' size.
        let (lo, hi) = (*PASSES.start(), *PASSES.end());
        debug_assert!(hi - lo == 127);
        self.a.sub_imm(false, T0, LCREG, lo);
        self.a.lsr_imm(false, T0, T0, 7);
        self.a.cb(true, false, T0, ordinary);
        let acc = |u: usize| {
            off(if u == 0 {
                offset_of!(Regs, a0)
            } else {
                offset_of!(Regs, a1)
            })
        };
        for u in &h.units {
            self.a.mem_imm(Mem::LdrX, T0, REGS, acc(u.0));
            self.a.sbfx(true, T0, T0, 0, 40);
            self.a.sbfx(true, T1, T0, 0, ACC_BITS);
            self.a.sub(true, T0, T0, T1);
            self.a.cb(true, true, T0, ordinary);
        }
        // Each load's line: allowed, and priced or not. A pass costs the same while that holds.
        let mut first = Vec::new();
        for (l, t) in h.loads.iter().zip([0, 1]) {
            first.push(match l.ptr {
                Ptr::Pinned(p, _) => p,
                Ptr::Dag(n, _) => {
                    self.a
                        .mem_imm(Mem::LdrW, t, REGS, rgo(offset_of!(Regs, i), n));
                    t
                }
            });
        }
        self.held_bytes(&first);
        self.a.mov_w(kinds, T0);
        for k in 0..h.loads.len() as u32 {
            let bit = map::R.trailing_zeros() + 8 * k;
            self.a.tb(false, kinds, bit, ordinary);
        }
        self.a.mov_imm_x(cost, self.units(1) as u64);
        let hit = self.b.charge.map_or(0, |t| TICK * t.data_ticks[0] as i64);
        if hit != 0 {
            for k in 0..h.loads.len() as u32 {
                let skip = self.a.label();
                let bit = map::E.trailing_zeros() + 8 * k;
                self.a.tb(false, kinds, bit, skip);
                self.add_any(cost, cost, hit, T1);
                self.a.bind(skip);
            }
        }
        self.a.sub(true, T0, BUD, cost);
        self.a.tb(true, T0, 63, ordinary);

        // In: the state into registers.
        for &k in &lent {
            self.a
                .pair_w(false, RMAP[k], RMAP[k + 1], REGS, reg_off(k) as i32);
        }
        for (u, &x) in h.units.iter().zip(&accs) {
            self.a.mem_imm(Mem::LdrX, x, REGS, acc(u.0));
            self.a.sbfx(true, x, x, 0, 40);
        }
        if writes {
            self.a.mov_x(over, ZR);
        }
        for (g, m) in rings.iter().zip(h.loads.iter().filter_map(|l| match l.ptr {
            Ptr::Dag(_, m) => Some(m),
            Ptr::Pinned(..) => None,
        })) {
            let word = |f: usize| rgo(f, g.n);
            self.a
                .mem_imm(Mem::LdrW, g.i, REGS, word(offset_of!(Regs, i)));
            self.a
                .mem_imm(Mem::LdrW, g.bound, REGS, word(offset_of!(Regs, b)));
            let down = self.a.label();
            match (m, g.m) {
                (Ok(o), Ok(m)) => {
                    self.a.mem_imm(Mem::LdrW, m, REGS, o);
                    self.a.sxtw(m, m);
                    self.a.asr_imm(true, g.neg, m, 63);
                    self.a.tb(true, m, 63, down);
                }
                (Err(k), _) if k < 0 => self.a.b(down),
                _ => {}
            }
            self.a
                .mem_imm(Mem::LdrW, T0, REGS, word(offset_of!(Regs, l)));
            self.a.add(true, g.bound, g.bound, T0);
            // Not circular: a bound that is never met, rather than 0 taken off at each pass.
            self.a.cb(true, false, T0, down);
            self.a.mov_imm_x(g.bound, 1 << 62);
            self.a.bind(down);
        }

        // The pass.
        let body = self.a.label();
        let done = self.a.label();
        let leave = self.a.label();
        self.a.bind(body);
        self.a.set_tag(cat::OP);
        self.a.sub(true, BUD, BUD, cost);
        let mut had = [None; 2];
        for (u, &x) in h.units.iter().zip(&accs) {
            let &(_, sub, ha, hb, wr) = u;
            for (k, (t, half)) in [(T0, ha), (T1, hb)].into_iter().enumerate() {
                if had[k] != Some(half) {
                    self.a.sbfx(false, t, h.src[k], 16 * half, 16);
                    had[k] = Some(half);
                }
            }
            // The product goes to T0 only after its last use there.
            self.a.mull(true, T0, T0, T1);
            had[0] = None;
            self.a.addsub_sh(true, sub, false, x, x, T0, Sh::Lsl, 1);
            if wr.is_some() {
                // Bits above 30 stay clear while the value fits 32 bits.
                self.a.logic_sh(true, 2, false, T0, x, x, Sh::Asr, 63);
                self.a.orr(true, over, over, T0);
            }
        }
        self.a.set_tag(cat::ACCESS);
        for (l, &p) in h.loads.iter().zip(&at) {
            self.a.mem_uxtw(l.op, l.dst, ARENA, p);
        }
        for l in &h.loads {
            if let Ptr::Pinned(p, k) = l.ptr {
                self.a.add_k(false, p, p, i64::from(k));
            }
        }
        for g in &rings {
            let wrap = self.a.label();
            let back = self.a.label();
            match g.m {
                Ok(m) => {
                    self.a.add(true, T0, g.i, m);
                    self.a.sub(true, T1, T0, g.bound);
                    self.a.eor(true, T1, T1, g.neg);
                    self.a.tb(false, T1, 63, wrap);
                }
                Err(k) => {
                    self.a.add_k(true, T0, g.i, i64::from(k));
                    self.a.sub(true, T1, T0, g.bound);
                    self.a.tb(k < 0, T1, 63, wrap);
                }
            }
            self.a.bind(back);
            self.a.mov_w(g.i, T0);
            let was = self.a.cold(true);
            self.a.bind(wrap);
            self.a
                .mem_imm(Mem::LdrW, T1, REGS, rgo(offset_of!(Regs, l), g.n));
            match g.m {
                Ok(_) => {
                    let down = self.a.label();
                    self.a.tb(true, g.neg, 0, down);
                    self.a.sub(true, T0, T0, T1);
                    self.a.b(back);
                    self.a.bind(down);
                    self.a.add(true, T0, T0, T1);
                }
                Err(k) if k < 0 => self.a.add(true, T0, T0, T1),
                Err(_) => self.a.sub(true, T0, T0, T1),
            }
            self.a.b(back);
            self.a.cold(was);
        }
        self.a.set_tag(cat::LOOP);
        self.a.sub_imm(false, LCREG, LCREG, 1);
        self.a.cb(false, false, LCREG, done);
        // The next pass: the same kinds of line, and the budget for it.
        self.a.set_tag(cat::PROBE);
        self.held_bytes(&at);
        self.a.eor(false, T0, T0, kinds);
        const { assert!(map::R | map::E == 0x11) };
        self.a.logic_imm(false, 0, T0, T0, 0x1111_1111);
        self.a.cb(true, false, T0, leave);
        self.a.set_tag(cat::ACCOUNT);
        self.a.sub(true, T0, BUD, cost);
        self.a.tb(false, T0, 63, body);
        self.a.b(leave);

        let end = |e: &mut Self| {
            for (u, &x) in h.units.iter().zip(&accs) {
                e.a.ubfx(true, T0, x, 0, 40);
                e.a.mem_imm(Mem::StrX, T0, REGS, acc(u.0));
                let av = if u.0 == 0 { B_AV0 } else { B_AV1 };
                e.a.logic_imm(true, 0, AST, AST, !(1u64 << av));
            }
            for g in &rings {
                e.a.mem_imm(Mem::StrW, g.i, REGS, rgo(offset_of!(Regs, i), g.n));
            }
            if writes {
                e.held_results(h, &accs, over);
            }
            for &k in &lent {
                e.a.pair_w(true, RMAP[k], RMAP[k + 1], REGS, reg_off(k) as i32);
            }
        };
        self.a.set_tag(cat::ENTRY);
        self.a.bind(done);
        end(self);
        self.a.b(out);
        self.a.bind(leave);
        end(self);
        self.a.bind(ordinary);
    }

    /// The registers the multiply writes, and V and VS: the last pass's values, saturated to 32
    /// bits; VS as well if an earlier pass's were (`over`, clobbered).
    fn held_results(&mut self, h: &Held, accs: &[R], over: R) {
        let la = self.live[0] | FV;
        let sat = self.a.label();
        let back = self.a.label();
        self.a.lsr_imm(true, T0, over, 31);
        self.a.cb(true, true, T0, sat);
        for (u, &x) in h.units.iter().zip(accs) {
            if let Some(d) = u.4 {
                self.a.mov_w(d, x);
            }
        }
        self.v0_keep(la);
        self.a.bind(back);
        let was = self.a.cold(true);
        self.a.bind(sat);
        self.set_vs();
        self.a.mov_x(over, ZR);
        for (u, &x) in h.units.iter().zip(accs) {
            if let Some(d) = u.4 {
                let fits = self.a.label();
                self.a.mov_w(d, x);
                self.a.addsub_ext(true, false, T0, x, x, Ext::Sxtw, 0);
                self.a.cb(false, true, T0, fits);
                self.a.asr_imm(true, T0, x, 63);
                self.a.logic_imm(false, 2, d, T0, 0x7fff_ffff);
                self.a.mov_imm_x(over, 1);
                self.a.bind(fits);
            }
        }
        // (`v0_keep` has a cold part of its own: not from here.)
        let v = self.a.label();
        self.a.cb(true, true, over, v);
        self.cold_nzcv(None, true, None, false);
        self.a.b(back);
        self.a.bind(v);
        self.cold_nzcv(None, true, None, true);
        self.a.b(back);
        self.a.cold(was);
    }
}
