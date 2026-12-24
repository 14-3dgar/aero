#![cfg(feature = "script")]
//! Runs `aero-speedometer` against a local Speedometer 3.1 checkout. Ignored by
//! default; run with
//! `AERO_SPEEDOMETER=/path/to/speedometer-3.1 cargo test --features script --test speedometer -- --ignored`.
use std::{path::PathBuf, process::Command};

fn corpus() -> Option<PathBuf> {
    let Some(root) = std::env::var_os("AERO_SPEEDOMETER") else {
        eprintln!("AERO_SPEEDOMETER is not set; skipping");
        return None;
    };
    Some(PathBuf::from(root))
}

#[test]
#[ignore = "needs a local Speedometer 3.1 checkout in AERO_SPEEDOMETER"]
fn todomvc_es5_loads_and_reports_located_errors() {
    let Some(root) = corpus() else {
        return;
    };
    let app = root.join("resources/todomvc/vanilla-examples/javascript-es5/dist");
    let output = Command::new(env!("CARGO_BIN_EXE_aero-speedometer"))
        .args(["--root".as_ref(), app.as_os_str()])
        .args(["--url", "index.html", "--max-seconds", "5"])
        .args([
            "--dump",
            "document.querySelectorAll('section, footer').length",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        summary["url"]
            .as_str()
            .unwrap()
            .ends_with("/javascript-es5/dist/index.html")
    );
    assert!(summary["dump"].as_u64().unwrap() > 0, "{summary:#}");
    // Every uncaught error names its source file and line.
    for error in summary["errors"].as_array().unwrap() {
        let error = error.as_str().unwrap();
        assert!(error.lines().next().unwrap().contains(".js:"), "{error}");
    }
}

/// End-to-end Speedometer check: every default suite in one run reaches `#summary` with a finite
/// score, no uncaught errors and a positive total per suite.
#[test]
#[ignore = "needs a local Speedometer 3.1 checkout in AERO_SPEEDOMETER; takes minutes"]
fn all_default_suites_complete() {
    let Some(root) = corpus() else {
        return;
    };
    let dump = "({result: document.querySelector('#result-number')?.textContent, \
        metrics: Object.fromEntries(Object.entries(benchmarkClient.metrics||{}).map(([k,v])=>[k,v.mean]))})";
    let output = Command::new(env!("CARGO_BIN_EXE_aero-speedometer"))
        .args(["--root".as_ref(), root.as_os_str()])
        .args(["index.html?iterationCount=1&startAutomatically"])
        .args(["--max-seconds", "1800"])
        .args([
            "--until",
            "(document.querySelector('#result-number')?.textContent||'').length>0",
        ])
        .args(["--dump", dump])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["untilReached"], true, "{summary:#}");
    assert_eq!(
        summary["errors"].as_array().unwrap().len(),
        0,
        "{summary:#}"
    );
    let metrics = summary["dump"]["metrics"].as_object().unwrap();
    let score = metrics["Score"].as_f64().unwrap();
    assert!(score.is_finite() && score > 0., "{summary:#}");
    let suites: Vec<_> = metrics
        .iter()
        .filter(|(name, _)| {
            !name.contains('/')
                && !matches!(name.as_str(), "Score" | "Geomean")
                && !name.starts_with("Iteration-")
        })
        .collect();
    assert_eq!(suites.len(), 20, "{summary:#}");
    for (name, total) in suites {
        assert!(total.as_f64().unwrap() > 0., "{name}: {total}");
    }
}
