//! The master CPU's 1 MiB SPI NOR flash image (`opxy_flash.bin`): layout checks and the slot the
//! boot selector names.
//!
//! Source: the flash map, the two bootloader slots and the metadata record as observed in
//! spiboot and the bootloader; the record layouts are the firmware's `MetadataRecord`,
//! `SpiFlashBootSelector` and `SpiFlashSlotRecord`.
//!
//! | Offset | Area | Room |
//! | --- | --- | --- |
//! | `0x00000` | spiboot, an LDR stream | `0xC000` |
//! | `0x0C000` | metadata record, `0x34` bytes, magic `0xDEADBABE` | one 4 KB sector |
//! | `0x0D000` | boot selector `{index, verified}` | one sector |
//! | `0x0E000` / `0x0F000` | slot 0 / slot 1 record `{crc32, length, 0xb004}` | one sector each |
//! | `0x10000` / `0x88000` | bootloader slot 0 / slot 1, LDR streams | `0x78000` each |
//!
//! [`build`] makes a flash from a bootloader alone, with the emulator's own first stage.
//!
//! Selection (spiboot `spiboot_main` and the bootloader's `boot_bfs_from_spi_flash`): index 0
//! selects slot 0, any other value slot 1. spiboot checks the slot's tag and CRC only while
//! `verified != 1`.

use crate::ldr::{Block, Ldr, LdrError};
use crate::le::{u16_at, u32_at};
use crate::Model;
use std::fmt;

pub const FLASH_SIZE: usize = 0x10_0000;
pub const SECTOR_SIZE: usize = 0x1000;
pub const SPIBOOT_OFFSET: usize = 0x0;
pub const SPIBOOT_ROOM: usize = 0xC000;
// observed: the flash offsets are constants in spiboot and the bootloader.
pub const METADATA_OFFSET: usize = 0xC000;
pub const METADATA_LEN: usize = 0x34;
pub const METADATA_MAGIC: u32 = 0xDEAD_BABE;
pub const SELECTOR_OFFSET: usize = 0xD000;
pub const SLOT_RECORD_OFFSETS: [usize; 2] = [0xE000, 0xF000];
pub const SLOT_OFFSETS: [usize; 2] = [0x10000, 0x88000];
// observed: upgrade_spi_bootloader's size check, the distance between the slots.
pub const SLOT_ROOM: usize = 0x78000;
// observed: spiboot_verify_slot checks the record's tag 0xb004; upgrade_spi_bootloader writes it.
pub const SLOT_TAG: u32 = 0xb004;
/// End of the area any code refers to; `0xE8000`–`0x100000` is unused.
pub const USED_END: usize = SLOT_OFFSETS[1] + SLOT_ROOM;
pub const ERASED: u8 = 0xFF;

/// A fatal layout problem: the image cannot be what spiboot and the bootloader expect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlashError {
    Size(usize),
    Spiboot(LdrError),
    SpibootTooLong(usize),
    SelectedSlot { slot: usize, problem: String },
}

impl fmt::Display for FlashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FlashError::Size(n) => {
                write!(f, "flash image is {n:#x} bytes, expected {FLASH_SIZE:#x}")
            }
            FlashError::Spiboot(e) => write!(f, "spiboot at 0: {e}"),
            FlashError::SpibootTooLong(n) => {
                write!(f, "spiboot ends at {n:#x}, past its room {SPIBOOT_ROOM:#x}")
            }
            FlashError::SelectedSlot { slot, problem } => {
                write!(f, "selected slot {slot}: {problem}")
            }
        }
    }
}

impl std::error::Error for FlashError {}

/// The boot selector at `0xD000`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootSelector {
    pub index: u8,
    pub verified: u8,
}

impl BootSelector {
    /// The slot spiboot and `boot_bfs_from_spi_flash` boot: 0 for index 0, else 1.
    // observed: spiboot_main and boot_bfs_from_spi_flash: index 0 selects slot 0, anything else slot 1.
    pub fn slot(&self) -> usize {
        if self.index == 0 {
            0
        } else {
            1
        }
    }
}

/// A slot record at `0xE000` / `0xF000`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotRecord {
    pub crc32: u32,
    pub length: u32,
    pub tag: u32,
}

/// The metadata record at `0xC000`. The serial and the calibration values are the unit's own;
/// callers should not log them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataRecord {
    pub raw: [u8; METADATA_LEN],
}

impl MetadataRecord {
    pub fn magic(&self) -> u32 {
        u32_at(&self.raw, 0)
    }
    /// The readers (bootloader `metadata_read`, the OS) zero the record when the magic differs.
    pub fn valid(&self) -> bool {
        self.magic() == METADATA_MAGIC
    }
    pub fn sku(&self) -> u16 {
        u16_at(&self.raw, 0x0e)
    }
    pub fn factory(&self) -> u16 {
        u16_at(&self.raw, 0x10)
    }
    /// The four u16 of a version at `+0x12` (OS) or `+0x1a` (software).
    fn version(&self, o: usize) -> [u16; 4] {
        [0, 2, 4, 6].map(|k| u16_at(&self.raw, o + k))
    }
    pub fn os_version(&self) -> [u16; 4] {
        self.version(0x12)
    }
    pub fn sw_version(&self) -> [u16; 4] {
        self.version(0x1a)
    }
    /// `0xAB0D` while an upgrade is in progress.
    pub fn state(&self) -> u32 {
        u32_at(&self.raw, 0x24)
    }
}

/// One bootloader slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub index: usize,
    pub offset: usize,
    pub record: SlotRecord,
    /// The record's tag is `0xb004` and its length fits the slot.
    pub record_ok: bool,
    /// The CRC-32 over `record.length` bytes matches the record.
    pub crc_ok: bool,
    /// The slot's LDR stream (to its FINAL block), or why it does not parse.
    pub stream: Result<Vec<Block>, LdrError>,
    /// Offset of the end of the stream within the slot.
    pub stream_len: Option<usize>,
}

/// A finding that does not stop the image from booting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// The metadata magic is not `0xDEADBABE`; the readers then use a zeroed record.
    MetadataInvalid { magic: u32 },
    /// The unselected slot's record, CRC or stream does not check out.
    OtherSlot { slot: usize, problem: String },
    /// The selected slot's CRC does not match but the selector says verified, so spiboot does
    /// not check it.
    SelectedCrcMismatchVerified { slot: usize },
    /// Programmed (non-`0xFF`) bytes outside the seven areas.
    Stray { start: usize, end: usize },
}

/// A checked flash image.
#[derive(Clone, Debug)]
pub struct FlashImage {
    pub data: Vec<u8>,
    pub spiboot: Vec<Block>,
    pub spiboot_len: usize,
    pub metadata: MetadataRecord,
    pub selector: BootSelector,
    pub slots: [Slot; 2],
    pub findings: Vec<Finding>,
}

fn check_slot(data: &[u8], index: usize) -> Slot {
    let ro = SLOT_RECORD_OFFSETS[index];
    let record = SlotRecord {
        crc32: u32_at(data, ro),
        length: u32_at(data, ro + 4),
        tag: u32_at(data, ro + 8),
    };
    let offset = SLOT_OFFSETS[index];
    let record_ok = record.tag == SLOT_TAG && record.length as usize <= SLOT_ROOM;
    let crc_ok = record_ok
        && crate::crc32::crc32(&data[offset..offset + record.length as usize]) == record.crc32;
    let area = &data[offset..offset + SLOT_ROOM];
    let (stream, stream_len) = match Ldr::parse_stream(area, 0) {
        Ok((b, end)) => (Ok(b), Some(end)),
        Err(e) => (Err(e), None),
    };
    Slot {
        index,
        offset,
        record,
        record_ok,
        crc_ok,
        stream,
        stream_len,
    }
}

fn slot_problem(s: &Slot) -> Option<String> {
    if s.record.tag != SLOT_TAG {
        return Some(format!(
            "record tag {:#x}, expected {SLOT_TAG:#x}",
            s.record.tag
        ));
    }
    if s.record.length as usize > SLOT_ROOM {
        return Some(format!(
            "record length {:#x} exceeds {SLOT_ROOM:#x}",
            s.record.length
        ));
    }
    match (&s.stream, s.stream_len) {
        (Err(e), _) => Some(format!("LDR stream: {e}")),
        (Ok(_), Some(end)) if end > s.record.length as usize => Some(format!(
            "LDR stream ends at {end:#x}, past the record length {:#x}",
            s.record.length
        )),
        _ => None,
    }
}

/// Runs of programmed bytes outside the areas the firmware uses, rounded to 16-byte lines.
fn stray_ranges(data: &[u8], spiboot_len: usize, slots: &[Slot; 2]) -> Vec<(usize, usize)> {
    let mut used: Vec<(usize, usize)> = vec![
        (0, spiboot_len),
        (METADATA_OFFSET, METADATA_OFFSET + METADATA_LEN),
        (SELECTOR_OFFSET, SELECTOR_OFFSET + 2),
        (SLOT_RECORD_OFFSETS[0], SLOT_RECORD_OFFSETS[0] + 12),
        (SLOT_RECORD_OFFSETS[1], SLOT_RECORD_OFFSETS[1] + 12),
    ];
    for s in slots {
        let len = (s.record.length as usize)
            .max(s.stream_len.unwrap_or(0))
            .min(SLOT_ROOM);
        used.push((s.offset, s.offset + len));
    }
    let inside = |o: usize| used.iter().any(|&(a, b)| o >= a && o < b);
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (o, &b) in data.iter().enumerate() {
        if b != ERASED && !inside(o) {
            let line = o & !0xf;
            match out.last_mut() {
                Some(r) if r.1 >= line => r.1 = line + 16,
                _ => out.push((line, line + 16)),
            }
        }
    }
    out
}

/// A flash for a unit that has only a bootloader: the emulator's own first stage at 0
/// ([`crate::first_stage`]), `bootloader` (an LDR stream) in both slots with their records
/// `{crc32, length, 0xb004}`, the selector `{0, 1}` (slot 0, trusted), everything else erased,
/// the metadata record included (its readers then use a zeroed record). Both slots hold the same
/// stream, so whichever slot a bootloader takes as the running one streams the same image.
///
/// Errors when `bootloader` does not fit a slot or is not an LDR stream.
pub fn build(bootloader: &[u8]) -> Result<Vec<u8>, FlashError> {
    build_for(bootloader, Model::OpXy)
}

/// [`build`] for `model`: only the first stage's length and CRC-32 differ, by which a bootloader
/// for both units tells them apart.
pub fn build_for(bootloader: &[u8], model: Model) -> Result<Vec<u8>, FlashError> {
    if !model.on_the_board() {
        return Err(FlashError::SelectedSlot {
            slot: 0,
            problem: format!("the {}'s flash is another one", model.title()),
        });
    }
    if bootloader.len() > SLOT_ROOM {
        return Err(FlashError::SelectedSlot {
            slot: 0,
            problem: format!(
                "the bootloader is {:#x} bytes, a slot holds {SLOT_ROOM:#x}",
                bootloader.len()
            ),
        });
    }
    let mut data = vec![ERASED; FLASH_SIZE];
    let first = crate::first_stage::ldr_for(model);
    data[SPIBOOT_OFFSET..SPIBOOT_OFFSET + first.len()].copy_from_slice(&first);
    data[SELECTOR_OFFSET] = 0;
    data[SELECTOR_OFFSET + 1] = 1;
    let crc = crate::crc32::crc32(bootloader);
    for (slot, record) in SLOT_OFFSETS.iter().zip(SLOT_RECORD_OFFSETS) {
        data[*slot..*slot + bootloader.len()].copy_from_slice(bootloader);
        for (k, v) in [crc, bootloader.len() as u32, SLOT_TAG]
            .into_iter()
            .enumerate()
        {
            data[record + 4 * k..record + 4 * k + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    // The layout check: the slot must hold an LDR stream within the record's length.
    FlashImage::parse(data).map(|img| img.data)
}

impl FlashImage {
    /// Checks a flash image against the layout. Fatal problems (wrong size, spiboot not an LDR
    /// stream within its room, the selected slot's record or stream not usable) are errors;
    /// everything else is a [`Finding`].
    pub fn parse(data: Vec<u8>) -> Result<FlashImage, FlashError> {
        if data.len() != FLASH_SIZE {
            return Err(FlashError::Size(data.len()));
        }
        let (spiboot, spiboot_len) =
            Ldr::parse_stream(&data[..SPIBOOT_ROOM], 0).map_err(FlashError::Spiboot)?;
        if spiboot_len > SPIBOOT_ROOM {
            return Err(FlashError::SpibootTooLong(spiboot_len));
        }
        let mut raw = [0u8; METADATA_LEN];
        raw.copy_from_slice(&data[METADATA_OFFSET..METADATA_OFFSET + METADATA_LEN]);
        let metadata = MetadataRecord { raw };
        let selector = BootSelector {
            index: data[SELECTOR_OFFSET],
            verified: data[SELECTOR_OFFSET + 1],
        };
        let slots = [check_slot(&data, 0), check_slot(&data, 1)];
        let sel = selector.slot();
        if let Some(problem) = slot_problem(&slots[sel]) {
            return Err(FlashError::SelectedSlot { slot: sel, problem });
        }
        let mut findings = Vec::new();
        if !metadata.valid() {
            findings.push(Finding::MetadataInvalid {
                magic: metadata.magic(),
            });
        }
        if !slots[sel].crc_ok && selector.verified == 1 {
            findings.push(Finding::SelectedCrcMismatchVerified { slot: sel });
        }
        let other = 1 - sel;
        if let Some(problem) = slot_problem(&slots[other])
            .or_else(|| (!slots[other].crc_ok).then(|| "CRC does not match the record".to_string()))
        {
            findings.push(Finding::OtherSlot {
                slot: other,
                problem,
            });
        }
        for (start, end) in stray_ranges(&data, spiboot_len, &slots) {
            findings.push(Finding::Stray { start, end });
        }
        Ok(FlashImage {
            data,
            spiboot,
            spiboot_len,
            metadata,
            selector,
            slots,
            findings,
        })
    }

    /// The slot spiboot boots (and `boot_bfs_from_spi_flash` streams to the slave).
    pub fn selected_slot(&self) -> &Slot {
        &self.slots[self.selector.slot()]
    }

    /// Whether spiboot would check the selected slot's CRC on this boot (`verified != 1`), and if
    /// so whether it would flip the index for the next reset.
    pub fn spiboot_would_flip(&self) -> bool {
        let s = self.selected_slot();
        self.selector.verified != 1 && !(s.record_ok && s.crc_ok)
    }

    /// The selected slot's LDR bytes, `record.length` long.
    pub fn selected_slot_bytes(&self) -> &[u8] {
        let s = self.selected_slot();
        &self.data[s.offset..s.offset + s.record.length as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ldr::tests::synthetic;
    use crate::le::put_u32;

    /// A synthetic flash: the synthetic LDR as spiboot and in both slots, records, a selector.
    fn image(index: u8, verified: u8) -> Vec<u8> {
        let mut d = vec![ERASED; FLASH_SIZE];
        let l = synthetic().to_bytes();
        let (_, end) = Ldr::parse_stream(&l, 0).unwrap();
        let stream = &l[..end];
        d[..end].copy_from_slice(stream);
        for k in 0..2 {
            let o = SLOT_OFFSETS[k];
            d[o..o + end].copy_from_slice(stream);
            let r = SLOT_RECORD_OFFSETS[k];
            put_u32(&mut d, r, crate::crc32::crc32(stream));
            put_u32(&mut d, r + 4, end as u32);
            put_u32(&mut d, r + 8, SLOT_TAG);
        }
        put_u32(&mut d, METADATA_OFFSET, METADATA_MAGIC);
        d[SELECTOR_OFFSET] = index;
        d[SELECTOR_OFFSET + 1] = verified;
        d
    }

    #[test]
    fn a_built_flash_boots_slot_0_trusted_with_the_bootloader_in_both_slots() {
        let l = synthetic().to_bytes();
        let (_, end) = Ldr::parse_stream(&l, 0).unwrap();
        let bl = &l[..end];
        let f = FlashImage::parse(build(bl).unwrap()).unwrap();
        assert_eq!(
            f.selector,
            BootSelector {
                index: 0,
                verified: 1
            }
        );
        assert_eq!(f.selected_slot_bytes(), bl);
        assert!(f.slots.iter().all(|s| s.record_ok && s.crc_ok));
        assert_eq!(f.spiboot_len, crate::first_stage::LEN);
        assert_eq!(&f.data[..f.spiboot_len], &crate::first_stage::ldr()[..]);
        // The only finding: the erased metadata record.
        assert_eq!(
            f.findings,
            vec![Finding::MetadataInvalid { magic: u32::MAX }]
        );
    }

    #[test]
    fn build_refuses_what_is_not_a_bootloader() {
        assert!(build(&[0u8; 64]).is_err(), "not an LDR stream");
        assert!(
            build(&vec![0u8; SLOT_ROOM + 1]).is_err(),
            "too long for a slot"
        );
    }

    #[test]
    fn selector_names_the_slot() {
        let f = FlashImage::parse(image(1, 1)).unwrap();
        assert_eq!(f.selected_slot().index, 1);
        assert_eq!(f.selected_slot().offset, 0x88000);
        assert!(f.findings.is_empty(), "{:?}", f.findings);
        assert_eq!(
            FlashImage::parse(image(0, 1))
                .unwrap()
                .selected_slot()
                .index,
            0
        );
        // Any non-zero index (an erased selector too) selects slot 1.
        assert_eq!(
            FlashImage::parse(image(0xff, 0xff))
                .unwrap()
                .selected_slot()
                .index,
            1
        );
    }

    #[test]
    fn layout_checks() {
        assert_eq!(
            FlashImage::parse(vec![ERASED; 0x1000]).unwrap_err(),
            FlashError::Size(0x1000)
        );
        let mut d = image(1, 1);
        d[3] = 0;
        assert!(matches!(
            FlashImage::parse(d).unwrap_err(),
            FlashError::Spiboot(_)
        ));
        let mut d = image(1, 1);
        put_u32(&mut d, SLOT_RECORD_OFFSETS[1] + 8, 0xb005);
        assert!(matches!(
            FlashImage::parse(d).unwrap_err(),
            FlashError::SelectedSlot { slot: 1, .. }
        ));
        // A broken unselected slot, a bad CRC, stray bytes and a bad magic are findings.
        let mut d = image(1, 0);
        d[SLOT_OFFSETS[0]] ^= 1;
        d[SLOT_OFFSETS[1] + 40] ^= 1; // a payload byte: the CRC fails, the stream parses
        d[0xE8000 + 5] = 0;
        put_u32(&mut d, METADATA_OFFSET, 0);
        let f = FlashImage::parse(d).unwrap();
        assert!(f.spiboot_would_flip());
        assert!(f.findings.contains(&Finding::MetadataInvalid { magic: 0 }));
        assert!(f.findings.contains(&Finding::Stray {
            start: 0xE8000,
            end: 0xE8010
        }));
        assert!(f
            .findings
            .iter()
            .any(|x| matches!(x, Finding::OtherSlot { slot: 0, .. })));
    }
}
