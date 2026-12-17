#![forbid(unsafe_code)]
//! `opxy-mkemmc`: builds an OP-XY eMMC image (boot partitions A and B with the OS, the yaffs2
//! user volume from a content directory, the FAT volume above it) or describes one.
//! Usage and the image layout: `docs/images.md`.

use images::emmc::{self, BuildOptions, EmmcImage, FatMode, Partition};
use images::yaffs::{self, TreeOptions};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
usage:
  opxy-mkemmc [build] --os OS.ldr -o OUT.emmc [options]
  opxy-mkemmc info IMAGE.emmc
  opxy-mkemmc extract IMAGE.emmc boot1|boot2|user|fat-drive|fat-volume OUT
      writes one partition (or the FAT drive in FatFs sector order, or just its volume) as a
      raw file; holes are skipped with seeks, so the file is sparse where the host allows it

build options:
  --os PATH              OS LDR for boot partition A (required)
  --os-b PATH            OS LDR for boot partition B (default: the same as A)
  --active a|b           partition whose header is active (default: a)
  --boot-size-mult N     EXT_CSD[226] BOOT_SIZE_MULT, 128 KiB units (default: 65)
  --content DIR          host directory for the yaffs2 volume
  --content-at PATH      where DIR goes in the volume (default: content; '' for the root)
  --include-hidden       include names starting with '.' (excluded by default)
  --time SECONDS         timestamp of every yaffs2 object (default: 0x5f000000)
  --fat format|erased    FAT volume formatted as the OS formats it, or left erased (default: format)
  --fat-vsn HEX          FAT volume serial (default: f_mkfs's value at the FAT epoch)
  --fat-dir DIR          host directory copied into the FAT volume (implies --fat format)
  -o, --out PATH         output image (required)
";

fn parse_num(s: &str) -> Result<u64, String> {
    let r = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16)
    } else {
        s.parse()
    };
    r.map_err(|_| format!("not a number: {s}"))
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn build(args: &[String]) -> Result<(), String> {
    let mut os = None;
    let mut os_b = None;
    let mut active = Partition::Boot1;
    let mut mult = emmc::DEFAULT_BOOT_SIZE_MULT;
    let mut content = None;
    let mut content_at = "content".to_string();
    let mut tree = TreeOptions::default();
    let mut time: u32 = 0x5f00_0000;
    let mut fat_format = true;
    let mut vsn = None;
    let mut fat_dir = None;
    let mut out = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--os" => os = Some(PathBuf::from(val()?)),
            "--os-b" => os_b = Some(PathBuf::from(val()?)),
            "--active" => {
                active = match val()?.as_str() {
                    "a" | "A" | "1" => Partition::Boot1,
                    "b" | "B" | "2" => Partition::Boot2,
                    v => return Err(format!("--active: a or b, not {v}")),
                }
            }
            "--boot-size-mult" => {
                mult = u8::try_from(parse_num(&val()?)?)
                    .map_err(|_| "--boot-size-mult is at most 255".to_string())?
            }
            "--content" => content = Some(PathBuf::from(val()?)),
            "--content-at" => content_at = val()?,
            "--include-hidden" => tree.include_hidden = true,
            "--time" => {
                time = u32::try_from(parse_num(&val()?)?).map_err(|_| "--time: u32".to_string())?
            }
            "--fat" => {
                fat_format = match val()?.as_str() {
                    "format" => true,
                    "erased" => false,
                    v => return Err(format!("--fat: format or erased, not {v}")),
                }
            }
            "--fat-vsn" => {
                let v = val()?;
                let h = v.trim_start_matches("0x");
                vsn = Some(u32::from_str_radix(h, 16).map_err(|_| format!("--fat-vsn: {v}"))?)
            }
            "--fat-dir" => fat_dir = Some(PathBuf::from(val()?)),
            "-o" | "--out" => out = Some(PathBuf::from(val()?)),
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    let os = os.ok_or("--os is required")?;
    let out = out.ok_or("-o is required")?;
    if fat_dir.is_some() && !fat_format {
        return Err("--fat-dir needs --fat format".into());
    }
    let opt = BuildOptions {
        os_a: read(&os)?,
        os_b: os_b.as_deref().map(read).transpose()?,
        active,
        boot_size_mult: mult,
        content,
        content_at,
        tree,
        yaffs_time: time,
        fat: if fat_format {
            FatMode::Format {
                vsn: vsn.unwrap_or_else(emmc::default_fat_vsn),
                dir: fat_dir,
                // FatFs's get_fattime at the FAT epoch, 1980-01-01 00:00.
                time: images::fat::fat_time(1980, 1, 1, 0, 0, 0),
            }
        } else {
            FatMode::Erased
        },
    };
    let (img, rep) = emmc::build(&opt).map_err(|e| e.to_string())?;
    img.write_to(&out).map_err(|e| e.to_string())?;
    println!(
        "{}: OS A {:#x} bytes, OS B {:#x} bytes, active {}",
        out.display(),
        rep.os_a_len,
        rep.os_b_len,
        active.name()
    );
    let y = rep.yaffs;
    println!(
        "yaffs2: {} files, {} directories, {} symlinks, {} bytes in {} chunks, {} of {} blocks",
        y.files,
        y.dirs,
        y.symlinks,
        y.bytes,
        y.chunks,
        y.blocks,
        yaffs::VOLUME_BLOCKS
    );
    match rep.fat {
        Some(l) => println!(
            "FAT32: {:#x} sectors at FatFs sector {}, {} sectors per cluster, {} clusters, serial {:08x}",
            l.total_sectors,
            l.hidden_sectors,
            l.sectors_per_cluster,
            l.cluster_count(),
            l.volume_id
        ),
        None => println!("FAT: left erased (the OS formats it on first mount)"),
    }
    describe(&img)
}

fn describe(img: &EmmcImage) -> Result<(), String> {
    let g = img.geometry;
    println!(
        "geometry: {} sectors of {} bytes, boot partitions {:#x} bytes (BOOT_SIZE_MULT {}), erase group {:#x}",
        g.user_sectors,
        g.sector_size,
        g.boot_sectors() * g.sector_size as u64,
        g.boot_size_mult,
        g.erase_group_sectors
    );
    for p in g.firmware_problems() {
        println!("  firmware would refuse this card: {p}");
    }
    for e in img.extents() {
        println!(
            "  extent {:<9} sectors {:#010x}..{:#010x}",
            e.partition.name(),
            e.first_sector,
            e.first_sector + e.sectors
        );
    }
    for p in [Partition::Boot1, Partition::Boot2] {
        let h = img.os_header(p);
        println!(
            "{}: format {} length {:#x} crc {:08x} active {} encrypted {}",
            p.name(),
            h.format,
            h.length,
            h.crc,
            h.active,
            h.encrypted
        );
    }
    match img.load_os() {
        Ok((p, h, _)) => println!(
            "mmc_load_os: loads {:#x} bytes from {}, CRC ok",
            h.length,
            p.name()
        ),
        Err(e) => println!("mmc_load_os: fails: {e}"),
    }
    let v = img.scan_yaffs();
    let tree = v.tree();
    let files = tree
        .values()
        .filter(|e| matches!(e, yaffs::Entry::File(_)))
        .count();
    println!(
        "yaffs2: {} objects ({files} files), {} chunks in use",
        tree.len(),
        v.chunks
    );
    match img.fat_volume().map_err(|e| e.to_string())? {
        None => println!("FAT: FatFs sector 0 blank (the OS formats the volume)"),
        Some((base, r)) => {
            let label = r.label().map_err(|e| e.to_string())?;
            let t = r.tree().map_err(|e| e.to_string())?;
            println!(
                "FAT: volume at FatFs sector {base} (user sector {:#x}), {:?}, label {:?}, {} entries",
                emmc::fat_to_user(base),
                r.layout.fat_type,
                label.unwrap_or_default(),
                t.len()
            );
        }
    }
    Ok(())
}

fn extract(args: &[String]) -> Result<(), String> {
    use std::io::{Seek, SeekFrom, Write};
    let [image, what, out] = args else {
        return Err(USAGE.to_string());
    };
    let img = EmmcImage::open(Path::new(image)).map_err(|e| e.to_string())?;
    // (partition, first source sector, sectors, source sector -> user sector)
    let (part, first, count, fat) = match what.as_str() {
        "boot1" => (Partition::Boot1, 0, img.geometry.boot_sectors(), false),
        "boot2" => (Partition::Boot2, 0, img.geometry.boot_sectors(), false),
        "user" => (Partition::User, 0, img.geometry.user_sectors, false),
        "fat-drive" => (Partition::User, 0, emmc::FAT_SECTORS as u64, true),
        "fat-volume" => {
            let (base, r) = img
                .fat_volume()
                .map_err(|e| e.to_string())?
                .ok_or("the FAT volume is erased")?;
            (Partition::User, base, r.layout.total_sectors as u64, true)
        }
        other => return Err(format!("extract: unknown part {other}")),
    };
    let map = |s: u64| if fat { emmc::fat_to_user(s) } else { s };
    let mut f = std::fs::File::create(out).map_err(|e| format!("{out}: {e}"))?;
    let sparse = img.partition(part);
    const STEP: u64 = 8; // sectors per sparse page
    let mut s = first - first % STEP;
    let end = first + count;
    let mut buf = vec![0u8; STEP as usize * emmc::SECTOR];
    let mut written = 0u64;
    while s < end {
        let user = map(s);
        sparse.read(user * emmc::SECTOR as u64, &mut buf);
        if buf.iter().any(|&b| b != 0) {
            let lo = s.max(first);
            let skip = ((lo - s) as usize) * emmc::SECTOR;
            let n = ((end.min(s + STEP) - lo) as usize) * emmc::SECTOR;
            f.seek(SeekFrom::Start((lo - first) * emmc::SECTOR as u64))
                .and_then(|_| f.write_all(&buf[skip..skip + n]))
                .map_err(|e| e.to_string())?;
            written += n as u64;
        }
        s += STEP;
    }
    f.set_len(count * emmc::SECTOR as u64)
        .map_err(|e| e.to_string())?;
    println!(
        "{out}: {what}, {:#x} bytes ({written:#x} written, the rest holes)",
        count * emmc::SECTOR as u64
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        None => Err(USAGE.to_string()),
        Some("info") => match args.get(1) {
            Some(p) => EmmcImage::open(Path::new(p))
                .map_err(|e| e.to_string())
                .and_then(|img| describe(&img)),
            None => Err(USAGE.to_string()),
        },
        Some("build") => build(&args[1..]),
        Some("extract") => extract(&args[1..]),
        Some(_) => build(&args),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("opxy-mkemmc: {e}");
            ExitCode::FAILURE
        }
    }
}
