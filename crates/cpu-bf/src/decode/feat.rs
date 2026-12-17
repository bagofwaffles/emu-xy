//! Syntax features of a decoded slot, resolved once at decode time.
//!
//! Rows that share an [`Op`](super::Op) differ in their PRM syntax (`+` or `-`, `(s)`,
//! `cc = !cc`, `lsetupz`, ...), and the interpreter tells them apart by that text. Each test
//! below used to run on the template string every time the slot executed; [`resolve`] now runs
//! all of them once, when the slot is decoded, and stores the answers as bits that
//! [`Slot::has`](super::Slot::has) reads. In debug builds `has` re-runs the string test and
//! asserts the bit agrees, so every test run checks the table against the text.

use super::{Operand, Slot, Syntax};

#[derive(Clone, Copy)]
enum Mode {
    /// The template contains the text.
    Has,
    /// The template starts with it.
    Starts,
    /// The template ends with it.
    Ends,
    /// The template is exactly it.
    Is,
    /// An option, spelled either in the template or in a text operand (`(s)`, `(co)`, ...).
    Opt,
}

macro_rules! features {
    ($($name:ident: $mode:ident $text:literal,)*) => {
        /// One syntax test of the interpreter; [`SPEC`] gives its mode and text.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub enum F { $($name),* }
        const SPEC: &[(Mode, &str)] = &[$((Mode::$mode, $text)),*];
    };
}

features! {
    OptParenR: Opt "(r)",
    OptParenS: Opt "(s",
    OptSco: Opt "(sco",
    OptV: Opt "(v)",
    OptX: Opt "(x)",
    OptZ: Opt "(z)",
    OptCommaR: Opt ", r",
    OptAsr: Opt "asr",
    OptBrev: Opt "brev",
    OptGe: Opt "ge",
    OptGt: Opt "gt",
    OptHi: Opt "hi",
    OptIu: Opt "iu",
    OptLt: Opt "lt",
    OptLetterR: Opt "r",
    OptW32: Opt "w32",
    IsCcNotCc: Is "cc = !cc",
    IsIdle: Is "idle",
    HasAnd: Has " & ",
    HasPlus: Has " + ",
    HasBy: Has " by ",
    HasOr: Has " | ",
    HasAndEq: Has "&=",
    HasBrev: Has "(brev)",
    HasSat: Has "(s)",
    HasParenT: Has "(t",
    HasParenTh: Has "(th",
    HasParenX: Has "(x",
    HasPlus2: Has "+ {2}",
    HasIncr: Has "++",
    HasPlusEq: Has "+=",
    HasQuadPpmm: Has "+|+ {2}, {3} = {1} -|-",
    HasCommaS: Has ", s)",
    HasQuad: Has ", {3} = ",
    HasMinusEq: Has "-=",
    Has16p: Has "16p",
    HasShlEq: Has "<<=",
    HasLe: Has "<=",
    HasSum12: Has "= {1} + {2}",
    HasEq: Has "==",
    HasShr1: Has ">> 1",
    HasShrEq: Has ">>=",
    HasAshrEq: Has ">>>=",
    HasXorEq: Has "^=",
    HasAlign16: Has "align16",
    HasAlign8: Has "align8",
    HasBxorshift: Has "bxorshift",
    HasRndh: Has "rndh",
    HasOrEq: Has "|=",
    HasBang: Has "!",
    EndsSat: Ends "(s)",
    EndsShl2: Ends "<< 2",
    EndsShl2Paren: Ends "<< 2)",
    StartsPush: Starts "[--sp]",
    StartsBitclr: Starts "bitclr",
    StartsBitset: Starts "bitset",
    StartsCli: Starts "cli",
    StartsDivs: Starts "divs",
    StartsExcpt: Starts "excpt",
    StartsIfNot: Starts "if !",
    StartsLink: Starts "link",
    StartsLsetuplez: Starts "lsetuplez",
    StartsLsetupz: Starts "lsetupz",
    StartsRaise: Starts "raise",
    StartsStiIdle: Starts "sti idle",
    StartsA1: Starts "{0} = a1",
}

const _: () = assert!(SPEC.len() <= 128);

/// The resolved tests of one slot: bit `f` is the answer to `F` number `f`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Feat([u64; 2]);

impl Feat {
    pub(crate) fn get(self, f: F) -> bool {
        let i = f as usize;
        (self.0[i >> 6] >> (i & 63)) & 1 != 0
    }
}

/// The string test `f` on `s`'s syntax, run on the text (a MAC slot has no template: false).
pub(crate) fn test(s: &Slot, f: F) -> bool {
    let Syntax::Template(t) = s.syntax else {
        return false;
    };
    let (mode, x) = SPEC[f as usize];
    match mode {
        Mode::Has => t.contains(x),
        Mode::Starts => t.starts_with(x),
        Mode::Ends => t.ends_with(x),
        Mode::Is => t == x,
        Mode::Opt => {
            t.contains(x)
                || s.operands()
                    .any(|o| matches!(o, Operand::Text(o) if o.contains(x)))
        }
    }
}

/// The answers of every test of [`F`] for template `t` (`operand`: false) or, for a text
/// operand (`operand`: true), the `Opt` tests it satisfies by containing their text.
fn text_bits(t: &str, operand: bool) -> [u64; 2] {
    let mut bits = [0u64; 2];
    for (i, &(mode, x)) in SPEC.iter().enumerate() {
        let yes = match (mode, operand) {
            (Mode::Opt, true) => t.contains(x),
            (_, true) => false,
            (Mode::Has | Mode::Opt, false) => t.contains(x),
            (Mode::Starts, false) => t.starts_with(x),
            (Mode::Ends, false) => t.ends_with(x),
            (Mode::Is, false) => t == x,
        };
        if yes {
            bits[i >> 6] |= 1 << (i & 63);
        }
    }
    bits
}

/// [`text_bits`] memoised: templates and text operands are `'static` table strings, so the
/// pointer and length name the text, and block discovery decodes the same rows over and over.
fn text_bits_static(t: &'static str, operand: bool) -> [u64; 2] {
    type Entry = (usize, usize, [u64; 2]);
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<Entry>> =
            std::cell::RefCell::new(vec![(0, 0, [0; 2]); 2048]);
    }
    let key = t.as_ptr() as usize;
    // The low bit of the length carries `operand`, so a template and an operand never share
    // an entry even if one string served as both.
    let len = (t.len() << 1) | usize::from(operand);
    let slot = (key ^ (key >> 11) ^ usize::from(operand)) & 2047;
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let e = c[slot];
        if e.0 == key && e.1 == len && key != 0 {
            return e.2;
        }
        let b = text_bits(t, operand);
        c[slot] = (key, len, b);
        b
    })
}

/// `s` with every test of [`F`] resolved into [`Slot::feat`](super::Slot::feat).
pub(crate) fn resolve(mut s: Slot) -> Slot {
    let Syntax::Template(t) = s.syntax else {
        return s;
    };
    let mut bits = text_bits_static(t, false);
    for o in s.operands() {
        if let Operand::Text(x) = *o {
            let b = text_bits_static(x, true);
            bits[0] |= b[0];
            bits[1] |= b[1];
        }
    }
    s.feat = Feat(bits);
    s
}
