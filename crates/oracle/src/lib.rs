#![forbid(unsafe_code)]
//! Oracle fixture runner. Fixtures are recorded by the maintainers' fixture recorder (not
//! public) from the function oracle's corpus (one JSON file per function under
//! `$OPXY_IMAGES/fixtures/<track>/`; format in `docs/fixtures.md`). This crate loads a fixture,
//! drives any CPU implementation that offers the small [`cpu::FixtureCpu`] interface through each
//! case, and compares what it did with the recording under the oracle's rules, reporting
//! differences in the oracle's vocabulary. It can also compare a result file produced elsewhere
//! (the reference replay) with the recording.
//!
//! Nothing from the images is in this crate; the unit tests use hand-made fixtures under
//! `tests/fixtures/` that contain no code from the device.

pub mod cpu;
pub mod diff;
pub mod fixture;
pub mod harness;
pub mod json;
pub mod report;

use std::path::Path;

pub use cpu::{FixtureCpu, MemoryHooks, StepResult};
pub use fixture::{Fixture, Program, RunResult};
pub use report::Report;

/// Load a fixture file.
pub fn load_fixture(path: &Path) -> Result<Fixture, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    let v = json::parse(&text).map_err(|e| format!("{}: {}", path.display(), e))?;
    fixture::parse_fixture(&v).map_err(|e| format!("{}: {}", path.display(), e))
}

/// Load a track's `program.json`.
pub fn load_program(path: &Path) -> Result<Program, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    let v = json::parse(&text).map_err(|e| format!("{}: {}", path.display(), e))?;
    fixture::parse_program(&v).map_err(|e| format!("{}: {}", path.display(), e))
}

/// Load a result file (replay or runner output).
pub fn load_results(path: &Path) -> Result<fixture::ResultFile, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    let v = json::parse(&text).map_err(|e| format!("{}: {}", path.display(), e))?;
    fixture::parse_result_file(&v).map_err(|e| format!("{}: {}", path.display(), e))
}

/// The `program.json` next to a fixture file.
pub fn program_path_for(fixture_path: &Path) -> std::path::PathBuf {
    fixture_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("program.json")
}

/// The fixtures directory: `$OPXY_IMAGES/fixtures`, or None when the variable is unset (tests
/// that need it report themselves skipped).
pub fn fixtures_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("OPXY_IMAGES").map(|p| Path::new(&p).join("fixtures"))
}
