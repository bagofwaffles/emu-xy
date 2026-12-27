//! The unit's two flash memories, made from the files of a firmware as an update installs them.

use std::path::Path;

/// The Blackfin's flash.
pub const FLASH_SIZE: usize = 0x20_0000;
/// The Nordic's, inside that chip.
pub const NORDIC_FLASH_SIZE: usize = 0x10_0000;

const PAGE: usize = 0x1000;

/// What the unit knows of itself: serial number, product and versions.
const METADATA: usize = 0xc000;
/// Which of the two bootloaders starts.
const SELECTOR: usize = 0xd000;
/// A record of the image, the image, and the room for it.
type Place = (usize, usize, usize);
const BOOTLOADERS: [Place; 2] = [(0xe000, 0x1_0000, 0x4_0000), (0xf000, 0x5_0000, 0x4_0000)];
const OS: Place = (0x9_0000, 0x9_2000, 0x16_8000);
/// Says that the OS was checked against its record.
const OS_CHECKED: (usize, u32) = (0x9_1000, 0x75a8_e9c3);

const NORDIC_BOOTLOADERS: [usize; 2] = [0x3000, 0x1_2000];
const NORDIC_APPLICATION: usize = 0x2_0000;

/// The files of a firmware.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Firmware {
    pub bootloader: Vec<u8>,
    pub os: Vec<u8>,
    /// One for each place, for they run where they lie.
    pub nordic_bootloader: [Vec<u8>; 2],
    pub nordic: Vec<u8>,
    /// Of the OS, and of all of it: major, minor, patch and build.
    pub os_version: [u16; 4],
    pub version: [u16; 4],
}

impl Firmware {
    /// From a folder that holds `blackfin/bin` and `ble/bin`.
    pub fn read(folder: &Path) -> Result<Firmware, String> {
        let read = |name: &str| {
            let p = folder.join(name);
            match std::fs::read(&p) {
                Ok(data) if data.is_empty() => Err(format!("{} is empty", p.display())),
                Ok(data) => Ok(data),
                Err(e) => Err(format!("{}: {e}", p.display())),
            }
        };
        let version = |name: &str| version(&read(name).ok()?);
        let os_version = version("blackfin/bin/os.version").unwrap_or_default();
        Ok(Firmware {
            bootloader: read("blackfin/bin/bootloader.ldr")?,
            os: read("blackfin/bin/os.ldr")?,
            nordic_bootloader: [
                read("ble/bin/nordic_bootloader_0.bin")?,
                read("ble/bin/nordic_bootloader_1.bin")?,
            ],
            nordic: read("ble/bin/ble.bin")?,
            os_version,
            version: version("firmware.version").unwrap_or(os_version),
        })
    }

    /// The Blackfin's flash of a unit that nobody has used yet. The small first stage at its
    /// start comes with no firmware; the machine does its work when it is not there.
    pub fn flash(&self) -> Result<Vec<u8>, String> {
        let mut flash = vec![0xff; FLASH_SIZE];
        for (record, at, room) in BOOTLOADERS {
            install(
                &mut flash,
                &self.bootloader,
                (record, at, room),
                "bootloader",
            )?;
        }
        install(&mut flash, &self.os, OS, "OS")?;
        put(&mut flash, OS_CHECKED.0, &OS_CHECKED.1.to_le_bytes());
        // the first one, which was checked
        put(&mut flash, SELECTOR, &[0, 1]);
        self.describe(&mut flash);
        Ok(flash)
    }

    /// The metadata: a made-up serial number, and TE032AS001 for the product.
    fn describe(&self, flash: &mut [u8]) {
        let versions = |v: [u16; 4]| v.map(u16::to_le_bytes).concat();
        put(flash, METADATA, &0xdead_babe_u32.to_le_bytes());
        put(flash, METADATA + 0x04, b"EMULATED\0");
        put(flash, METADATA + 0x0e, &1u16.to_le_bytes());
        put(flash, METADATA + 0x12, &versions(self.version));
        put(flash, METADATA + 0x1a, &versions(self.os_version));
        // no update is going on
        put(flash, METADATA + 0x24, &[0; 4]);
    }

    /// The Nordic's flash, likewise.
    pub fn nordic_flash(&self) -> Result<Vec<u8>, String> {
        let mut flash = vec![0xff; NORDIC_FLASH_SIZE];
        let [one, two] = NORDIC_BOOTLOADERS;
        for (data, at, end, what) in [
            (&self.nordic_bootloader[0], one, 0x1_1000, "bootloader"),
            (
                &self.nordic_bootloader[1],
                two,
                NORDIC_APPLICATION,
                "bootloader",
            ),
            (&self.nordic, NORDIC_APPLICATION, 0xf_a000, "application"),
        ] {
            if at + data.len() > end {
                return Err(format!("the Nordic's {what} is too large"));
            }
            put(&mut flash, at, data);
        }
        Ok(flash)
    }
}

fn put(flash: &mut [u8], at: usize, data: &[u8]) {
    flash[at..at + data.len()].copy_from_slice(data);
}

fn install(flash: &mut [u8], data: &[u8], place: Place, what: &str) -> Result<(), String> {
    let (record, at, room) = place;
    if data.len() > room {
        return Err(format!("the {what} is too large"));
    }
    put(flash, at, data);
    let words = [crc32(data), data.len() as u32, 0xb004];
    put(flash, record, &words.map(u32::to_le_bytes).concat());
    debug_assert!(record % PAGE == 0 && at % PAGE == 0);
    Ok(())
}

/// The CRC-32 of zip files.
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, b| {
        (0..8).fold(crc ^ u32::from(*b), |c, _| {
            c >> 1 ^ if c & 1 != 0 { 0xedb8_8320 } else { 0 }
        })
    })
}

/// `1.3.3+0@...`: the numbers.
fn version(text: &[u8]) -> Option<[u16; 4]> {
    let text = std::str::from_utf8(text).ok()?;
    let text = text.trim().split('@').next()?;
    let (main, build) = text.split_once('+').unwrap_or((text, "0"));
    let mut n = main.split('.').map(|p| p.parse().ok());
    Some([n.next()??, n.next()??, n.next()??, build.parse().ok()?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_read() {
        assert_eq!(version(b"1.3.1+4@0f3c\n"), Some([1, 3, 1, 4]));
        assert_eq!(version(b"1000.2.8"), Some([1000, 2, 8, 0]));
        assert_eq!(version(b"1.3"), None);
        assert_eq!(version(b""), None);
    }

    #[test]
    fn the_checksum_is_the_one_of_zip() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn an_image_has_its_place_and_record() {
        let f = Firmware {
            bootloader: vec![1; 0x1001],
            os: vec![2; 0x100],
            nordic_bootloader: [vec![3; 8], vec![4; 8]],
            nordic: vec![5; 8],
            ..Firmware::default()
        };
        let flash = f.flash().unwrap();
        assert_eq!(flash.len(), FLASH_SIZE);
        assert_eq!(flash[0x1_1000..0x1_1002], [1, 0xff]);
        assert_eq!(flash[0x5_0000], 1);
        assert_eq!(flash[0x9_2000 + 0xff..0x9_2000 + 0x101], [2, 0xff]);
        assert_eq!(flash[0x9_0004..0x9_000c], [0, 1, 0, 0, 0x04, 0xb0, 0, 0]);
        let nordic = f.nordic_flash().unwrap();
        assert_eq!(
            (nordic[0x3000], nordic[0x1_2000], nordic[0x2_0000]),
            (3, 4, 5)
        );
        let large = Firmware {
            os: vec![0; 0x16_8001],
            ..f
        };
        assert_eq!(large.flash().unwrap_err(), "the OS is too large");
    }
}
