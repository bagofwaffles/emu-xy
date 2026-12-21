//! The bootloader subset's acceptance test: replay a run's `mmr.log` from the reference boot
//! emulator through a `SystemBus` carrying this crate's devices and compare what the models answer
//! and emit with what the reference logged.
//!
//! `REF_RUN_DIR` names a directory of one of the reference runs
//! (`hold_ui3/orig`, `boot_real5/spliced`, `boot_real5/init_orig`); without it the test
//! prints `skipped` and returns (the logs come from TE's images and never enter this
//! repository). The run's configuration is read from `<run>.json` beside the directory
//! (`boot_run.py`'s output: `flash`, `inputs`, `mmr_init`, `read_or`, `read_and`, `dma_sid`,
//! `uart_peer`, `inject`, `spi0_answer`, `flash_id`, the time parameters), the end-of-run
//! memory dumps (`dump_<addr>.bin`) are loaded into RAM so that descriptor fetches and the
//! UART peer's reads of the TX buffers and the CRC table see memory where the run left it,
//! and the DMA/SPI0 capture streams are compared with the run's `spi0_tx.bin`,
//! `spi0_dma_tx.bin`, `uart0_tx.bin`, `uart1_tx.bin`.
//!
//! What is replayed, line by line, in the log's order:
//!
//! - every `w` is applied to the bus; every `r` is performed and the value the model
//!   returns is compared with the value the reference logged;
//! - every model line the reference's devices emitted is compared, in sequence, with what our
//!   devices emit; a line is matched when it is the next line our devices produced;
//! - lines that the reference's **core** or **step loop** produce (`interrupt`, `rti`, `idle`,
//!   `raise`, `delay`, `time-forced`, `stub`, `bootkernel`, `emuexcpt`, `event after blocked
//!   wait`) are not device lines: they drive the time policy (`idle`, `time-forced`) and the
//!   IVG11 check (`interrupt 11` must find IVG11 latched by the SEC) and are otherwise passed
//!   through;
//! - lines of the reference's **bridge responder** (`bridge req ...`, `bridge slave released`,
//!   `bridge reply short ...`) are the slave CPU's half of the SPI bridge, deliberately not
//!   ported (the slave is a real core in the emulator); its pin edges (`bridge pa6`,
//!   `bridge attention`) are injected into the GPIO model when the log shows them, and the
//!   GPIO's own line is compared;
//! - **device events** (`dma<n> done`, `timer<n> tick`, `uart<n> rx`) fire the matching
//!   pending event of our timeline when the log shows the line. The reference's event *timing*
//!   depends on instruction execution that the log does not carry (cycles per `CYCLES`
//!   read, the spin detector, the quiet fallback); its *order* and *content*, and every
//!   line an event cascades into, are compared. Whether our timeline had the event due by
//!   then is reported as a statistic, not a mismatch;
//! - `uart<n> peer frame` lines that no DMA transfer of ours produced are the reference's
//!   `inject` (unsolicited frames at a function's nth entry, which the log does not carry):
//!   the next injection of the run's configuration is fired and its line compared.
//!
//! Every mismatch is classified (`Class`), the per-device and per-register tables are
//! printed, and the test fails on any mismatch classed as a model bug. The comparison is not
//! loosened anywhere; the classes name what the replay cannot reproduce and why. A negative
//! control (`negative_control_wrong_status_default`) shows a deliberately wrong status
//! default is caught.

mod support;

use bus::{DeviceId, EventHandle, MemoryMap, SystemBus};
use cpu_api::snap::SnapRead;
use cpu_api::{Bus, Ivg, MmrEvent};
use devices::bootloader::{self, Config, UartPeerConfig};
use devices::dma;
use devices::gpio::{self, Gpio};
use devices::refboot::{spi0_waiting_after, spi_fifo_derived};
use devices::time::TimePolicy;
use devices::timer::Timer;
use devices::uart::Rule;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use support::json::{parse_hex_bytes, Json};
use trace::format::{parse_line, Entry};

/// Why a mismatch is not a model bug, or that it is one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    /// The model is wrong (or a default is): the test fails on these.
    ModelBug,
    /// The value depends on RAM contents at that moment of the run (DMA descriptors, the
    /// bytes a transfer sends, the UART ring), which the end-of-run dumps do not reproduce.
    RamDependent,
}

#[derive(Default)]
struct Counts {
    total: u64,
    matched: u64,
    missing: u64,
    extra: u64,
    /// Missing lines that follow from a RAM-dependent DMA descriptor (see `Derived`).
    derived: u64,
    samples: Vec<String>,
}

impl Counts {
    fn sample(&mut self, s: String) {
        if self.samples.len() < 6 {
            self.samples.push(s);
        }
    }
}

#[derive(Default)]
struct RegStats {
    reads: u64,
    read_mismatch: u64,
    /// Read mismatches that follow from a RAM-dependent DMA descriptor (see `Derived`).
    derived: u64,
    /// `STAT` read mismatches that are only the FIFO fields the reference does not model (see
    /// [`devices::refboot::spi_fifo_derived`]).
    fifo_derived: u64,
    writes: u64,
    samples: Vec<String>,
}

#[derive(Default)]
struct Report {
    lines: u64,
    reads: BTreeMap<(&'static str, u32), RegStats>,
    kinds: BTreeMap<String, Counts>,
    core_lines: BTreeMap<String, u64>,
    not_ported: BTreeMap<String, u64>,
    events_fired: u64,
    events_not_yet_due: u64,
    events_missing: u64,
    events_silent: u64,
    interrupt11: u64,
    interrupt11_unlatched: u64,
    interrupt11_derived: u64,
    captures: Vec<String>,
}

impl Report {
    fn kind(&mut self, k: &str) -> &mut Counts {
        self.kinds.entry(k.to_string()).or_default()
    }

    fn model_bugs(&self) -> u64 {
        let mut n = self.interrupt11_unlatched - self.interrupt11_derived;
        for ((dev, addr), r) in &self.reads {
            if class_of_read(dev, *addr) == Class::ModelBug {
                n += r.read_mismatch - r.derived - r.fifo_derived;
            }
        }
        for (k, c) in &self.kinds {
            if class_of_kind(k) == Class::ModelBug {
                n += c.missing - c.derived + c.extra;
            }
        }
        n
    }

    fn print(&self) {
        println!("lines replayed: {}", self.lines);
        println!("\n== per device");
        println!(
            "{:<10} {:>9} {:>9} {:>9}   {:>8} {:>8} {:>8} {:>8}",
            "device", "reads", "read!=", "writes", "lines", "match", "missing", "extra"
        );
        let mut per_dev: BTreeMap<&str, [u64; 7]> = BTreeMap::new();
        for ((dev, _), r) in &self.reads {
            let e = per_dev.entry(dev).or_default();
            e[0] += r.reads;
            e[1] += r.read_mismatch;
            e[2] += r.writes;
        }
        for (k, c) in &self.kinds {
            let e = per_dev.entry(device_of_kind(k)).or_default();
            e[3] += c.total;
            e[4] += c.matched;
            e[5] += c.missing;
            e[6] += c.extra;
        }
        for (d, e) in &per_dev {
            println!(
                "{:<10} {:>9} {:>9} {:>9}   {:>8} {:>8} {:>8} {:>8}",
                d, e[0], e[1], e[2], e[3], e[4], e[5], e[6]
            );
        }
        println!("\n== model lines by kind");
        for (k, c) in &self.kinds {
            println!(
                "{:<40} log {:>8} matched {:>8} missing {:>6} extra {:>6} derived {:>4}  [{:?}]",
                k,
                c.total,
                c.matched,
                c.missing,
                c.extra,
                c.derived,
                class_of_kind(k)
            );
            for s in &c.samples {
                println!("    {s}");
            }
        }
        println!("\n== registers with read mismatches");
        for ((dev, addr), r) in &self.reads {
            if r.read_mismatch > 0 {
                println!(
                    "{dev:<8} {addr:08x} reads {:>8} mismatches {:>6} (derived {}, fifo {})  [{:?}]",
                    r.reads,
                    r.read_mismatch,
                    r.derived,
                    r.fifo_derived,
                    class_of_read(dev, *addr)
                );
                for s in &r.samples {
                    println!("    {s}");
                }
            }
        }
        println!("\n== core/board lines passed through");
        for (k, n) in &self.core_lines {
            println!("{k:<30} {n:>8}");
        }
        println!("\n== Reference lines deliberately not ported (bridge responder)");
        for (k, n) in &self.not_ported {
            println!("{k:<30} {n:>8}");
        }
        println!(
            "\nevents fired on the log's say-so: {} (of which not yet due by our clock: {}); \
             silent fires: {}; event lines with no pending event of ours: {}",
            self.events_fired, self.events_not_yet_due, self.events_silent, self.events_missing
        );
        println!(
            "interrupt 11 lines: {} (IVG11 not latched by our SEC: {}; of those derived from a \
             RAM-dependent descriptor's missing INT flag: {})",
            self.interrupt11, self.interrupt11_unlatched, self.interrupt11_derived
        );
        println!("\n== mismatches derived from RAM-dependent DMA descriptors (not model bugs)");
        println!(
            "rule: when a descriptor-mode DMA line differs from the log (the descriptors are \
             fetched from RAM), that channel's completion may lack the INT flag the real \
             descriptor carried; until that source's SEC0_END, a missing `sec raise <sid>` of \
             exactly that channel's source, a CEC_SID read answering 0 where the log shows that \
             source, and an `interrupt 11` with nothing latched are counted here instead."
        );
        for (k, c) in &self.kinds {
            if c.derived > 0 {
                println!("{k:<40} derived {:>6}", c.derived);
            }
        }
        for ((dev, addr), r) in &self.reads {
            if r.derived > 0 {
                println!("{dev:<8} {addr:08x} reads derived {:>6}", r.derived);
            }
        }
        println!(
            "interrupt 11 unlatched, derived: {}",
            self.interrupt11_derived
        );
        println!("\n== SPI STAT FIFO fields the reference does not model (not model bugs)");
        println!(
            "rule: a SPI0/SPI2 STAT read that differs from the log only in RFE, TFF and (SPI0) \
             RFS, where ours is exactly what the HRM fields give from the log's own state: SPI2 \
             RFE set when the log's RFS is 0; SPI0 RFS 1 while the log's last TFIFO write has \
             not been read from RFIFO, else RFE (spi_fifo_derived)."
        );
        for ((dev, addr), r) in &self.reads {
            if r.fifo_derived > 0 {
                println!("{dev:<8} {addr:08x} reads fifo {:>6}", r.fifo_derived);
            }
        }
        for c in &self.captures {
            println!("{c}");
        }
        println!("\nmodel bugs: {}", self.model_bugs());
    }
}

fn device_of(addr: u32) -> &'static str {
    match addr {
        0x2000_4000..=0x2000_4fff | devices::sec::CEC_SID => "sec",
        0x2004_0000..=0x2004_017f => "gpio",
        0x2004_1000..=0x2004_11ff => "pint",
        0x2004_3000..=0x2004_31ff => "timer",
        0x2007_c000..=0x2009_1fff => "dma",
        0x2005_7000..=0x2005_70ff => "spi2",
        0x2005_5000..=0x2005_50ff => "spi0",
        0x2005_f000..=0x2005_f0ff | 0x2005_f400..=0x2005_f4ff => "uart",
        _ => "backing",
    }
}

fn device_of_kind(k: &str) -> &'static str {
    let head = k.split(' ').next().unwrap_or("");
    if head.starts_with("dma") {
        "dma"
    } else if head.starts_with("timer") {
        "timer"
    } else if head.starts_with("uart") {
        "uart"
    } else if head == "sec" {
        "sec"
    } else if head == "flash" {
        "spi2"
    } else if head == "spi0" {
        "spi0"
    } else if head == "bridge" {
        "gpio"
    } else if head == "(access" {
        "bus"
    } else {
        "?"
    }
}

/// A DMA ADDR_CUR/XCNT_CUR read depends on what the peer delivered into the ring, which
/// depends on frames read from RAM; everything else a device answers is the model's.
fn class_of_read(dev: &str, addr: u32) -> Class {
    if dev == "dma" && matches!(addr & 0xfff, dma::ADDR_CUR | dma::XCNT_CUR) {
        Class::RamDependent
    } else {
        Class::ModelBug
    }
}

fn class_of_kind(k: &str) -> Class {
    if k.contains("descriptor mode") || k.starts_with("uart peer frame") || k.starts_with("uart rx")
    {
        Class::RamDependent
    } else {
        Class::ModelBug
    }
}

/// The kind a model line is counted under.
fn kind_of(line: &str, dma_flow: &[u32; 22]) -> String {
    let mut it = line.split(' ');
    let head = it.next().unwrap_or("");
    if head == "r" || head == "w" {
        return "(access line in sequence)".into();
    }
    if let Some(n) = head
        .strip_prefix("dma")
        .and_then(|s| s.parse::<usize>().ok())
    {
        let rest = it.next().unwrap_or("");
        return if rest == "done" {
            "dma<n> done".into()
        } else if rest == "autobuffer" {
            "dma<n> autobuffer".into()
        } else if dma_flow.get(n).is_some_and(|f| *f >= 4) {
            "dma<n> transfer (descriptor mode)".into()
        } else {
            "dma<n> transfer (register mode)".into()
        };
    }
    if head.starts_with("timer") {
        return "timer<n> tick".into();
    }
    if head.starts_with("uart") {
        let w = it.next().unwrap_or("");
        return if w == "peer" {
            "uart peer frame".into()
        } else if line.contains("dropped") {
            "uart rx dropped".into()
        } else {
            "uart rx".into()
        };
    }
    if head == "sec" {
        return if line.ends_with("(masked)") {
            "sec raise (masked)".into()
        } else {
            "sec raise".into()
        };
    }
    if head == "flash" {
        return format!("flash {}", it.next().unwrap_or(""));
    }
    if head == "spi0" {
        return format!("spi0 {}", it.next().unwrap_or(""));
    }
    if head == "bridge" {
        return line
            .rsplit_once(' ')
            .map_or(line.to_string(), |(a, _)| a.to_string());
    }
    line.to_string()
}

enum LogLine {
    Access(Entry),
    Event(EventKind),
    PinEdge {
        port: u8,
        mask: u32,
        high: bool,
        label: &'static str,
    },
    PeerFrame,
    Core,
    Bridge,
    Device,
}

enum EventKind {
    DmaDone(u8),
    TimerTick(u32),
    UartRx,
}

fn classify(line: &str, entry: &Entry) -> LogLine {
    if !matches!(entry, Entry::Line(_)) {
        return LogLine::Access(entry.clone());
    }
    let mut it = line.split(' ');
    let head = it.next().unwrap_or("");
    let second = it.next().unwrap_or("");
    match head {
        "interrupt" | "rti" | "idle" | "raise" | "delay" | "time-forced" | "stub"
        | "bootkernel" | "emuexcpt" | "event" => LogLine::Core,
        "bridge" => match (second, it.next()) {
            ("pa6", Some(lv)) => LogLine::PinEdge {
                port: gpio::PORT_A,
                mask: 0x40,
                high: lv == "high",
                label: "bridge pa6",
            },
            ("attention", Some(lv)) => LogLine::PinEdge {
                port: gpio::PORT_C,
                mask: 0x20,
                high: lv == "high",
                label: "bridge attention",
            },
            _ => LogLine::Bridge,
        },
        _ if head.starts_with("dma") && second == "done" => {
            LogLine::Event(EventKind::DmaDone(head[3..].parse().unwrap_or(99)))
        }
        _ if head.starts_with("timer") && second == "tick" => {
            LogLine::Event(EventKind::TimerTick(head[5..].parse().unwrap_or(99)))
        }
        _ if head.starts_with("uart") && second == "rx" => LogLine::Event(EventKind::UartRx),
        _ if head.starts_with("uart") && second == "peer" => LogLine::PeerFrame,
        _ => LogLine::Device,
    }
}

/// A capture stream and the run file it is compared with.
type CaptureSink = (&'static str, Rc<RefCell<Vec<u8>>>);

struct Pending {
    due: u64,
    seq: u64,
    dev: DeviceId,
    token: u64,
}

fn pending_events(bus: &SystemBus) -> Vec<Pending> {
    let mut buf = Vec::new();
    bus.timeline().write_to(&mut buf).unwrap();
    let mut r = buf.as_slice();
    r.expect_tag(b"TIMELIN1", "timeline").unwrap();
    let _now = r.get_u64().unwrap();
    let _seq = r.get_u64().unwrap();
    let n = r.get_u64().unwrap();
    (0..n)
        .map(|_| {
            let due = r.get_u64().unwrap();
            let seq = r.get_u64().unwrap();
            let _core = r.get_u8().unwrap();
            let dev = DeviceId(r.get_u16().unwrap());
            let token = r.get_u64().unwrap();
            Pending {
                due,
                seq,
                dev,
                token,
            }
        })
        .collect()
}

fn handle(p: &Pending) -> EventHandle {
    let mut b = Vec::new();
    b.extend_from_slice(&p.due.to_le_bytes());
    b.extend_from_slice(&p.seq.to_le_bytes());
    EventHandle::read_from(&mut b.as_slice()).unwrap()
}

struct Replay {
    bus: SystemBus,
    out: Rc<RefCell<VecDeque<String>>>,
    ids: bootloader::Ids,
    policy: TimePolicy,
    cclk_hz: u64,
    report: Report,
    dma_flow: [u32; 22],
    injects: Vec<(u8, u8, u8, usize)>, // uart, swapped route, id, len
    next_inject: usize,
    latched: u16,
    lineno: u64,
    deferred: Vec<String>,
    /// Channel to SEC source (the run's `dma_sid`).
    dma_sid: BTreeMap<u8, u32>,
    /// Channels whose last descriptor-mode transfer line differed from the log.
    tainted: std::collections::BTreeSet<u8>,
    /// Sources whose raise may be missing because of a tainted channel's completion.
    derived_sids: std::collections::BTreeSet<u32>,
    /// Channels whose last completion came from a tainted descriptor list, until their next
    /// `STAT` write (see [`irqdone_derived`]).
    irqdone_derived: std::collections::BTreeSet<u8>,
    /// The log's SPI0 `TFIFO` write has not been read from `RFIFO` yet (see
    /// [`devices::refboot::spi_fifo_derived`]).
    spi0_waiting: bool,
}

/// A DMA `STAT` read that differs from the log only in IRQDONE, which the log has and we do not, on
/// a channel whose last completion came from a tainted descriptor list (a descriptor-mode transfer
/// line differed, so the descriptors were not the ones the real run fetched) and whose `STAT` has
/// not been written since. The model sets IRQDONE only when the descriptor asked for an interrupt
/// (HRM Table 19-30, `dma.rs`); DMA4/5's descriptors live in L1 scratch the OS overwrote before the
/// end dump, so the INT flag the real descriptor carried is unknown to the replay, and the log's
/// IRQDONE, with the `sec raise` lines already classed as derived, says it was set. Only IRQDONE,
/// only that channel, only until it is acknowledged: any other difference stays a model bug.
fn irqdone_derived(chs: &std::collections::BTreeSet<u8>, addr: u32, log: u64, ours: u64) -> bool {
    if !(dma::DMA_BASE..dma::DMA_BASE + 22 * dma::CH_STRIDE).contains(&addr)
        || addr % dma::CH_STRIDE != dma::STAT
    {
        return false;
    }
    let ch = ((addr - dma::DMA_BASE) / dma::CH_STRIDE) as u8;
    let irq = u64::from(dma::STAT_IRQDONE);
    chs.contains(&ch) && log ^ ours == irq && log & irq != 0
}

fn dma_channel_of_line(line: &str) -> Option<u8> {
    line.strip_prefix("dma")?.split(' ').next()?.parse().ok()
}

fn sid_of_raise(line: &str) -> Option<u32> {
    let s = line.strip_prefix("sec raise ")?;
    u32::from_str_radix(s.split(' ').next()?, 16).ok()
}

impl Replay {
    fn poll(&mut self) {
        if let Some(l) = self.bus.poll_irq() {
            self.latched |= l.rose;
        }
    }

    fn sync_clock(&mut self) {
        let now = self.policy.now_ns(self.cclk_hz);
        if now > self.bus.timeline().now() {
            self.bus.timeline_mut().set_now(now);
        }
    }

    /// Our next emitted line should be `line`; match it, counting what is out of place.
    fn match_line(&mut self, line: &str) {
        let kind = kind_of(line, &self.dma_flow);
        let lineno = self.lineno;
        let pos = self.out.borrow().iter().take(8).position(|l| l == line);
        match pos {
            Some(pos) => {
                let extras: Vec<String> = self.out.borrow_mut().drain(..pos).collect();
                for e in extras {
                    let k = kind_of(&e, &self.dma_flow);
                    if k.contains("descriptor mode") {
                        if let Some(ch) = dma_channel_of_line(&e) {
                            self.tainted.insert(ch);
                        }
                    }
                    let c = self.report.kind(&k);
                    c.extra += 1;
                    c.sample(format!("line {lineno}: ours (extra) `{e}` before `{line}`"));
                }
                self.out.borrow_mut().pop_front();
                let c = self.report.kind(&kind);
                c.total += 1;
                c.matched += 1;
            }
            None => {
                let ours = self.out.borrow().front().cloned();
                self.missing(
                    line,
                    &format!(
                        "ours next: {}",
                        ours.map_or("(nothing)".to_string(), |o| format!("`{o}`"))
                    ),
                );
            }
        }
    }

    /// A log line our devices did not produce: count it, taint a descriptor-mode channel,
    /// and apply the derivation rule for a `sec raise` of a tainted channel's source.
    fn missing(&mut self, line: &str, why: &str) {
        let kind = kind_of(line, &self.dma_flow);
        let lineno = self.lineno;
        if kind.contains("descriptor mode") {
            if let Some(ch) = dma_channel_of_line(line) {
                self.tainted.insert(ch);
            }
        }
        let derived = kind == "sec raise"
            && sid_of_raise(line).is_some_and(|s| self.derived_sids.contains(&s));
        let c = self.report.kind(&kind);
        c.total += 1;
        c.missing += 1;
        if derived {
            c.derived += 1;
        } else {
            c.sample(format!("line {lineno}: log `{line}`, {why}"));
        }
    }

    fn access(&mut self, e: &Entry) {
        let access_line = match *e {
            Entry::Read { addr, width, value } => {
                let dev = device_of(addr);
                let got = self.bus.read(addr, width);
                self.policy.on_read(self.lineno, addr, true);
                let st = self.report.reads.entry((dev, addr)).or_default();
                st.reads += 1;
                let fifo = got
                    .as_ref()
                    .is_ok_and(|&v| spi_fifo_derived(addr, value, v, self.spi0_waiting));
                self.spi0_waiting = spi0_waiting_after(self.spi0_waiting, false, addr);
                let derived = addr == devices::sec::CEC_SID
                    && got == Ok(0)
                    && self.derived_sids.contains(&(value as u32))
                    || got
                        .as_ref()
                        .is_ok_and(|&v| irqdone_derived(&self.irqdone_derived, addr, value, v));
                match got {
                    Ok(v) if v == value => {}
                    Ok(_) if fifo => {
                        st.read_mismatch += 1;
                        st.fifo_derived += 1;
                    }
                    Ok(_) if derived => {
                        st.read_mismatch += 1;
                        st.derived += 1;
                    }
                    Ok(v) => {
                        st.read_mismatch += 1;
                        if st.samples.len() < 4 {
                            st.samples.push(format!(
                                "line {}: r {addr:08x}/{} log {value:x} ours {v:x}",
                                self.lineno,
                                width.bytes()
                            ));
                        }
                    }
                    Err(f) => {
                        st.read_mismatch += 1;
                        if st.samples.len() < 4 {
                            st.samples.push(format!(
                                "line {}: r {addr:08x}/{} log {value:x} ours fault {f:?}",
                                self.lineno,
                                width.bytes()
                            ));
                        }
                    }
                }
                let v = got.unwrap_or(0);
                format!("r {addr:08x}/{}={v:x}", width.bytes())
            }
            Entry::Write { addr, width, value } => {
                let dev = device_of(addr);
                if dev == "dma" && addr & 0xfff == dma::CFG {
                    let ch = ((addr - dma::DMA_BASE) / dma::CH_STRIDE) as usize;
                    self.dma_flow[ch] = (value as u32 >> 12) & 7;
                    if value & 1 != 0 {
                        self.tainted.remove(&(ch as u8));
                    }
                }
                if dev == "dma" && addr % dma::CH_STRIDE == dma::STAT {
                    let ch = ((addr - dma::DMA_BASE) / dma::CH_STRIDE) as u8;
                    self.irqdone_derived.remove(&ch);
                }
                if addr == devices::sec::END {
                    self.derived_sids.remove(&(value as u32));
                }
                self.spi0_waiting = spi0_waiting_after(self.spi0_waiting, true, addr);
                let _ = self.bus.write(addr, width, value);
                self.policy.on_write(self.lineno, true);
                self.report.reads.entry((dev, addr)).or_default().writes += 1;
                format!("w {addr:08x}/{}={value:x}", width.bytes())
            }
            Entry::Line(_) => unreachable!(),
        };
        self.sync_clock();
        self.poll();
        // for a read, the device's lines come before the access line: they are the log's
        // deferred lines
        let deferred = std::mem::take(&mut self.deferred);
        if matches!(e, Entry::Read { .. }) {
            for d in deferred {
                self.match_line(&d);
            }
        } else {
            for d in deferred {
                self.missing(&d, "not produced before a write");
            }
        }
        self.match_line(&access_line);
    }

    fn fire(&mut self, p: &Pending) -> bool {
        let h = handle(p);
        assert!(self.bus.timeline_mut().cancel(h));
        if p.due > self.bus.timeline().now() {
            self.report.events_not_yet_due += 1;
            self.bus.timeline_mut().set_now(p.due);
            self.policy.set_time(
                self.policy
                    .time()
                    .max(bus::clock::ns_to_cycles_ceil(p.due, self.cclk_hz)),
            );
        }
        let before = self.out.borrow().len();
        self.bus.fire(p.dev, p.token);
        self.poll();
        self.report.events_fired += 1;
        self.out.borrow().len() > before
    }

    fn event(&mut self, kind: EventKind, line: &str) {
        // the matching pending events, earliest first; a silent one (a stopped timer's
        // stale tick) is fired and the next tried
        for _ in 0..16 {
            let pending = pending_events(&self.bus);
            let found = pending.into_iter().find(|p| match kind {
                EventKind::DmaDone(ch) => {
                    p.dev == self.ids.dma
                        && matches!(dma::Token::decode(p.token), Some(dma::Token::Done { ch: c, .. }) if c == ch)
                }
                EventKind::TimerTick(t) => p.dev == self.ids.timer && Timer::token_timer(p.token) == t,
                EventKind::UartRx => {
                    p.dev == self.ids.dma && matches!(dma::Token::decode(p.token), Some(dma::Token::Rx(_)))
                }
            });
            let Some(p) = found else {
                self.report.events_missing += 1;
                break;
            };
            if self.fire(&p) {
                if let EventKind::DmaDone(ch) = kind {
                    if self.tainted.contains(&ch) {
                        self.irqdone_derived.insert(ch);
                        if let Some(&sid) = self.dma_sid.get(&ch) {
                            self.derived_sids.insert(sid);
                        }
                    }
                }
                break;
            }
            self.report.events_silent += 1;
        }
        self.match_line(line);
    }

    fn pin_edge(&mut self, port: u8, mask: u32, high: bool, label: &str, line: &str) {
        let l = self.ids.input_labels[label];
        self.bus
            .fire(self.ids.gpio, Gpio::input_token(port, mask, high, l));
        self.poll();
        self.match_line(line);
    }

    fn peer_frame(&mut self, line: &str) {
        if self.out.borrow().is_empty() {
            // an injection: `uart<n> peer frame <route> <id> +<len>`
            let f: Vec<&str> = line.split(' ').collect();
            let u: u8 = f[0][4..].parse().unwrap_or(0);
            let route = u8::from_str_radix(f[3], 16).unwrap_or(0);
            let id = u8::from_str_radix(f[4], 16).unwrap_or(0);
            let len: usize = f[5][1..].parse().unwrap_or(0);
            let next = self.injects[self.next_inject..]
                .iter()
                .position(|i| *i == (u, route, id, len))
                .map(|k| self.next_inject + k);
            if let Some(i) = next {
                self.next_inject = i + 1;
                self.bus
                    .fire(self.ids.dma, dma::Token::Inject(i as u32).encode());
                self.poll();
            }
        }
        self.match_line(line);
    }

    fn core(&mut self, line: &str) {
        let head = line.split(' ').next().unwrap_or("");
        *self.report.core_lines.entry(head.to_string()).or_default() += 1;
        match head {
            "idle" => {
                self.policy.on_idle(self.lineno);
                self.sync_clock();
            }
            "time-forced" => {
                self.policy
                    .set_time(self.policy.time() + self.policy.forced_tick);
                self.sync_clock();
            }
            "interrupt" => {
                let lv: u8 = line
                    .split(' ')
                    .nth(1)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                if lv == Ivg::SEC.level() {
                    self.report.interrupt11 += 1;
                    if self.latched & Ivg::SEC.bit() == 0 {
                        self.report.interrupt11_unlatched += 1;
                        if !self.derived_sids.is_empty() {
                            self.report.interrupt11_derived += 1;
                        }
                    }
                    self.latched &= !Ivg::SEC.bit();
                }
            }
            _ => {}
        }
    }

    fn line(&mut self, text: &str) {
        self.lineno += 1;
        self.report.lines += 1;
        let entry = parse_line(text);
        match classify(text, &entry) {
            LogLine::Access(e) => self.access(&e),
            LogLine::Event(k) => self.event(k, text),
            LogLine::PinEdge {
                port,
                mask,
                high,
                label,
            } => self.pin_edge(port, mask, high, label, text),
            LogLine::PeerFrame => self.peer_frame(text),
            LogLine::Core => self.core(text),
            LogLine::Bridge => {
                let k = kind_of(text, &self.dma_flow);
                *self.report.not_ported.entry(k).or_default() += 1;
            }
            LogLine::Device => {
                if self.out.borrow().is_empty() {
                    self.deferred.push(text.to_string());
                } else {
                    self.match_line(text);
                }
            }
        }
    }

    fn finish(mut self, run_dir: &Path, caps: &[CaptureSink]) -> Report {
        let leftovers: Vec<String> = self.out.borrow_mut().drain(..).collect();
        for d in std::mem::take(&mut self.deferred) {
            self.missing(&d, "at the end, not produced");
        }
        for e in leftovers {
            let k = kind_of(&e, &self.dma_flow);
            let c = self.report.kind(&k);
            c.extra += 1;
            c.sample(format!("ours (extra) `{e}` at the end"));
        }
        for (name, cap) in caps {
            let path = run_dir.join(name);
            let line = match fs::read(&path) {
                Ok(want) => {
                    let got = cap.borrow();
                    let common = want
                        .iter()
                        .zip(got.iter())
                        .take_while(|(a, b)| a == b)
                        .count();
                    format!(
                        "{name}: run {} bytes, ours {} bytes, {}",
                        want.len(),
                        got.len(),
                        if want.len() == got.len() && common == want.len() {
                            "identical".to_string()
                        } else {
                            format!("identical for the first {common} bytes")
                        }
                    )
                }
                Err(_) => format!("{name}: not in the run directory"),
            };
            self.report.captures.push(line);
        }
        self.report
    }
}

fn run_dir() -> Option<PathBuf> {
    let d = std::env::var_os("REF_RUN_DIR")?;
    let p = PathBuf::from(d);
    if p.join("mmr.log").is_file() {
        Some(p)
    } else {
        eprintln!("skipped: REF_RUN_DIR={} has no mmr.log", p.display());
        None
    }
}

fn load_cfg(run: &Path) -> Option<Json> {
    let name = run.file_name()?.to_str()?;
    let path = run.parent()?.join(format!("{name}.json"));
    let text = fs::read_to_string(path).ok()?;
    Json::parse(&text).ok()
}

/// Build the bus and the devices for a run, returning the replay state. `mutate` may alter
/// the bus after the configuration (the negative control).
fn build(
    run: &Path,
    cfg: Option<&Json>,
    mutate: impl FnOnce(&mut SystemBus),
) -> (Replay, Vec<CaptureSink>) {
    let mut bus = SystemBus::new(bus::CoreId(0), MemoryMap::bf703());
    let out: Rc<RefCell<VecDeque<String>>> = Rc::new(RefCell::new(VecDeque::new()));
    let o = out.clone();
    bus.set_mmr_hook(Some(Box::new(move |e: &MmrEvent<'_>| {
        o.borrow_mut().push_back(trace::format::format_event(e));
    })));
    // the end-of-run dumps
    if let Ok(rd) = fs::read_dir(run) {
        let mut dumps: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("dump_") && n.ends_with(".bin"))
            })
            .collect();
        dumps.sort();
        for p in dumps {
            let name = p.file_name().unwrap().to_str().unwrap();
            let addr = u32::from_str_radix(&name[5..13], 16).unwrap();
            let data = fs::read(&p).unwrap();
            if let Err(e) = bus.load(addr, &data) {
                eprintln!("dump {name}: {e}");
            }
        }
    }
    let mut c = Config::new();
    // the reference's readings where it and a unit differ: the replay compares the reference
    c.reference_compatible();
    let mut policy = TimePolicy::new();
    let mut captures = Vec::new();
    for (name, ch) in [
        ("uart0_tx.bin", 10u8),
        ("uart1_tx.bin", 12),
        ("spi0_dma_tx.bin", 4),
    ] {
        let sink = Rc::new(RefCell::new(Vec::new()));
        c.captures.dma.insert(ch, sink.clone());
        captures.push((name, sink));
    }
    let spi0_cap = Rc::new(RefCell::new(Vec::new()));
    c.captures.spi0 = Some(spi0_cap.clone());
    captures.push(("spi0_tx.bin", spi0_cap));
    c.input_labels = vec!["bridge pa6".into(), "bridge attention".into()];
    let mut injects = Vec::new();
    if let Some(cfg) = cfg {
        if let Some(p) = cfg.get("flash").and_then(Json::as_str) {
            c.flash = fs::read(p).unwrap_or_else(|e| panic!("flash {p}: {e}"));
        }
        if let Some(id) = cfg.get("flash_id").and_then(Json::as_str) {
            c.flash_id = parse_hex_bytes(id);
        }
        if let Some(inputs) = cfg.get("inputs").and_then(Json::items) {
            for (i, v) in inputs.iter().enumerate().take(3) {
                c.inputs[i] = v.as_hex().unwrap_or(0) as u32;
            }
        }
        if let Some(a) = cfg.get("spi0_answer").and_then(Json::as_hex) {
            c.spi0_answer = a as u8;
        }
        if let Some(m) = cfg.get("dma_sid").and_then(Json::members) {
            c.dma_sid.clear();
            for (k, v) in m {
                c.dma_sid
                    .insert(k.parse().unwrap(), v.as_hex().unwrap() as u32);
            }
        }
        if let Some(m) = cfg.get("uart_peer").and_then(Json::members) {
            for (k, v) in m {
                let mut pc = UartPeerConfig::default();
                if let Some(r) = v.get("replies").and_then(Json::members) {
                    for (req, rule) in r {
                        let req = u8::from_str_radix(req, 16).unwrap();
                        pc.rules.insert(
                            req,
                            Rule {
                                id: rule
                                    .get("id")
                                    .and_then(Json::as_hex)
                                    .map_or(req, |x| x as u8),
                                data: rule
                                    .get("data")
                                    .and_then(Json::as_str)
                                    .map_or(Vec::new(), parse_hex_bytes),
                            },
                        );
                    }
                }
                pc.delay_cycles = v.get("delay").and_then(Json::as_u64);
                c.uart_peers.insert(k.parse().unwrap(), pc);
            }
        }
        if let Some(list) = cfg.get("inject").and_then(Json::items) {
            for ij in list {
                let u = ij.get("uart").and_then(Json::as_u64).unwrap_or(0) as u8;
                let route = ij.get("route").and_then(Json::as_hex).unwrap() as u8;
                let id = ij.get("id").and_then(Json::as_hex).unwrap() as u8;
                let data = ij
                    .get("data")
                    .and_then(Json::as_str)
                    .map_or(Vec::new(), parse_hex_bytes);
                injects.push((u, route.rotate_right(4), id, data.len()));
                c.injects.push((u, route, id, data));
            }
        }
        let on = cfg.get("pint").and_then(Json::as_bool).unwrap_or(false)
            || cfg.get("bridge").is_some()
            || cfg.get("uart_peer").is_some();
        c.sec_redeliver = on;
        policy.ordered_events = on;
        policy.spin_reads = cfg.get("spin_reads").and_then(Json::as_bool).unwrap_or(on);
        for (key, slot) in [
            ("idle_cycles", &mut policy.idle_cycles),
            ("mmr_read_cycles", &mut policy.mmr_read_cycles),
            ("cycles_read_cycles", &mut policy.cycles_read_cycles),
            ("quiet_steps", &mut policy.quiet_steps),
        ] {
            if let Some(v) = cfg.get(key).and_then(Json::as_u64) {
                *slot = v;
            }
        }
    }
    let cclk_hz = c.cclk_hz;
    let dma_sid = c.dma_sid.clone();
    c.status_defaults = false; // the run's own read_or/read_and/mmr_init below are the oracle's
    let ids = bootloader::install(&mut bus, c).unwrap();
    if let Some(cfg) = cfg {
        for (key, f) in [
            (
                "read_or",
                (|b: &mut SystemBus, a, v| b.read_or(a, v)) as fn(&mut SystemBus, u32, u64),
            ),
            ("read_and", |b, a, v| b.read_and(a, v)),
            ("mmr_init", |b, a, v| b.mmr_init(a, v as u32)),
        ] {
            if let Some(m) = cfg.get(key).and_then(Json::members) {
                for (a, v) in m {
                    f(
                        &mut bus,
                        u32::from_str_radix(a, 16).unwrap(),
                        v.as_hex().unwrap(),
                    );
                }
            }
        }
    }
    mutate(&mut bus);
    out.borrow_mut().clear();
    let r = Replay {
        bus,
        out,
        ids,
        policy,
        cclk_hz,
        report: Report::default(),
        dma_flow: [0; 22],
        injects,
        next_inject: 0,
        latched: 0,
        lineno: 0,
        deferred: Vec::new(),
        dma_sid,
        tainted: Default::default(),
        derived_sids: Default::default(),
        irqdone_derived: Default::default(),
        spi0_waiting: false,
    };
    (r, captures)
}

fn replay(run: &Path, max_lines: Option<u64>, mutate: impl FnOnce(&mut SystemBus)) -> Report {
    let cfg = load_cfg(run);
    if cfg.is_none() {
        eprintln!(
            "no <run>.json beside {}: replaying with defaults",
            run.display()
        );
    }
    let (mut r, caps) = build(run, cfg.as_ref(), mutate);
    let f = fs::File::open(run.join("mmr.log")).unwrap();
    let mut reader = BufReader::with_capacity(1 << 20, f);
    let mut buf = String::new();
    let mut n = 0u64;
    loop {
        buf.clear();
        if reader.read_line(&mut buf).unwrap() == 0 {
            break;
        }
        let line = buf.trim_end_matches(['\n', '\r']);
        r.line(line);
        n += 1;
        if max_lines.is_some_and(|m| n >= m) {
            break;
        }
    }
    r.finish(run, &caps)
}

#[test]
fn replay_matches_refboot() {
    let Some(run) = run_dir() else {
        eprintln!("skipped: REF_RUN_DIR not set");
        return;
    };
    println!("replaying {}", run.display());
    let report = replay(&run, None, |_| {});
    report.print();
    assert_eq!(
        report.model_bugs(),
        0,
        "mismatches classed as model bugs; see the tables above"
    );
}

/// A deliberately wrong status default (CGU0_STAT's lock bits) must show up as read
/// mismatches on that register, classed as a model bug, within the run's first lines (the
/// INIT and main images both poll it early).
#[test]
fn negative_control_wrong_status_default() {
    let Some(run) = run_dir() else {
        eprintln!("skipped: REF_RUN_DIR not set");
        return;
    };
    let good = replay(&run, Some(2000), |_| {});
    let bad = replay(&run, Some(2000), |b| {
        b.read_or(devices::defaults::CGU0_STAT, 0x1);
        b.read_and(devices::defaults::CGU0_STAT, 0x1);
    });
    let key = ("backing", devices::defaults::CGU0_STAT);
    let g = good.reads.get(&key).map_or(0, |r| r.read_mismatch);
    let b = bad.reads.get(&key).map_or(0, |r| r.read_mismatch);
    println!("CGU0_STAT read mismatches: correct default {g}, wrong default {b}");
    assert_eq!(g, 0);
    assert!(b > 0, "the wrong default was not caught");
    assert!(bad.model_bugs() > good.model_bugs());
}

/// The `irqdone_derived` rule and its negative controls: outside it a `STAT` mismatch is a
/// model bug.
#[test]
fn irqdone_rule_is_narrow() {
    let chs: std::collections::BTreeSet<u8> = [4].into();
    let stat = |ch: u8| dma::reg(ch, dma::STAT);
    let irq = u64::from(dma::STAT_IRQDONE);
    assert!(irqdone_derived(&chs, stat(4), irq, 0));
    assert!(!irqdone_derived(&chs, stat(5), irq, 0), "another channel");
    assert!(
        !irqdone_derived(&chs, stat(4), irq | 0x100, 0),
        "another bit differs"
    );
    assert!(
        !irqdone_derived(&chs, stat(4), 0, irq),
        "ours has IRQDONE, the log not"
    );
    assert!(!irqdone_derived(&chs, stat(4) + 4, irq, 0), "not STAT");
    assert!(
        !irqdone_derived(&Default::default(), stat(4), irq, 0),
        "channel not tainted"
    );
}
