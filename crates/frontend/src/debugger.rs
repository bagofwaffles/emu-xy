//! The debugger's panel (`docs/frontend.md`, "The debugger"): the command line, the parser of
//! its commands, the disassembly, and the sections the panel shows in place of the monitors
//! while the debugger is open (Ctrl+E).
//!
//! Everything here runs on the window's thread from what the emulator published
//! ([`DebugView`]: registers, code bytes around each pc, a memory view; the function names once,
//! `runner::Published::names`). The disassembly is the repository's own decoder
//! (`cpu_bf::decode`, `docs/decoder.md`), the symbols the board file's function tables
//! (`[names] functions`, `[os] functions`), nothing else: the debugger knows nothing of any
//! firmware.

use crate::debug::{
    reg_number, reg_value, CoreView, DebugCommand, DebugView, MemAt, ViewRequest, WatchPoint,
    WatchStop, STEP_MAX,
};
use crate::metrics::{CoreRun, Names};
use crate::runner::{Command, Status};
use crate::ui::{Row, Section};

/// Instructions shown before the pc.
pub const ASM_BEFORE: usize = 5;
/// Instructions shown from the pc on.
pub const ASM_AFTER: usize = 11;
/// The fewest lines the Code listing shrinks to when the panel is short (`ui::panel_debugger`).
pub const ASM_MIN: usize = 6;
/// The debugger's sections, in the panel's order (`fold NAME` takes a prefix of one).
pub const SECTIONS: [&str; 8] = [
    "Debugger",
    "Watches",
    "Timeline",
    "Registers",
    "Code",
    "Call stack",
    "History",
    "Memory",
];
/// Bytes per memory row.
pub const MEM_ROW: u32 = 16;
/// Memory rows shown.
pub const MEM_ROWS: u32 = 6;
/// Commands kept for Up and Down.
const HISTORY: usize = 50;

// The panel's colours (as `ui`'s).
const GREY: u32 = 0x0090_9398;
const WHITE: u32 = 0x00e4_e4e2;
const RED: u32 = 0x00e0_5050;
const AMBER: u32 = 0x00e0_b040;
const GREEN: u32 = 0x0050_d070;

/// The cores by number, as the debugger names them (the OP-1 Field has the first alone).
pub const CORE_NAMES: [&str; 2] = ["master", "slave"];

/// One instruction (or a word that does not decode) of the disassembly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsmLine {
    pub addr: u32,
    pub len: u8,
    /// The instruction's text, with the symbol of a branch's target.
    pub text: String,
    /// The function name at this address, when the tables name one.
    pub label: Option<String>,
}

/// The text of `addr` with its symbol: `name+0x1c`, `name`, or nothing without one.
pub fn symbol(names: &Names, addr: u32) -> Option<String> {
    let e = names.entry_of(addr)?;
    let n = names.name(e)?;
    Some(if e == addr {
        n.to_string()
    } else {
        format!("{n}+0x{:x}", addr - e)
    })
}

/// Decode the instruction at offset `off` of `code` (at `base`): its length and text, or a
/// 16-bit word shown as data when it does not decode.
fn decode_at(code: &[u8], base: u32, off: usize, names: &Names) -> (u8, String, bool) {
    let addr = base.wrapping_add(off as u32);
    match cpu_bf::decode::decode(&code[off..]) {
        Ok(insn) => {
            let mut text = cpu_bf::decode::format_insn(&insn, addr);
            let target = match insn.flow() {
                cpu_bf::decode::Flow::Jump(t)
                | cpu_bf::decode::Flow::Call(t)
                | cpu_bf::decode::Flow::CondJump { target: t, .. } => match t {
                    cpu_bf::decode::Target::PcRel(o) => Some(addr.wrapping_add(o as u32)),
                    cpu_bf::decode::Target::Abs(a) => Some(a),
                    _ => None,
                },
                _ => None,
            };
            if let Some(s) = target.and_then(|t| symbol(names, t)) {
                text.push_str(&format!("  <{s}>"));
            }
            (insn.len, text, true)
        }
        Err(_) => {
            let w = code
                .get(off..off + 2)
                .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
            (2, format!(".word 0x{w:04x}"), false)
        }
    }
}

/// The instruction boundaries from `start` (an offset in `code`) up to `pc_off`, if decoding
/// from there lands exactly on it with every instruction valid.
fn path_to(code: &[u8], start: usize, pc_off: usize) -> Option<Vec<usize>> {
    let mut at = start;
    let mut v = Vec::new();
    while at < pc_off {
        let insn = cpu_bf::decode::decode(code.get(at..)?).ok()?;
        v.push(at);
        at += usize::from(insn.len);
    }
    (at == pc_off).then_some(v)
}

/// About `before` instructions before `pc` and `after` from it, decoded from `code` (at
/// `base`). Blackfin instructions are 2, 4 or 8 bytes, so where an instruction before the pc
/// starts is found by decoding forward: from a named function's entry when one lies in the
/// bytes before the pc, else from the earliest even offset whose decoding lands on the pc with
/// every instruction valid (the longest run of context); with none, the listing starts at
/// the pc.
pub fn disassemble(
    base: u32,
    code: &[u8],
    pc: u32,
    before: usize,
    after: usize,
    names: &Names,
) -> Vec<AsmLine> {
    let Some(pc_off) = pc
        .checked_sub(base)
        .map(|o| o as usize)
        .filter(|&o| o < code.len())
    else {
        return Vec::new();
    };
    let entry = names
        .entry_of(pc)
        .filter(|&e| e >= base && e <= pc)
        .map(|e| (e - base) as usize);
    // instructions are halfword-aligned: only starts an even distance before the pc
    let first = pc_off % 2;
    let starts = entry.into_iter().chain((first..pc_off).step_by(2));
    let prior = starts
        .filter_map(|s| path_to(code, s, pc_off))
        .next()
        .unwrap_or_default();
    let mut offs: Vec<usize> = prior[prior.len().saturating_sub(before)..].to_vec();
    let mut at = pc_off;
    for _ in 0..after {
        if at + 2 > code.len() {
            break;
        }
        offs.push(at);
        let (len, _, _) = decode_at(code, base, at, names);
        at += usize::from(len);
    }
    offs.into_iter()
        .map(|o| {
            let addr = base.wrapping_add(o as u32);
            let (len, text, _) = decode_at(code, base, o, names);
            AsmLine {
                addr,
                len,
                text,
                label: names
                    .name(addr)
                    .map(str::to_string)
                    .filter(|_| names.entry_of(addr) == Some(addr)),
            }
        })
        .collect()
}

/// A core by name (`master`, `slave`, `core0`, `core1`; for `--break` also `0`, `1`).
pub fn core_of(s: &str, digits: bool) -> Option<u8> {
    match s.to_ascii_lowercase().as_str() {
        "master" | "core0" => Some(0),
        "slave" | "core1" => Some(1),
        "0" if digits => Some(0),
        "1" if digits => Some(1),
        _ => None,
    }
}

/// A hex address, `0x` optional.
pub fn hex(s: &str) -> Option<u32> {
    let t = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    (!t.is_empty() && t.len() <= 8)
        .then(|| u32::from_str_radix(t, 16).ok())
        .flatten()
}

/// A count: decimal, or hex with `0x`.
fn count(s: &str) -> Option<u32> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

/// The Debugger section's rows for a watchpoint stop: what was accessed, by which instruction,
/// the values, and where the core stands.
fn watch_rows(w: &WatchStop, names: &Names) -> Vec<(String, String)> {
    let sym = |a: u32| symbol(names, a).map_or(String::new(), |s| format!(" {s}"));
    let data = names
        .data_at(w.addr)
        .map_or(String::new(), |(n, o)| match o {
            0 => format!(" {n}"),
            o => format!(" {n}+0x{o:x}"),
        });
    let digits = 2 * usize::from(w.bytes);
    let value = |v: u64| format!("{v:0digits$x}");
    let values = match (w.store, w.old) {
        (true, Some(o)) => format!("{} -> {}", value(o), value(w.value)),
        (true, None) => format!("? -> {} (not RAM)", value(w.value)),
        (false, _) => format!("read {}", value(w.value)),
    };
    vec![
        (
            "access".into(),
            format!(
                "{} {:08x}{data}, {} byte{}",
                if w.store { "write" } else { "read" },
                w.addr,
                w.bytes,
                if w.bytes == 1 { "" } else { "s" }
            ),
        ),
        ("by".into(), format!("{:08x}{}", w.pc, sym(w.pc))),
        ("value".into(), values),
        ("now at".into(), format!("{:08x}{}", w.at, sym(w.at))),
    ]
}

/// `--break CORE:ADDR` (core `master`, `slave`, `0` or `1`; the address in hex).
pub fn parse_break(s: &str) -> Result<(u8, u32), String> {
    let (c, a) = s
        .split_once(':')
        .ok_or_else(|| format!("--break {s}: CORE:ADDR (master:8d001234)"))?;
    let core = core_of(c, true).ok_or_else(|| format!("--break {s}: core master or slave"))?;
    let addr = hex(a).ok_or_else(|| format!("--break {s}: a hex address"))?;
    Ok((core, addr))
}

/// What a command line asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Commands to send.
    Send(Vec<Command>),
    /// Select a core.
    Select(u8),
    /// Show memory of a core.
    Memory(u8, MemAt),
    /// Fold (`Some(true)`), open (`Some(false)`) or toggle (`None`) sections, by title.
    Fold(Vec<&'static str>, Option<bool>),
    /// Show the help.
    Help,
}

/// The help shown for `help`.
pub const HELP: [&str; 15] = [
    "s [CORE] [N]: step N instructions (pauses)   c: continue   p: pause",
    "b [CORE] LOC: breakpoint   d [CORE] [LOC]: delete (all without LOC)",
    "w [CORE] LOC [LEN] [r|w|rw]: watchpoint (4 bytes, w)   dw [CORE] [LOC]: delete",
    "x [CORE] LOC|REG: memory at LOC or following REG (sp, p0, ...)",
    "core CORE: select (master, slave; Tab)   LOC: hex, NAME or NAME+0xN",
    "Ctrl+E: debugger on/off   Escape: back to the device keys",
    "Ctrl+N: step   Ctrl+Space: pause/continue",
    "LEN: decimal or 0x hex; a data object's name watches its size",
    "watch NAME [CORE] LOC [WIDTH]: a watch in Watches   unwatch NAME",
    "reload (Ctrl+Shift+B): rebuild the board from its files, boot from reset",
    "rewind [SECONDS] (Ctrl+Shift+Left: 1 s): back in guest time (--rewind)",
    "rc (reverse-continue): back to the last breakpoint or watchpoint hit",
    "rs [CORE] (reverse-stepi): the core back one instruction (--rewind)",
    "fold NAME|all, unfold [NAME]: fold sections (or click a header); wheel: scroll",
    "goto TIME: back to TIME s of guest time (--rewind; or click the Timeline)",
];

/// What a click on the Timeline at `fx` across it (0 to 1) asks for: the stop drawn within
/// `room` of it (fractions of the width), else the time there; nothing at or after now.
pub fn timeline_click(t: &crate::rewind::Timeline, fx: f32, room: f32) -> Option<Command> {
    let (ns, pos) = match t.hit_near(fx, room) {
        Some((ns, pos)) => (ns, Some(pos)),
        None => (t.at(fx), None),
    };
    (ns < t.now_ns || pos.is_some()).then_some(Command::Debug(DebugCommand::Goto { ns, pos }))
}

/// The window's debugger state: open, the command line and its focus, the selected core and
/// the memory view, the names.
#[derive(Clone, Debug, Default)]
pub struct DebuggerUi {
    /// Shown in the panel.
    pub open: bool,
    /// The command line has the keyboard: no key reaches the device.
    pub focused: bool,
    /// The command line.
    pub line: String,
    history: Vec<String>,
    back: Option<usize>,
    /// The cores the unit has, once a view of them has come (0: not known).
    pub cores: u8,
    /// The selected core (steps, breakpoints and the code listing go to it).
    pub core: u8,
    /// The memory view's core and start.
    pub mem_core: u8,
    pub mem: Option<MemAt>,
    /// The function names (from the emulator, once).
    pub names: Names,
    /// Whether the names were asked for.
    pub names_asked: bool,
    /// The last command's output or error.
    pub note: Option<(String, u32)>,
    /// Show the help rows.
    pub help: bool,
    /// The sections folded (titles, as [`SECTIONS`] names them).
    pub folded: Vec<&'static str>,
    /// The panel should show the top of its sections (after `help`); the window takes it.
    pub to_top: bool,
}

/// `fold NAME` (toggle the section whose title starts with NAME; `all`: fold every one) and
/// `unfold [NAME]` (open it; every one without NAME).
fn fold_args(t: &[&str], fold: bool) -> Result<Action, String> {
    const USE: &str = "fold NAME | all, unfold [NAME]: debugger, watches, timeline, registers, \
                       code, call stack, history, memory";
    let name = t.join(" ").to_ascii_lowercase();
    if name.is_empty() {
        return if fold {
            Err(USE.into())
        } else {
            Ok(Action::Fold(SECTIONS.to_vec(), Some(false)))
        };
    }
    if name == "all" {
        return Ok(Action::Fold(SECTIONS.to_vec(), Some(fold)));
    }
    let title = SECTIONS
        .iter()
        .find(|s| s.to_ascii_lowercase().starts_with(&name))
        .ok_or_else(|| format!("{name}: not a section ({USE})"))?;
    Ok(Action::Fold(
        vec![title],
        if fold { None } else { Some(false) },
    ))
}

/// What a key did to the command line.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// Not the command line's (it has no focus).
    Ignored,
    /// The line changed (or nothing visible happened).
    Changed,
    /// The line was run: these commands go to the emulator.
    Run(Vec<Command>),
    /// The focus went back to the device.
    Unfocused,
}

fn key_char(name: &str, shift: bool) -> Option<char> {
    let c = match name {
        "Space" => ' ',
        "Minus" | "NumPadMinus" if shift => '_',
        "Minus" | "NumPadMinus" => '-',
        "Equal" if shift => '+',
        "NumPadPlus" => '+',
        "Equal" => '=',
        "Period" => '.',
        "Comma" => ',',
        "Semicolon" if shift => ':',
        "Semicolon" => ';',
        "Slash" | "NumPadSlash" => '/',
        n if n.len() == 1 => {
            let c = n.chars().next()?;
            if !c.is_ascii_alphabetic() {
                return None;
            }
            if shift {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        }
        n => {
            let d = n.strip_prefix("Key").or_else(|| n.strip_prefix("NumPad"))?;
            let d = d
                .chars()
                .next()
                .filter(|c| c.is_ascii_digit() && d.len() == 1)?;
            if shift && n.starts_with("Key") {
                // shifted digits: only what a command needs
                return None;
            }
            d
        }
    };
    Some(c)
}

impl DebuggerUi {
    pub fn new() -> DebuggerUi {
        DebuggerUi::default()
    }

    /// Whether section `title` is folded.
    pub fn is_folded(&self, title: &str) -> bool {
        self.folded.contains(&title)
    }

    /// Fold (`Some(true)`), open or toggle (`None`) section `title` (one of [`SECTIONS`];
    /// another is ignored).
    pub fn set_fold(&mut self, title: &str, fold: Option<bool>) {
        let Some(&t) = SECTIONS.iter().find(|s| **s == title) else {
            return;
        };
        let now = self.is_folded(t);
        if fold.unwrap_or(!now) {
            if !now {
                self.folded.push(t);
            }
        } else {
            self.folded.retain(|x| *x != t);
        }
    }

    /// What the emulator should read at each publish while open.
    pub fn request(&self) -> Option<ViewRequest> {
        self.open.then(|| ViewRequest {
            mem_core: self.mem_core,
            mem: self.mem.unwrap_or(MemAt::Reg(14)), // sp until another is chosen
            mem_len: MEM_ROW * MEM_ROWS,
        })
    }

    /// The names arrived.
    pub fn set_names(&mut self, names: Vec<crate::metrics::Sym>) {
        self.names = Names::from_symbols(names);
    }

    /// A key pressed while the command line has the focus (`crate::hostkeys` name; `shift` held).
    pub fn key(&mut self, name: &str, shift: bool) -> Edit {
        if !self.focused {
            return Edit::Ignored;
        }
        match name {
            "Escape" => {
                self.focused = false;
                Edit::Unfocused
            }
            "Enter" | "NumPadEnter" => {
                let line = std::mem::take(&mut self.line);
                self.back = None;
                if !line.trim().is_empty() && self.history.last() != Some(&line) {
                    self.history.push(line.clone());
                    if self.history.len() > HISTORY {
                        self.history.remove(0);
                    }
                }
                Edit::Run(self.run(&line))
            }
            "Backspace" => {
                self.line.pop();
                Edit::Changed
            }
            "Tab" => {
                let n = match self.cores {
                    0 => CORE_NAMES.len() as u8,
                    n => n,
                };
                self.core = (self.core + 1) % n;
                Edit::Changed
            }
            "Up" | "Down" => {
                if self.history.is_empty() {
                    return Edit::Changed;
                }
                let n = self.history.len();
                let i = match (name, self.back) {
                    ("Up", None) => Some(n - 1),
                    ("Up", Some(i)) => Some(i.saturating_sub(1)),
                    ("Down", Some(i)) if i + 1 < n => Some(i + 1),
                    _ => None,
                };
                self.back = i;
                self.line = i.map(|i| self.history[i].clone()).unwrap_or_default();
                Edit::Changed
            }
            n => {
                if let Some(c) = key_char(n, shift) {
                    if self.line.len() < 96 {
                        self.line.push(c);
                    }
                }
                Edit::Changed
            }
        }
    }

    /// A location: hex, a function name, or a name plus a hex offset.
    fn loc(&self, s: &str) -> Result<u32, String> {
        if let Some(a) = hex(s) {
            return Ok(a);
        }
        let (name, off) = match s.split_once('+') {
            Some((n, o)) => (n, hex(o).ok_or_else(|| format!("{o}: not a hex offset"))?),
            None => (s, 0),
        };
        self.names
            .find(name)
            .map(|a| a.wrapping_add(off))
            .ok_or_else(|| format!("{s}: not an address or a function name"))
    }

    /// Run a command line: the commands it sends (none on an error, which goes to the note).
    pub fn run(&mut self, line: &str) -> Vec<Command> {
        match self.parse(line) {
            Ok(Action::Send(c)) => {
                self.note = None;
                c
            }
            Ok(Action::Select(c)) => {
                self.core = c;
                self.note = None;
                Vec::new()
            }
            Ok(Action::Memory(c, at)) => {
                (self.mem_core, self.mem) = (c, Some(at));
                self.note = None;
                Vec::new()
            }
            Ok(Action::Help) => {
                self.help = !self.help;
                // the help is in the Debugger section, at the top
                self.folded.retain(|t| *t != "Debugger");
                self.to_top = true;
                Vec::new()
            }
            Ok(Action::Fold(titles, fold)) => {
                for t in titles {
                    self.set_fold(t, fold);
                }
                self.note = None;
                Vec::new()
            }
            Err(e) => {
                self.note = Some((e, RED));
                Vec::new()
            }
        }
    }

    /// Parse a command line (`HELP` lists the commands).
    pub fn parse(&self, line: &str) -> Result<Action, String> {
        let mut t: Vec<&str> = line.split_whitespace().collect();
        if t.is_empty() {
            return Ok(Action::Send(Vec::new()));
        }
        let cmd = t.remove(0).to_ascii_lowercase();
        // the panel's watches: the name comes before the core
        match cmd.as_str() {
            "fold" | "unfold" => return fold_args(&t, cmd == "fold"),
            "watch" => return self.parse_watch(&t),
            "unwatch" => {
                let [name] = t[..] else {
                    return Err("unwatch NAME".into());
                };
                return Ok(Action::Send(vec![Command::Debug(
                    DebugCommand::RemoveWatch {
                        name: name.to_string(),
                    },
                )]));
            }
            _ => {}
        }
        // an optional core first (`b slave 8d00`, or `b slave:8d00`)
        let mut core = self.core;
        if let Some(c) = t.first().and_then(|s| core_of(s, false)) {
            core = c;
            t.remove(0);
        } else if let Some((c, rest)) = t.first().and_then(|s| s.split_once(':')) {
            if let Some(c) = core_of(c, true) {
                core = c;
                t[0] = rest;
            }
        }
        let debug = |d| Ok(Action::Send(vec![Command::Debug(d)]));
        match cmd.as_str() {
            "help" | "h" | "?" => Ok(Action::Help),
            "c" | "cont" | "continue" => debug(DebugCommand::Continue),
            "p" | "pause" => Ok(Action::Send(vec![Command::SetPaused(true)])),
            "reload" => Ok(Action::Send(vec![Command::Reload])),
            "rewind" | "rw" | "back" => {
                let secs = match t.first() {
                    Some(n) => n
                        .parse::<f64>()
                        .ok()
                        .filter(|s| s.is_finite() && *s > 0.0 && *s <= 1e6)
                        .ok_or_else(|| format!("{n}: seconds of guest time, more than 0"))?,
                    None => 1.0,
                };
                debug(DebugCommand::Rewind {
                    ms: (secs * 1e3).round().max(1.0) as u64,
                })
            }
            "rc" | "reverse-continue" | "rcontinue" => debug(DebugCommand::ReverseContinue),
            "goto" | "g" => {
                let t = t.first().ok_or("goto TIME: seconds of guest time (4.25)")?;
                let secs = t
                    .trim_end_matches('s')
                    .parse::<f64>()
                    .ok()
                    .filter(|s| s.is_finite() && *s >= 0.0 && *s <= 1e6)
                    .ok_or_else(|| format!("{t}: seconds of guest time"))?;
                debug(DebugCommand::Goto {
                    ns: (secs * 1e9).round() as u64,
                    pos: None,
                })
            }
            "rs" | "rsi" | "reverse-stepi" => debug(DebugCommand::ReverseStep { core }),
            "s" | "si" | "step" | "stepi" => {
                let count = match t.first() {
                    Some(n) => n
                        .parse::<u32>()
                        .ok()
                        .filter(|&n| (1..=STEP_MAX).contains(&n))
                        .ok_or_else(|| format!("{n}: a count from 1 to {STEP_MAX}"))?,
                    None => 1,
                };
                debug(DebugCommand::Step { core, count })
            }
            "b" | "br" | "break" => {
                let l = t.first().ok_or("break: where (hex, NAME or NAME+0xN)")?;
                debug(DebugCommand::Break {
                    core,
                    addr: self.loc(l)?,
                })
            }
            "d" | "del" | "delete" => match t.first() {
                None => debug(DebugCommand::ClearBreaks),
                Some(l) => debug(DebugCommand::Unbreak {
                    core,
                    addr: self.loc(l)?,
                }),
            },
            "w" | "wp" | "watchpoint" => {
                let l = t.first().ok_or("w: where (hex, NAME or NAME+0xN)")?;
                let addr = self.loc(l)?;
                let mut len = None;
                let (mut load, mut store) = (false, true);
                for a in &t[1..] {
                    match a.to_ascii_lowercase().as_str() {
                        "r" => (load, store) = (true, false),
                        "w" => (load, store) = (false, true),
                        "rw" | "wr" => (load, store) = (true, true),
                        n if len.is_none() => {
                            len = Some(
                                count(n)
                                    .filter(|&n| n >= 1)
                                    .ok_or_else(|| format!("{n}: a length (bytes) or r, w, rw"))?,
                            )
                        }
                        n => return Err(format!("{n}: r, w or rw")),
                    }
                }
                // a data object's name without a length: the object
                let len = len.unwrap_or_else(|| {
                    self.names
                        .find_data(l)
                        .filter(|d| d.addr == addr && d.size > 0)
                        .map_or(4, |d| d.size)
                });
                debug(DebugCommand::Watch(WatchPoint {
                    core,
                    addr,
                    len,
                    load,
                    store,
                }))
            }
            "dw" | "delwatch" => match t.first() {
                None => debug(DebugCommand::ClearWatches),
                Some(l) => debug(DebugCommand::Unwatch {
                    core,
                    addr: self.loc(l)?,
                }),
            },
            "x" | "m" | "mem" => {
                let l = t.first().ok_or("x: where (hex, NAME or a register)")?;
                let at = match reg_number(l) {
                    Some(r) => MemAt::Reg(r),
                    None => MemAt::Addr(self.loc(l)?),
                };
                Ok(Action::Memory(core, at))
            }
            "core" => match t.first() {
                None => Ok(Action::Select((self.core + 1) % 2)),
                Some(_) if core != self.core => Ok(Action::Select(core)),
                Some(c) => core_of(c, true)
                    .map(Action::Select)
                    .ok_or_else(|| format!("{c}: master or slave")),
            },
            "master" | "slave" => Ok(Action::Select(core_of(&cmd, false).unwrap_or(0))),
            other => Err(format!("{other}: not a command (help lists them)")),
        }
    }

    /// `watch NAME [CORE] LOC [WIDTH]`: a watch in the Watches section (WIDTH 1, 2 or 4; by
    /// default 4, or a data object's size when LOC is its name and that is 1, 2 or 4).
    fn parse_watch(&self, t: &[&str]) -> Result<Action, String> {
        const USE: &str = "watch NAME [CORE] LOC [WIDTH]";
        let (&name, rest) = t.split_first().ok_or(USE)?;
        let (core, rest) = match rest.split_first() {
            Some((c, r)) if core_of(c, false).is_some() && !r.is_empty() => {
                (core_of(c, false).unwrap_or(0), r)
            }
            _ => (self.core, rest),
        };
        let (&l, rest) = rest.split_first().ok_or(USE)?;
        let addr = self.loc(l)?;
        let width = match rest {
            [] => self
                .names
                .find_data(l)
                .filter(|d| d.addr == addr && [1, 2, 4].contains(&d.size))
                .map_or(4, |d| d.size as u8),
            [w] => match count(w) {
                Some(n @ (1 | 2 | 4)) => n as u8,
                _ => return Err(format!("{w}: a width of 1, 2 or 4 bytes")),
            },
            _ => return Err(USE.into()),
        };
        Ok(Action::Send(vec![Command::Debug(DebugCommand::AddWatch {
            name: name.to_string(),
            core,
            addr,
            width,
        })]))
    }

    /// The panel's sections while open: the debugger's state and breakpoints; the registers
    /// of each core; the selected core's code; the memory view. The command line is
    /// [`DebuggerUi::footer`].
    pub fn sections(
        &self,
        view: Option<&DebugView>,
        s: &Status,
        watches: &[(String, String)],
    ) -> Vec<Section> {
        self.sections_sized(view, s, watches, (ASM_BEFORE, ASM_AFTER))
    }

    /// The rows kept at the panel's bottom while open: the last command's error or output,
    /// and the command line.
    pub fn footer(&self) -> Vec<Row> {
        let name = CORE_NAMES
            .get(usize::from(self.core))
            .copied()
            .unwrap_or("core");
        let mut rows = Vec::new();
        if let Some((n, c)) = &self.note {
            rows.push(Row::Text(n.clone(), *c));
        }
        rows.push(Row::Input(
            format!("{name} >"),
            self.line.clone(),
            self.focused,
        ));
        rows
    }

    /// [`DebuggerUi::sections`] with `code.0` instructions before the pc and `code.1` from it
    /// in the Code listing (`ui::panel_debugger` shortens it to fit the panel).
    pub fn sections_sized(
        &self,
        view: Option<&DebugView>,
        s: &Status,
        watches: &[(String, String)],
        code: (usize, usize),
    ) -> Vec<Section> {
        let mut out = self.sections_unfolded(view, s, watches, code);
        for sec in &mut out {
            sec.fold = Some(self.is_folded(&sec.title));
        }
        out
    }

    fn sections_unfolded(
        &self,
        view: Option<&DebugView>,
        s: &Status,
        watches: &[(String, String)],
        code_lines: (usize, usize),
    ) -> Vec<Section> {
        let mut out = Vec::new();
        let name = |c: u8| CORE_NAMES.get(usize::from(c)).copied().unwrap_or("core");
        // the state, the breakpoints, the command line
        let mut rows = Vec::new();
        let state = match (s.hit, s.paused, &s.stopped) {
            (_, _, Some(e)) => (format!("stopped: {e}"), RED),
            (None, _, None) if s.watch_hit.is_some() => {
                let w = s.watch_hit.as_ref().map_or(0, |w| w.core);
                (format!("{} at a watchpoint", name(w)), RED)
            }
            (Some((c, pc)), _, _) => (
                format!(
                    "{} at breakpoint {pc:08x}{}",
                    name(c),
                    symbol(&self.names, pc).map_or(String::new(), |s| format!(" {s}"))
                ),
                RED,
            ),
            (None, true, _) => ("paused".into(), AMBER),
            (None, false, _) => ("running".into(), GREEN),
        };
        rows.push(Row::Kv("state".into(), state.0, state.1));
        if let Some(g) = &s.gdb {
            // GDB has the run control; the breakpoints and watchpoints below are its
            rows.push(Row::Kv("gdb".into(), format!("{g}: use GDB to run"), AMBER));
        }
        let breaks = if s.breaks.is_empty() {
            "none".to_string()
        } else {
            s.breaks
                .iter()
                .map(|(c, a)| {
                    let sym = symbol(&self.names, *a).map_or(String::new(), |s| format!(" {s}"));
                    format!("{} {a:08x}{sym}", name(*c))
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        rows.push(Row::Kv("breakpoints".into(), breaks, WHITE));
        if let (Some(w), None, None) = (&s.watch_hit, s.hit, &s.stopped) {
            for (k, v) in watch_rows(w, &self.names) {
                rows.push(Row::Kv(k, v, RED));
            }
        }
        if !s.watchpoints.is_empty() {
            let list = s
                .watchpoints
                .iter()
                .map(|w| {
                    let sym = self
                        .names
                        .data_at(w.addr)
                        .map_or(String::new(), |(n, o)| match o {
                            0 => format!(" {n}"),
                            o => format!(" {n}+0x{o:x}"),
                        });
                    format!(
                        "{} {:08x}+{} {}{sym}",
                        name(w.core),
                        w.addr,
                        w.len,
                        w.kind()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            rows.push(Row::Kv("watchpoints".into(), list, WHITE));
        }
        if self.help {
            rows.extend(HELP.iter().map(|h| Row::Text(h.to_string(), GREY)));
        }
        out.push(Section {
            title: "Debugger".into(),
            rows,
            beside: false,
            fold: None,
        });
        // the watches (the board file's and those added with `watch`), as the monitors show them
        if !watches.is_empty() {
            out.push(Section {
                title: "Watches".into(),
                rows: watches
                    .iter()
                    .map(|(n, v)| Row::Kv(n.clone(), v.clone(), WHITE))
                    .collect(),
                beside: false,
                fold: None,
            });
        }
        // the rewind ring against guest time (`--rewind`): a click goes there
        if let Some(t) = &s.timeline {
            out.push(Section {
                title: "Timeline".into(),
                rows: vec![Row::Timeline(t.clone())],
                beside: false,
                fold: None,
            });
        }
        let v = match view {
            Some(v) if !v.cores.is_empty() => v,
            _ => {
                let why = if view.is_some() {
                    "this platform has no cores to show (the fake)"
                } else {
                    "waiting for the emulator"
                };
                out.push(Section {
                    title: "Registers".into(),
                    rows: vec![Row::Text(why.into(), GREY)],
                    beside: false,
                    fold: None,
                });
                return out;
            }
        };
        // the registers, a column per core
        let cols: Vec<Vec<Row>> = v.cores.iter().map(|c| register_rows(c, self)).collect();
        out.push(Section {
            title: "Registers".into(),
            rows: vec![Row::Columns(cols)],
            beside: false,
            fold: None,
        });
        // the selected core's code
        let mut code = Vec::new();
        if let Some(c) = v.cores.get(usize::from(self.core)) {
            let pc = c.regs.pc;
            code.push(Row::Head(
                c.name.to_uppercase(),
                format!(
                    "pc {pc:08x}{}",
                    symbol(&self.names, pc).map_or(String::new(), |s| format!(" {s}"))
                ),
            ));
            let (before, after) = code_lines;
            let lines = disassemble(c.code_at, &c.code, pc, before, after, &self.names);
            if lines.is_empty() {
                code.push(Row::Text("no code here (not RAM or ROM)".into(), GREY));
            }
            let bps: Vec<u32> = s
                .breaks
                .iter()
                .filter(|b| b.0 == self.core)
                .map(|b| b.1)
                .collect();
            for l in lines {
                if let Some(n) = &l.label {
                    code.push(Row::Text(format!("{n}:"), AMBER));
                }
                let mark = match (l.addr == pc, bps.contains(&l.addr)) {
                    (true, true) => "*>",
                    (true, false) => " >",
                    (false, true) => "* ",
                    (false, false) => "  ",
                };
                let color = if l.addr == pc { WHITE } else { GREY };
                code.push(Row::Asm(
                    mark.into(),
                    format!("{:08x}", l.addr),
                    l.text,
                    color,
                ));
            }
        }
        out.push(Section {
            title: "Code".into(),
            rows: code,
            beside: false,
            fold: None,
        });
        if let Some(c) = v.cores.get(usize::from(self.core)) {
            out.push(Section {
                title: "Call stack".into(),
                rows: stack_rows(c, &self.names),
                beside: false,
                fold: None,
            });
            if !c.history.is_empty() {
                out.push(Section {
                    title: "History".into(),
                    rows: history_rows(c, &self.names),
                    beside: false,
                    fold: None,
                });
            }
        }
        // the memory view
        let mut mem = Vec::new();
        if let Some(m) = &v.mem {
            let what = match self.mem.unwrap_or(MemAt::Reg(14)) {
                MemAt::Reg(r) => format!(
                    "at {}",
                    gdb::regs::NAMES.get(usize::from(r)).copied().unwrap_or("?")
                ),
                MemAt::Addr(_) => String::new(),
            };
            // the data object it is in, when an ELF names one
            let what = match self.names.data_at(m.addr) {
                Some((n, 0)) => format!("{what} {n}"),
                Some((n, off)) => format!("{what} {n}+0x{off:x}"),
                None => what,
            };
            mem.push(Row::Head(
                name(m.core).to_uppercase(),
                format!("{:08x} {what}", m.addr),
            ));
            match &m.bytes {
                Some(b) => {
                    for (i, row) in b.chunks(MEM_ROW as usize).enumerate() {
                        mem.push(Row::Mono(
                            hex_row(m.addr.wrapping_add(i as u32 * MEM_ROW), row),
                            WHITE,
                        ));
                    }
                }
                None => mem.push(Row::Text("not RAM or ROM".into(), GREY)),
            }
        }
        out.push(Section {
            title: "Memory".into(),
            rows: mem,
            beside: false,
            fold: None,
        });
        out
    }
}

/// A memory row: the address, the bytes in groups of four (in memory order), the ASCII.
pub fn hex_row(addr: u32, b: &[u8]) -> String {
    let mut s = format!("{addr:08x}  ");
    for (i, x) in b.iter().enumerate() {
        if i > 0 && i % 4 == 0 {
            s.push(' ');
        }
        s.push_str(&format!("{x:02x}"));
    }
    s.push_str("  ");
    s.extend(b.iter().map(|&x| {
        if (0x20..0x7f).contains(&x) {
            x as char
        } else {
            '.'
        }
    }));
    s
}

/// The selected core's call stack, best effort: the pc, RETS (the caller of a function that has
/// no frame of its own yet, or of a leaf), then the frame-pointer chain ([`crate::debug::unwind`])
/// with each return address's function, and why the chain ended.
pub fn stack_rows(c: &CoreView, names: &Names) -> Vec<Row> {
    let sym = |a: u32| symbol(names, a).map_or(String::new(), |s| format!("  {s}"));
    let mut rows = vec![Row::Head(
        c.name.to_uppercase(),
        "best effort: the FP chain (LINK frames)".into(),
    )];
    rows.push(Row::Mono(
        format!("#0  {:08x}{}", c.regs.pc, sym(c.regs.pc)),
        WHITE,
    ));
    rows.push(Row::Mono(
        format!("    {:08x}{}  (RETS)", c.regs.rets, sym(c.regs.rets)),
        GREY,
    ));
    for (i, f) in c.frames.iter().enumerate() {
        rows.push(Row::Mono(
            format!("#{:<2} {:08x}{}  fp {:08x}", i + 1, f.ret, sym(f.ret), f.fp),
            WHITE,
        ));
    }
    rows.push(Row::Text(format!("ends: {}", c.frames_end.text()), GREY));
    rows
}

/// The History section (`--history`, `crate::history`): the last instructions the core
/// executed, newest first, each with its symbol; `->` marks one after which control went
/// elsewhere than the next instruction (a branch taken, a call, a return, an event), to the
/// line above it.
pub fn history_rows(c: &CoreView, names: &Names) -> Vec<Row> {
    let mut rows = vec![Row::Head(
        c.name.to_uppercase(),
        "newest first; -> control went to the line above".into(),
    )];
    let h = &c.history;
    for (i, &(pc, len)) in h.iter().enumerate().rev() {
        let next = h.get(i + 1).map_or(c.regs.pc, |n| n.0);
        let jumped = len == 0 || pc.wrapping_add(u32::from(len)) != next;
        let sym = symbol(names, pc).unwrap_or_default();
        rows.push(Row::Asm(
            if jumped { "->" } else { "  " }.into(),
            format!("{pc:08x}"),
            sym,
            if jumped { WHITE } else { GREY },
        ));
    }
    rows
}

/// A core's registers as panel rows: two to a row.
fn register_rows(c: &CoreView, ui: &DebuggerUi) -> Vec<Row> {
    let r = &c.regs;
    let state = match c.run {
        CoreRun::Running => "running",
        CoreRun::Idle => "idle",
        CoreRun::Halted => "halted",
    };
    let sel = CORE_NAMES.get(usize::from(ui.core)) == Some(&c.name.as_str());
    let mut rows = vec![Row::Head(
        format!("{}{}", c.name.to_uppercase(), if sel { " *" } else { "" }),
        state.into(),
    )];
    let w = |n: &str| {
        let v = reg_number(n)
            .and_then(|i| reg_value(r, usize::from(i)))
            .unwrap_or(0);
        (n.to_uppercase(), format!("{v:08x}"))
    };
    let pairs: [[&str; 2]; 18] = [
        ["r0", "r1"],
        ["r2", "r3"],
        ["r4", "r5"],
        ["r6", "r7"],
        ["p0", "p1"],
        ["p2", "p3"],
        ["p4", "p5"],
        ["sp", "fp"],
        ["i0", "i1"],
        ["i2", "i3"],
        ["m0", "m1"],
        ["m2", "m3"],
        ["b0", "b1"],
        ["b2", "b3"],
        ["l0", "l1"],
        ["l2", "l3"],
        ["astat", "rets"],
        ["seqstat", "ipend"],
    ];
    for p in pairs {
        rows.push(Row::Cells(p.iter().map(|n| w(n)).collect()));
    }
    let acc = |a: u64| format!("{:02x}_{:08x}", (a >> 32) & 0xff, a as u32);
    rows.push(Row::Cells(vec![
        ("A0".into(), acc(r.a0)),
        ("A1".into(), acc(r.a1)),
    ]));
    rows.push(Row::Cells(vec![(
        "CYCLES".into(),
        format!("{}", r.cycles64()),
    )]));
    rows
}

/// The window's request after a change of the debugger's state: the view (or none), and the
/// names the first time it opens.
pub fn requests(ui: &mut DebuggerUi) -> Vec<Command> {
    let mut v = vec![Command::Debug(DebugCommand::View(ui.request()))];
    if ui.open && !std::mem::replace(&mut ui.names_asked, true) {
        v.push(Command::Debug(DebugCommand::SendNames));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small program (our own, assembled with the Blackfin+ GNU assembler from the source in
    /// the comments): 16-, 32- and 64-bit instructions and a call.
    fn program() -> Vec<u8> {
        let words: [u16; 13] = [
            0xe108, 0x2000, // P0.L = 0x2000;
            0xe148, 0x1fc0, // P0.H = 0x1fc0;
            0x6009, //         R1 = 1;
            0x9311, //         [P2] = R1;
            0xe300, 0x0004, // CALL 0x8 (pc-relative, to the RTS below)
            0x0000, //         NOP;
            0x0000, //         NOP;
            0x0010, //         RTS;
            0x0000, 0x0000, // NOP; NOP;
        ];
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn disassembly_finds_the_instructions_before_the_pc() {
        let code = program();
        let names = Names::new([(0x1000_0000, "start".into()), (0x1000_0014, "leaf".into())]);
        // pc at `[P2] = R1` (offset 10): the instructions before it are 4, 4 and 2 bytes
        let l = disassemble(0x1000_0000, &code, 0x1000_000a, 5, 4, &names);
        let addrs: Vec<u32> = l.iter().map(|l| l.addr - 0x1000_0000).collect();
        assert_eq!(addrs, [0, 4, 8, 0xa, 0xc, 0x10, 0x12]);
        assert_eq!(l[0].label.as_deref(), Some("start"));
        assert!(l[0].text.contains("p0.l"), "{}", l[0].text);
        assert!(l[3].text.contains("[p2] = r1"), "{}", l[3].text);
        // the call's target is named
        let call = l
            .iter()
            .find(|l| l.text.contains("call"))
            .expect("the call");
        assert!(call.text.contains("<leaf>"), "{}", call.text);
        // from the middle of the 32-bit P0.L: no start decodes onto it but itself
        let mid = disassemble(0x1000_0000, &code, 0x1000_0004, 5, 1, &names);
        assert_eq!(mid[0].addr, 0x1000_0000);
        assert_eq!(mid.last().map(|l| l.addr), Some(0x1000_0004));
        // a pc outside the bytes: nothing
        assert!(disassemble(0x1000_0000, &code, 0x2000_0000, 5, 5, &names).is_empty());
    }

    #[test]
    fn a_sized_function_ends_where_its_symbol_says() {
        use crate::metrics::{Sym, SymKind};
        let code = program();
        // `start` is 0x10 bytes (to the NOPs before the RTS): the call's target at 0x14 is
        // past it and no other symbol covers it
        let names = Names::from_symbols([Sym {
            addr: 0x1000_0000,
            size: 0x10,
            kind: SymKind::Func,
            name: "start".into(),
        }]);
        let l = disassemble(0x1000_0000, &code, 0x1000_000a, 5, 6, &names);
        let call = l.iter().find(|l| l.text.contains("call")).expect("call");
        assert!(!call.text.contains('<'), "{}", call.text);
        assert_eq!(symbol(&names, 0x1000_000f).as_deref(), Some("start+0xf"));
        assert_eq!(symbol(&names, 0x1000_0010), None);
        // the sized function's entry still starts the listing's decoding
        assert_eq!(l[0].label.as_deref(), Some("start"));
        // a data object's name is a location
        let mut ui = DebuggerUi::new();
        ui.set_names(vec![Sym {
            addr: 0xff80_0010,
            size: 4,
            kind: SymKind::Data,
            name: "_counter".into(),
        }]);
        assert_eq!(ui.loc("counter"), Ok(0xff80_0010));
        assert_eq!(ui.loc("_counter+0x2"), Ok(0xff80_0012));
    }

    #[test]
    fn symbols_and_locations() {
        let names = Names::new([(0x8000_0000, "main".into())]);
        assert_eq!(symbol(&names, 0x8000_0000).as_deref(), Some("main"));
        assert_eq!(symbol(&names, 0x8000_001c).as_deref(), Some("main+0x1c"));
        let mut ui = DebuggerUi::new();
        ui.names = Names::new([(0x8000_0000, "main".into())]);
        assert_eq!(ui.loc("main+0x10"), Ok(0x8000_0010));
        assert_eq!(ui.loc("0x11a00000"), Ok(0x11a0_0000));
        assert_eq!(ui.loc("ffa00000"), Ok(0xffa0_0000));
        assert!(ui.loc("nothing").is_err());
        assert_eq!(parse_break("slave:0x8d001234"), Ok((1, 0x8d00_1234)));
        assert_eq!(parse_break("0:ffa00000"), Ok((0, 0xffa0_0000)));
        assert!(parse_break("ffa00000").is_err());
        assert!(parse_break("left:1").is_err());
    }

    #[test]
    fn commands_parse() {
        let mut ui = DebuggerUi::new();
        ui.names = Names::new([(0x8000_0000, "main".into())]);
        let d = |c| Ok(Action::Send(vec![Command::Debug(c)]));
        assert_eq!(ui.parse("s"), d(DebugCommand::Step { core: 0, count: 1 }));
        assert_eq!(
            ui.parse("si slave 25"),
            d(DebugCommand::Step { core: 1, count: 25 })
        );
        assert_eq!(
            ui.parse("b main+0x4"),
            d(DebugCommand::Break {
                core: 0,
                addr: 0x8000_0004
            })
        );
        assert_eq!(
            ui.parse("b slave:8d001234"),
            d(DebugCommand::Break {
                core: 1,
                addr: 0x8d00_1234
            })
        );
        assert_eq!(ui.parse("d"), d(DebugCommand::ClearBreaks));
        assert_eq!(
            ui.parse("delete master 10"),
            d(DebugCommand::Unbreak {
                core: 0,
                addr: 0x10
            })
        );
        assert_eq!(ui.parse("c"), d(DebugCommand::Continue));
        assert_eq!(
            ui.parse("p"),
            Ok(Action::Send(vec![Command::SetPaused(true)]))
        );
        assert_eq!(ui.parse("x sp"), Ok(Action::Memory(0, MemAt::Reg(14))));
        assert_eq!(
            ui.parse("x slave 11a00000"),
            Ok(Action::Memory(1, MemAt::Addr(0x11a0_0000)))
        );
        assert_eq!(ui.parse("core slave"), Ok(Action::Select(1)));
        assert_eq!(ui.parse("slave"), Ok(Action::Select(1)));
        assert!(ui.parse("s 0").is_err());
        assert!(ui.parse("frobnicate").is_err());
        assert!(ui.parse("b").is_err());
        // a selected core is the default
        ui.core = 1;
        assert_eq!(ui.parse("s"), d(DebugCommand::Step { core: 1, count: 1 }));
    }

    #[test]
    fn watchpoint_commands_parse_and_show() {
        use crate::metrics::{Sym, SymKind};
        let mut ui = DebuggerUi::new();
        ui.set_names(vec![Sym {
            addr: 0xff80_0100,
            size: 12,
            kind: SymKind::Data,
            name: "_table".into(),
        }]);
        let d = |c| Ok(Action::Send(vec![Command::Debug(c)]));
        let wp = |core, addr, len, load, store| {
            d(DebugCommand::Watch(WatchPoint {
                core,
                addr,
                len,
                load,
                store,
            }))
        };
        assert_eq!(ui.parse("w ff800000"), wp(0, 0xff80_0000, 4, false, true));
        assert_eq!(
            ui.parse("w slave 0xff800000 2 r"),
            wp(1, 0xff80_0000, 2, true, false)
        );
        assert_eq!(
            ui.parse("wp ff800000 0x10 rw"),
            wp(0, 0xff80_0000, 16, true, true)
        );
        assert_eq!(ui.parse("w table"), wp(0, 0xff80_0100, 12, false, true));
        assert_eq!(ui.parse("w _table+0x4"), wp(0, 0xff80_0104, 4, false, true));
        assert!(ui.parse("w").is_err());
        assert!(ui.parse("w ff800000 0").is_err());
        assert!(ui.parse("w ff800000 4 x").is_err());
        assert_eq!(ui.parse("dw"), d(DebugCommand::ClearWatches));
        assert_eq!(
            ui.parse("dw slave table"),
            d(DebugCommand::Unwatch {
                core: 1,
                addr: 0xff80_0100
            })
        );
        // the Debugger section after a stop: the access, the instruction, the values
        let s = Status {
            paused: true,
            watchpoints: vec![WatchPoint {
                core: 0,
                addr: 0xff80_0100,
                len: 12,
                load: false,
                store: true,
            }],
            watch_hit: Some(WatchStop {
                core: 0,
                at: 0x1000_0008,
                pc: 0x1000_0006,
                addr: 0xff80_0104,
                bytes: 2,
                store: true,
                old: Some(0xbeef),
                value: 0x1234,
            }),
            ..Status::default()
        };
        let rows = format!("{:?}", ui.sections(None, &s, &[])[0].rows);
        // the panel watches: `watch NAME [CORE] LOC [WIDTH]`, `unwatch NAME`
        let add = |name: &str, core, addr, width| {
            d(DebugCommand::AddWatch {
                name: name.into(),
                core,
                addr,
                width,
            })
        };
        assert_eq!(
            ui.parse("watch tick slave 0x80001234 2"),
            add("tick", 1, 0x8000_1234, 2)
        );
        assert_eq!(
            ui.parse("watch tick 80001234"),
            add("tick", 0, 0x8000_1234, 4)
        );
        // a core's name as the watch's name
        assert_eq!(
            ui.parse("watch master master 10"),
            add("master", 0, 0x10, 4)
        );
        assert_eq!(ui.parse("watch master 10"), add("master", 0, 0x10, 4));
        assert!(ui.parse("watch tick 10 3").is_err());
        assert!(ui.parse("watch tick").is_err());
        assert_eq!(
            ui.parse("unwatch tick"),
            d(DebugCommand::RemoveWatch {
                name: "tick".into()
            })
        );
        assert!(ui.parse("unwatch").is_err());
        let w = [("tick".to_string(), "0012 (18)".to_string())];
        let secs = ui.sections(None, &s, &w);
        assert_eq!(secs[1].title, "Watches");
        assert!(format!("{:?}", secs[1].rows).contains("0012 (18)"));
        assert!(rows.contains("master at a watchpoint"), "{rows}");
        assert!(
            rows.contains("write ff800104 _table+0x4, 2 bytes"),
            "{rows}"
        );
        assert!(rows.contains("beef -> 1234"), "{rows}");
        assert!(rows.contains("10000006"), "{rows}");
        assert!(rows.contains("master ff800100+12 w _table"), "{rows}");
    }

    #[test]
    fn the_command_line_takes_keys_only_with_the_focus() {
        let mut ui = DebuggerUi::new();
        assert_eq!(ui.key("B", false), Edit::Ignored, "no focus: the device's");
        ui.focused = true;
        for (k, s) in [
            ("B", false),
            ("Space", false),
            ("M", false),
            ("A", false),
            ("I", false),
            ("N", false),
            ("Equal", true),
            ("Key0", false),
            ("X", false),
            ("Key4", false),
        ] {
            assert_eq!(ui.key(k, s), Edit::Changed);
        }
        assert_eq!(ui.line, "b main+0x4");
        ui.key("Backspace", false);
        ui.key("Key8", false);
        assert_eq!(ui.line, "b main+0x8");
        ui.names = Names::new([(0x8000_0000, "main".into())]);
        assert_eq!(
            ui.key("Enter", false),
            Edit::Run(vec![Command::Debug(DebugCommand::Break {
                core: 0,
                addr: 0x8000_0008
            })])
        );
        assert_eq!(ui.line, "");
        ui.key("Up", false);
        assert_eq!(ui.line, "b main+0x8", "history");
        ui.key("Down", false);
        assert_eq!(ui.line, "");
        ui.key("Tab", false);
        assert_eq!(ui.core, 1);
        assert_eq!(ui.key("Escape", false), Edit::Unfocused);
        assert!(!ui.focused);
        assert_eq!(ui.key("S", false), Edit::Ignored);
        // a bad line is a note, nothing sent
        ui.focused = true;
        ui.line = "zz".into();
        assert_eq!(ui.key("Enter", false), Edit::Run(vec![]));
        assert!(ui
            .note
            .as_ref()
            .is_some_and(|n| n.0.contains("not a command")));
    }

    #[test]
    fn fold_commands_and_the_footer() {
        let mut ui = DebuggerUi::new();
        assert_eq!(
            ui.parse("fold call"),
            Ok(Action::Fold(vec!["Call stack"], None))
        );
        assert_eq!(
            ui.parse("unfold mem"),
            Ok(Action::Fold(vec!["Memory"], Some(false)))
        );
        assert_eq!(
            ui.parse("fold all"),
            Ok(Action::Fold(SECTIONS.to_vec(), Some(true)))
        );
        assert_eq!(
            ui.parse("unfold"),
            Ok(Action::Fold(SECTIONS.to_vec(), Some(false)))
        );
        assert!(ui.parse("fold").is_err());
        assert!(ui.parse("fold zz").is_err());
        // `fold NAME` toggles, as a click on the header does
        assert!(ui.run("fold code").is_empty());
        assert!(ui.is_folded("Code"));
        ui.run("fold code");
        assert!(!ui.is_folded("Code"));
        ui.run("fold all");
        let secs = ui.sections(None, &Status::default(), &[]);
        assert!(secs.iter().all(|s| s.fold == Some(true)), "{secs:?}");
        // `help` opens the Debugger section and goes to the top
        ui.run("help");
        assert!(!ui.is_folded("Debugger") && ui.to_top);
        // the command line and the last error are the footer, not a section's
        ui.run("zz");
        let f = ui.footer();
        assert!(matches!(&f[0], Row::Text(t, _) if t.contains("not a command")));
        assert!(matches!(&f[1], Row::Input(p, _, false) if p == "master >"));
        let secs = ui.sections(None, &Status::default(), &[]);
        assert!(!format!("{secs:?}").contains("Input("));
    }

    #[test]
    fn memory_rows() {
        let b: Vec<u8> = (0x41..0x51).collect();
        assert_eq!(
            hex_row(0x1000, &b),
            "00001000  41424344 45464748 494a4b4c 4d4e4f50  ABCDEFGHIJKLMNOP"
        );
        assert_eq!(hex_row(0, &[0, 0x7f]), "00000000  007f  ..");
    }

    #[test]
    fn the_history_marks_where_control_went_elsewhere() {
        let names = Names::new([(0x1000, "f".to_string())]);
        let mut c = CoreView {
            name: "master".into(),
            history: vec![(0x1000, 2), (0x1002, 4), (0x2000, 2)],
            ..CoreView::default()
        };
        c.regs.pc = 0x2002;
        let rows = history_rows(&c, &names);
        let asm: Vec<(String, String, String)> = rows
            .iter()
            .filter_map(|r| match r {
                Row::Asm(m, a, s, _) => Some((m.clone(), a.clone(), s.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            asm,
            [
                ("  ".into(), "00002000".into(), "f+0x1000".into()),
                ("->".into(), "00001002".into(), "f+0x2".into()),
                ("  ".into(), "00001000".into(), "f".into()),
            ]
        );
    }
}
