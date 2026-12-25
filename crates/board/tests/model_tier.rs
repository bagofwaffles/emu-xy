//! `[cpu] tier = "model"` and `timing_overrides` (`docs/board.md`, "Running").

use board::{BoardFile, Tier};
use std::path::Path;

#[test]
fn the_model_tier_and_its_overrides_file_are_read() {
    let f = BoardFile::parse(
        "[cpu]\ntier = \"model\"\ntiming_overrides = \"rules.txt\"\n",
        Path::new("/boards"),
    )
    .unwrap();
    assert_eq!(f.cpu.tier, Tier::Model);
    assert_eq!(f.cpu.tier.name(), "model");
    assert_eq!(
        f.cpu.timing_overrides.as_deref(),
        Some(Path::new("/boards/rules.txt"))
    );
}

#[test]
fn an_unknown_tier_names_the_four() {
    let e = BoardFile::parse("[cpu]\ntier = \"fast\"\n", Path::new("/")).unwrap_err();
    assert!(e.contains("interp, translator, model or timed"), "{e}");
}

#[test]
fn a_file_that_names_no_tier_runs_on_the_timed_one() {
    for text in ["", "[cpu]\nhz = 400000000\n", "[os]\n"] {
        let f = BoardFile::parse(text, Path::new("/")).unwrap();
        assert_eq!(f.cpu.tier, Tier::Timed, "{text:?}");
    }
}

#[test]
fn the_timed_tier_parses() {
    let f = BoardFile::parse("[cpu]\ntier = \"timed\"\n", Path::new("/")).unwrap();
    assert_eq!(f.cpu.tier, board::Tier::Timed);
    assert_eq!(board::Tier::Timed.name(), "timed");
}
