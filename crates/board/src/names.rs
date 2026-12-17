//! The function name table `trace.log` is written from: the reference boot emulator logs
//! `names.get(pc)` for every executed address, where `names` is every function of the reference's
//! program (entry → name). The program's names come from the bootloader's function table (the part
//! after the last `::` is the function's name, the rest its namespaces), from the ROM routine table,
//! and from the entry, named `_start`. No function with only an auto-generated name is
//! executed on the "boot" and "hold" paths (checked against both runs' `trace.log`), so those three
//! sources are the whole table. Nothing here is from TE's images: the tables are the maintainers'
//! reference tables, read at run time.
//!
//! A spliced image (`patches.json`) adds the reference's bookkeeping: `new` maps an original entry
//! to its GCC body, which is logged under the original's name, and the trampoline at the original
//! entry is not logged twice (`lastTrampFor`).
//!
//! `[names] elf` adds an ELF file's symbols ([`crate::elf`], [`NameTable::add_symbols`]): its
//! functions join the names, and those with a size give `where_is` an exact range.

use crate::json::Json;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::Path;

/// A multiplicative hasher for `u32` addresses (lookups only; nothing iterates these maps).
#[derive(Default)]
pub struct AddrHasher(u64);

impl Hasher for AddrHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.0 = (u64::from(v) ^ self.0).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 7;
    }
}

/// A map keyed by address.
pub type AddrMap<V> = HashMap<u32, V, BuildHasherDefault<AddrHasher>>;

/// What a symbol of an ELF file names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SymKind {
    /// A function (`STT_FUNC`).
    Func,
    /// A data object (`STT_OBJECT`).
    Data,
}

/// A symbol: an address, a size (0 when the file gives none) and a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sym {
    pub addr: u32,
    pub size: u32,
    pub kind: SymKind,
    pub name: String,
}

/// The table.
#[derive(Default)]
pub struct NameTable {
    /// Original entries (the reference's program's functions).
    pub names: AddrMap<String>,
    /// Spliced bodies: new entry → the original's name.
    pub new_names: AddrMap<String>,
    /// Spliced: original entry → new body.
    pub tramp: AddrMap<u32>,
    /// Spliced: new body → original entry.
    pub untramp: AddrMap<u32>,
    /// Every named address, sorted, for `where`.
    sorted: Vec<(u32, String)>,
    /// The spliced blob `[lo, hi)` and its symbols (`patches.json` `syms`): the reference's `where`
    /// names a blob address `gcc:<sym>+off`.
    pub blob: Option<(u32, u32)>,
    blob_syms: Vec<(u32, String)>,
    /// Function sizes, where a symbol gave one (`[names] elf`).
    pub sizes: AddrMap<u32>,
    /// Data objects (`[names] elf`), sorted by address.
    pub data: Vec<Sym>,
}

impl NameTable {
    /// Build from the function table, the ROM table and the entry.
    pub fn load(
        functions_tsv: Option<&Path>,
        rom_tsv: Option<&Path>,
        entry: u32,
    ) -> Result<NameTable, String> {
        let mut t = NameTable::default();
        if let Some(p) = functions_tsv {
            let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
            for line in text.lines() {
                if line.starts_with('#') || line.trim().is_empty() {
                    continue;
                }
                let mut f = line.split('\t');
                let (Some(a), Some(n)) = (f.next(), f.next()) else {
                    continue;
                };
                let Ok(addr) = u32::from_str_radix(a.trim(), 16) else {
                    continue;
                };
                let short = n.rsplit("::").next().unwrap_or(n).trim();
                // `-` is the table's "no name" (the reference's program keeps its own name there,
                // which the reference does not log as a user function).
                if !short.is_empty() && short != "-" {
                    t.names.insert(addr, short.to_string());
                }
            }
        }
        if let Some(p) = rom_tsv {
            let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
            for line in text.lines() {
                if line.starts_with('#') || line.trim().is_empty() {
                    continue;
                }
                let mut f = line.split('\t');
                let (Some(a), Some(n)) = (f.next(), f.next()) else {
                    continue;
                };
                if let Ok(addr) = u32::from_str_radix(a.trim(), 16) {
                    if n.trim() != "-" && !n.trim().is_empty() {
                        t.names.insert(addr, n.trim().to_string());
                    }
                }
            }
        }
        t.names.insert(entry, "_start".to_string());
        t.finish();
        Ok(t)
    }

    /// Apply a spliced image's `patches.json` (`new`: original entry → new body; a C-only image
    /// is refused; the board runs the spliced one).
    pub fn apply_patches(&mut self, patches: &Json) -> Result<(), String> {
        if patches
            .get("conly")
            .and_then(Json::as_bool)
            .unwrap_or(false)
        {
            return Err("C-only images are not supported by the board yet".into());
        }
        if let Some(m) = patches.get("syms").and_then(Json::members) {
            let mut syms = Vec::new();
            for (a, n) in m {
                let a = u32::from_str_radix(a, 16).map_err(|e| format!("patches syms {a}: {e}"))?;
                syms.push((a, n.as_str().unwrap_or("").to_string()));
            }
            syms.sort();
            self.blob_syms = syms;
        }
        if let Some(m) = patches.get("new").and_then(Json::members) {
            for (o, n) in m {
                let o = u32::from_str_radix(o, 16).map_err(|e| format!("patches new {o}: {e}"))?;
                let n = n
                    .as_str()
                    .and_then(|s| u32::from_str_radix(s, 16).ok())
                    .ok_or_else(|| format!("patches new {o:08x}: bad body address"))?;
                self.tramp.insert(o, n);
                self.untramp.insert(n, o);
                let name = self
                    .names
                    .get(&o)
                    .cloned()
                    .unwrap_or_else(|| format!("{o:08x}"));
                self.new_names.insert(n, name);
            }
        }
        self.finish();
        Ok(())
    }

    /// Add an ELF file's symbols ([`crate::elf::read`]): each function's name (replacing a
    /// table's at the same address) and its size when it has one; data objects are kept apart.
    pub fn add_symbols(&mut self, syms: &[Sym]) {
        for s in syms {
            match s.kind {
                SymKind::Func => {
                    self.names.insert(s.addr, s.name.clone());
                    if s.size > 0 {
                        self.sizes.insert(s.addr, s.size);
                    } else {
                        self.sizes.remove(&s.addr);
                    }
                }
                SymKind::Data => self.data.push(s.clone()),
            }
        }
        self.data.sort_by_key(|d| d.addr);
        self.finish();
    }

    fn finish(&mut self) {
        let mut all: BTreeMap<u32, String> = BTreeMap::new();
        for (a, n) in self.names.iter().chain(self.new_names.iter()) {
            all.insert(*a, n.clone());
        }
        self.sorted = all.into_iter().collect();
    }

    /// The name of an original entry.
    pub fn name(&self, pc: u32) -> Option<&str> {
        self.names.get(&pc).map(String::as_str)
    }

    /// The reference's `names.getOrDefault(untramp.getOrDefault(pc, pc), hex(pc))` (the stub line).
    pub fn stub_name(&self, pc: u32) -> String {
        let orig = self.untramp.get(&pc).copied().unwrap_or(pc);
        self.names
            .get(&orig)
            .cloned()
            .unwrap_or_else(|| format!("{pc:x}"))
    }

    /// `name+offset` of the nearest named entry at or below `pc` (the reference's `where` uses the
    /// function containing `pc`; the nearest entry is the approximation without function
    /// bounds; it is not compared). An entry with a size (`[names] elf`) covers exactly
    /// `[entry, entry + size)`; one without, at most 64 KiB.
    pub fn where_is(&self, pc: u32) -> String {
        if let Some((lo, hi)) = self.blob {
            if pc >= lo && pc < hi {
                let i = self.blob_syms.partition_point(|(a, _)| *a <= pc);
                if let Some((a, n)) = i.checked_sub(1).map(|k| &self.blob_syms[k]) {
                    return format!("gcc:{n}+{:x}", pc - a);
                }
            }
        }
        let i = self.sorted.partition_point(|(a, _)| *a <= pc);
        match i.checked_sub(1).map(|k| &self.sorted[k]) {
            Some((a, n)) if pc.wrapping_sub(*a) < self.sizes.get(a).copied().unwrap_or(0x10000) => {
                format!("{n}+{:x}", pc - a)
            }
            _ => format!("{pc:x}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_namespaces_and_follows_patches() {
        let dir = std::env::temp_dir().join(format!("board-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("f.tsv");
        std::fs::write(
            &f,
            "# c\naddr\tname\tevidence\n11a00100\tComm::init\tx\n889f0000\tpoll\ty\n",
        )
        .unwrap();
        let r = dir.join("r.tsv");
        std::fs::write(&r, "# rom\n0402287c\trom_u32_mod\thigh\n").unwrap();
        let mut t = NameTable::load(Some(&f), Some(&r), 0x11a0_0000).unwrap();
        assert_eq!(t.name(0x11a0_0100), Some("init"));
        assert_eq!(t.name(0x889f_0000), Some("poll"));
        assert_eq!(t.name(0x0402_287c), Some("rom_u32_mod"));
        assert_eq!(t.name(0x11a0_0000), Some("_start"));
        assert_eq!(t.where_is(0x11a0_0104), "init+4");
        let p =
            Json::parse(r#"{"new": {"889f0000": "87c00010", "889f1000": "87c00020"}}"#).unwrap();
        t.apply_patches(&p).unwrap();
        assert_eq!(t.tramp.get(&0x889f_0000), Some(&0x87c0_0010));
        assert_eq!(
            t.new_names.get(&0x87c0_0010).map(String::as_str),
            Some("poll")
        );
        assert_eq!(
            t.new_names.get(&0x87c0_0020).map(String::as_str),
            Some("889f1000")
        );
        assert_eq!(t.stub_name(0x87c0_0010), "poll");
        assert_eq!(t.stub_name(0x1234), "1234");
        let c = Json::parse(r#"{"conly": true, "new": {}}"#).unwrap();
        assert!(t.apply_patches(&c).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn elf_symbols_join_the_tables_with_exact_ranges() {
        let mut t = NameTable::default();
        t.names.insert(0x1000, "tsv_fn".into());
        t.names.insert(0x2000, "old".into());
        t.finish();
        let f = |addr, size, name: &str| Sym {
            addr,
            size,
            kind: SymKind::Func,
            name: name.into(),
        };
        t.add_symbols(&[
            f(0x2000, 0x20, "_sized"),
            f(0x3000, 0, "_unsized"),
            Sym {
                addr: 0x8000,
                size: 4,
                kind: SymKind::Data,
                name: "_var".into(),
            },
        ]);
        assert_eq!(
            t.name(0x2000),
            Some("_sized"),
            "the ELF's name replaces the table's"
        );
        assert_eq!(t.where_is(0x201f), "_sized+1f");
        assert_eq!(t.where_is(0x2020), "2020", "past the size: no function");
        assert_eq!(
            t.where_is(0x3000 + 0xfff0),
            "_unsized+fff0",
            "unsized: the cap"
        );
        assert_eq!(t.where_is(0x1004), "tsv_fn+4");
        assert_eq!(t.data.len(), 1);
        assert!(t.name(0x8000).is_none(), "data is not a function");
    }
}
