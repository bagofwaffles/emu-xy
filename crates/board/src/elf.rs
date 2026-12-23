//! The symbols of an ELF file (`[names] elf`, `docs/cli.md`): the functions (`STT_FUNC`) and
//! data objects (`STT_OBJECT`) of its `.symtab`, with their sizes, for the "where" lists, the
//! headless profile and the window's debugger.
//!
//! Read by hand from the format's public specification: the Tool Interface Standard "Executable
//! and Linking Format (ELF) Specification", version 1.2, Book I, "ELF Header" (`e_ident`,
//! `e_machine`, `e_shoff`, `e_shentsize`, `e_shnum`), "Sections" (the section header,
//! `SHT_SYMTAB` = 2, `sh_link` naming its string table) and "Symbol Table" (`Elf32_Sym`:
//! `st_name`, `st_value`, `st_size`, `st_info` = bind << 4 | type, `st_other`, `st_shndx`;
//! `STT_OBJECT` = 1, `STT_FUNC` = 2, `STB_LOCAL` = 0, `STB_GLOBAL` = 1, `STB_WEAK` = 2,
//! `SHN_UNDEF` = 0). Only ELF32 little-endian files for the Blackfin (`EM_BLACKFIN` = 106, the
//! number the System V ABI's machine table and GNU binutils give it) are read: what a Blackfin
//! GNU toolchain links. [`sections`] lists the sections that take memory (`SHF_ALLOC` = 2,
//! `SHF_EXECINSTR` = 4, `SHT_NOBITS` = 8) for `emu-xy memory-report`. Nothing else of the file
//! is looked at: no program header, no section is loaded (the images are the board file's
//! business).

use crate::names::{Sym, SymKind};
use std::path::Path;

/// `e_machine` of a Blackfin object.
pub const EM_BLACKFIN: u16 = 106;

const SHT_SYMTAB: u32 = 2;
const SHT_NOBITS: u32 = 8;
const SHF_ALLOC: u32 = 2;
const SHF_EXECINSTR: u32 = 4;
const STT_OBJECT: u8 = 1;
const STT_FUNC: u8 = 2;
const STB_GLOBAL: u8 = 1;
const STB_WEAK: u8 = 2;
const SHN_UNDEF: u16 = 0;
/// `st_shndx` values from `SHN_LORESERVE` up are special (`SHN_ABS` 0xfff1, `SHN_COMMON`
/// 0xfff2); only `SHN_ABS` names an address.
const SHN_LORESERVE: u16 = 0xff00;
const SHN_ABS: u16 = 0xfff1;

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

/// A NUL-terminated name at `off` of the string table `strtab`.
fn name_at(strtab: &[u8], off: usize) -> Option<String> {
    let s = strtab.get(off..)?;
    let end = s.iter().position(|&c| c == 0)?;
    String::from_utf8(s[..end].to_vec()).ok()
}

/// How a symbol ranks against another at its address: a global one names it before a weak one,
/// a weak one before a local one.
fn bind_rank(bind: u8) -> u8 {
    match bind {
        STB_GLOBAL => 0,
        STB_WEAK => 1,
        _ => 2,
    }
}

/// A section header's ten words: `sh_name`, `sh_type`, `sh_flags`, `sh_addr`, `sh_offset`,
/// `sh_size`, `sh_link`, `sh_info`, `sh_addralign`, `sh_entsize`.
type Header = [u32; 10];

/// The section headers of a Blackfin ELF32 file, and the index of their names' string table.
fn headers(b: &[u8]) -> Result<(Vec<Header>, usize), String> {
    let bad = |what: &str| format!("not a readable ELF file: {what}");
    if b.get(..4) != Some(b"\x7fELF") {
        return Err(bad("no ELF magic"));
    }
    // e_ident[EI_CLASS] = ELFCLASS32 (1), e_ident[EI_DATA] = ELFDATA2LSB (1)
    if b.get(4) != Some(&1) || b.get(5) != Some(&1) {
        return Err("only 32-bit little-endian ELF files are read".into());
    }
    let machine = u16_at(b, 18).ok_or_else(|| bad("short header"))?;
    if machine != EM_BLACKFIN {
        return Err(format!(
            "e_machine {machine} is not the Blackfin's ({EM_BLACKFIN})"
        ));
    }
    let shoff = u32_at(b, 0x20).ok_or_else(|| bad("short header"))? as usize;
    let shentsize = u16_at(b, 0x2e).ok_or_else(|| bad("short header"))? as usize;
    let shnum = u16_at(b, 0x30).ok_or_else(|| bad("short header"))? as usize;
    let names = u16_at(b, 0x32).ok_or_else(|| bad("short header"))? as usize;
    if shnum == 0 {
        return Err("no section headers (no .symtab)".into());
    }
    if shentsize < 40 {
        return Err(bad("section header entries under 40 bytes"));
    }
    let all = (0..shnum)
        .map(|i| {
            let at = shoff + i * shentsize;
            let mut f = [0u32; 10];
            for (k, v) in f.iter_mut().enumerate() {
                *v = u32_at(b, at + 4 * k).ok_or_else(|| bad("section header past the end"))?;
            }
            Ok(f)
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((all, names))
}

/// A section that takes memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub addr: u32,
    pub size: u32,
    /// It holds instructions.
    pub code: bool,
    /// The file holds its bytes; else it only takes the memory (`.bss`).
    pub loaded: bool,
    /// Where they are in the file.
    pub offset: u32,
}

/// The sections of an ELF file that take memory, sorted by address; empty ones are left out.
pub fn sections(b: &[u8]) -> Result<Vec<Section>, String> {
    let (all, names) = headers(b)?;
    let strings = all
        .get(names)
        .and_then(|h| b.get(h[4] as usize..(h[4] as usize).checked_add(h[5] as usize)?))
        .unwrap_or_default();
    let mut v: Vec<Section> = all
        .iter()
        .filter(|h| h[2] & SHF_ALLOC != 0 && h[5] > 0)
        .map(|h| Section {
            name: name_at(strings, h[0] as usize).unwrap_or_default(),
            addr: h[3],
            size: h[5],
            code: h[2] & SHF_EXECINSTR != 0,
            loaded: h[1] != SHT_NOBITS,
            offset: h[4],
        })
        .collect();
    v.sort_by(|a, b| (a.addr, a.size, &a.name).cmp(&(b.addr, b.size, &b.name)));
    Ok(v)
}

/// The functions and data objects of an ELF file's `.symtab` (every symbol table section),
/// sorted by address; at one address of one kind the global name wins over a weak one, a weak
/// over a local, then the sized over the unsized, then the first in the table. Symbols without
/// a name, undefined ones and those of another type (sections, files, plain labels) are left
/// out.
pub fn parse(b: &[u8]) -> Result<Vec<Sym>, String> {
    let bad = |what: &str| format!("not a readable ELF file: {what}");
    let (all_headers, _) = headers(b)?;
    // (address, kind, rank, sized, index) → the winner per (address, kind)
    let mut all: Vec<(u32, SymKind, u8, bool, usize, Sym)> = Vec::new();
    let mut tables = 0;
    for sh in &all_headers {
        if sh[1] != SHT_SYMTAB {
            continue;
        }
        tables += 1;
        let (off, size, link, entsize) = (
            sh[4] as usize,
            sh[5] as usize,
            sh[6] as usize,
            sh[9] as usize,
        );
        let entsize = if entsize == 0 { 16 } else { entsize };
        if entsize < 16 {
            return Err(bad("symbol entries under 16 bytes"));
        }
        let syms = b
            .get(off..off.checked_add(size).ok_or_else(|| bad("symtab size"))?)
            .ok_or_else(|| bad("symtab past the end"))?;
        let st = all_headers
            .get(link)
            .ok_or_else(|| bad("symtab's string table index"))?;
        let (soff, ssize) = (st[4] as usize, st[5] as usize);
        let strtab = b
            .get(soff..soff.checked_add(ssize).ok_or_else(|| bad("strtab size"))?)
            .ok_or_else(|| bad("strtab past the end"))?;
        for (k, e) in syms.chunks_exact(entsize).enumerate() {
            let name = u32_at(e, 0).unwrap_or(0) as usize;
            let value = u32_at(e, 4).unwrap_or(0);
            let size = u32_at(e, 8).unwrap_or(0);
            let info = e[12];
            let shndx = u16_at(e, 14).unwrap_or(0);
            let kind = match info & 0xf {
                STT_FUNC => SymKind::Func,
                STT_OBJECT => SymKind::Data,
                _ => continue,
            };
            if shndx == SHN_UNDEF || (shndx >= SHN_LORESERVE && shndx != SHN_ABS) {
                continue;
            }
            let Some(name) = name_at(strtab, name).filter(|n| !n.is_empty()) else {
                continue;
            };
            all.push((
                value,
                kind,
                bind_rank(info >> 4),
                size == 0,
                k,
                Sym {
                    addr: value,
                    size,
                    kind,
                    name,
                },
            ));
        }
    }
    if tables == 0 {
        return Err("no .symtab (a stripped file?)".into());
    }
    all.sort_by_key(|a| (a.0, a.1, a.2, a.3, a.4));
    all.dedup_by(|b, a| a.0 == b.0 && a.1 == b.1);
    Ok(all.into_iter().map(|e| e.5).collect())
}

/// [`parse`] of the file at `path`.
pub fn read(path: &Path) -> Result<Vec<Sym>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&b).map_err(|e| format!("{}: {e}", path.display()))
}

/// A tiny ELF32 little-endian Blackfin file holding only a symbol table, for tests: each
/// symbol `(name, value, size, st_info, st_shndx)`.
#[doc(hidden)]
pub fn build_for_test(syms: &[(&str, u32, u32, u8, u16)]) -> Vec<u8> {
    // layout: header (52), .strtab, .symtab, .shstrtab, then four section headers (null,
    // .symtab, .strtab, .shstrtab)
    let mut strtab = vec![0u8];
    let mut symtab = vec![0u8; 16]; // the null symbol
    for &(name, value, size, info, shndx) in syms {
        let off = strtab.len() as u32;
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
        symtab.extend_from_slice(&off.to_le_bytes());
        symtab.extend_from_slice(&value.to_le_bytes());
        symtab.extend_from_slice(&size.to_le_bytes());
        symtab.push(info);
        symtab.push(0);
        symtab.extend_from_slice(&shndx.to_le_bytes());
    }
    let shstrtab = b"\0.symtab\0.strtab\0.shstrtab\0".to_vec();
    let mut f = vec![0u8; 52];
    let str_off = f.len();
    f.extend_from_slice(&strtab);
    while !f.len().is_multiple_of(4) {
        f.push(0);
    }
    let sym_off = f.len();
    f.extend_from_slice(&symtab);
    let shs_off = f.len();
    f.extend_from_slice(&shstrtab);
    while !f.len().is_multiple_of(4) {
        f.push(0);
    }
    let shoff = f.len();
    let sh = |f: &mut Vec<u8>, w: [u32; 10]| {
        for v in w {
            f.extend_from_slice(&v.to_le_bytes());
        }
    };
    sh(&mut f, [0; 10]);
    sh(
        &mut f,
        [
            1,
            SHT_SYMTAB,
            0,
            0,
            sym_off as u32,
            symtab.len() as u32,
            2,
            1,
            4,
            16,
        ],
    );
    sh(
        &mut f,
        [9, 3, 0, 0, str_off as u32, strtab.len() as u32, 0, 0, 1, 0],
    );
    sh(
        &mut f,
        [
            17,
            3,
            0,
            0,
            shs_off as u32,
            shstrtab.len() as u32,
            0,
            0,
            1,
            0,
        ],
    );
    f[..4].copy_from_slice(b"\x7fELF");
    f[4] = 1; // ELFCLASS32
    f[5] = 1; // ELFDATA2LSB
    f[6] = 1; // EV_CURRENT
    f[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    f[18..20].copy_from_slice(&EM_BLACKFIN.to_le_bytes());
    f[20..24].copy_from_slice(&1u32.to_le_bytes());
    f[0x20..0x24].copy_from_slice(&(shoff as u32).to_le_bytes());
    f[0x28..0x2a].copy_from_slice(&52u16.to_le_bytes()); // e_ehsize
    f[0x2e..0x30].copy_from_slice(&40u16.to_le_bytes()); // e_shentsize
    f[0x30..0x32].copy_from_slice(&4u16.to_le_bytes()); // e_shnum
    f[0x32..0x34].copy_from_slice(&3u16.to_le_bytes()); // e_shstrndx
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    const FUNC_G: u8 = (STB_GLOBAL << 4) | STT_FUNC;
    const FUNC_L: u8 = STT_FUNC;
    const FUNC_W: u8 = (STB_WEAK << 4) | STT_FUNC;
    const OBJ_G: u8 = (STB_GLOBAL << 4) | STT_OBJECT;
    const SECTION: u8 = 3;
    const NOTYPE_G: u8 = STB_GLOBAL << 4;

    #[test]
    fn functions_and_objects_with_their_sizes() {
        let f = build_for_test(&[
            ("_main", 0xffa0_0100, 0x40, FUNC_G, 1),
            ("_leaf", 0xffa0_0140, 0x10, FUNC_L, 1),
            ("_counter", 0xff80_0000, 4, OBJ_G, 2),
            ("", 0xffa0_0000, 0, SECTION, 1),
            ("label", 0xffa0_0104, 0, NOTYPE_G, 1),
            ("_extern", 0, 0, FUNC_G, SHN_UNDEF),
            ("_alias", 0xffa0_0100, 0x40, FUNC_W, 1),
            ("_abs", 0x2000, 8, FUNC_G, SHN_ABS),
        ]);
        let s = parse(&f).unwrap();
        let got: Vec<(u32, u32, SymKind, &str)> = s
            .iter()
            .map(|s| (s.addr, s.size, s.kind, s.name.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (0x2000, 8, SymKind::Func, "_abs"),
                (0xff80_0000, 4, SymKind::Data, "_counter"),
                (0xffa0_0100, 0x40, SymKind::Func, "_main"),
                (0xffa0_0140, 0x10, SymKind::Func, "_leaf"),
            ]
        );
    }

    #[test]
    fn the_sections_that_take_memory() {
        // The test file's three sections take none; make one .bss and one code.
        let mut f = build_for_test(&[("_main", 0x100, 4, FUNC_G, 1)]);
        assert_eq!(sections(&f).unwrap(), []);
        let shoff = u32_at(&f, 0x20).unwrap() as usize;
        let mut set = |i: usize, k: usize, v: u32| {
            f[shoff + 40 * i + 4 * k..][..4].copy_from_slice(&v.to_le_bytes());
        };
        for (i, ty, flags, addr, size) in [
            (1, SHT_NOBITS, SHF_ALLOC, 0x9000, 0x20),
            (2, 1, SHF_ALLOC | SHF_EXECINSTR, 0x8000, 0x40),
        ] {
            set(i, 1, ty);
            set(i, 2, flags);
            set(i, 3, addr);
            set(i, 5, size);
        }
        let got = sections(&f).unwrap();
        let got: Vec<_> = got
            .iter()
            .map(|s| (s.name.as_str(), s.addr, s.size, s.code, s.loaded))
            .collect();
        assert_eq!(
            got,
            [
                (".strtab", 0x8000, 0x40, true, true),
                (".symtab", 0x9000, 0x20, false, false),
            ]
        );
    }

    #[test]
    fn other_files_are_refused() {
        assert!(parse(b"not an elf").is_err());
        let mut f = build_for_test(&[]);
        f[18] = 40; // EM_ARM
        assert!(parse(&f).unwrap_err().contains("e_machine"));
        let mut f = build_for_test(&[]);
        f[4] = 2; // ELFCLASS64
        assert!(parse(&f).is_err());
        // a truncated file is an error, not a panic
        let f = build_for_test(&[("_main", 0x100, 4, FUNC_G, 1)]);
        for n in [20, 60, f.len() - 1] {
            assert!(parse(&f[..n]).is_err(), "{n}");
        }
        // no symbol table
        let mut f = build_for_test(&[]);
        let shoff = u32_at(&f, 0x20).unwrap() as usize;
        f[shoff + 40 + 4] = 3; // .symtab becomes a string table
        assert!(parse(&f).unwrap_err().contains("no .symtab"));
    }

    #[test]
    fn the_board_file_reads_every_file_it_names() {
        let dir = std::env::temp_dir().join(format!("board-elf-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("boot.elf"),
            build_for_test(&[("_boot", 0x1000, 8, FUNC_G, 1)]),
        )
        .unwrap();
        std::fs::write(
            dir.join("os.elf"),
            build_for_test(&[("_os_main", 0x8000_0000, 0x20, FUNC_G, 1)]),
        )
        .unwrap();
        let f = crate::BoardFile::parse("[names]\nelf = \"boot.elf  os.elf\"\n", &dir).unwrap();
        assert_eq!(f.elf, [dir.join("boot.elf"), dir.join("os.elf")]);
        let names: Vec<&str> = f.elf_symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["_boot", "_os_main"]);
        // a missing or bad file fails the load
        assert!(crate::BoardFile::parse("[names]\nelf = \"none.elf\"\n", &dir).is_err());
        std::fs::write(dir.join("bad.elf"), b"\x7fELF").unwrap();
        let e = crate::BoardFile::parse("[names]\nelf = \"bad.elf\"\n", &dir).unwrap_err();
        assert!(e.contains("[names] elf"), "{e}");
        assert!(crate::BoardFile::parse("[names]\nelf = 3\n", &dir).is_err());
        // none: no symbols, the hash's inputs untouched
        let plain = crate::BoardFile::parse("", &dir).unwrap();
        assert!(plain.elf.is_empty() && plain.elf_symbols.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The same symbols from a file the Blackfin GNU toolchain assembled and linked, when it is
    /// there (`BFIN_GNU_BIN` names its `bin` directory); skipped otherwise.
    #[test]
    fn a_file_the_toolchain_linked() {
        let Some(bin) = std::env::var_os("BFIN_GNU_BIN").map(std::path::PathBuf::from) else {
            eprintln!("skipped: BFIN_GNU_BIN is not set");
            return;
        };
        let (as_, ld) = (bin.join("bfin-elf-as"), bin.join("bfin-elf-ld"));
        if !as_.exists() || !ld.exists() {
            eprintln!("skipped: no {}", as_.display());
            return;
        }
        let tmp = std::env::temp_dir().join(format!("board-elf-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("t.s");
        std::fs::write(
            &src,
            "\t.text\n\t.global _main\n\t.type _main, STT_FUNC\n_main:\n\tLINK 0;\n\tCALL _leaf;\n\
             \tUNLINK;\n\tRTS;\n\t.size _main, .-_main\n\t.type _leaf, STT_FUNC\n_leaf:\n\tNOP;\n\
             \tRTS;\n\t.size _leaf, .-_leaf\n\t.data\n\t.global _counter\n\t.type _counter, \
             STT_OBJECT\n_counter:\n\t.long 0\n\t.size _counter, 4\n",
        )
        .unwrap();
        let obj = tmp.join("t.o");
        let elf = tmp.join("t.elf");
        let ok = std::process::Command::new(&as_)
            .arg("-o")
            .arg(&obj)
            .arg(&src)
            .status()
            .is_ok_and(|s| s.success())
            && std::process::Command::new(&ld)
                .args([
                    "-e",
                    "_main",
                    "-Ttext",
                    "0xffa00000",
                    "-Tdata",
                    "0xff800000",
                ])
                .arg("-o")
                .arg(&elf)
                .arg(&obj)
                .status()
                .is_ok_and(|s| s.success());
        assert!(
            ok,
            "the toolchain did not assemble and link the test source"
        );
        let s = read(&elf).unwrap();
        std::fs::remove_dir_all(&tmp).ok();
        let find = |n: &str| s.iter().find(|s| s.name == n).cloned();
        let main = find("_main").expect("_main");
        let leaf = find("_leaf").expect("_leaf");
        let counter = find("_counter").expect("_counter");
        assert_eq!((main.addr, main.kind), (0xffa0_0000, SymKind::Func));
        // LINK 0 (4 bytes), CALL (4), UNLINK (4), RTS (2), as bfin-elf-nm -S gives them
        assert_eq!(main.size, 14);
        assert_eq!((leaf.addr, leaf.size), (0xffa0_000e, 4));
        assert_eq!(
            (counter.addr, counter.size, counter.kind),
            (0xff80_0000, 4, SymKind::Data)
        );
    }
}
