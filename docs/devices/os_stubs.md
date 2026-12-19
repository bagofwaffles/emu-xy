# OS-run MMRs with no device model (`os_stubs`)

An audit of one 8 s guest run of the OS board with the factory content (`OsBoard::mmr_audit`,
written as `mmr_master.tsv` and `mmr_slave.tsv` beside `os_report.txt`). Counted from the first
OS instruction on each core; the bootloader phase is covered by the bootloader comparison runs.

| Class | Master | Slave | Meaning |
| --- | --- | --- | --- |
| `core` (served inside `cpu-bf`: L1 control, CPLBs, CEC) | 67 | 67 | modelled |
| device, no access fell to the backing store | 42 | 41 | modelled |
| `backing:<device>` (claimed; some access read or wrote the backing store) | 174 | 142 | modelled by the latch convention in [README.md](README.md) (registers a device leaves as read-back-what-was-written, or values it stores there itself, such as the UART RX rings' `XCNT_CUR`) |
| unclaimed, to the backing store | 14 | 5 | the table below |

Every unclaimed address of that run, with the reason it is or is not benign. No device was
written for any of them.

| Address | Register (HRM Appendix A) | Core | Accesses (r/w) | Status | Reason |
| --- | --- | --- | --- | --- | --- |
| `0x20040404` | `PADS0_PCFG0` | both | 1/1 | benign stub | pad configuration, read-modify-write once; the emulator has no pads, and read-back is the reset-then-written value |
| `0x20205020` | `SCB0_IB7_SYNC` | both | 0/1 | benign stub | interconnect sync mode, written once; the bus fabric is not timed |
| `0x202c2020` | `SCB0_MST30_SYNC` | both | 0/1 | benign stub | as above |
| `0x202c3020` | `SCB0_MST31_SYNC` | both | 0/1 | benign stub | as above |
| `0x1fc0a000` | `BP_CFG` (core MMR, PRM ch. 4 "Blackfin+ BP Register Descriptions", Tables 4-32 and 4-33, pp. 4-80..4-82) | both | 0/1 | benign stub | the branch predictor's configuration (see below); `BP_STAT` (`0x1fc0a004`) is never read. The emulator has no branch predictor, so the write has no functional effect. `cpu-bf` does not serve it and it falls to the backing store, which does not keep `CLRBP` (bit 0, R0/W) |
| `0x200d0001` … `0x200d0394` | USB0 | master | — | modelled | the OS board installs `devices::usb` on the master (`board::os_usb`, [usb.md](usb.md) "On the OS board"); every USB0 access of a detached content run is served by the device (`crates/cli/tests/os_usb.rs`) |

## Status and count registers read from the backing store

The `backing:<device>` class is benign for configuration registers (read-modify-write of what
the OS wrote). It is not for status, count or write-1-to-clear registers, so every
`backing:<device>` address with a backing read was named from HRM Appendix A and filtered for
`STAT`, `_CUR`, `_PRV`, `CNT`, `DATA`. Hits:

| Address | Register | Core | Backing reads | Status | Reason |
| --- | --- | --- | --- | --- | --- |
| `0x20087034` | `DMA11_XCNT_CUR` (UART0 RX) | both | 24159 / 6217 | modelled | the DMA model stores `XCNT` there when the ring starts and no byte arrives ([dma.md](dma.md), UART RX rings) |
| `0x20089034` | `DMA13_XCNT_CUR` (UART1 RX) | master | 3668 | modelled | as above |
| `0x20004404` | `SEC0_CSTAT` | both | 1 | benign stub | read once after the OS's own write; the SEC model keeps its pending state elsewhere |
| `0x2004301c`, `0x20043020` | `TIMER0_DATA_IMSK`, `TIMER0_STAT_IMSK` | slave | 1 each | benign stub | mask registers (the filter matched the name), read-modify-write once |

The polled registers of the storage and codec start-up are served by devices, with no backing access: `MSI0_ISTAT`
(`0x20076044`, rsi) and `TWI0_ISTAT`/`TWI0_IMSK` (`0x2004a020`/`24`, twi0).

## `0x1fc0a000`: `BP_CFG`

The PRM's text extraction gives the BP register list (Table 4-32) and the `BP_CFG` fields
(Table 4-33) but no addresses. The address (core MMR block `0x1fc0a000`: `BP_CFG`, `+4` `BP_STAT`) is from a Blackfin+
processor description outside the PRM; it fits the core MMR window `0x1fc00000`–`0x1fffffff` (PRM "Memory-Mapped Registers").

observed: the value written is `0x02778001`, once per core, by start-up code that runs `CSYNC`,
loads the value and stores it with an absolute 32-bit store (the bootloader's `_start` begins
with the same sequence; in `os.ldr` it is found once, at file offset `0x6a7e`). Decoded with
Table 4-33: `STMOUTVAL` (31:24) = 2; `CALL64EN` (22), `CALL32EN` (21), `RTSEN` (18), `JUMPEN` (17)
and `JUMPCCEN` (16) set; `CLRBP` (0) set, which clears the prediction table. Bits 20, 19 and 15
are also set; the text extraction does not describe them.

Branch prediction changes timing only. The core timing model (`cpu-bf` `timing`) does not use
this register, so the write is documented, not served. Serving it would mean a core MMR in
`cpu-bf` with no behaviour behind it. The bus keeps the written value but not `CLRBP`, which
Table 4-33 (p. 4-82) gives as R0/W, a write-one action: it reads `0x02778000` after the write,
as a unit does ([measured.md](measured.md)). The write itself is traced as made, and with
`timing-fetch` it still clears the timing model's table.
