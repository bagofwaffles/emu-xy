#![forbid(unsafe_code)]
//! `trace`: trace writers and readers: the two logs of the reference boot emulator's format
//! (`docs/trace_formats.md`):
//!
//! - `mmr.log` ([`MmrLog`]): every MMR access in order plus the device model's lines, driven
//!   from the bus's MMR hook ([`cpu_api::MmrEvent`]).
//! - `trace.log` ([`FunctionLog`]): function entries by name with the `mmr.log` line count at
//!   that point, driven from a core's function-entry hook.
//!
//! [`TraceWriter`] ties the two together (the function log needs the MMR log's line count) and
//! hands out the hooks. [`format`] has the line formatting and parsing on their own.

pub mod format;

pub use format::{format_event, parse_line, Entry};

use cpu_api::{MmrEvent, MmrHook, PcHook};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::rc::Rc;

/// An `mmr.log` writer. Every event becomes one line; the count is the number written.
pub struct MmrLog<W: Write> {
    out: W,
    count: u64,
}

impl<W: Write> MmrLog<W> {
    /// Write to `out`.
    pub fn new(out: W) -> MmrLog<W> {
        MmrLog { out, count: 0 }
    }

    /// Lines written so far (the reference's `mcount`).
    pub fn count(&self) -> u64 {
        self.count
    }

    /// Write one event.
    pub fn event(&mut self, ev: &MmrEvent<'_>) -> io::Result<()> {
        format::write_event(&mut self.out, ev)?;
        self.count += 1;
        Ok(())
    }

    /// Write a model line.
    pub fn line(&mut self, line: &str) -> io::Result<()> {
        self.event(&MmrEvent::Line(line))
    }

    /// Flush and return the writer.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.flush()?;
        Ok(self.out)
    }

    /// The writer.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.out
    }
}

/// A `trace.log` writer: `name<TAB>mmr_count` per function entry.
pub struct FunctionLog<W: Write> {
    out: W,
    count: u64,
}

impl<W: Write> FunctionLog<W> {
    /// Write to `out`.
    pub fn new(out: W) -> FunctionLog<W> {
        FunctionLog { out, count: 0 }
    }

    /// Write one entry: the function's name and the `mmr.log` line count at that moment.
    pub fn entry(&mut self, name: &str, mmr_count: u64) -> io::Result<()> {
        format::write_entry(&mut self.out, name, mmr_count)?;
        self.count += 1;
        Ok(())
    }

    /// Entries written.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// Flush and return the writer.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.flush()?;
        Ok(self.out)
    }
}

struct Inner<M: Write, F: Write> {
    mmr: MmrLog<M>,
    func: FunctionLog<F>,
    names: BTreeMap<u32, String>,
    error: Option<io::Error>,
}

/// Both logs behind one shared handle, so the function-entry hook can read the MMR log's
/// count. Hooks are closures over an `Rc`; the writer is single-threaded like everything in
/// the device layer. An I/O error is kept and reported by [`TraceWriter::finish`]; hooks
/// cannot return errors.
pub struct TraceWriter<M: Write, F: Write> {
    inner: Rc<RefCell<Inner<M, F>>>,
}

impl<M: Write + 'static, F: Write + 'static> TraceWriter<M, F> {
    /// Logs to `mmr` and `func`; `names` maps function entry addresses to the names written.
    pub fn new(mmr: M, func: F, names: BTreeMap<u32, String>) -> TraceWriter<M, F> {
        TraceWriter {
            inner: Rc::new(RefCell::new(Inner {
                mmr: MmrLog::new(mmr),
                func: FunctionLog::new(func),
                names,
                error: None,
            })),
        }
    }

    /// The hook to install on the bus (`SystemBus::set_mmr_hook`).
    pub fn mmr_hook(&self) -> MmrHook {
        let inner = self.inner.clone();
        Box::new(move |ev: &MmrEvent<'_>| {
            let mut i = inner.borrow_mut();
            if i.error.is_none() {
                if let Err(e) = i.mmr.event(ev) {
                    i.error = Some(e);
                }
            }
        })
    }

    /// The hook to install as a core's `func_entry`. Entries at addresses without a name are
    /// not logged (the reference logs only named entries).
    pub fn func_entry_hook(&self) -> PcHook {
        let inner = self.inner.clone();
        Box::new(move |pc: u32| {
            let mut i = inner.borrow_mut();
            if i.error.is_some() {
                return;
            }
            let Some(name) = i.names.get(&pc).cloned() else {
                return;
            };
            let count = i.mmr.count();
            if let Err(e) = i.func.entry(&name, count) {
                i.error = Some(e);
            }
        })
    }

    /// Write a function entry by name (for a board that keeps its own name table and
    /// trampoline bookkeeping, `docs/board.md`), with the `mmr.log` count at this moment.
    pub fn entry(&self, name: &str) {
        let mut i = self.inner.borrow_mut();
        if i.error.is_none() {
            let count = i.mmr.count();
            if let Err(e) = i.func.entry(name, count) {
                i.error = Some(e);
            }
        }
    }

    /// Write a model line directly (for the board: `interrupt 11 -> ...`, `rti`, `idle`).
    pub fn line(&self, line: &str) {
        let mut i = self.inner.borrow_mut();
        if i.error.is_none() {
            if let Err(e) = i.mmr.line(line) {
                i.error = Some(e);
            }
        }
    }

    /// `mmr.log` lines written so far.
    pub fn mmr_count(&self) -> u64 {
        self.inner.borrow().mmr.count()
    }

    /// `trace.log` entries written so far.
    pub fn entry_count(&self) -> u64 {
        self.inner.borrow().func.count()
    }

    /// Flush both logs and return the writers, or the first I/O error. Fails if a hook still
    /// holds the writer (drop the hooks first).
    pub fn finish(self) -> io::Result<(M, F)> {
        let inner = Rc::try_unwrap(self.inner)
            .map_err(|_| io::Error::other("trace: hooks still installed"))?
            .into_inner();
        if let Some(e) = inner.error {
            return Err(e);
        }
        Ok((inner.mmr.finish()?, inner.func.finish()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpu_api::Width;

    #[test]
    fn writer_hooks_produce_both_logs() {
        let names = BTreeMap::from([
            (0x11a0_0000, "_start".to_string()),
            (0x8800_0000, "init_cgu".to_string()),
        ]);
        let w = TraceWriter::new(Vec::new(), Vec::new(), names);
        let mut mmr = w.mmr_hook();
        let mut func = w.func_entry_hook();
        func(0x11a0_0000);
        mmr(&MmrEvent::Read {
            addr: 0x2000_0004,
            width: Width::B4,
            value: 0x100,
        });
        func(0x1234); // unnamed: not logged
        mmr(&MmrEvent::Write {
            addr: 0x200c_1000,
            width: Width::B4,
            value: 0x800,
        });
        w.line("delay 600");
        w.entry("by_name");
        func(0x8800_0000);
        mmr(&MmrEvent::Line("time-forced"));
        assert_eq!(w.mmr_count(), 4);
        assert_eq!(w.entry_count(), 3);
        drop(mmr);
        drop(func);
        let (m, f) = w.finish().unwrap();
        assert_eq!(
            String::from_utf8(m).unwrap(),
            "r 20000004/4=100\nw 200c1000/4=800\ndelay 600\ntime-forced\n"
        );
        assert_eq!(
            String::from_utf8(f).unwrap(),
            "_start\t0\nby_name\t3\ninit_cgu\t3\n"
        );
    }
}
