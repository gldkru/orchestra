//! Regression lock: exact metrics of named scenarios. Any change to the
//! algorithm shows up as a diff here; re-bless deliberately with
//! `ORCHESTRA_BLESS=1 cargo test -p orchestra-core --test golden` and explain
//! the metric movement in the commit.

use orchestra_core::sim::presets::named;
use orchestra_core::sim::run;
use std::path::PathBuf;

fn check(name: &str, seed: u64, n: usize) {
    let sc = named(name, seed, n).expect("scenario");
    let (_, m) = run(&sc).unwrap_or_else(|e| panic!("{name}: {e}"));
    let got = serde_json::to_string_pretty(&m).unwrap() + "\n";
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/golden/{}-s{seed}.json", sc.name));
    if std::env::var_os("ORCHESTRA_BLESS").is_some() {
        std::fs::write(&path, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing {}; run with ORCHESTRA_BLESS=1", path.display()));
    assert!(want == got, "{} changed:\n--- want\n{want}\n--- got\n{got}", path.display());
}

#[test]
fn golden_chaos() {
    check("chaos", 7, 120);
}

#[test]
fn golden_steady() {
    check("steady", 1, 60);
}

#[test]
fn golden_dag() {
    check("dag", 3, 200);
}
