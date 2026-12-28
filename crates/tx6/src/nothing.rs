//! In the machine's place where it is not built (`build.rs`): it does not open.

use std::ffi::{c_char, c_int, c_uint, CStr};

use crate::machine::{CConfig, Hands, Load, Shown};

const WHY: &CStr = c"this build of emu-xy has no TX-6 in it (on Windows the releases have it)";

/// # Safety
/// `error` has room for `size` bytes, more than the text's.
pub unsafe fn tx6_open(_: *const CConfig, error: *mut c_char, size: c_uint) -> c_int {
    let text = WHY.to_bytes_with_nul();
    assert!(text.len() <= size as usize);
    // SAFETY: the caller's word and the line above.
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr().cast(), error, text.len()) };
    -1
}

pub unsafe fn tx6_close() {}
pub unsafe fn tx6_run(_: u64) -> c_int {
    0
}
pub unsafe fn tx6_halt_reason() -> *const c_char {
    std::ptr::null()
}
pub unsafe fn tx6_cycles() -> u64 {
    0
}
pub unsafe fn tx6_reset() {}
pub unsafe fn tx6_button(_: c_int, _: c_int) {}
pub unsafe fn tx6_knob(_: c_int, _: c_int, _: c_int) {}
pub unsafe fn tx6_fader(_: c_int, _: c_int) {}
pub unsafe fn tx6_turn(_: c_int) {}
pub unsafe fn tx6_jack(_: c_int, _: c_int) {}
pub unsafe fn tx6_power_switch(_: c_int) {}
pub unsafe fn tx6_battery(_: c_int, _: c_int, _: c_int, _: c_int) {}
pub unsafe fn tx6_do(_: *const c_char) -> c_int {
    0
}
pub unsafe fn tx6_look(_: *mut Shown) {}
pub unsafe fn tx6_hands(_: *mut Hands) {}
pub unsafe fn tx6_sound_out(_: *mut f32, _: c_uint) -> c_uint {
    0
}
pub unsafe fn tx6_sound_in(_: c_int, _: c_int, _: *const f32, _: c_uint) {}
pub unsafe fn tx6_computer(_: c_int) {}
pub unsafe fn tx6_midi_in(_: *const u8, _: c_uint) {}
pub unsafe fn tx6_midi_out(_: *mut u8, _: c_uint) -> c_uint {
    0
}
pub unsafe fn tx6_flash(_: *mut c_uint) -> *const u8 {
    std::ptr::null()
}
pub unsafe fn tx6_nordic_flash(_: *mut c_uint) -> *const u8 {
    std::ptr::null()
}
pub unsafe fn tx6_load(_: *mut Load) {}

#[cfg(test)]
mod tests {
    #[test]
    fn it_does_not_open_and_says_why() {
        let c = crate::Config {
            flash: vec![0; crate::FLASH_SIZE],
            ..crate::Config::default()
        };
        let why = crate::Machine::open(&c).err().unwrap();
        assert!(why.starts_with("this build of emu-xy has no TX-6"), "{why}");
    }
}
