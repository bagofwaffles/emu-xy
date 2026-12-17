//! `EMU_XY_WARMPROF=PATH` (diagnostics; not state): the host time a core spends
//! warming up code, per 1 ms of its guest clock (CYCLES at the core clock, which the machine
//! keeps on global time while a core idles): block discovery, interpreted (tier-0) dispatches,
//! Cranelift compiles, code-cache installs, pinned compiles and the load-time walk. Written to
//! `PATH.<n>` when the core is dropped (`n` the order the process made its translators in: the
//! OS board makes the master first), one line per slice with any such work:
//! `ms <slice> <ns per kind...> <count per kind...>`, kinds in [`KINDS`] order.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// What the host time went to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Discover = 0,
    Tier0 = 1,
    Cranelift = 2,
    CacheInstall = 3,
    /// Never constructed on a host without the pinned tier; its column stays (and stays 0) so
    /// that reports keep one layout on every host.
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code)
    )]
    Pinned = 4,
    Walk = 5,
}

pub(crate) const KINDS: [&str; 6] = ["discover", "tier0", "cranelift", "cache", "pinned", "walk"];

/// Core clock, Hz (the BF70x core clock the boards run at).
const CORE_HZ_PER_MS: u64 = 400_000;

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct WarmProf {
    path: std::path::PathBuf,
    slices: BTreeMap<u64, [u64; 12]>,
    /// Lines added at the end (the translator's block census at its drop).
    pub(crate) tail: Vec<String>,
    /// Inside a walk: the walk's own discoveries and compiles count as its time alone.
    pub(crate) nested: bool,
}

impl WarmProf {
    pub(crate) fn from_env() -> Option<Box<WarmProf>> {
        let p = std::env::var_os("EMU_XY_WARMPROF")?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut p = std::path::PathBuf::from(p).into_os_string();
        p.push(format!(".{n}"));
        Some(Box::new(WarmProf {
            path: p.into(),
            slices: BTreeMap::new(),
            tail: Vec::new(),
            nested: false,
        }))
    }

    /// `ns` of `kind` (one event) at guest cycle `cycles`.
    pub(crate) fn add(&mut self, cycles: u64, kind: Kind, t0: Instant) {
        if self.nested && kind != Kind::Walk {
            return;
        }
        let ns = t0.elapsed().as_nanos() as u64;
        let e = self.slices.entry(cycles / CORE_HZ_PER_MS).or_default();
        e[kind as usize] += ns;
        e[6 + kind as usize] += 1;
    }
}

impl Drop for WarmProf {
    fn drop(&mut self) {
        let Ok(f) = std::fs::File::create(&self.path) else {
            return;
        };
        let mut w = std::io::BufWriter::new(f);
        let _ = writeln!(
            w,
            "# sizes: Decoded {} Plan {} bytes",
            std::mem::size_of::<super::ctx::Decoded>(),
            std::mem::size_of::<super::plan::Plan>()
        );
        let _ = writeln!(w, "# ms {} (ns, then counts)", KINDS.join(" "));
        for (ms, v) in &self.slices {
            let s: Vec<String> = v.iter().map(|x| x.to_string()).collect();
            let _ = writeln!(w, "{ms} {}", s.join(" "));
        }
        for l in &self.tail {
            let _ = writeln!(w, "# {l}");
        }
    }
}
