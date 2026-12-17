//! `Bus::ram_windows` on `SystemBus` (`docs/interfaces.md`, "Host pointers into RAM"): which
//! ranges it offers, and that an access through a window is the access through the bus: the
//! bytes `read` returns, `write_checked`'s store (unrecorded), the bytes DMA and a snapshot see.

#![allow(unsafe_code)]

use bus::{CoreId, MemoryMap, SystemBus};
use cpu_api::{Bus, RamWindow, Width};

const STORE: u32 = 0x1180_0300;

fn windows(b: &mut SystemBus) -> Vec<RamWindow> {
    let mut v = Vec::new();
    b.ram_windows(&mut |w| v.push(w));
    v
}

fn holding(ws: &[RamWindow], addr: u32) -> (RamWindow, usize) {
    let w = *ws
        .iter()
        .find(|w| addr >= w.base() && addr - w.base() < w.len())
        .expect("a window holds the address");
    (w, (addr - w.base()) as usize)
}

/// Every RAM region is offered writable and every ROM region read-only, MMR space never.
#[test]
fn ram_is_writable_rom_is_read_only_mmr_is_absent() {
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703());
    let ws = windows(&mut b);
    assert!(!ws.is_empty());
    assert!(holding(&ws, STORE).0.writable());
    // The boot ROM (`bus::memmap::BOOT_ROM`, 0x0400_0000) is read-only.
    assert!(!holding(&ws, 0x0400_0000).0.writable());
    for w in &ws {
        let end = u64::from(w.base()) + u64::from(w.len());
        assert!(
            end <= 0x1fc0_0000 || u64::from(w.base()) >= 0x3000_0000,
            "MMR in {w:?}"
        );
    }
}

/// A store through the window is what `write_checked` does: the bytes, out of the record. A
/// bus write (a device, DMA) is seen through the window, and so is a snapshot's restore.
#[test]
fn window_accesses_match_the_bus_and_survive_restore() {
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703());
    let ws = windows(&mut b);
    let (w, off) = holding(&ws, STORE);
    // SAFETY: `off + 4 <= w.len()`, the bus is alive and no bus method is running.
    unsafe {
        w.ptr()
            .add(off)
            .cast::<[u8; 4]>()
            .write(0x1122_3344u32.to_le_bytes())
    };
    assert_eq!(b.read(STORE, Width::B4).unwrap(), 0x1122_3344);
    let mut got = Vec::new();
    b.drain_ram_writes(&mut |a, _| got.push(a));
    let mut snap = Vec::new();
    b.snapshot(&mut snap).unwrap();

    b.write(STORE, Width::B2, 0xbeef).unwrap();
    // SAFETY: as above.
    let seen = unsafe { w.ptr().add(off).cast::<[u8; 2]>().read() };
    assert_eq!(u16::from_le_bytes(seen), 0xbeef);

    b.restore(&mut snap.as_slice()).unwrap();
    // The restore copies into the same buffer: the old window sees the snapshot's bytes.
    let (w2, _) = holding(&windows(&mut b), STORE);
    assert_eq!(w2.ptr(), w.ptr());
    // SAFETY: as above.
    let seen = unsafe { w.ptr().add(off).cast::<[u8; 4]>().read() };
    assert_eq!(u32::from_le_bytes(seen), 0x1122_3344);
}

/// A bus whose core keeps RAM of its own offers nothing: there every store is recorded.
#[test]
fn own_ram_bus_offers_no_windows() {
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703());
    b.set_ram_write_log(true);
    assert!(windows(&mut b).is_empty());
}

/// `Bus::ram_epoch` names the window set: it stays put across accesses, a snapshot and a
/// restore (the windows do too), changes when `own_ram` changes them, and no two buses share
/// one; every epoch is below `1 << 63`, which the board's runner bus keeps for its own.
#[test]
fn the_epoch_names_the_windows_and_is_never_shared() {
    let mut a = SystemBus::new(CoreId(0), MemoryMap::bf703());
    let b = SystemBus::new(CoreId(1), MemoryMap::bf703());
    let e = a.ram_epoch().expect("a system bus names its windows");
    assert_ne!(Some(e), b.ram_epoch());
    assert!(e < 1 << 63);
    let before = windows(&mut a);
    a.write(STORE, Width::B4, 7).unwrap();
    let mut snap = Vec::new();
    a.snapshot(&mut snap).unwrap();
    a.restore(&mut snap.as_slice()).unwrap();
    assert_eq!(a.ram_epoch(), Some(e));
    assert_eq!(windows(&mut a), before);

    a.set_ram_write_log(true);
    let own = a.ram_epoch();
    assert_ne!(own, Some(e));
    assert!(windows(&mut a).is_empty());
    a.set_ram_write_log(false);
    assert!(a.ram_epoch() != own && a.ram_epoch() != Some(e));
    assert_eq!(windows(&mut a), before);
}
