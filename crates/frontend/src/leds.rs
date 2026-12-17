//! The 72 LEDs.
//!
//! Values are what `led_set` sends in PSoC message `0x40 {0, index, b2, b3}` and
//! `devices::psoc` stores: `(b2 >> 1) << 8 | b3`, bit 15 from `b2` bit 0. The sub-command is
//! "key LED, two channels", so the high byte (7 bits) and the low byte are two channels.
//!
//! **LED i is key i.** `// observed:` the OS's `seq_tick` (8c0bb674) loops over 0x48 values,
//! one per key id, into `led_set` (8d5b6c8a), and the bootloader's key test lights the key under
//! test with `psoc_key_led_set(key id, …)`. So each LED lights its key's button on the device
//! face ([`crate::face`], in the key test's own layout).
//!
//! **Channels.** The device's key LEDs show red and white. Channel A (high byte) is red and
//! channel B (low byte) white; both at once add up to a pink white. Confirmed on the unit. It
//! agrees with the OS lighting the playing step with channel B alone (0x00ff, observed) and with a photograph of the unit showing white step
//! LEDs. The bootloader key test sends 0x00ff for a tested key and 0x7f00 for a pressed one
//! (`// observed:` `user_test_draw_key_box` and its callers).
//!
//! **Blink.** `seq_tick` blinks LEDs itself (it alternates a value with 0 when the OS's blink
//! bit 15 is set) and `led_set` sends `(v & 0x7f00) >> 7`, so bit 15 never reaches the PSoC
//! (`// observed:` 8c0bb674, 8d5b6c8a). The front end still blanks a value with bit 15 set in
//! the off phase, which with the OS's traffic never happens.

/// Number of LEDs.
pub const LEDS: usize = devices::psoc::LEDS;
/// Bit 15 of the stored value (see the module doc).
pub const BLINK: u16 = 0x8000;

/// Channel A (bits 14–8, 7 bits) and channel B (bits 7–0), each widened to 0–255.
pub fn channels(v: u16) -> (u8, u8) {
    let a = ((v >> 8) & 0x7f) as u8;
    (a << 1 | a >> 6, v as u8)
}

/// The colour an LED shows; `blink_on` is the front end's blink phase.
pub fn color(v: u16, blink_on: bool) -> u32 {
    if v & BLINK != 0 && !blink_on {
        return 0;
    }
    let (a, b) = channels(v);
    let (a, b) = (u32::from(a), u32::from(b));
    ((a + b).min(255) << 16) | (b << 8) | b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_and_blink() {
        assert_eq!(channels(0x7fff), (255, 255));
        assert_eq!(channels(0x0100), (2, 0));
        assert_eq!(channels(0x00ff), (0, 255));
        // Bit 15 is not part of channel A.
        assert_eq!(channels(0x8000), (0, 0));
        // A red, B white, both a pink white.
        assert_eq!(color(0x7f00, false), 0x00ff_0000);
        assert_eq!(color(0x00ff, true), 0x00ff_ffff);
        assert_eq!(color(0x0080, true), 0x0080_8080);
        assert_eq!(color(0x4000, true), 0x0081_0000);
        assert_eq!(color(0x2040, true), 0x0080_4040);
        assert_eq!(color(0x80ff, true), 0x00ff_ffff);
        assert_eq!(color(0x80ff, false), 0);
    }
}
