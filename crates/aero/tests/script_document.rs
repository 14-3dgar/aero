#![cfg(feature = "script")]
use aero::{parser, script::ScriptEngine};
use std::time::Duration;

#[test]
fn real_dom_mutation_microtasks_realm_reset_and_runaway_recovery() {
    let mut engine = ScriptEngine::new().unwrap();
    benchmark_profile_limits(&mut engine);
    let result = engine.execute_html_in_view(
        br#"<!doctype html><body><script>
        if (innerWidth !== 720 || innerHeight !== 310 || scrollY !== 25 || pageYOffset !== 25 || scrollX !== 0 || pageXOffset !== 0) throw Error('initial view');
        document.body.setAttribute('data-view', innerWidth + 'x' + innerHeight);
        </script>"#,
        Duration::from_secs(2),
        aero::script::ScriptView {width:720, height:310, scroll_y:25., ..Default::default()},
        None,
    ).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-view=\"720x310\""));
    assert!(
        engine
            .execute_html_in_view(
                b"<script>throw Error('invalid view ran')</script>",
                Duration::from_secs(1),
                aero::script::ScriptView {
                    width: 0,
                    ..Default::default()
                },
                None
            )
            .is_err()
    );

    let fixture_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/script")
        .canonicalize()
        .unwrap();
    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/view.html"),
            Duration::from_secs(3),
            aero::script::ScriptView {
                width: 640,
                height: 320,
                url: aero::subresource::file_url(&fixture_root.join("view.html")),
                ..Default::default()
            },
            Some(&mut |url| Ok(aero::subresource::fetch_local(&fixture_root, url))),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let result_node = result.document.get_element_by_id("result").unwrap();
    assert_eq!(result.document.text_content(result_node), "PASS: 640 × 320");
    assert!(result.document.dump().contains("data-animation=\"true\""));

    // Matching links/imports are supplied before blocking scripts; trailing sheets
    // are supplied before deferred evaluation. Refused links are cached as such.
    let mut fetched = Vec::new();
    let result = engine.execute_html_in_view(
        br#"<!doctype html><head><base href='assets/'>
        <link rel=stylesheet href=main.css><link rel=stylesheet href=missing.css>
        <link rel=stylesheet href=wide.css media='(min-width: 1000px)'>
        <script src=blocking.js></script><script src=deferred.js defer></script>
        <link rel=stylesheet href=trailing.css></head><body><p id=result>before</p>"#,
        Duration::from_secs(3),
        aero::script::ScriptView {width:720, height:310, url:Some("file:///fixture/index.html".into()), ..Default::default()},
        Some(&mut |url| {
            fetched.push(url.to_owned());
            Ok(match url.rsplit('/').next().unwrap() {
                "main.css" => Some(b"@import 'nested.css'; body {color:red}".to_vec()),
                "nested.css" => Some(b"@import 'missing.css'; p {color:blue}".to_vec()),
                "missing.css" => None,
                "blocking.js" => Some(b"if(innerWidth!==720 || document.getElementById('result')) throw Error('blocking view/parser state'); globalThis.firstView=innerWidth;".to_vec()),
                "deferred.js" => Some(b"if(firstView!==720 || innerHeight!==310 || document.readyState!=='interactive') throw Error('deferred view'); document.getElementById('result').textContent='view deferred PASS';".to_vec()),
                "trailing.css" => Some(b"p {font-size:20px}".to_vec()),
                other => panic!("unexpected resource {other}"),
            })
        }),
    ).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        fetched,
        [
            "main.css",
            "missing.css",
            "nested.css",
            "blocking.js",
            "deferred.js",
            "trailing.css"
        ]
        .map(|name| format!("file:///fixture/assets/{name}"))
    );
    assert!(result.document.dump().contains("view deferred PASS"));

    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/geometry.html"),
            Duration::from_secs(3),
            aero::script::ScriptView {
                width: 640,
                height: 320,
                url: Some("file:///fixture/geometry.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                assert_eq!(url, "file:///fixture/geometry.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/geometry.js").to_vec(),
                ))
            }),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .dump()
            .contains("data-geometry=\"complete\"")
    );

    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/computed.html"),
            Duration::from_secs(4),
            aero::script::ScriptView {
                width: 640,
                height: 320,
                url: Some("file:///fixture/computed.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                assert_eq!(url, "file:///fixture/computed.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/computed.js").to_vec(),
                ))
            }),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .dump()
            .contains("data-computed=\"complete\"")
    );

    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/shadow.html"),
            Duration::from_secs(4),
            aero::script::ScriptView {
                url: Some("file:///fixture/shadow.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                let source = match url.strip_prefix("file:///fixture/").unwrap() {
                    "shadow.js" => include_bytes!("../../../fixtures/script/shadow.js").as_slice(),
                    "shadow-parser.js" => {
                        include_bytes!("../../../fixtures/script/shadow-parser.js").as_slice()
                    }
                    "shadow-deferred.js" => {
                        include_bytes!("../../../fixtures/script/shadow-deferred.js").as_slice()
                    }
                    other => panic!("unexpected shadow resource {other}"),
                };
                Ok(Some(source.to_vec()))
            }),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-shadow=\"complete\""));
    assert!(
        result
            .document
            .dump()
            .contains("data-shadow-deferred=\"complete\"")
    );

    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/shadow-events.html"),
            Duration::from_secs(4),
            aero::script::ScriptView {
                url: Some("file:///fixture/shadow-events.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                assert_eq!(url, "file:///fixture/shadow-events.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/shadow-events.js").to_vec(),
                ))
            }),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .dump()
            .contains("data-shadow-events=\"complete\"")
    );

    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/slotchange.html"),
            Duration::from_secs(4),
            aero::script::ScriptView {
                url: Some("file:///fixture/slotchange.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                assert_eq!(url, "file:///fixture/slotchange.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/slotchange.js").to_vec(),
                ))
            }),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .dump()
            .contains("data-slotchange=\"complete\""),
        "{}",
        result.document.dump()
    );

    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/abort.html"),
            Duration::from_secs(4),
            aero::script::ScriptView {
                url: Some("file:///fixture/abort.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                assert_eq!(url, "file:///fixture/abort.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/abort.js").to_vec(),
                ))
            }),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result.document.dump().contains("data-abort=\"complete\""),
        "{}",
        result.document.dump()
    );
    assert!(
        result
            .document
            .dump()
            .contains("data-abort-readd-kept=\"true\"")
    );
    assert!(
        result
            .document
            .dump()
            .contains("data-abort-once-readd-kept=\"true\"")
    );
    let result = engine.execute_html(br#"<!doctype html><body><script>
      const source = new AbortController(), dependent = AbortSignal.any([source.signal]);
      source.signal.onabort = {};
      source.signal.addEventListener('abort', () => {document.body.setAttribute('data-after-error','yes')});
      dependent.onabort = () => {document.body.setAttribute('data-dependent','yes')};
      source.abort('reason');
    </script>"#, Duration::from_secs(2)).unwrap();
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].contains("TypeError"));
    assert!(result.document.dump().contains("data-after-error=\"yes\""));
    assert!(result.document.dump().contains("data-dependent=\"yes\""));

    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/dynamic.html"),
            Duration::from_secs(4),
            aero::script::ScriptView {
                url: Some("file:///fixture/dynamic.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                assert_eq!(url, "file:///fixture/dynamic.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/dynamic.js").to_vec(),
                ))
            }),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result.document.dump().contains("data-dynamic=\"complete\""),
        "{}",
        result.document.dump()
    );

    assert!(
        result
            .document
            .dump()
            .contains("data-dynamic-character-prepared=\"true\"")
    );
    assert!(
        result
            .document
            .dump()
            .contains("data-dynamic-removal-parent=\"none\"")
    );
    assert!(
        result
            .document
            .dump()
            .contains("data-dynamic-current-move=\"true\"")
    );
    assert!(
        result
            .document
            .dump()
            .contains("data-dynamic-shadow-current-move=\"true\"")
    );
    diagnostics_console_errors_and_rejections(&engine);
    query_session_values(&engine);
    native_bridge_bindings(&engine);
    dynamic_script_limits_and_errors(&engine);
    ordered_external_scripts(&engine);
    active_script_budget_excludes_loading(&engine);
    concurrent_loader_script_scheduling(&engine);

    let document = parser::parse(include_bytes!("../../../fixtures/script/dom.html")).unwrap();
    let result = engine
        .execute(
            document,
            &[include_str!("../../../fixtures/script/dom.js").to_owned()],
            Duration::from_secs(3),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-complete=\"true\""));
    assert!(
        result
            .document
            .text_content(result.document.root)
            .contains("Promise checkpoint executed after the script")
    );

    let document = parser::parse(b"<p id=x>before</p>").unwrap();
    let result = engine.execute(document, &["if (typeof output !== 'undefined') throw Error('realm leak'); document.getElementById('x').textContent = 'fresh realm';".into()], Duration::from_secs(1)).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("fresh realm"));

    let result = engine
        .execute(
            parser::parse(b"<p>timeout</p>").unwrap(),
            &["while (true) {}".into()],
            Duration::from_millis(100),
        )
        .unwrap();
    assert!(result.errors.iter().any(|e| e.contains("budget")));
    assert!(result.elapsed < Duration::from_secs(3));

    let result = engine
        .execute(
            parser::parse(b"<p id=x>ok</p>").unwrap(),
            &["document.getElementById('x').textContent = 'recovered';".into()],
            Duration::from_secs(1),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("recovered"));
    let result = engine
        .execute_html(
            include_bytes!("../../../fixtures/script/parser.html"),
            Duration::from_secs(3),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let output = result.document.get_element_by_id("result").unwrap();
    assert!(result.document.text_content(output).starts_with("PASS:"));

    // An exception is reported, but does not prevent subsequent parsing/scripts.
    let result = engine.execute_html(b"<script>throw Error('expected failure')</script><p id=x>before</p><script>document.getElementById('x').textContent='after'</script>", Duration::from_secs(1)).unwrap();
    assert_eq!(result.errors.len(), 1);
    assert!(result.errors[0].contains("expected failure"));
    assert_eq!(
        result
            .document
            .text_content(result.document.get_element_by_id("x").unwrap()),
        "after"
    );

    // Non-ASCII and closing tags cross the tokenizer's feed boundaries.
    let html = format!(
        "<p>{}</p><script>document.body.setAttribute('data-streamed','yes')</script><p id=end>🌍</p>",
        "é".repeat(4080)
    );
    let result = engine
        .execute_html(html.as_bytes(), Duration::from_secs(1))
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-streamed=\"yes\""));
    assert_eq!(
        result
            .document
            .text_content(result.document.get_element_by_id("end").unwrap()),
        "🌍"
    );

    assert!(
        engine
            .execute_html(
                b"<script src='missing.js'></script>",
                Duration::from_secs(1)
            )
            .err()
            .unwrap()
            .to_string()
            .contains("not implemented")
    );
    // Inline module scripts run without a resource loader (step 5).
    let result = engine
        .execute_html(
            b"<script type=module>export default 1; document.documentElement.id = 'module'</script>",
            Duration::from_secs(1),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.get_element_by_id("module").is_some());
    let result = engine.execute_html(b"<noscript><p id=hidden>inert</p></noscript><p id=visible>ok</p><script>throw Error('unterminated script must not run')", Duration::from_secs(1)).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.get_element_by_id("hidden").is_none());
    assert!(result.document.get_element_by_id("visible").is_some());

    let result = engine
        .execute_html(
            b"<p id=before>ok</p><script>while(true){}</script><p id=after>must not parse</p>",
            Duration::from_millis(100),
        )
        .unwrap();
    assert!(result.errors.iter().any(|e| e.contains("budget")));
    assert!(result.document.get_element_by_id("before").is_some());
    assert!(result.document.get_element_by_id("after").is_none());
    let result = engine
        .execute(
            parser::parse(b"<body></body>").unwrap(),
            &[include_str!("../../../fixtures/script/events.js").to_owned()],
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-events=\"passed\""));
    let result = engine.execute(parser::parse(b"<body></body>").unwrap(), &["document.addEventListener('test', () => { throw Error('listener failure'); }); document.addEventListener('test', () => document.body.id = 'continued'); document.dispatchEvent(new Event('test'));".into()], Duration::from_secs(1)).unwrap();
    assert_eq!(result.errors.len(), 1);
    assert!(result.errors[0].contains("listener failure"));
    assert!(result.document.get_element_by_id("continued").is_some());
    lifecycle_events_timers_and_animation_frames_run_after_parsing(&engine);
    tree_bindings(&engine);
    observer_bindings(&engine);
    cssom_bindings(&engine);
    collection_bindings(&engine);
    markup_bindings(&engine);
    speculation_rules_scripts_are_ignored(&engine);
    retained_document_resources(&engine);
    retained_vm_turns(&engine);
    let result = engine
        .execute(
            parser::parse(b"<body></body>").unwrap(),
            &[include_str!("../../../fixtures/script/tokens.js").to_owned()],
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
}

fn speculation_rules_scripts_are_ignored(engine: &ScriptEngine) {
    let result = engine
        .execute_html_in_view(
            br#"<!doctype html><script type=speculationrules>{"prerender": [{"source": "list", "urls": ["next.html"]}]}</script>
            <script>document.documentElement.dataset.ran = 'yes'</script>"#,
            Duration::from_secs(2),
            Default::default(),
            None,
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-ran=\"yes\""));
}

fn markup_bindings(engine: &ScriptEngine) {
    let result = engine
        .execute_html_with_resources(
            include_bytes!("../../../fixtures/script/markup.html"),
            Duration::from_secs(3),
            Some("file:///fixtures/markup.html"),
            &mut |url| {
                assert_eq!(url, "file:///fixtures/markup.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/markup.js").to_vec(),
                ))
            },
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .text_content(result.document.get_element_by_id("result").unwrap())
            .starts_with("PASS:")
    );
}

fn collection_bindings(engine: &ScriptEngine) {
    let result = engine
        .execute_html_with_resources(
            include_bytes!("../../../fixtures/script/collections.html"),
            Duration::from_secs(3),
            Some("file:///fixtures/collections.html"),
            &mut |url| {
                assert_eq!(url, "file:///fixtures/collections.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/collections.js").to_vec(),
                ))
            },
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .text_content(result.document.get_element_by_id("result").unwrap())
            .starts_with("PASS:")
    );
    let result = engine.execute_html(br#"<!doctype html><body><div id=root><script>
        const live = document.getElementById('root').children;
        const initial = live.length;
    </script><p>Parser child</p><script>
        if (live.length !== initial + 2 || live[1].nodeName !== 'P') throw Error('stale parser collection');
    </script></div>"#, Duration::from_secs(2)).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let result = engine.execute_html(br#"<p class='Mixed CASE'></p><script>
        if (document.getElementsByClassName('mixed case').length !== 1) throw Error('quirks class matching');
    </script>"#, Duration::from_secs(2)).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let mut step = 0;
    let result = engine.with_html_session(
        br#"<!doctype html><div id=root><p id=first>First</p></div><script>
        const root = document.getElementById('root'), children = root.children,
            nodes = root.childNodes, snapshot = root.querySelectorAll('p'), first = snapshot[0];
        </script>"#, Duration::from_secs(2), &mut |_, errors| {
            assert!(errors.is_empty(), "{errors:?}");
            let next = match step {
                0 => Some("root.removeChild(first); const next = document.createElement('p'); next.id = 'next'; root.appendChild(next);".into()),
                1 => Some("if (root.childNodes !== nodes || root.children !== children || children.length !== 1 || children[0].id !== 'next' || snapshot[0] !== first || first.parentNode !== null) throw Error('collection retention'); root.removeChild(children[0]);".into()),
                2 => Some("if (children.length || nodes.length || snapshot.item(0) !== first) throw Error('collection draining');".into()),
                _ => None,
            };
            step += 1;
            Ok(next)
        },
    ).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(step, 4);
}

fn cssom_bindings(engine: &ScriptEngine) {
    let result = engine
        .execute_html_with_resources(
            include_bytes!("../../../fixtures/script/cssom.html"),
            Duration::from_secs(3),
            Some("file:///fixtures/cssom.html"),
            &mut |url| {
                assert_eq!(url, "file:///fixtures/cssom.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/cssom.js").to_vec(),
                ))
            },
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .text_content(result.document.get_element_by_id("result").unwrap())
            .starts_with("PASS:")
    );
    let styled =
        aero::style::style_document(&result.document, aero_style::Device::default()).unwrap();
    let clone = result.document.get_element_by_id("clone").unwrap();
    let clone_style = styled
        .tree
        .get(aero::style::DomElement::new(&result.document, clone).unwrap())
        .unwrap();
    assert_eq!(clone_style.margin[aero_style::LEFT].to_string(), "30px");
    assert_eq!(clone_style.margin[aero_style::RIGHT].to_string(), "11px");
    assert_eq!(clone_style.margin[aero_style::TOP].to_string(), "7px");
    let rtl = result.document.get_element_by_id("rtl").unwrap();
    let rtl_style = styled
        .tree
        .get(aero::style::DomElement::new(&result.document, rtl).unwrap())
        .unwrap();
    assert_eq!(rtl_style.margin[aero_style::RIGHT].to_string(), "9px");

    // A repeated body token merges missing attributes during parsing. Reading
    // style before that token must not leave the native declaration cache stale.
    let result = engine
        .execute_html(
            br#"<body><script>document.body.style.length;</script>
        <body id="parser-body" style="height:27px"><script>
        if (document.body.style.height !== '27px') throw Error('stale parser style');
        </script>"#,
            Duration::from_secs(3),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let body = result.document.get_element_by_id("parser-body").unwrap();
    let styled =
        aero::style::style_document(&result.document, aero_style::Device::default()).unwrap();
    assert_eq!(
        styled
            .tree
            .get(aero::style::DomElement::new(&result.document, body).unwrap())
            .unwrap()
            .height
            .to_string(),
        "27px"
    );
}

fn observer_bindings(engine: &ScriptEngine) {
    let result = engine
        .execute_html_with_resources(
            include_bytes!("../../../fixtures/script/observers.html"),
            Duration::from_secs(3),
            Some("file:///fixtures/observers.html"),
            &mut |url| {
                assert_eq!(url, "file:///fixtures/observers.js");
                Ok(Some(
                    include_bytes!("../../../fixtures/script/observers.js").to_vec(),
                ))
            },
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .text_content(result.document.get_element_by_id("result").unwrap())
            .starts_with("PASS:")
    );

    let result = engine.execute_html(br#"<!doctype html><p id=result>waiting</p><script>
      let parserBatches = 0, sawFooter = false;
      const parsedObserver = new MutationObserver(records => {
        ++parserBatches;
        for (const record of records) for (const node of record.addedNodes) {
          if (node.nodeType !== 1) continue;
          if (['rewrite','skip','gone','footer'].includes(node.id) && document.currentScript !== null) throw Error('parser checkpoint currentScript');
          if (node.id === 'rewrite') node.textContent = "document.getElementById('result').textContent='rewritten'";
          if (node.id === 'skip') node.setAttribute('type', 'application/json');
          if (node.id === 'gone') node.remove();
          if (node.id === 'footer') sawFooter = true;
        }
      });
      parsedObserver.observe(document, {childList: true, subtree: true});
      document.addEventListener('DOMContentLoaded', () => {
        if (!sawFooter || parserBatches < 2 || document.getElementById('result').textContent !== 'rewritten')
          throw Error('parser observer delivery');
        document.body.setAttribute('data-observed', 'yes'); parsedObserver.disconnect();
      });
    </script><script id=rewrite>throw Error('unmodified script ran')</script>
    <script id=skip>throw Error('inert script ran')</script>
    <script id=gone>throw Error('removed script ran')</script><footer id=footer>complete</footer>"#,
        Duration::from_secs(2)).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-observed=\"yes\""));

    // Parser mutations can also rewrite the URL before a blocking resource is
    // prepared. The renderer must request the rewritten URL, never the stale one.
    let result = engine
        .execute_html_with_resources(
            br#"<body><script>
      const mo = new MutationObserver(records => { for (const record of records)
        for (const node of record.addedNodes) if (node.nodeType === 1 && node.id === 'external')
          node.setAttribute('src', 'changed.js'); });
      mo.observe(document, {childList: true, subtree: true});
    </script><script id=external src=original.js></script>"#,
            Duration::from_secs(2),
            Some("file:///fixtures/parser.html"),
            &mut |url| {
                assert_eq!(url, "file:///fixtures/changed.js");
                Ok(Some(
                    b"document.body.setAttribute('data-url','changed')".to_vec(),
                ))
            },
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-url=\"changed\""));

    let result = engine.execute_html(br#"<body><script>
      const node = document.createElement('div');
      const bad = new MutationObserver(() => { throw Error('expected observer error'); });
      const good = new MutationObserver(() => { document.body.setAttribute('data-continued','yes'); });
      bad.observe(node, {attributes:true}); good.observe(node, {attributes:true}); node.id = 'fire';
    </script>"#, Duration::from_secs(1)).unwrap();
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].contains("expected observer error"));
    assert!(result.document.dump().contains("data-continued=\"yes\""));

    let result = engine.execute_html(br#"<body><script>
      const node = document.createElement('div'); let delivered = false;
      const observer = new MutationObserver(() => { delivered = true; });
      observer.observe(node, {attributes:true});
      const then = Promise.prototype.then, resolve = Promise.resolve;
      Promise.prototype.then = () => { throw Error('page then called'); };
      Promise.resolve = () => { throw Error('page resolve called'); };
      const species = Object.getOwnPropertyDescriptor(Promise, Symbol.species);
      Object.defineProperty(Promise, Symbol.species, {get() { throw Error('page species called'); }, configurable:true});
      node.id = 'mutate';
      Promise.prototype.then = then; Promise.resolve = resolve;
      Object.defineProperty(Promise, Symbol.species, species);
      setTimeout(() => { if (!delivered) throw Error('lost intrinsic notification'); }, 0);
    </script>"#, Duration::from_secs(1)).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);

    let result = engine
        .execute_html(
            br#"<body><script>
      const node = document.createElement('div');
      const observer = new MutationObserver(() => { node.id='again'; });
      observer.observe(node, {attributes:true}); node.id='start';
    </script>"#,
            Duration::from_millis(100),
        )
        .unwrap();
    assert!(
        result.errors.iter().any(|e| e.contains("budget")),
        "{:?}",
        result.errors
    );
    assert!(result.elapsed < Duration::from_secs(3));

    // A queue limit explicitly fails the operation that exhausts it. Draining
    // existing records permits subsequent notifications in the same realm.
    let result = engine
        .execute_html(
            br#"<body><script>
      const node = document.createElement('div');
      const value = 'x'.repeat(256 * 1024); node.id = value;
      const observer = new MutationObserver(() => {}); observer.observe(node, {attributeOldValue:true});
      let capped = false;
      try { for (let i=0; i<32; ++i) node.id=value; }
      catch (error) { capped = String(error).includes('queue byte limit'); }
      if (!capped) throw Error('missing queue limit');
      observer.takeRecords(); node.id='recovered';
      if (observer.takeRecords().length !== 1) throw Error('queue limit recovery');
    </script>"#,
            Duration::from_secs(3),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);

    let mut step = 0;
    let result = engine.with_html_session(br#"<p id=result>0</p><script>
      const node = document.createElement('div'); let notifications = 0;
      const observer = new MutationObserver(() => { document.getElementById('result').textContent = ++notifications; });
      observer.observe(node, {attributes:true});
    </script>"#, Duration::from_secs(1), &mut |doc, errors| {
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(doc.text_content(doc.get_element_by_id("result").unwrap()), step.to_string());
        step += 1;
        Ok((step <= 2).then(|| "node.id='turn';".into()))
    }).unwrap();
    assert!(result.errors.is_empty());
    assert_eq!(step, 3);
}

fn tree_bindings(engine: &ScriptEngine) {
    let result = engine
        .execute(
            parser::parse(include_bytes!("../../../fixtures/script/tree.html")).unwrap(),
            &[include_str!("../../../fixtures/script/tree.js").to_owned()],
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-tree=\"passed\""));
}

/// Shares the process-wide engine with the test above (SpiderMonkey initializes once).
fn lifecycle_events_timers_and_animation_frames_run_after_parsing(engine: &ScriptEngine) {
    let html = br#"<p id=log></p><script>
      const log = [];
      const out = () => document.getElementById('log').textContent = log.join(',');
      log.push('parse:' + document.readyState);
      document.addEventListener('DOMContentLoaded', () => log.push('dcl:' + document.readyState));
      window.addEventListener('load', () => { log.push('load:' + document.readyState); out(); });
      setTimeout(() => { log.push('t20'); out(); }, 20);
      setTimeout((a, b) => { log.push('t0:' + a + b); out(); }, 0, 'x', 'y');
      const cancelled = setTimeout(() => log.push('never'), 5);
      clearTimeout(cancelled);
      let n = 0;
      const interval = setInterval(() => { if (++n === 3) { clearInterval(interval); log.push('i3@' + performance.now()); out(); } }, 10);
      requestAnimationFrame(t => { log.push('raf'); out(); });
      queueMicrotask(() => log.push('micro'));
      setTimeout(() => { throw new Error('task failure'); }, 1);
    </script>"#;
    let result = engine.execute_html(html, Duration::from_secs(3)).unwrap();
    let log = result.document.get_element_by_id("log").unwrap();
    let text = result.document.text_content(log);
    assert_eq!(
        text,
        "parse:loading,micro,dcl:interactive,load:complete,t0:xy,raf,t20,i3@30"
    );
    assert!(
        result.errors.iter().any(|e| e.contains("task failure")),
        "{:?}",
        result.errors
    );

    // A runaway interval stops at the virtual horizon instead of hanging rendering.
    // Since PLAN step 3 repeats nest: after five levels a 1 ms interval runs
    // every 4 ms, so 6 + (5000 - 6) / 4 runs fit in the horizon.
    let result = engine
        .execute_html(b"<p id=c>0</p><script>let k=0; setInterval(() => document.getElementById('c').textContent = ++k, 1)</script>", Duration::from_secs(5))
        .unwrap();
    let count: u32 = result
        .document
        .text_content(result.document.get_element_by_id("c").unwrap())
        .parse()
        .unwrap();
    assert!((1250..=1256).contains(&count), "{count}");
}

fn retained_document_resources(engine: &ScriptEngine) {
    let result = engine
        .execute_html(
            br#"<link rel="stylesheet" href="site.css"><div id="box"></div><script>
        document.getElementById('box').setAttribute('data-runs', '1');
        document.addEventListener('DOMContentLoaded', () => {
            document.getElementById('box').textContent = 'Ready';
            const img = document.createElement('img');
            img.setAttribute('srcset', 'small.svg 320w, large.svg 1280w');
            img.setAttribute('sizes', '100vw');
            document.body.appendChild(img);
        });
    </script>"#,
            Duration::from_secs(3),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let mut request = aero::protocol::RenderRequest {
        version: aero::protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some("file:///fixture/index.html".into()),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: false,
    };
    let mut fetched = Vec::new();
    let mut rounds = 0;
    let frame = aero::client::render_with_resources(&mut request, &mut |url| {
        fetched.push(url.to_owned());
        if url.ends_with("site.css") {
            Some(b"@import 'theme.css'; body { margin: 0 }".to_vec())
        } else if url.ends_with("theme.css") {
            Some(b"#box { background: rgb(10, 20, 30); height: 40px }".to_vec())
        } else if url.ends_with("small.svg") {
            Some(br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#.to_vec())
        } else { panic!("unexpected resource: {url}"); }
    }, &mut |request| {
        rounds += 1;
        aero::protocol::render_document_frame(&result.document, request)
    }).unwrap();
    assert_eq!(rounds, 3);
    assert_eq!(fetched.len(), 3);
    assert!(frame.missing_resources.is_empty());
    assert!(frame.dom.contains("Ready"));
    assert!(frame.dom.contains("data-runs=\"1\""));
    assert!(frame.styles.is_empty());
    assert_eq!(frame.timings.parse_us, 0);
    let pixels = image::load_from_memory(&frame.png).unwrap().into_rgba8();
    assert_eq!(pixels.get_pixel(300, 30).0, [10, 20, 30, 255]);
    request.diagnostics = true;
    let diagnostic = aero::protocol::render_document_frame(&result.document, &request).unwrap();
    assert!(!diagnostic.styles.is_empty());
    assert_eq!(diagnostic.png, frame.png);
    request.width = 0;
    assert!(aero::protocol::render_document_frame(&result.document, &request).is_err());
}

fn retained_vm_turns(engine: &ScriptEngine) {
    let mut step = 0;
    let mut output = Vec::new();
    let result = engine.with_html_session(
        br#"<button id="counter">0</button><script>
        const button = document.getElementById('counter'); let count = 0;
        button.addEventListener('click', () => { button.textContent = ++count; });
        setTimeout(() => button.setAttribute('data-timer', 'done'), 20);
        </script>"#, Duration::from_millis(150), &mut |doc, errors| {
            output.push(doc.dump());
            let next = match step {
                0 => {
                    assert!(errors.is_empty());
                    // Waiting longer than a script budget must not kill an idle realm.
                    std::thread::sleep(Duration::from_millis(200));
                    Some("button.dispatchEvent(new Event('click')); Promise.resolve().then(() => button.setAttribute('data-micro', 'done'));".into())
                },
                1 => {
                    assert!(errors.is_empty());
                    assert!(doc.dump().contains("data-micro=\"done\""));
                    Some("if (button !== document.getElementById('counter')) throw Error('identity'); button.dispatchEvent(new Event('click'));".into())
                },
                // Timers run in host Advance turns (the JS runNextTask hook is gone).
                2 => {
                    assert!(errors.is_empty());
                    Some(aero::script::SessionAction::Advance(20.))
                },
                3 => {
                    assert!(errors.is_empty());
                    assert!(doc.dump().contains("data-timer=\"done\""));
                    Some("while (true) {}".into())
                },
                4 => {
                    assert!(errors.iter().any(|e| e.contains("budget")), "{errors:?}");
                    Some("button.dispatchEvent(new Event('click'));".into())
                },
                _ => { assert!(errors.is_empty(), "{errors:?}"); None },
            };
            step += 1;
            Ok(next)
        }).unwrap();
    assert_eq!(step, 6);
    assert_eq!(
        result
            .document
            .text_content(result.document.get_element_by_id("counter").unwrap()),
        "3"
    );
    assert_ne!(output[0], output[1]);
}

fn dynamic_script_limits_and_errors(engine: &ScriptEngine) {
    let result=engine.execute_html(br#"<!doctype html><body><script>
      globalThis.transfer=document.createTextNode('globalThis.destinationExecutions=(globalThis.destinationExecutions||0)+1');
      globalThis.destination=document.createElement('script');document.body.appendChild(destination);
      const old=document.createElement('script');old.type='application/json';old.appendChild(transfer);
      old.appendChild(document.createTextNode('destination.remove();globalThis.sawDetachedTransfer=transfer.parentNode===null'));
      document.body.appendChild(old);old.type='text/javascript';
      destination.appendChild(transfer);
      if(!sawDetachedTransfer || destination.isConnected || destination.firstChild!==transfer || 'destinationExecutions' in globalThis) throw Error('removal script did not interrupt insertion');
      document.body.appendChild(destination);
      if(destinationExecutions!==1) throw Error('reconnected interrupted insertion');
      document.body.setAttribute('data-removal-reentry','yes');
    </script>"#,Duration::from_secs(2)).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .dump()
            .contains("data-removal-reentry=\"yes\"")
    );

    let result = engine.execute_html(br#"<!doctype html><body><script id=outer>
      const parent=document.currentScript, script=document.createElement('script');
      script.text='throw Error("expected dynamic failure")';
      document.body.appendChild(script);
      if(document.currentScript!==parent) throw Error('failure currentScript restoration');
      script.text='throw Error("started failure reran")';document.body.appendChild(script);
      const syntax=document.createElement('script');syntax.text='let = ;';document.body.appendChild(syntax);
      document.body.setAttribute('data-after-dynamic-error','yes');
    </script><script>document.body.setAttribute('data-after-parser-error','yes')</script>"#, Duration::from_secs(2)).unwrap();
    assert_eq!(result.errors.len(), 2, "{:?}", result.errors);
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.contains("expected dynamic failure"))
    );
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.contains("SyntaxError"))
    );
    assert!(
        result
            .document
            .dump()
            .contains("data-after-dynamic-error=\"yes\"")
    );
    assert!(
        result
            .document
            .dump()
            .contains("data-after-parser-error=\"yes\"")
    );
    let result = engine.execute_html(br#"<!doctype html><body><script>
      globalThis.depth=0;
      function nest() { ++depth;const script=document.createElement('script');script.text='nest()';document.body.appendChild(script); }
      const script=document.createElement('script');script.text='nest()';document.body.appendChild(script);
      document.body.setAttribute('data-depth',depth);
    </script>"#, Duration::from_secs(3)).unwrap();
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].contains("dynamic script nesting limit"));
    assert!(result.document.dump().contains("data-depth=\"64\""));
    let result=engine.execute_html(br#"<!doctype html><body><script>
      globalThis.executions=0;
      const text=document.createTextNode('/*'+'a'.repeat(23*1024*1024)+'*/;globalThis.executions++');
      for(let index=0;index<6;++index) { const script=document.createElement('script');script.appendChild(text);document.body.appendChild(script); }
      document.body.setAttribute('data-executions',executions);
    </script>"#, Duration::from_secs(20)).unwrap();
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].contains("dynamic script byte budget"));
    assert!(result.document.dump().contains("data-executions=\"5\""));
    let result=engine.execute_html(br#"<!doctype html><body><script>
      const script=document.createElement('script');script.src='missing.js';document.body.appendChild(script);
    </script>"#,Duration::from_secs(1)).unwrap();
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].contains("dynamic async external script loading is not implemented"));
}

fn ordered_external_scripts(engine: &ScriptEngine) {
    let mut fetched = Vec::new();
    let result = engine
        .execute_html_in_view(
            include_bytes!("../../../fixtures/script/ordered-external.html"),
            Duration::from_secs(2),
            aero::script::ScriptView {
                url: Some("file:///fixture/ordered-external.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                fetched.push(url.to_owned());
                Ok(Some(match url {
                    "file:///fixture/ordered-one.js" => {
                        include_bytes!("../../../fixtures/script/ordered-one.js").to_vec()
                    }
                    "file:///fixture/ordered-two.js" => {
                        include_bytes!("../../../fixtures/script/ordered-two.js").to_vec()
                    }
                    "file:///fixture/ordered-shadow.js" => {
                        include_bytes!("../../../fixtures/script/ordered-shadow.js").to_vec()
                    }
                    "file:///fixture/ordered-nested.js" => {
                        include_bytes!("../../../fixtures/script/ordered-nested.js").to_vec()
                    }
                    _ => panic!("unexpected prepared URL: {url}"),
                }))
            }),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        fetched,
        [
            "file:///fixture/ordered-one.js",
            "file:///fixture/ordered-two.js",
            "file:///fixture/ordered-shadow.js",
            "file:///fixture/ordered-nested.js"
        ]
    );
    assert!(
        result.document.dump().contains("data-ordered=\"complete\""),
        "{}",
        result.document.dump()
    );
    assert!(result.document.dump().contains("returned,caller-microtask,parser-after,dcl,one,micro-one,load-one,two,micro-two,load-two,shadow,micro-shadow,load-shadow,nested,micro-nested,load-nested"));
    let result = engine
        .execute_html(
            br#"<body><script>
      const script=document.createElement('script');script.async=false;script.src='missing.js';
      script.addEventListener('error',()=>document.body.setAttribute('data-error-event','yes'));
      document.body.appendChild(script);document.body.setAttribute('data-returned','yes');
    </script>"#,
            Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].contains("loader unavailable"));
    assert!(result.document.dump().contains("data-error-event=\"yes\""));
    assert!(result.document.dump().contains("data-returned=\"yes\""));

    let mut fetched = 0;
    let result=engine.execute_html_with_resources(br#"<!doctype html><body><script src=parser.js></script><script>
      for(let index=0;index<4096;++index) {
        const script=document.createElement('script');script.async=false;script.src='ordered.js';document.body.appendChild(script);
      }
      globalThis.addEventListener('load',()=>document.body.setAttribute('data-loaded-count',externalLoaded));
    </script>"#,Duration::from_secs(4),Some("file:///fixture/index.html"),&mut |_| {
        fetched+=1;Ok(Some(b"globalThis.externalLoaded=(globalThis.externalLoaded||0)+1".to_vec()))
    }).unwrap();
    assert_eq!(
        fetched, 4096,
        "parser and dynamic requests must share the document limit"
    );
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].contains("external script count exceeds limit"));
    assert!(
        result
            .document
            .dump()
            .contains("data-loaded-count=\"4096\"")
    );
    let large = format!("/*{}*/", "x".repeat(23 * 1024 * 1024)).into_bytes();
    let mut fetched = 0;
    let result=engine.execute_html_with_resources(br#"<!doctype html><body>
      <script src=a.js></script><script src=b.js></script><script src=c.js></script><script src=d.js></script>
      <script>for(let index=0;index<2;++index) { const script=document.createElement('script');script.async=false;script.src='large.js';document.body.appendChild(script); }</script>
    "#,Duration::from_secs(20),Some("file:///fixture/index.html"),&mut |_| {fetched+=1;Ok(Some(large.clone()))}).unwrap();
    assert_eq!(fetched, 6);
    // Past the total, a script fails to load; the page goes on.
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.contains("external scripts exceed cumulative byte limit")),
        "{:?}",
        result.errors
    );
    assert!(
        engine
            .execute_html(b"<p>ordered budget recovery</p>", Duration::from_secs(1))
            .unwrap()
            .errors
            .is_empty()
    );
}

fn active_script_budget_excludes_loading(engine: &ScriptEngine) {
    use std::thread::sleep;
    let mut fetched = Vec::new();
    let result=engine.execute_html_with_resources(br#"<!doctype html><body>
      <link rel=stylesheet href=delayed.css><script src=blocking.js></script>
      <script defer src=deferred.js></script><script>
        const ordered=document.createElement('script');ordered.async=false;ordered.src='ordered.js';
        document.body.appendChild(ordered);
        globalThis.addEventListener('load',()=>document.body.setAttribute('data-budget-load','complete'));
      </script>"#,Duration::from_millis(250),Some("file:///fixture/index.html"),&mut |url| {
        fetched.push(url.to_owned());sleep(Duration::from_millis(300));
        Ok(Some(if url.ends_with(".css") {b"body {color:rgb(1,2,3)}".to_vec()} else {
            b"document.body.setAttribute('data-budget-source-'+document.currentScript.getAttribute('src'),'yes');Promise.resolve().then(()=>document.body.setAttribute('data-budget-micro','yes'));".to_vec()
        }))
    }).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(fetched.len(), 4);
    let dump = result.document.dump();
    for trace in [
        "data-budget-source-blocking.js=\"yes\"",
        "data-budget-source-deferred.js=\"yes\"",
        "data-budget-source-ordered.js=\"yes\"",
        "data-budget-micro=\"yes\"",
        "data-budget-load=\"complete\"",
    ] {
        assert!(dump.contains(trace), "missing {trace}: {dump}");
    }
    assert!(
        result.elapsed >= Duration::from_millis(1200),
        "resource waiting must remain in elapsed diagnostics"
    );
    // A fetch pause excludes I/O; it must not reset the active allowance after
    // earlier script work. Neither script alone reaches this 300ms allowance.
    let mut fetched = 0;
    let result=engine.execute_html_with_resources(br#"<!doctype html><body><script>
      const firstUntil=Date.now()+180;while(Date.now()<firstUntil) {}
      document.body.setAttribute('data-first-budget','done');
    </script><script src=slow.js></script><script>document.body.setAttribute('data-after-budget','wrong')</script>"#,
        Duration::from_millis(300),Some("file:///fixture/index.html"),&mut |_| {
            fetched+=1;sleep(Duration::from_millis(400));
            Ok(Some(b"document.body.setAttribute('data-fetched-budget','started');const nextUntil=Date.now()+180;while(Date.now()<nextUntil) {};document.body.setAttribute('data-fetched-budget','wrong');".to_vec()))
        }).unwrap();
    assert_eq!(fetched, 1);
    assert!(
        result.errors.iter().any(|error| error.contains("budget")),
        "{:?}",
        result.errors
    );
    let dump = result.document.dump();
    assert!(dump.contains("data-first-budget=\"done\""));
    assert!(dump.contains("data-fetched-budget=\"started\""));
    assert!(!dump.contains("data-after-budget=\"wrong\""));
    assert!(
        engine
            .execute_html(
                b"<body><script>document.body.textContent='active budget recovery'</script>",
                Duration::from_secs(1)
            )
            .unwrap()
            .errors
            .is_empty()
    );
}

fn concurrent_loader_script_scheduling(engine: &ScriptEngine) {
    use aero::script::resources::{ResourceCompletion, ResourceLoader, ThreadedResources};
    use anyhow::Result;
    struct Controlled {
        requests: Vec<(u64, String)>,
        early: bool,
        cancelled: Vec<u64>,
    }
    impl ResourceLoader for Controlled {
        fn start(&mut self, id: u64, url: &str) -> Result<()> {
            self.requests.push((id, url.into()));
            Ok(())
        }
        fn poll(&mut self) -> Result<Option<ResourceCompletion>> {
            if self.early && self.requests.len() == 2 {
                return self.wait().map(Some);
            }
            Ok(None)
        }
        fn wait(&mut self) -> Result<ResourceCompletion> {
            let (id, url) = self.requests.pop().unwrap();
            let fast = url.ends_with("fast.js");
            let code = if fast {
                "if(document.currentScript.id!=='fast') throw Error('async source identity');trace.push('fast');document.body.setAttribute('data-early',document.getElementById('later')===null);"
            } else {
                "if(trace.filter(x=>x==='fast').length!==1) throw Error('completion order lost');trace.push('slow');"
            };
            Ok(ResourceCompletion {
                id,
                url,
                bytes: Some(code.as_bytes().to_vec()),
            })
        }
        fn cancel(&mut self, id: u64) {
            self.cancelled.push(id);
            self.requests.retain(|request| request.0 != id);
        }
        fn blocking(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
    }
    for early in [false, true] {
        let mut loader = Controlled {
            requests: Vec::new(),
            early,
            cancelled: Vec::new(),
        };
        let result=engine.execute_html_with_loader(br#"<!doctype html><body><script>
          let trace=[];document.addEventListener('DOMContentLoaded',()=>trace.push('dcl'));
          globalThis.addEventListener('load',()=>document.body.setAttribute('data-trace',trace.join(',')));
        </script><script async id=slow src=slow.js></script><script async id=fast src=fast.js></script><p id=later>later</p>"#,
            Duration::from_secs(1),aero::script::ScriptView {url:Some("file:///fixture/index.html".into()),..Default::default()},&mut loader).unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let dump = result.document.dump();
        assert!(
            dump.contains(if early {
                "data-early=\"true\""
            } else {
                "data-early=\"false\""
            }),
            "{dump}"
        );
        assert!(
            dump.contains(if early {
                "data-trace=\"fast,dcl,slow\""
            } else {
                "data-trace=\"dcl,fast,slow\""
            }),
            "{dump}"
        );
        assert!(loader.requests.is_empty());
    }
    let mut loader = ThreadedResources::new(|url| {
        assert_eq!(url, "file:///fixture/async-source.js");
        Some(include_bytes!("../../../fixtures/script/async-source.js").to_vec())
    });
    let result = engine
        .execute_html_with_loader(
            include_bytes!("../../../fixtures/script/async.html"),
            Duration::from_secs(2),
            aero::script::ScriptView {
                url: Some("file:///fixture/async.html".into()),
                ..Default::default()
            },
            &mut loader,
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result.document.dump().contains("data-async=\"complete\""),
        "{}",
        result.document.dump()
    );
    // Teardown while an async fetch is in flight must discard its late failure,
    // even when the next realm requests the same URL from the same worker pool.
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let started = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&started);
    let ended = Arc::new(AtomicUsize::new(0));
    let finished = Arc::clone(&ended);
    let mut loader = ThreadedResources::new(move |_| {
        let index = count.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(800));
        finished.fetch_add(1, Ordering::SeqCst);
        Some(if index == 0 {
            vec![b'x'; aero::parser::MAX_SCRIPT_BYTES + 1]
        } else {
            b"document.body.setAttribute('data-fresh-async','PASS')".to_vec()
        })
    });
    let view = aero::script::ScriptView {
        url: Some("file:///fixture/index.html".into()),
        ..Default::default()
    };
    let result = engine
        .execute_html_with_loader(
            br#"<body><script async src=same.js></script><script>while(true){}</script>"#,
            Duration::from_millis(300),
            view.clone(),
            &mut loader,
        )
        .unwrap();
    assert!(
        result.errors.iter().any(|error| error.contains("budget")),
        "{:?}",
        result.errors
    );
    assert_eq!(
        started.load(Ordering::SeqCst),
        1,
        "old fetch must be confirmed live at teardown"
    );
    assert_eq!(
        ended.load(Ordering::SeqCst),
        0,
        "old fetch finished before teardown; the live-fetch case was not exercised"
    );
    let result = engine
        .execute_html_with_loader(
            br#"<body><script async src=same.js></script>"#,
            Duration::from_secs(1),
            view,
            &mut loader,
        )
        .unwrap();
    assert!(
        result.errors.is_empty(),
        "late cancelled fetch affected fresh realm: {:?}",
        result.errors
    );
    assert_eq!(started.load(Ordering::SeqCst), 2);
    assert_eq!(ended.load(Ordering::SeqCst), 2);
    assert!(result.document.dump().contains("data-fresh-async=\"PASS\""));
}

fn diagnostics_console_errors_and_rejections(engine: &ScriptEngine) {
    let result = engine
        .execute_html(
            br#"<!doctype html><body><script>
        console.log('plain', 1, -0, [1, 'two'], {a: {b: [3]}}, null, undefined);
        console.warn('%s=%d%%', 'x', 5.7, 'extra');
        console.error(new TypeError('shown'));
        console.assert(true, 'hidden'); console.assert(false, 'checked %s', 'value');
        console.group('outer'); console.info('inner'); console.groupEnd(); console.debug('after');
        console.count(); console.count();
        const cycle = {}; cycle.self = cycle; console.log(cycle, document.body);
        document.body.setAttribute('data-dialogs', [alert('hi'), confirm('ok?'), prompt('name?')].map(String).join());
        </script>"#,
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .dump()
            .contains("data-dialogs=\"undefined,false,null\"")
    );
    let console: Vec<_> = result
        .console
        .iter()
        .map(|message| format!("{}:{}", message.level, message.text))
        .collect();
    assert_eq!(
        console[..2],
        [
            "log:plain 1 -0 [ 1, 'two' ] { a: { b: [ 3 ] } } null undefined".replace('\'', "\""),
            "warn:x=5% extra".into(),
        ],
        "{console:#?}"
    );
    assert!(console[2].starts_with("error:TypeError: shown (inline:about:blank:"));
    assert_eq!(
        console[3..],
        [
            "error:Assertion failed: checked value",
            "log:outer",
            "info:  inner",
            "debug:after",
            "info:default: 1",
            "info:default: 2",
            "log:{ self: [Circular] } <body>",
        ],
        "{console:#?}"
    );

    // Inline sources are named after their document and start tag line;
    // external sources keep their URL. Uncaught errors carry the stack.
    let result = engine
        .execute_html_in_view(
            b"<!doctype html>\n<title>errors</title>\n<script>\nfunction fail() { missing.value; }\nfail();\n</script>\n<script src=broken.js></script>\n<script>setTimeout(() => { null.x; });</script>",
            Duration::from_secs(2),
            aero::script::ScriptView {
                url: Some("file:///fixture/errors.html".into()),
                ..Default::default()
            },
            Some(&mut |url| {
                assert_eq!(url, "file:///fixture/broken.js");
                Ok(Some(b"// first line\nthrow new RangeError('external');".to_vec()))
            }),
        )
        .unwrap();
    assert_eq!(result.errors.len(), 3, "{:?}", result.errors);
    let inline = &result.errors[0];
    assert!(
        inline.starts_with(
            "ReferenceError: missing is not defined (inline:file:///fixture/errors.html:3:4:"
        ),
        "{inline}"
    );
    assert!(
        inline.contains("\nfail@inline:file:///fixture/errors.html:3:4:"),
        "{inline}"
    );
    assert!(
        result.errors[1].starts_with("RangeError: external (file:///fixture/broken.js:2:"),
        "{}",
        result.errors[1]
    );
    assert!(
        result.errors[2].contains("(inline:file:///fixture/errors.html:8:"),
        "{}",
        result.errors[2]
    );

    // Rejections still unhandled at a checkpoint are console errors, not
    // script errors; handlers attached before the checkpoint suppress them.
    let result = engine
        .execute_html(
            br#"<script>
        Promise.reject(new Error('lost'));
        const handled = Promise.reject(1); handled.catch(() => {});
        (async () => { await null; throw 'async value'; })();
        new Promise((_, reject) => setTimeout(() => reject(7))).then(() => {});
        </script>"#,
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let rejections: Vec<_> = result
        .console
        .iter()
        .filter(|message| message.level == "error")
        .map(|message| message.text.as_str())
        .collect();
    assert_eq!(rejections.len(), 3, "{rejections:?}");
    assert!(
        rejections[0].starts_with("Uncaught (in promise) Error: lost (inline:about:blank:1:"),
        "{rejections:?}"
    );
    assert_eq!(rejections[1], "Uncaught (in promise) async value");
    assert_eq!(rejections[2], "Uncaught (in promise) 7");
}

fn query_session_values(engine: &ScriptEngine) {
    use aero::script::{SessionAction, take_query_result};
    let mut step = 0;
    let mut results = Vec::new();
    engine
        .with_html_session(
            b"<script>let ticks = 0; setTimeout(() => ticks++, 10);</script>",
            Duration::from_secs(1),
            &mut |_, errors| {
                assert!(errors.is_empty(), "{errors:?}");
                results.extend(take_query_result());
                step += 1;
                Ok(match step {
                    1 => Some(SessionAction::Query("{ticks, list: [1, 'a', null]}".into())),
                    2 => Some(SessionAction::Advance(20.)),
                    3 => Some(SessionAction::Query("ticks".into())),
                    4 => Some(SessionAction::Query("undefinedName".into())),
                    5 => Some(SessionAction::Query("undefined".into())),
                    _ => None,
                })
            },
        )
        .unwrap();
    assert_eq!(
        results,
        [
            Ok(serde_json::json!({"ticks": 0, "list": [1, "a", null]})),
            Ok(serde_json::json!(1)),
            Err("ReferenceError: undefinedName is not defined".into()),
            Ok(serde_json::Value::Null),
        ]
    );
}

fn benchmark_profile_limits(engine: &mut ScriptEngine) {
    use aero::script::ScriptLimits;
    let observers = br#"<body><script>
    for (let i = 0; i < 5000; ++i) new MutationObserver(() => {});
    document.body.setAttribute('data-done', 'yes');
    </script>"#;
    // Nodes beyond the default arena cap, created through the DOM bridge.
    let nodes = br#"<body><script>
    const holder = document.createElement('div');
    for (let i = 0; i < 10000; ++i) holder.appendChild(document.createElement('i'));
    for (let i = 0; i < 101; ++i) holder.cloneNode(true);
    document.body.setAttribute('data-done', 'yes');
    </script>"#;
    assert_eq!(engine.limits(), ScriptLimits::default());
    let result = engine
        .execute_html(observers, Duration::from_secs(2))
        .unwrap();
    // Observers are not counted: dropped ones are collected.
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let result = engine.execute_html(nodes, Duration::from_secs(20)).unwrap();
    assert!(
        result.errors[0].contains("DOM node budget exceeded"),
        "{:?}",
        result.errors
    );
    let Err(error) = engine.execute_html(b"", Duration::from_secs(45)) else {
        panic!("default profile accepted a 45 s budget");
    };
    assert!(error.to_string().contains("<=30s"), "{error}");

    let benchmark = ScriptLimits::benchmark();
    assert_eq!(benchmark.max_nodes, 8_000_000);
    assert_eq!(benchmark.mutation_bytes, 1 << 30);
    assert_eq!(benchmark.script_bytes, 64 << 20);
    assert_eq!(benchmark.total_script_bytes, 512 << 20);
    assert_eq!(benchmark.max_budget, Duration::from_secs(60));
    engine.set_limits(benchmark);
    let result = engine
        .execute_html(observers, Duration::from_secs(45))
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-done=\"yes\""));
    let result = engine.execute_html(nodes, Duration::from_secs(45)).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.len() > aero::parser::MAX_NODES);
    assert!(result.document.dump().contains("data-done=\"yes\""));
    engine.set_limits(ScriptLimits::default());
}

/// The typed native bridge: lossless strings, identity shared with the JSON
/// path, cached node facts, native errors and observer scheduling.
fn native_bridge_bindings(engine: &ScriptEngine) {
    let result = engine
        .execute_html(
            br#"<!doctype html><html><head><title>t</title></head><body><div id=box><p>a</p>text<b>b</b><!--c--></div><div id=pua>a&#x10FFFD;b</div><script>
        const check = (condition, label) => { if (!condition) throw Error(label); };
        const box = document.getElementById('box');
        // Real text in U+10F800..U+10FFFF is not mistaken for a stored surrogate.
        const pua = document.getElementById('pua');
        check(pua.textContent === 'a\u{10FFFD}b' && pua.textContent.length === 4, 'parsed private use');
        pua.setAttribute('data-pua', '\u{10F800}\uFDD0x\u{10FFFF}');
        check(pua.getAttribute('data-pua') === '\u{10F800}\uFDD0x\u{10FFFF}', 'attribute private use');
        check(pua.outerHTML.includes('\u{10F800}'), 'json path private use');
        // Kind facts are built without running Array.prototype accessors.
        Object.defineProperty(Array.prototype, '1', {configurable: true, get() { return 'SPOOF'; }, set(v) {}});
        try { check(document.createElement('marquee').tagName === 'MARQUEE', 'facts ignore prototype accessors'); }
        finally { delete Array.prototype[1]; }
        // WebIDL argument and receiver checks.
        for (const target of [document, box]) {
          try { target.querySelector(); check(false, 'querySelector()'); } catch (e) { check(e instanceof TypeError, 'querySelector()'); }
        }
        try { Object.getOwnPropertyDescriptor(Document.prototype, 'body').get.call(box); check(false, 'body brand'); }
        catch (e) { check(e instanceof TypeError, 'body brand'); }
        // Live collections cache members until the document changes.
        const live = box.childNodes, kids = box.children, bs = document.getElementsByTagName('b');
        const before = live.length, kidsBefore = kids.length;
        check(live[0] === box.firstChild && live[before - 1] === box.lastChild, 'cached child list');
        box.appendChild(document.createElement('b'));
        check(live.length === before + 1 && kids.length === kidsBefore + 1 && bs[bs.length - 1] === box.lastChild, 'collections see appends');
        box.lastChild.remove();
        check(live.length === before && bs.length === 1, 'collections see removals');
        box.firstChild.setAttribute('name', 'named');
        check(kids.named === box.firstChild, 'named items see attribute changes');
        box.firstChild.removeAttribute('name');
        check(kids.named === undefined, 'named items see removals');
        // Native string arguments share the JSON bridge's per-request size limit.
        const huge = 'a'.repeat(25 << 20);
        for (const run of [() => box.querySelector(huge), () => box.getAttribute(huge), () => { box.textContent = huge; }]) {
          try { run(); check(false, 'size limit'); } catch (e) { check(e instanceof TypeError && /size limit/.test(e.message), 'size limit'); }
        }
        // Lone surrogates and -0 survive attributes, text and character data.
        const odd = 'a\uD800b\uDFFF\uD83D\uDE00c\uDC00';
        box.setAttribute('data-odd', odd);
        check(box.getAttribute('data-odd') === odd, 'attribute surrogates');
        check(box.getAttribute('DATA-ODD') === odd, 'html attribute names are lowercased');
        const text = document.createTextNode(odd);
        check(text.data === odd && text.textContent === odd && text.nodeValue === odd, 'text surrogates');
        const span = document.createElement('span');
        span.textContent = odd;
        check(span.textContent === odd && span.firstChild.data === odd, 'element text surrogates');
        check(span.innerHTML === odd, 'json path returns surrogates');
        box.setAttribute('data-zero', -0);
        check(box.getAttribute('data-zero') === '0', 'minus zero attribute');
        text.data = -0;
        check(text.data === '0', 'minus zero data');
        span.textContent = null;
        check(span.textContent === '' && span.firstChild === null, 'null text clears');
        // One wrapper per node across native navigation and JSON operations.
        const p = box.firstChild;
        check(p === box.firstElementChild && p === box.children[0] && p === box.childNodes[0], 'child identity');
        check(p === box.querySelector('p') && p === box.querySelectorAll('p')[0], 'query identity');
        check(p.getRootNode() === document && p.closest('div') === box && p.parentElement === box, 'ancestor identity');
        check(box.lastChild.nodeType === 8 && box.lastElementChild.tagName === 'B', 'last children');
        check(box.childNodes[1].nextElementSibling === box.lastElementChild && box.lastElementChild.previousElementSibling === p, 'element siblings');
        check(box.childElementCount === 2 && box.hasChildNodes() && !text.hasChildNodes(), 'counts');
        const template = document.createElement('template');
        template.innerHTML = '<i>x</i>';
        check(template.content.firstChild.parentNode === template.content, 'json created wrappers');
        const clone = box.cloneNode(true);
        check(clone.firstChild.parentNode === clone && clone.firstChild !== p, 'clone wrappers');
        // Immutable facts are cached on the wrapper.
        check(p.nodeName === 'P' && p.localName === 'p' && p.namespaceURI === 'http://www.w3.org/1999/xhtml' && p.prefix === null, 'element facts');
        check(text.nodeName === '#text' && document.nodeType === 9 && document.nodeName === '#document', 'node facts');
        check(document.documentElement.localName === 'html' && document.head.localName === 'head' && document.body.localName === 'body', 'direct lookups');
        check(box.contains(p) && !p.contains(box) && !box.contains(null), 'contains');
        check(p.matches('#box > p') && !p.matches('b'), 'matches');
        check(document.getElementsByTagName('b')[0] === box.lastElementChild, 'tag collection');
        // Errors become DOMExceptions or TypeErrors through the kernel.
        let error;
        try { p.appendChild(box); } catch (e) { error = e; }
        check(error instanceof DOMException && error.name === 'HierarchyRequestError', 'cycle error');
        error = undefined;
        try { text.appendChild(span); } catch (e) { error = e; }
        check(error instanceof TypeError && /element or fragment parent/.test(error.message), 'parent error');
        error = undefined;
        try { box.querySelector('::bogus('); } catch (e) { error = e; }
        check(error instanceof TypeError, 'selector error');
        error = undefined;
        try { Object.getOwnPropertyDescriptor(Node.prototype, 'firstChild').get.call({}); } catch (e) { error = e; }
        check(error instanceof TypeError && error.message === 'Illegal invocation', 'brand check');
        try { box.contains({}); check(false, 'contains brand'); } catch (e) { check(e instanceof TypeError, 'contains brand'); }
        // Native mutations schedule observer delivery.
        globalThis.records = [];
        new MutationObserver(list => records.push(...list.map(r => r.type + ':' + (r.attributeName || '')))).observe(box, {attributes: true, childList: true, subtree: true});
        box.setAttribute('data-x', '1');
        box.removeChild(box.lastChild);
        p.remove();
        box.style.color = 'red';
        box.classList.add('k');
        check(box.className === 'k' && box.style.color === box.style.getPropertyValue('color') && box.style.color !== '', 'reflection');
        </script><script>
        document.body.setAttribute('data-records', records.join(' '));
        </script>"#,
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result.document.dump().contains(
            "data-records=\"attributes:data-x childList: childList: attributes:style attributes:class\""
        ),
        "{}",
        result.document.dump()
    );
    let box_node = result.document.get_element_by_id("box").unwrap();
    let crate_dom = &result.document;
    let aero::dom::NodeKind::Element(element) = &crate_dom.node(box_node).kind else {
        panic!("box is an element");
    };
    // Unpaired surrogates are stored as U+FDD0 plus a private-use code point,
    // not replaced; real private-use text from the parser is kept as is.
    let stored = element.attr("data-odd").unwrap();
    assert!(!stored.contains('\u{FFFD}'));
    assert_eq!(stored.chars().count(), 10);
    let parsed = result.document.get_element_by_id("pua").unwrap();
    assert_eq!(result.document.text_content(parsed), "a\u{10FFFD}b");
    // Inserted scripts run synchronously on the native path; observer delivery
    // was scheduled before them and runs at the next checkpoint (the second
    // record comes from the parser inserting the next script).
    let result = engine
        .execute_html(
            br#"<body><script>
        const log = [];
        new MutationObserver(() => log.push('observer')).observe(document.body, {childList: true});
        const script = document.createElement('script');
        script.textContent = "log.push('script')";
        document.body.appendChild(script);
        log.push('after');
        document.body.setAttribute('data-order', log.join());
        </script><script>document.body.setAttribute('data-later', log.join());</script>"#,
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .document
            .dump()
            .contains("data-order=\"script,after\" data-later=\"script,after,observer,observer\""),
        "{}",
        result.document.dump()
    );
}
