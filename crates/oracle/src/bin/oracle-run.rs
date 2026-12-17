#![forbid(unsafe_code)]
//! `oracle-run`: the fixture tools.
//!
//!   oracle-run info <fixture.json>                      rules, case counts, coverage
//!   oracle-run compare <fixture.json> <results.json>    the oracle's verdict on a result file
//!                                                       (e.g. the reference replay); prints the
//!                                                       per-case lines and the summary; exit 1 on
//!                                                       any FAIL
//!   oracle-run compare-all <fixtures> <replays> [-q]    every <track>/<fn>.json under <fixtures>
//!                                                       against <replays>/<track>/<fn>.replay.json;
//!                                                       one line per function and a total
//!   oracle-run mutate <fixture.json> <out.json> [addr]  the negative control: the instruction word
//!                                                       at addr (default: the middle instruction of
//!                                                       the body) becomes NOP in the image
//!   oracle-run manifest <fixtures> [out.json]           write <fixtures>/manifest.json: functions,
//!                                                       case counts and the rules per track
//!
//! The runner itself (driving a `FixtureCpu`) is the library's `report::run_fixture`; no CPU
//! implementation exists in this workspace yet, so the binary offers the comparison tools only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use oracle::fixture::VERSION;
use oracle::json::{self, Value};
use oracle::report::compare_results;
use oracle::{load_fixture, load_results};

fn usage() -> ExitCode {
    eprintln!(
        "usage: oracle-run info|compare|compare-all|mutate|manifest ... (see the source header)"
    );
    ExitCode::from(2)
}

fn info(path: &Path) -> Result<(), String> {
    let fx = load_fixture(path)?;
    println!(
        "function {} entry {:08x} track {} program {}",
        fx.function, fx.entry, fx.track, fx.program
    );
    let compared = fx.cases.iter().filter(|c| c.status == "ok").count();
    println!(
        "cases {} compared {} skipped {}",
        fx.cases.len(),
        compared,
        fx.cases.len() - compared
    );
    println!(
        "body {} instructions, recorded coverage {}",
        fx.body.len(),
        fx.coverage.len()
    );
    println!(
        "image {} ranges, {} bytes",
        fx.image.len(),
        fx.image.iter().map(|r| r.bytes.len()).sum::<usize>()
    );
    let mut keys: Vec<String> = fx
        .rules
        .raw
        .as_object()
        .map(|m| {
            m.keys()
                .filter(|k| !matches!(k.as_str(), "callee_args" | "spin_regs"))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    keys.sort();
    println!("rules {}", keys.join(" "));
    println!("defaults applied {}", fx.rules.defaults_applied.join(" "));
    let mut skips: BTreeMap<String, usize> = BTreeMap::new();
    for c in &fx.cases {
        if c.status != "ok" {
            *skips.entry(c.status.clone()).or_default() += 1;
        }
    }
    for (s, n) in skips {
        println!("skip {} x {}", n, s);
    }
    Ok(())
}

fn compare(fx_path: &Path, res_path: &Path, quiet: bool) -> Result<bool, String> {
    let fx = load_fixture(fx_path)?;
    let rf = load_results(res_path)?;
    let rep = compare_results(&fx, &rf);
    if !quiet {
        for l in &rep.lines {
            println!("{}", l);
        }
    }
    println!(
        "{}: {} (recorded cov={})",
        fx.function,
        rep.summary(),
        rep.recorded_cov
    );
    Ok(rep.ok())
}

fn list_fixtures(root: &Path) -> Result<Vec<(String, String, PathBuf)>, String> {
    let mut out = Vec::new();
    let mut tracks: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| format!("{}: {}", root.display(), e))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    tracks.sort();
    for t in tracks {
        let track = t
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let mut files: Vec<PathBuf> = std::fs::read_dir(&t)
            .map_err(|e| format!("{}: {}", t.display(), e))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.extension().map(|x| x == "json").unwrap_or(false)
                    && p.file_name().map(|n| n != "program.json").unwrap_or(false)
            })
            .collect();
        files.sort();
        for f in files {
            let fn_name = f
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            out.push((track.clone(), fn_name, f));
        }
    }
    Ok(out)
}

fn compare_all(fx_root: &Path, rep_root: &Path, quiet: bool) -> Result<bool, String> {
    let (mut functions, mut passed, mut pass, mut fail, mut skip, mut cfault, mut missing) =
        (0, 0, 0, 0, 0, 0, 0);
    let mut bad: Vec<String> = Vec::new();
    for (track, name, path) in list_fixtures(fx_root)? {
        functions += 1;
        let res_path = rep_root.join(&track).join(format!("{}.replay.json", name));
        if !res_path.exists() {
            missing += 1;
            bad.push(format!("{}/{}: no replay result", track, name));
            continue;
        }
        let fx = load_fixture(&path)?;
        let rf = load_results(&res_path)?;
        let rep = compare_results(&fx, &rf);
        pass += rep.pass;
        fail += rep.fail;
        skip += rep.skip;
        cfault += rep.cfault;
        if rep.ok() {
            passed += 1;
        } else {
            bad.push(format!("{}/{}: {}", track, name, rep.summary()));
            if !quiet {
                for l in rep.lines.iter().filter(|l| l.contains("\tFAIL\t")).take(3) {
                    bad.push(format!("    {}", l));
                }
            }
        }
        if !quiet {
            println!(
                "{}/{}: {} (recorded cov={})",
                track,
                name,
                rep.summary(),
                rep.recorded_cov
            );
        }
    }
    for b in &bad {
        println!("{}", b);
    }
    println!(
        "total: functions={} reproduced={} failed={} missing={} cases: pass={} fail={} skip={} cfault={}",
        functions,
        passed,
        functions - passed - missing,
        missing,
        pass,
        fail,
        skip,
        cfault
    );
    Ok(passed == functions)
}

/// The negative control: replace one 16-bit instruction word of the function's body with NOP
/// (0x0000) in the fixture's image, so a replay runs different code. Without an address, the
/// first body instruction from the middle on that is not already a NOP. Returns the address.
fn mutate(fx_path: &Path, out: &Path, addr: Option<u32>) -> Result<u32, String> {
    let text = std::fs::read_to_string(fx_path).map_err(|e| e.to_string())?;
    let mut v = json::parse(&text)?;
    let fx = oracle::fixture::parse_fixture(&v)?;
    let candidates: Vec<u32> = match addr {
        Some(a) => vec![a],
        None => fx.body[fx.body.len() / 2..].to_vec(),
    };
    let Value::Object(top) = &mut v else {
        return Err("not an object".into());
    };
    let Some(Value::Array(image)) = top.get_mut("image") else {
        return Err("no image".into());
    };
    for target in candidates {
        for rg in image.iter_mut() {
            let Value::Object(m) = rg else { continue };
            let base = u32::from_str_radix(m.get("addr").and_then(Value::as_str).unwrap_or(""), 16)
                .map_err(|e| e.to_string())?;
            let mut bytes = json::hex_bytes(m.get("hex").and_then(Value::as_str).unwrap_or(""))?;
            if target >= base && (target as usize + 2) <= base as usize + bytes.len() {
                let i = (target - base) as usize;
                if bytes[i] == 0 && bytes[i + 1] == 0 {
                    break; // already a NOP: try the next candidate
                }
                bytes[i] = 0;
                bytes[i + 1] = 0;
                m.insert("hex".into(), Value::String(json::to_hex(&bytes)));
                std::fs::write(out, v.to_json()).map_err(|e| e.to_string())?;
                return Ok(target);
            }
        }
    }
    Err("no body instruction in the image that is not already a NOP".into())
}

fn manifest(root: &Path, out: Option<&Path>) -> Result<(), String> {
    let mut tracks: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let (mut functions, mut cases, mut compared) = (0u64, 0u64, 0u64);
    for (track, name, path) in list_fixtures(root)? {
        let fx = load_fixture(&path)?;
        let ok = fx.cases.iter().filter(|c| c.status == "ok").count() as u64;
        functions += 1;
        cases += fx.cases.len() as u64;
        compared += ok;
        let mut rules: Vec<Value> = fx
            .rules
            .raw
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(k, v)| {
                        !matches!(
                            k.as_str(),
                            "callee_args"
                                | "spin_regs"
                                | "defaults_applied"
                                | "blob_range"
                                | "rom_entries"
                                | "max_steps"
                                | "ret_bits"
                        ) && !matches!(v, Value::Bool(false))
                    })
                    .map(|(k, _)| Value::String(k.clone()))
                    .collect()
            })
            .unwrap_or_default();
        rules.sort_by_key(|a| a.to_json());
        let mut m = BTreeMap::new();
        m.insert("function".into(), Value::String(name.clone()));
        m.insert("entry".into(), Value::String(format!("{:08x}", fx.entry)));
        m.insert(
            "file".into(),
            Value::String(format!("{}/{}.json", track, name)),
        );
        m.insert("cases".into(), Value::Number(fx.cases.len() as f64));
        m.insert("compared".into(), Value::Number(ok as f64));
        m.insert("body_instrs".into(), Value::Number(fx.body.len() as f64));
        m.insert("coverage".into(), Value::Number(fx.coverage.len() as f64));
        m.insert("rules".into(), Value::Array(rules));
        tracks.entry(track).or_default().push(Value::Object(m));
    }
    let mut top = BTreeMap::new();
    top.insert("version".into(), Value::Number(VERSION as f64));
    top.insert("functions".into(), Value::Number(functions as f64));
    top.insert("cases".into(), Value::Number(cases as f64));
    top.insert("compared".into(), Value::Number(compared as f64));
    let mut tv = BTreeMap::new();
    for (t, fns) in tracks {
        let mut m = BTreeMap::new();
        m.insert(
            "program".into(),
            Value::String(format!("{}/program.json", t)),
        );
        m.insert("functions".into(), Value::Array(fns));
        tv.insert(t, Value::Object(m));
    }
    top.insert("tracks".into(), Value::Object(tv));
    let text = Value::Object(top).to_json();
    let out = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join("manifest.json"));
    std::fs::write(&out, text).map_err(|e| format!("{}: {}", out.display(), e))?;
    println!(
        "manifest: {} functions, {} cases ({} compared) -> {}",
        functions,
        cases,
        compared,
        out.display()
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let quiet = args.iter().any(|a| a == "-q");
    let args: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "-q")
        .collect();
    let r: Result<bool, String> = match args.as_slice() {
        ["info", f] => info(Path::new(f)).map(|_| true),
        ["compare", f, r] => compare(Path::new(f), Path::new(r), quiet),
        ["compare-all", f, r] => compare_all(Path::new(f), Path::new(r), quiet),
        ["mutate", f, o] => mutate(Path::new(f), Path::new(o), None).map(|a| {
            println!("mutated {:08x} -> NOP", a);
            true
        }),
        ["mutate", f, o, a] => u32::from_str_radix(a.trim_start_matches("0x"), 16)
            .map_err(|e| e.to_string())
            .and_then(|a| mutate(Path::new(f), Path::new(o), Some(a)))
            .map(|a| {
                println!("mutated {:08x} -> NOP", a);
                true
            }),
        ["manifest", f] => manifest(Path::new(f), None).map(|_| true),
        ["manifest", f, o] => manifest(Path::new(f), Some(Path::new(o))).map(|_| true),
        _ => return usage(),
    };
    match r {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("oracle-run: {}", e);
            ExitCode::from(2)
        }
    }
}
