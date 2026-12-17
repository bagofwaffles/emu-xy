//! Helpers shared by the device models.

use bus::clock::cycles_to_ns_floor;
use bus::DeviceCtx;
use cpu_api::Width;

/// The core clock every cycle count of the reference boot emulator is expressed at: CCLK 400 MHz
/// (set by the INIT stage's CGU programming).
pub const DEFAULT_CCLK_HZ: u64 = 400_000_000;

/// Core cycles at `cclk_hz` as a timeline delay in nanoseconds (floor; at 400 MHz every even
/// cycle count is exact).
pub fn cycles_ns(cycles: u64, cclk_hz: u64) -> u64 {
    cycles_to_ns_floor(cycles, cclk_hz)
}

/// Store a write of any width into the MMR backing store at once, so a model that reads a
/// configuration register back through [`DeviceCtx::backing_u32`] in the same callback sees the
/// value just written (the reference stores every MMR write to memory before its model runs; the
/// bus stores a `Backing` write only after the callback returns).
pub fn store_backing(ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) {
    match width {
        Width::B4 => ctx.set_backing_u32(addr, value as u32),
        Width::B8 => {
            ctx.set_backing_u32(addr, value as u32);
            ctx.set_backing_u32(addr.wrapping_add(4), (value >> 32) as u32);
        }
        Width::B1 | Width::B2 => {
            let word = addr & !3;
            let shift = 8 * (addr & 3);
            let mask = (width.mask() as u32) << shift;
            let old = ctx.backing_u32(word);
            let new = (old & !mask) | (((value as u32) << shift) & mask);
            ctx.set_backing_u32(word, new);
        }
    }
}

/// A port's or register's bit as a mask.
pub const fn bit(n: u32) -> u32 {
    1 << n
}

/// FNV-1a over bytes: the checksum a snapshot carries for configuration data (an image) that
/// must be the same on restore.
pub fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}
