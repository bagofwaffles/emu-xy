//! Shared scaffolding for the integration tests: a logged bus, and a driver that issues eMMC
//! commands the way the rebuilt ADI RSI driver and TE's `rsi.c` do (described, not copied:
//! `docs/devices/rsi.md`).
#![allow(dead_code)]

use bus::{CoreId, Device, DeviceId, MemoryMap, SystemBus};
use cpu_api::{Bus, MmrEvent, Width};
use devices::rsi::{self, MSI0_BASE};
use std::cell::RefCell;
use std::rc::Rc;

pub type Log = Rc<RefCell<Vec<String>>>;

pub fn bus() -> (SystemBus, Log) {
    let mut b = SystemBus::new(CoreId(1), MemoryMap::bf703_with_ddr(0x100_0000));
    let log = Rc::new(RefCell::new(Vec::new()));
    let l = log.clone();
    b.set_mmr_hook(Some(Box::new(move |e: &MmrEvent<'_>| {
        if let MmrEvent::Line(s) = e {
            l.borrow_mut().push(s.to_string());
        }
    })));
    (b, log)
}

pub fn add(b: &mut SystemBus, d: impl Device + 'static) -> DeviceId {
    b.add_device(Box::new(d)).expect("claims accepted")
}

pub fn w32(b: &mut SystemBus, addr: u32, v: u32) {
    b.write(addr, Width::B4, u64::from(v)).expect("write");
}

pub fn r32(b: &mut SystemBus, addr: u32) -> u32 {
    b.read(addr, Width::B4).expect("read") as u32
}

/// Fire every due event up to `until_ns`.
pub fn run_events(b: &mut SystemBus, until_ns: u64) {
    while let Some(ev) = b.timeline_mut().pop_due(until_ns) {
        b.timeline_mut().set_now(ev.due);
        b.fire(ev.device, ev.token);
    }
    b.timeline_mut().set_now(until_ns);
}

/// Run events until `cond` holds or the time runs out; returns whether it held.
pub fn run_until(
    b: &mut SystemBus,
    max_ns: u64,
    mut cond: impl FnMut(&mut SystemBus) -> bool,
) -> bool {
    for _ in 0..1_000_000 {
        if cond(b) {
            return true;
        }
        match b.timeline().peek_due() {
            Some(due) if due <= b.timeline().now() + max_ns => {
                let ev = b.timeline_mut().pop_due(due).unwrap();
                b.timeline_mut().set_now(ev.due);
                b.fire(ev.device, ev.token);
            }
            _ => return cond(b),
        }
    }
    false
}

/// Response kinds as the driver names them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Resp {
    None,
    Short,
    Long,
}

/// The data phase of a command.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Data {
    None,
    Read,
    Write,
}

/// The descriptor ring and the buffer the driver's DMA uses.
pub const IDMA_DESC: u32 = 0x8010_0000;
pub const IDMA_BUF: u32 = 0x8020_0000;

/// What the driver got back from a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub istat: u32,
    pub resp: [u32; 4],
}

impl Outcome {
    pub fn ok(&self) -> bool {
        self.istat & 0xffc2 == 0
    }
}

/// The ADI driver's shape over MSI0.
pub struct RsiDriver {
    pub polls_start: u64,
    pub polls_cd: u64,
    pub polls_dto: u64,
}

impl RsiDriver {
    pub fn new() -> RsiDriver {
        RsiDriver {
            polls_start: 0,
            polls_cd: 0,
            polls_dto: 0,
        }
    }

    /// `adi_rsi_open`: all status cleared, errors masked in, the IDMAC and interrupts on.
    pub fn open(&mut self, b: &mut SystemBus) {
        w32(b, MSI0_BASE + rsi::ISTAT, 0xffff_ffff);
        w32(b, MSI0_BASE + rsi::IMSK, 0);
        let ctl = r32(b, MSI0_BASE + rsi::CTL);
        w32(b, MSI0_BASE + rsi::CTL, ctl | rsi::CTL_USE_IDMAC | 0x10);
        w32(b, MSI0_BASE + rsi::ISTAT, 0xffff_ffff);
        w32(b, MSI0_BASE + 0x4c, 0x607f_0080);
        w32(b, MSI0_BASE + 0x64, 100_000_000 / 40);
        let imsk = r32(b, MSI0_BASE + rsi::IMSK);
        w32(b, MSI0_BASE + rsi::IMSK, imsk | 0xffc2);
    }

    /// `adi_rsi_update_clock_regs`: a clock-only command, START polled clear, CD cleared.
    pub fn update_clock(&mut self, b: &mut SystemBus) {
        w32(b, MSI0_BASE + rsi::CMD, 0x8020_0000);
        loop {
            self.polls_start += 1;
            if r32(b, MSI0_BASE + rsi::CMD) & rsi::CMD_START == 0 {
                break;
            }
            if r32(b, MSI0_BASE + rsi::ISTAT) & 0x1000 != 0 {
                w32(b, MSI0_BASE + rsi::ISTAT, 0x1000);
            }
            run_events(b, b.timeline().now() + 1000);
        }
        w32(b, MSI0_BASE + rsi::ISTAT, rsi::ISTAT_CD);
    }

    /// `adi_rsi_set_clock`: divider 1 or even, enable or low power.
    pub fn set_clock(&mut self, b: &mut SystemBus, divider: u32, low_power: bool) {
        let div = if divider == 1 { 0 } else { divider / 2 };
        w32(b, MSI0_BASE + rsi::CLKEN, 0);
        self.update_clock(b);
        w32(b, MSI0_BASE + rsi::CLKDIV, div);
        self.update_clock(b);
        w32(
            b,
            MSI0_BASE + rsi::CLKEN,
            if low_power { 0x10001 } else { 1 },
        );
        self.update_clock(b);
    }

    /// `rsi_set_clock_div`: the smallest even divider bringing SCLK0/2 to `freq` or below.
    pub fn set_clock_freq(&mut self, b: &mut SystemBus, freq: u32, high_speed: bool) {
        let base = 100_000_000 / 2;
        let mut div = 1;
        if freq < base {
            div = 0;
            loop {
                div += 2;
                if freq >= base / div {
                    break;
                }
            }
        }
        self.set_clock(b, div, high_speed);
    }

    /// `adi_rsi_setup_idma`: the descriptor ring for `len` bytes at `IDMA_BUF`.
    pub fn setup_idma(&mut self, b: &mut SystemBus, len: u32) {
        let mut d = IDMA_DESC;
        let mut p = IDMA_BUF;
        let mut left = len;
        let mut n = 0;
        while left > 0x1e00 && n < 9 {
            w32(b, d, 0x8000_0010 | if n == 0 { 8 } else { 0 });
            w32(b, d + 4, 0x1e00);
            w32(b, d + 8, p);
            w32(b, d + 12, d + 16);
            d += 16;
            p += 0x1e00;
            left -= 0x1e00;
            n += 1;
        }
        assert!(n < 9, "transfer too long for the ring");
        w32(b, d, 0x8000_0014 | if n == 0 { 8 } else { 0 });
        w32(b, d + 4, left);
        w32(b, d + 8, p);
        w32(b, d + 12, IDMA_DESC);
        w32(b, MSI0_BASE + rsi::ISTAT, rsi::ISTAT_DTO);
        w32(b, MSI0_BASE + rsi::BUSMODE, 0x80);
        let ctl = r32(b, MSI0_BASE + rsi::CTL);
        w32(b, MSI0_BASE + rsi::CTL, ctl | rsi::CTL_USE_IDMAC);
        w32(b, MSI0_BASE + rsi::DBADDR, IDMA_DESC);
    }

    /// `adi_rsi_set_block_cnt_and_len`.
    pub fn set_blocks(&mut self, b: &mut SystemBus, count: u32, len: u32) {
        w32(b, MSI0_BASE + rsi::BLKSIZ, len);
        w32(b, MSI0_BASE + rsi::BYTCNT, count * len);
    }

    /// `rsi_cmd`: set the data mode, send, poll command done, decode and clear the errors;
    /// then, for a data command, `adi_rsi_wait_transfer_done`.
    pub fn cmd(
        &mut self,
        b: &mut SystemBus,
        idx: u32,
        arg: u32,
        resp: Resp,
        data: Data,
        crc: bool,
    ) -> Outcome {
        // adi_rsi_set_data_mode
        let flags = match data {
            Data::None => 0,
            Data::Read => 0x200,
            Data::Write => 0x600,
        };
        let ctl = r32(b, MSI0_BASE + rsi::CTL);
        let ctl = if data == Data::None {
            ctl & !rsi::CTL_USE_IDMAC
        } else {
            ctl | rsi::CTL_USE_IDMAC
        };
        w32(b, MSI0_BASE + rsi::CTL, ctl);
        // adi_rsi_send_command
        w32(b, MSI0_BASE + rsi::ISTAT, 0xffff_fffe);
        let mut c = (idx & 0x3f) | flags;
        c |= match resp {
            Resp::None => 0,
            Resp::Short => 0x40,
            Resp::Long => 0xc0,
        };
        if crc {
            c |= 0x100;
        }
        if data == Data::Read {
            let blksiz = r32(b, MSI0_BASE + rsi::BLKSIZ) & 0xffff;
            let th = r32(b, MSI0_BASE + 0x100);
            let th = if blksiz <= 0x400 {
                (th & 0xf000_ffff) | (blksiz << 16) | 1
            } else {
                th & !1
            };
            w32(b, MSI0_BASE + 0x100, th);
        }
        w32(b, MSI0_BASE + rsi::CMDARG, arg);
        w32(b, MSI0_BASE + rsi::CMD, c | 0xa000_2000);
        // adi_rsi_check_command until done
        loop {
            self.polls_cd += 1;
            if r32(b, MSI0_BASE + rsi::ISTAT) & rsi::ISTAT_CD != 0 {
                break;
            }
            assert!(
                run_until(b, 10_000_000, |b| r32(b, MSI0_BASE + rsi::ISTAT)
                    & rsi::ISTAT_CD
                    != 0),
                "command {idx} never completed"
            );
        }
        let istat = r32(b, MSI0_BASE + rsi::ISTAT);
        w32(b, MSI0_BASE + rsi::ISTAT, rsi::ISTAT_CD);
        for bit in [
            0x8000, 0x2000, 0x800, 0x400, 0x200, 0x100, 0x80, 0x1000, 0x2, 0x40,
        ] {
            if istat & bit != 0 {
                w32(b, MSI0_BASE + rsi::ISTAT, bit);
            }
        }
        let mut out = Outcome {
            istat,
            resp: [0; 4],
        };
        match resp {
            Resp::Long => {
                for i in 0..4 {
                    out.resp[i] = r32(b, MSI0_BASE + rsi::RESP0 + 4 * (3 - i as u32));
                }
            }
            Resp::Short => out.resp[0] = r32(b, MSI0_BASE + rsi::RESP0),
            Resp::None => {}
        }
        if data != Data::None && out.ok() {
            // adi_rsi_wait_transfer_done
            loop {
                self.polls_dto += 1;
                if r32(b, MSI0_BASE + rsi::ISTAT) & rsi::ISTAT_DTO != 0 {
                    break;
                }
                assert!(
                    run_until(b, 100_000_000, |b| r32(b, MSI0_BASE + rsi::ISTAT)
                        & rsi::ISTAT_DTO
                        != 0),
                    "data of command {idx} never completed"
                );
            }
            w32(b, MSI0_BASE + rsi::ISTAT, rsi::ISTAT_DTO);
            let ctl = r32(b, MSI0_BASE + rsi::CTL);
            w32(b, MSI0_BASE + rsi::CTL, ctl & !rsi::CTL_USE_IDMAC);
            let bm = r32(b, MSI0_BASE + rsi::BUSMODE);
            w32(b, MSI0_BASE + rsi::BUSMODE, bm & !0x80);
        }
        out
    }

    /// `rsi_wait_ready_for_data`: CMD13 until R1 READY_FOR_DATA. Returns the polls.
    pub fn wait_ready(&mut self, b: &mut SystemBus, rca: u32) -> u32 {
        let mut polls = 0;
        loop {
            polls += 1;
            let o = self.cmd(b, 13, rca << 16, Resp::Short, Data::None, false);
            if o.resp[0] & 0x100 != 0 {
                return polls;
            }
            run_events(b, b.timeline().now() + 10_000);
            assert!(polls < 100_000, "card never ready");
        }
    }

    /// `rsi_read_block_impl` / `rsi_read_blocks_impl`: CMD17 or CMD18 + CMD12 into `IDMA_BUF`.
    pub fn read_sectors(&mut self, b: &mut SystemBus, sector: u32, count: u32) -> Vec<u8> {
        self.set_blocks(b, count, 512);
        self.setup_idma(b, count * 512);
        let idx = if count == 1 { 17 } else { 18 };
        let o = self.cmd(b, idx, sector, Resp::Short, Data::Read, false);
        assert!(o.ok(), "read failed: {o:?}");
        if count > 1 {
            let o = self.cmd(b, 12, 0, Resp::Short, Data::None, false);
            assert!(o.ok());
        }
        let mut v = vec![0u8; (count * 512) as usize];
        for (i, c) in v.chunks_mut(4).enumerate() {
            let w = r32(b, IDMA_BUF + 4 * i as u32);
            c.copy_from_slice(&w.to_le_bytes());
        }
        v
    }

    /// `rsi_write_block_impl` / `rsi_write_blocks_impl` from `IDMA_BUF`.
    pub fn write_sectors(&mut self, b: &mut SystemBus, sector: u32, data: &[u8], rca: u32) -> u32 {
        for (i, c) in data.chunks(4).enumerate() {
            let mut w = [0u8; 4];
            w[..c.len()].copy_from_slice(c);
            w32(b, IDMA_BUF + 4 * i as u32, u32::from_le_bytes(w));
        }
        let count = (data.len() / 512) as u32;
        self.set_blocks(b, count, 512);
        self.setup_idma(b, count * 512);
        let idx = if count == 1 { 24 } else { 25 };
        let o = self.cmd(b, idx, sector, Resp::Short, Data::Write, false);
        assert!(o.ok(), "write failed: {o:?}");
        if count > 1 {
            let o = self.cmd(b, 12, 0, Resp::Short, Data::None, false);
            assert!(o.ok());
        }
        self.wait_ready(b, rca)
    }

    /// `rsi_switch`: CMD6 write-byte, wait ready, re-read the EXT_CSD.
    pub fn switch(&mut self, b: &mut SystemBus, index: u32, value: u32, rca: u32) -> Vec<u8> {
        let o = self.cmd(
            b,
            6,
            index << 16 | 0x0300_0000 | value << 8,
            Resp::Short,
            Data::None,
            false,
        );
        assert!(o.ok(), "switch failed: {o:?}");
        self.wait_ready(b, rca);
        self.read_ext_csd(b)
    }

    /// `rsi_read_ext_csd`: CMD8 with a 512-byte DMA read.
    pub fn read_ext_csd(&mut self, b: &mut SystemBus) -> Vec<u8> {
        self.set_blocks(b, 1, 512);
        self.setup_idma(b, 512);
        let o = self.cmd(b, 8, 0, Resp::Short, Data::Read, false);
        assert!(o.ok(), "SEND_EXT_CSD failed: {o:?}");
        let mut v = vec![0u8; 512];
        for (i, c) in v.chunks_mut(4).enumerate() {
            c.copy_from_slice(&r32(b, IDMA_BUF + 4 * i as u32).to_le_bytes());
        }
        v
    }
}

impl Default for RsiDriver {
    fn default() -> RsiDriver {
        RsiDriver::new()
    }
}
