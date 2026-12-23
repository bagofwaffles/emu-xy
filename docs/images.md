# Images

The emulator never ships teenage engineering's images. It loads them at run time from paths the
user supplies. The `images` crate (`crates/images`) reads and writes the formats involved:

| Module | Format | Written from | Byte-exact oracle |
| --- | --- | --- | --- |
| `ldr` | ADSP-BF70x LDR boot streams (`os.ldr`, `bootloader.ldr`, spiboot, the flash slots) | the LDR block-header format; the bootloader's two-stage LDR | the real `os.ldr` and `bootloader.ldr` re-pack identically |
| `flash` | the master's 1 MiB SPI NOR flash | the flash's observed layout | the real `opxy_flash.bin` |
| `flash::build`, `first_stage` | a flash built around a bootloader, with the emulator's own first stage ([board.md](board.md), "Boot source") | the same layout; the ROM's `adi_rom_Boot` call | parse-back; the first stage's length and CRC-32 against waffle-boot's S-18.003 |
| `yaffs` | the `/yaffs2` volume in TE's eMMC format | the OS's `yaffs_te_drv.c` | the maintainers' yaffs2 image builder |
| `fat` | FAT12/16/32, and the OS's FAT32 samples volume | the OS's FatFs R0.14b `f_mkfs` | the maintainers' FAT image builder |
| `emmc` | the slave's eMMC: geometry, OS boot-partition records, a sparse container | the OS's RSI driver and SPI bridge | parse-back |

The image builders named as oracles are the maintainers' own tools and are not public; the tests
that use them report themselves skipped without them. Hex addresses below are OS functions.

## `opxy-mkemmc`

No image of a real unit's eMMC exists, so one is synthesised from the OS LDR and the factory
content directory. The binary is `opxy-mkemmc` in `crates/images`.

```
cargo run --release -p images --bin opxy-mkemmc -- \
    --os "$OPXY_IMAGES/blackfin/bin/os.ldr" \
    --content "$OPXY_IMAGES/blackfin/content" \
    -o opxy.emmc
cargo run --release -p images --bin opxy-mkemmc -- info opxy.emmc
cargo run --release -p images --bin opxy-mkemmc -- extract opxy.emmc fat-volume fat.raw
```

| Option | Meaning | Default |
| --- | --- | --- |
| `--os PATH` | OS LDR for boot partition A (boot partition 1) | required |
| `--os-b PATH` | OS LDR for boot partition B (boot partition 2) | the same as A |
| `--active a\|b` | the partition whose sector-0 header is active; the other's sector 0 stays erased | `a` |
| `--boot-size-mult N` | EXT_CSD[226] `BOOT_SIZE_MULT`, in 128 KiB units | `65` (see below) |
| `--content DIR` | host directory for the yaffs2 volume | none (an empty volume) |
| `--content-at PATH` | where `DIR` goes in the volume (`/`-separated, `''` for the root) | `content` |
| `--include-hidden` | include names starting with `.` | excluded |
| `--time SECONDS` | atime/mtime/ctime of every yaffs2 object | `0x5f000000` |
| `--fat format\|erased` | FAT volume formatted as the OS formats it, or left erased | `format` |
| `--fat-vsn HEX` | the FAT volume serial number | f_mkfs's value at the FAT epoch: `0120ffc1` |
| `--fat-dir DIR` | host directory copied into the FAT volume | none |
| `-o PATH` | output | required |

`info IMAGE` prints the geometry, the stored extents, both OS headers, what `mmc_load_os` would
load, the yaffs2 object count and the FAT volume. `extract IMAGE PART OUT` writes one partition
(`boot1`, `boot2`, `user`), the FAT drive in FatFs sector order (`fat-drive`, MBR first), or just
the FAT volume (`fat-volume`, from its boot sector) as a raw file, seeking over holes so the file
is sparse where the host supports it. `fsck_msdos -n` on macOS accepts the extracted volume.

Everything is deterministic: the same inputs and options give the same bytes on every host.
Directory entries are added in byte order of their UTF-8 names; names must be UTF-8 and at most
255 bytes (yaffs2) or 255 UTF-16 units (FAT).

Why the defaults:
- **Content under `content/`.** The OS opens its content by relative paths (`content/presets/...`,
  `content/op1.json`), and `posix_make_abs_path` prefixes a relative path with `/yaffs2/`,
  so the factory directory belongs at
  `/yaffs2/content`.
- **Hidden names excluded.** A copied factory directory can carry dot-directories left by host
  tooling; they are not content.
- **The OS image unencrypted.** `mmc_load_os` decrypts only when the header says so, with a key from
  the unit's OTP. A synthesised card has no key, so the header says `encrypted = 0` and the LDR is
  stored in plaintext.

## The eMMC image layout

### Geometry, as the firmware requires it

| Property | Value | Firmware reference |
| --- | --- | --- |
| Sector size | 512 bytes | OS `8c04a5f4` / `8c04a680` (CMD17 / CMD18 with block size `0x200`), bootloader `rsi_read_block_impl`; `disk_ioctl` GET_SECTOR_SIZE `0x200` (OS `8d4f991c`) |
| User area | `0x1cf8000` sectors (14.48 GiB) | `yaffs_te_emmc_open` (OS `8d4fe068`) asserts `rsi_get_sector_count() == 0x1cf8000` (`yaffs_te_drv.c:130`); the count is EXT_CSD SEC_COUNT (OS `8c04b6c0`) |
| Erase group | `0x400` sectors | asserted by `yaffs_te_emmc_open` (`yaffs_te_drv.c:131`) on OS `8c04a368` |
| Optimal write size | must divide 8 | asserted (`yaffs_te_drv.c:132`) on EXT_CSD[265] (OS `8c04a350`); the device model's choice, not stored |
| Boot partitions | EXT_CSD[226] × 128 KiB each | OS `8c04b760`, bootloader `rsi_get_boot_partition_size`: read from the card at run time |

The boot partition size is the one geometry value the firmware does not fix. It only bounds it:
`mmc_write_os` refuses an OS when `len + 0x200` exceeds the partition, `boot_os` loads at most
`0x800000` bytes (`mmc_load_os(0x8a000000, 0x800000)`), and `upgrade_blackfin_os` accepts at most
`0x800000`. A card that takes every OS the firmware accepts therefore needs at least `0x800200`
bytes, so the default `BOOT_SIZE_MULT` is 65 (8 MiB + 128 KiB), the smallest value that does. The
real part's value is unknown; a unit's log line "boot partition size: %dkB" would settle it.
The current `os.ldr` (`0x241700` bytes) fits from `BOOT_SIZE_MULT` 19 up.

### Boot partitions 1 (A) and 2 (B)

| Sector | Contents |
| --- | --- |
| 0 | `mmc_os_header`: u32 `format` = 3, u32 `length`, u32 `crc` (CRC-32 of the LDR), u8 `active` = 1, u8 `encrypted` = 0, zeros to 512 bytes |
| 1 … | the OS LDR, `length` bytes, zero-padded to a sector |

This is the state `mmc_write_os` leaves: the image from
sector 1, the header in sector 0 of the partition just written, and sector 0 of the other
partition erased, so exactly one is active. `mmc_load_os` reads partition 1's header, falls back
to partition 2 when it is not active, reads `(length >> 9) + 1` sectors from sector 1 and checks the
CRC. With `--active b`, partition 1's sector 0 is erased and the bootloader takes the fallback.

These per-partition headers are the eMMC's records: the SPI flash's metadata record and boot
selector (`0xC000`, `0xD000`) are not on the eMMC, and the `flash` module handles them.

### User area

| User sectors | Contents | Reference |
| --- | --- | --- |
| `0`–`0x47ffff` | yaffs2, 0x1200 blocks of 128 chunks of 8 sectors | `yaffs_te_mount` (OS `8d4fe514`): blocks 0..`0x11ff` |
| `0x480000`–`0xcf7fff` | unused (erased) | |
| `0xcf8000`–`0x1cf7fff` | the FAT volume, FatFs sectors `0xcf8000`–`0xffffff` then `0`–`0xcf7fff` | `fat_diskio.cpp` (OS `8d4f98a0`): FatFs sector s is user sector s + `0x1000000` for s < `0xcf8000`, else s |

**yaffs2** (the OS's `yaffs_te_install`, `8d4fe440`):
- **Chunks:** 4096-byte chunks with inband tags. The data area is `0xff0` bytes; `yaffs_packed_tags2_tags_only {seq, obj_id, chunk_id, n_bytes}` takes the last 16 bytes. Physical block b holds yaffs block b + 1.
- **Sequence numbers:** each block has one, from `0x1001`. Erased is all zeros: TE's yaffs treats sequence 0 as empty.
- **Write order:**
  - a directory's header comes before its children;
  - a file's data chunks (chunk ids 1, 2, …) come before its header;
  - object ids run from `0x101` in that order.
- **Header chunks:**
  - the object header sits in a buffer filled with `0xff`, with the fields set the way the firmware's `yaffs_update_oh` sets them for a new object;
  - the tags carry the extra header info: the type in the object id's top nibble, the parent in the chunk id with bit 31 set, and the file size or equivalent id in `n_bytes`.
- **What is not written:** no checkpoint, so the OS mounts by scanning. There is no summary chunk either; the scan does not need one.
- **Reserved blocks:** the builder keeps the 5 blocks `yaffs_te_install` reserves. The factory content uses 252 of the 4608 blocks.

**FAT** (the OS's samples volume): `spi_bridge_io.cpp` (OS `8c0c164c`) mounts it and, when that
fails, `samples_fat32.cpp` (OS `8d4fdd1c`) formats it with FatFs R0.14b `f_mkfs` (OS `8c050454`)
and the parameters `{FM_FAT32, 2 FATs, align 0, n_root 0, au_size 0}`, then `f_setlabel("XY")`.
`disk_ioctl` answers `0x1000000` sectors and an erase block of `0x400`. Following that code,
`--fat format` writes:

| FatFs sector | Contents |
| --- | --- |
| 0 | MBR (`create_partition`, OS `8c0502b0`): one partition, type `0x0C`, LBA 63, `0xffffc1` sectors, CHS with 255 heads |
| 63 | boot sector: `EB FE 90 "MSDOS5.0"`, 64 sectors per cluster, 959 reserved sectors, 2 FATs of 2049 sectors, root cluster 2, serial = `get_fattime() + 0xffffc1`, label field `NO NAME`, `FAT32` |
| 64, 69, 70 | FSInfo (free = clusters − 1, last allocated = 2), backup boot sector, FSInfo copy |
| 1022, 3071 | the two FATs: entries 0–2 = `0xFFFFFFF8`, `0xFFFFFFFF`, `0x0FFFFFFF` |
| 5120 | the root directory (cluster 2, on a `0x400` boundary): the volume label entry `XY` |

262,064 clusters of 32 KiB. The serial number is time-dependent on a unit (`get_fattime` reads the
RTC); the default is the value for 1980-01-01 00:00, the FAT epoch. With `--fat-dir`, files and
directories follow the label in the root directory: LFN entries and a generated `BASE~N.EXT` short
name for anything that is not an upper-case 8.3 name, clusters allocated first fit, every
timestamp at the FAT epoch. `--fat erased` leaves the area blank and the OS formats it at its first
mount, as it would a factory-reset unit's (the bootloader's factory reset erases the volume's first
erase group, `yaffs_te_erase_fat_volume_start`).

### The container file

A card is 14.5 GiB, almost all of it erased, so `opxy-mkemmc` writes a sparse container rather
than a raw image. Unstored sectors read as zero, which is the eMMC's erased state on this device.
All fields are little-endian:

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 8 | magic `OPXYEMMC` |
| 8 | 4 | version, 1 |
| 12 | 4 | sector size, 512 |
| 16 | 8 | user area sectors |
| 24 | 8 | sectors per boot partition (= `BOOT_SIZE_MULT` × 256) |
| 32 | 4 | erase group sectors |
| 36 | 1 | `BOOT_SIZE_MULT` (EXT_CSD[226]) |
| 37 | 1 | erased value, 0 |
| 40 | 4 | number of extents n |
| 48 | 8 | file offset of the first extent's data |
| 64 | 32 × n | extents: u32 partition (0 user, 1 boot1, 2 boot2: EXT_CSD[179] numbering), u32 reserved, u64 first sector, u64 sector count, u64 file offset |
| … | | each extent's sectors, in table order, starting on a 512-byte boundary |

Extents are sorted by partition, then by sector, and do not overlap; a reader rejects anything else.
`images::emmc::EmmcImage::open` reads a container. It offers `read_sectors(partition, lba, n)`
and `write` for the device model, and `load_os`, `scan_yaffs` and `fat_volume` for checking. The
factory content gives a 136 MB container.

## The storage browser (`card`)

`images::card` lists, reads and changes both volumes of a card in place, through the user area's
sectors (`card::CardRead`, `card::CardIo`; `EmmcImage` implements both, the window's live card
the first). `card::Editor` makes a run of changes with each volume opened once: new folders,
files and folders put in, renames, moves and deletions. The window's Storage tab is built on it
(`docs/frontend.md` "Storage"). An error leaves the card half changed, so callers edit a copy and
drop it on an error.

- **yaffs2** (`/yaffs2`): listed from a scan of every block's tags and the object headers
  (`ScannedVolume::scan_meta`, no file data). Written by `yaffs::Appender` as yaffs writes after a
  mount: chunks go into empty blocks (first chunk's sequence number 0), each block numbered one
  above the highest sequence number in use, objects get ids above every id any chunk names, and a
  file is its data chunks then its header, as the builder writes. A deletion is a header that
  moves the object to the deleted directory (`deleted`, with the shrink flag and a size of 0),
  the way `yaffs_unlink_file_if_needed` leaves an object, so the next scan drops it and its data
  chunks; nothing already written is changed. A checkpoint (blocks whose chunks carry sequence
  number `0x21`) is erased first: it describes the volume without the new blocks, and a mount
  that found one would trust it instead of scanning. The appender keeps `RESERVED_BLOCKS` + 32
  blocks empty. A file with data chunks newer than its header (the OS had it open) is as long as
  they reach, as the OS's scan finds it.
- **A rename or a move on yaffs2** is one new header for the same object id: the object's own
  header with the parent and the name changed, in a newer chunk. The next scan takes the newest
  header, so the object has its new place; its data chunks, times, mode and owner are untouched,
  and a folder's contents, which name it by id, go with it. The form is the one the maintainers'
  yaffs2 builder writes for its renamed file, which the oracle test reproduces byte for byte. One
  chunk is written, so there is no state between the old name and the new.
- **FAT** (`/fat32`): `fat::FatEditor` on the FAT32 volume found as FatFs finds it: entries with
  LFN entries and a generated short name as `FatWriter` writes them, in the first run of free
  slots (the directory grows by a zeroed cluster when there is none), clusters first fit from the
  FSInfo's last allocated cluster; deletion marks the entries `0xE5` and frees the chains. The
  changed FAT sectors go to both FATs and the FSInfo's free count and hint are rewritten. Times
  are the host file's modification time, packed in UTC. A short entry's lower-case bits (byte 12,
  how FatFs stores `kick.wav` without LFN entries) are read.
- **A rename or a move on FAT** writes new directory entries carrying the old short entry's
  attributes, times, first cluster and size, and marks the old ones free; the clusters stay where
  they are. In one folder both are one write of the directory; between two, the new entry is
  written before the old one goes. A folder that moves has its `..` pointed at its new parent. A
  change of case alone is a rename.
- **Names** (`card::name_problem`): FAT takes 1 to 255 UTF-16 units without `"*/:<>?\|`, control
  characters or a space or full stop at the end, and compares without case; yaffs2 takes 1 to 255
  bytes without `/` or control characters. A host file whose name FAT cannot hold is added with
  `_` in place of what it cannot.
- **Tests** (`tests/synthetic.rs`): both volumes of a card `opxy-mkemmc` builds from a small tree
  list as the host tree; files and folders added read back through the existing readers
  (`scan_yaffs().tree()`, `FatReader::tree`) as the old tree plus exactly the additions, with
  replacement and a folder grown past one cluster; saved items are the card's bytes; deletions
  take entries and clusters back; an append erases a checkpoint and uses the next sequence
  number. Renames and moves (long, non-ASCII and case-only names, files and folders, up and down
  the tree) leave the same bytes and dates under the new paths, and the FAT volume passes a check
  of its structure after each: both FATs equal, no cluster lost or shared, every `.` and `..`
  right. `fsck_msdos -n` on an extracted volume after adds and deletes, and after the renames and
  moves, was also run by hand.

### Keeping a run's changes (`changes`)

`images::changes` compares two states of one card by their files: `diff` names what was added,
removed or changed on a volume, given the sectors that may differ (only files that lie on one, or
whose place, size or kind changed, are read; a time alone is no difference) and the paths to leave
out; `keep` builds the card to store: the FAT volume sector by sector, the yaffs2 volume's changes
written into the old volume as `card::add` and `card::delete` write, then compared with the live
card again. `copy_all` is the card as it stands, for what `keep` cannot write (a changed link, no
room). `Skipped` tells from the tags of newly written chunks that all of them belong to left-out
paths. The window saves the unit's own writes with it ([frontend.md](frontend.md), "Storage").

## What is verified, and how

Run `OPXY_IMAGES=/path/to/images cargo test -p images -- --nocapture`. Each test prints `PASS` or
`SKIPPED` with its reason.
- **LDR:** `os.ldr` and `bootloader.ldr` are parsed, and the writer rebuilds every header from its fields. It recomputes the checksum and each FIRST block's offset to its DXE's INIT or FINAL block. Both files come out byte-identical. A control test shows a changed field changes the output.
- **Flash:** `opxy_flash.bin` passes the layout checks.
  - The selector reads `{1, 1}`, so slot 1 at `0x88000` is selected and verified.
  - Both slot CRCs match their records. spiboot is `0x86c0` bytes, and no programmed byte lies outside the seven areas.
  - Slot 1 equals `bootloader.ldr`.
- **yaffs2:** the writer reproduces the maintainers' yaffs2 builder's 2 MiB image byte for byte, on the tool's own fixed tree: the objects, the rename in block 1 and the shrink-header deletion. The tool takes no input directory.
  - `VolumeBuilder`, the code `opxy-mkemmc` runs, reproduces the tool's block 0 when given the tool's header convention.
  - `opxy-mkemmc` itself fills headers as the firmware's `yaffs_update_oh` does. That convention differs from the tool's only in `rdev` and in the size fields of non-files, and a unit test pins exactly those bytes.
  - A volume built from `blackfin/content` reads back to the same tree and bytes as the host directory. The reader was first checked on the tool's image.
- **FAT:** the writer reproduces the maintainers' FAT builder's FAT12, FAT16 and FAT32 images byte for byte, on the tool's fixed tree. The tool's geometry JSON matches the derived layout. The reader recovers the tool's files.
  - The OS-format volume has no oracle. It is checked against FatFs R0.14b's `f_mkfs` arithmetic, by parse-back, and by `fsck_msdos -n` (run by hand on macOS).
- **eMMC:** `opxy-mkemmc` on the real OS and content parses back as follows.
  - `mmc_load_os` finds boot partition 1 active and loads the OS with a matching CRC. Partition 2 holds the same image under an erased header.
  - The yaffs2 tree equals the host's.
  - The FAT volume's MBR is at user sector `0x1000000` and its boot sector at FatFs sector 63, with the computed layout and the label `XY`.
  - `--active b` makes the loader fall back to partition 2.
