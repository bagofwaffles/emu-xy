//! The OTP contents the ROM's OTP API answers from ([`Otp`]), and the text file a board names
//! them in (`[os] otp`, `[os] otp_slave`; `docs/board.md` "OTP contents").
//!
//! **The API** (HRM ch. 36, "API Reference", pp. 36-76/36-77, and ch. 13, "OTP API
//! Overview"/"OTP Reading", pp. 13-3/13-4): `bool adi_rom_otp_get(OTPCMD cmd, uint32_t data[])`
//! fetches the field `cmd` names from OTP memory and places it at `data`, returning true for a
//! successful read. There is no length argument: the field's size is the layout's (Table 13-1,
//! p. 13-2), so the caller's buffer must hold the whole field, and nothing shorter or longer
//! than the field is ever asked for. `OTPCMD`'s members are listed in Table 36-47 (p. 36-77)
//! in enumeration order: 1 `huk`, 2 `gp0`, 3 to 6 `pvt_128key0` to `3`, 7 `ek`,
//! 8 `secure_emu_key`, 9 and 10 `public_key0`/`1`, 11 `boot_info`, 12 `otpTiming`,
//! 13 `antiroll_nv_cntr`, 14 `gp1`, 15 `bootModeDisable`, 16 `preboot_ddr_cfg`, 17 `stageID`.
//! `bool adi_rom_otp_cfg(void)` configures the OTPC for reads and programming (p. 36-76; the
//! preboot already did, so callers need not). `adi_rom_otp_adi_get` (slot `0x0400004c`) is not
//! in the HRM; its one known item, `OTPADICMD` 0x13, is the factory serial number (`fsn`, 128
//! bits, Table 13-1) (observed: `tools/rom/bf70x_rom.tsv` line 78).
//!
//! **The model** (`RomModel`): a read of a present item writes exactly the item's bytes, as
//! the board's file gives them, at `data` and returns 1; an absent item writes nothing and
//! returns 0. The file is expected to give each item at its Table 13-1 size; the model does
//! not pad or cut it (assumed: the HRM gives the size per field but no `OTPCMD` values, only
//! their order, so the model leaves the size to the file). An empty [`Otp`] (every board's
//! default) is the maintainers' whole-image reference runs' stub: every call, `adi_rom_otp_cfg` included,
//! returns 0.
//!
//! **Secrets.** The contents are the unit's keys. Nothing here prints them: [`Otp`]'s `Debug`
//! and [`Otp::summary`] name the items and their lengths only, and a parse error names the
//! line and the token's position, never a token.
//!
//! **The file**, one item per line:
//!
//! ```text
//! # comment (also after an item)
//! get 1    58 59 30 31 32 33     # adi_rom_otp_get item 1, six bytes
//! adi 0x13 00112233445566778899aabbccddeeff
//! ```
//!
//! `get` items are `adi_rom_otp_get`'s by `OTPCMD`, `adi` items `adi_rom_otp_adi_get`'s by
//! `OTPADICMD`. The number is decimal or `0x` hex (32 bits). The bytes are hex digit pairs, in
//! memory order, in one or more tokens of whole pairs separated by spaces or tabs; one item
//! has 1 to [`MAX_ITEM`] bytes and appears once per kind.

use std::collections::BTreeMap;
use std::path::Path;

/// The longest item a file may give: the whole OTP (Table 13-1 lays out byte addresses
/// `0x0` to `0x4ff`, the customer area and the customer boot area).
pub const MAX_ITEM: usize = 0x500;

/// What the OTP API returns. Empty maps (the default) make every read fail with R0 = 0 and
/// no data written, which is how the maintainers' whole-image reference runs stub the OTP (the
/// reference boot emulator via `boot_run.py`'s stubs; required for the whole-image comparison against them). With contents, a read
/// of a present item copies its bytes and returns 1 (HRM p. 13-4: "true for a successful
/// read"; observed: callers check for 1, Bootloader `otp_read`; the OS needs at least 18 bytes
/// of item 1, the serial).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Otp {
    /// `adi_rom_otp_get` items by `OTPCMD` (1 = HUK/serial, 3–6 private keys, 9/0xa public
    /// keys, 0xe gp1).
    pub items: BTreeMap<u32, Vec<u8>>,
    /// `adi_rom_otp_adi_get` items by `OTPADICMD` (0x13 = factory serial number).
    pub adi_items: BTreeMap<u32, Vec<u8>>,
}

/// Item numbers and lengths only: the bytes are keys.
impl std::fmt::Debug for Otp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Otp({})", self.summary())
    }
}

impl Otp {
    /// Whether no item is present (the stub).
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.adi_items.is_empty()
    }

    /// The items and their lengths, never their bytes: `get 1 (32 bytes), adi 0x13 (16
    /// bytes)`, or `none`.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = [("get", &self.items), ("adi", &self.adi_items)]
            .into_iter()
            .flat_map(|(kind, m)| {
                m.iter()
                    .map(move |(cmd, b)| format!("{kind} {cmd:#x} ({} bytes)", b.len()))
            })
            .collect();
        if parts.is_empty() {
            "none".into()
        } else {
            parts.join(", ")
        }
    }

    /// Parse a file's text (the format is the module's). Errors are `origin:line: message`.
    pub fn parse(text: &str, origin: &str) -> Result<Otp, String> {
        let mut otp = Otp::default();
        for (i, raw) in text.lines().enumerate() {
            let err = |msg: String| format!("{origin}:{}: {msg}", i + 1);
            let line = raw.split('#').next().unwrap_or("");
            let mut tokens = line.split_whitespace();
            let Some(kind) = tokens.next() else {
                continue;
            };
            let map = match kind {
                "get" => &mut otp.items,
                "adi" => &mut otp.adi_items,
                _ => return Err(err("an item starts with `get` or `adi`".into())),
            };
            let cmd = tokens
                .next()
                .ok_or_else(|| err(format!("`{kind}` needs an item number and bytes")))?;
            let cmd = number(cmd).ok_or_else(|| {
                err("the item number is not a 32-bit decimal or 0x hex number".into())
            })?;
            let mut bytes = Vec::new();
            for (k, t) in tokens.enumerate() {
                hex_pairs(t, &mut bytes).ok_or_else(|| {
                    err(format!("byte token {} is not whole hex digit pairs", k + 1))
                })?;
            }
            if bytes.is_empty() {
                return Err(err(format!("`{kind} {cmd:#x}` has no bytes")));
            }
            if bytes.len() > MAX_ITEM {
                return Err(err(format!(
                    "`{kind} {cmd:#x}` has {} bytes, more than the OTP's {MAX_ITEM}",
                    bytes.len()
                )));
            }
            if map.insert(cmd, bytes).is_some() {
                return Err(err(format!("`{kind} {cmd:#x}` is given twice")));
            }
        }
        Ok(otp)
    }

    /// Read and parse a file. Errors start with the path.
    pub fn load(path: &Path) -> Result<Otp, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Otp::parse(&text, &path.display().to_string())
    }
}

fn number(t: &str) -> Option<u32> {
    match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) if !h.is_empty() && h.bytes().all(|c| c.is_ascii_hexdigit()) => {
            u32::from_str_radix(h, 16).ok()
        }
        Some(_) => None,
        None if !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()) => t.parse().ok(),
        None => None,
    }
}

fn hex_pairs(t: &str, out: &mut Vec<u8>) -> Option<()> {
    let b = t.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    for p in b.chunks(2) {
        let hi = (p[0] as char).to_digit(16)?;
        let lo = (p[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_good_file_parses_both_kinds_with_comments_and_blank_lines() {
        let text = "# synthetic values\n\
                    \n\
                    get 1 58 59 2d 30 31   # five bytes in five tokens\n\
                    \tget 0x9 0011 2233\n\
                    adi 0x13 00112233445566778899AABBCCDDEEFF\n\
                    adi 19x 00\n";
        // `19x` is not a number: the last line fails
        assert!(Otp::parse(text, "f").is_err());
        let text = &text[..text.rfind("adi 19x").unwrap()];
        let otp = Otp::parse(text, "f").unwrap();
        assert_eq!(otp.items.len(), 2);
        assert_eq!(otp.items[&1], b"XY-01");
        assert_eq!(otp.items[&9], [0x00, 0x11, 0x22, 0x33]);
        assert_eq!(otp.adi_items[&0x13].len(), 16);
        assert_eq!(otp.adi_items[&0x13][15], 0xff);
        assert!(!otp.is_empty());
        assert!(Otp::parse("# nothing\n\n", "f").unwrap().is_empty());
    }

    #[test]
    fn each_kind_of_bad_line_names_the_file_and_line() {
        for (text, line, what) in [
            ("set 1 00\n", 1, "starts with `get` or `adi`"),
            ("\nget\n", 2, "needs an item number"),
            ("get 1\n", 1, "has no bytes"),
            ("get 1 # 00\n", 1, "has no bytes"),
            ("get one 00\n", 1, "not a 32-bit"),
            ("get 0x 00\n", 1, "not a 32-bit"),
            ("get 0x100000000 00\n", 1, "not a 32-bit"),
            ("get -1 00\n", 1, "not a 32-bit"),
            ("get 1 0\n", 1, "byte token 1 is not whole hex digit pairs"),
            ("get 1 00 0g\n", 1, "byte token 2"),
            ("get 1 00\nget 0x1 01\n", 2, "`get 0x1` is given twice"),
        ] {
            let e = Otp::parse(text, "dir/unit.otp").unwrap_err();
            assert!(
                e.starts_with(&format!("dir/unit.otp:{line}: ")),
                "{text:?}: {e}"
            );
            assert!(e.contains(what), "{text:?}: {e}");
        }
        // the same number under both kinds is two items
        assert!(Otp::parse("get 0x13 00\nadi 0x13 00\n", "f").is_ok());
        let long = format!("get 1 {}\n", "ab".repeat(MAX_ITEM + 1));
        assert!(Otp::parse(&long, "f").unwrap_err().contains("more than"));
        let full = format!("get 1 {}\n", "ab".repeat(MAX_ITEM));
        assert_eq!(Otp::parse(&full, "f").unwrap().items[&1].len(), MAX_ITEM);
    }

    #[test]
    fn errors_and_debug_never_carry_the_bytes() {
        let e = Otp::parse("get 1 c0ffee 5ecre7\n", "f").unwrap_err();
        assert!(!e.contains("5ecre7") && !e.contains("c0ffee"), "{e}");
        let e = Otp::parse("c0ffee 00\n", "f").unwrap_err();
        assert!(!e.contains("c0ffee"), "{e}");
        let otp = Otp::parse("get 1 c0ffee\nadi 0x13 deadbeef\n", "f").unwrap();
        for s in [format!("{otp:?}"), otp.summary()] {
            assert!(!s.contains("c0") && !s.contains("de"), "{s}");
            assert!(s.contains("get 0x1 (3 bytes)") && s.contains("adi 0x13 (4 bytes)"));
        }
        assert_eq!(Otp::default().summary(), "none");
    }

    #[test]
    fn a_missing_file_is_an_error_with_its_path() {
        let e = Otp::load(Path::new("/nonexistent/unit.otp")).unwrap_err();
        assert!(e.starts_with("/nonexistent/unit.otp: "), "{e}");
    }
}
