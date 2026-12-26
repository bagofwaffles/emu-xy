//! `cli::fetch` against a fake release on 127.0.0.1 (no network): a release is downloaded,
//! checked and installed with its record; the same release again downloads nothing; a newer one
//! replaces it; a hash that does not match, or an image that is no LDR stream, installs nothing.

#[path = "support/fake_release.rs"]
mod fake_release;

use fake_release::{serve, sums_for, Release};
use std::path::PathBuf;

/// A small LDR stream standing in for waffle-boot: one code block, then FINAL.
fn tiny_ldr(fill: u8) -> Vec<u8> {
    use images::ldr::{flags, BlockHeader};
    let h = |f: u16, count: u32| {
        BlockHeader {
            flags: f | 4,
            addr: 0x11a0_0000,
            count,
            arg: 0,
        }
        .encode()
    };
    let mut v = h(0, 4).to_vec();
    v.extend([fill; 4]);
    v.extend(h(flags::FINAL, 0));
    v
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cli-fetch-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn fetch(url: &str, dir: &std::path::Path) -> Result<cli::fetch::Fetched, String> {
    let mut seen = Vec::new();
    let r = cli::fetch::fetch_latest(url, dir, &mut |p| seen.push(p));
    assert_eq!(seen.first(), Some(&cli::fetch::Progress::Asking));
    r
}

#[test]
fn a_release_is_installed_then_kept_then_replaced_by_a_newer_one() {
    let dir = tmp("install");
    let one = tiny_ldr(1);
    let url = serve(Release {
        tag: "v1.0.0".into(),
        image: one.clone(),
        sums: Some(sums_for(&one)),
    });
    let f = fetch(&url, &dir).unwrap();
    assert!(f.updated);
    assert_eq!(f.installed.tag, "v1.0.0");
    assert_eq!(
        f.installed.sha256,
        cli::release::hex(&cli::release::sha256(&one))
    );
    assert_eq!(std::fs::read(&f.installed.path).unwrap(), one);
    assert_eq!(board::boot::installed_in(&dir), Some(f.installed.clone()));
    // the same release again: nothing downloaded
    let again = fetch(&url, &dir).unwrap();
    assert!(!again.updated, "{}", again.describe());
    // a newer release replaces it
    let two = tiny_ldr(2);
    let url2 = serve(Release {
        tag: "v1.1.0".into(),
        image: two.clone(),
        sums: Some(sums_for(&two)),
    });
    let f2 = fetch(&url2, &dir).unwrap();
    assert!(f2.updated);
    let i = board::boot::installed_in(&dir).unwrap();
    assert_eq!(
        (i.tag.as_str(), std::fs::read(&i.path).unwrap()),
        ("v1.1.0", two)
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_release_without_sums_is_installed_with_its_computed_hash() {
    let dir = tmp("nosums");
    let one = tiny_ldr(3);
    let url = serve(Release {
        tag: "v2".into(),
        image: one.clone(),
        sums: None,
    });
    let f = fetch(&url, &dir).unwrap();
    assert_eq!(
        f.installed.sha256,
        cli::release::hex(&cli::release::sha256(&one))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_wrong_hash_or_a_bad_image_installs_nothing() {
    let dir = tmp("bad");
    let one = tiny_ldr(4);
    let url = serve(Release {
        tag: "v3".into(),
        image: one.clone(),
        sums: Some(sums_for(b"something else")),
    });
    let e = fetch(&url, &dir).unwrap_err();
    assert!(e.contains("SHA-256"), "{e}");
    assert_eq!(board::boot::installed_in(&dir), None);
    let junk = b"not an LDR stream".to_vec();
    let url = serve(Release {
        tag: "v4".into(),
        image: junk.clone(),
        sums: Some(sums_for(&junk)),
    });
    let e = fetch(&url, &dir).unwrap_err();
    assert!(e.contains("not installed"), "{e}");
    assert_eq!(board::boot::installed_in(&dir), None);
    let e = fetch("http://127.0.0.1:1/latest", &dir).unwrap_err();
    assert!(e.contains("127.0.0.1:1"), "{e}");
}
