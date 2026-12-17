//! Boot a board file from reset as the window does (1 ms slices, no observers) and print, each
//! time the panel's visible pixels change, the guest time, the pixel hash and the display's
//! state: how the fast-start mark (`[os] fast_start_ms`, docs/frontend.md "Fast start") was
//! chosen. With `--png DIR` each new picture is also written to `DIR/screen_<ms>.png` (derived
//! from the images: keep it under `target/`).
//!
//! `cargo run --release -p frontend --example boot_screen -- BOARD.toml [UNTIL_MS] [--png DIR]`

use frontend::os::{load_board_file, OsPlatform};
use frontend::platform::Platform;
use frontend::view::{self, ViewOpts};
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let png = args
        .iter()
        .position(|a| a == "--png")
        .map(|i| PathBuf::from(&args[i + 1]));
    let pos: Vec<&String> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--png"))
        .map(|(_, a)| a)
        .collect();
    let board = pos
        .first()
        .expect("usage: boot_screen BOARD.toml [UNTIL_MS]");
    let until_ms: u64 = pos.get(1).map_or(8000, |s| s.parse().expect("UNTIL_MS"));
    let file = load_board_file(board.as_ref()).expect("board file");
    let mut p = OsPlatform::new(&file).expect("board");
    if let Some(d) = &png {
        std::fs::create_dir_all(d).expect("png dir");
    }
    let t0 = std::time::Instant::now();
    let mut last = None;
    while p.guest_ns() < until_ms * 1_000_000 {
        p.step(1_000_000).expect("step");
        let f = p.frame();
        let h = board::os_snap::fnv64(
            board::os_snap::FNV0,
            &f.visible()
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<u8>>(),
        );
        let key = (h, f.display_on, f.sleeping);
        if last != Some(key) {
            let ms = p.guest_ns() / 1_000_000;
            println!(
                "{ms:>6} ms  pixels {h:016x}  on {}  sleeping {}  te {}  wall {:.1} s",
                f.display_on,
                f.sleeping,
                f.te_pulses,
                t0.elapsed().as_secs_f64()
            );
            if let Some(d) = &png {
                let (w, hh, px) = view::render(&f, &ViewOpts::default());
                std::fs::write(
                    d.join(format!("screen_{ms:05}.png")),
                    frontend::png::encode(w, hh, &px),
                )
                .expect("png");
            }
            last = Some(key);
        }
    }
}
