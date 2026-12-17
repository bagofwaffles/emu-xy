//! `[os] crc = "s06"` against the factory images: each of the two Blackfin images holds, once, the
//! lookup table of the computed check byte in the form `crc = t[crc ^ b]`, that is `t[i] =
//! s06_step(i, 0)`. So on the factory boot the computed byte and the lookup agree wherever the
//! lookup has found its table.
//!
//! `// observed:` by searching the images at run time; the table is derived here from the
//! published parameters (`devices::teserial::s06_step`), and nothing read from an image is kept or
//! printed: this test says pass or fail, not an offset, a count or a byte. Needs `$OPXY_IMAGES`;
//! reports itself SKIPPED without it.

use devices::teserial::s06_step;
use std::path::PathBuf;

fn count(image: &[u8], t: &[u8]) -> usize {
    image.windows(t.len()).filter(|w| *w == t).count()
}

#[test]
fn factory_images_hold_the_computed_table_once() {
    let Some(images) = std::env::var_os("OPXY_IMAGES").map(PathBuf::from) else {
        println!("SKIPPED: needs $OPXY_IMAGES");
        return;
    };
    let table: Vec<u8> = (0..=255u8).map(|i| s06_step(i, 0)).collect();
    // the negative control: the same search misses a table one bit away, so a match means this
    // table and the search is not vacuous
    let mut other = table.clone();
    other[0x80] ^= 1;
    for name in ["blackfin/bin/bootloader.ldr", "blackfin/bin/os.ldr"] {
        let path = images.join(name);
        let Ok(image) = std::fs::read(&path) else {
            println!("SKIPPED: {name} is not under $OPXY_IMAGES");
            return;
        };
        assert!(count(&image, &table) == 1, "fail: {name}");
        assert!(count(&image, &other) == 0, "fail (control): {name}");
        println!("{name}: pass");
    }
}
