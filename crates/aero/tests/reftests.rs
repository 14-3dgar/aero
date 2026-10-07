//! Runs the reftests listed in `fixtures/reftests/*/MANIFEST`: each test and its
//! `<link rel=match>` reference must rasterize to identical pixels.
use aero::{parser, render};
use std::{fs, path::Path};

const WIDTH: u32 = 400;
const HEIGHT: u32 = 300;

fn render(path: &Path) -> image::RgbaImage {
    let html = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let doc = parser::parse(&html).unwrap();
    let list = render::layout_viewport(&doc, WIDTH, HEIGHT).unwrap();
    render::rasterize(&list, HEIGHT, 0.).unwrap()
}

fn reference_of(test: &Path) -> String {
    let html = fs::read_to_string(test).unwrap();
    let start = html
        .find("rel=match href=")
        .unwrap_or_else(|| panic!("{} has no <link rel=match href=...>", test.display()));
    html[start + "rel=match href=".len()..]
        .split(['>', ' ', '"'])
        .find(|s| !s.is_empty())
        .unwrap()
        .to_owned()
}

#[test]
fn reftests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/reftests");
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("reftest-failures");
    let mut failures = Vec::new();
    let (mut passed, mut known, mut skipped) = (0, 0, 0);
    for suite in fs::read_dir(&root).unwrap() {
        let dir = suite.unwrap().path();
        let Ok(manifest) = fs::read_to_string(dir.join("MANIFEST")) else {
            continue;
        };
        for line in manifest.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.splitn(3, ' ');
            let (name, expectation) = (parts.next().unwrap(), parts.next().unwrap_or("pass"));
            if expectation == "skip" {
                skipped += 1;
                continue;
            }
            let test = dir.join(name);
            let reference = dir.join(reference_of(&test));
            let (a, b) = (render(&test), render(&reference));
            let matches = a == b;
            match (expectation, matches) {
                ("pass", true) => passed += 1,
                ("fail", false) => known += 1,
                (expected, _) => {
                    fs::create_dir_all(&out).unwrap();
                    let stem = name.trim_end_matches(".html");
                    a.save(out.join(format!("{stem}.png"))).unwrap();
                    b.save(out.join(format!("{stem}-ref.png"))).unwrap();
                    failures.push(format!(
                        "{}/{name}: expected {expected}, matched={matches}",
                        dir.display()
                    ));
                }
            }
        }
    }
    println!("reftests: {passed} passed, {known} known failures, {skipped} skipped");
    assert!(
        failures.is_empty(),
        "unexpected results (images in {}):\n{}",
        out.display(),
        failures.join("\n")
    );
}
