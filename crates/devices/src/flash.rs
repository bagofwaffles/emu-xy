//! The SPI NOR flash on SPI2: the boot flash's command set over a user-supplied image, with a
//! per-run overlay so the image file is never modified.
//!
//! The command set is the industry-standard SPI NOR one (JEDEC-compatible 25-series parts;
//! the OP-XY's part answers RDID with a Winbond W25Q-class id, `// observed:` the reference boot
//! emulator's default `flash_id` ef 40 14): READ `03` (24-bit address, data until deselect), FAST
//! READ `0b` (one dummy byte), RDSR `05` (status: bit 1 WEL; never busy), RDID `9f` (three id
//! bytes), WREN `06` / WRDI `04` (the write-enable latch), PP `02` (page program: 256-byte page,
//! the address wraps inside the page, bits can only be cleared), SE `20` (4 KB sector erase,
//! applied at deselect). Any other command answers `ff`.
//!
//! Behaviour, ported from the reference's source, lines 444–492 (`flashRd`, `flashByte`,
//! `flashEnd`): the flash sees bytes only while selected; the first byte of a selection is the
//! command; the model lines at deselect are `flash erase <sector>`, `flash program <addr>+<n>` and
//! the summary `flash <cmd> n=<bytes>[ at <addr>]` (the start address for READ/FAST READ).
//! Addresses are 24-bit; reads past the image's end answer `ff` (erased).
//!
//! The image and the run's changes are kept in one store that a [`FlashView`] shares, so a board
//! can write the flash out as it stands after a run (`emu-xy run --out`'s `flash.bin`,
//! `docs/cli.md` "Outputs") without reaching into the device.

use cpu_api::snap::{SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::rc::Rc;

/// The sector an SE command erases.
pub const SECTOR: u32 = 0x1000;
/// The page PP wraps inside.
pub const PAGE: u32 = 0x100;
/// The 24-bit address mask.
pub const ADDR_MASK: u32 = 0xff_ffff;

/// The flash's contents: the image as loaded, and every byte programmed or erased since.
struct Store {
    image: Vec<u8>,
    overlay: BTreeMap<u32, u8>,
}

impl Store {
    fn read_byte(&self, a: u32) -> u8 {
        if let Some(&o) = self.overlay.get(&a) {
            return o;
        }
        self.image.get(a as usize).copied().unwrap_or(0xff)
    }
}

/// A shared view of a [`NorFlash`]'s contents ([`NorFlash::view`]); it follows the flash's
/// programs, erases and restores.
#[derive(Clone)]
pub struct FlashView(Rc<RefCell<Store>>);

impl FlashView {
    /// The image as a read sees it now: the loaded image, the image's length, with every
    /// program and erase the run made applied. Changes at addresses past the image's end are
    /// not in it ([`FlashView::changed_past_end`]).
    pub fn contents(&self) -> Vec<u8> {
        let s = self.0.borrow();
        let mut v = s.image.clone();
        for (&a, &b) in &s.overlay {
            if let Some(x) = v.get_mut(a as usize) {
                *x = b;
            }
        }
        v
    }

    /// Bytes programmed or erased since the image was loaded (a byte written back to its old
    /// value counts).
    pub fn changed_bytes(&self) -> usize {
        self.0.borrow().overlay.len()
    }

    /// Of those, the ones at addresses past the image's end.
    pub fn changed_past_end(&self) -> usize {
        let s = self.0.borrow();
        s.overlay.range(s.image.len() as u32..).count()
    }
    /// The image as loaded (without the run's programs and erases).
    pub fn image(&self) -> Vec<u8> {
        self.0.borrow().image.clone()
    }

    /// The run's programs and erases, by address. With [`FlashView::set_changes`], how a
    /// board carries the contents across a restore of the flash's power-on state (a reset,
    /// `docs/board.md` "Resets").
    pub fn changes(&self) -> BTreeMap<u32, u8> {
        self.0.borrow().overlay.clone()
    }

    /// Put back what [`FlashView::changes`] returned.
    pub fn set_changes(&self, changes: BTreeMap<u32, u8>) {
        self.0.borrow_mut().overlay = changes;
    }
}

/// The flash.
pub struct NorFlash {
    store: Rc<RefCell<Store>>,
    id: Vec<u8>,
    selected: bool,
    wel: bool,
    n: u32,
    cmd: u8,
    addr: u32,
}

impl NorFlash {
    /// A flash holding `image` (the file's bytes; a copy, never written back) answering RDID
    /// with `id`.
    pub fn new(image: Vec<u8>, id: Vec<u8>) -> NorFlash {
        NorFlash {
            store: Rc::new(RefCell::new(Store {
                image,
                overlay: BTreeMap::new(),
            })),
            id,
            selected: false,
            wel: false,
            n: 0,
            cmd: 0,
            addr: 0,
        }
    }

    /// The reference's default id (a W25Q80-class part).
    pub fn default_id() -> Vec<u8> {
        vec![0xef, 0x40, 0x14]
    }

    /// The byte at `addr` as a read returns it: the overlay, else the image, else erased.
    pub fn read_byte(&self, addr: u32) -> u8 {
        self.store.borrow().read_byte(addr & ADDR_MASK)
    }

    /// A view of the contents that stays valid after the flash is moved into its device.
    pub fn view(&self) -> FlashView {
        FlashView(self.store.clone())
    }

    /// Whether the chip select is active.
    pub fn selected(&self) -> bool {
        self.selected
    }

    /// Chip select asserted: a new command starts.
    pub fn select(&mut self) {
        self.selected = true;
        self.n = 0;
        self.cmd = 0;
    }

    /// Clock one byte through; the byte the flash drives back.
    pub fn transfer(&mut self, b: u8) -> u8 {
        if !self.selected {
            return 0xff;
        }
        let k = self.n;
        self.n = self.n.wrapping_add(1);
        if k == 0 {
            self.cmd = b;
            self.addr = 0;
            match b {
                0x06 => self.wel = true,
                0x04 => self.wel = false,
                _ => {}
            }
            return 0xff;
        }
        match self.cmd {
            0x05 => {
                if self.wel {
                    2
                } else {
                    0
                }
            }
            0x9f => {
                if k <= 3 {
                    self.id.get(k as usize - 1).copied().unwrap_or(0xff)
                } else {
                    0xff
                }
            }
            0x03 | 0x0b => {
                if k <= 3 {
                    self.addr = (self.addr << 8) | u32::from(b);
                    return 0xff;
                }
                if self.cmd == 0x0b && k == 4 {
                    return 0xff;
                }
                let r = self.read_byte(self.addr);
                self.addr = self.addr.wrapping_add(1);
                r
            }
            0x02 => {
                if k <= 3 {
                    self.addr = (self.addr << 8) | u32::from(b);
                    return 0xff;
                }
                if self.wel {
                    let a =
                        (self.addr & !(PAGE - 1)) | (self.addr.wrapping_add(k - 4) & (PAGE - 1));
                    let old = self.read_byte(a);
                    self.store
                        .borrow_mut()
                        .overlay
                        .insert(a & ADDR_MASK, old & b);
                }
                0xff
            }
            0x20 => {
                if k <= 3 {
                    self.addr = (self.addr << 8) | u32::from(b);
                }
                0xff
            }
            _ => 0xff,
        }
    }

    /// Chip select released: the command ends. Returns the model lines, in order.
    pub fn deselect(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.cmd == 0x20 && self.n >= 4 && self.wel {
            let s = self.addr & !(SECTOR - 1) & ADDR_MASK;
            let mut st = self.store.borrow_mut();
            for i in 0..SECTOR {
                st.overlay.insert(s + i, 0xff);
            }
            drop(st);
            lines.push(format!("flash erase {s:06x}"));
        }
        if (self.cmd == 0x02 || self.cmd == 0x20) && self.wel {
            self.wel = false;
        }
        if self.cmd == 0x02 && self.n > 4 {
            lines.push(format!("flash program {:06x}+{}", self.addr, self.n - 4));
        }
        let at = if self.cmd == 0x03 || self.cmd == 0x0b {
            let hdr = if self.cmd == 0x0b { 5 } else { 4 };
            let start = self.addr.wrapping_sub(self.n.saturating_sub(hdr));
            format!(" at {start:06x}")
        } else {
            String::new()
        };
        lines.push(format!("flash {:02x} n={}{at}", self.cmd, self.n));
        self.selected = false;
        lines
    }

    /// State that affects future behaviour (the image is configuration and is checksummed).
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"NOR1")?;
        let st = self.store.borrow();
        w.put_u64(crate::util::fnv1a(&st.image))?;
        w.put_u32(st.overlay.len() as u32)?;
        for (&a, &b) in &st.overlay {
            w.put_u32(a)?;
            w.put_u8(b)?;
        }
        w.put_u8(u8::from(self.selected))?;
        w.put_u8(u8::from(self.wel))?;
        w.put_u32(self.n)?;
        w.put_u8(self.cmd)?;
        w.put_u32(self.addr)
    }

    /// The inverse of [`NorFlash::snapshot`], into a flash built over the same image.
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"NOR1", "flash")?;
        let mut st = self.store.borrow_mut();
        if r.get_u64()? != crate::util::fnv1a(&st.image) {
            return Err(cpu_api::snap::invalid(
                "flash: image differs from the snapshot's",
            ));
        }
        let n = r.get_u32()?;
        st.overlay.clear();
        for _ in 0..n {
            let a = r.get_u32()?;
            let b = r.get_u8()?;
            st.overlay.insert(a, b);
        }
        drop(st);
        self.selected = r.get_u8()? != 0;
        self.wel = r.get_u8()? != 0;
        self.n = r.get_u32()?;
        self.cmd = r.get_u8()?;
        self.addr = r.get_u32()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        (0..0x3000u32).map(|i| (i & 0xff) as u8).collect()
    }

    fn cmd(f: &mut NorFlash, bytes: &[u8]) -> (Vec<u8>, Vec<String>) {
        f.select();
        let out = bytes.iter().map(|&b| f.transfer(b)).collect();
        (out, f.deselect())
    }

    #[test]
    fn read_rdsr_rdid_and_unselected() {
        let mut f = NorFlash::new(image(), NorFlash::default_id());
        assert_eq!(f.transfer(0x03), 0xff, "unselected: nothing listens");
        let (out, lines) = cmd(&mut f, &[0x03, 0x00, 0x10, 0x02, 0, 0, 0]);
        assert_eq!(out, [0xff, 0xff, 0xff, 0xff, 0x02, 0x03, 0x04]);
        assert_eq!(lines, ["flash 03 n=7 at 001002"]);
        let (out, lines) = cmd(&mut f, &[0x0b, 0x00, 0x10, 0x02, 0, 0, 0]);
        assert_eq!(out[4], 0xff, "the fast read's dummy byte");
        assert_eq!(out[5..], [0x02, 0x03]);
        assert_eq!(lines, ["flash 0b n=7 at 001002"]);
        let (out, lines) = cmd(&mut f, &[0x9f, 0, 0, 0, 0]);
        assert_eq!(out, [0xff, 0xef, 0x40, 0x14, 0xff]);
        assert_eq!(lines, ["flash 9f n=5"]);
        let (out, _) = cmd(&mut f, &[0x05, 0]);
        assert_eq!(out, [0xff, 0x00], "not write-enabled");
        let (_, lines) = cmd(&mut f, &[0x06]);
        assert_eq!(lines, ["flash 06 n=1"]);
        let (out, _) = cmd(&mut f, &[0x05, 0]);
        assert_eq!(out, [0xff, 0x02], "WEL");
        let (out, lines) = cmd(&mut f, &[0x90, 0, 0, 0, 0, 0]);
        assert_eq!(out, [0xff; 6]);
        assert_eq!(lines, ["flash 90 n=6"]);
        // past the image: erased
        let (out, _) = cmd(&mut f, &[0x03, 0x00, 0x30, 0x00, 0]);
        assert_eq!(out[4], 0xff);
    }

    #[test]
    fn program_and_erase_go_to_the_overlay_only() {
        let img = image();
        let mut f = NorFlash::new(img.clone(), NorFlash::default_id());
        // PP without WREN changes nothing
        let (_, lines) = cmd(&mut f, &[0x02, 0x00, 0x20, 0xfe, 0x00, 0x00]);
        assert_eq!(lines, ["flash program 0020fe+2", "flash 02 n=6"]);
        assert_eq!(f.read_byte(0x20fe), 0xfe);
        cmd(&mut f, &[0x06]);
        // bits only clear; the page wraps: 0x20fe, 0x20ff, then 0x2000
        let (_, lines) = cmd(&mut f, &[0x02, 0x00, 0x20, 0xfe, 0x0f, 0x00, 0xf0]);
        assert_eq!(lines, ["flash program 0020fe+3", "flash 02 n=7"]);
        assert_eq!(f.read_byte(0x20fe), 0xfe & 0x0f);
        assert_eq!(f.read_byte(0x20ff), 0x00);
        assert_eq!(f.read_byte(0x2000), 0x00);
        assert_eq!(f.read_byte(0x2100), 0x00, "untouched");
        let (out, _) = cmd(&mut f, &[0x05, 0]);
        assert_eq!(out[1], 0, "WEL cleared by the program");
        // SE needs WREN; it erases the 4 KB sector at deselect
        let (_, lines) = cmd(&mut f, &[0x20, 0x00, 0x20, 0x10]);
        assert_eq!(lines, ["flash 20 n=4"]);
        assert_eq!(f.read_byte(0x2010), 0x10);
        cmd(&mut f, &[0x06]);
        let (_, lines) = cmd(&mut f, &[0x20, 0x00, 0x20, 0x10]);
        assert_eq!(lines, ["flash erase 002000", "flash 20 n=4"]);
        assert_eq!(f.read_byte(0x2010), 0xff);
        assert_eq!(f.read_byte(0x2fff), 0xff);
        assert_eq!(f.read_byte(0x1fff), 0xff);
        assert_eq!(f.read_byte(0x1ffe), 0xfe);
        assert_eq!(
            f.view().changed_bytes(),
            0x1000,
            "the sector; the programmed bytes lie inside it"
        );
        assert_eq!(img, image(), "the image is untouched");
        // snapshot round trip
        let mut s = Vec::new();
        f.snapshot(&mut s).unwrap();
        let mut g = NorFlash::new(image(), NorFlash::default_id());
        g.restore(&mut s.as_slice()).unwrap();
        assert_eq!(g.read_byte(0x2010), 0xff);
        let mut s2 = Vec::new();
        g.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
        let mut h = NorFlash::new(vec![1, 2, 3], NorFlash::default_id());
        assert!(h.restore(&mut s.as_slice()).is_err());
    }

    #[test]
    fn view_follows_programs_erases_and_restores() {
        let mut f = NorFlash::new(image(), NorFlash::default_id());
        let v = f.view();
        assert_eq!(v.contents(), image(), "nothing changed: the image");
        assert_eq!(v.changed_bytes(), 0);
        // a program: bits cleared at 0x1005 and 0x1006
        cmd(&mut f, &[0x06]);
        cmd(&mut f, &[0x02, 0x00, 0x10, 0x05, 0x00, 0x0f]);
        // an erase of the sector at 0x2000
        cmd(&mut f, &[0x06]);
        cmd(&mut f, &[0x20, 0x00, 0x20, 0x00]);
        let mut want = image();
        want[0x1005] = 0;
        want[0x1006] &= 0x0f;
        want[0x2000..0x3000].fill(0xff);
        assert_eq!(v.contents(), want);
        assert!((0..0x3000).all(|a| f.read_byte(a) == want[a as usize]));
        // a program past the image's end is read back but is not in the contents
        cmd(&mut f, &[0x06]);
        cmd(&mut f, &[0x02, 0x00, 0x30, 0x00, 0x12]);
        assert_eq!(f.read_byte(0x3000), 0x12);
        assert_eq!(v.changed_past_end(), 1);
        assert_eq!(v.contents(), want);
        // a restore into a flash over the same image: its view sees the snapshot's changes
        let mut s = Vec::new();
        f.snapshot(&mut s).unwrap();
        let mut g = NorFlash::new(image(), NorFlash::default_id());
        let w = g.view();
        g.restore(&mut s.as_slice()).unwrap();
        assert_eq!(w.contents(), want);
        // the contents taken as the next run's image read the same
        let h = NorFlash::new(v.contents(), NorFlash::default_id());
        assert!((0..0x3000).all(|a| h.read_byte(a) == want[a as usize]));
        assert_eq!(h.view().changed_bytes(), 0);
    }
}
