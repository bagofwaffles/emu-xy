//! The OP-1 Field's FM radio chip, on I2C at `0x11`: a receiver and transmitter that takes one
//! command per write and answers each read with a status byte and the last command's response, as
//! the Si47xx family's programming guide (Skyworks AN332) describes it.
//!
//! What is modelled: every command is accepted at once (status bit 7, clear to send); properties
//! keep what they are set to; a tune or a seek completes at once, raising the seek/tune-complete
//! bit (status bit 0), and the tune-status commands report the frequency and, with their
//! acknowledge bit set, clear it. The interrupt output is low while a condition whose enable is
//! set in the interrupt property is pending, otherwise high.
//!
//! Not modelled: radio reception (the signal strength and noise figures read 0, no station is
//! valid, and a seek ends where it started), the received audio, RDS, and the time a real tune
//! takes.

use crate::twi::I2cDevice;
use cpu_api::snap::{SnapRead, SnapWrite};
use std::collections::BTreeMap;
use std::io::{Read, Write};

/// The chip's address.
pub const ADDR_FM: u8 = 0x11;
/// Its interrupt output, an input of the CPU: (port, pin).
pub const FM_IRQ_PIN: (u8, u8) = (crate::gpio::PORT_A, 2);

/// Status bits.
pub const CTS: u8 = 1 << 7;
pub const STC: u8 = 1;
/// The interrupt enables' property: bit 0 enables the seek/tune-complete interrupt.
pub const PROP_GPO_IEN: u16 = 0x0001;

/// Commands.
pub const POWER_UP: u8 = 0x01;
pub const GET_REV: u8 = 0x10;
pub const POWER_DOWN: u8 = 0x11;
pub const SET_PROPERTY: u8 = 0x12;
pub const GET_PROPERTY: u8 = 0x13;
pub const FM_TUNE_FREQ: u8 = 0x20;
pub const FM_SEEK_START: u8 = 0x21;
pub const FM_TUNE_STATUS: u8 = 0x22;
pub const TX_TUNE_FREQ: u8 = 0x30;
pub const TX_TUNE_POWER: u8 = 0x31;
pub const TX_TUNE_MEASURE: u8 = 0x32;
pub const TX_TUNE_STATUS: u8 = 0x33;

/// The radio.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FmRadio {
    /// The command being written.
    buf: Vec<u8>,
    /// The last command's response after the status byte, and the next byte of it to read (0: the
    /// status).
    response: Vec<u8>,
    at: usize,
    props: BTreeMap<u16, u16>,
    powered: bool,
    /// The tuned frequency, 10 kHz units.
    freq: u16,
    /// The transmit power and antenna capacitor as set.
    power: [u8; 2],
    stc: bool,
}

impl FmRadio {
    /// Powered down.
    pub fn new() -> FmRadio {
        FmRadio::default()
    }

    /// The tuned frequency, 10 kHz units (0 before a tune).
    pub fn frequency(&self) -> u16 {
        self.freq
    }

    /// A property as set.
    pub fn property(&self, prop: u16) -> u16 {
        self.props.get(&prop).copied().unwrap_or(0)
    }

    fn status(&self) -> u8 {
        CTS | if self.stc { STC } else { 0 }
    }

    fn command(&mut self) {
        let c = std::mem::take(&mut self.buf);
        let Some(&op) = c.first() else {
            return;
        };
        let arg = |i: usize| c.get(i).copied().unwrap_or(0);
        let word = |i: usize| u16::from_be_bytes([arg(i), arg(i + 1)]);
        self.response.clear();
        match op {
            POWER_UP => {
                self.powered = true;
                self.props.clear();
                self.stc = false;
            }
            POWER_DOWN => {
                self.powered = false;
                self.stc = false;
            }
            GET_REV => self.response = vec![0; 8],
            SET_PROPERTY => {
                self.props.insert(word(2), word(4));
            }
            GET_PROPERTY => {
                let v = self.property(word(2)).to_be_bytes();
                self.response = vec![0, v[0], v[1]];
            }
            FM_TUNE_FREQ | TX_TUNE_FREQ | TX_TUNE_MEASURE => {
                self.freq = word(2);
                self.stc = true;
            }
            FM_SEEK_START => self.stc = true,
            TX_TUNE_POWER => {
                self.power = [arg(3), arg(4)];
                self.stc = true;
            }
            FM_TUNE_STATUS | TX_TUNE_STATUS => {
                let f = self.freq.to_be_bytes();
                self.response = if op == FM_TUNE_STATUS {
                    vec![0, f[0], f[1], 0, 0, 0, 0]
                } else {
                    vec![0, f[0], f[1], 0, self.power[0], self.power[1], 0]
                };
                if arg(1) & 1 != 0 {
                    self.stc = false;
                }
            }
            _ => {}
        }
    }
}

impl I2cDevice for FmRadio {
    fn start(&mut self, _read: bool, _repeated: bool) -> bool {
        self.command();
        self.at = 0;
        true
    }
    fn write(&mut self, byte: u8) -> bool {
        self.buf.push(byte);
        true
    }
    fn read(&mut self) -> u8 {
        let at = self.at;
        self.at += 1;
        match at {
            0 => self.status(),
            n => self.response.get(n - 1).copied().unwrap_or(0),
        }
    }
    fn stop(&mut self) {
        self.command();
    }
    fn irq_line(&self) -> Option<bool> {
        Some(!(self.stc && self.property(PROP_GPO_IEN) & u16::from(STC) != 0))
    }
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_bytes(&self.buf)?;
        w.put_bytes(&self.response)?;
        w.put_u32(self.at as u32)?;
        w.put_u32(self.props.len() as u32)?;
        for (&k, &v) in &self.props {
            w.put_u16(k)?;
            w.put_u16(v)?;
        }
        w.put_u8(u8::from(self.powered))?;
        w.put_u16(self.freq)?;
        w.put_u8(self.power[0])?;
        w.put_u8(self.power[1])?;
        w.put_u8(u8::from(self.stc))
    }
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.buf = r.get_bytes(1 << 16)?;
        self.response = r.get_bytes(1 << 16)?;
        self.at = r.get_u32()? as usize;
        let n = r.get_u32()?;
        self.props.clear();
        for _ in 0..n {
            let k = r.get_u16()?;
            let v = r.get_u16()?;
            self.props.insert(k, v);
        }
        self.powered = r.get_u8()? != 0;
        self.freq = r.get_u16()?;
        self.power = [r.get_u8()?, r.get_u8()?];
        self.stc = r.get_u8()? != 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(d: &mut FmRadio, bytes: &[u8]) {
        assert!(d.start(false, false));
        for &b in bytes {
            assert!(d.write(b));
        }
        d.stop();
    }

    fn answer(d: &mut FmRadio, n: usize) -> Vec<u8> {
        assert!(d.start(true, false));
        let v = (0..n).map(|_| d.read()).collect();
        d.stop();
        v
    }

    #[test]
    fn a_tune_completes_and_its_status_acknowledges_the_interrupt() {
        let mut d = FmRadio::new();
        send(&mut d, &[POWER_UP, 0x90, 0x05]);
        assert_eq!(answer(&mut d, 1), [CTS]);
        send(&mut d, &[SET_PROPERTY, 0, 0, 1, 0, 1]);
        assert_eq!(d.property(PROP_GPO_IEN), 1);
        assert_eq!(d.irq_line(), Some(true));
        // 98.10 MHz
        send(&mut d, &[FM_TUNE_FREQ, 0, 0x26, 0x52, 0]);
        assert_eq!(d.irq_line(), Some(false));
        assert_eq!(answer(&mut d, 1), [CTS | STC]);
        send(&mut d, &[FM_TUNE_STATUS, 1]);
        assert_eq!(answer(&mut d, 4), [CTS, 0, 0x26, 0x52]);
        assert_eq!(d.irq_line(), Some(true));
        assert_eq!(d.frequency(), 9810);
    }

    #[test]
    fn the_state_goes_through_a_snapshot() {
        let mut d = FmRadio::new();
        send(&mut d, &[SET_PROPERTY, 0, 0, 1, 0, 1]);
        send(&mut d, &[TX_TUNE_FREQ, 0, 0x26, 0x52]);
        send(&mut d, &[GET_PROPERTY, 0, 0, 1]);
        let mut v = Vec::new();
        d.snapshot(&mut v).unwrap();
        let mut e = FmRadio::new();
        e.restore(&mut v.as_slice()).unwrap();
        assert_eq!(d, e);
    }
}
