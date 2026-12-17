//! Dense code memory for the JIT: translated blocks back to back in a few large
//! `MAP_JIT` regions, instead of cranelift-jit's default `SystemMemoryProvider`, which maps a
//! fresh page for every `finalize_definitions` and so put each block alone at offset 0 of its
//! own 16 KB page (one iTLB entry per block, every block entry on the same L1i sets).
//!
//! W^X on macOS arm64 is per thread: `pthread_jit_write_protect_np(0)` makes `MAP_JIT` memory
//! writable and not executable for the calling thread only. Cranelift writes a function's code
//! in `define_function` (after `allocate`) and its relocations in `finalize_definitions`
//! (before `finalize`), both on the compiling thread, and no translated code runs on that
//! thread in between (`Jit::compile`), so the thread is in write mode exactly from the first
//! `allocate` to `finalize`. Other threads keep executing their own (or this) code meanwhile.
//!
//! Memory is never reused: like the default provider, regions live until `free_memory` (the
//! translator's `Jit::free`) or are leaked when the module is dropped.

#![allow(unsafe_code)]

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider, SystemMemoryProvider};
use cranelift_module::ModuleResult;
use std::io;

/// The first region's size; each further region doubles, up to `MAX_REGION`.
const FIRST_REGION: usize = 4 << 20;
const MAX_REGION: usize = 64 << 20;

unsafe extern "C" {
    /// libSystem: make the instruction caches coherent with `len` bytes written at `start`.
    fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
}

pub(crate) struct DenseCode {
    /// Every mapped region (start, length), the current one last.
    regions: Vec<(*mut u8, usize)>,
    /// Bump position in the current region.
    pos: usize,
    /// Code written since the last `finalize`, made coherent there.
    pending: Vec<(*mut u8, usize)>,
    /// The thread is in `MAP_JIT` write mode (between `allocate` and `finalize`).
    writing: bool,
    /// Data objects (none today) keep the default provider.
    data: SystemMemoryProvider,
    /// `data` has handed out memory, so `finalize` must finalize it.
    data_used: bool,
}

// SAFETY: the raw pointers are addresses of mappings this provider owns; it is used by one
// thread at a time (`JITModule` takes `&mut self`), as the trait's `Send` bound requires.
unsafe impl Send for DenseCode {}

impl DenseCode {
    pub(crate) fn new() -> DenseCode {
        DenseCode {
            regions: Vec::new(),
            pos: 0,
            pending: Vec::new(),
            writing: false,
            data: SystemMemoryProvider::new(),
            data_used: false,
        }
    }

    fn map_region(&mut self, at_least: usize) -> io::Result<()> {
        let next = self
            .regions
            .last()
            .map_or(FIRST_REGION, |r| (r.1 * 2).min(MAX_REGION));
        let len = next.max(at_least.next_multiple_of(16 << 10));
        // SAFETY: an anonymous private mapping at an address of the kernel's choosing.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        self.regions.push((p as *mut u8, len));
        self.pos = 0;
        Ok(())
    }
}

impl JITMemoryProvider for DenseCode {
    fn allocate(&mut self, size: usize, align: u64, kind: JITMemoryKind) -> io::Result<*mut u8> {
        if !matches!(kind, JITMemoryKind::Executable) {
            self.data_used = true;
            return self.data.allocate(size, align, kind);
        }
        let align = usize::try_from(align).expect("alignment too big").max(1);
        let fits = |r: &(*mut u8, usize), pos: usize| pos.next_multiple_of(align) + size <= r.1;
        if !self.regions.last().is_some_and(|r| fits(r, self.pos)) {
            self.map_region(size)?;
        }
        if !self.writing {
            // SAFETY: switches only this thread's view of MAP_JIT memory to writable; no
            // translated code runs on this thread until `finalize` switches it back.
            unsafe { libc::pthread_jit_write_protect_np(0) };
            self.writing = true;
        }
        let base = self.regions.last().expect("a region").0;
        let at = self.pos.next_multiple_of(align);
        self.pos = at + size;
        // SAFETY: `at + size` is within the current region (checked above).
        let p = unsafe { base.add(at) };
        self.pending.push((p, size));
        Ok(p)
    }

    unsafe fn free_memory(&mut self) {
        for (p, len) in self.regions.drain(..) {
            // SAFETY: the caller guarantees no code in these regions runs or is referenced.
            unsafe { libc::munmap(p as *mut libc::c_void, len) };
        }
        self.pending.clear();
        self.pos = 0;
        // SAFETY: as above.
        unsafe { self.data.free_memory() };
    }

    fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
        if self.writing {
            // SAFETY: back to execute mode for this thread; the writes are complete.
            unsafe { libc::pthread_jit_write_protect_np(1) };
            self.writing = false;
        }
        for (p, len) in self.pending.drain(..) {
            // SAFETY: `p..p+len` is code this provider handed out and cranelift wrote.
            unsafe { sys_icache_invalidate(p as *mut libc::c_void, len) };
        }
        if self.data_used {
            return self.data.finalize(branch_protection);
        }
        Ok(())
    }
}
