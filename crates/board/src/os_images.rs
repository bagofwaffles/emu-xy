//! The images an OS-board run leaves behind: at the end of a run that
//! writes its output directory, the SPI flash and, for a board that reads its card from a file
//! (`[os] emmc`), the eMMC card, each as it stands after the run, in the format the board file
//! reads them in, so that a following run can start from them (`docs/cli.md` "Outputs").
//!
//! - `flash.bin`: the flash image (`[images] flash`, or the one built from the bootloader) with every page program
//!   and sector erase the run made applied, byte for byte what a READ returns
//!   (`devices::flash`, [`devices::flash::FlashView::contents`]).
//! - `card.emmc`: the card container (`docs/images.md` "The container file") with every
//!   sector the RSI wrote or erased applied, in all three partitions
//!   ([`devices::rsi::CardStore::contents`]). A card the board built from `[os] os` is not
//!   written (it would be a 100 MB file on every report run); to keep a card's writes, build
//!   it with `opxy-mkemmc` and name it in `[os] emmc`.
//!
//! Nothing here touches the guest: the images are read from the shared stores after the run.

use crate::os::{OsBoard, OsSection};
use std::path::{Path, PathBuf};

/// The flash image's file name in the output directory.
pub const FLASH_FILE: &str = "flash.bin";
/// The card container's file name in the output directory.
pub const CARD_FILE: &str = "card.emmc";

/// The card's CMD6 log's file name.
pub const EMMC_LOG: &str = "emmc.log";

/// `emmc.log` into `out` (`docs/devices/rsi.md` "emmc.log"): one line per CMD6 the card took
/// and per loss of cached data, when there was any; the file written.
pub fn write_emmc_log(b: &OsBoard, out: &Path) -> Result<Option<PathBuf>, String> {
    let text = b.card.borrow().emmc_log();
    if text.is_empty() {
        return Ok(None);
    }
    let p = out.join(EMMC_LOG);
    std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(Some(p))
}

/// Write the flash image and, with `[os] emmc`, the card into `out`; the files written.
pub fn write(b: &OsBoard, os: &OsSection, out: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let p = out.join(FLASH_FILE);
    std::fs::write(&p, b.flash.contents()).map_err(|e| format!("{}: {e}", p.display()))?;
    files.push(p);
    if os.emmc.is_some() {
        let p = out.join(CARD_FILE);
        b.card
            .borrow()
            .contents()
            .write_to(&p)
            .map_err(|e| format!("{}: {e}", p.display()))?;
        files.push(p);
    }
    Ok(files)
}
