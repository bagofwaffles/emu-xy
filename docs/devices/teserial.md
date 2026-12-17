# teserial framing for the serial peers (`devices::teserial`)

Reuses `uart::UartPeer`'s COBS encoder/decoder. Frame `{route, seq, id, len, data, crc8}`; the
CRC-8 table is read from guest memory, never embedded. **Observed:** the bootloader's table is at
`0x11900280`; the OS image carries the same 256 bytes in its L1 data A block at `0x11801200`
(found by searching `os.ldr` for the bootloader run's table, then locating the LDR block). A peer
lives through both images, so it tries each candidate and takes the first that is a CRC table
(256 distinct bytes, affine in the index: `t[a ^ b] = t[a] ^ t[b] ^ t[0]`); at the bootloader's
`0x11801200` the check fails, as it should. Without a table the frame goes out with CRC 0 and
`uart<n> peer no crc table` is logged once. Replies use the nibble-swapped route; unsolicited
frames `node << 4 | 1` (the Blackfin is node 1: a plain send to the PSoC is `0x14`). Replies are
logged `uart<n> peer frame <route> <id> +<len>` as the subset's peer logs them.

**Another image's table:** an OS board file's `[os] crc_table = <addr>` replaces the two
candidates with that guest address, and `[os] crc_whiten = <byte>` XORs every input byte into the
index, `crc = t[crc ^ b ^ whiten]` (default 0, the factory lookup). For an image whose CRC whitens its
input (waffle-boot, an open bootloader, whitens with `0xa5`), the values come from that image's
own source and go in its board file, never here. With neither key the lookup is as above, and
the config hash does not change.

**A computed check byte:** `[os] crc = "s06"` ([board.md](../board.md)) makes the framer compute the
byte from the published parameters of waffle-boot's specification S-06.003 (polynomial `0x4D` least
significant bit first, every input byte XORed with `0xA5`, from 0, no final XOR), reading nothing
from guest memory. It cannot warn and it caches no table, so its snapshot is that of a lookup framer
with no table; the config hash keeps a restore in the same mode. The incoming path checks no check
byte in either mode: `Framer::split` takes the fields and drops the last byte unread.

**Tests:** `teserial::tests` (the table check, routes, the default unwhitened CRC and a whitened
one, the computed byte and its second form, a computing framer with no table and over junk, its
snapshot, `split` ignoring the check byte); `board::os_snap::tests::the_peers_crc_keys_parse_and_enter_the_hash`
and `the_peers_computed_crc_key`; the PSoC and Nordic tests check every frame's CRC against the test
table, and each has one in computed mode; `devices/tests/s06_factory_table.rs` (`$OPXY_IMAGES`).
