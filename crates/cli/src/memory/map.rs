//! What is where: the functions, variables and sections of an ELF file, as ranges the timing
//! model's recorder adds up by, with everything that has no name in lines of its own.

use board::elf::Section;
use board::names::{Sym, SymKind};
use bus::memmap;
use cpu_bf::timing::waits::{Place, Span};

/// The memories, as a developer places things in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mem {
    L1Code,
    L1Data,
    L2,
    Ddr,
    Rom,
    Other,
}

impl Mem {
    pub fn of(addr: u32) -> Mem {
        let r = |r: &bus::memmap::Region| r.contains(addr);
        if r(&memmap::L1_INSTR) {
            Mem::L1Code
        } else if r(&memmap::L1_DATA_A) || r(&memmap::L1_DATA_B) || r(&memmap::L1_SCRATCH) {
            Mem::L1Data
        } else if r(&memmap::L2_SRAM) {
            Mem::L2
        } else if r(&memmap::DDR2) {
            Mem::Ddr
        } else if r(&memmap::BOOT_ROM) {
            Mem::Rom
        } else {
            Mem::Other
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mem::L1Code => "L1 code",
            Mem::L1Data => "L1 data",
            Mem::L2 => "L2",
            Mem::Ddr => "DDR2",
            Mem::Rom => "boot ROM",
            Mem::Other => "-",
        }
    }

    pub fn place(self) -> Place {
        match self {
            Mem::L1Code => Place::L1Code,
            Mem::L1Data => Place::L1Data,
            Mem::L2 => Place::L2,
            _ => Place::Ddr,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Code,
    Data,
    /// Memory without a name of its own: a heap, a stack, padding, what no section holds.
    Unnamed,
}

/// One line of the report: a function, a variable, or a stretch of memory without a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thing {
    pub name: String,
    pub kind: Kind,
    pub addr: u32,
    pub size: u32,
    pub mem: Mem,
    /// Its section in [`Map::sections`].
    pub section: Option<usize>,
}

/// The program's memory.
#[derive(Clone, Debug, Default)]
pub struct Map {
    pub things: Vec<Thing>,
    /// Disjoint; `id` indexes `things`.
    pub spans: Vec<Span>,
    pub sections: Vec<Section>,
    /// Made from an ELF file: sizes and sections are known, so moves can be suggested.
    pub sized: bool,
    /// The code the file holds, by address, to know the program in memory by.
    pub code: Vec<(u32, Vec<u8>)>,
}

/// The chip's memories by name, for what no section holds.
const REGIONS: [(&str, memmap::Region); 7] = [
    ("L1 code", memmap::L1_INSTR),
    ("L1 data A", memmap::L1_DATA_A),
    ("L1 data B", memmap::L1_DATA_B),
    ("L1 scratch", memmap::L1_SCRATCH),
    ("L2", memmap::L2_SRAM),
    ("boot ROM", memmap::BOOT_ROM),
    ("DDR2", memmap::DDR2),
];

/// Disjoint ranges from nested ones: the innermost holds its bytes. Sorted by start.
fn flatten(mut v: Vec<Span>) -> Vec<Span> {
    v.retain(|s| s.end > s.start);
    v.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end), s.id));
    let mut out: Vec<Span> = Vec::new();
    let mut open: Vec<(u32, u32)> = Vec::new();
    let mut at = 0u32;
    let mut put = |start: u32, end: u32, id: u32| {
        if end > start {
            out.push(Span { start, end, id });
        }
    };
    for s in v {
        while let Some(&(end, id)) = open.last() {
            if end > s.start {
                break;
            }
            put(at, end, id);
            at = at.max(end);
            open.pop();
        }
        if let Some(&(_, id)) = open.last() {
            put(at, s.start, id);
        }
        at = s.start;
        open.push((s.end, s.id));
    }
    while let Some((end, id)) = open.pop() {
        put(at, end, id);
        at = at.max(end);
    }
    out
}

/// The parts of `[start, end)` that `spans` (sorted, disjoint) leave out.
pub fn gaps(start: u32, end: u32, spans: impl Iterator<Item = (u32, u32)>) -> Vec<(u32, u32)> {
    let mut at = start;
    let mut out = Vec::new();
    for (s, e) in spans {
        if e <= at || s >= end {
            continue;
        }
        if s > at {
            out.push((at, s));
        }
        at = e;
    }
    if at < end {
        out.push((at, end));
    }
    out
}

impl Map {
    /// Whether the memory `read` returns holds this file's code: most of its words, as a program
    /// may patch itself. Another build of the same source has moved most of them.
    pub fn is_in(&self, read: impl Fn(u32, usize) -> Option<Vec<u8>>) -> bool {
        let (mut same, mut all) = (0, 0);
        for (addr, code) in &self.code {
            let Some(got) = read(*addr, code.len()) else {
                continue;
            };
            let (code, got) = (code.as_chunks::<4>().0, got.as_chunks::<4>().0);
            all += code.len();
            let words = code.iter().zip(got);
            same += words.filter(|(a, b)| a == b).count();
        }
        same * 4 >= all * 3
    }

    /// The map of an ELF file's sections and symbols.
    pub fn from_elf(sections: Vec<Section>, syms: &[Sym]) -> Map {
        let mut m = Map {
            sections,
            sized: true,
            ..Map::default()
        };
        let home = |addr: u32| {
            m.sections
                .iter()
                .position(|s| addr >= s.addr && addr - s.addr < s.size)
        };
        let mut placed: Vec<(usize, &Sym)> = syms
            .iter()
            .filter_map(|s| Some((home(s.addr)?, s)))
            .collect();
        placed.sort_by_key(|(k, s)| (s.addr, *k, s.kind));
        // One address, two names (a function and an object): the sized one.
        placed.dedup_by(|b, a| {
            let same = a.1.addr == b.1.addr;
            if same && a.1.size == 0 {
                *a = *b;
            }
            same
        });
        let mut spans = Vec::new();
        for (k, (sec, s)) in placed.iter().enumerate() {
            let sec_end = m.sections[*sec].addr + m.sections[*sec].size;
            let end = if s.size > 0 {
                s.addr.saturating_add(s.size).min(sec_end)
            } else {
                // No size: up to the next name.
                placed
                    .get(k + 1)
                    .map_or(sec_end, |(_, n)| n.addr.min(sec_end))
            };
            spans.push(Span {
                start: s.addr,
                end,
                id: m.things.len() as u32,
            });
            m.things.push(Thing {
                name: s.name.clone(),
                kind: match s.kind {
                    SymKind::Func => Kind::Code,
                    SymKind::Data => Kind::Data,
                },
                addr: s.addr,
                size: end - s.addr,
                mem: Mem::of(s.addr),
                section: Some(*sec),
            });
        }
        m.tell_apart();
        let mut spans = flatten(spans);
        for (k, s) in m.sections.iter().enumerate() {
            let left = gaps(
                s.addr,
                s.addr + s.size,
                spans.iter().map(|x| (x.start, x.end)),
            );
            let named = left != [(s.addr, s.addr + s.size)];
            let name = if named {
                format!("(unnamed, in {})", s.name)
            } else {
                format!("(all of {})", s.name)
            };
            add_unnamed(&mut m.things, &mut spans, name, Some(k), s.addr, &left);
            spans.sort_by_key(|s| s.start);
        }
        m.finish(spans);
        m
    }

    /// The map without an ELF file: the functions of `names` (address, name) up to the next one,
    /// everything else in blocks of 4 KB.
    pub fn from_names(names: &[(u32, String)]) -> Map {
        const BLOCK: u32 = 0x1000;
        let mut m = Map::default();
        let mut spans = Vec::new();
        for (k, (addr, name)) in names.iter().enumerate() {
            let most = addr.saturating_add(0x1_0000);
            let end = names.get(k + 1).map_or(most, |n| n.0.min(most));
            spans.push(Span {
                start: *addr,
                end,
                id: k as u32,
            });
            m.things.push(Thing {
                name: name.clone(),
                kind: Kind::Code,
                addr: *addr,
                size: end - addr,
                mem: Mem::of(*addr),
                section: None,
            });
        }
        m.tell_apart();
        let mut spans = flatten(spans);
        let named = spans.clone();
        for (_, r) in REGIONS {
            for b in 0..r.size / BLOCK {
                let base = r.base + b * BLOCK;
                let left = gaps(
                    base,
                    base + BLOCK,
                    named[named.partition_point(|s| s.end <= base)..]
                        .iter()
                        .take_while(|s| s.start < base + BLOCK)
                        .map(|s| (s.start, s.end)),
                );
                let name = format!("({base:#010x}, 4 KB)");
                add_unnamed(&mut m.things, &mut spans, name, None, base, &left);
            }
        }
        spans.sort_by_key(|s| s.start);
        m.spans = spans;
        m
    }

    /// What no section holds.
    fn finish(&mut self, mut spans: Vec<Span>) {
        for (name, r) in REGIONS {
            let left = gaps(
                r.base,
                r.end() as u32,
                self.sections.iter().map(|s| (s.addr, s.addr + s.size)),
            );
            if name == "boot ROM" {
                let name = "(boot ROM)".to_string();
                add_unnamed(&mut self.things, &mut spans, name, None, r.base, &left);
                continue;
            }
            // Each on its own, large ones by the megabyte: the address is all there is to say.
            const BLOCK: u32 = 1 << 20;
            for (a, b) in left {
                let mut at = a;
                while at < b {
                    let end = (at - at % BLOCK).saturating_add(BLOCK).min(b);
                    let name = format!("({at:#010x}, in no section)");
                    add_unnamed(&mut self.things, &mut spans, name, None, at, &[(at, end)]);
                    at = end;
                }
            }
        }
        spans.sort_by_key(|s| s.start);
        self.spans = spans;
    }

    /// Names that came up more than once get their address.
    fn tell_apart(&mut self) {
        let mut seen = std::collections::BTreeMap::new();
        for t in &self.things {
            *seen.entry(t.name.clone()).or_insert(0) += 1;
        }
        for t in &mut self.things {
            if seen.get(&t.name).is_some_and(|&n| n > 1) {
                t.name = format!("{}@{:#010x}", t.name, t.addr);
            }
        }
    }

    pub fn thing(&self, id: u32) -> Option<&Thing> {
        self.things.get(id as usize)
    }

    pub fn name(&self, id: u32) -> &str {
        self.thing(id).map_or("(elsewhere)", |t| t.name.as_str())
    }

    /// The range `what` names: `NAME` (a C name with or without its leading underscore, or
    /// `NAME@0xADDR` where two share it) or `0xSTART-0xEND`.
    pub fn find(&self, what: &str) -> Result<(u32, u32), String> {
        if let Some((a, b)) = what.split_once('-') {
            if let (Some(a), Some(b)) = (hex(a), hex(b)) {
                if b > a {
                    return Ok((a, b));
                }
                return Err(format!("{what}: the end is not after the start"));
            }
        }
        let named = |n: &str| {
            self.things
                .iter()
                .find(|t| t.kind != Kind::Unnamed && t.name == n)
        };
        if let Some(t) = named(what).or_else(|| named(&format!("_{what}"))) {
            return Ok((t.addr, t.addr + t.size));
        }
        let near: Vec<&str> = self
            .things
            .iter()
            .filter(|t| {
                let n = t.name.split('@').next().unwrap_or("");
                n == what || n.strip_prefix('_') == Some(what)
            })
            .map(|t| t.name.as_str())
            .collect();
        if near.is_empty() {
            Err(format!("no function or variable is called {what}"))
        } else {
            Err(format!("{what} is one of {}: say which", near.join(", ")))
        }
    }
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s.trim().strip_prefix("0x")?, 16).ok()
}

fn add_unnamed(
    things: &mut Vec<Thing>,
    spans: &mut Vec<Span>,
    name: String,
    section: Option<usize>,
    base: u32,
    left: &[(u32, u32)],
) {
    if left.is_empty() {
        return;
    }
    let id = things.len() as u32;
    spans.extend(left.iter().map(|&(start, end)| Span { start, end, id }));
    things.push(Thing {
        name,
        kind: Kind::Unnamed,
        addr: left[0].0,
        size: left.iter().map(|(a, b)| b - a).sum(),
        mem: Mem::of(base),
        section,
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn section(name: &str, addr: u32, size: u32, code: bool) -> Section {
        Section {
            name: name.into(),
            addr,
            size,
            code,
            loaded: code,
            offset: 0,
        }
    }

    pub(crate) fn sym(name: &str, addr: u32, size: u32, kind: SymKind) -> Sym {
        Sym {
            addr,
            size,
            kind,
            name: name.into(),
        }
    }

    fn at(m: &Map, addr: u32) -> &str {
        let k = m.spans.partition_point(|s| s.end <= addr);
        let s = m.spans[k];
        assert!((s.start..s.end).contains(&addr));
        m.name(s.id)
    }

    #[test]
    fn every_address_has_a_line() {
        use SymKind::{Data, Func};
        let m = Map::from_elf(
            vec![
                section(".text", 0x8000_0000, 0x100, true),
                section(".bss", 0x8000_1000, 0x1000, false),
                section(".heap", 0x8001_0000, 0x1000, false),
            ],
            &[
                sym("_main", 0x8000_0000, 0x40, Func),
                sym("_loop", 0x8000_0010, 0x10, Func),
                sym("_label", 0x8000_0080, 0, Func),
                sym("_buf", 0x8000_1000, 0x20, Data),
                sym("_tab", 0x8000_1100, 0x20, Data),
                sym("_tab", 0x8000_1200, 0x20, Data),
                sym("_abs", 0x1234, 4, Data),
            ],
        );
        assert!(m.spans.windows(2).all(|w| w[0].end <= w[1].start));
        assert_eq!(at(&m, 0x8000_0008), "_main");
        assert_eq!(at(&m, 0x8000_0018), "_loop");
        assert_eq!(at(&m, 0x8000_0030), "_main", "after the inner one");
        assert_eq!(at(&m, 0x8000_0050), "(unnamed, in .text)");
        assert_eq!(at(&m, 0x8000_00ff), "_label", "no size: to the end");
        assert_eq!(at(&m, 0x8000_1204), "_tab@0x80001200");
        assert_eq!(at(&m, 0x8001_0800), "(all of .heap)");
        assert_eq!(at(&m, 0x8123_4567), "(0x81200000, in no section)");
        assert_eq!(at(&m, 0x8001_1000), "(0x80011000, in no section)");
        assert_eq!(at(&m, 0x0800_0000), "(0x08000000, in no section)");
        assert_eq!(m.find("main"), Ok((0x8000_0000, 0x8000_0040)));
        assert_eq!(m.find("0x10-0x20"), Ok((0x10, 0x20)));
        assert!(m.find("tab").unwrap_err().contains("_tab@0x80001100"));
        assert!(m.find("nothing").is_err());
    }

    #[test]
    fn another_build_in_memory_is_noticed() {
        let code: Vec<u8> = (0..4000u32).flat_map(|k| (k / 4).to_le_bytes()).collect();
        let m = Map {
            code: vec![(0x100, code.clone())],
            ..Map::default()
        };
        assert!(m.is_in(|a, n| (a == 0x100).then(|| code[..n].to_vec())));
        let mut patched = code.clone();
        patched[100..200].fill(0xee);
        assert!(m.is_in(|_, _| Some(patched.clone())));
        let mut moved = vec![0; 64];
        moved.extend_from_slice(&code[..code.len() - 64]);
        assert!(!m.is_in(|_, _| Some(moved.clone())));
    }

    #[test]
    fn without_an_elf_the_rest_is_in_blocks() {
        let m = Map::from_names(&[(0x8000_0100, "f".into()), (0x8000_0200, "g".into())]);
        assert_eq!(at(&m, 0x8000_0180), "f");
        assert_eq!(at(&m, 0x8000_0000), "(0x80000000, 4 KB)");
        assert_eq!(at(&m, 0x0800_1004), "(0x08001000, 4 KB)");
        assert!(!m.sized);
    }
}
