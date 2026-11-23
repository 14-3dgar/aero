#![cfg(feature = "script")]
//! Module scripts (fixtures/script/modules): graphs, cycles, ordering against
//! classic defer scripts and DOMContentLoaded, failures, dynamic import(),
//! top-level await, import maps and child realms; plus the classic script
//! loading fixes (subresource integrity, charset decoding).
use aero::script::{ScriptEngine, ScriptResult, ScriptView};
use std::time::Duration;

const BASE: &str = "file:///fixture/modules/";

fn fixture(url: &str) -> Option<Vec<u8>> {
    let name = url.strip_prefix(BASE)?;
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/script/modules/"
    );
    std::fs::read(format!("{path}{name}")).ok()
}

fn view(page: &str) -> ScriptView {
    ScriptView {
        url: Some(format!("{BASE}{page}")),
        ..Default::default()
    }
}

/// Runs a fixture page with the serial loader, recording fetched URLs.
fn run(engine: &ScriptEngine, page: &str, fetched: &mut Vec<String>) -> ScriptResult {
    let html = fixture(&format!("{BASE}{page}")).unwrap();
    engine
        .execute_html_in_view(
            &html,
            Duration::from_secs(5),
            view(page),
            Some(&mut |url| {
                fetched.push(url.to_owned());
                Ok(fixture(url))
            }),
        )
        .unwrap()
}

fn attribute(result: &ScriptResult, name: &str) -> String {
    let dump = result.document.dump();
    let start = dump
        .find(&format!("{name}=\""))
        .unwrap_or_else(|| panic!("{name} missing: {dump}"))
        + name.len()
        + 2;
    dump[start..start + dump[start..].find('"').unwrap()].to_owned()
}

/// SpiderMonkey initializes once per process, so one test drives the engine
/// through every case.
#[test]
fn module_scripts() {
    // Some sections use the createRealm test hook.
    let mut engine = ScriptEngine::with_limits(aero::script::ScriptLimits {
        test_hooks: true,
        ..Default::default()
    })
    .unwrap();
    module_graphs_cycles_private_fields_and_ordering(&engine);
    module_failures_fire_error_or_report(&engine);
    dynamic_import_top_level_await_and_import_maps(&engine);
    modules_with_the_concurrent_loader(&engine);
    inserted_modules_and_child_realms(&engine);
    classic_script_integrity_and_charsets(&engine);
    script_bases_late_failures_and_module_decoding(&engine);
    // Last: lowers the engine's resource limit.
    module_fetches_past_the_resource_limit(&mut engine);
}

/// In-memory resources under `BASE` for the cases below.
fn review_resource(url: &str) -> Option<Vec<u8>> {
    let mut utf16 = vec![0xFF, 0xFE];
    for unit in "document.documentElement.setAttribute('data-bom16', 'ran');".encode_utf16() {
        utf16.extend(unit.to_le_bytes());
    }
    Some(match url.strip_prefix(BASE)? {
        // A classic script and the functions it defines resolve import()
        // against the script's URL, not the document's.
        "sub/classic.js" => b"import('./dep.js').then(m => document.documentElement.setAttribute('data-classic-base', m.where));
            setTimeout(() => import('./dep.js').then(m => document.documentElement.setAttribute('data-classic-later', m.where)), 0);"
            .to_vec(),
        "sub/dep.js" => b"export const where = 'sub';".to_vec(),
        "dep.js" => b"export const where = 'root';".to_vec(),
        // ToString of the specifier allocates enough to collect.
        "sub/meta.js" => b"const seen = new Set();
            for (let i = 0; i < 40; i++) {
              seen.add(import.meta.resolve({ toString() {
                const junk = []; for (let j = 0; j < 5000; j++) junk.push('s' + j + {});
                return './x.js';
              } }));
            }
            document.documentElement.setAttribute('data-meta', [...seen].join(' '));"
            .to_vec(),
        "slow-syntax.js" => {
            std::thread::sleep(Duration::from_millis(150));
            b"let = ;".to_vec()
        }
        "slow-ok.js" => {
            std::thread::sleep(Duration::from_millis(400));
            b"export const ok = 1;".to_vec()
        }
        "bom8.js" => b"\xef\xbb\xbfdocument.documentElement.setAttribute('data-bom8', '\xc3\xa9');".to_vec(),
        "bom16.js" => utf16,
        _ => return None,
    })
}

fn script_bases_late_failures_and_module_decoding(engine: &ScriptEngine) {
    let html = br#"<!doctype html><html><body>
      <script src="sub/classic.js"></script>
      <script type="module" src="sub/meta.js"></script>
      <script type="module" src="bom8.js"></script>
      <script type="module" src="bom16.js"></script>
      <script>
        // A fails at once (missing.js); its parse error from slow-syntax.js
        // arrives later and must not reach B, created by A's error event.
        const a = document.createElement('script');
        a.type = 'module';
        a.textContent = "import './missing.js'; import './slow-syntax.js';";
        a.addEventListener('error', () => {
          const b = document.createElement('script');
          b.type = 'module';
          b.textContent = "import './slow-ok.js'; document.documentElement.setAttribute('data-b', 'ran');";
          document.body.append(b);
        });
        document.body.append(a);
      </script></body></html>"#;
    let mut loader = aero::script::resources::ThreadedResources::new(review_resource);
    let result = engine
        .execute_html_with_loader(
            html,
            Duration::from_secs(5),
            view("index.html"),
            &mut loader,
        )
        .unwrap();
    assert_eq!(attribute(&result, "data-classic-base"), "sub");
    assert_eq!(attribute(&result, "data-classic-later"), "sub");
    assert_eq!(
        attribute(&result, "data-meta"),
        "file:///fixture/modules/sub/x.js"
    );
    assert_eq!(attribute(&result, "data-b"), "ran");
    // Modules are always UTF-8: a UTF-8 BOM is stripped, a UTF-16 one is
    // not honoured (the source does not parse).
    assert_eq!(attribute(&result, "data-bom8"), "\u{e9}");
    assert!(!result.document.dump().contains("data-bom16"));
    let errors = result.errors.join("\n");
    assert_eq!(result.errors.len(), 2, "{errors}");
    assert!(
        errors.contains("file:///fixture/modules/bom16.js"),
        "{errors}"
    );
    assert!(
        errors.contains("module script graph failed to load: inline module"),
        "{errors}"
    );
}

fn module_fetches_past_the_resource_limit(engine: &mut ScriptEngine) {
    engine.set_limits(aero::script::ScriptLimits {
        script_resources: 4,
        ..engine.limits()
    });
    // Eight imports exceed the pending resource limit: the module fails
    // (`error`), the document does not.
    let imports: String = (0..8)
        .map(|index| format!("import './wide{index}.js';"))
        .collect();
    let html = r#"<!doctype html><html><body>
        <script type="module" src="wide.js"></script>
        <script>
          document.querySelector('script[src="wide.js"]').addEventListener('error', () =>
            document.documentElement.setAttribute('data-wide', 'error'));
        </script>
        <script>document.documentElement.setAttribute('data-after', 'ran')</script>
        </body></html>"#;
    let wide = imports.into_bytes();
    let result = engine
        .execute_html_in_view(
            html.as_bytes(),
            Duration::from_secs(5),
            view("index.html"),
            Some(&mut |url| {
                Ok(match url.strip_prefix(BASE).unwrap() {
                    "wide.js" => Some(wide.clone()),
                    _ => Some(b"export {};".to_vec()),
                })
            }),
        )
        .unwrap();
    assert_eq!(attribute(&result, "data-after"), "ran");
    assert_eq!(attribute(&result, "data-wide"), "error");
}

fn module_graphs_cycles_private_fields_and_ordering(engine: &ScriptEngine) {
    let mut fetched = Vec::new();
    let result = run(engine, "graph.html", &mut fetched);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    // Classic parser scripts run at once; deferred classic and module scripts
    // run in document order before DOMContentLoaded; a module evaluates once
    // per realm however many graphs import it; nomodule is skipped.
    assert_eq!(
        attribute(&result, "data-trace"),
        "parser-classic,defer-one,diamond-shared,diamond-left,diamond-right,diamond-main,\
         module-load-event,defer-two,cycle-b,inline-module,dcl,load"
    );
    assert_eq!(
        attribute(&result, "data-diamond"),
        "left:shared right:shared 1 file:///fixture/modules/diamond-main.js"
    );
    assert_eq!(
        attribute(&result, "data-inline"),
        "1 a+b b+a 5 red true false 1 true file:///fixture/modules/graph.html"
    );
    // Each module is fetched once, even when imported by several graphs.
    let mut unique = fetched.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), fetched.len(), "{fetched:?}");
    for name in [
        "diamond-shared.js",
        "cycle-a.js",
        "cycle-b.js",
        "private-class.js",
    ] {
        assert!(fetched.contains(&format!("{BASE}{name}")), "{fetched:?}");
    }
}

fn module_failures_fire_error_or_report(engine: &ScriptEngine) {
    let result = run(engine, "failures.html", &mut Vec::new());
    // A failed fetch anywhere in the graph (or a failed integrity check)
    // fires `error`; parse and resolution errors and evaluation exceptions
    // are reported and the element still fires `load`.
    assert_eq!(
        attribute(&result, "data-events"),
        "missing:error,dependency:error,syntax:load,bare:load,throws-ran,throws:load,\
         tampered:error,inline-after-failures"
    );
    let errors = result.errors.join("\n");
    for expected in [
        "module script graph failed to load: file:///fixture/modules/missing.js",
        "module script graph failed to load: file:///fixture/modules/imports-missing.js",
        "SyntaxError",
        "file:///fixture/modules/syntax-error.js:1",
        "Failed to resolve module specifier \"bare-package\"",
        "Error: module evaluation failed",
        "file:///fixture/modules/throws.js:2",
        "module script graph failed to load: file:///fixture/modules/diamond-left.js",
    ] {
        assert!(errors.contains(expected), "{expected}: {errors}");
    }
    assert!(!errors.contains("imports-missing-ran") && !errors.contains("bare-ran"));
    assert_eq!(result.errors.len(), 6, "{errors}");
}

fn dynamic_import_top_level_await_and_import_maps(engine: &ScriptEngine) {
    let result = run(engine, "dynamic.html", &mut Vec::new());
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    // The classic script's import() completes while the parser runs (the
    // serial loader answers at once); the TLA module suspends without
    // holding back the next deferred module or DOMContentLoaded.
    assert_eq!(
        attribute(&result, "data-trace"),
        "classic-import:target,tla-start,tla-imported:target,diamond-shared,diamond-left,\
         after-tla,dcl,tla-done:shared1"
    );
    assert_eq!(
        attribute(&result, "data-classic"),
        "target file:///fixture/modules/dynamic-target.js"
    );
    assert_eq!(
        attribute(&result, "data-mapped"),
        "target left:shared file:///fixture/modules/dynamic-target.js"
    );
    assert_eq!(attribute(&result, "data-dynamic-error"), "TypeError");
    assert_eq!(attribute(&result, "data-bare-error"), "TypeError");
}

fn modules_with_the_concurrent_loader(engine: &ScriptEngine) {
    for page in ["graph.html", "dynamic.html"] {
        let mut loader = aero::script::resources::ThreadedResources::new(fixture);
        let html = fixture(&format!("{BASE}{page}")).unwrap();
        let result = engine
            .execute_html_with_loader(&html, Duration::from_secs(5), view(page), &mut loader)
            .unwrap();
        assert!(result.errors.is_empty(), "{page}: {:?}", result.errors);
        let trace = attribute(&result, "data-trace");
        if page == "graph.html" {
            assert_eq!(
                trace,
                "parser-classic,defer-one,diamond-shared,diamond-left,diamond-right,\
                 diamond-main,module-load-event,defer-two,cycle-b,inline-module,dcl,load"
            );
        } else {
            // Completion order of the classic import() depends on the fetch.
            let position = |entry: &str| trace.split(',').position(|item| item == entry);
            assert!(position("tla-start") < position("after-tla"), "{trace}");
            assert!(position("after-tla") < position("dcl"), "{trace}");
            assert!(position("dcl") < position("tla-done:shared1"), "{trace}");
            assert!(position("classic-import:target").is_some(), "{trace}");
        }
    }
}

fn inserted_modules_and_child_realms(engine: &ScriptEngine) {
    let html = br#"<!doctype html><html><body><script>
      const root = document.documentElement;
      // A script-inserted module is async; inline modules have no load event.
      const inserted = document.createElement('script');
      inserted.type = 'module';
      inserted.src = 'dynamic-target.js';
      inserted.addEventListener('load', () => root.setAttribute('data-inserted', String(globalThis.targetEvaluations)));
      document.body.append(inserted);
      const inline = document.createElement('script');
      inline.type = 'module';
      inline.textContent = "import { value } from './dynamic-target.js'; document.documentElement.setAttribute('data-inline', value + ' ' + import.meta.url);";
      document.body.append(inline);
      // Child realms have their own module map and base URL.
      const child = globalThis[Symbol.for('aero.agent')].createRealm('file:///fixture/modules/child/index.html');
      const script = child.document.createElement('script');
      script.type = 'module';
      script.textContent = "import { value } from '../dynamic-target.js'; globalThis.childValue = [value, import.meta.url, globalThis === window, targetEvaluations].join(' ');";
      child.document.body.append(script);
      child.eval("import('../dynamic-target.js')").then(module => {
        root.setAttribute('data-child-import', [module.url, child.targetEvaluations, module.value].join(' '));
      });
      setTimeout(() => root.setAttribute('data-child', child.childValue), 50);
    </script></body></html>"#;
    let result = engine
        .execute_html_in_view(
            html,
            Duration::from_secs(5),
            view("index.html"),
            Some(&mut |url| Ok(fixture(url))),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(attribute(&result, "data-inserted"), "1");
    assert_eq!(
        attribute(&result, "data-inline"),
        "target file:///fixture/modules/index.html"
    );
    assert_eq!(
        attribute(&result, "data-child"),
        "target file:///fixture/modules/child/index.html true 1"
    );
    assert_eq!(
        attribute(&result, "data-child-import"),
        "file:///fixture/modules/dynamic-target.js 1 target"
    );
}

fn classic_script_integrity_and_charsets(engine: &ScriptEngine) {
    use base64::Engine;
    use sha2::Digest;
    let good = b"document.documentElement.setAttribute('data-good', 'ran')".to_vec();
    let digest = base64::engine::general_purpose::STANDARD.encode(sha2::Sha384::digest(&good));
    let html = format!(
        r#"<!doctype html><html><head>
        <script src="good.js" integrity="sha256-bogus sha384-{digest} unknown-abc"></script>
        <script src="bad.js" integrity="sha512-AAAA" id="bad" defer></script>
        <script>document.getElementById('bad').addEventListener('error', () => document.documentElement.setAttribute('data-bad', 'error'));</script>
        <script src="unknown.js" integrity="md5-AAAA"></script>
        <script src="latin.js" charset="windows-1252"></script>
        <script src="bom8.js" charset="windows-1252"></script>
        <script src="bom16.js"></script>
        <script src="plain.js"></script>
        </head></html>"#
    );
    let mut utf16 = vec![0xFF, 0xFE];
    for unit in
        "document.documentElement.setAttribute('data-utf16', '\u{fc}\u{1F600}')".encode_utf16()
    {
        utf16.extend(unit.to_le_bytes());
    }
    let result = engine
        .execute_html_in_view(
            html.as_bytes(),
            Duration::from_secs(5),
            view("index.html"),
            Some(&mut |url| {
                Ok(Some(match url.strip_prefix(BASE).unwrap() {
                    "good.js" => good.clone(),
                    "bad.js" => b"document.documentElement.setAttribute('data-bad', 'ran')".to_vec(),
                    "unknown.js" => b"document.documentElement.setAttribute('data-unknown', 'ran')".to_vec(),
                    "latin.js" => b"document.documentElement.setAttribute('data-latin', '\xe9')".to_vec(),
                    "bom8.js" => b"\xef\xbb\xbfdocument.documentElement.setAttribute('data-bom8', '\xc3\xa9')".to_vec(),
                    "bom16.js" => utf16.clone(),
                    "plain.js" => b"document.documentElement.setAttribute('data-plain', '\xc3\xa9\xff')".to_vec(),
                    other => panic!("unexpected {other}"),
                }))
            }),
        )
        .unwrap();
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(
        result.errors[0].contains("integrity check failed"),
        "{:?}",
        result.errors
    );
    assert_eq!(attribute(&result, "data-good"), "ran");
    assert_eq!(attribute(&result, "data-bad"), "error");
    assert_eq!(attribute(&result, "data-unknown"), "ran");
    assert_eq!(attribute(&result, "data-latin"), "\u{e9}");
    assert_eq!(attribute(&result, "data-bom8"), "\u{e9}");
    assert_eq!(attribute(&result, "data-utf16"), "\u{fc}\u{1F600}");
    assert_eq!(attribute(&result, "data-plain"), "\u{e9}\u{fffd}");
}
