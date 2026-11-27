#![cfg(feature = "script")]
//! Long-running pages: nodes script stops reaching are freed, so budgets
//! count live nodes, not every node ever made.
use aero::script::{ScriptEngine, ScriptLimits};
use std::time::Duration;

fn run(engine: &ScriptEngine, script: &str) -> (String, Vec<String>) {
    let html = format!(
        "<!doctype html><body><div id=target></div><script>
         const log = [];
         const check = (condition, what) => {{ if (!condition) throw new Error('check failed: ' + what); }};
         const out = () => document.body.setAttribute('data-log', log.join());\n{script}\n</script>"
    );
    let mut loader = |_: &str| -> anyhow::Result<Option<Vec<u8>>> { Ok(None) };
    let result = engine
        .execute_html_with_resources(
            html.as_bytes(),
            Duration::from_secs(20),
            Some("https://example.test/"),
            &mut loader,
        )
        .unwrap();
    let body = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(body).kind else {
        unreachable!()
    };
    (
        element.attr("data-log").unwrap_or_default().to_owned(),
        result.errors,
    )
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn detached_nodes_script_dropped_are_freed() {
    let engine = ScriptEngine::with_limits(ScriptLimits {
        max_nodes: 5_000,
        ..Default::default()
    })
    .unwrap();
    // 60 rounds of 1001 nodes each (about 60k nodes made, ten times the
    // budget), every round inserted and removed again. Expandos on connected
    // nodes and on a detached subtree script keeps must survive the sweeps.
    let (log, errors) = run(
        &engine,
        r#"
        const keep = document.createElement('div');
        const kept = keep.appendChild(document.createElement('span'));
        kept.id = 'kc';
        keep.appendChild(document.createElement('em')).note = 'child';
        kept.foo = 'kept';
        const keys = new WeakMap([[keep.lastChild, 'weak']]);
        document.body.appendChild(keep);
        keep.remove();
        document.getElementById('target').bar = 'connected';
        // Shadow roots are parentless too: they belong to their host's
        // subtree, never to a group of their own (the handle of a shadow
        // root kept in two groups was released while its wrapper lived, and
        // the next node created got the shadow root's wrapper).
        const host = document.body.appendChild(document.createElement('div'));
        host.attachShadow({mode: 'open'}).appendChild(document.createElement('b')).inner = 'shadow';
        const loose = document.createElement('div');
        const looseRoot = loose.attachShadow({mode: 'open'});
        looseRoot.appendChild(document.createElement('i'));
        let round = 0;
        const step = () => {
          const box = document.createElement('section');
          for (let i = 0; i < 400; i++) {
            const p = document.createElement('p');
            p.innerHTML = '<i>x</i>';
            p.expando = i;
            box.appendChild(p);
          }
          document.body.appendChild(box);
          box.remove();
          for (let i = 0; i < 200; i++) document.createElement('span').title = 'never inserted';
          for (let i = 0; i < 50; i++) {
            const made = document.createElement('a');
            check(made instanceof HTMLAnchorElement, 'created nodes get their own wrappers (round ' + round + ')');
            document.createElement('span').attachShadow({mode: 'open'});
          }
          if (++round < 60) { setTimeout(step, 0); return; }
          check(keep.firstChild.foo === 'kept', 'detached group keeps expandos');
          check(keep.lastChild.note === 'child', 'unreferenced child of a kept subtree');
          check(keys.get(keep.lastChild) === 'weak', 'weak map keys of a kept subtree');
          check(document.getElementById('target').bar === 'connected', 'connected expando');
          check(host.shadowRoot.firstChild.inner === 'shadow', 'connected shadow tree expando');
          check(loose.shadowRoot === looseRoot && looseRoot.host === loose, 'detached host keeps its shadow root');
          check(looseRoot.firstChild instanceof HTMLElement, 'detached shadow child');
          document.body.appendChild(keep);
          check(document.getElementById('kc').foo === 'kept', 'reattached');
          log.push('done');
          out();
        };
        step();
        "#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(log, "done");
}
