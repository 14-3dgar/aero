#![cfg(feature = "script")]
//! Shadow tree styling (CSS Scoping 1: scoped sheets, `:host`, `::slotted()`,
//! flat-tree inheritance) and flat-tree layout (GAPS.md G7, G8).
use aero::script::{ScriptEngine, ScriptResult};
use std::time::Duration;

const URL: &str = "https://example.test/app/index.html";

/// Parses `body` after a prelude defining `log`, `check(condition, what)`,
/// `style(element, property)`, `rect(element)` and `out()`, runs every task and
/// returns the result plus the body's `data-log` attribute, written by `out()`.
fn run(engine: &ScriptEngine, body: &str) -> (ScriptResult, String) {
    let html = format!(
        "<!doctype html><head><script>
         var log = [];
         var check = (condition, what) => {{ if (!condition) throw new Error('check failed: ' + what); }};
         var style = (e, p) => getComputedStyle(e).getPropertyValue(p);
         var rect = e => {{ const r = e.getBoundingClientRect(); return [r.x, r.y, r.width, r.height].map(Math.round).join(' '); }};
         var out = () => document.body.setAttribute('data-log', log.join('|'));
         </script></head>{body}"
    );
    let mut loader = |_: &str| -> anyhow::Result<Option<Vec<u8>>> { Ok(None) };
    let result = engine
        .execute_html_with_resources(
            html.as_bytes(),
            Duration::from_secs(5),
            Some(URL),
            &mut loader,
        )
        .unwrap();
    let node = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(node).kind else {
        unreachable!()
    };
    let log = element.attr("data-log").unwrap_or_default().to_owned();
    (result, log)
}

fn run_log(engine: &ScriptEngine, body: &str) -> String {
    let (result, log) = run(engine, body);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    log
}

fn script(markup: &str, code: &str) -> String {
    format!(
        "<body style='margin:0'>{markup}<script>for (const e of document.querySelectorAll('[id]')) window[e.id] = e;\n{code}\nout();</script>"
    )
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn shadow_rendering() {
    let engine = ScriptEngine::new().unwrap();
    scoped_sheets(&engine);
    host_rules(&engine);
    slotted_and_inheritance(&engine);
    restyles(&engine);
    flat_tree_layout(&engine);
    slot_fallback_and_contents(&engine);
    hit_testing(&engine);
    declarative_shadow_roots(&engine);
    host_queries_and_flat_tree_states(&engine);
    shadow_links_load(&engine);
}

/// A `<link rel=stylesheet>` in a declarative or a script-attached shadow root is
/// fetched and applies inside that tree only.
fn shadow_links_load(engine: &ScriptEngine) {
    let html = "<!doctype html><head><script>
         var log = [];
         var style = (e, p) => getComputedStyle(e).getPropertyValue(p);
         </script></head><body>
         <div id=d><template shadowrootmode=open><link rel=stylesheet href=s.css><span>d</span></template></div>
         <div id=host></div><span id=light>l</span>
         <script>
         const root = document.getElementById('host').attachShadow({mode: 'open'});
         root.innerHTML = '<link rel=stylesheet href=s.css><span>s</span>';
         setTimeout(() => {
           log.push(style(document.getElementById('d').shadowRoot.querySelector('span'), 'color'));
           log.push(style(root.querySelector('span'), 'color'));
           log.push(style(document.getElementById('light'), 'color'));
           document.body.setAttribute('data-log', log.join('|'));
         }, 50);
         </script>";
    let mut loader = |url: &str| -> anyhow::Result<Option<Vec<u8>>> {
        Ok((url == "https://example.test/app/s.css")
            .then(|| b"span { color: rgb(5, 6, 7) }".to_vec()))
    };
    let result = engine
        .execute_html_with_resources(
            html.as_bytes(),
            Duration::from_secs(5),
            Some(URL),
            &mut loader,
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let node = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(node).kind else {
        unreachable!()
    };
    assert_eq!(
        element.attr("data-log").unwrap_or_default(),
        "rgb(5, 6, 7)|rgb(5, 6, 7)|rgb(0, 0, 0)"
    );
}

fn scoped_sheets(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<style>em { color: rgb(0, 0, 255); }</style>
             <div id=host></div><span id=light>light</span>",
            "const root = host.attachShadow({mode: 'open'});
             root.innerHTML = '<style>span { color: rgb(255, 0, 0); }</style><span id=inner>in</span><em>e</em><b>b</b>';
             const sheet = new CSSStyleSheet();
             sheet.replaceSync('b { color: rgb(0, 128, 0); }');
             root.adoptedStyleSheets = [sheet];
             const inner = root.getElementById('inner');
             log.push(style(inner, 'color'), style(light, 'color'));
             log.push(style(root.querySelector('em'), 'color'));
             log.push(style(root.querySelector('b'), 'color'));
             log.push(style(inner, 'display'));",
        ),
    );
    // Shadow sheets do not reach light content, document sheets do not reach
    // shadow content.
    assert_eq!(
        log,
        "rgb(255, 0, 0)|rgb(0, 0, 0)|rgb(0, 0, 0)|rgb(0, 128, 0)|inline"
    );
}

fn host_rules(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<style>#a { width: 200px; } #b { width: 50px !important; }</style>
             <my-el id=a></my-el><my-el id=b class=x></my-el><div class=ctx><my-el id=c></my-el></div>",
            "for (const host of document.querySelectorAll('my-el')) {
               const root = host.attachShadow({mode: 'open'});
               root.innerHTML = `<style>
                 :host { display: block; width: 100px; height: 10px; }
                 :host(.x) { height: 20px; }
                 :host(#b) { width: 70px !important; }
                 :host-context(.ctx) { height: 30px; }
                 :host(.x) p { color: rgb(1, 2, 3); }
                 p { margin: 0; }
               </style><p>p</p>`;
             }
             for (const host of document.querySelectorAll('my-el'))
               log.push(host.id + ' ' + style(host, 'display') + ' ' + style(host, 'width') + ' ' + style(host, 'height'));
             log.push(style(b.shadowRoot.querySelector('p'), 'color'), style(a.shadowRoot.querySelector('p'), 'color'));",
        ),
    );
    // The outer context wins over `:host` for normal declarations, the inner
    // one for important declarations.
    assert_eq!(
        log,
        "a block 200px 10px|b block 70px 20px|c block 100px 30px|rgb(1, 2, 3)|rgb(0, 0, 0)"
    );
}

fn slotted_and_inheritance(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=host style='color: rgb(0, 0, 255)'><span id=s1>one</span><i id=s2 slot=named>two</i><b id=unslotted slot=missing>x</b></div>",
            "const root = host.attachShadow({mode: 'open'});
             root.innerHTML = `<style>
               ::slotted(span) { font-weight: 700; }
               ::slotted(*) { text-decoration-line: underline; }
               .wrap { color: rgb(0, 128, 0); }
               span { font-weight: 100; }
             </style><div id=plain>p</div><div class=wrap><slot name=named></slot></div><slot></slot>`;
             log.push(style(root.getElementById('plain'), 'color'));
             log.push(style(s1, 'color'), style(s1, 'font-weight'), style(s1, 'text-decoration-line'));
             log.push(style(s2, 'color'), style(s2, 'font-weight'));
             log.push(style(root.querySelector('slot'), 'display'));",
        ),
    );
    // Shadow children inherit from the host, slotted elements from their slot.
    assert_eq!(
        log,
        "rgb(0, 0, 255)|rgb(0, 0, 255)|700|underline|rgb(0, 128, 0)|400|contents"
    );
}

fn restyles(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=host><span id=s>s</span></div>",
            "const root = host.attachShadow({mode: 'open'});
             root.innerHTML = '<div id=one><slot name=one></slot></div><div id=two><slot></slot></div><p id=p>p</p>';
             const a = new CSSStyleSheet(), b = new CSSStyleSheet();
             a.replaceSync('p { color: rgb(255, 0, 0); } #one { color: rgb(0, 128, 0); } #two { color: rgb(0, 0, 255); }');
             b.replaceSync('p { color: rgb(0, 128, 0); }');
             root.adoptedStyleSheets = [a];
             const p = root.getElementById('p');
             log.push(style(p, 'color'), style(s, 'color'));
             s.slot = 'one';
             log.push(style(s, 'color'));
             root.adoptedStyleSheets = [b];
             log.push(style(p, 'color'));
             a.replaceSync('p { color: rgb(9, 9, 9); }');
             root.adoptedStyleSheets = [a];
             log.push(style(p, 'color'));
             const style2 = document.createElement('style');
             style2.textContent = 'p { color: rgb(7, 7, 7) !important; }';
             root.append(style2);
             log.push(style(p, 'color'));
             const manual = document.createElement('div');
             document.body.append(manual);
             manual.innerHTML = '<i>x</i>';
             const mroot = manual.attachShadow({mode: 'open', slotAssignment: 'manual'});
             mroot.innerHTML = '<style>#red { color: rgb(255, 0, 0); }</style><div id=red><slot></slot></div>';
             const i = manual.firstChild;
             log.push(style(i, 'color'));
             mroot.querySelector('slot').assign(i);
             log.push(style(i, 'color'), rect(i) !== '0 0 0 0');",
        ),
    );
    assert_eq!(
        log,
        "rgb(255, 0, 0)|rgb(0, 0, 255)|rgb(0, 128, 0)|rgb(0, 128, 0)|rgb(9, 9, 9)|rgb(7, 7, 7)|rgb(0, 0, 0)|rgb(255, 0, 0)|true"
    );
}

fn flat_tree_layout(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=host style='width: 300px'><span id=s style='display: inline-block; width: 40px; height: 10px'></span>text</div><div id=after style='height: 5px'></div>",
            "const root = host.attachShadow({mode: 'open'});
             root.innerHTML = '<style>.box { height: 30px; } </style><div class=box id=top></div><div id=mid style=\"height: 20px\"><slot></slot></div>';
             log.push(rect(host), rect(root.getElementById('top')), rect(root.getElementById('mid')));
             log.push(rect(s), rect(after));
             log.push(host.offsetHeight, root.getElementById('top').offsetWidth);",
        ),
    );
    // The host's height comes from its shadow tree, slotted content lays out
    // in place of the slot.
    assert_eq!(
        log,
        "0 0 300 50|0 0 300 30|0 30 300 20|0 34 40 10|0 50 800 5|50|300"
    );
}

fn slot_fallback_and_contents(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=host></div><div id=host2><b id=given style='display: block; height: 7px'></b></div>",
            "for (const h of [host, host2]) {
               const root = h.attachShadow({mode: 'open'});
               root.innerHTML = '<slot style=\"display: block; border: 1px solid; height: auto\"><i id=fb style=\"display: block; height: 12px\">fallback</i></slot>';
             }
             const fb = host.shadowRoot.getElementById('fb'), fb2 = host2.shadowRoot.getElementById('fb');
             log.push(rect(fb), host.offsetHeight, rect(fb2), host2.offsetHeight, rect(given));
             // display: contents (the UA default) generates no box.
             host.shadowRoot.querySelector('slot').removeAttribute('style');
             log.push(host.offsetHeight, rect(host.shadowRoot.querySelector('slot')));",
        ),
    );
    assert_eq!(log, "1 1 798 12|14|0 0 0 0|9|1 15 798 7|12|0 0 0 0");
}

fn hit_testing(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=host></div>",
            "const root = host.attachShadow({mode: 'open'});
             root.innerHTML = '<div id=target style=\"height: 40px\"></div>';
             const hit = document.elementFromPoint(10, 10);
             log.push(hit && hit.id, document.elementsFromPoint(10, 10).map(e => e.localName).join(' '));",
        ),
    );
    assert_eq!(log, "host|div body html");
}

fn declarative_shadow_roots(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=host><template shadowrootmode=open><style>:host { display: block; height: 25px; } p { color: rgb(255, 0, 0); }</style><p id=p>shadow</p><slot></slot></template><p id=light>light</p></div>",
            "log.push(host.offsetHeight, style(host.shadowRoot.getElementById('p'), 'color'), style(light, 'color'));",
        ),
    );
    assert_eq!(log, "25|rgb(255, 0, 0)|rgb(0, 0, 0)");
}

fn host_queries_and_flat_tree_states(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=host><input id=field></div>",
            "const root = host.attachShadow({mode: 'open'});
             root.innerHTML = `<style>
               .w:focus-within { color: rgb(0, 128, 0); }
               * > em { color: rgb(1, 2, 3); }
             </style><div class=w><slot></slot></div><em>e</em>`;
             const w = root.querySelector('.w');
             log.push(root.querySelectorAll(':host slot').length, root.querySelectorAll(':host > div').length);
             log.push(root.querySelector('slot').matches(':host *'), root.querySelector('em').matches('* > em'));
             log.push(style(root.querySelector('em'), 'color'));
             field.focus();
             log.push(w.matches(':focus-within'), style(w, 'color'), host.matches(':focus-within'));",
        ),
    );
    // Queries inside a shadow tree see the host as the featureless parent of its
    // top-level elements; `*` does not match it. `:focus-within` follows the flat
    // tree: the wrapper around the slot contains the focused slotted input.
    assert_eq!(log, "1|1|true|false|rgb(0, 0, 0)|true|rgb(0, 128, 0)|true");
}
