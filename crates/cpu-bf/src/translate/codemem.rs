//! Dense code memory for the JIT: translated blocks back to back in a few large regions,
//! instead of cranelift-jit's default `SystemMemoryProvider`, which maps fresh memory for every
//! `finalize_definitions` and so put each block alone at offset 0 of its own mapping (a 16 KB page
//! on macOS arm64, a page on Linux, a 64 KB allocation unit on Windows): one iTLB entry per block,
//! every block entry on the same L1i sets.
//!
//! Cranelift writes a function's code in `define_function` (after `allocate`) and its relocations
//! in `finalize_definitions` (before `finalize`), both on the compiling thread, and no translated
//! code of this module runs in between (`Jit::compile`): a module's code runs only on the thread
//! that holds its translator. The memory is writable exactly from the first `allocate` to
//! `finalize` (`sys`):
//! - macOS arm64: one `MAP_JIT` mapping, whose W^X is per thread:
//!   `pthread_jit_write_protect_np(0)` makes it writable and not executable for the calling
//!   thread only. Other threads keep executing their own (or this) code meanwhile.
//! - x86-64 (Windows, Linux, macOS): a region is reserved with no access. The pages a block
//!   touches are made read-write, and read-execute again in `finalize`: no page is ever writable
//!   and executable, and none needs a permission the default provider did not ask for. The first of
//!   them may hold finished blocks, which is safe because none of them runs meanwhile (above).
//!
//! Memory is never reused: like the default provider, regions live until `free_memory` (the
//! drop of the translator's `Jit`).

#![allow(unsafe_code)]

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider, SystemMemoryProvider};
use cranelift_module::{ModuleError, ModuleResult};
use std::io;

/// The first region's size; each further region doubles, up to `MAX_REGION`.
const FIRST_REGION: usize = 4 << 20;
const MAX_REGION: usize = 64 << 20;
/// Region sizes are multiples of this: a page of any host, and an allocation unit of Windows.
const UNIT: usize = 64 << 10;

/// The host's code memory: map a region, open the bytes about to be written, close (make
/// executable) everything opened, unmap.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod sys {
    use std::io;

    unsafe extern "C" {
        /// libSystem: make the instruction caches coherent with `len` bytes written at `start`.
        fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
    }

    #[derive(Default)]
    pub(super) struct Access {
        /// Code opened since the last `close`, made coherent there.
        pending: Vec<(*mut u8, usize)>,
        /// The thread is in `MAP_JIT` write mode.
        writing: bool,
    }

    impl Access {
        pub(super) fn map(&mut self, len: usize) -> io::Result<*mut u8> {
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
            Ok(p as *mut u8)
        }

        /// Make `p..p + len` writable.
        ///
        /// # Safety
        /// The range lies in the region last mapped, past every range opened before, and this
        /// thread runs no code of these regions until `close`.
        pub(super) unsafe fn open(&mut self, p: *mut u8, len: usize) -> io::Result<()> {
            if !self.writing {
                // SAFETY: switches only this thread's view of MAP_JIT memory to writable; no
                // translated code runs on this thread until `close` switches it back.
                unsafe { libc::pthread_jit_write_protect_np(0) };
                self.writing = true;
            }
            self.pending.push((p, len));
            Ok(())
        }

        /// Make everything opened executable; its bytes are written.
        pub(super) fn close(&mut self) -> io::Result<()> {
            if self.writing {
                // SAFETY: back to execute mode for this thread; the writes are complete.
                unsafe { libc::pthread_jit_write_protect_np(1) };
                self.writing = false;
            }
            for (p, len) in self.pending.drain(..) {
                // SAFETY: `p..p+len` is code the provider handed out and cranelift wrote.
                unsafe { sys_icache_invalidate(p as *mut libc::c_void, len) };
            }
            Ok(())
        }

        /// # Safety
        /// `p` and `len` are a region of `map`, and no code in it runs or is referenced.
        pub(super) unsafe fn unmap(&mut self, p: *mut u8, len: usize) {
            // SAFETY: the caller's obligation.
            unsafe { libc::munmap(p as *mut libc::c_void, len) };
            self.pending.clear();
        }
    }
}

/// x86-64: pages reserved without access, read-write while a block is written, then
/// read-execute. The instruction caches are coherent with stores.
#[cfg(target_arch = "x86_64")]
mod sys {
    use super::host;
    use std::io;

    /// Memory is made accessible in steps of this many bytes (a page at a time would be a system
    /// call for every few blocks).
    const COMMIT: usize = 64 << 10;

    pub(super) struct Access {
        page: usize,
        /// The region last mapped, and how much of it, from its start, is accessible.
        region: usize,
        len: usize,
        committed: usize,
        /// Page ranges (start, end) opened since the last `close`, each inside one region.
        open: Vec<(usize, usize)>,
    }

    impl Default for Access {
        fn default() -> Access {
            Access {
                page: host::page_size(),
                region: 0,
                len: 0,
                committed: 0,
                open: Vec::new(),
            }
        }
    }

    impl Access {
        pub(super) fn map(&mut self, len: usize) -> io::Result<*mut u8> {
            let p = host::reserve(len)?;
            (self.region, self.len, self.committed) = (p as usize, len, 0);
            Ok(p)
        }

        /// Make the pages of `p..p + len` writable.
        ///
        /// # Safety
        /// The range lies in the region last mapped, past every range opened before, and this
        /// thread, the only one that runs code of these regions, runs none until `close`.
        pub(super) unsafe fn open(&mut self, p: *mut u8, len: usize) -> io::Result<()> {
            let mut from = p as usize & !(self.page - 1);
            let to = (p as usize + len).next_multiple_of(self.page);
            // Pages opened already in this batch: a region's ranges only grow at the end.
            let here = self.region..self.region + self.len;
            let last = self.open.last().copied().filter(|r| here.contains(&r.0));
            from = last.map_or(from, |r| from.max(r.1));
            if from >= to {
                return Ok(());
            }
            let edge = self.region + self.committed;
            if from < edge {
                // The page the last block ended in, and pages committed ahead (writable already).
                // SAFETY: committed pages of a live region; the caller runs no code there.
                unsafe { host::protect(from, to.min(edge) - from, host::WRITE)? };
            }
            if to > edge {
                let upto = (to - self.region).next_multiple_of(COMMIT).min(self.len);
                // SAFETY: pages of the region never committed before.
                unsafe { host::commit(edge, upto - self.committed)? };
                self.committed = upto;
            }
            match self.open.last_mut() {
                Some(r) if last.is_some() => r.1 = to,
                _ => self.open.push((from, to)),
            }
            Ok(())
        }

        /// Make everything opened executable and no longer writable; its bytes are written.
        pub(super) fn close(&mut self) -> io::Result<()> {
            for (from, to) in self.open.drain(..) {
                // SAFETY: committed pages of a live region, holding finished code.
                unsafe { host::protect(from, to - from, host::EXECUTE)? };
            }
            Ok(())
        }

        /// # Safety
        /// `p` and `len` are a region of `map`, and no code in it runs or is referenced.
        pub(super) unsafe fn unmap(&mut self, p: *mut u8, len: usize) {
            self.open.clear();
            // SAFETY: the caller's obligation.
            unsafe { host::release(p, len) };
        }
    }
}

/// The virtual memory calls of an x86-64 Unix.
#[cfg(all(unix, target_arch = "x86_64"))]
mod host {
    use std::io;

    pub(super) const WRITE: i32 = libc::PROT_READ | libc::PROT_WRITE;
    pub(super) const EXECUTE: i32 = libc::PROT_READ | libc::PROT_EXEC;

    pub(super) fn page_size() -> usize {
        // SAFETY: `sysconf` reads a constant of the running system; no memory is involved.
        let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        usize::try_from(n).map_or(1 << 16, |n| n.max(1 << 12))
    }

    /// `len` bytes of address space with no access.
    pub(super) fn reserve(len: usize) -> io::Result<*mut u8> {
        // SAFETY: an anonymous private mapping at an address of the kernel's choosing.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(p.cast())
    }

    /// # Safety
    /// Whole pages inside a live reservation.
    pub(super) unsafe fn commit(at: usize, len: usize) -> io::Result<()> {
        // SAFETY: the caller's obligation.
        unsafe { protect(at, len, WRITE) }
    }

    /// # Safety
    /// Whole committed pages inside a live reservation; no code in them runs during the call.
    pub(super) unsafe fn protect(at: usize, len: usize, to: i32) -> io::Result<()> {
        // SAFETY: the caller's obligation.
        if unsafe { libc::mprotect(at as *mut libc::c_void, len, to) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// # Safety
    /// Exactly a reservation of `reserve` that nothing uses any more.
    pub(super) unsafe fn release(p: *mut u8, len: usize) {
        // SAFETY: the caller's obligation.
        unsafe { libc::munmap(p.cast(), len) };
    }
}

/// The virtual memory calls of Windows, declared here rather than through a bindings crate (as
/// `bus/src/ram.rs` does): five functions of `kernel32` and six constants.
#[cfg(all(windows, target_arch = "x86_64"))]
mod host {
    use std::ffi::c_void;
    use std::io;

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_NOACCESS: u32 = 0x01;
    pub(super) const WRITE: u32 = 0x04; // PAGE_READWRITE
    pub(super) const EXECUTE: u32 = 0x20; // PAGE_EXECUTE_READ

    #[link(name = "kernel32")]
    extern "system" {
        fn VirtualAlloc(addr: *mut c_void, size: usize, ty: u32, protect: u32) -> *mut c_void;
        fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
        fn VirtualFree(addr: *mut c_void, size: usize, ty: u32) -> i32;
        fn FlushInstructionCache(process: *mut c_void, addr: *const c_void, size: usize) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
    }

    /// The page of every x64 Windows.
    pub(super) fn page_size() -> usize {
        4096
    }

    /// `len` bytes of address space with no access and no commit charge.
    pub(super) fn reserve(len: usize) -> io::Result<*mut u8> {
        // SAFETY: a fresh reservation at an address of the system's choosing.
        let p = unsafe { VirtualAlloc(std::ptr::null_mut(), len, MEM_RESERVE, PAGE_NOACCESS) };
        if p.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(p.cast())
    }

    /// # Safety
    /// Whole pages inside a live reservation, not committed before.
    pub(super) unsafe fn commit(at: usize, len: usize) -> io::Result<()> {
        // SAFETY: the caller's obligation.
        if unsafe { VirtualAlloc(at as *mut c_void, len, MEM_COMMIT, WRITE) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// # Safety
    /// Whole committed pages inside a live reservation; no code in them runs during the call.
    pub(super) unsafe fn protect(at: usize, len: usize, to: u32) -> io::Result<()> {
        let (p, mut old) = (at as *mut c_void, 0);
        // SAFETY: the caller's obligation; `old` receives the first page's protection.
        if unsafe { VirtualProtect(p, len, to, &mut old) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if to == EXECUTE {
            // Required after writing code by the system's rules, though x86-64 caches are coherent.
            // SAFETY: a range of this process.
            unsafe { FlushInstructionCache(GetCurrentProcess(), p, len) };
        }
        Ok(())
    }

    /// # Safety
    /// Exactly a reservation of `reserve` that nothing uses any more.
    pub(super) unsafe fn release(p: *mut u8, _len: usize) {
        // SAFETY: the caller's obligation; `MEM_RELEASE` takes size 0 and the base.
        unsafe { VirtualFree(p.cast(), 0, MEM_RELEASE) };
    }
}

pub(crate) struct DenseCode {
    /// Every mapped region (start, length), the current one last.
    regions: Vec<(*mut u8, usize)>,
    /// Bump position in the current region.
    pos: usize,
    access: sys::Access,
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
            access: sys::Access::default(),
            data: SystemMemoryProvider::new(),
            data_used: false,
        }
    }

    fn map_region(&mut self, at_least: usize) -> io::Result<()> {
        let next = self
            .regions
            .last()
            .map_or(FIRST_REGION, |r| (r.1 * 2).min(MAX_REGION));
        let len = next.max(at_least.next_multiple_of(UNIT));
        self.regions.push((self.access.map(len)?, len));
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
        let base = self.regions.last().expect("a region").0;
        let at = self.pos.next_multiple_of(align);
        // SAFETY: `at + size` is within the current region (checked above).
        let p = unsafe { base.add(at) };
        // SAFETY: in the current region, past everything handed out; no translated code runs on
        // this thread until `finalize` (above).
        unsafe { self.access.open(p, size)? };
        self.pos = at + size;
        Ok(p)
    }

    unsafe fn free_memory(&mut self) {
        for (p, len) in self.regions.drain(..) {
            // SAFETY: the caller guarantees no code in these regions runs or is referenced.
            unsafe { self.access.unmap(p, len) };
        }
        self.pos = 0;
        // SAFETY: as above.
        unsafe { self.data.free_memory() };
    }

    fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
        self.access
            .close()
            .map_err(|err| ModuleError::Allocation { err })?;
        if self.data_used {
            return self.data.finalize(branch_protection);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A function returning `n`, padded with traps to `size` bytes.
    fn function(n: u16, size: usize) -> Vec<u8> {
        #[cfg(target_arch = "x86_64")]
        let (mut c, trap) = {
            let n = u32::from(n).to_le_bytes();
            (vec![0xb8, n[0], n[1], n[2], n[3], 0xc3], [0xcc; 4]) // mov eax, n; ret
        };
        #[cfg(target_arch = "aarch64")]
        let (mut c, trap) = {
            let movz = 0x5280_0000 | u32::from(n) << 5; // movz w0, n
            let words = [movz, 0xd65f_03c0].map(u32::to_le_bytes); // ret
            (words.concat(), 0xd420_0000_u32.to_le_bytes()) // brk 0
        };
        while c.len() < size {
            c.extend_from_slice(&trap);
        }
        c.truncate(size.max(8));
        c
    }

    fn put(d: &mut DenseCode, n: u16, size: usize) -> (*mut u8, usize) {
        let c = function(n, size);
        let p = d.allocate(c.len(), 16, JITMemoryKind::Executable).unwrap();
        // SAFETY: `p` is `c.len()` writable bytes until `finalize`.
        unsafe { std::ptr::copy_nonoverlapping(c.as_ptr(), p, c.len()) };
        (p, c.len())
    }

    fn call(p: *mut u8) -> u32 {
        // SAFETY: `p` is a finalized `function`.
        unsafe { std::mem::transmute::<*mut u8, extern "C" fn() -> u32>(p)() }
    }

    /// Blocks written one at a time lie back to back, and all of them still run after each
    /// change of the page the last one ended in, over several regions.
    #[test]
    fn blocks_are_packed_and_run_after_every_change() {
        let mut d = DenseCode::new();
        let mut all: Vec<(*mut u8, usize)> = Vec::new();
        for n in 0..3000u16 {
            // Two larger than what is left of the first region, or than any region so far.
            let size = match n {
                1500 => FIRST_REGION - (1 << 18),
                2000 => 3 * FIRST_REGION,
                _ => 8 + usize::from(n) * 36 % 900,
            };
            let b = put(&mut d, n, size);
            d.finalize(BranchProtection::None).unwrap();
            let regions = d.regions.len();
            if let Some(&(p, len)) = all.last().filter(|_| ![1500, 2000].contains(&n)) {
                assert_eq!(b.0 as usize, (p as usize + len).next_multiple_of(16), "{n}");
            }
            assert_eq!(regions, 1 + usize::from(n >= 1500) + usize::from(n >= 2000));
            all.push(b);
            for k in [0, usize::from(n) / 2, usize::from(n)] {
                assert_eq!(call(all[k].0), k as u32, "after {n}");
            }
        }
        for (k, b) in all.iter().enumerate() {
            assert_eq!(call(b.0), k as u32);
        }
        // SAFETY: none of the code runs any more.
        unsafe { d.free_memory() };
    }

    /// Several blocks between two `finalize`s, a new region among them.
    #[test]
    fn a_batch_of_blocks_is_finalized_as_one() {
        let mut d = DenseCode::new();
        for round in 0..4 {
            let big = [100, 5000, FIRST_REGION, 40_000, 100, 9 * FIRST_REGION, 60];
            let batch: Vec<_> = (1u16..).zip(big).map(|(n, s)| put(&mut d, n, s)).collect();
            d.finalize(BranchProtection::None).unwrap();
            for (n, b) in (1..).zip(batch) {
                assert_eq!(call(b.0), n, "round {round}");
            }
        }
        // SAFETY: none of the code runs any more.
        unsafe { d.free_memory() };
    }

    /// Whether the system lets this process write at `p`, which it need not have mapped.
    #[cfg(all(unix, target_arch = "x86_64"))]
    fn access(p: *mut u8) -> (bool, bool) {
        let mut fd = [0; 2];
        // SAFETY: the system checks `p` itself and fails with EFAULT; the byte read back into it is
        // the one it held.
        unsafe {
            assert_eq!(libc::pipe(fd.as_mut_ptr()), 0);
            let mapped = libc::write(fd[1], p.cast(), 1) == 1;
            let writable = mapped && libc::read(fd[0], p.cast(), 1) == 1;
            for f in fd {
                libc::close(f);
            }
            (mapped, writable)
        }
    }

    /// The same from the system's own table, and that no page is writable and executable.
    #[cfg(all(windows, target_arch = "x86_64"))]
    fn access(p: *mut u8) -> (bool, bool) {
        /// `MEMORY_BASIC_INFORMATION` of 64-bit Windows.
        #[repr(C)]
        #[derive(Default)]
        struct Info {
            base: usize,
            allocation: usize,
            allocation_protect: u32,
            partition: u32,
            size: usize,
            state: u32,
            protect: u32,
            kind: u32,
            pad: u32,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn VirtualQuery(addr: *const u8, info: *mut Info, len: usize) -> usize;
        }
        let mut i = Info::default();
        // SAFETY: `i` is a whole MEMORY_BASIC_INFORMATION.
        let n = unsafe { VirtualQuery(p, &mut i, std::mem::size_of::<Info>()) };
        assert_eq!(n, std::mem::size_of::<Info>());
        let mapped = i.state == 0x1000; // MEM_COMMIT
        if mapped {
            assert!(
                [host::WRITE, host::EXECUTE].contains(&i.protect),
                "{:#x}",
                i.protect
            );
        }
        (mapped, mapped && i.protect == host::WRITE)
    }

    /// A block's pages are writable until `finalize` and not after it, the finished blocks before
    /// it in its first page included, and the memory goes with `free_memory`.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn pages_are_writable_only_while_a_block_is_written() {
        let mut d = DenseCode::new();
        let mut done: Vec<(*mut u8, usize)> = Vec::new();
        for (n, size) in [100, 100, 9000, 300, 70_000, 16, 4096 * 3]
            .into_iter()
            .enumerate()
        {
            let b = put(&mut d, n as u16, size);
            let ends = |b: (*mut u8, usize)| [b.0, b.0.wrapping_add(b.1 - 1)];
            assert_eq!(ends(b).map(access), [(true, true); 2], "{n} open");
            d.finalize(BranchProtection::None).unwrap();
            done.push(b);
            for &b in &done {
                assert_eq!(ends(b).map(access), [(true, false); 2], "after {n}");
            }
        }
        // SAFETY: none of the code runs.
        unsafe { d.free_memory() };
        // Another thread may map the address again at once, not every time.
        let gone = (0..50).any(|_| {
            let mut d = DenseCode::new();
            let p = put(&mut d, 1, 100).0;
            // SAFETY: none of the code runs.
            unsafe { d.free_memory() };
            !access(p).0
        });
        assert!(gone, "the region is unmapped");
    }
}
