#![cfg(feature = "script")]
//! The load's script budget is per script: slow scripts each get the full
//! budget instead of sharing one, and a runaway script is still stopped.
use aero::script::{ScriptEngine, ScriptView};
use std::time::Duration;

fn busy(ms: u32, mark: &str) -> String {
    format!(
        "<script>{{ const end = Date.now() + {ms}; while (Date.now() < end) {{}} \
         document.body.dataset.{mark} = 'ran'; }}</script>"
    )
}

#[test]
fn each_load_script_gets_its_own_budget() {
    let engine = ScriptEngine::new().unwrap();
    // Three scripts that each take most of the budget all finish.
    let html = format!(
        "<!doctype html><body>{}{}{}",
        busy(200, "a"),
        busy(200, "b"),
        busy(200, "c")
    );
    let result = engine
        .execute_html_in_view(
            html.as_bytes(),
            Duration::from_millis(300),
            ScriptView::default(),
            None,
        )
        .unwrap();
    let dump = result.document.dump();
    for mark in ["a", "b", "c"] {
        assert!(
            dump.contains(&format!("data-{mark}=\"ran\"")),
            "{mark}: {dump}"
        );
    }
    // A runaway script is stopped (and ends the load).
    let html =
        "<!doctype html><body><script>document.body.dataset.after = 'ran'; for (;;) {}</script>";
    let result = engine
        .execute_html_in_view(
            html.as_bytes(),
            Duration::from_millis(200),
            ScriptView::default(),
            None,
        )
        .unwrap();
    assert!(
        result.document.dump().contains("data-after=\"ran\"")
            && result.errors.iter().any(|error| error.contains("budget")),
        "{:?}",
        result.errors
    );
}
