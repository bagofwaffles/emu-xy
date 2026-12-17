//! Acceptance tests on the real images under `$OPXY_IMAGES` (skipped, printed `SKIPPED`, when it
//! is unset). Nothing from the images is printed beyond sizes, counts, offsets and CRCs.

mod common;

use common::*;
use images::emmc::{self, EmmcImage, Partition};
use images::fat::FatLayout;
use images::flash::{FlashImage, SLOT_OFFSETS};
use images::ldr::{flags, Ldr};
use images::yaffs::{self, host_tree, Attrs, ScannedVolume, TreeOptions, VolumeBuilder};
use std::process::Command;

fn ldr_roundtrip(t: &str, rel: &str) -> Option<Ldr> {
    let path = image_file(t, rel)?;
    let data = std::fs::read(&path).unwrap();
    let l = Ldr::parse(&data).unwrap();
    assert!(
        l.first_arg_mismatches().is_empty(),
        "{:?}",
        l.first_arg_mismatches()
    );
    let out = l.to_bytes();
    assert!(
        out == data,
        "{rel} re-packs differently: {}",
        first_diff(&data, &out)
    );
    // Negative control: the writer rebuilds headers from fields, so a field change shows.
    let mut m = l.clone();
    let k = m.blocks.iter().position(|b| !b.payload.is_empty()).unwrap();
    m.blocks[k].header.addr ^= 4;
    assert_ne!(m.to_bytes(), data);
    let fills = l
        .blocks
        .iter()
        .filter(|b| b.header.has(flags::FILL))
        .count();
    println!(
        "PASS {t}: {rel}: {} blocks ({fills} FILL), {} DXEs, {:#x} bytes re-packed identically",
        l.blocks.len(),
        l.dxe_count(),
        data.len()
    );
    Some(l)
}

#[test]
fn ldr_os_roundtrip() {
    let Some(l) = ldr_roundtrip("ldr_os_roundtrip", "blackfin/bin/os.ldr") else {
        return;
    };
    assert_eq!(l.dxe_count(), 1);
    assert!(l.blocks.last().unwrap().header.has(flags::FINAL));
}

#[test]
fn ldr_bootloader_roundtrip() {
    let Some(l) = ldr_roundtrip("ldr_bootloader_roundtrip", "blackfin/bin/bootloader.ldr") else {
        return;
    };
    // Two DXEs: the INIT stage (FIRST .. INIT) and the main stage (FIRST .. FINAL).
    assert_eq!(l.dxe_count(), 2);
    let lay = l.layout();
    let init = l
        .blocks
        .iter()
        .position(|b| b.header.has(flags::INIT))
        .unwrap();
    assert_eq!(l.blocks[0].header.arg as usize, lay[init] - lay[0]);
    assert!(l.blocks[init + 1].header.has(flags::FIRST));
}

#[test]
fn flash_selects_slot() {
    let t = "flash_selects_slot";
    let Some(path) = image_file(t, "opxy_flash.bin") else {
        return;
    };
    let f = FlashImage::parse(std::fs::read(&path).unwrap()).unwrap();
    // Observed on a real unit: selector `01 01`, slot 1 at 0x88000 boots and is verified.
    assert_eq!((f.selector.index, f.selector.verified), (1, 1));
    let s = f.selected_slot();
    assert_eq!((s.index, s.offset), (1, SLOT_OFFSETS[1]));
    assert!(!f.spiboot_would_flip());
    for slot in &f.slots {
        assert!(slot.record_ok && slot.crc_ok, "slot {}", slot.index);
        assert!(slot.stream_len.unwrap() <= slot.record.length as usize);
    }
    assert_eq!(f.spiboot_len, 0x86c0);
    assert_eq!(f.slots[0].record.length, 0x5b7ac);
    assert_eq!(f.slots[1].stream_len, Some(0x60000));
    assert!(f.metadata.valid());
    assert!(f.findings.is_empty(), "{:?}", f.findings);
    // Slot 1 is byte-identical to the package's bootloader.ldr (observed).
    if let Some(bl) = image_file(t, "blackfin/bin/bootloader.ldr") {
        assert!(f.selected_slot_bytes() == std::fs::read(bl).unwrap().as_slice());
    }
    println!(
        "PASS {t}: selector {{{}, {}}} -> slot {} at {:#x}, record length {:#x}, crc {:08x} ok; slot 0 crc {:08x} ok; spiboot {:#x} bytes; no stray bytes",
        f.selector.index,
        f.selector.verified,
        s.index,
        s.offset,
        s.record.length,
        s.record.crc32,
        f.slots[0].record.crc32,
        f.spiboot_len
    );
}

#[test]
fn yaffs_content_volume_reads_back() {
    let t = "yaffs_content_volume_reads_back";
    let Some(content) = image_file(t, "blackfin/content") else {
        return;
    };
    let opt = TreeOptions::default();
    let mut v = VolumeBuilder::new(yaffs::VOLUME_BLOCKS, Attrs::at(0x5f00_0000));
    let c = v.mkdir(yaffs::OBJ_ROOT, b"content").unwrap();
    v.add_tree(c, &content, opt).unwrap();
    let st = v.stats();
    let img = v.finish();
    let scanned = ScannedVolume::scan_sparse(&img, 0, yaffs::VOLUME_BLOCKS);
    let mut want = host_tree(&content, "content", opt).unwrap();
    want.insert("content".into(), yaffs::Entry::Dir);
    let got = scanned.tree();
    assert_eq!(got.len(), want.len());
    for (k, w) in &want {
        assert!(got.get(k) == Some(w), "{k} differs or is missing");
    }
    assert!(
        !got.keys().any(|k| k.contains("/.")),
        "hidden entries are excluded"
    );
    println!(
        "PASS {t}: {} files, {} dirs, {} bytes, {} chunks in {} blocks; read back identical",
        st.files, st.dirs, st.bytes, st.chunks, st.blocks
    );
}

#[test]
fn mkemmc_end_to_end() {
    let t = "mkemmc_end_to_end";
    let Some(os) = image_file(t, "blackfin/bin/os.ldr") else {
        return;
    };
    let Some(content) = image_file(t, "blackfin/content") else {
        return;
    };
    let dir = scratch(t);
    let out = dir.join("opxy.emmc");
    let run = Command::new(env!("CARGO_BIN_EXE_opxy-mkemmc"))
        .args([
            "--os",
            os.to_str().unwrap(),
            "--content",
            content.to_str().unwrap(),
        ])
        .args(["-o", out.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let os_bytes = std::fs::read(&os).unwrap();
    let img = EmmcImage::open(&out).unwrap();
    assert!(img.geometry.firmware_problems().is_empty());
    assert_eq!(img.geometry.boot_size_mult, emmc::DEFAULT_BOOT_SIZE_MULT);

    // Boot partitions as mmc_write_os leaves them; mmc_load_os finds A and the CRC holds.
    let (p, h, data) = img.load_os().unwrap();
    assert_eq!(p, Partition::Boot1);
    assert_eq!((h.format, h.active, h.encrypted), (3, 1, 0));
    assert_eq!(h.length as usize, os_bytes.len());
    assert!(data == os_bytes);
    assert!(img
        .read_sectors(Partition::Boot2, 0, 1)
        .iter()
        .all(|&b| b == 0));
    let n = os_bytes.len().div_ceil(512);
    assert!(img.read_sectors(Partition::Boot2, 1, n)[..os_bytes.len()] == os_bytes[..]);
    assert!(Ldr::parse(&data).is_ok());

    // The yaffs2 volume at user sector 0 holds the content tree under content/.
    let opt = TreeOptions::default();
    let mut want = host_tree(&content, "content", opt).unwrap();
    want.insert("content".into(), yaffs::Entry::Dir);
    let got = img.scan_yaffs().tree();
    assert_eq!(got.len(), want.len());
    assert!(got == want, "yaffs2 tree differs");
    let last_yaffs = img
        .extents()
        .iter()
        .filter(|e| e.partition == Partition::User && e.first_sector < emmc::YAFFS_SECTORS)
        .map(|e| e.first_sector + e.sectors)
        .max()
        .unwrap();
    assert!(last_yaffs <= emmc::YAFFS_SECTORS);

    // The FAT volume: MBR at user sector 0x1000000 (FatFs sector 0), VBR at FatFs sector 63.
    let mbr = img.read_sectors(Partition::User, 0x100_0000, 1);
    assert_eq!(&mbr[510..], &[0x55, 0xaa]);
    assert_eq!(mbr[0x1be + 4], 0x0c);
    let (base, r) = img.fat_volume().unwrap().expect("formatted");
    assert_eq!(base, 63);
    let vbr = img.read_sectors(Partition::User, emmc::fat_to_user(63), 1);
    assert_eq!(&vbr[0..3], &[0xeb, 0xfe, 0x90]);
    let want_l =
        FatLayout::os_samples_volume(emmc::FAT_SECTORS, 2, 0x400, emmc::default_fat_vsn()).unwrap();
    assert_eq!(r.layout, want_l);
    assert_eq!(r.label().unwrap().as_deref(), Some("XY"));
    assert!(r.tree().unwrap().is_empty());
    // Nothing written between the yaffs2 volume and the FAT volume's first stored sector.
    assert!(img.extents().iter().all(|e| e.partition != Partition::User
        || e.first_sector + e.sectors <= emmc::YAFFS_SECTORS
        || e.first_sector >= emmc::FAT_ROTATE));

    // `info` describes the image.
    let info = Command::new(env!("CARGO_BIN_EXE_opxy-mkemmc"))
        .args(["info", out.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(info.status.success());
    let text = String::from_utf8_lossy(&info.stdout);
    assert!(text.contains("mmc_load_os: loads"), "{text}");

    let size = std::fs::metadata(&out).unwrap().len();
    println!(
        "PASS {t}: {} bytes on disk for a {:#x}-sector card; OS {:#x} bytes in boot1 (active) and boot2; {} yaffs2 objects; FAT32 at FatFs sector {base}, {} clusters",
        size,
        img.geometry.user_sectors,
        os_bytes.len(),
        got.len(),
        r.layout.cluster_count()
    );
    println!("{}", String::from_utf8_lossy(&run.stdout));
}

#[test]
fn mkemmc_active_b() {
    let t = "mkemmc_active_b";
    let Some(os) = image_file(t, "blackfin/bin/os.ldr") else {
        return;
    };
    let dir = scratch(t);
    let out = dir.join("b.emmc");
    let run = Command::new(env!("CARGO_BIN_EXE_opxy-mkemmc"))
        .args([
            "--os",
            os.to_str().unwrap(),
            "--active",
            "b",
            "--fat",
            "erased",
        ])
        .args(["-o", out.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let img = EmmcImage::open(&out).unwrap();
    let (p, _, data) = img.load_os().unwrap();
    assert_eq!(p, Partition::Boot2);
    assert!(data == std::fs::read(&os).unwrap());
    assert!(img
        .read_sectors(Partition::Boot1, 0, 1)
        .iter()
        .all(|&b| b == 0));
    assert!(img.fat_volume().unwrap().is_none());
    assert!(img.scan_yaffs().objects.is_empty());
    println!("PASS {t}: mmc_load_os falls back to boot2; FAT left erased; empty yaffs2 volume");
}
