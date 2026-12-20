# CAN0 and CAN1 at rest (`devices::can`)

**HRM:** Rev 1.0 chapter 27, "Controller Area Network (CAN)"; addresses Appendix A (CAN0 at
`0x2006C000`, CAN1 at `0x2006D000`; control registers `+0x200` to `+0x2CC`, acceptance masks
`+0x300` to `+0x3FF`, mailboxes `+0x400` to `+0x7FF`); the unimplemented-address status bit
p. 27-19 and Table 27-20 (`CAN_GIS.UIAIS`, bit 5, R/W1C, p. 27-48); `CAN_GIF` Table 27-18;
`CAN_INT` Table 27-21 (p. 27-50: `GIRQ` bit 2, `CANTX` bit 6, read-only, its reset value set
by the pin).

The OP-XY firmware never touches CAN, and the model has no controller: no CAN bus, no mailbox
transfers, no interrupt request to the SEC, no error counters that move. It makes the page read
as the hw-sweep read passes of both chips show it ([measured.md](measured.md), "Words a manual
or a public source explains"). The OS board installs it on both cores, as the last devices of
each bus.

| Offset | What a read returns | From |
| --- | --- | --- |
| `+0x000` to `+0x1FF` | the register at `+0x200 + (offset & 0xFF)`: the control registers repeat every `0x100` below `+0x300`, on both blocks | measured |
| `+0x2A8`, `+0x2D4` (and their repeats) | `0xF5C0` and `0x0104`, read-only: `version` and `version2` in Linux's Blackfin CAN header (offsets only) | public source and measured |
| `CAN_INT` | storage with `CANTX` (bit 6) set, the transmit pin recessive while idle, and `GIRQ` (bit 2) while `CAN_GIF` is not 0 | manual and measured |
| `CAN_GIF` | `CAN_GIS & CAN_GIM` | manual |
| `CAN_GIS` | storage; bit 5 (`UIAIS`) is set by any read or write of an unimplemented offset; a write clears the bits written as 1 | manual and measured |
| every offset the HRM lists no register at (the holes between the control registers, `+0x2D8` to `+0x2FC`, `+0x800` to `+0xFFF`, and their repeats) | 0; a write is dropped; either sets `UIAIS` | manual |
| the other listed registers, masks and mailboxes | storage, with the HRM's reset values (`reset_values.tsv`) | manual |

A write to a repeat below `+0x200` is stored at its own address, as before the model: the read
passes show the repeats only for reads. On the unit `GIS` reads `0x20` on the master, whose pass
read the whole page from `+0x000` (the hole repeat at `+0x034` comes before `GIS`'s repeat at
`+0x094`), and 0 on the slave, whose pass read only the listed registers; the model gives both.
Which offsets the silicon counts as unimplemented beyond the HRM's list, and whether the
repeats of a hole count, is not measured: the model takes the HRM's list and counts a repeat by
the offset it repeats.

The device keeps no state of its own (`Device::stateless`): everything is in the backing store,
so it is in no snapshot of its own and adding it changed no snapshot.
