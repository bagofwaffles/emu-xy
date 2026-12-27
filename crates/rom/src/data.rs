//! Data the OS reads from the boot ROM directly, which the functional model has to map: it
//! executes nothing in the ROM window, and without an image the window reads as zeros.
//!
//! The C library's character tables, the "C" locale of the ROM's Dinkumware C library, three
//! of its float constants (`docs/rom.md`, "The ROM's data accesses"). Observed: the OS loads the address one entry past each table's
//! start and indexes it by `2 * c`, so entry 0 is `EOF`:
//! - `_Ctype` at `0x04023da8`: 27 OS sites load `0x04023daa`. One is the hex parser at
//!   `0x8d5f1b6e` (isxdigit), which the SVG `_xHH_` id decoder at `0x8d5f1c00` calls and
//!   asserts on (`parser.cpp:172 1 == status`): on a zero table it finds no digit in `3C`.
//! - `_Tolower` (Dinkumware's `_Tolotab`) at `0x04023fe4`: 3 sites load `0x04023fe6`.
//! - `_Toupper` (`_Touptab`) at `0x040241e8`: 2 sites load `0x040241ea`. One, at `0x8d5f2fcc`,
//!   looks up an isalpha character and switches on the result minus 'C' over 24 cases, so the
//!   entries are upper-case letters.
//!
//! Each is 257 `short`s (the OS reads them with sign-extending half-word loads). The class bits
//! are P. J. Plauger's, *The Standard C Library* (1992), the `<ctype.h>` chapter, which Dinkumware
//! ships; observed: the masks the OS tests are `0x01` (`_XD`, isxdigit), `0x10` (`_LO`),
//! `0x20` (`_DI`), `0x144` (`_CN|_SP|_XS`, isspace) and `0x212` (`_LO|_UP|_XA`, isalpha). The
//! classes are ISO C 7.4.1 in the "C" locale; the case maps 7.4.2. The bits the OS does not
//! test (`_BB`, `_PU`, and `_XA`/`_XS`, which no "C"-locale character has) follow Plauger's
//! table and are unverified against the ROM.
//!
//! The float constants (binary32, the OS's `float` and `double`): observed, five OS sites load
//! `[0x04023fbc]` with absolute loads, among them jsoncpp's `Value(double)` range assert
//! (`json_value.cpp:345-346`, `0x8c0543ec`), which fails on a zero; and the string-to-float
//! tail at `0x8fed3d8a` returns `[0x04023fbc]` for Dinkumware's `FL_INF` code and
//! `[0x04023fc4]` for `FL_NAN`, negating either on `FL_NEG`. So they are `_FInf` (+infinity,
//! IEEE 754 3.4) and `_FNan`. Which NaN the ROM holds is not observed; the model uses the
//! default quiet NaN `0x7fc00000`. The OP-1 Field OS (1.7.6) also loads `[0x04023fcc]`: its
//! rectangle check takes a coordinate for finite when it equals none of the three, so on a zero
//! there it refuses a coordinate of 0. By its place and use it is `_FSnan`; that the ROM's is
//! `0x7fa00000` is assumed.
//!
//! The seeds of a reciprocal square root at `0x0401f9d8`, one byte in U2.6 for each high byte of
//! the argument: the OP-1 Field OS's fixed-point square root (`0x11a0af22`) loads the byte at
//! `x >> 24` of an `x` normalized to `[0.25, 1)` and runs three Newton steps from it, which give
//! some 50 bits from any seed this close. The model's seeds are `64 / sqrt(x)` at the middle of
//! each step, not the ROM's.
//!
//! Those two are mapped for the OP-1 Field only ([`install_op1f`]): a snapshot holds a checksum of the
//! ROM's window and is refused with another one, so the OP-XY's window stays as it was.

use crate::ROM_BASE;

/// `_Ctype`'s address (its `EOF` entry).
pub const CTYPE: u32 = 0x0402_3da8;
/// `_Tolower`'s address (its `EOF` entry).
pub const TOLOWER: u32 = 0x0402_3fe4;
/// `_Toupper`'s address (its `EOF` entry).
pub const TOUPPER: u32 = 0x0402_41e8;
/// `_FInf`'s address.
pub const FINF: u32 = 0x0402_3fbc;
/// `_FNan`'s address.
pub const FNAN: u32 = 0x0402_3fc4;

/// `_FSnan`'s address.
pub const FSNAN: u32 = 0x0402_3fcc;
/// The reciprocal square root's seeds.
pub const RSQRT_SEED: u32 = 0x0401_f9d8;

/// The seed for an argument whose high byte is `i`.
fn rsqrt_seed(i: u8) -> u8 {
    // The square root is IEEE's, the same on every host; `as` saturates.
    (64.0 / ((f64::from(i) + 0.5) / 256.0).sqrt()).round() as u8
}

const XD: u16 = 0x01; // hexadecimal digit
const UP: u16 = 0x02; // upper case
const SP: u16 = 0x04; // space
const PU: u16 = 0x08; // punctuation
const LO: u16 = 0x10; // lower case
const DI: u16 = 0x20; // decimal digit
const CN: u16 = 0x40; // the white-space controls '\t' '\n' '\v' '\f' '\r'
const BB: u16 = 0x80; // the other controls

/// The class bits of `c` in the "C" locale.
fn class(c: u8) -> u16 {
    match c {
        b'\t' | b'\n' | 0x0b | 0x0c | b'\r' => CN,
        0..=0x1f | 0x7f => BB,
        b' ' => SP,
        b'0'..=b'9' => DI | XD,
        b'A'..=b'F' => UP | XD,
        b'G'..=b'Z' => UP,
        b'a'..=b'f' => LO | XD,
        b'g'..=b'z' => LO,
        0x21..=0x7e => PU,
        0x80..=0xff => 0,
    }
}

/// A 257-entry table: `EOF` (-1) maps to `eof`, `c` to `f(c)`, little-endian.
fn table(eof: i16, f: impl Fn(u8) -> i16) -> Vec<u8> {
    std::iter::once(eof)
        .chain((0..=255u8).map(f))
        .flat_map(i16::to_le_bytes)
        .collect()
}

/// The tables and constants and their addresses.
pub fn tables() -> [(u32, Vec<u8>); 5] {
    [
        (CTYPE, table(0, |c| class(c) as i16)),
        (TOLOWER, table(-1, |c| i16::from(c.to_ascii_lowercase()))),
        (TOUPPER, table(-1, |c| i16::from(c.to_ascii_uppercase()))),
        (FINF, f32::INFINITY.to_bits().to_le_bytes().to_vec()),
        (FNAN, 0x7fc0_0000u32.to_le_bytes().to_vec()),
    ]
}

/// What the OP-1 Field's OS reads besides [`tables`].
pub fn op1f_tables() -> [(u32, Vec<u8>); 2] {
    [
        (FSNAN, 0x7fa0_0000u32.to_le_bytes().to_vec()),
        (RSQRT_SEED, (0..=255).map(rsqrt_seed).collect()),
    ]
}

/// Map the tables into a bus's ROM region.
pub fn install(bus: &mut bus::SystemBus) -> Result<(), bus::BusError> {
    load(bus, &tables())
}

/// Map [`op1f_tables`] as well.
pub fn install_op1f(bus: &mut bus::SystemBus) -> Result<(), bus::BusError> {
    load(bus, &op1f_tables())
}

fn load(bus: &mut bus::SystemBus, tables: &[(u32, Vec<u8>)]) -> Result<(), bus::BusError> {
    for (a, t) in tables {
        debug_assert!(*a >= ROM_BASE);
        bus.load(*a, t)?;
    }
    Ok(())
}
