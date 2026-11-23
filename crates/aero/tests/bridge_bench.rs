#![cfg(feature = "script")]
//! Typed native bridge micro-benchmark. Run with
//! `bash scripts/cargo.sh test -p aero --features script --profile fast --test bridge_bench -- --ignored --nocapture`.
use aero::script::ScriptEngine;
use std::time::Duration;

#[test]
#[ignore = "micro-benchmark; run optimized with --ignored --nocapture"]
fn bridge_bench() {
    let engine = ScriptEngine::new().unwrap();
    let result = engine
        .execute_html(
            br#"<!doctype html><body><div id=root><p>a</p><p>b</p></div><script>
        const root = document.getElementById('root'), first = root.firstChild;
        const time = (count, body) => { const start = Date.now(); body(count); return (Date.now() - start) * 1e6 / count; };
        let sink;
        const next = time(1000000, n => { for (let i = 0; i < n; i++) sink = first.nextSibling; });
        const set = time(100000, n => { for (let i = 0; i < n; i++) root.setAttribute('data-x', 'v'); });
        const create = time(20000, n => { for (let i = 0; i < n; i++) { const e = document.createElement('span'); e.textContent = 'x'; root.appendChild(e); } });
        // Live collection indexing stays O(1) per access while the tree is unchanged.
        const list = document.createElement('div');
        for (let i = 0; i < 4000; i++) list.appendChild(document.createElement('i'));
        const nodes = list.childNodes;
        const index = time(4000 * 20, n => { for (let r = 0; r < 20; r++) for (let i = 0; i < 4000; i++) sink = nodes[i]; });
        // Changing an inline style property re-serializes the declaration block.
        const style = time(20000, n => { for (let i = 0; i < n; i++) root.style.color = i & 1 ? 'red' : 'blue'; });
        // Observed mutations stay cheap while undelivered records pile up.
        new MutationObserver(() => {}).observe(list, {childList: true, subtree: true, attributes: true});
        const observed = time(10000, n => { for (let i = 0; i < n; i++) { list.firstChild.remove(); list.appendChild(document.createElement('i')); } });
        document.body.setAttribute('data-bench', [next, set, create, index, style, observed].map(Math.round).join());
        </script>"#,
            Duration::from_secs(30),
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let body = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(body).kind else {
        unreachable!()
    };
    let timings: Vec<f64> = element
        .attr("data-bench")
        .unwrap()
        .split(',')
        .map(|value| value.parse().unwrap())
        .collect();
    println!(
        "nextSibling: {} ns/read, setAttribute: {} ns/call, createElement+textContent+appendChild: {} ns, \
         childNodes[i] (4k children): {} ns, style.color change: {} ns, observed remove+append: {} ns",
        timings[0], timings[1], timings[2], timings[3], timings[4], timings[5]
    );
    if !cfg!(debug_assertions) {
        assert!(timings[0] < 200. && timings[1] < 200., "{timings:?}");
        assert!(
            timings[3] < 1000. && timings[4] < 5000. && timings[5] < 10000.,
            "{timings:?}"
        );
    }
}
