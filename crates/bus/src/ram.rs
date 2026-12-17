//! The storage of the RAM and ROM regions, built so that a core may keep a host pointer into
//! it ([`cpu_api::RamWindow`]; `docs/interfaces.md`, "Host pointers into RAM").
//!
//! A `Vec<u8>` or `Box<[u8]>` would not do: every `&mut` reborrow of the container (a DMA
//! write, a restore) re-asserts unique access through the container's own tag, which under
//! Rust's aliasing model invalidates any raw pointer a core derived earlier. A [`RamBuf`] keeps
//! only the raw base pointer of its allocation. Every reference to the bytes is made from that
//! pointer, inside one method of the bus, and dropped before the method returns; the pointer a
//! core holds is a copy of the same base pointer, so it is never a child of a reference that a
//! later access retires. The allocation is never moved, resized or freed while the bus lives:
//! `load`, `mirror_store` and `restore` copy into it.
//!
//! **The arena** (`docs/interfaces.md`, "Host pointers into RAM"): a [`GuestArena`] reserves the
//! whole 32-bit guest space once in host virtual memory, with no access, and commits each region at
//! `arena + region.base`. Every window the bus offers then has the same `host - guest`, so the
//! translator reaches any certified page at `arena + addr` without a per-page addend (`cpu-bf`
//! `translate/map.rs`). The reservation is virtual: a bus commits only its regions, and the host
//! pages of those only when touched. Nothing is protected by faults: translated code accesses only
//! pages the translator certified, all inside committed regions, so the protection of the rest is
//! defence in depth. Where the reservation cannot be made, a region falls back to its own zeroed
//! heap allocation ([`RamBuf::zeroed`]); everything works, the translator's map simply stays off
//! for windows whose `host - guest` differs.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;

/// The span of the reservation: the 32-bit guest address space.
const SPAN: usize = 1 << 32;

/// The host virtual memory calls: reserve with no access, commit read-write, release.
#[cfg(unix)]
mod sys {
    use std::ptr::NonNull;

    /// The host page size: the granularity of `commit`.
    pub(super) fn page_size() -> usize {
        // SAFETY: `sysconf` reads a constant of the running system; no memory is involved.
        let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if n > 0 {
            n as usize
        } else {
            1 << 16
        }
    }

    /// `len` bytes of address space with no access and no backing store.
    pub(super) fn reserve(len: usize) -> Option<NonNull<u8>> {
        // SAFETY: an anonymous private mapping at an address of the kernel's choosing; it
        // aliases nothing and is released only by `release` with the same length.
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
            return None;
        }
        NonNull::new(p.cast::<u8>())
    }

    /// Make `[p, p + len)` (page-aligned, inside a reservation) readable and writable; its
    /// bytes read as zero until written (anonymous memory).
    ///
    /// # Safety
    /// `p..p + len` must lie inside a live reservation of `reserve`.
    pub(super) unsafe fn commit(p: *mut u8, len: usize) -> bool {
        // SAFETY: the caller's obligation: the range is part of our own mapping.
        unsafe { libc::mprotect(p.cast(), len, libc::PROT_READ | libc::PROT_WRITE) == 0 }
    }

    /// # Safety
    /// `p` and `len` must be exactly a reservation of `reserve` that nothing uses any more.
    pub(super) unsafe fn release(p: *mut u8, len: usize) {
        // SAFETY: the caller's obligation.
        unsafe { libc::munmap(p.cast(), len) };
    }
}

/// The host virtual memory calls on Windows (`VirtualAlloc` with `MEM_RESERVE`, then
/// `MEM_COMMIT` in place). Declared here rather than through a bindings crate: four
/// constants and two functions of `kernel32`, stable since Windows XP.
#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_NOACCESS: u32 = 0x01;
    const PAGE_READWRITE: u32 = 0x04;

    #[link(name = "kernel32")]
    extern "system" {
        fn VirtualAlloc(addr: *mut c_void, size: usize, ty: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(addr: *mut c_void, size: usize, ty: u32) -> i32;
    }

    /// The commit granularity: the x64 page.
    pub(super) fn page_size() -> usize {
        4096
    }

    pub(super) fn reserve(len: usize) -> Option<NonNull<u8>> {
        // SAFETY: a fresh reservation at an address of the system's choosing; it aliases
        // nothing and is released only by `release`.
        let p = unsafe { VirtualAlloc(std::ptr::null_mut(), len, MEM_RESERVE, PAGE_NOACCESS) };
        NonNull::new(p.cast::<u8>())
    }

    /// # Safety
    /// `p..p + len` must lie inside a live reservation of `reserve`.
    pub(super) unsafe fn commit(p: *mut u8, len: usize) -> bool {
        // SAFETY: the caller's obligation; committing reserved pages zero-fills them.
        unsafe { !VirtualAlloc(p.cast(), len, MEM_COMMIT, PAGE_READWRITE).is_null() }
    }

    /// # Safety
    /// `p` must be exactly a reservation of `reserve` that nothing uses any more.
    pub(super) unsafe fn release(p: *mut u8, _len: usize) {
        // SAFETY: the caller's obligation; `MEM_RELEASE` takes size 0 and the base.
        unsafe { VirtualFree(p.cast(), 0, MEM_RELEASE) };
    }
}

/// No virtual memory calls: no arena (every region on the heap).
#[cfg(not(any(unix, windows)))]
mod sys {
    use std::ptr::NonNull;

    pub(super) fn page_size() -> usize {
        4096
    }

    pub(super) fn reserve(_len: usize) -> Option<NonNull<u8>> {
        None
    }

    pub(super) unsafe fn commit(_p: *mut u8, _len: usize) -> bool {
        false
    }

    pub(super) unsafe fn release(_p: *mut u8, _len: usize) {}
}

/// The reservation, released when the arena and every region of it are gone.
struct Reservation {
    base: NonNull<u8>,
    /// The guest ranges handed out as regions, `[start, end)`: each byte belongs to at most one
    /// [`RamBuf`], so no two buffers alias.
    regions: RefCell<Vec<(u64, u64)>>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // SAFETY: `base` is the reservation `GuestArena::new` made with `SPAN`; this runs when
        // the last `Rc` (the arena's and every region's) is gone, so no pointer into it is used
        // any more (a core's window pointers live for one run of a bus that holds a region).
        unsafe { sys::release(self.base.as_ptr(), SPAN) };
    }
}

/// The 32-bit guest space reserved in host memory, regions committed at `arena + base`.
#[derive(Clone)]
pub struct GuestArena(Rc<Reservation>);

impl GuestArena {
    /// Reserve the space; `None` where the host cannot (the caller falls back to the heap).
    pub fn new() -> Option<GuestArena> {
        if usize::BITS < 64 {
            return None;
        }
        let base = sys::reserve(SPAN)?;
        Some(GuestArena(Rc::new(Reservation {
            base,
            regions: RefCell::new(Vec::new()),
        })))
    }

    /// The host address of guest address 0.
    pub fn base(&self) -> *mut u8 {
        self.0.base.as_ptr()
    }

    /// Commit guest `[base, base + len)` and return it as a zeroed buffer at
    /// `arena + base`. `None` if it overlaps a region already handed out, leaves the 32-bit
    /// space, or the host refuses the commit.
    pub fn region(&self, base: u32, len: u32) -> Option<RamBuf> {
        let (start, end) = (u64::from(base), u64::from(base) + u64::from(len));
        if len == 0 || end > SPAN as u64 {
            return None;
        }
        let mut regions = self.0.regions.borrow_mut();
        if regions.iter().any(|&(s, e)| start < e && s < end) {
            return None;
        }
        // Host pages: a region need not be page-aligned, and two regions may share a host
        // page (committing it twice is harmless; it is zero until written).
        let ps = sys::page_size() as u64;
        let (c0, c1) = (start & !(ps - 1), end.div_ceil(ps) * ps);
        let c1 = c1.min(SPAN as u64);
        // SAFETY: `c0 < c1 <= SPAN`, so the range lies inside the live reservation.
        let ok = unsafe { sys::commit(self.base().add(c0 as usize), (c1 - c0) as usize) };
        if !ok {
            return None;
        }
        regions.push((start, end));
        // SAFETY: `base < SPAN`, inside the reservation; not null since the reservation is not.
        let ptr = NonNull::new(unsafe { self.base().add(base as usize) })?;
        Some(RamBuf {
            ptr,
            len: len as usize,
            owner: Owner::Arena(self.0.clone()),
        })
    }
}

/// Who frees a [`RamBuf`]'s bytes.
enum Owner {
    /// A `Box<[u8]>` of `len` bytes, freed by the buffer.
    Heap,
    /// Committed memory of an arena, released with the reservation.
    Arena(#[allow(dead_code)] Rc<Reservation>),
}

/// A fixed-size, zero-initialised byte buffer reached through its raw base pointer.
pub struct RamBuf {
    ptr: NonNull<u8>,
    len: usize,
    owner: Owner,
}

impl Default for RamBuf {
    fn default() -> RamBuf {
        RamBuf::zeroed(0)
    }
}

impl std::fmt::Debug for RamBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let arena = matches!(self.owner, Owner::Arena(_));
        write!(f, "RamBuf({} bytes, arena {arena})", self.len)
    }
}

impl RamBuf {
    /// A buffer of its own on the heap (no arena).
    pub fn zeroed(len: usize) -> RamBuf {
        let b: Box<[u8]> = vec![0u8; len].into_boxed_slice();
        // `Box::into_raw` never returns null (a zero-length box gives a dangling, aligned one).
        let ptr = NonNull::new(Box::into_raw(b).cast::<u8>()).expect("Box::into_raw is non-null");
        RamBuf {
            ptr,
            len,
            owner: Owner::Heap,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `ptr` is the base of `len` initialised bytes that live as long as `self`
        // (a heap allocation freed only in `drop`, or committed arena memory released only
        // with the reservation, which `self` keeps alive). The shared borrow of `self` keeps
        // the owner's own `bytes_mut` away for its lifetime; a core's window pointer is not
        // used while a bus method runs or while a reference the bus handed out is alive (the
        // window contract).
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `bytes`; the exclusive borrow of `self` excludes every other reference
        // the owner could make for its lifetime.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// The base pointer itself, for a [`cpu_api::RamWindow`]: not derived from a reference.
    pub fn base(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl Drop for RamBuf {
    fn drop(&mut self) {
        if let Owner::Heap = self.owner {
            // SAFETY: `ptr` and `len` are exactly what `Box::into_raw` gave in `zeroed`, and
            // this is the one place that frees them.
            drop(unsafe {
                Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    self.ptr.as_ptr(),
                    self.len,
                ))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GuestArena, RamBuf};

    /// The aliasing contract in miniature: a pointer kept from `base` stays usable across
    /// references the owner makes and drops in between (run under Miri to check the model:
    /// `cargo +nightly miri test -p bus ram::`).
    #[test]
    fn a_kept_base_pointer_survives_the_owners_references() {
        let mut b = RamBuf::zeroed(16);
        let p = b.base();
        b.bytes_mut()[3] = 7; // a DMA write
                              // SAFETY: in bounds; no reference to the bytes is alive.
        unsafe { p.add(4).write(9) };
        assert_eq!(&b.bytes()[3..5], &[7, 9]);
        b.bytes_mut().copy_from_slice(&[1; 16]); // a restore, in place
                                                 // SAFETY: as above.
        assert_eq!(unsafe { p.add(4).read() }, 1);
        let _moved = std::mem::replace(&mut b, RamBuf::zeroed(0));
        // SAFETY: moving the `RamBuf` does not move its allocation.
        assert_eq!(unsafe { p.read() }, 1);
        assert_eq!(RamBuf::zeroed(0).len(), 0);
    }

    /// Regions sit at `arena + base`, start zeroed, refuse overlap, and outlive the arena
    /// handle; an unaligned region sharing a host page with another is fine.
    #[test]
    fn arena_regions_sit_at_their_guest_address() {
        let Some(a) = GuestArena::new() else {
            eprintln!("SKIPPED: the host refused the 4 GiB reservation");
            return;
        };
        let mut l2 = a.region(0x0800_0000, 0x4_0000).unwrap();
        let small = a.region(0x0804_0010, 0x10).unwrap();
        let top = a.region(0xffff_0000, 0x1_0000).unwrap();
        assert_eq!(l2.base(), a.base().wrapping_add(0x0800_0000));
        assert_eq!(small.base(), a.base().wrapping_add(0x0804_0010));
        assert_eq!(top.base() as usize - a.base() as usize, 0xffff_0000);
        assert!(l2.bytes().iter().all(|&b| b == 0) && top.bytes().iter().all(|&b| b == 0));
        assert!(a.region(0x0803_fff0, 0x20).is_none(), "overlap refused");
        assert!(a.region(0xffff_ff00, 0x200).is_none(), "outside the space");
        l2.bytes_mut()[0x3ff] = 5;
        let p = l2.base();
        drop(a);
        // SAFETY: in bounds of `l2`, which keeps the reservation alive; no reference is alive.
        assert_eq!(unsafe { p.add(0x3ff).read() }, 5);
        assert_eq!(small.len(), 0x10);
    }
}
