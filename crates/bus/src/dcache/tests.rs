//! The data cache model's semantics and each checker class, on a bus with one DMA device.

use super::*;
use crate::device::{Device, DeviceCtx, MmrRead, MmrWrite, Range};
use crate::memmap::MemoryMap;
use crate::{CoreId, SystemBus};
use cpu_api::{Bus, Width};
use std::io::{Read, Write};

const WB: DcacheMode = DcacheMode::WriteBack(0);
const WT: DcacheMode = DcacheMode::WriteThrough(0);
const UC: DcacheMode = DcacheMode::Uncached;
/// A line in DDR, and the device id of the DMA.
const A: u32 = 0x8000_0100;
const DMA: u16 = 0;

struct Dma;

impl Device for Dma {
    fn name(&self) -> &str {
        "dma"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(0x2000_0000, 0x10)]
    }
    fn read(&mut self, _c: &mut DeviceCtx<'_>, _a: u32, _w: Width) -> MmrRead {
        MmrRead::Backing
    }
    fn write(&mut self, _c: &mut DeviceCtx<'_>, _a: u32, _w: Width, _v: u64) -> MmrWrite {
        MmrWrite::Backing
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

fn bus_with(cfg: DcacheConfig) -> SystemBus {
    let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x10000));
    b.add_device(Box::new(Dma)).unwrap();
    b.set_dcache(cfg);
    b
}

fn bus(contents: bool, check: bool) -> SystemBus {
    bus_with(DcacheConfig {
        contents,
        check,
        ..DcacheConfig::default()
    })
}

/// The core's load as `Interp::load` makes it: the model first, then the RAM.
fn load(b: &mut SystemBus, pc: u32, addr: u32, mode: DcacheMode) -> u32 {
    let op = DcacheOp::Load {
        pc,
        addr,
        width: 4,
        mode,
        end: mode,
    };
    match b.dcache(&op) {
        DcacheAnswer::Value(v) => v as u32,
        _ => b.read(addr, Width::B4).unwrap() as u32,
    }
}

fn store(b: &mut SystemBus, pc: u32, addr: u32, value: u32, mode: DcacheMode) {
    let op = DcacheOp::Store {
        pc,
        addr,
        width: 4,
        value: u64::from(value),
        mode,
        end: mode,
    };
    if b.dcache(&op) != DcacheAnswer::Done {
        b.write(addr, Width::B4, u64::from(value)).unwrap();
    }
}

fn op(b: &mut SystemBus, op: DcacheOp) {
    b.dcache(&op);
}

/// What a DMA reads: memory.
fn memory(b: &mut SystemBus, addr: u32) -> u32 {
    u32::from_le_bytes(b.test_dma_read(DMA, addr, 4).try_into().unwrap())
}

fn state(b: &SystemBus, addr: u32) -> Option<bool> {
    b.dcache_model().unwrap().line_state(addr)
}

fn classes(b: &SystemBus) -> Vec<(Class, bool)> {
    b.dcache_model()
        .unwrap()
        .findings()
        .iter()
        .map(|f| (f.class, f.real))
        .collect()
}

#[test]
fn off_installs_nothing() {
    let mut b = bus(false, false);
    assert!(!b.dcache_on());
    assert!(b.dcache_model().is_none());
    assert_eq!(
        b.dcache(&DcacheOp::Flush { pc: 0, addr: A }),
        DcacheAnswer::Normal
    );
}

#[test]
fn write_back_reaches_memory_only_on_flush_or_eviction() {
    let mut b = bus(true, true);
    store(&mut b, 0x10, A, 0x1111_1111, WB);
    assert_eq!(
        load(&mut b, 0x12, A, WB),
        0x1111_1111,
        "the core sees its store"
    );
    assert_eq!(memory(&mut b, A), 0, "memory does not, until a write-back");
    assert_eq!(state(&b, A), Some(true));
    op(&mut b, DcacheOp::Flush { pc: 0x14, addr: A });
    assert_eq!(memory(&mut b, A), 0x1111_1111);
    assert_eq!(state(&b, A), Some(false), "FLUSH keeps the line");
    // two more lines of the same set (2 ways of 8 KB) push the first out
    store(&mut b, 0x16, A, 0x2222_2222, WB);
    load(&mut b, 0x18, A + 0x2000, WB);
    load(&mut b, 0x1a, A + 0x4000, WB);
    assert_eq!(state(&b, A), None);
    assert_eq!(
        memory(&mut b, A),
        0x2222_2222,
        "written back on replacement"
    );
    assert_eq!(b.dcache_model().unwrap().stats().write_backs, 2);
}

#[test]
fn write_through_updates_memory_and_does_not_allocate_on_a_write_miss() {
    let mut b = bus(true, true);
    store(&mut b, 0x10, A, 7, WT);
    assert_eq!(state(&b, A), None);
    assert_eq!(memory(&mut b, A), 7);
    load(&mut b, 0x12, A, WT);
    store(&mut b, 0x14, A, 8, WT);
    assert_eq!(state(&b, A), Some(false));
    assert_eq!(memory(&mut b, A), 8);
}

#[test]
fn round_robin_replaces_the_ways_in_turn() {
    let mut b = bus(true, false);
    for k in 0..3u32 {
        load(&mut b, 0, A + k * 0x2000, WB);
    }
    // the set held A and A + 0x2000; the third fill took way 0 (A)
    assert_eq!(state(&b, A), None);
    assert!(state(&b, A + 0x2000).is_some());
    load(&mut b, 0, A + 0x6000, WB);
    assert_eq!(state(&b, A + 0x2000), None, "then way 1");
}

#[test]
fn lru_and_random_policies_are_selectable_and_deterministic() {
    let run = |policy, seed| {
        let mut b = bus_with(DcacheConfig {
            contents: true,
            policy,
            seed,
            ..DcacheConfig::default()
        });
        let mut held = Vec::new();
        for k in [0u32, 1, 0, 2, 0, 3, 0, 4] {
            load(&mut b, 0, A + k * 0x2000, WB);
            held.push(state(&b, A).is_some());
        }
        held
    };
    // LRU keeps A, touched again before each fill
    assert!(run(Policy::Lru, 1).iter().all(|&h| h));
    assert!(!run(Policy::RoundRobin, 1).iter().all(|&h| h));
    assert_eq!(run(Policy::Random, 5), run(Policy::Random, 5));
}

#[test]
fn flushinv_and_prefetch() {
    let mut b = bus(true, true);
    let pf = |addr, mode| DcacheOp::Prefetch { pc: 0, addr, mode };
    op(&mut b, pf(A, WB));
    assert_eq!(state(&b, A), Some(false), "PREFETCH allocates");
    op(&mut b, pf(A + 0x40, UC));
    assert_eq!(state(&b, A + 0x40), None, "not when uncached");
    store(&mut b, 0, A, 5, WB);
    op(&mut b, DcacheOp::FlushInv { pc: 0, addr: A });
    assert_eq!(state(&b, A), None);
    assert_eq!(memory(&mut b, A), 5);
}

#[test]
fn reconfiguring_drops_dirty_lines_and_reports_them() {
    let mut b = bus(true, true);
    op(&mut b, DcacheOp::Control { pc: 0, value: 0x6 });
    store(&mut b, 0x20, A, 9, WB);
    op(
        &mut b,
        DcacheOp::Control {
            pc: 0x30,
            value: 0x2,
        },
    );
    assert_eq!(load(&mut b, 0, A, UC), 0, "the store never reached memory");
    assert_eq!(classes(&b), [(Class::LostDirty, true)]);
    // with write_back, a reconfiguration writes them first
    let mut b = bus_with(DcacheConfig {
        contents: true,
        check: true,
        on_reconfig: OnReconfig::WriteBack,
        ..DcacheConfig::default()
    });
    op(&mut b, DcacheOp::Control { pc: 0, value: 0x6 });
    store(&mut b, 0x20, A, 9, WB);
    op(
        &mut b,
        DcacheOp::Control {
            pc: 0x30,
            value: 0x2,
        },
    );
    assert_eq!(load(&mut b, 0, A, UC), 9);
    assert_eq!(classes(&b), [(Class::LostDirty, false)]);
}

#[test]
fn dma_write_under_a_line_then_a_read_is_a_stale_read() {
    let mut b = bus(true, true);
    load(&mut b, 0x40, A, WB);
    b.test_dma_write(DMA, A, &[1, 2, 3, 4]);
    assert_eq!(load(&mut b, 0x44, A, WB), 0, "the line keeps the old bytes");
    assert_eq!(
        classes(&b),
        [(Class::DmaWriteUnderLine, false), (Class::StaleRead, true)]
    );
    let f = b.dcache_model().unwrap().findings()[1].clone();
    assert_eq!((f.pc, f.fill_pc, f.addr), (0x44, 0x40, A));
    assert_eq!(
        f.source,
        Some(Source {
            dev: DMA,
            channel: NO_CHANNEL
        })
    );
    // FLUSHINV, then a read: the DMA's bytes
    op(&mut b, DcacheOp::FlushInv { pc: 0x48, addr: A });
    assert_eq!(load(&mut b, 0x4c, A, WB), 0x0403_0201);
    assert_eq!(classes(&b).len(), 2);
}

#[test]
fn a_dma_write_invalidated_before_any_read_is_only_a_hazard() {
    let mut b = bus(true, true);
    load(&mut b, 0x40, A, WB);
    b.test_dma_write(DMA, A, &[1, 2, 3, 4]);
    op(&mut b, DcacheOp::FlushInv { pc: 0x48, addr: A });
    assert_eq!(load(&mut b, 0x4c, A, WB), 0x0403_0201);
    assert_eq!(classes(&b), [(Class::DmaWriteUnderLine, false)]);
}

#[test]
fn dma_read_under_a_dirty_line_reads_memory() {
    let mut b = bus(true, true);
    store(&mut b, 0x50, A, 0xdead_beef, WB);
    assert_eq!(memory(&mut b, A), 0, "the DMA reads memory, not the cache");
    assert_eq!(classes(&b), [(Class::DmaReadDirty, true)]);
    let f = b.dcache_model().unwrap().findings()[0].clone();
    assert_eq!((f.store_pc, f.differ), (0x50, 4));
}

#[test]
fn write_back_over_dma_bytes_is_a_clobber() {
    let mut b = bus(true, true);
    store(&mut b, 0x60, A, 1, WB);
    b.test_dma_write(DMA, A + 8, &[9; 8]);
    op(&mut b, DcacheOp::Flush { pc: 0x64, addr: A });
    assert_eq!(
        memory(&mut b, A + 8),
        0,
        "the write-back put the cache's bytes back"
    );
    assert_eq!(
        classes(&b),
        [(Class::DmaWriteUnderLine, false), (Class::Clobber, true)]
    );
    assert_eq!(b.dcache_model().unwrap().findings()[1].pc, 0x64);
}

#[test]
fn uncached_access_under_a_line_goes_to_memory() {
    let mut b = bus(true, true);
    store(&mut b, 0x70, A, 3, WB);
    assert_eq!(load(&mut b, 0x74, A, UC), 0, "memory's bytes");
    store(&mut b, 0x78, A + 4, 6, UC);
    assert_eq!(memory(&mut b, A + 4), 6);
    assert_eq!(
        classes(&b),
        [
            (Class::BypassReadDirty, true),
            (Class::BypassStoreUnderLine, false)
        ]
    );
}

#[test]
fn check_only_keeps_memory_coherent_and_finds_the_same() {
    let mut b = bus(false, true);
    load(&mut b, 0x40, A, WB);
    b.test_dma_write(DMA, A, &[1, 2, 3, 4]);
    assert_eq!(
        load(&mut b, 0x44, A, WB),
        0x0403_0201,
        "the emulator's coherent memory"
    );
    assert_eq!(
        classes(&b),
        [(Class::DmaWriteUnderLine, false), (Class::StaleRead, true)]
    );
    store(&mut b, 0x50, A + 0x40, 5, WB);
    assert_eq!(memory(&mut b, A + 0x40), 5);
    assert_eq!(classes(&b)[2], (Class::DmaReadDirty, true));
}

#[test]
fn stop_names_the_first_corruption() {
    let mut b = bus_with(DcacheConfig {
        contents: true,
        check: true,
        stop: true,
        ..DcacheConfig::default()
    });
    load(&mut b, 0x40, A, WB);
    b.test_dma_write(DMA, A, &[1, 2, 3, 4]);
    assert!(b.dcache_stopped().is_none(), "a hazard does not stop");
    load(&mut b, 0x44, A, WB);
    assert_eq!(b.dcache_stopped(), Some(Class::StaleRead));
    let m = b.dcache_model().unwrap();
    let text = m.report("slave", &|s| format!("dev{}", s.dev), &|pc| {
        format!("{pc:x}")
    });
    assert!(text.contains("stopped at"), "{text}");
    let json = m.summary_json("slave", &|_| "dma".into(), &|pc| format!("{pc:x}"));
    assert!(
        json.contains("\"stale_read\":{\"real\":1,\"hazard\":0}"),
        "{json}"
    );
}

#[test]
fn snapshot_round_trips_the_lines() {
    let mut b = bus(true, true);
    store(&mut b, 0x10, A, 0x55, WB);
    b.test_dma_write(DMA, A + 0x40, &[1]);
    let mut snap = Vec::new();
    b.snapshot(&mut snap).unwrap();
    let mut c = bus(true, true);
    c.restore(&mut snap.as_slice()).unwrap();
    assert_eq!(state(&c, A), Some(true));
    op(&mut c, DcacheOp::Flush { pc: 0, addr: A });
    assert_eq!(memory(&mut c, A), 0x55);
    // a bus without the model writes no section
    let mut off = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x10000));
    off.add_device(Box::new(Dma)).unwrap();
    let mut s0 = Vec::new();
    off.snapshot(&mut s0).unwrap();
    assert!(!s0.windows(8).any(|w| w == b"DCACHE2 "));
}

#[test]
fn an_access_across_two_lines_reaches_both() {
    let x = A + 0x1e;
    // a store into a clean line: a FLUSH of both lines brings it to memory
    let mut b = bus(true, true);
    load(&mut b, 0, A, WB);
    store(&mut b, 0x10, x, 0x4433_2211, WB);
    assert_eq!(
        (state(&b, A), state(&b, A + 0x20)),
        (Some(true), Some(true))
    );
    assert_eq!(memory(&mut b, x), 0, "both parts wait for a write-back");
    for addr in [A, A + 0x20] {
        op(&mut b, DcacheOp::Flush { pc: 0, addr });
    }
    assert_eq!(memory(&mut b, x), 0x4433_2211);
    // a line a DMA wrote elsewhere: the store survives the invalidation
    let mut b = bus(true, true);
    load(&mut b, 0, A, WB);
    b.test_dma_write(DMA, A, &[7; 4]);
    store(&mut b, 0x10, x, 0x4433_2211, WB);
    for addr in [A, A + 0x20] {
        op(&mut b, DcacheOp::FlushInv { pc: 0, addr });
    }
    assert_eq!(load(&mut b, 0, x, WB), 0x4433_2211);
    // a load allocates both lines and sees a stale byte in the second
    let mut b = bus(true, true);
    load(&mut b, 0, x, WB);
    assert!(state(&b, A).is_some() && state(&b, A + 0x20).is_some());
    b.test_dma_write(DMA, A + 0x20, &[9]);
    assert_eq!(load(&mut b, 0x14, x, WB), 0);
    assert_eq!(
        classes(&b),
        [(Class::DmaWriteUnderLine, false), (Class::StaleRead, true)]
    );
}

#[test]
fn an_uncached_access_half_under_a_line_is_whole() {
    // only the first line is present, dirty: the first half is memory's, the second the RAM's
    let x = A + 0x1e;
    let mut b = bus(true, true);
    b.write(x, Width::B4, 0x4433_2211).unwrap();
    store(&mut b, 0, A + 0x1c, 0xffff_ffff, WB);
    assert_eq!(load(&mut b, 0, x, UC), 0x4433_2211);
    store(&mut b, 0, x, 0x8877_6655, UC);
    assert_eq!(memory(&mut b, x), 0x8877_6655);
    assert_eq!(
        load(&mut b, 0, A + 0x1c, WB),
        0xffff_ffff,
        "the line keeps its own"
    );
    // each half by its own page's mode: the second page is uncached
    let mut b = bus(true, true);
    let op = DcacheOp::Store {
        pc: 0,
        addr: x,
        width: 4,
        value: 0x4433_2211,
        mode: WB,
        end: UC,
    };
    assert_eq!(b.dcache(&op), DcacheAnswer::Normal);
    assert_eq!((state(&b, A), state(&b, A + 0x20)), (Some(true), None));
}

#[test]
fn a_core_store_after_a_dma_write_is_the_newest() {
    for contents in [true, false] {
        let mut b = bus(contents, true);
        load(&mut b, 0x40, A, WB);
        b.test_dma_write(DMA, A, &[1, 2, 3, 4]);
        store(&mut b, 0x44, A, 0x55, WB);
        assert_eq!(load(&mut b, 0x48, A, WB), 0x55);
        op(&mut b, DcacheOp::Flush { pc: 0x4c, addr: A });
        assert_eq!(memory(&mut b, A), 0x55);
        assert_eq!(classes(&b), [(Class::DmaWriteUnderLine, false)]);
    }
}

#[test]
fn a_dma_write_after_a_core_store_is_the_newest() {
    for contents in [true, false] {
        let mut b = bus(contents, true);
        store(&mut b, 0x40, A, 0x55, WB);
        b.test_dma_write(DMA, A, &[1, 2, 3, 4]);
        assert_eq!(
            memory(&mut b, A),
            0x0403_0201,
            "the second DMA reads the first's"
        );
        assert_eq!(classes(&b), [(Class::DmaWriteUnderLine, false)]);
    }
    // an uncached store is the same: memory's bytes are then the newest
    let mut b = bus(true, true);
    store(&mut b, 0x40, A, 0x55, WB);
    store(&mut b, 0x44, A, 0x66, UC);
    assert_eq!(load(&mut b, 0x48, A, UC), 0x66);
    assert_eq!(classes(&b), [(Class::BypassStoreUnderLine, false)]);
    // the write-back over them is still a clobber
    op(&mut b, DcacheOp::Flush { pc: 0x4c, addr: A });
    assert_eq!(classes(&b)[1], (Class::Clobber, true));
}

#[test]
fn a_debugger_write_reaches_the_line_and_memory() {
    let poke = |b: &mut SystemBus| b.write_untraced(A + 0x1e, Width::B4, 0x4433_2211).unwrap();
    // clean lines, one with a DMA's bytes under it
    let mut b = bus(true, true);
    load(&mut b, 0, A, WB);
    load(&mut b, 0, A + 0x20, WB);
    b.test_dma_write(DMA, A, &[9; 32]);
    poke(&mut b);
    assert_eq!(memory(&mut b, A + 0x1e), 0x4433_2211, "a DMA reads it");
    for addr in [A, A + 0x20] {
        op(&mut b, DcacheOp::FlushInv { pc: 0, addr });
    }
    assert_eq!(load(&mut b, 0, A + 0x1e, WB), 0x4433_2211);
    // a dirty line: neither the line nor memory has the old bytes
    let mut b = bus(true, true);
    store(&mut b, 0, A + 0x1c, 0xffff_ffff, WB);
    poke(&mut b);
    assert_eq!(memory(&mut b, A + 0x1e), 0x4433_2211);
    op(&mut b, DcacheOp::FlushInv { pc: 0, addr: A });
    assert_eq!(load(&mut b, 0, A + 0x1c, WB), 0x2211_ffff);
}

#[test]
fn every_seed_has_its_own_random_order() {
    let run = |seed| {
        let mut b = bus_with(DcacheConfig {
            contents: true,
            policy: Policy::Random,
            seed,
            ..DcacheConfig::default()
        });
        (0..64u32)
            .map(|k| {
                load(&mut b, 0, A + k * 0x2000 % 0x10000, WB);
                state(&b, A).is_some()
            })
            .collect::<Vec<_>>()
    };
    for k in [0, 1, 2, 5] {
        assert_ne!(
            run(2 * k),
            run(2 * k + 1),
            "seeds {} and {}",
            2 * k,
            2 * k + 1
        );
    }
}

#[test]
fn a_prefetched_line_is_the_lru_sets_newest() {
    let mut b = bus_with(DcacheConfig {
        contents: true,
        policy: Policy::Lru,
        ..DcacheConfig::default()
    });
    load(&mut b, 0, A, WB);
    let addr = A + 0x2000;
    op(
        &mut b,
        DcacheOp::Prefetch {
            pc: 0,
            addr,
            mode: WB,
        },
    );
    load(&mut b, 0, A + 0x4000, WB);
    assert!(state(&b, addr).is_some(), "the prefetched line stays");
    assert_eq!(state(&b, A), None, "the older one goes");
}
