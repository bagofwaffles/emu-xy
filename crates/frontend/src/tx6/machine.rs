//! The machine that runs the TX-6's firmware, made as the board file's `[tx6]` says.

use std::path::Path;

use super::kept::{made_from, same_unit};
use super::unit::Unit;
use board::BoardFile;

/// The unit of `file`, before its first moment. What its memories hold is in `folder` when it ran
/// before with the same firmware; else they are made from the firmware or the flash dump.
pub fn open(file: &BoardFile, folder: Option<&Path>) -> Result<Box<dyn Unit>, String> {
    let t = file.tx6.as_ref().ok_or("the board file has no [tx6]")?;
    let made_from = made_from(t)?;
    let _kept = match folder {
        Some(f) => same_unit(f, &made_from)?,
        None => false,
    };
    Err("this build has no TX-6 machine yet".into())
}
