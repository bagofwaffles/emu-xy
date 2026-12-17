//! The fixture model: what the fixture recorder writes (see `docs/fixtures.md`), loaded from JSON.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::json::{self, Value};

pub const VERSION: u64 = 1;

/// A run of bytes at an address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Range {
    pub addr: u32,
    pub bytes: Vec<u8>,
}

/// The program the fixtures of one track were taken from (`program.json`): its function entries
/// (every entry but the function under test and the case's `real` list is a stub) and memory blocks.
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub name: String,
    pub entries: HashSet<u32>,
    pub blocks: Vec<(String, u32, u32, bool)>,
}

/// The comparison rules of one function: the spec's options (the oracle's vocabulary) and what the
/// fixture derived from them. `raw` keeps the whole object for anything not modelled here.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub raw: Value,
    pub blob_range: (u32, u32),
    pub rom_entries: BTreeMap<u32, String>,
    pub rom_model: bool,
    pub real: Vec<u32>,
    pub str_ranges: Vec<(u32, u32)>,
    pub str_max: usize,
    pub str_empty: bool,
    pub ret_str: bool,
    pub arg_str_now: bool,
    pub mem_str_ptrs: bool,
    pub mem_frame_ptrs: bool,
    pub frame_bytes_frame_ptrs: bool,
    pub same_value_writes_ok: bool,
    pub own_stack_args: bool,
    pub frame_arg_bytes: HashMap<u32, Vec<i64>>,
    pub frame_arg_deref: HashMap<u32, Vec<(i64, i64, i64)>>,
    pub cycles_per_read: HashMap<u32, u64>,
    pub mmr_log: bool,
    pub mmr_log_core: bool,
    pub read_seq_log: bool,
    pub sys_log: bool,
    pub sys_imask: bool,
    pub cache_ops_nop: bool,
    pub cache_ops_log: bool,
    pub idle_log: bool,
    pub idle_halt: bool,
    pub emuexcpt_log: bool,
    pub spin_halt: bool,
    pub delay_loop_log: bool,
    pub call_seq_log: bool,
    pub preserve_regs: Vec<String>,
    pub regs_compared: Vec<String>,
    pub spin_regs: Vec<String>,
    pub defaults_applied: Vec<String>,
}

/// What a stubbed callee did at one call: the registers it set, the memory it wrote, the cycles it
/// consumed, whether it returned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Effect {
    pub r0: Option<u32>,
    pub r1: Option<u32>,
    pub cycles: u64,
    pub noreturn: bool,
    pub writes: Vec<Range>,
}

/// One stub call as the function oracle logs it, plus its recorded effect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallRec {
    pub pc: u32,
    pub args: Vec<u32>,
    /// per argument: the NUL-terminated bytes it pointed at (the string-pointer rule), or None
    pub content: Vec<Option<Vec<u8>>>,
    /// `frame_arg_bytes`: the bytes behind in-frame pointer arguments, when the rule applies
    pub frame_bytes: Option<Vec<Option<Vec<u8>>>>,
    /// `disk_write`: the bytes handed to the callee
    pub data: Option<Vec<u8>>,
    pub effect: Effect,
}

/// One modelled ROM routine call: inputs R0-R3, P0; outputs R0-R3, CC; the next PC; memory written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RomRec {
    pub pc: u32,
    pub op: String,
    pub step: u64,
    pub input: [u32; 5],
    pub output: [u32; 5],
    pub next: u32,
    pub writes: Vec<Range>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Return,
    Noreturn,
    Idle,
    Spin,
}

/// The observable result of a run: the oracle's `Run`, as recorded (the oracle) or as produced by
/// the runner (the candidate).
#[derive(Clone, Debug, Default)]
pub struct RunResult {
    /// "ok", or why the run did not complete (fault, runaway, ROM division by zero, ...)
    pub status: String,
    pub steps: u64,
    pub end: Option<End>,
    pub r0: u32,
    pub r1: u32,
    pub r0str: Option<Vec<u8>>,
    /// callee-saved registers, `regs_compared`, IMASK under `sys_log`, in order
    pub saved: Vec<(String, u64)>,
    pub preserve_bad: Vec<String>,
    pub oracle: Vec<String>,
    pub frame_ptrs: u64,
    /// final value of every byte written outside the frame (after the rules' exclusions)
    pub writes: BTreeMap<u32, u8>,
    /// `mem_str_ptrs`: written words that point at strings, with the string
    pub str_words: BTreeMap<u32, Vec<u8>>,
    /// the cache-op / MMR / system-instruction sequence
    pub seq: Vec<String>,
    pub calls: Vec<CallRec>,
    pub rom: Vec<RomRec>,
    /// replay only: reads of bytes the fixture did not provide
    pub unrecorded_reads: Vec<String>,
}

impl RunResult {
    pub fn noreturn(&self) -> bool {
        matches!(
            self.end,
            Some(End::Noreturn) | Some(End::Idle) | Some(End::Spin)
        )
    }

    pub fn idle_halt(&self) -> bool {
        matches!(self.end, Some(End::Idle) | Some(End::Spin))
    }

    pub fn saved(&self, name: &str) -> Option<u64> {
        self.saved.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
    }

    /// MMR bytes among the writes, the oracle's `W@addr=vv` list.
    pub fn mmr(&self) -> Vec<String> {
        self.writes
            .iter()
            .filter(|(a, _)| is_mmr(**a))
            .map(|(a, v)| format!("W@{:08x}={:02x}", a, v))
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Case {
    pub index: u64,
    pub status: String,
    /// the initial registers; every register not listed is zero
    pub regs: Vec<(String, u64)>,
    /// the function's argument words (R0-R2, then stack words), sizing the own-argument window
    pub args: usize,
    pub max_steps: u64,
    /// the case's own `real` list (replaces the rules'), or None
    pub real: Option<Vec<u32>>,
    pub read_seq: HashMap<u32, Vec<Vec<u8>>>,
    pub expect: Vec<Range>,
    pub expect_ret: Option<u32>,
    /// the case's own initial bytes (its `mem`, its stack arguments), loaded over `image`
    pub mem: Vec<Range>,
    pub result: Option<RunResult>,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture {
    pub track: String,
    pub function: String,
    pub entry: u32,
    pub program: String,
    pub ret_bits: u32,
    pub max_steps: u64,
    pub stack_top: u32,
    pub magic_ret: u32,
    pub frame_lo: u32,
    pub body_range: (u32, u32),
    pub body: Vec<u32>,
    pub rules: Rules,
    /// bytes of the program image that some compared case touched, with their initial values
    pub image: Vec<Range>,
    pub cases: Vec<Case>,
    pub coverage: Vec<u32>,
}

pub fn is_mmr(a: u32) -> bool {
    (0x2000_0000..0x3000_0000).contains(&a) || a >= 0xffc0_0000
}

// ---------------------------------------------------------------- loading

fn hex32(v: &Value, what: &str) -> Result<u32, String> {
    let s = v
        .as_str()
        .ok_or_else(|| format!("{}: not a hex string", what))?;
    let s = s.strip_prefix("0x").unwrap_or(s);
    u64::from_str_radix(s, 16)
        .map(|x| x as u32)
        .map_err(|_| format!("{}: bad hex {:?}", what, s))
}

fn hex64(v: &Value, what: &str) -> Result<u64, String> {
    let s = v
        .as_str()
        .ok_or_else(|| format!("{}: not a hex string", what))?;
    let s = s.strip_prefix("0x").unwrap_or(s);
    u64::from_str_radix(s, 16).map_err(|_| format!("{}: bad hex {:?}", what, s))
}

fn req<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    v.get(key).ok_or_else(|| format!("missing {:?}", key))
}

fn num(v: &Value, key: &str) -> Result<u64, String> {
    req(v, key)?
        .as_u64()
        .ok_or_else(|| format!("{}: not a number", key))
}

fn ranges(v: Option<&Value>) -> Result<Vec<Range>, String> {
    let mut out = Vec::new();
    if let Some(a) = v.and_then(Value::as_array) {
        for r in a {
            out.push(Range {
                addr: hex32(req(r, "addr")?, "addr")?,
                bytes: json::hex_bytes(req(r, "hex")?.as_str().unwrap_or(""))?,
            });
        }
    }
    Ok(out)
}

fn hex_list(v: Option<&Value>) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    if let Some(a) = v.and_then(Value::as_array) {
        for x in a {
            out.push(hex32(x, "list")?);
        }
    }
    Ok(out)
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn opt_bytes(v: &Value) -> Result<Option<Vec<u8>>, String> {
    if v.is_null() {
        Ok(None)
    } else {
        Ok(Some(json::hex_bytes(v.as_str().unwrap_or(""))?))
    }
}

fn bytes_list(v: Option<&Value>) -> Result<Vec<Option<Vec<u8>>>, String> {
    let mut out = Vec::new();
    if let Some(a) = v.and_then(Value::as_array) {
        for x in a {
            out.push(opt_bytes(x)?);
        }
    }
    Ok(out)
}

pub fn parse_rules(v: &Value) -> Result<Rules, String> {
    let br = req(v, "blob_range")?.as_array().ok_or("blob_range")?;
    let mut rules = Rules {
        raw: v.clone(),
        blob_range: (hex32(&br[0], "blob_range")?, hex32(&br[1], "blob_range")?),
        rom_model: v.flag("rom_model"),
        real: hex_list(v.get("real"))?,
        str_max: v.get("str_max").and_then(Value::as_u64).unwrap_or(64) as usize,
        str_empty: v.flag("str_empty"),
        ret_str: v.flag("ret_str"),
        arg_str_now: v.flag("arg_str_now"),
        mem_str_ptrs: v.flag("mem_str_ptrs"),
        mem_frame_ptrs: v.flag("mem_frame_ptrs"),
        frame_bytes_frame_ptrs: v.flag("frame_bytes_frame_ptrs"),
        same_value_writes_ok: v.flag("same_value_writes_ok"),
        own_stack_args: v.flag("own_stack_args"),
        mmr_log: v.flag("mmr_log"),
        read_seq_log: v.flag("read_seq_log"),
        sys_log: v.flag("sys_log"),
        cache_ops_nop: v.flag("cache_ops_nop"),
        cache_ops_log: v.flag("cache_ops_log"),
        idle_log: v.flag("idle_log"),
        emuexcpt_log: v.flag("emuexcpt_log"),
        spin_halt: v.flag("spin_halt"),
        delay_loop_log: v.flag("delay_loop_log"),
        call_seq_log: v.flag("call_seq_log"),
        preserve_regs: str_list(v.get("preserve_regs")),
        regs_compared: str_list(v.get("regs_compared")),
        spin_regs: str_list(v.get("spin_regs")),
        defaults_applied: str_list(v.get("defaults_applied")),
        ..Default::default()
    };
    rules.mmr_log_core = rules.mmr_log && v.flag("mmr_log_core");
    rules.idle_halt = rules.idle_log && v.flag("idle_halt");
    rules.sys_imask = rules.sys_log && !rules.regs_compared.iter().any(|r| r == "IMASK");
    if let Some(m) = v.get("rom_entries").and_then(Value::as_object) {
        for (k, op) in m {
            rules.rom_entries.insert(
                hex32(&Value::String(k.clone()), "rom_entries")?,
                op.as_str().unwrap_or("").to_string(),
            );
        }
    }
    if let Some(a) = v.get("str_ranges").and_then(Value::as_array) {
        for p in a {
            let p = p.as_array().ok_or("str_ranges")?;
            rules
                .str_ranges
                .push((hex32(&p[0], "str_ranges")?, hex32(&p[1], "str_ranges")?));
        }
    }
    if let Some(m) = v.get("frame_arg_bytes").and_then(Value::as_object) {
        for (k, l) in m {
            let sizes = l
                .as_array()
                .ok_or("frame_arg_bytes")?
                .iter()
                .map(|x| x.as_f64().unwrap_or(0.0) as i64)
                .collect();
            rules
                .frame_arg_bytes
                .insert(hex32(&Value::String(k.clone()), "frame_arg_bytes")?, sizes);
        }
    }
    if let Some(m) = v.get("frame_arg_deref").and_then(Value::as_object) {
        for (k, l) in m {
            let mut rs = Vec::new();
            for t in l.as_array().ok_or("frame_arg_deref")? {
                let t = t.as_array().ok_or("frame_arg_deref")?;
                let n = |i: usize| t.get(i).and_then(Value::as_f64).unwrap_or(0.0) as i64;
                rs.push((n(0), n(1), n(2)));
            }
            rules
                .frame_arg_deref
                .insert(hex32(&Value::String(k.clone()), "frame_arg_deref")?, rs);
        }
    }
    if let Some(m) = v.get("cycles_per_read").and_then(Value::as_object) {
        for (k, n) in m {
            rules.cycles_per_read.insert(
                hex32(&Value::String(k.clone()), "cycles_per_read")?,
                n.as_u64().unwrap_or(0),
            );
        }
    }
    Ok(rules)
}

fn parse_effect(v: Option<&Value>) -> Result<Effect, String> {
    let mut e = Effect::default();
    if let Some(v) = v {
        if let Some(x) = v.get("r0") {
            e.r0 = Some(hex32(x, "r0")?);
        }
        if let Some(x) = v.get("r1") {
            e.r1 = Some(hex32(x, "r1")?);
        }
        e.cycles = v.get("cycles").and_then(Value::as_u64).unwrap_or(0);
        e.noreturn = v.flag("noreturn");
        e.writes = ranges(v.get("writes"))?;
    }
    Ok(e)
}

pub fn parse_call(v: &Value) -> Result<CallRec, String> {
    Ok(CallRec {
        pc: hex32(req(v, "pc")?, "call pc")?,
        args: hex_list(v.get("args"))?,
        content: bytes_list(v.get("content"))?,
        frame_bytes: match v.get("frame_bytes") {
            Some(fb) if !fb.is_null() => Some(bytes_list(Some(fb))?),
            _ => None,
        },
        data: match v.get("data") {
            Some(d) => opt_bytes(d)?,
            None => None,
        },
        effect: parse_effect(v.get("effect"))?,
    })
}

pub fn parse_rom(v: &Value) -> Result<RomRec, String> {
    let five = |key: &str| -> Result<[u32; 5], String> {
        let l = hex_list(v.get(key))?;
        if l.len() != 5 {
            return Err(format!("rom {}: {} values", key, l.len()));
        }
        Ok([l[0], l[1], l[2], l[3], l[4]])
    };
    Ok(RomRec {
        pc: hex32(req(v, "pc")?, "rom pc")?,
        op: req(v, "op")?.as_str().unwrap_or("").to_string(),
        step: v.get("step").and_then(Value::as_u64).unwrap_or(0),
        input: five("in")?,
        output: five("out")?,
        next: hex32(req(v, "next")?, "rom next")?,
        writes: ranges(v.get("writes"))?,
    })
}

pub fn parse_result(v: &Value) -> Result<RunResult, String> {
    let mut r = RunResult {
        status: req(v, "status")?.as_str().unwrap_or("").to_string(),
        ..Default::default()
    };
    if r.status == "ok" {
        r.steps = num(v, "steps")?;
        r.end = Some(match req(v, "end")?.as_str().unwrap_or("") {
            "return" => End::Return,
            "noreturn" => End::Noreturn,
            "idle" => End::Idle,
            "spin" => End::Spin,
            other => return Err(format!("end: {:?}", other)),
        });
        r.r0 = hex32(req(v, "r0")?, "r0")?;
        r.r1 = hex32(req(v, "r1")?, "r1")?;
        r.r0str = match v.get("r0str") {
            Some(s) => opt_bytes(s)?,
            None => None,
        };
        if let Some(m) = v.get("saved").and_then(Value::as_object) {
            // keep the oracle's order: SAVED, regs_compared, IMASK; the object is sorted, so re-sort
            let mut saved: Vec<(String, u64)> = Vec::new();
            for (k, x) in m {
                saved.push((k.clone(), hex64(x, "saved")?));
            }
            r.saved = saved;
        }
        r.preserve_bad = str_list(v.get("preserve_bad"));
        r.oracle = str_list(v.get("oracle"));
        r.frame_ptrs = v.get("frame_ptrs").and_then(Value::as_u64).unwrap_or(0);
        for rg in ranges(v.get("writes"))? {
            for (i, b) in rg.bytes.iter().enumerate() {
                r.writes.insert(rg.addr.wrapping_add(i as u32), *b);
            }
        }
        if let Some(m) = v.get("str_words").and_then(Value::as_object) {
            for (k, s) in m {
                r.str_words.insert(
                    hex32(&Value::String(k.clone()), "str_words")?,
                    json::hex_bytes(s.as_str().unwrap_or(""))?,
                );
            }
        }
        r.seq = str_list(v.get("seq"));
    }
    if let Some(a) = v.get("calls").and_then(Value::as_array) {
        for c in a {
            r.calls.push(parse_call(c)?);
        }
    }
    if let Some(a) = v.get("rom").and_then(Value::as_array) {
        for x in a {
            r.rom.push(parse_rom(x)?);
        }
    }
    r.unrecorded_reads = str_list(v.get("unrecorded_reads"));
    Ok(r)
}

pub fn parse_case(v: &Value) -> Result<Case, String> {
    let mut c = Case {
        index: num(v, "index")?,
        status: req(v, "status")?.as_str().unwrap_or("").to_string(),
        ..Default::default()
    };
    if c.status != "ok" {
        return Ok(c);
    }
    if let Some(m) = v.get("regs").and_then(Value::as_object) {
        for (k, x) in m {
            c.regs.push((k.clone(), hex64(x, "regs")?));
        }
    }
    c.args = v.get("args").and_then(Value::as_u64).unwrap_or(0) as usize;
    c.max_steps = num(v, "max_steps")?;
    c.real = match v.get("real") {
        Some(l) => Some(hex_list(Some(l))?),
        None => None,
    };
    if let Some(m) = v.get("read_seq").and_then(Value::as_object) {
        for (k, l) in m {
            let mut vals = Vec::new();
            for x in l.as_array().ok_or("read_seq")? {
                vals.push(json::hex_bytes(x.as_str().unwrap_or(""))?);
            }
            c.read_seq
                .insert(hex32(&Value::String(k.clone()), "read_seq")?, vals);
        }
    }
    c.expect = ranges(v.get("expect"))?;
    c.expect_ret = match v.get("expect_ret") {
        Some(x) => Some(num_u32(x)?),
        None => None,
    };
    c.mem = ranges(v.get("mem"))?;
    c.result = match v.get("result") {
        Some(r) => Some(parse_result(r)?),
        None => None,
    };
    Ok(c)
}

/// The oracle's `num`: "0x.." hex, else decimal.
fn num_u32(v: &Value) -> Result<u32, String> {
    let s = v.as_str().ok_or("expect_ret: not a string")?.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16)
            .map(|x| x as u32)
            .map_err(|_| format!("bad number {:?}", s))
    } else {
        s.parse::<i64>()
            .map(|x| x as u32)
            .map_err(|_| format!("bad number {:?}", s))
    }
}

pub fn parse_fixture(v: &Value) -> Result<Fixture, String> {
    if num(v, "version")? != VERSION {
        return Err(format!(
            "fixture version {} (this runner reads {})",
            num(v, "version")?,
            VERSION
        ));
    }
    let br = req(v, "body_range")?.as_array().ok_or("body_range")?;
    let mut f = Fixture {
        track: v
            .get("track")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        function: req(v, "function")?.as_str().unwrap_or("").to_string(),
        entry: hex32(req(v, "entry")?, "entry")?,
        program: v
            .get("program")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        ret_bits: v.get("ret_bits").and_then(Value::as_u64).unwrap_or(32) as u32,
        max_steps: v
            .get("max_steps")
            .and_then(Value::as_u64)
            .unwrap_or(200_000),
        stack_top: hex32(req(v, "stack_top")?, "stack_top")?,
        magic_ret: hex32(req(v, "magic_ret")?, "magic_ret")?,
        frame_lo: hex32(req(v, "frame_lo")?, "frame_lo")?,
        body_range: (hex32(&br[0], "body_range")?, hex32(&br[1], "body_range")?),
        body: hex_list(v.get("body"))?,
        rules: parse_rules(req(v, "rules")?)?,
        image: ranges(v.get("image"))?,
        coverage: hex_list(v.get("coverage"))?,
        ..Default::default()
    };
    for c in req(v, "cases")?.as_array().ok_or("cases")? {
        f.cases.push(parse_case(c)?);
    }
    Ok(f)
}

pub fn parse_program(v: &Value) -> Result<Program, String> {
    let mut p = Program {
        name: v
            .get("program")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        ..Default::default()
    };
    for e in hex_list(v.get("entries"))? {
        p.entries.insert(e);
    }
    if let Some(a) = v.get("blocks").and_then(Value::as_array) {
        for b in a {
            p.blocks.push((
                b.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                hex32(req(b, "start")?, "block")?,
                hex32(req(b, "end")?, "block")?,
                b.flag("initialized"),
            ));
        }
    }
    Ok(p)
}

/// A replay result file (the reference replay's): per-case results in the fixture's result schema.
#[derive(Clone, Debug, Default)]
pub struct ResultFile {
    pub function: String,
    pub cases: Vec<(u64, Option<RunResult>)>,
    pub coverage: Vec<u32>,
}

pub fn parse_result_file(v: &Value) -> Result<ResultFile, String> {
    let mut rf = ResultFile {
        function: req(v, "function")?.as_str().unwrap_or("").to_string(),
        ..Default::default()
    };
    for c in req(v, "cases")?.as_array().ok_or("cases")? {
        let ix = num(c, "index")?;
        let r = match c.get("result") {
            Some(r) => Some(parse_result(r)?),
            None => None,
        };
        rf.cases.push((ix, r));
    }
    rf.coverage = hex_list(v.get("coverage"))?;
    Ok(rf)
}

// ---------------------------------------------------------------- writing results

fn ranges_value(rs: &[Range]) -> Value {
    Value::Array(
        rs.iter()
            .map(|r| {
                let mut m = BTreeMap::new();
                m.insert("addr".into(), Value::String(format!("{:08x}", r.addr)));
                m.insert("hex".into(), Value::String(json::to_hex(&r.bytes)));
                Value::Object(m)
            })
            .collect(),
    )
}

fn bytes_value(b: &Option<Vec<u8>>) -> Value {
    match b {
        Some(b) => Value::String(json::to_hex(b)),
        None => Value::Null,
    }
}

fn hex_value(v: u64) -> Value {
    Value::String(format!("{:x}", v))
}

/// The writes map as runs of consecutive addresses.
pub fn writes_to_ranges(w: &BTreeMap<u32, u8>) -> Vec<Range> {
    let mut out: Vec<Range> = Vec::new();
    for (a, v) in w {
        match out.last_mut() {
            Some(last) if last.addr.wrapping_add(last.bytes.len() as u32) == *a => {
                last.bytes.push(*v)
            }
            _ => out.push(Range {
                addr: *a,
                bytes: vec![*v],
            }),
        }
    }
    out
}

pub fn call_value(c: &CallRec) -> Value {
    let mut m = BTreeMap::new();
    m.insert("pc".into(), Value::String(format!("{:08x}", c.pc)));
    m.insert(
        "args".into(),
        Value::Array(c.args.iter().map(|a| hex_value(*a as u64)).collect()),
    );
    m.insert(
        "content".into(),
        Value::Array(c.content.iter().map(bytes_value).collect()),
    );
    if let Some(fb) = &c.frame_bytes {
        m.insert(
            "frame_bytes".into(),
            Value::Array(fb.iter().map(bytes_value).collect()),
        );
    }
    if let Some(d) = &c.data {
        m.insert("data".into(), Value::String(json::to_hex(d)));
    }
    let mut e = BTreeMap::new();
    if let Some(r0) = c.effect.r0 {
        e.insert("r0".into(), hex_value(r0 as u64));
    }
    if let Some(r1) = c.effect.r1 {
        e.insert("r1".into(), hex_value(r1 as u64));
    }
    if c.effect.cycles != 0 {
        e.insert("cycles".into(), Value::Number(c.effect.cycles as f64));
    }
    if c.effect.noreturn {
        e.insert("noreturn".into(), Value::Bool(true));
    }
    if !c.effect.writes.is_empty() {
        e.insert("writes".into(), ranges_value(&c.effect.writes));
    }
    m.insert("effect".into(), Value::Object(e));
    Value::Object(m)
}

pub fn rom_value(r: &RomRec) -> Value {
    let mut m = BTreeMap::new();
    m.insert("pc".into(), Value::String(format!("{:08x}", r.pc)));
    m.insert("op".into(), Value::String(r.op.clone()));
    m.insert("step".into(), Value::Number(r.step as f64));
    m.insert(
        "in".into(),
        Value::Array(r.input.iter().map(|v| hex_value(*v as u64)).collect()),
    );
    m.insert(
        "out".into(),
        Value::Array(r.output.iter().map(|v| hex_value(*v as u64)).collect()),
    );
    m.insert("next".into(), Value::String(format!("{:08x}", r.next)));
    if !r.writes.is_empty() {
        m.insert("writes".into(), ranges_value(&r.writes));
    }
    Value::Object(m)
}

pub fn result_value(r: &RunResult) -> Value {
    let mut m = BTreeMap::new();
    m.insert("status".into(), Value::String(r.status.clone()));
    if r.status == "ok" {
        m.insert("steps".into(), Value::Number(r.steps as f64));
        let end = match r.end {
            Some(End::Return) | None => "return",
            Some(End::Noreturn) => "noreturn",
            Some(End::Idle) => "idle",
            Some(End::Spin) => "spin",
        };
        m.insert("end".into(), Value::String(end.into()));
        m.insert("r0".into(), hex_value(r.r0 as u64));
        m.insert("r1".into(), hex_value(r.r1 as u64));
        if let Some(s) = &r.r0str {
            m.insert("r0str".into(), Value::String(json::to_hex(s)));
        }
        m.insert(
            "saved".into(),
            Value::Object(
                r.saved
                    .iter()
                    .map(|(k, v)| (k.clone(), hex_value(*v)))
                    .collect(),
            ),
        );
        m.insert(
            "preserve_bad".into(),
            Value::Array(
                r.preserve_bad
                    .iter()
                    .map(|s| Value::String(s.clone()))
                    .collect(),
            ),
        );
        m.insert(
            "oracle".into(),
            Value::Array(r.oracle.iter().map(|s| Value::String(s.clone())).collect()),
        );
        m.insert("frame_ptrs".into(), Value::Number(r.frame_ptrs as f64));
        m.insert("writes".into(), ranges_value(&writes_to_ranges(&r.writes)));
        if !r.str_words.is_empty() {
            m.insert(
                "str_words".into(),
                Value::Object(
                    r.str_words
                        .iter()
                        .map(|(k, v)| (format!("{:08x}", k), Value::String(json::to_hex(v))))
                        .collect(),
                ),
            );
        }
        m.insert(
            "seq".into(),
            Value::Array(r.seq.iter().map(|s| Value::String(s.clone())).collect()),
        );
    }
    m.insert(
        "calls".into(),
        Value::Array(r.calls.iter().map(call_value).collect()),
    );
    m.insert(
        "rom".into(),
        Value::Array(r.rom.iter().map(rom_value).collect()),
    );
    if !r.unrecorded_reads.is_empty() {
        m.insert(
            "unrecorded_reads".into(),
            Value::Array(
                r.unrecorded_reads
                    .iter()
                    .map(|s| Value::String(s.clone()))
                    .collect(),
            ),
        );
    }
    Value::Object(m)
}

/// A result file in the replay schema from the runner's own results.
pub fn result_file_value(
    function: &str,
    entry: u32,
    cases: &[(u64, Option<RunResult>)],
    coverage: &[u32],
) -> Value {
    let mut m = BTreeMap::new();
    m.insert("version".into(), Value::Number(VERSION as f64));
    m.insert("function".into(), Value::String(function.into()));
    m.insert("entry".into(), Value::String(format!("{:08x}", entry)));
    m.insert("mode".into(), Value::String("runner".into()));
    m.insert(
        "cases".into(),
        Value::Array(
            cases
                .iter()
                .map(|(ix, r)| {
                    let mut c = BTreeMap::new();
                    c.insert("index".into(), Value::Number(*ix as f64));
                    match r {
                        Some(r) => {
                            c.insert("result".into(), result_value(r));
                        }
                        None => {
                            c.insert("status".into(), Value::String("skip".into()));
                        }
                    }
                    Value::Object(c)
                })
                .collect(),
        ),
    );
    m.insert(
        "coverage".into(),
        Value::Array(
            coverage
                .iter()
                .map(|a| Value::String(format!("{:08x}", a)))
                .collect(),
        ),
    );
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_round_trip() {
        let mut r = RunResult {
            status: "ok".into(),
            steps: 3,
            end: Some(End::Return),
            r0: 7,
            ..Default::default()
        };
        r.saved.push(("R4".into(), 0x5a5a0001));
        r.writes.insert(0x1000, 1);
        r.writes.insert(0x1001, 2);
        r.writes.insert(0x1003, 3);
        r.seq.push("sys ssync".into());
        r.calls.push(CallRec {
            pc: 0x100,
            args: vec![1, 2, 3],
            content: vec![None, Some(b"hi".to_vec()), None],
            effect: Effect {
                r0: Some(0),
                writes: vec![Range {
                    addr: 0x2000,
                    bytes: vec![9],
                }],
                ..Default::default()
            },
            ..Default::default()
        });
        let v = result_value(&r);
        let back = parse_result(&json::parse(&v.to_json()).unwrap()).unwrap();
        assert_eq!(back.writes, r.writes);
        assert_eq!(back.calls, r.calls);
        assert_eq!(back.saved, r.saved);
        assert_eq!(back.seq, r.seq);
        assert_eq!(back.r0, 7);
        assert_eq!(writes_to_ranges(&r.writes).len(), 2);
    }
}
