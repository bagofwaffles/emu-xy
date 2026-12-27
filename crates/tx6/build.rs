//! Builds the machine, which is in C (`machine/`), and sets `machine` where it runs: on a 64-bit
//! Unix, for its memories are one reservation of 4 GiB.

use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=machine");
    let is = |key: &str, value: &str| std::env::var(key).is_ok_and(|v| v == value);
    if !is("CARGO_CFG_TARGET_FAMILY", "unix") || !is("CARGO_CFG_TARGET_POINTER_WIDTH", "64") {
        return;
    }
    println!("cargo::rustc-cfg=machine");
    let mut files = Vec::new();
    for folder in ["machine/sys", "machine/arm", "machine/api"] {
        let all = std::fs::read_dir(Path::new(folder)).expect("the machine's sources");
        files.extend(
            all.map(|f| f.expect("a source").path())
                .filter(|p| p.extension().is_some_and(|x| x == "c")),
        );
    }
    // the same order everywhere
    files.sort();
    cc::Build::new()
        .files(files)
        .std("gnu11")
        // also in a debug build: the machine's time is counted, but the tests wait for it
        .opt_level(3)
        .warnings(false)
        .flag_if_supported("-fno-semantic-interposition")
        // a multiply and an add round twice, as the emulated instructions do, on every host
        .flag_if_supported("-ffp-contract=off")
        .compile("tx6_machine");
}
