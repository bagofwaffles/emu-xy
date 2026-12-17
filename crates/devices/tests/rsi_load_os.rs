//! The RSI model under the command sequence the bootloader's `rsi_card_init` and
//! `mmc_load_os` issue (observed on the firmware; the firmware's `rsi.c` and
//! `adi_rsi.c`, described in `docs/devices/rsi.md`), driven as the firmware's poll loops
//! drive the registers. The OS bytes the sequence collects must equal what
//! `images::emmc::EmmcImage::load_os` returns. Runs on a synthetic card always, and on a card
//! built from `$OPXY_IMAGES/blackfin/bin/os.ldr` with the `opxy-mkemmc` builder when the
//! variable is set (skipped otherwise, reported as such).

mod common;

use bus::DeviceId;
use common::*;
use devices::rsi::{self, CardStore, Rsi, RsiConfig, MSI0_BASE};
use devices::sec::Sec;
use images::emmc::{self, EmmcImage, Geometry, OsHeader, Partition};

const RCA: u32 = 0x5a7e;

/// `rsi_wait_card_and_set_init_clock` + `rsi_card_init` + `mmc_load_os`'s reads.
fn load_os_sequence(card: EmmcImage) -> (Vec<u8>, OsHeader, Vec<String>, RsiDriver) {
    let (mut b, log) = bus();
    let sec = add(&mut b, Sec::new());
    let store = CardStore::new(card);
    let rsi = add(
        &mut b,
        Rsi::new(
            store.clone(),
            RsiConfig {
                op_cond_polls: 3,
                program_ns: 50_000,
                ..RsiConfig::default()
            },
            sec,
        ),
    );
    assert_eq!(rsi, DeviceId(1));
    let mut d = RsiDriver::new();
    d.open(&mut b);
    // rsi_wait_card_and_set_init_clock (poll 3), 400 kHz
    while r32(&mut b, MSI0_BASE + rsi::CDETECT) & 1 != 0 {}
    d.set_clock_freq(&mut b, 400_000, false);
    // rsi_card_init
    let o = d.cmd(&mut b, 0, 0, Resp::None, Data::None, true);
    assert!(o.ok());
    // rsi_mmc_send_op_cond: CMD0 again, CMD1 until the OCR's busy-ready bit (poll 5)
    d.cmd(&mut b, 0, 0, Resp::None, Data::None, false);
    let mut op_polls = 0;
    loop {
        op_polls += 1;
        let o = d.cmd(&mut b, 1, 0x4000_0080, Resp::Short, Data::None, false);
        assert!(o.ok(), "CMD1: {o:?}");
        if o.resp[0] & 0x8000_0000 != 0 {
            break;
        }
    }
    assert_eq!(op_polls, 3, "the configured number of busy answers");
    // rsi_read_cid
    let o = d.cmd(&mut b, 2, 0, Resp::Long, Data::None, true);
    assert!(o.ok());
    assert_eq!(o.resp[0] >> 24, 0, "no manufacturer id is imitated");
    // CMD3 with the RCA rsi.c uses
    let o = d.cmd(&mut b, 3, RCA << 16, Resp::Short, Data::None, true);
    assert!(o.ok());
    // rsi_read_csd: the erase group fields TE's code reads from the second word
    let o = d.cmd(&mut b, 9, RCA << 16, Resp::Long, Data::None, false);
    assert!(o.ok());
    let erase_grp_size = (o.resp[2] >> 10) & 0x1f;
    let erase_grp_mult = (o.resp[2] >> 5) & 0x1f;
    assert_eq!((erase_grp_size + 1) * (erase_grp_mult + 1), 0x400);
    assert_eq!(o.resp[0] >> 30, 3, "CSD_STRUCTURE");
    // rsi_select_card
    let o = d.cmd(&mut b, 7, RCA << 16, Resp::Short, Data::None, false);
    assert!(o.ok());
    assert_eq!((o.resp[0] >> 9) & 0xf, 3, "was in stand-by");
    // rsi_set_bus_width(8): SWITCH BUS_WIDTH, wait, CTYPE
    let o = d.cmd(&mut b, 6, 0x03b7_0200, Resp::Short, Data::None, false);
    assert!(o.ok());
    d.wait_ready(&mut b, RCA);
    w32(&mut b, MSI0_BASE + rsi::CTYPE, 0x10000);
    // rsi_read_ext_csd, rsi_switch_high_speed, rsi_read_ext_csd
    let e = d.read_ext_csd(&mut b);
    assert_eq!(e[183], 2, "BUS_WIDTH as switched");
    let sec_count = u32::from_le_bytes([e[212], e[213], e[214], e[215]]);
    assert_eq!(sec_count, emmc::USER_SECTORS as u32);
    assert_eq!(8 % u32::from(e[265]), 0, "OPTIMAL_WRITE_SIZE divides 8");
    let speed = match e[196] & 0x13 {
        t if t & 0x10 != 0 => 200_000_000,
        t if t & 0x2 != 0 => 52_000_000,
        t if t & 0x1 != 0 => 26_000_000,
        _ => 50_000_001,
    };
    assert_eq!(speed, 52_000_000);
    let timing = if e[197] & 8 != 0 { 0x32 } else { 1 };
    let o = d.cmd(
        &mut b,
        6,
        0x03b9_0000 | timing << 8,
        Resp::Short,
        Data::None,
        false,
    );
    assert!(o.ok());
    d.set_clock_freq(&mut b, speed, true);
    let e = d.read_ext_csd(&mut b);
    assert_eq!(e[185], 1, "HS_TIMING");
    let boot_mult = e[226];
    // ---- mmc_load_os
    let e = d.switch(&mut b, 179, 1, RCA);
    assert_eq!(e[179] & 7, 1);
    let mut hdr = OsHeader::decode(&d.read_sectors(&mut b, 0, 1));
    if hdr.active == 0 {
        let e = d.switch(&mut b, 179, 2, RCA);
        assert_eq!(e[179] & 7, 2);
        hdr = OsHeader::decode(&d.read_sectors(&mut b, 0, 1));
    }
    assert_ne!(hdr.active, 0, "an active firmware");
    assert!(hdr.length <= 0x80_0000);
    let nsec = (hdr.length >> 9) + 1;
    assert!(nsec < u32::from(boot_mult) * 0x100);
    let mut image = Vec::new();
    let mut sector = 1;
    let mut left = nsec;
    while left > 0 {
        let n = left.min(0x80);
        image.extend(d.read_sectors(&mut b, sector, n));
        sector += n;
        left -= n;
    }
    image.truncate(hdr.length as usize);
    let crc = images::crc32::crc32(&image);
    assert_eq!(crc, hdr.crc, "the CRC the loader checks");
    let e = d.switch(&mut b, 179, 0, RCA);
    assert_eq!(e[179] & 7, 0);
    let lines = log.borrow().clone();
    (image, hdr, lines, d)
}

fn check(card: EmmcImage) {
    let (expect_p, expect_hdr, expect) = card.load_os().expect("load_os");
    let (got, hdr, lines, d) = load_os_sequence(card);
    assert_eq!(hdr, expect_hdr);
    assert_eq!(got.len(), expect.len());
    assert!(
        got == expect,
        "the bytes the command sequence collected equal load_os's"
    );
    assert!(d.polls_start > 0 && d.polls_cd > 0 && d.polls_dto > 0);
    let first_read = lines
        .iter()
        .find(|l| l.starts_with("rsi data r boot"))
        .expect("a boot partition read");
    assert_eq!(
        first_read, "rsi data r boot1 (A) 0+1",
        "partition 1's header is read first"
    );
    assert!(lines.contains(&format!("rsi data r {} 0+1", expect_p.name())));
    assert!(lines.contains(&format!("rsi data r {} 1+80", expect_p.name())));
    assert!(lines.iter().any(|l| l == "rsi cmd 8 00000000"));
    assert!(lines.iter().any(|l| l == "rsi cmd 18 00000001"));
}

#[test]
fn synthetic_card_boots_through_the_load_sequence() {
    let mut card = EmmcImage::new(Geometry::opxy(65));
    // boot partition 1 inactive (erased header), partition 2 active: the fallback path
    let os: Vec<u8> = (0..70_000u32)
        .map(|i| (i.wrapping_mul(7) ^ (i >> 8)) as u8)
        .collect();
    card.write(Partition::Boot1, 1, &os);
    card.write(Partition::Boot2, 1, &os);
    card.write(Partition::Boot2, 0, &OsHeader::for_image(&os).encode());
    check(card);
}

#[test]
fn real_os_image_boots_through_the_load_sequence() {
    let Some(root) = std::env::var_os("OPXY_IMAGES") else {
        eprintln!("skipped: OPXY_IMAGES is not set");
        return;
    };
    let path = std::path::Path::new(&root).join("blackfin/bin/os.ldr");
    let Ok(os) = std::fs::read(&path) else {
        eprintln!("skipped: {} not readable", path.display());
        return;
    };
    let (card, report) = emmc::build(&emmc::BuildOptions {
        os_a: os,
        os_b: None,
        active: Partition::Boot1,
        boot_size_mult: emmc::DEFAULT_BOOT_SIZE_MULT,
        content: None,
        content_at: String::new(),
        tree: images::yaffs::TreeOptions::default(),
        yaffs_time: 0x5f00_0000,
        fat: emmc::FatMode::Erased,
    })
    .expect("opxy-mkemmc's builder");
    eprintln!("os.ldr: {} bytes", report.os_a_len);
    check(card);
}
