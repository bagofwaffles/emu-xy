//! Draws any drawing of the kind the unit's is, as it is written, on white:
//!
//!     still FILE.svg WIDTH OUT.png

use tx6_face::{document::Document, picture::draw_document, png};

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [svg, width, out] = args.as_slice() else {
        return Err("still FILE.svg WIDTH OUT.png".into());
    };
    let text = std::fs::read_to_string(svg).map_err(|e| format!("{svg}: {e}"))?;
    let width = width.parse().map_err(|_| "not a width")?;
    let picture = draw_document(&Document::parse(&text)?, width).on(0x00ff_ffff);
    std::fs::write(out, png::encode(&picture)).map_err(|e| format!("{out}: {e}"))
}
