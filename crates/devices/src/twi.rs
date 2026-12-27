//! TWI0 on the slave: the I2C master ADI's TWI driver programs, and the five devices on its bus (the
//! OP-1 Field's one CPU has others: [`Twi::with_op1f_devices`]):
//! the audio codec (`0x1a`), the class-D amplifier (`0x38`), the CS43131 headphone DAC (`0x33`),
//! the CV outputs' supply regulator (`0x3e`) and the CV DAC (`0x48`). The models accept the init
//! sequences the OS runs, keep their registers, answer reads, and NAK when absent so the OS's error
//! paths run.
//!
//! HRM Rev 1.0 chapter 26, "Two-Wire Interface (TWI)". Addresses Table A-74 (p. 2207), 16-bit
//! registers at `0x2004a000`; the names are the HRM's (Tables 26-7..26-22), with the driver's
//! family names where they differ: `CLKDIV` `0x00` (Table 26-7: CLKHI 15:8, CLKLO 7:0), `CTL`
//! `0x04` (Table 26-8: PRESCALE 6:0, EN 7 = TWIEN), `SLVCTL` `0x08`, `SLVSTAT` `0x0c`, `SLVADDR`
//! `0x10`, `MSTRCTL` `0x14` (Table 26-14, p. 1116-1117: EN 0 = MEN, self-clearing at the end of
//! a transfer; DIR 2 = MDIR, 1 = master receive; FAST 3; STOP 4; RSTART 5; DCNT 13:6, counting
//! down per byte, `0xff` = no count), `MSTRSTAT` `0x18` (Table 26-15: MPROG 0 and BUSBUSY 8
//! R/NW; LOSTARB 1, ANAK 2, DNAK 3, BUFRDERR 4, BUFWRERR 5 R/W1C), `MSTRADDR` `0x1c`, `ISTAT`
//! `0x20` (Table 26-12, all R/W1C: MCOMP 4, MERR 5, TXSERV 6, RXSERV 7), `IMSK` `0x24`,
//! `FIFOCTL` `0x28` (Table 26-9: TXFLUSH 0, RXFLUSH 1), `FIFOSTAT` `0x2c` (Table 26-10, R/NW:
//! TXSTAT 1:0, RXSTAT 3:2: 0 empty, 1 one byte, 3 full), `TXDATA8` `0x80`, `TXDATA16` `0x84`,
//! `RXDATA8` `0x88`, `RXDATA16` `0x8c`. SEC source `TWI0_DATA` 62 = `0x3e`, level (Tables 26-2,
//! 8-2).
//!
//! Behaviour:
//! - `MSTRCTL` with MEN starts a transfer to `MSTRADDR` (7-bit): the device's acknowledge or a NAK
//!   (absent device: MERR with ANAK); then one byte per `9 × (CLKHI + CLKLO)` periods of the
//!   prescaled clock (`SCLK0 / PRESCALE`), taken from the 2-byte transmit FIFO (TXSERV when it has
//!   room and more bytes are due; a data NAK is MERR with DNAK) or put into the 2-byte receive FIFO
//!   (RXSERV; the transfer stalls while it is full). `DCNT` decrements per byte (a NAK'ed byte
//!   counts as sent); at 0 (or, with `0xff`, once STOP is written) MCOMP is raised; the bus is
//!   released with a stop unless RSTART is set, in which case the next MEN continues with a
//!   repeated start and the device keeps its register pointer (the codec's and the CS43131's
//!   register reads: the address bytes are written, then the data is read). Every transaction ends
//!   in MCOMP or MERR (`i2c_transfer` blocks on that).
//! - The source is a level, `ISTAT & IMSK`, re-evaluated after each `ISTAT`/`IMSK` write and
//!   at its retire.
//!
//! The devices, with the wire formats the firmware uses:
//! - [`Codec`] `0x1a`: 4 address bytes MSB first, then 2 (or 4) data bytes MSB first; a read
//!   writes the 4 address bytes and reads 2. Register 0 reads `0x6360`; `0x1880` and `0x1980`
//!   read with bit 7 set; a write to register 0 is taken as a software reset; other values
//!   read back as written. Its registers live in the shared [`crate::sport::CodecPort`], so
//!   the audio path and the control path are one object.
//! - [`ClassD`] `0x38`: 2 address bytes, 1 data byte. `0x24ff` reads the id; `0x2005`–`0x2007`
//!   read 0 unless a status is injected; everything else reads back as written. With its
//!   interrupt line wired ([`Twi::wire_class_d`]) it follows a unit's: the line on PA15 is high
//!   only while its registers have it driven, and its enable on PA11 low resets them.
//! - [`Cs43131`] `0x33`: 3 address bytes, a zero byte, 1 data byte; a read writes those 4 and
//!   reads 1. `0x0f0003` reads with bit 1 set.
//! - [`ByteRegs`] `0x3e` (the CV supply regulator): a 1-byte register address, bytes after it;
//!   reads return what was written (0 otherwise).
//! - [`CvDac`] `0x48`: a command byte then 2 data bytes MSB first, recorded.
//!
//! Not modelled: slave mode, SCCB, clock stretching by devices, arbitration, general call,
//! 10-bit addresses, the data registers' 16-bit modes beyond two bytes, the flush bits' held
//! state (a flush write empties the FIFO once), `TXILEN`/`RXILEN`, `BUFWRERR` (a full receive
//! FIFO stalls the transfer instead), the SCL/SDA sense and override bits.

use crate::gpio::{decode_pin_token, Gpio};
use crate::sec::Request;
use crate::sport::CodecPortHandle;
use bus::{Device, DeviceCtx, DeviceId, EventHandle, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};

/// The block's base.
pub const TWI0_BASE: u32 = 0x2004_a000;
/// Register offsets.
pub const CLKDIV: u32 = 0x00;
pub const CTL: u32 = 0x04;
pub const MSTRCTL: u32 = 0x14;
pub const MSTRSTAT: u32 = 0x18;
pub const MSTRADDR: u32 = 0x1c;
pub const ISTAT: u32 = 0x20;
pub const IMSK: u32 = 0x24;
pub const FIFOCTL: u32 = 0x28;
pub const FIFOSTAT: u32 = 0x2c;
pub const TXDATA8: u32 = 0x80;
pub const TXDATA16: u32 = 0x84;
pub const RXDATA8: u32 = 0x88;
pub const RXDATA16: u32 = 0x8c;
/// `MSTRCTL` bits.
pub const MEN: u16 = 1;
pub const MDIR: u16 = 1 << 2;
pub const FAST: u16 = 1 << 3;
pub const STOP: u16 = 1 << 4;
pub const RSTART: u16 = 1 << 5;
/// `MSTRSTAT` bits.
pub const MPROG: u16 = 1;
pub const ANAK: u16 = 1 << 2;
pub const DNAK: u16 = 1 << 3;
pub const BUSBUSY: u16 = 1 << 8;
/// `ISTAT` bits.
pub const MCOMP: u16 = 1 << 4;
pub const MERR: u16 = 1 << 5;
pub const TXSERV: u16 = 1 << 6;
pub const RXSERV: u16 = 1 << 7;
/// The SEC source.
pub const SID: u32 = 0x3e;
/// SCLK0.
pub const DEFAULT_SCLK_HZ: u64 = 100_000_000;
/// The devices' addresses.
pub const ADDR_CODEC: u8 = 0x1a;
pub const ADDR_CLASS_D: u8 = 0x38;
pub const ADDR_CS43131: u8 = 0x33;
pub const ADDR_CV_SUPPLY: u8 = 0x3e;
pub const ADDR_CV_DAC: u8 = 0x48;
/// The codec's device id.
pub const CODEC_ID: u32 = 0x6360;
/// The class-D amplifier's id with its lines not wired (any of `0x41` to `0x43` does for the OS).
pub const CLASS_D_ID: u8 = 0x41;
/// The id a unit's amplifier reads ([`ClassD::wired`]).
pub const CLASS_D_ID_UNIT: u8 = 0x42;
/// The amplifier's interrupt control register, and the bits that make it drive its line high at
/// rest: bit 0 the output enabled, bit 2 driven both ways rather than open drain. A unit's line
/// stays low with 1 written and is high with 5; the split between the two bits is inferred.
pub const CLASS_D_IRQ_CTL: u16 = 0x2011;
pub const CLASS_D_IRQ_DRIVEN: u8 = 1 << 2 | 1;
/// The amplifier's enable, an output of the slave, and its interrupt, an input: (port, pin).
pub const CLASS_D_ENABLE_PIN: (u8, u8) = (crate::gpio::PORT_A, 11);
pub const CLASS_D_IRQ_PIN: (u8, u8) = (crate::gpio::PORT_A, 15);
/// The same two lines on the OP-1 Field.
pub const CLASS_D_ENABLE_PIN_OP1F: (u8, u8) = (crate::gpio::PORT_C, 13);
pub const CLASS_D_IRQ_PIN_OP1F: (u8, u8) = (crate::gpio::PORT_C, 14);
/// The OP-1 Field's authentication chip for Apple hosts.
pub const ADDR_MFI: u8 = 0x10;

const TOKEN_BYTE: u64 = 1;

/// A device on the bus.
pub trait I2cDevice {
    /// A start (or repeated start) addressed to this device; `true` acknowledges.
    fn start(&mut self, read: bool, repeated: bool) -> bool;
    /// A byte written; `true` acknowledges.
    fn write(&mut self, byte: u8) -> bool;
    /// A byte read.
    fn read(&mut self) -> u8;
    /// A stop.
    fn stop(&mut self);
    /// State that affects future behaviour.
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()>;
    /// The inverse of `snapshot`.
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()>;
    /// The time, ns, told before each start and stop (for devices with timed states).
    fn at(&mut self, _now_ns: u64) {}
    /// The level of its enable pin, told at each change (for a device with one wired).
    fn enable(&mut self, _high: bool) {}
    /// The level it gives its interrupt line, if it has one wired.
    fn irq_line(&self) -> Option<bool> {
        None
    }
}

fn put_bytes_vec(w: &mut dyn Write, v: &[u8]) -> std::io::Result<()> {
    w.put_bytes(v)
}

fn get_bytes_vec(r: &mut dyn Read) -> std::io::Result<Vec<u8>> {
    r.get_bytes(1 << 16)
}

/// The audio codec at `0x1a`.
pub struct Codec {
    port: CodecPortHandle,
    buf: Vec<u8>,
    ptr: u32,
    read_pos: usize,
    /// Strict (`CodecPort::boot_ns`): the time now, and when the boot after the last reset ends.
    now_ns: u64,
    booted_at_ns: u64,
}

impl Codec {
    /// Over the shared port (its registers live there).
    pub fn new(port: CodecPortHandle) -> Codec {
        let c = Codec {
            port,
            buf: Vec::new(),
            ptr: 0,
            read_pos: 0,
            now_ns: 0,
            booted_at_ns: 0,
        };
        c.reset_regs();
        c
    }

    fn reset_regs(&self) {
        let mut p = self.port.borrow_mut();
        p.regs.clear();
        p.regs.insert(0, CODEC_ID);
        // observed: init_codec_power polls these for bit 7 (powered) with a 1 s time-out
        p.regs.insert(0x1880, 0x80);
        p.regs.insert(0x1980, 0x80);
    }

    fn commit(&mut self) {
        if self.buf.len() >= 4 {
            self.ptr = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
            let data = &self.buf[4..];
            match data.len() {
                0 => {}
                2 => {
                    let v = u32::from(u16::from_be_bytes([data[0], data[1]]));
                    self.write_reg(v);
                }
                4 => {
                    let v = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    self.write_reg(v);
                }
                _ => {
                    let mut v = 0u32;
                    for &b in data.iter().take(4) {
                        v = (v << 8) | u32::from(b);
                    }
                    self.write_reg(v);
                }
            }
        }
        self.buf.clear();
    }

    fn write_reg(&mut self, v: u32) {
        if self.ptr == 0 {
            // observed: init_codec writes register 0 first (presumably a software reset)
            // and expects the id back from the same register
            self.reset_regs();
            // strict: registers at their defaults, the address NAKed and the boot flags clear
            // until the boot time has passed
            let boot = self.port.borrow().boot_ns;
            if let Some(ns) = boot {
                self.booted_at_ns = self.now_ns.saturating_add(ns);
                let mut p = self.port.borrow_mut();
                p.regs.insert(0x1880, 0);
                p.regs.insert(0x1980, 0);
            }
            return;
        }
        self.port.borrow_mut().regs.insert(self.ptr, v);
    }
}

impl I2cDevice for Codec {
    fn at(&mut self, now_ns: u64) {
        self.now_ns = now_ns;
    }
    fn start(&mut self, _read: bool, _repeated: bool) -> bool {
        self.commit();
        self.read_pos = 0;
        if self.port.borrow().boot_ns.is_some() && self.booted_at_ns != 0 {
            if self.now_ns < self.booted_at_ns {
                return false;
            }
            self.booted_at_ns = 0;
            let mut p = self.port.borrow_mut();
            p.regs.insert(0x1880, 0x80);
            p.regs.insert(0x1980, 0x80);
        }
        true
    }
    fn write(&mut self, byte: u8) -> bool {
        self.buf.push(byte);
        true
    }
    fn read(&mut self) -> u8 {
        let v = self.port.borrow().regs.get(&self.ptr).copied().unwrap_or(0);
        let b = match self.read_pos {
            0 => (v >> 8) as u8,
            1 => v as u8,
            2 => (v >> 24) as u8,
            3 => (v >> 16) as u8,
            _ => 0,
        };
        self.read_pos += 1;
        b
    }
    fn stop(&mut self) {
        self.commit();
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        put_bytes_vec(w, &self.buf)?;
        w.put_u32(self.ptr)?;
        w.put_u32(self.read_pos as u32)?;
        // only with the boot time modelled, which is in the config hash
        if self.port.borrow().boot_ns.is_some() {
            w.put_u64(self.booted_at_ns)?;
        }
        Ok(())
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.buf = get_bytes_vec(r)?;
        self.ptr = r.get_u32()?;
        self.read_pos = r.get_u32()? as usize;
        self.booted_at_ns = match self.port.borrow().boot_ns {
            Some(_) => r.get_u64()?,
            None => 0,
        };
        Ok(())
    }
}

/// The class-D amplifier at `0x38`.
pub struct ClassD {
    regs: BTreeMap<u16, u8>,
    buf: Vec<u8>,
    ptr: u16,
    /// With the enable and interrupt lines wired ([`ClassD::wired`]): the enable's level.
    enabled: Option<bool>,
}

impl ClassD {
    /// With its id register set, and neither its enable nor its interrupt wired: a store of
    /// registers.
    pub fn new() -> ClassD {
        let mut regs = BTreeMap::new();
        regs.insert(0x24ff, CLASS_D_ID);
        ClassD {
            regs,
            buf: Vec::new(),
            ptr: 0,
            enabled: None,
        }
    }

    /// With its enable (low until told) and its interrupt line wired, as a unit's was measured
    /// (`docs/devices/twi.md`, "The class-D amplifier"): while the enable is low, and after a
    /// software reset (1 written to `0x2000`, inferred), the registers hold their defaults; the
    /// line follows them ([`ClassD::irq_line`]); the register pointer is 0 after a stop.
    pub fn wired() -> ClassD {
        let mut d = ClassD::new();
        d.enabled = Some(false);
        d.reset_regs();
        d
    }

    /// The defaults of [`ClassD::wired`]: the id, and the interrupt control register's 1.
    fn reset_regs(&mut self) {
        self.regs.clear();
        self.regs.insert(0x24ff, CLASS_D_ID_UNIT);
        self.regs.insert(CLASS_D_IRQ_CTL, 1);
    }

    /// Set a status register (`0x2005`–`0x2007`) so the OS's amp interrupt handler sees it. Wired,
    /// the interrupt line is low while one of them is not 0 (told to the GPIO at the next stop).
    pub fn inject_status(&mut self, reg: u16, value: u8) {
        self.regs.insert(reg, value);
    }

    /// A register's value.
    pub fn reg(&self, reg: u16) -> u8 {
        self.regs.get(&reg).copied().unwrap_or(0)
    }

    fn commit(&mut self) {
        if self.buf.len() >= 2 {
            self.ptr = u16::from_be_bytes([self.buf[0], self.buf[1]]);
            for (i, b) in self.buf.split_off(2).into_iter().enumerate() {
                let reg = self.ptr.wrapping_add(i as u16);
                if self.enabled == Some(false) || reg == 0x24ff {
                    continue;
                }
                if self.enabled.is_some() && reg == 0x2000 && b == 1 {
                    self.reset_regs();
                } else {
                    self.regs.insert(reg, b);
                }
            }
        }
        self.buf.clear();
    }
}

impl Default for ClassD {
    fn default() -> ClassD {
        ClassD::new()
    }
}

impl I2cDevice for ClassD {
    fn start(&mut self, _read: bool, _repeated: bool) -> bool {
        self.commit();
        true
    }
    fn write(&mut self, byte: u8) -> bool {
        self.buf.push(byte);
        true
    }
    fn read(&mut self) -> u8 {
        let v = self.reg(self.ptr);
        self.ptr = self.ptr.wrapping_add(1);
        v
    }
    fn stop(&mut self) {
        self.commit();
        // a unit's: an address written, a stop and then a read gives register 0's value
        if self.enabled.is_some() {
            self.ptr = 0;
        }
    }
    fn enable(&mut self, high: bool) {
        if self.enabled.is_some() && self.enabled != Some(high) {
            self.enabled = Some(high);
            self.reset_regs();
        }
    }
    fn irq_line(&self) -> Option<bool> {
        self.enabled?;
        let pending = (0x2005..=0x2007).any(|r| self.reg(r) != 0);
        Some(self.reg(CLASS_D_IRQ_CTL) & CLASS_D_IRQ_DRIVEN == CLASS_D_IRQ_DRIVEN && !pending)
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u32(self.regs.len() as u32)?;
        for (&k, &v) in &self.regs {
            w.put_u16(k)?;
            w.put_u8(v)?;
        }
        put_bytes_vec(w, &self.buf)?;
        w.put_u16(self.ptr)?;
        // only with the lines wired, which is in the config hash
        if let Some(e) = self.enabled {
            w.put_u8(u8::from(e))?;
        }
        Ok(())
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let n = r.get_u32()?;
        self.regs.clear();
        for _ in 0..n {
            let k = r.get_u16()?;
            let v = r.get_u8()?;
            self.regs.insert(k, v);
        }
        self.buf = get_bytes_vec(r)?;
        self.ptr = r.get_u16()?;
        if self.enabled.is_some() {
            // a machine snapshot (which no config hash guards) from before the lines were wired
            // ends here: the OS sets the interrupt control up only with the enable high
            let mut e = [0];
            self.enabled = Some(match r.read(&mut e)? {
                0 => self.regs.contains_key(&CLASS_D_IRQ_CTL),
                _ => e[0] != 0,
            });
        }
        Ok(())
    }
}

/// The CS43131 headphone DAC at `0x33`.
pub struct Cs43131 {
    regs: BTreeMap<u32, u8>,
    buf: Vec<u8>,
    ptr: u32,
}

impl Cs43131 {
    /// With the status the OS waits for.
    pub fn new() -> Cs43131 {
        let mut regs = BTreeMap::new();
        // observed: the OS's routine at 0x8c0cdbe8 polls 0x0f0003 until bit 1 is set, with no
        // time-out
        regs.insert(0x0f_0003, 0x02);
        Cs43131 {
            regs,
            buf: Vec::new(),
            ptr: 0,
        }
    }

    /// A register's value.
    pub fn reg(&self, reg: u32) -> u8 {
        self.regs.get(&reg).copied().unwrap_or(0)
    }

    fn commit(&mut self) {
        if self.buf.len() >= 4 {
            self.ptr = u32::from_be_bytes([0, self.buf[0], self.buf[1], self.buf[2]]);
            for (i, &b) in self.buf[4..].iter().enumerate() {
                self.regs.insert(self.ptr.wrapping_add(i as u32), b);
            }
        }
        self.buf.clear();
    }
}

impl Default for Cs43131 {
    fn default() -> Cs43131 {
        Cs43131::new()
    }
}

impl I2cDevice for Cs43131 {
    fn start(&mut self, _read: bool, _repeated: bool) -> bool {
        self.commit();
        true
    }
    fn write(&mut self, byte: u8) -> bool {
        self.buf.push(byte);
        true
    }
    fn read(&mut self) -> u8 {
        let v = self.reg(self.ptr);
        self.ptr = self.ptr.wrapping_add(1);
        v
    }
    fn stop(&mut self) {
        self.commit();
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u32(self.regs.len() as u32)?;
        for (&k, &v) in &self.regs {
            w.put_u32(k)?;
            w.put_u8(v)?;
        }
        put_bytes_vec(w, &self.buf)?;
        w.put_u32(self.ptr)
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let n = r.get_u32()?;
        self.regs.clear();
        for _ in 0..n {
            let k = r.get_u32()?;
            let v = r.get_u8()?;
            self.regs.insert(k, v);
        }
        self.buf = get_bytes_vec(r)?;
        self.ptr = r.get_u32()?;
        Ok(())
    }
}

/// A device with a 1-byte register address and byte registers (the CV supply regulator at
/// `0x3e`).
pub struct ByteRegs {
    regs: BTreeMap<u8, u8>,
    buf: Vec<u8>,
    ptr: u8,
}

impl ByteRegs {
    /// Empty.
    pub fn new() -> ByteRegs {
        ByteRegs {
            regs: BTreeMap::new(),
            buf: Vec::new(),
            ptr: 0,
        }
    }

    /// Preset a register.
    pub fn set(&mut self, reg: u8, value: u8) {
        self.regs.insert(reg, value);
    }

    /// A register's value.
    pub fn reg(&self, reg: u8) -> u8 {
        self.regs.get(&reg).copied().unwrap_or(0)
    }

    fn commit(&mut self) {
        if let Some((&first, rest)) = self.buf.split_first() {
            self.ptr = first;
            for (i, &b) in rest.iter().enumerate() {
                self.regs.insert(self.ptr.wrapping_add(i as u8), b);
            }
        }
        self.buf.clear();
    }
}

impl Default for ByteRegs {
    fn default() -> ByteRegs {
        ByteRegs::new()
    }
}

impl I2cDevice for ByteRegs {
    fn start(&mut self, _read: bool, _repeated: bool) -> bool {
        self.commit();
        true
    }
    fn write(&mut self, byte: u8) -> bool {
        self.buf.push(byte);
        true
    }
    fn read(&mut self) -> u8 {
        let v = self.reg(self.ptr);
        self.ptr = self.ptr.wrapping_add(1);
        v
    }
    fn stop(&mut self) {
        self.commit();
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u32(self.regs.len() as u32)?;
        for (&k, &v) in &self.regs {
            w.put_u8(k)?;
            w.put_u8(v)?;
        }
        put_bytes_vec(w, &self.buf)?;
        w.put_u8(self.ptr)
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let n = r.get_u32()?;
        self.regs.clear();
        for _ in 0..n {
            let k = r.get_u8()?;
            let v = r.get_u8()?;
            self.regs.insert(k, v);
        }
        self.buf = get_bytes_vec(r)?;
        self.ptr = r.get_u8()?;
        Ok(())
    }
}

/// The CV output DAC at `0x48`: command byte, 2 data bytes MSB first (a 14-bit code sent as
/// `code << 2`).
pub struct CvDac {
    buf: Vec<u8>,
    /// Every `(command, value)` written, in order.
    pub writes: Vec<(u8, u16)>,
}

impl CvDac {
    /// Empty.
    pub fn new() -> CvDac {
        CvDac {
            buf: Vec::new(),
            writes: Vec::new(),
        }
    }

    fn commit(&mut self) {
        if self.buf.len() >= 3 {
            self.writes
                .push((self.buf[0], u16::from_be_bytes([self.buf[1], self.buf[2]])));
        }
        self.buf.clear();
    }
}

impl Default for CvDac {
    fn default() -> CvDac {
        CvDac::new()
    }
}

impl I2cDevice for CvDac {
    fn start(&mut self, _read: bool, _repeated: bool) -> bool {
        self.commit();
        true
    }
    fn write(&mut self, byte: u8) -> bool {
        self.buf.push(byte);
        true
    }
    fn read(&mut self) -> u8 {
        0
    }
    fn stop(&mut self) {
        self.commit();
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        put_bytes_vec(w, &self.buf)?;
        w.put_u32(self.writes.len() as u32)?;
        for &(c, v) in &self.writes {
            w.put_u8(c)?;
            w.put_u16(v)?;
        }
        Ok(())
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.buf = get_bytes_vec(r)?;
        let n = r.get_u32()?;
        self.writes.clear();
        for _ in 0..n {
            let c = r.get_u8()?;
            let v = r.get_u16()?;
            self.writes.push((c, v));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Xfer {
    addr: u8,
    read: bool,
    bytes: u16,
    addressed: bool,
}

/// A device's lines beside the bus ([`Twi::wire`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wire {
    /// The device's address.
    pub addr: u8,
    /// The GPIO the lines are on.
    pub gpio: DeviceId,
    /// Its interrupt output, an input of the CPU: (port, pin).
    pub irq: (u8, u8),
    /// The GPIO's input label the interrupt line is driven under.
    pub label: usize,
    /// Its enable, an output of the CPU, if it has one: (port, pin).
    pub enable: Option<(u8, u8)>,
}

/// The controller.
pub struct Twi {
    sec: DeviceId,
    sclk_hz: u64,
    devices: BTreeMap<u8, Box<dyn I2cDevice>>,
    clkdiv: u16,
    ctl: u16,
    mstrctl: u16,
    mstrstat: u16,
    mstraddr: u16,
    istat: u16,
    imsk: u16,
    tx: VecDeque<u8>,
    rx: VecDeque<u8>,
    xfer: Option<Xfer>,
    /// A device left addressed by a transfer that ended with a repeated start.
    held: Option<u8>,
    pending: Option<EventHandle>,
    /// The devices' lines on the GPIO ([`Twi::wire`]). Wiring, not state.
    wires: Vec<Wire>,
    /// Transactions started, and the last address NAKed.
    pub transactions: u64,
    pub naks: u64,
}

impl Twi {
    /// A controller raising its source on `sec`, with no devices.
    pub fn new(sec: DeviceId, sclk_hz: u64) -> Twi {
        Twi {
            sec,
            sclk_hz,
            devices: BTreeMap::new(),
            clkdiv: 0,
            ctl: 0,
            mstrctl: 0,
            mstrstat: 0,
            mstraddr: 0,
            istat: 0,
            imsk: 0,
            tx: VecDeque::new(),
            rx: VecDeque::new(),
            xfer: None,
            held: None,
            pending: None,
            wires: Vec::new(),
            transactions: 0,
            naks: 0,
        }
    }

    /// Put a device at `addr`.
    pub fn add_device(&mut self, addr: u8, dev: Box<dyn I2cDevice>) {
        self.devices.insert(addr & 0x7f, dev);
    }

    /// The slave's bus as the OS finds it: every device present.
    pub fn with_opxy_devices(sec: DeviceId, codec_port: CodecPortHandle) -> Twi {
        let mut t = Twi::new(sec, DEFAULT_SCLK_HZ);
        t.add_device(ADDR_CODEC, Box::new(Codec::new(codec_port)));
        t.add_device(ADDR_CLASS_D, Box::new(ClassD::new()));
        t.add_device(ADDR_CS43131, Box::new(Cs43131::new()));
        t.add_device(ADDR_CV_SUPPLY, Box::new(ByteRegs::new()));
        t.add_device(ADDR_CV_DAC, Box::new(CvDac::new()));
        t
    }

    /// Wire the class-D amplifier's enable and interrupt ([`ClassD::wired`]) to `gpio`, which must
    /// have this device as a pin listener of [`CLASS_D_ENABLE_PIN`] and hears the interrupt line on
    /// [`CLASS_D_IRQ_PIN`] as an input under its label `label`.
    pub fn wire_class_d(&mut self, gpio: DeviceId, label: usize) {
        self.add_device(ADDR_CLASS_D, Box::new(ClassD::wired()));
        self.wire(Wire {
            addr: ADDR_CLASS_D,
            gpio,
            irq: CLASS_D_IRQ_PIN,
            label,
            enable: Some(CLASS_D_ENABLE_PIN),
        });
    }

    /// Connect a device's interrupt line, and its enable, which must have this device as a pin
    /// listener on that GPIO.
    pub fn wire(&mut self, wire: Wire) {
        self.wires.push(wire);
    }

    /// The OP-1 Field's bus as its OS finds it: the codec, the class-D amplifier and the
    /// headphone DAC of the OP-XY, an FM radio chip ([`crate::fm`]) and an authentication chip for
    /// Apple hosts. That chip only identifies itself, with the values its driver checks: its
    /// signatures cannot be modelled.
    pub fn with_op1f_devices(sec: DeviceId, codec_port: CodecPortHandle) -> Twi {
        let mut t = Twi::new(sec, DEFAULT_SCLK_HZ);
        t.add_device(ADDR_CODEC, Box::new(Codec::new(codec_port)));
        t.add_device(ADDR_CLASS_D, Box::new(ClassD::wired()));
        t.add_device(ADDR_CS43131, Box::new(Cs43131::new()));
        t.add_device(crate::fm::ADDR_FM, Box::new(crate::fm::FmRadio::new()));
        let mut mfi = ByteRegs::new();
        mfi.set(0, 0x07);
        mfi.set(6, 0x03);
        t.add_device(ADDR_MFI, Box::new(mfi));
        t
    }

    /// Tell the GPIO the level of the interrupt line of the device at `addr`, if it has one
    /// wired; it takes a change only.
    fn tell_irq(&self, ctx: &mut DeviceCtx<'_>, addr: u8) {
        let Some(w) = self.wires.iter().find(|w| w.addr == addr) else {
            return;
        };
        if let Some(high) = self.devices.get(&addr).and_then(|d| d.irq_line()) {
            let (port, pin) = w.irq;
            ctx.notify(w.gpio, Gpio::input_token(port, 1 << pin, high, w.label));
        }
    }

    fn irq(&mut self, ctx: &mut DeviceCtx<'_>) {
        if self.istat & self.imsk != 0 {
            ctx.notify(self.sec, Request::RaiseIfNotPending(SID).encode());
        }
    }

    fn byte_ns(&self) -> u64 {
        let prescale = u64::from(self.ctl & 0x7f).max(1);
        let periods = u64::from((self.clkdiv >> 8) & 0xff) + u64::from(self.clkdiv & 0xff);
        let ref_hz = (self.sclk_hz / prescale).max(1);
        (9 * periods.max(1) * 1_000_000_000 / ref_hz).max(100)
    }

    fn dcnt(&self) -> u16 {
        (self.mstrctl >> 6) & 0xff
    }

    /// One byte transferred: `DCNT` decrements unless it is `0xff` (no count); true when it
    /// reaches 0, which ends the transfer (HRM Table 26-14).
    fn count_byte(&mut self) -> bool {
        let d = self.dcnt();
        if d == 0xff {
            return false;
        }
        let left = d.saturating_sub(1);
        self.mstrctl = (self.mstrctl & !(0xff << 6)) | (left << 6);
        left == 0
    }

    fn fifostat(&self) -> u16 {
        let x = match self.tx.len() {
            0 => 0,
            1 => 1,
            _ => 3,
        };
        let r = match self.rx.len() {
            0 => 0,
            1 => 1,
            _ => 3,
        };
        x | (r << 2)
    }

    fn start(&mut self, ctx: &mut DeviceCtx<'_>) {
        let addr = (self.mstraddr & 0x7f) as u8;
        let read = self.mstrctl & MDIR != 0;
        let repeated = self.held == Some(addr);
        self.held = None;
        self.transactions += 1;
        ctx.log_fmt(format_args!(
            "twi start {addr:02x} {} dcnt {}",
            if read { "read" } else { "write" },
            self.dcnt()
        ));
        let now = ctx.now_ns();
        let ack = match self.devices.get_mut(&addr) {
            Some(d) => {
                d.at(now);
                d.start(read, repeated)
            }
            None => false,
        };
        if !ack {
            self.naks += 1;
            ctx.log_fmt(format_args!("twi nak {addr:02x}"));
            self.mstrstat |= ANAK;
            self.mstrstat &= !(MPROG | BUSBUSY);
            self.mstrctl &= !MEN;
            self.istat |= MERR;
            self.irq(ctx);
            return;
        }
        self.mstrstat |= MPROG | BUSBUSY;
        self.xfer = Some(Xfer {
            addr,
            read,
            bytes: 0,
            addressed: true,
        });
        let ns = self.byte_ns();
        self.pending = Some(ctx.schedule(ns, TOKEN_BYTE));
    }

    fn finish(&mut self, ctx: &mut DeviceCtx<'_>, error: Option<u16>) {
        let Some(x) = self.xfer.take() else {
            return;
        };
        let rstart = self.mstrctl & RSTART != 0 && error.is_none();
        if rstart {
            self.held = Some(x.addr);
        } else if let Some(d) = self.devices.get_mut(&x.addr) {
            d.at(ctx.now_ns());
            d.stop();
        }
        self.tell_irq(ctx, x.addr);
        self.mstrstat &= !MPROG;
        if !rstart {
            self.mstrstat &= !BUSBUSY;
        }
        self.mstrctl &= !MEN;
        match error {
            Some(bits) => {
                self.mstrstat |= bits;
                self.istat |= MERR;
            }
            None => self.istat |= MCOMP,
        }
        ctx.log_fmt(format_args!(
            "twi {} {:02x} {} bytes",
            if error.is_some() { "error" } else { "done" },
            x.addr,
            x.bytes
        ));
        self.irq(ctx);
    }

    fn byte(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.pending = None;
        let Some(mut x) = self.xfer else {
            return;
        };
        let dcnt = self.dcnt();
        let unlimited = dcnt == 0xff;
        if !x.read {
            let Some(b) = self.tx.pop_front() else {
                if unlimited && self.mstrctl & STOP != 0 {
                    self.finish(ctx, None);
                } else {
                    // the FIFO is empty: the bus waits for the driver (TXSERV stays up)
                    self.istat |= TXSERV;
                    let ns = self.byte_ns();
                    self.pending = Some(ctx.schedule(ns, TOKEN_BYTE));
                    self.irq(ctx);
                }
                return;
            };
            let ack = self
                .devices
                .get_mut(&x.addr)
                .map(|d| d.write(b))
                .unwrap_or(false);
            x.bytes += 1;
            self.xfer = Some(x);
            // HRM Table 26-14: a NAK'ed byte counts as sent
            let counted_out = self.count_byte();
            if !ack {
                self.finish(ctx, Some(DNAK));
                return;
            }
            let done = counted_out || (unlimited && self.mstrctl & STOP != 0 && self.tx.is_empty());
            if done {
                self.finish(ctx, None);
                return;
            }
            self.istat |= TXSERV;
        } else {
            if self.rx.len() >= 2 {
                let ns = self.byte_ns();
                self.pending = Some(ctx.schedule(ns, TOKEN_BYTE));
                self.istat |= RXSERV;
                self.irq(ctx);
                return;
            }
            let b = self
                .devices
                .get_mut(&x.addr)
                .map(|d| d.read())
                .unwrap_or(0xff);
            self.rx.push_back(b);
            x.bytes += 1;
            self.xfer = Some(x);
            self.istat |= RXSERV;
            let done = self.count_byte() || (unlimited && self.mstrctl & STOP != 0);
            if done {
                self.finish(ctx, None);
                return;
            }
        }
        let ns = self.byte_ns();
        self.pending = Some(ctx.schedule(ns, TOKEN_BYTE));
        self.irq(ctx);
    }
}

impl Device for Twi {
    fn name(&self) -> &str {
        "twi0"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(TWI0_BASE, 0x100)]
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        let v = match addr - TWI0_BASE {
            CLKDIV => self.clkdiv,
            CTL => self.ctl,
            MSTRCTL => self.mstrctl,
            MSTRSTAT => self.mstrstat,
            MSTRADDR => self.mstraddr,
            ISTAT => self.istat,
            IMSK => self.imsk,
            FIFOSTAT => self.fifostat(),
            RXDATA8 => u16::from(self.rx.pop_front().unwrap_or(0)),
            RXDATA16 => {
                let lo = u16::from(self.rx.pop_front().unwrap_or(0));
                let hi = u16::from(self.rx.pop_front().unwrap_or(0));
                lo | (hi << 8)
            }
            _ => return MmrRead::Backing,
        };
        MmrRead::Value(u64::from(v))
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width, value: u64) -> MmrWrite {
        let v = value as u16;
        match addr - TWI0_BASE {
            CLKDIV => self.clkdiv = v,
            CTL => {
                self.ctl = v;
                if v & 0x80 == 0 {
                    // TWIEN off: a transfer in flight is abandoned
                    if let Some(h) = self.pending.take() {
                        ctx.cancel(h);
                    }
                    self.xfer = None;
                    self.mstrstat &= !(MPROG | BUSBUSY);
                }
            }
            MSTRCTL => {
                let was = self.mstrctl;
                self.mstrctl = v;
                if v & MEN != 0 && was & MEN == 0 && self.xfer.is_none() && self.ctl & 0x80 != 0 {
                    self.start(ctx);
                }
            }
            MSTRSTAT => self.mstrstat &= !(v & 0x3e),
            MSTRADDR => self.mstraddr = v,
            ISTAT => {
                self.istat &= !v;
                // a level that persists: TXSERV while the FIFO has room during a write
                self.irq(ctx);
            }
            IMSK => {
                self.imsk = v;
                self.irq(ctx);
            }
            FIFOCTL => {
                if v & 1 != 0 {
                    self.tx.clear();
                }
                if v & 2 != 0 {
                    self.rx.clear();
                }
                return MmrWrite::Backing;
            }
            TXDATA8 => {
                if self.tx.len() < 2 {
                    self.tx.push_back(v as u8);
                }
            }
            TXDATA16 => {
                for b in [v as u8, (v >> 8) as u8] {
                    if self.tx.len() < 2 {
                        self.tx.push_back(b);
                    }
                }
            }
            _ => return MmrWrite::Backing,
        }
        MmrWrite::Handled
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        if token == TOKEN_BYTE {
            self.byte(ctx);
        }
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        if from == self.sec && token == u64::from(SID) {
            self.irq(ctx);
            return;
        }
        // the amplifier's enable (an undriven one reads low, as the GPIO model has it)
        for k in 0..self.wires.len() {
            let w = self.wires[k];
            let Some((port, pin)) = w.enable.filter(|_| w.gpio == from) else {
                continue;
            };
            if let Some(p) = decode_pin_token(token).filter(|p| p.port == port) {
                if let Some(d) = self.devices.get_mut(&w.addr) {
                    d.enable(p.value >> pin & 1 != 0);
                }
                self.tell_irq(ctx, w.addr);
            }
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"TWI1")?;
        for v in [
            self.clkdiv,
            self.ctl,
            self.mstrctl,
            self.mstrstat,
            self.mstraddr,
            self.istat,
            self.imsk,
        ] {
            w.put_u16(v)?;
        }
        for q in [&self.tx, &self.rx] {
            let v: Vec<u8> = q.iter().copied().collect();
            w.put_bytes(&v)?;
        }
        w.put_u8(u8::from(self.xfer.is_some()))?;
        if let Some(x) = &self.xfer {
            w.put_u8(x.addr)?;
            w.put_u8(u8::from(x.read))?;
            w.put_u16(x.bytes)?;
            w.put_u8(u8::from(x.addressed))?;
        }
        w.put_u8(self.held.unwrap_or(0xff))?;
        w.put_u8(u8::from(self.pending.is_some()))?;
        if let Some(h) = &self.pending {
            h.write_to(w)?;
        }
        w.put_u64(self.transactions)?;
        w.put_u64(self.naks)?;
        w.put_u8(self.devices.len() as u8)?;
        for (&a, d) in &self.devices {
            w.put_u8(a)?;
            let mut buf = Vec::new();
            d.snapshot(&mut buf)?;
            w.put_bytes(&buf)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"TWI1", "twi")?;
        self.clkdiv = r.get_u16()?;
        self.ctl = r.get_u16()?;
        self.mstrctl = r.get_u16()?;
        self.mstrstat = r.get_u16()?;
        self.mstraddr = r.get_u16()?;
        self.istat = r.get_u16()?;
        self.imsk = r.get_u16()?;
        self.tx = r.get_bytes(16)?.into();
        self.rx = r.get_bytes(16)?.into();
        self.xfer = if r.get_u8()? != 0 {
            let addr = r.get_u8()?;
            let read = r.get_u8()? != 0;
            let bytes = r.get_u16()?;
            let addressed = r.get_u8()? != 0;
            Some(Xfer {
                addr,
                read,
                bytes,
                addressed,
            })
        } else {
            None
        };
        self.held = match r.get_u8()? {
            0xff => None,
            a => Some(a),
        };
        self.pending = if r.get_u8()? != 0 {
            Some(EventHandle::read_from(r)?)
        } else {
            None
        };
        self.transactions = r.get_u64()?;
        self.naks = r.get_u64()?;
        let n = r.get_u8()?;
        for _ in 0..n {
            let a = r.get_u8()?;
            let buf = r.get_bytes(1 << 20)?;
            match self.devices.get_mut(&a) {
                Some(d) => d.restore(&mut buf.as_slice())?,
                None => return Err(cpu_api::snap::invalid(format!("twi: no device at {a:02x}"))),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec::{self, Sec, SCTL_SEN_IEN};
    use crate::sport::CodecPort;
    use crate::testutil::*;
    use cpu_api::Bus;

    #[test]
    fn strict_codec_reset_naks_until_booted_and_stops_the_clocks() {
        let port = CodecPort::new();
        port.borrow_mut().boot_ns = Some(5_000_000);
        port.borrow_mut().clocks_strict = true;
        let mut c = Codec::new(port.clone());
        let w = |c: &mut Codec, reg: u32, v: u16| {
            assert!(c.start(false, false));
            for b in reg.to_be_bytes().into_iter().chain(v.to_be_bytes()) {
                c.write(b);
            }
            c.stop();
        };
        c.at(1_000);
        for (reg, v) in [(0x171, 1), (0x101, 0x40), (0x500, 0x20), (0x502, 2)] {
            w(&mut c, reg, v);
        }
        assert!(port.borrow().clocks_run());
        w(&mut c, 0, 1);
        assert!(!port.borrow().clocks_run(), "a reset stops the clocks");
        assert_eq!(port.borrow().regs.get(&0x1880), Some(&0));
        c.at(1_000 + 4_999_999);
        assert!(!c.start(false, false), "NAKed while it boots");
        c.at(1_000 + 5_000_000);
        assert!(c.start(false, false));
        c.stop();
        assert_eq!(port.borrow().regs.get(&0x1880), Some(&0x80));
    }

    /// A snapshot taken while the codec boots keeps the end of the boot: restored into a fresh
    /// codec it NAKs until then and then sets its flags. Without the key the bytes are as before.
    #[test]
    fn a_snapshot_of_a_booting_codec_boots_on() {
        let port = CodecPort::new();
        port.borrow_mut().boot_ns = Some(5_000);
        let mut c = Codec::new(port.clone());
        c.at(1_000);
        assert!(c.start(false, false));
        for b in [0, 0, 0, 0, 0, 1] {
            c.write(b);
        }
        c.at(2_000); // the reset is written at the stop
        c.stop();
        let mut bytes = Vec::new();
        c.snapshot(&mut bytes).unwrap();
        let mut d = Codec::new(port.clone());
        d.restore(&mut bytes.as_slice()).unwrap();
        port.borrow_mut().regs.insert(0x1880, 0);
        d.at(6_999);
        assert!(!d.start(false, false), "still booting");
        d.at(7_000);
        assert!(d.start(false, false));
        assert_eq!(port.borrow().regs.get(&0x1880), Some(&0x80));

        port.borrow_mut().boot_ns = None;
        let mut plain = Vec::new();
        c.snapshot(&mut plain).unwrap();
        assert_eq!(bytes.len(), plain.len() + 8);
    }

    /// The ADI driver's shape over the registers (described, not copied): `init_i2c`'s reset and
    /// enable, then one transaction at a time, serviced from `ISTAT` as its ISR does, until MCOMP
    /// or MERR.
    struct Driver;

    impl Driver {
        fn init(b: &mut bus::SystemBus) {
            // reset: IMSK, SLVCTL, MSTRCTL, MSTRSTAT, ISTAT; flush; CTL bits 7 and 9 off
            w16(b, IMSK, 0);
            w16(b, 0x08, 0);
            w16(b, MSTRCTL, 0);
            w16(b, MSTRSTAT, 0x3e);
            w16(b, ISTAT, 0xff);
            w16(b, FIFOCTL, 3);
            w16(b, FIFOCTL, 0);
            w16(b, CTL, 0);
            // enable: prescale 8, 400 kHz at 50 % duty, FAST, TWIEN, IMSK 0xf0
            w16(b, CTL, 8);
            w16(b, CLKDIV, 0x0d0c);
            w16(b, MSTRCTL, FAST);
            w16(b, CTL, 8 | 0x80);
            w16(b, IMSK, 0xf0);
        }

        /// A write of `data` then, if `read_n > 0`, a repeated-start read of that many bytes.
        fn transfer(
            b: &mut bus::SystemBus,
            addr: u8,
            data: &[u8],
            read_n: usize,
        ) -> Result<Vec<u8>, u16> {
            w16(b, MSTRADDR, u16::from(addr));
            let mut sent = 0;
            let mut got = Vec::new();
            let fill = |b: &mut bus::SystemBus, sent: &mut usize| {
                while *sent < data.len() && r16(b, FIFOSTAT) & 3 != 3 {
                    w16(b, TXDATA8, u16::from(data[*sent]));
                    *sent += 1;
                }
            };
            let mut reading = data.is_empty();
            if !reading {
                fill(b, &mut sent);
                let ctl =
                    (data.len() as u16) << 6 | FAST | MEN | if read_n > 0 { RSTART } else { STOP };
                w16(b, MSTRCTL, ctl);
            } else {
                w16(b, MSTRCTL, (read_n as u16) << 6 | FAST | MEN | MDIR | STOP);
            }
            for _ in 0..100_000 {
                let st = r16(b, ISTAT) & r16(b, IMSK);
                if st == 0 {
                    let due = b.timeline().peek_due().expect("a byte event");
                    run_events(b, due);
                    continue;
                }
                w16(b, ISTAT, st);
                if st & MERR != 0 {
                    let e = r16(b, MSTRSTAT);
                    w16(b, MSTRSTAT, e & 0x3e);
                    return Err(e);
                }
                if st & TXSERV != 0 {
                    fill(b, &mut sent);
                }
                if st & RXSERV != 0 {
                    while r16(b, FIFOSTAT) & 0xc != 0 {
                        got.push(r16(b, RXDATA8) as u8);
                    }
                }
                if st & MCOMP != 0 {
                    if !reading && read_n > 0 {
                        reading = true;
                        w16(b, MSTRCTL, (read_n as u16) << 6 | FAST | MEN | MDIR | STOP);
                        continue;
                    }
                    while r16(b, FIFOSTAT) & 0xc != 0 {
                        got.push(r16(b, RXDATA8) as u8);
                    }
                    return Ok(got);
                }
            }
            panic!("transfer never completed");
        }
    }

    fn w16(b: &mut bus::SystemBus, off: u32, v: u16) {
        b.write(TWI0_BASE + off, Width::B2, u64::from(v)).unwrap();
    }

    fn r16(b: &mut bus::SystemBus, off: u32) -> u16 {
        b.read(TWI0_BASE + off, Width::B2).unwrap() as u16
    }

    fn codec_write(b: &mut bus::SystemBus, reg: u32, v: u16) {
        let mut d = reg.to_be_bytes().to_vec();
        d.extend_from_slice(&v.to_be_bytes());
        Driver::transfer(b, ADDR_CODEC, &d, 0).unwrap();
    }

    fn codec_read(b: &mut bus::SystemBus, reg: u32) -> u16 {
        let r = Driver::transfer(b, ADDR_CODEC, &reg.to_be_bytes(), 2).unwrap();
        u16::from_be_bytes([r[0], r[1]])
    }

    fn class_d_write(b: &mut bus::SystemBus, reg: u16, v: u8) {
        let mut d = reg.to_be_bytes().to_vec();
        d.push(v);
        Driver::transfer(b, ADDR_CLASS_D, &d, 0).unwrap();
    }

    fn class_d_read(b: &mut bus::SystemBus, reg: u16) -> u8 {
        Driver::transfer(b, ADDR_CLASS_D, &reg.to_be_bytes(), 1).unwrap()[0]
    }

    fn cs_write(b: &mut bus::SystemBus, reg: u32, v: u8) {
        let d = [(reg >> 16) as u8, (reg >> 8) as u8, reg as u8, 0, v];
        Driver::transfer(b, ADDR_CS43131, &d, 0).unwrap();
    }

    fn cs_read(b: &mut bus::SystemBus, reg: u32) -> u8 {
        let d = [(reg >> 16) as u8, (reg >> 8) as u8, reg as u8, 0];
        Driver::transfer(b, ADDR_CS43131, &d, 1).unwrap()[0]
    }

    fn setup() -> (bus::SystemBus, Log, CodecPortHandle) {
        let (mut b, log) = bus();
        let mut s = Sec::new();
        s.add_retire_listener(SID, DeviceId(1));
        let sec = add(&mut b, s);
        let port = CodecPort::new();
        add(&mut b, Twi::with_opxy_devices(sec, port.clone()));
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * SID, SCTL_SEN_IEN);
        Driver::init(&mut b);
        (b, log, port)
    }

    /// `init_codec_power` and `init_codec`: the power-up status polls, the reset write, the
    /// id read, the first configuration writes, and a read-back.
    #[test]
    fn codec_init_sequence() {
        let (mut b, log, port) = setup();
        let _ = model_lines(&log);
        assert_eq!(codec_read(&mut b, 0x1880) & 0x80, 0x80);
        assert_eq!(codec_read(&mut b, 0x1980) & 0x80, 0x80);
        codec_write(&mut b, 0x0000, 0x0001);
        assert_eq!(codec_read(&mut b, 0x0000), CODEC_ID as u16);
        codec_write(&mut b, 0x1800, 0x0001);
        codec_write(&mut b, 0x1806, 0x0003);
        codec_write(&mut b, 0x1805, 0x0100);
        assert_eq!(codec_read(&mut b, 0x1805), 0x0100);
        assert_eq!(port.borrow().regs.get(&0x1806), Some(&3));
        let lines = model_lines(&log);
        assert!(lines.iter().any(|l| l == "twi start 1a write dcnt 4"));
        assert!(lines.iter().any(|l| l == "twi start 1a read dcnt 2"));
        assert!(lines.iter().any(|l| l == "twi done 1a 6 bytes"));
        assert!(lines.iter().any(|l| l == "sec raise 3e"));
        // the 32-bit variant
        Driver::transfer(&mut b, ADDR_CODEC, &[0, 0, 0x20, 0x10, 1, 2, 3, 4], 0).unwrap();
        assert_eq!(port.borrow().regs.get(&0x2010), Some(&0x0102_0304));
    }

    /// `init_amp_start`: the id poll, the reset, the enable-off writes, a few of the bulk
    /// table's shape, the enables on, the read-back of the global enable, the status
    /// registers.
    #[test]
    fn class_d_init_sequence() {
        let (mut b, _log, _port) = setup();
        let mut id = 0;
        for _ in 0..3 {
            id = class_d_read(&mut b, 0x24ff);
            if (0x41..=0x43).contains(&id) {
                break;
            }
        }
        assert!((0x41..=0x43).contains(&id));
        class_d_write(&mut b, 0x2000, 0x01);
        class_d_write(&mut b, 0x23ff, 0x00);
        class_d_write(&mut b, 0x203a, 0x80);
        class_d_write(&mut b, 0x23e1, 0x00);
        for reg in (0x200bu16..0x2306).step_by(97) {
            class_d_write(&mut b, reg, 0x5a);
        }
        for (reg, v) in [
            (0x2011u16, 0u8),
            (0x2024, 0xe1),
            (0x2026, 0x88),
            (0x201d, 0),
            (0x2012, 0x6f),
            (0x2014, 0),
            (0x2027, 7),
            (0x2043, 0x3e),
            (0x2077, 0x84),
            (0x23ba, 0xa0),
        ] {
            class_d_write(&mut b, reg, v);
        }
        let v = class_d_read(&mut b, 0x23e0);
        class_d_write(&mut b, 0x23e0, v | 0x63);
        assert_eq!(class_d_read(&mut b, 0x23e0), 0x63);
        class_d_write(&mut b, 0x23e1, 1);
        class_d_write(&mut b, 0x203a, 0x81);
        class_d_write(&mut b, 0x23ff, 1);
        assert_eq!(class_d_read(&mut b, 0x23ff) & 1, 1);
        for reg in [0x2005u16, 0x2006, 0x2007] {
            assert_eq!(class_d_read(&mut b, reg), 0);
        }
        assert_eq!(class_d_read(&mut b, 0x2024), 0xe1);
    }

    /// The amplifier's interrupt line as a unit's slave read it: the enable alone leaves it low,
    /// `0x2011` = 5 raises it, a status asserts it, the enable low resets the registers and the line,
    /// and so does the software reset. The PINT serves the low level only.
    #[test]
    fn the_class_d_interrupt_line_follows_its_registers() {
        use crate::{gpio, pint};
        let (mut b, log) = bus();
        let mut s = Sec::new();
        s.add_retire_listener(SID, DeviceId(3));
        let sec = add(&mut b, s);
        let mut g = Gpio::new([0; 3]);
        let label = g.add_label("class-d irq");
        g.set_pint(DeviceId(2));
        let (port, pin) = CLASS_D_ENABLE_PIN;
        g.add_pin_listener(port, 1 << pin, DeviceId(3));
        let gpio_id = add(&mut b, g);
        add(&mut b, pint::Pint::with_pint2(sec));
        let mut t = Twi::with_opxy_devices(sec, CodecPort::new());
        t.wire_class_d(gpio_id, label);
        assert_eq!(add(&mut b, t), DeviceId(3));
        b.reset_devices();
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * SID, SCTL_SEN_IEN);
        Driver::init(&mut b);
        let pa = |off| gpio::reg(gpio::PORT_A, off);
        w32(&mut b, pa(gpio::INEN_SET), 1 << 15);
        let line = |b: &mut bus::SystemBus| r32(b, pa(gpio::DATA)) >> 15 & 1;
        assert_eq!(line(&mut b), 0, "the enable undriven");
        w32(&mut b, pa(gpio::DIR_SET), 1 << 11);
        // held in reset: a write does not reach the registers
        class_d_write(&mut b, CLASS_D_IRQ_CTL, 5);
        assert_eq!(line(&mut b), 0);
        w32(&mut b, pa(gpio::DATA_SET), 1 << 11);
        assert_eq!(line(&mut b), 0, "the enable alone");
        assert_eq!(class_d_read(&mut b, 0x24ff), 0x42);
        assert_eq!(class_d_read(&mut b, CLASS_D_IRQ_CTL), 1);
        class_d_write(&mut b, CLASS_D_IRQ_CTL, 5);
        assert_eq!(line(&mut b), 1);
        assert_eq!(class_d_read(&mut b, CLASS_D_IRQ_CTL), 5);
        // the pointer is not kept over a stop
        class_d_write(&mut b, 0x2024, 0xe1);
        Driver::transfer(&mut b, ADDR_CLASS_D, &[0x20, 0x24], 0).unwrap();
        assert_eq!(Driver::transfer(&mut b, ADDR_CLASS_D, &[], 1).unwrap(), [0]);
        // active low, by level: nothing latches at rest, a status does
        w32(&mut b, pint::reg(2, pint::INV_SET), 1 << 15);
        w32(&mut b, pint::reg(2, pint::LATCH), 0xffff_ffff);
        let latch = |b: &mut _| r32(b, pint::reg(2, pint::LATCH)) >> 15 & 1;
        assert_eq!(latch(&mut b), 0);
        class_d_write(&mut b, 0x2005, 1);
        assert_eq!((line(&mut b), latch(&mut b)), (0, 1));
        class_d_write(&mut b, 0x2005, 0);
        assert_eq!(line(&mut b), 1);
        // the software reset
        class_d_write(&mut b, 0x2000, 1);
        assert_eq!(line(&mut b), 0);
        assert_eq!(class_d_read(&mut b, 0x2024), 0);
        class_d_write(&mut b, CLASS_D_IRQ_CTL, 5);
        assert_eq!(line(&mut b), 1);
        // the enable low, and high again
        w32(&mut b, pa(gpio::DATA_CLR), 1 << 11);
        assert_eq!(line(&mut b), 0);
        w32(&mut b, pa(gpio::DATA_SET), 1 << 11);
        assert_eq!(line(&mut b), 0);
        assert_eq!(class_d_read(&mut b, CLASS_D_IRQ_CTL), 1);
        let lines = model_lines(&log);
        let moved: Vec<_> = lines.iter().filter(|l| l.contains("class-d")).collect();
        assert_eq!(moved.len(), 6, "{moved:?}");
    }

    /// The wired amplifier's snapshot has the enable's level after the unwired one's bytes, and
    /// takes a snapshot without it: enabled if the OS had set the interrupt control up.
    #[test]
    fn a_class_d_snapshot_from_before_the_lines_loads() {
        let bytes = |d: &ClassD| {
            let mut v = Vec::new();
            d.snapshot(&mut v).unwrap();
            v
        };
        let write = |d: &mut ClassD, reg: u16, v: u8| {
            d.start(false, false);
            for b in reg.to_be_bytes().into_iter().chain([v]) {
                d.write(b);
            }
            d.stop();
        };
        let mut d = ClassD::wired();
        d.enable(true);
        write(&mut d, CLASS_D_IRQ_CTL, 5);
        let mut e = ClassD::wired();
        e.restore(&mut bytes(&d).as_slice()).unwrap();
        assert_eq!((e.enabled, e.irq_line()), (Some(true), Some(true)));
        assert_eq!(bytes(&e), bytes(&d));

        let mut old = ClassD::new();
        assert_eq!(old.irq_line(), None);
        e.restore(&mut bytes(&old).as_slice()).unwrap();
        assert_eq!((e.enabled, e.irq_line()), (Some(false), Some(false)));
        write(&mut old, CLASS_D_IRQ_CTL, 5);
        e.restore(&mut bytes(&old).as_slice()).unwrap();
        assert_eq!((e.enabled, e.irq_line()), (Some(true), Some(true)));
    }

    /// `cs43131.cpp`: the status read, the poll, the writes.
    #[test]
    fn cs43131_sequence() {
        let (mut b, _log, _port) = setup();
        let _ = cs_read(&mut b, 0x0e_0000);
        assert_eq!(cs_read(&mut b, 0x0f_0003) & 2, 2);
        cs_write(&mut b, 0x0f_0013, 0xff);
        cs_write(&mut b, 0x02_0000, 0xae);
        cs_write(&mut b, 0x09_0002, 12);
        cs_write(&mut b, 0x09_0001, 12);
        assert_eq!(cs_read(&mut b, 0x02_0000), 0xae);
        assert_eq!(cs_read(&mut b, 0x09_0001), 12);
    }

    /// The CV supply regulator and the CV DAC, and an absent device's NAK.
    #[test]
    fn cv_devices_and_absent_device() {
        let (mut b, log, _port) = setup();
        let _ = model_lines(&log);
        let v = Driver::transfer(&mut b, ADDR_CV_SUPPLY, &[0], 4).unwrap();
        assert_eq!(v, [0, 0, 0, 0]);
        Driver::transfer(&mut b, ADDR_CV_SUPPLY, &[0, 1, 2, 3, 4], 0).unwrap();
        let v = Driver::transfer(&mut b, ADDR_CV_SUPPLY, &[0], 4).unwrap();
        assert_eq!(v, [1, 2, 3, 4]);
        Driver::transfer(
            &mut b,
            ADDR_CV_DAC,
            &[0x30, (0x1234u16 << 2 >> 8) as u8, (0x1234u16 << 2) as u8],
            0,
        )
        .unwrap();
        let e = Driver::transfer(&mut b, 0x50, &[1, 2], 0).unwrap_err();
        assert_eq!(e & ANAK, ANAK);
        let lines = model_lines(&log);
        assert!(lines.iter().any(|l| l == "twi nak 50"));
        assert!(lines.iter().any(|l| l == "twi done 48 3 bytes"));
    }

    #[test]
    fn byte_timing_follows_clkdiv() {
        let (mut b, _log, _port) = setup();
        let t = b.timeline().now();
        w16(&mut b, MSTRADDR, u16::from(ADDR_CV_DAC));
        w16(&mut b, TXDATA8, 1);
        w16(&mut b, MSTRCTL, 1 << 6 | MEN | STOP);
        // 9 bits × 25 periods of SCLK0 / 8 = 18 µs per byte
        assert_eq!(b.timeline().peek_due(), Some(t + 18_000));
    }

    /// Runs the next pending event (one byte time).
    fn step(b: &mut bus::SystemBus) {
        let due = b.timeline().peek_due().expect("a byte is due");
        run_events(b, due);
    }

    /// Starts a master write of `dcnt` to the CV supply with `first` in the transmit FIFO.
    fn start_write(b: &mut bus::SystemBus, dcnt: u16, first: &[u8]) {
        w16(b, MSTRADDR, u16::from(ADDR_CV_SUPPLY));
        for &x in first {
            w16(b, TXDATA8, u16::from(x));
        }
        w16(b, MSTRCTL, (dcnt << 6) | MEN);
    }

    /// HRM Table 26-14 (p. 1116): `DCNT` decrements as each byte is transferred; at 0 the
    /// transfer ends and `EN` clears itself.
    #[test]
    fn dcnt_counts_down_as_bytes_transfer() {
        let (mut b, log, _port) = setup();
        start_write(&mut b, 3, &[0x01, 0xaa]);
        step(&mut b);
        assert_eq!((r16(&mut b, MSTRCTL) >> 6) & 0xff, 2);
        step(&mut b);
        assert_eq!((r16(&mut b, MSTRCTL) >> 6) & 0xff, 1);
        w16(&mut b, TXDATA8, 0xbb);
        step(&mut b);
        assert_eq!(r16(&mut b, MSTRCTL) & (0xff << 6 | MEN), 0);
        assert!(model_lines(&log).iter().any(|l| l == "twi done 3e 3 bytes"));
    }

    /// The driver starts long transfers with `DCNT` `0xff` and writes the remaining count as it
    /// drops (the routine at `0x8fed7ee4`): the count written is what is left, not a total (Table
    /// 26-14).
    #[test]
    fn dcnt_rewritten_mid_transfer_counts_the_remaining_bytes() {
        let (mut b, log, _port) = setup();
        start_write(&mut b, 0xff, &[0x01, 0xaa]);
        step(&mut b);
        step(&mut b);
        w16(&mut b, MSTRCTL, (2 << 6) | MEN);
        w16(&mut b, TXDATA8, 0xbb);
        w16(&mut b, TXDATA8, 0xcc);
        step(&mut b);
        step(&mut b);
        assert!(
            model_lines(&log).iter().any(|l| l == "twi done 3e 4 bytes"),
            "two bytes after the rewrite"
        );
    }
}
