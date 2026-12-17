//! Acceptance test (c): hand-written assembler snippets covering every instruction group. The
//! fixtures (`tests/asm/*.expect`) hold the bytes `bfin-elf-as` produced for each source line
//! and the expected text; this test decodes the bytes and compares with the text. A second test
//! checks the fixtures are current when the GNU assembler is reachable (skipped otherwise); with
//! `WP10_REGEN=1` it rewrites them.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::normalise;
use cpu_bf::decode::{decode, format_insn};

fn asm_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/asm")
}

/// (source line, expected text) for every instruction line of a `.s` file.
fn lines(src: &str) -> Vec<(String, String)> {
    let mut v = Vec::new();
    for l in src.lines() {
        let t = l.trim();
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        let (code, expect) = match t.split_once("// expect:") {
            Some((c, e)) => {
                let e = e.trim();
                // drop a trailing parenthesised note "  (...)" after the expected text
                let e = match e.find("  (") {
                    Some(i) => &e[..i],
                    None => e,
                };
                (c.trim().to_string(), e.trim().to_string())
            }
            None => (t.to_string(), t.to_string()),
        };
        v.push((code, expect));
    }
    v
}

/// Parsed fixture lines: (bytes, expected text, source line).
fn fixture(path: &Path) -> Vec<(Vec<u8>, String)> {
    let s = std::fs::read_to_string(path).unwrap();
    s.lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (hex, text) = l.split_once('\t').expect("fixture line");
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            (bytes, text.to_string())
        })
        .collect()
}

#[test]
fn snippets_decode() {
    let mut failures = Vec::new();
    let mut n = 0;
    let mut files = 0;
    for e in std::fs::read_dir(asm_dir()).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "expect") {
            continue;
        }
        files += 1;
        for (bytes, expect) in fixture(&p) {
            n += 1;
            let got = match decode(&bytes) {
                Ok(i) if usize::from(i.len) == bytes.len() => format_insn(&i, 0),
                Ok(i) => format!(
                    "<length {} for {} bytes> {}",
                    i.len,
                    bytes.len(),
                    format_insn(&i, 0)
                ),
                Err(e) => format!("<{e:?}>"),
            };
            if normalise(&got) != normalise(&expect) {
                failures.push(format!(
                    "{}: {:02x?}: expected `{expect}`, got `{got}`",
                    p.file_name().unwrap().to_string_lossy(),
                    bytes
                ));
            }
        }
    }
    assert!(files >= 10, "fixtures missing");
    assert!(
        failures.is_empty(),
        "{} of {n} snippets differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
    eprintln!("{n} snippets in {files} files decode as expected");
}

fn tool(name: &str) -> Option<PathBuf> {
    let od = common::objdump()?;
    let p = od.with_file_name(format!("bfin-elf-{name}"));
    p.is_file().then_some(p)
}

/// Assemble one line on its own and return its bytes: the `.text` contents up to the label
/// placed after the line (the section itself is padded to a multiple of 4 bytes).
fn assemble(tools: &Tools, line: &str, tmp: &Path) -> Result<Vec<u8>, String> {
    let s = tmp.join("line.s");
    let o = tmp.join("line.o");
    let b = tmp.join("line.bin");
    std::fs::write(&s, format!("{line}\nwp10_end:\n")).unwrap();
    let run = |c: &mut Command| -> Result<Vec<u8>, String> {
        let out = c.output().unwrap();
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(String::from_utf8_lossy(&out.stderr).to_string())
        }
    };
    run(Command::new(&tools.as_).arg("-o").arg(&o).arg(&s))?;
    run(Command::new(&tools.objcopy)
        .args(["-O", "binary", "-j", ".text"])
        .arg(&o)
        .arg(&b))?;
    let syms = String::from_utf8_lossy(&run(Command::new(&tools.nm).arg(&o))?).to_string();
    let end = syms
        .lines()
        .find(|l| l.ends_with(" wp10_end"))
        .and_then(|l| usize::from_str_radix(l.split_whitespace().next()?, 16).ok())
        .ok_or("no end label")?;
    let mut bytes = std::fs::read(&b).unwrap();
    bytes.truncate(end);
    Ok(bytes)
}

struct Tools {
    as_: PathBuf,
    objcopy: PathBuf,
    nm: PathBuf,
}

#[test]
fn snippets_fixtures_current() {
    let (Some(as_), Some(objcopy), Some(nm)) = (tool("as"), tool("objcopy"), tool("nm")) else {
        eprintln!("SKIPPED: bfin-elf-as / objcopy / nm not found (set BFIN_OBJDUMP)");
        return;
    };
    let tools = Tools { as_, objcopy, nm };
    let regen = std::env::var("WP10_REGEN").is_ok();
    let tmp =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("wp10-asm-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut stale = Vec::new();
    for e in std::fs::read_dir(asm_dir()).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "s") {
            continue;
        }
        let src = std::fs::read_to_string(&p).unwrap();
        let mut out = String::new();
        for (code, expect) in lines(&src) {
            let bytes = assemble(&tools, &code, &tmp)
                .unwrap_or_else(|e| panic!("{}: `{code}`: {e}", p.display()));
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            out += &format!("{hex}\t{expect}\n");
        }
        let fx = p.with_extension("expect");
        if regen {
            std::fs::write(&fx, &out).unwrap();
        } else if std::fs::read_to_string(&fx).ok().as_deref() != Some(out.as_str()) {
            stale.push(fx.display().to_string());
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(
        stale.is_empty(),
        "fixtures out of date (WP10_REGEN=1 to rewrite): {stale:?}"
    );
}
