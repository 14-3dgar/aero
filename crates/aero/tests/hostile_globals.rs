#![cfg(feature = "script")]
//! Page scripts that shadow or patch builtins do not break the engine's own
//! bindings: DOM calls, events, observers and timers keep working.
use aero::script::{ScriptEngine, ScriptView};
use std::time::Duration;

/// Each case runs in a fresh document, then exercises the bindings.
const CASES: &[(&str, &str)] = &[
    (
        "global var",
        "var Map = 1, Set = 2, WeakMap = 3, Promise = 4, Reflect = 5, JSON = 6;",
    ),
    (
        "global function",
        "function Map() { throw Error('page Map'); } function Object() {}",
    ),
    (
        "collection methods",
        "for (const C of [Map, Set, WeakMap, WeakSet]) for (const k of ['get', 'set', 'has', 'add', 'delete']) \
         C.prototype[k] = () => { throw Error('page ' + k); };",
    ),
    (
        "static namespaces",
        "Object.defineProperty = Object.keys = Object.create = Reflect.apply = Reflect.ownKeys = \
         JSON.stringify = JSON.parse = () => { throw Error('page static'); };",
    ),
    (
        "function call",
        "Function.prototype.call = Function.prototype.apply = () => { throw Error('page call'); };",
    ),
    (
        "promise",
        "Promise.prototype.then = () => { throw Error('page then'); };",
    ),
];

const CHECKS: &str = r#"
const div = document.createElement('div');
div.innerHTML = '<b>a</b><i>b</i>';
document.body.appendChild(div);
if (div.children.length !== 2 || !document.querySelector('b')) throw new globalThis.Error('tree');
let hits = 0;
const listener = () => { hits++; };
document.body.addEventListener('x', listener);
document.body.dispatchEvent(new Event('x'));
document.body.removeEventListener('x', listener);
if (hits !== 1) throw new globalThis.Error('event');
document.body.classList.add('a', 'b');
document.body.dataset.state = 'checked';
new MutationObserver(() => {}).observe(document.body, {childList: true});
getComputedStyle(document.body).color;
setTimeout(() => document.body.setAttribute('data-timer', 'ran'), 0);
"#;

#[test]
fn page_shadowed_or_patched_builtins_do_not_break_bindings() {
    let engine = ScriptEngine::new().unwrap();
    for (name, setup) in CASES {
        let html =
            format!("<!doctype html><body><script>{setup}</script><script>{CHECKS}</script>");
        let result = engine
            .execute_html_in_view(
                html.as_bytes(),
                Duration::from_secs(2),
                ScriptView::default(),
                None,
            )
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
        assert!(result.errors.is_empty(), "{name}: {:?}", result.errors);
        let dump = result.document.dump();
        assert!(
            dump.contains("data-state=\"checked\"") && dump.contains("data-timer=\"ran\""),
            "{name}: {dump}"
        );
    }
}
