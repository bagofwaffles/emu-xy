//! The two back ends behind `Rom`: a user-supplied image (here a synthetic file, never a real
//! ROM) and the functional model.

mod common;

use common::*;
use cpu_api::null::NullCpu;
use cpu_api::{TrapSlot, Traps};
use rom::{Rom, RomCore, RomImage, RomModel, IMAGE_PATH, ROM_BASE};

#[test]
fn image_sizes() {
    assert!(RomImage::new(Vec::new()).is_err());
    assert!(RomImage::new(vec![0; 0x8_0001]).is_err());
    assert!(RomImage::new(vec![0; 0x8_0000]).is_ok());
}

#[test]
fn select_prefers_an_image_and_falls_back_to_the_model() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("rom_backends");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("rom")).unwrap();
    // No file: the model.
    let r = Rom::select(Some(&dir), RomModel::new()).unwrap();
    assert!(r.is_model());
    assert!(Rom::select(None, RomModel::new()).unwrap().is_model());
    let (mut bus, _t) = bus_with(Vec::new(), 0x100, 0x1000);
    let cpu = r.attach(Box::new(NullCpu::new(vec![])), &mut bus).unwrap();
    assert!(cpu.as_any().downcast_ref::<RomCore>().is_some());
    assert_eq!(mem(&bus, ROM_BASE, 4), [0; 4], "the model maps nothing");
    // A file: the image, loaded at 0x04000000; the core is not wrapped.
    let fake: Vec<u8> = (0..64u8).collect();
    std::fs::write(dir.join(IMAGE_PATH), &fake).unwrap();
    let r = Rom::select(Some(&dir), RomModel::new()).unwrap();
    assert!(!r.is_model());
    let (mut bus, _t) = bus_with(Vec::new(), 0x100, 0x1000);
    let mut cpu = r.attach(Box::new(NullCpu::new(vec![])), &mut bus).unwrap();
    assert!(cpu.as_any().downcast_ref::<NullCpu>().is_some());
    assert_eq!(mem(&bus, ROM_BASE, 64), fake);
    assert!(
        !cpu.set_traps(TrapSlot::Debug, Traps::range(0, 1)),
        "NullCpu has no trap"
    );
}

/// The C library tables the OS reads from the ROM as data (not calls), which the model has to
/// map since it executes nothing there. Observed: 27 OS sites load `0x04023daa` and index it
/// by `2 * c` (`_Ctype`, entry 0 at `0x04023da8` is EOF); 3 load `0x04023fe6` (`_Tolower`) and
/// 2 load `0x040241ea` (`_Toupper`). The masks the OS tests are `0x01` isxdigit (the `_xHH_`
/// id decoder at `0x8d5f1b6e`), `0x10` islower, `0x20` isdigit, `0x144` isspace and `0x212`
/// isalpha. The expectations are ISO C 7.4.1 and 7.4.2 in the "C" locale, through Rust's
/// ASCII classification.
#[test]
fn the_model_maps_the_c_locale_tables_the_os_reads() {
    let (mut bus, _t) = bus_with(Vec::new(), 0x100, 0x1000);
    let r = Rom::select(None, RomModel::new()).unwrap();
    let _cpu = r.attach(Box::new(NullCpu::new(vec![])), &mut bus).unwrap();
    let half = |bus: &bus::SystemBus, a: u32| {
        let b = mem(bus, a, 2);
        i16::from_le_bytes([b[0], b[1]])
    };
    let ctype = |bus: &bus::SystemBus, c: i32| half(bus, (0x0402_3daa + 2 * c) as u32) as u16;
    assert_eq!(ctype(&bus, -1), 0, "EOF is in no class");
    for c in 0..=255u8 {
        let t = ctype(&bus, i32::from(c));
        let is = |m: u16| t & m != 0;
        assert_eq!(is(0x01), c.is_ascii_hexdigit(), "isxdigit {c:#x}");
        assert_eq!(is(0x10), c.is_ascii_lowercase(), "islower {c:#x}");
        assert_eq!(is(0x20), c.is_ascii_digit(), "isdigit {c:#x}");
        // isspace: ' ', '\t', '\n', '\v', '\f', '\r' (7.4.1.10); Rust's set lacks '\v'.
        assert_eq!(is(0x144), b" \t\n\x0b\x0c\r".contains(&c), "isspace {c:#x}");
        assert_eq!(is(0x212), c.is_ascii_alphabetic(), "isalpha {c:#x}");
        let lo = half(&bus, 0x0402_3fe6 + 2 * u32::from(c));
        let up = half(&bus, 0x0402_41ea + 2 * u32::from(c));
        assert_eq!(lo, i16::from(c.to_ascii_lowercase()), "tolower {c:#x}");
        assert_eq!(up, i16::from(c.to_ascii_uppercase()), "toupper {c:#x}");
    }
    assert_eq!(half(&bus, 0x0402_3fe4), -1, "tolower(EOF) is EOF");
    assert_eq!(half(&bus, 0x0402_41e8), -1, "toupper(EOF) is EOF");
}

/// The model maps the ROM C library's float constants the OS loads with absolute loads.
/// Observed: jsoncpp's `Value(double)` (`json_value.cpp:345-346`, at `0x8c0543ec`) asserts
/// `-inf < value < inf` against `[0x04023fbc]`; the OS's string-to-float tail at `0x8fed3d8a`
/// returns `[0x04023fbc]` for Dinkumware's `FL_INF` code (3) and `[0x04023fc4]` for `FL_NAN`
/// (4), negated on `FL_NEG`. So `0x04023fbc` is +infinity and `0x04023fc4` a NaN (IEEE 754
/// binary32, 3.4: all-ones exponent, zero or non-zero significand).
#[test]
fn the_model_maps_the_float_constants_the_os_reads() {
    let (mut bus, _t) = bus_with(Vec::new(), 0x100, 0x1000);
    let r = Rom::select(None, RomModel::new()).unwrap();
    let _cpu = r.attach(Box::new(NullCpu::new(vec![])), &mut bus).unwrap();
    let word = |a: u32| {
        let b = mem(&bus, a, 4);
        f32::from_bits(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    assert_eq!(word(0x0402_3fbc), f32::INFINITY, "_FInf");
    assert!(word(0x0402_3fc4).is_nan(), "_FNan");
    assert!(
        -11.52f32 > -word(0x0402_3fbc),
        "jsoncpp's Value(-11.52) check holds"
    );
}
