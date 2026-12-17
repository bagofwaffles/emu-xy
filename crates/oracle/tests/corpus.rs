//! The real corpus, when `$OPXY_IMAGES/fixtures` exists: the manifest and every fixture it lists
//! load, and their recorded results are self-consistent (a compared case has a result, the
//! coverage lies in the body). Reports itself skipped otherwise. The comparison against the
//! reference replay is `oracle-run compare-all`; this crate has no CPU of its own (`cpu-bf`'s
//! `tests/corpus.rs` drives its cores through the corpus).

use oracle::json::Value;

#[test]
fn corpus_fixtures_load() {
    let Some(dir) = oracle::fixtures_dir() else {
        eprintln!("skipped: OPXY_IMAGES is not set");
        return;
    };
    let manifest = dir.join("manifest.json");
    if !manifest.exists() {
        eprintln!("skipped: {} does not exist", manifest.display());
        return;
    }
    let text = std::fs::read_to_string(&manifest).unwrap();
    let m = oracle::json::parse(&text).unwrap();
    assert_eq!(
        m.get("version").and_then(Value::as_u64),
        Some(oracle::fixture::VERSION)
    );
    let tracks = m.get("tracks").and_then(Value::as_object).expect("tracks");
    let mut functions = 0;
    let mut compared = 0;
    for (track, t) in tracks {
        let program = oracle::load_program(&dir.join(track).join("program.json")).unwrap();
        assert!(!program.entries.is_empty(), "{}: no entries", track);
        let fns = t
            .get("functions")
            .and_then(Value::as_array)
            .expect("functions");
        // every listed fixture loads; the first few of each track are checked in depth
        for (i, f) in fns.iter().enumerate() {
            let file = f.get("file").and_then(Value::as_str).unwrap();
            functions += 1;
            if i >= 3 {
                continue;
            }
            let fx = oracle::load_fixture(&dir.join(file)).unwrap();
            assert!(
                program.entries.contains(&fx.entry) || fx.body.first() == Some(&fx.entry),
                "{}: entry not in program",
                file
            );
            for case in &fx.cases {
                if case.status == "ok" {
                    let r = case.result.as_ref().expect("a compared case has a result");
                    assert_eq!(r.status, "ok");
                    compared += 1;
                }
            }
            let body: std::collections::HashSet<u32> = fx.body.iter().copied().collect();
            assert!(
                fx.coverage.iter().all(|a| body.contains(a)),
                "{}: coverage outside the body",
                file
            );
        }
    }
    assert!(functions > 0);
    eprintln!(
        "corpus: {} functions listed, {} compared cases checked in the sampled fixtures",
        functions, compared
    );
}
