#![cfg(feature = "script")]
//! Event-loop throughput. Run optimized with
//! `bash scripts/cargo.sh test -p aero --features script --profile fast --test event_loop_bench -- --ignored --nocapture`.
use aero::script::{ClockMode, ScriptEngine, ScriptLimits, SessionAction};
use std::time::{Duration, Instant};

/// Loads `script` and runs Advance turns until it sets `done`; returns the
/// wall time of the turns.
fn drive(engine: &ScriptEngine, script: &str) -> Duration {
    let html = format!("<!doctype html><body><script>{script}</script>");
    let mut started = None;
    let mut elapsed = None;
    let mut queried = false;
    engine
        .with_html_session(
            html.as_bytes(),
            Duration::from_secs(60),
            &mut |_, errors| {
                assert!(errors.is_empty(), "{errors:?}");
                let start = *started.get_or_insert_with(Instant::now);
                if let Some(Ok(value)) = aero::script::take_query_result()
                    && value == serde_json::json!(true)
                {
                    elapsed = Some(start.elapsed());
                    return Ok(None);
                }
                queried = !queried;
                Ok(Some(if queried {
                    SessionAction::Advance(1e9)
                } else {
                    SessionAction::Query("globalThis.done === true".into())
                }))
            },
        )
        .unwrap();
    elapsed.expect("script finished")
}

#[test]
#[ignore = "throughput benchmark; run optimized with --ignored --nocapture"]
fn set_timeout_chain_throughput() {
    let mut engine = ScriptEngine::with_limits(ScriptLimits {
        max_tasks: 1_000_000,
        ..ScriptLimits::benchmark()
    })
    .unwrap();
    // Nested chain: after five levels each link is clamped to 4 ms of
    // document time, so it runs on the virtual clock (no real waiting).
    engine.set_clock_mode(Some(ClockMode::Virtual));
    let chain = drive(
        &engine,
        "let n = 0; const step = () => { if (++n < 10000) setTimeout(step, 0); else globalThis.done = true; }; setTimeout(step, 0);",
    );
    // Real clock: 10k unnested zero-delay timers, and a 10k MessageChannel
    // ping chain (posted-message tasks have no clamp).
    engine.set_clock_mode(Some(ClockMode::Real));
    let flat = drive(
        &engine,
        "let n = 0; for (let i = 0; i < 10000; i++) setTimeout(() => { if (++n === 10000) globalThis.done = true; }, 0);",
    );
    let messages = drive(
        &engine,
        "let n = 0; const channel = new MessageChannel(); channel.port1.onmessage = () => { if (++n < 10000) channel.port2.postMessage(null); else globalThis.done = true; }; channel.port2.postMessage(null);",
    );
    eprintln!(
        "10k setTimeout(0) chain (virtual clock): {:.1} ms; 10k flat setTimeout(0) (real clock): {:.1} ms; 10k MessageChannel chain (real clock): {:.1} ms",
        chain.as_secs_f64() * 1000.,
        flat.as_secs_f64() * 1000.,
        messages.as_secs_f64() * 1000.
    );
    assert!(chain < Duration::from_millis(200), "{chain:?}");
}
