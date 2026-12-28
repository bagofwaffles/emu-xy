//! The machine behind `machine/api/tx6.h`: with `core.rs` the only file that meets the C side.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Channels that come out: left and right of main, aux and cue.
pub const OUTS: usize = 6;

/// `struct tx6_config`.
#[repr(C)]
pub(crate) struct CConfig {
    flash: *const c_char,
    nordic: [*const c_char; 16],
    flash_data: *const u8,
    nordic_data: *const u8,
    flash_bytes: c_uint,
    script: *const c_char,
    events: *const c_char,
    messages: *const c_char,
    core: *const c_void,
    hold_key: c_int,
    boot_offset: u32,
}

/// What the unit shows.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    /// 1 is lit.
    pub pixel: [[u8; 48]; 64],
    pub display_on: c_int,
    pub contrast: c_int,
    /// Counts up when the picture changes.
    pub picture: u32,
    pub row: [[[u8; 2]; 5]; 6],
    pub track: [[u8; 3]; 6],
    pub side: [u8; 3],
    pub blackfin_on: c_int,
    pub halted: c_int,
}

impl Default for Shown {
    fn default() -> Shown {
        Shown {
            pixel: [[0; 48]; 64],
            display_on: 0,
            contrast: 0,
            picture: 0,
            row: [[[0; 2]; 5]; 6],
            track: [[0; 3]; 6],
            side: [0; 3],
            blackfin_on: 0,
            halted: 0,
        }
    }
}

/// How its controls stand.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hands {
    pub knob: [[u8; 6]; 3],
    pub fader: [u8; 6],
    /// 1 is down: the tracks', then the encoder, FX I, FX II, shift, aux and cue.
    pub button: [u8; 12],
    /// 1 when something is in the main output.
    pub main_jack: u8,
    /// 1 is on.
    pub power_switch: u8,
    /// Counts since the start, 1024 to a turn.
    pub encoder: c_int,
}

/// Where the computer's time went since the last look, and the Blackfin's.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Load {
    /// Seconds.
    pub blackfin: f64,
    pub nordic: f64,
    pub devices: f64,
    /// Cycles.
    pub busy: u64,
    pub idle: u64,
}

#[cfg(machine)]
extern "C" {
    fn tx6_open(c: *const CConfig, error: *mut c_char, size: c_uint) -> c_int;
    fn tx6_close();
    fn tx6_run(cycles: u64) -> c_int;
    fn tx6_halt_reason() -> *const c_char;
    fn tx6_cycles() -> u64;
    fn tx6_reset();
    fn tx6_button(index: c_int, down: c_int);
    fn tx6_knob(row: c_int, track: c_int, value: c_int);
    fn tx6_fader(track: c_int, value: c_int);
    fn tx6_turn(counts: c_int);
    fn tx6_jack(index: c_int, is_in: c_int);
    fn tx6_power_switch(on: c_int);
    fn tx6_battery(percent: c_int, temp: c_int, milliamp: c_int, millivolt: c_int);
    fn tx6_do(action: *const c_char) -> c_int;
    fn tx6_look(l: *mut Shown);
    fn tx6_hands(h: *mut Hands);
    fn tx6_sound_out(frames: *mut f32, most: c_uint) -> c_uint;
    fn tx6_sound_in(first: c_int, channels: c_int, frames: *const f32, n: c_uint);
    fn tx6_computer(there: c_int);
    fn tx6_midi_in(bytes: *const u8, n: c_uint);
    fn tx6_midi_out(bytes: *mut u8, most: c_uint) -> c_uint;
    fn tx6_flash(size: *mut c_uint) -> *const u8;
    fn tx6_nordic_flash(size: *mut c_uint) -> *const u8;
    fn tx6_load(l: *mut Load);
}

#[cfg(not(machine))]
use crate::nothing::*;

/// What the machine starts with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// The Blackfin's flash, 2 MiB ([`crate::Firmware::flash`]).
    pub flash: Vec<u8>,
    /// The Nordic's, 1 MiB; empty: a small stand-in for that chip, which only passes the
    /// controls on.
    pub nordic: Vec<u8>,
    /// A file with timed actions, a line each (`machine/sys/input.c`): `at MS button cue down`.
    pub script: Option<PathBuf>,
    /// A file for the event log: a line for each thing that the unit did.
    pub events: Option<PathBuf>,
    /// A file for what the machine has to say about itself.
    pub messages: Option<PathBuf>,
}

/// The unit. There is one to a process, and it stays on the thread that opened it.
pub struct Machine {
    _here: PhantomData<*const ()>,
}

/// Whether this process has had its machine.
static HAD: AtomicBool = AtomicBool::new(false);

fn text(p: &Path) -> Result<CString, String> {
    CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| "a zero in a file's name".into())
}

impl Machine {
    /// Before its first moment. A process can have one, once: after that, and after one that did
    /// not start, this is an error.
    pub fn open(c: &Config) -> Result<Machine, String> {
        if c.flash.len() != crate::FLASH_SIZE {
            return Err("the flash has 2 MiB".into());
        }
        if !c.nordic.is_empty() && c.nordic.len() != crate::NORDIC_FLASH_SIZE {
            return Err("the Nordic's flash has 1 MiB".into());
        }
        let path = |p: &Option<PathBuf>| p.as_deref().map(text).transpose();
        let (events, messages) = (path(&c.events)?, path(&c.messages)?);
        let script = path(&c.script)?;
        let pointer = |t: &Option<CString>| t.as_ref().map_or(std::ptr::null(), |t| t.as_ptr());
        if HAD.swap(true, Ordering::SeqCst) {
            return Err("this process has had its one TX-6 already".into());
        }
        let config = CConfig {
            flash: std::ptr::null(),
            nordic: [std::ptr::null(); 16],
            flash_data: c.flash.as_ptr(),
            nordic_data: match c.nordic.as_slice() {
                [] => std::ptr::null(),
                n => n.as_ptr(),
            },
            flash_bytes: c.flash.len() as c_uint,
            script: pointer(&script),
            events: pointer(&events),
            messages: pointer(&messages),
            core: std::ptr::null(),
            hold_key: 0,
            boot_offset: 0,
        };
        let mut error = [0u8; 256];
        // SAFETY: the memories have the sizes that the machine takes, the texts end with a zero
        // and all of it is only used during the call; `error` has the size given.
        let bad = unsafe { tx6_open(&config, error.as_mut_ptr().cast(), 256) };
        if bad != 0 {
            // -1: nothing was begun
            HAD.store(bad != -1, Ordering::SeqCst);
            let e = CStr::from_bytes_until_nul(&error).unwrap_or_default();
            return Err(e.to_string_lossy().into_owned());
        }
        Ok(Machine { _here: PhantomData })
    }

    // SAFETY, for all below: the unit is open, for only `open` makes a `Machine`, and this is
    // its thread, for a `Machine` cannot go to another. Pointers are to memory of the size given.

    /// Lets about so many cycles go by; `false` when the machine has halted.
    pub fn run(&mut self, cycles: u64) -> bool {
        unsafe { tx6_run(cycles) == 0 }
    }

    /// Why it has halted, if it has.
    pub fn halted(&self) -> Option<String> {
        let t = unsafe { tx6_halt_reason() };
        (!t.is_null()).then(|| unsafe { CStr::from_ptr(t) }.to_string_lossy().into_owned())
    }

    pub fn cycles(&self) -> u64 {
        unsafe { tx6_cycles() }
    }

    /// The supply off and on; what the flash holds stays.
    pub fn reset(&mut self) {
        unsafe { tx6_reset() }
    }

    pub fn button(&mut self, index: usize, down: bool) {
        unsafe { tx6_button(index as c_int, down.into()) }
    }

    pub fn knob(&mut self, row: usize, track: usize, value: u8) {
        unsafe { tx6_knob(row as c_int, track as c_int, value.into()) }
    }

    pub fn fader(&mut self, track: usize, value: u8) {
        unsafe { tx6_fader(track as c_int, value.into()) }
    }

    pub fn turn(&mut self, counts: i32) {
        unsafe { tx6_turn(counts) }
    }

    /// 0 to 5 the tracks' inputs, 6 main, 7 cue, 8 aux.
    pub fn jack(&mut self, index: usize, there: bool) {
        unsafe { tx6_jack(index as c_int, there.into()) }
    }

    pub fn power_switch(&mut self, on: bool) {
        unsafe { tx6_power_switch(on.into()) }
    }

    pub fn battery(&mut self, percent: i32, temp: i32, milliamp: i32, millivolt: i32) {
        unsafe { tx6_battery(percent, temp, milliamp, millivolt) }
    }

    /// An action as a line of a script has it after its time, now; `false` when it is not
    /// understood. For tests: `machine/sys/input.c` reads them.
    pub fn act(&mut self, action: &str) -> bool {
        CString::new(action).is_ok_and(|a| unsafe { tx6_do(a.as_ptr()) } == 0)
    }

    pub fn shown(&self) -> Shown {
        let mut l = Shown::default();
        unsafe { tx6_look(&mut l) }
        l
    }

    pub fn hands(&self) -> Hands {
        let mut h = Hands::default();
        unsafe { tx6_hands(&mut h) }
        h
    }

    /// Takes the frames out that have come since the last time, at most as many as fit.
    pub fn sound_out(&mut self, frames: &mut [[f32; OUTS]]) -> usize {
        unsafe { tx6_sound_out(frames.as_mut_ptr().cast(), frames.len() as c_uint) as usize }
    }

    /// Gives the two sides of a track's input their next frames.
    pub fn sound_in(&mut self, track: usize, frames: &[[f32; 2]]) {
        let first = track as c_int * 2;
        unsafe { tx6_sound_in(first, 2, frames.as_ptr().cast(), frames.len() as c_uint) }
    }

    /// A charger at the USB-C socket, or nobody.
    pub fn charger(&mut self, there: bool) {
        self.act(if there {
            "typec plug source 3000"
        } else {
            "typec unplug"
        });
    }

    /// A computer at the USB-C socket, or nobody.
    pub fn computer(&mut self, there: bool) {
        unsafe { tx6_computer(there.into()) }
    }

    pub fn midi_in(&mut self, bytes: &[u8]) {
        unsafe { tx6_midi_in(bytes.as_ptr(), bytes.len() as c_uint) }
    }

    pub fn midi_out(&mut self, bytes: &mut [u8]) -> usize {
        unsafe { tx6_midi_out(bytes.as_mut_ptr(), bytes.len() as c_uint) as usize }
    }

    pub fn flash(&self) -> &[u8] {
        let mut n = 0;
        unsafe {
            let p = tx6_flash(&mut n);
            slice(p, n)
        }
    }

    /// Empty without the Nordic.
    pub fn nordic_flash(&self) -> &[u8] {
        let mut n = 0;
        unsafe {
            let p = tx6_nordic_flash(&mut n);
            slice(p, n)
        }
    }

    pub fn load(&mut self) -> Load {
        let mut l = Load::default();
        unsafe { tx6_load(&mut l) }
        l
    }
}

impl Drop for Machine {
    /// Its files are complete then.
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { tx6_close() }
    }
}

/// `n` bytes from `p`, none from a null.
///
/// # Safety
/// They must be there and stay.
unsafe fn slice<'a>(p: *const u8, n: c_uint) -> &'a [u8] {
    if p.is_null() || n == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(p, n as usize) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The part of the C header between `from` and `to`, without its comments and with every
    /// run of white space one space.
    fn header(from: &str, to: &str) -> String {
        let mut h = include_str!("../machine/api/tx6.h").to_string();
        while let Some(at) = h.find("/*") {
            let end = h[at..].find("*/").expect("the comment's end") + at + 2;
            h.replace_range(at..end, " ");
        }
        let h = h.split_whitespace().collect::<Vec<_>>().join(" ");
        let at = h.find(from).unwrap_or_else(|| panic!("no {from}")) + from.len();
        let end = h[at..].find(to).expect("its end") + at;
        h[at..end].trim().to_string()
    }

    /// The structures here are those of the C header: who changes it, changes this too.
    #[test]
    fn the_structures_are_those_of_the_header() {
        assert_eq!(
            header("struct tx6_config {", "};"),
            "const char *flash; const char *nordic[16]; const uint8_t *flash_data, *nordic_data; \
             unsigned flash_bytes; const char *script, *events; const char *messages; \
             const struct other_core *core; int hold_key; uint32_t boot_offset;"
        );
        assert_eq!(
            header("struct tx6_look {", "};"),
            "uint8_t pixel[64][48]; int display_on, contrast; uint32_t picture; \
             uint8_t row[6][5][2]; uint8_t track[6][3]; uint8_t side[3]; int blackfin_on, halted;"
        );
        assert_eq!(
            header("struct tx6_hands {", "};"),
            "uint8_t knob[3][6], fader[6]; uint8_t button[12]; uint8_t main_jack, power_switch; \
             int encoder;"
        );
        assert_eq!(
            header("struct tx6_load {", "};"),
            "double host_blackfin, host_nordic, host_devices; uint64_t busy, idle;"
        );
        assert_eq!(std::mem::size_of::<Hands>(), 18 + 6 + 12 + 2 + 2 + 4);
    }

    #[cfg(machine)]
    extern "C" {
        fn host_open(path: *const c_char, mode: *const c_char) -> *mut c_void;
        fn host_seek(f: *mut c_void, at: i64, whence: c_int) -> c_int;
        fn host_tell(f: *mut c_void) -> i64;
        fn fclose(f: *mut c_void) -> c_int;
    }

    /// `machine/sys/host.c`: a disk's image may be larger than a C `long` counts on Windows.
    #[cfg(machine)]
    #[test]
    fn a_file_goes_on_after_two_gibibytes() {
        const SIZE: i64 = (1 << 31) + 1000;
        let path = std::env::temp_dir().join(format!("emu-xy-tx6-large-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(SIZE as u64).unwrap();
        drop(file);
        let name = text(&path).unwrap();
        // SAFETY: the texts end with a zero, and the file is open until `fclose`. 0 and 2 are
        // SEEK_SET and SEEK_END on every system.
        unsafe {
            let f = host_open(name.as_ptr(), c"rb".as_ptr());
            assert!(!f.is_null());
            assert_eq!((host_seek(f, 0, 2), host_tell(f)), (0, SIZE));
            assert_eq!((host_seek(f, SIZE - 1, 0), host_tell(f)), (0, SIZE - 1));
            assert_eq!(fclose(f), 0);
        }
        std::fs::remove_file(&path).unwrap();
    }
}
