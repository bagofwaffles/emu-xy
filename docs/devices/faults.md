# CPLB and memory-protection faults: what the bus and devices produce

The firmware's handlers expect CPLB and memory-protection faults with the right `EXCAUSE`
codes. The CPLBs, their checks and the exception sequencing are core state
([interfaces.md](../interfaces.md)): the core raises every
`EXCAUSE`. What the bus and devices contribute:

| Source | Fault | `EXCAUSE` (`BusFault::excause`) | Status the core sets |
| --- | --- | --- | --- |
| bus: no region, a hole, an unclaimed window address | `Unmapped` | 0x23 data / 0x29 fetch | `ILLADDR` (bit 19) in `L1DM_DSTAT` / `L1IM_ISTAT`, address in `*_FAULT_ADDR` |
| bus: an unclaimed MMR under the `Fault` policy | `UnmappedMmr` | 0x23 | `ILLADDR` (PRM: "accesses to non-existent MMRs generate an Illegal Access exception") |
| bus: a master read of an MMR address that faulted on a unit (the OS board, default on; [measured.md](measured.md)) | `ReadRefused` | 0x2e | `L1DM_DSTAT` = `0x00020000` (MODE, supervisor; RW 0, a read), the address in `L1DM_DCPLB_FAULT_ADDR`, as the fault-status pass measured; the owning block's address error bit ([measured.md](measured.md)) |
| bus: MMR access not aligned to its width | `Misaligned` | 0x24 (0x2a fetch) | — |
| bus: write to the boot ROM | `ReadOnly` | 0x23 | — |
| core: CPLB miss / multiple hits / protection | — | 0x26 / 0x27 / 0x23 data; 0x2c / 0x2d / 0x2b fetch | `DSTAT`/`ISTAT` FAULT bits (the entry), RW, MODE, DAG |
| core: MMR from User mode, dual MMR access | — | 0x2e | — |
| core: exception inside a handler | — | 0x25 | PRM: "a double fault interrupt is sent to the SEC" |

`BusFault::illegal_address()` tells the core when to set `ILLADDR`
(PRM Tables 7-26 and 7-18). No `BusFault` case is missing for the firmware's handlers: they decode
the CPLB codes and 0x23, and every bus-side condition maps onto an existing case.

**What the handlers read** (`// observed:`): the bootloader installs handlers for events
`0x130022`–`0x13002e` and dispatches by `SEQSTAT.EXCAUSE` (`rtl_exception_vector`); every one
prints a backtrace and hangs; CPLB misses raise fatal (8, `0x310`/`0x320`/`0x330`/`0x340`, +1
for an instruction fault) with the faulting address. The OS installs
a CPLB handler for 0x23, 0x26, 0x2c, 0x2d that reads `L1DM_DSTAT` and both fault addresses and
rewrites the CPLB tables; its exception reporter reads `DSTAT`, `ISTAT`, both fault addresses
and `IMASK` for every exception.

**Device side, not modelled:** the double-fault SEC source (its SID is the HRM's; the core cannot
notify a device through the current interfaces, so a board would raise it); the DMA error path
(`STAT` IRQERR, error cause bits, SID 0x1a): no transfer the models perform fails; a system
"hardware error" for an access the fabric cannot complete (PRM §Hardware Error Interrupt, a SEC
source) — the bus faults such accesses synchronously instead.

`0x29` (I-fetch access exception) appears in the PRM's Table 4-13 (priorities) but not in Table
4-12's descriptions, where 0x2b is the illegal-fetch code; `BusFault::excause` keeps 0x29 for a
fetch from a non-existent location.
