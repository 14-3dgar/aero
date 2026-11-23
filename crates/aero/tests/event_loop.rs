#![cfg(feature = "script")]
//! Native event loop (PLAN.md step 3): task ordering, timer clamping, posted
//! messages, idle callbacks, the clocks and the user-timing API.
use aero::script::{
    ClockMode, ScriptEngine, SessionAction, client::ScriptClient, next_task_deadline,
};
use std::{path::Path, time::Duration};

/// Runs `script` after parsing and returns the body's `data-log` attribute
/// (scripts set it from `log`), asserting no script errors.
fn run_log(engine: &ScriptEngine, script: &str) -> String {
    let html = format!(
        "<!doctype html><body><script>const log = []; const out = () => document.body.setAttribute('data-log', log.join());\n{script}\n</script>"
    );
    let result = engine
        .execute_html(html.as_bytes(), Duration::from_secs(5))
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let body = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(body).kind else {
        unreachable!()
    };
    element.attr("data-log").unwrap_or_default().to_owned()
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn event_loop_ordering_clocks_and_performance_timeline() {
    let mut engine = ScriptEngine::new().unwrap();
    timers_fire_by_due_time_then_insertion_order(&engine);
    animation_frames_run_together_with_checkpoints(&engine);
    nested_timers_are_clamped(&engine);
    posted_messages_precede_zero_delay_timers(&engine);
    string_timers_and_idle_callbacks(&engine);
    user_timing_sequences(&engine);
    advance_turns_report_next_deadline(&engine);
    real_clock_measures_work(&mut engine);
}

fn timers_fire_by_due_time_then_insertion_order(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "for (const [name, delay] of [['b10', 10], ['a5', 5], ['c10', 10], ['d5', 5], ['zero', 0], ['neg', -3]])
           setTimeout(() => { log.push(name + '@' + performance.now()); out(); }, delay);
         const cancelled = setTimeout(() => log.push('cancelled'), 1);
         clearTimeout(cancelled);
         // Other kinds' handles are not timers.
         clearTimeout(requestAnimationFrame(() => { log.push('frame'); out(); }));",
    );
    assert_eq!(log, "zero@0,neg@0,a5@5,d5@5,b10@10,c10@10,frame");
}

fn animation_frames_run_together_with_checkpoints(engine: &ScriptEngine) {
    // Every callback snapshotted for a frame runs in one rendering step, with
    // a microtask checkpoint after each; a timer queued by the first waits.
    let log = run_log(
        engine,
        "requestAnimationFrame(t => {
           log.push('f1@' + t.toFixed(2));
           setTimeout(() => { log.push('timer'); out(); }, 0);
           queueMicrotask(() => log.push('m1'));
           requestAnimationFrame(t => { log.push('next@' + t.toFixed(2)); out(); });
           cancelAnimationFrame(cancelled);
         });
         const cancelled = requestAnimationFrame(() => log.push('cancelled'));
         requestAnimationFrame(t => { log.push('f2@' + t.toFixed(2)); Promise.resolve().then(() => log.push('m2')); });",
    );
    assert_eq!(log, "f1@16.67,m1,f2@16.67,m2,timer,next@33.33");
}

fn nested_timers_are_clamped(engine: &ScriptEngine) {
    // HTML: once the nesting level exceeds 5, delays below 4 ms become 4 ms.
    let log = run_log(
        engine,
        "let depth = 0;
         const step = () => { log.push(performance.now()); if (++depth < 10) setTimeout(step, 0); else out(); };
         setTimeout(step, 0);",
    );
    assert_eq!(log, "0,0,0,0,0,0,4,8,12,16");
}

fn posted_messages_precede_zero_delay_timers(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "setTimeout(() => { log.push('timeout'); out(); }, 0);
         const payload = {x: 1, when: new Date(5), map: new Map([[1, 'a']])};
         const channel = new MessageChannel();
         channel.port1.onmessage = event => {
           const data = event.data;
           log.push('message:' + (data !== payload) + data.x + data.when.getTime() + data.map.get(1) + (event instanceof MessageEvent) + event.isTrusted + event.ports.length);
         };
         channel.port2.postMessage(payload);
         // A port with only listeners stays unstarted until start().
         const quiet = new MessageChannel();
         quiet.port1.addEventListener('message', event => log.push('started:' + event.data));
         quiet.port2.postMessage('early');
         setTimeout(() => quiet.port1.start(), 1);
         addEventListener('message', event => log.push('window:' + event.data + (event.source === window) + event.origin));
         postMessage('hi', '*');
         postMessage('dropped', 'https://example.com');
         let cloneError;
         try { structuredClone(() => {}); } catch (error) { cloneError = error; }
         if (!(cloneError instanceof DOMException) || cloneError.name !== 'DataCloneError') throw Error('clone error ' + cloneError);
         if (structuredClone([1, {a: 2}])[1].a !== 2) throw Error('structuredClone');
         let constructed;
         try { new MessagePort(); } catch (error) { constructed = error; }
         if (!(constructed instanceof TypeError)) throw Error('MessagePort constructor');
         setTimeout(out, 5);",
    );
    assert_eq!(
        log,
        "message:true15atruetrue0,window:hitruenull,timeout,started:early"
    );
}

fn string_timers_and_idle_callbacks(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "setTimeout('var fromString = 7; log.push(\"string:\" + typeof this)');
         setTimeout(() => { log.push('global:' + globalThis.fromString); }, 1);
         requestIdleCallback(deadline => log.push('idle:' + (deadline.timeRemaining() > 0) + deadline.didTimeout));
         // A callback requested during an idle period waits for other work,
         // so its timeout comes first and it runs as a task with didTimeout.
         setTimeout(() => requestIdleCallback(() => requestIdleCallback(deadline => {
           log.push('timed:' + deadline.timeRemaining() + deadline.didTimeout + '@' + performance.now());
           out();
         }, {timeout: 5})), 2);
         const cancelled = requestIdleCallback(() => log.push('cancelled'));
         cancelIdleCallback(cancelled);",
    );
    assert_eq!(log, "string:object,idle:truefalse,global:7,timed:0true@7");
}

fn user_timing_sequences(engine: &ScriptEngine) {
    // The mark/measure calls of Speedometer's benchmark-runner.mjs, plus the
    // option-dictionary overloads.
    let log = run_log(
        engine,
        "const label = name => performance.mark(name);
         label('prepare-start'); label('prepare-end');
         const prepare = performance.measure('runner-prepare', 'prepare-start', 'prepare-end');
         if (!(prepare instanceof PerformanceMeasure) || !(prepare instanceof PerformanceEntry) || prepare.entryType !== 'measure' || prepare.duration < 0) throw Error('runner-prepare');
         for (let i = 0; i < 2; i++) {
           performance.mark(`iteration-${i}-start`);
           performance.mark('warmup-start'); performance.mark('warmup-end');
           performance.mark(`suite-${i}-start`); performance.mark(`suite-${i}-sync-end`);
           performance.mark(`suite-${i}-async-start`); performance.mark(`suite-${i}-async-end`);
           performance.measure('warmup', 'warmup-start', 'warmup-end');
           performance.measure(`suite.${i}-sync`, `suite-${i}-start`, `suite-${i}-sync-end`);
           performance.measure(`suite.${i}-async`, `suite-${i}-async-start`, `suite-${i}-async-end`);
           performance.mark(`iteration-${i}-end`);
           performance.measure(`iteration-${i}`, `iteration-${i}-start`, `iteration-${i}-end`);
         }
         log.push(performance.getEntriesByType('mark').length, performance.getEntriesByType('measure').length, performance.getEntriesByName('warmup').length);
         // A name resolves to its latest mark.
         performance.mark('dup', {startTime: 5}); performance.mark('dup', {startTime: 7, detail: {k: 1}});
         const latest = performance.measure('latest', 'dup');
         log.push(latest.startTime);
         const options = performance.measure('options', {start: 1, duration: 2, detail: [3]});
         log.push(options.startTime + ':' + options.duration + ':' + options.detail[0]);
         const ended = performance.measure('ended', {end: 'dup', duration: 3});
         log.push(ended.startTime + ':' + ended.duration);
         log.push(performance.measure('open').startTime);
         // null converts to an empty options dictionary.
         if (performance.measure('null', null).startTime !== 0) throw Error('null options');
         log.push(performance.getEntriesByName('dup', 'mark')[1].detail.k);
         const mark = new PerformanceMark('manual', {startTime: 3});
         log.push(mark.name + mark.startTime + mark.duration + JSON.stringify(mark.toJSON()));
         let missing, combined, illegal;
         try { performance.measure('x', 'no-such-mark'); } catch (error) { missing = error; }
         try { performance.measure('x', {start: 1}, 'dup'); } catch (error) { combined = error; }
         try { new PerformanceMeasure('x'); } catch (error) { illegal = error; }
         if (!(missing instanceof DOMException) || missing.name !== 'SyntaxError') throw Error('missing mark');
         if (!(combined instanceof TypeError) || !(illegal instanceof TypeError)) throw Error('overload errors');
         const all = performance.getEntries();
         if (all.some((entry, i) => i && all[i - 1].startTime > entry.startTime)) throw Error('entries order');
         performance.clearMarks('dup');
         log.push(performance.getEntriesByName('dup').length);
         performance.clearMarks(); performance.clearMeasures('warmup');
         log.push(performance.getEntriesByType('mark').length, performance.getEntriesByName('warmup').length, performance.getEntries().length);
         if (typeof performance.timeOrigin !== 'number' || !(performance instanceof Performance)) throw Error('timeOrigin');
         out();",
    );
    assert_eq!(
        log,
        "18,9,2,7,1:2:3,4:3,0,1,manual30{\"name\":\"manual\",\"entryType\":\"mark\",\"startTime\":3,\"duration\":0},0,0,0,13"
    );
}

fn advance_turns_report_next_deadline(engine: &ScriptEngine) {
    let mut step = 0;
    let mut deadlines = Vec::new();
    engine
        .with_html_session(
            b"<script>setTimeout(() => setTimeout(() => {}, 15), 30);</script>",
            Duration::from_secs(1),
            &mut |_, errors| {
                assert!(errors.is_empty(), "{errors:?}");
                deadlines.push(next_task_deadline());
                step += 1;
                Ok(match step {
                    1 => Some(SessionAction::Advance(10.)),
                    2 => Some(SessionAction::Advance(30.)),
                    3 => Some(SessionAction::Advance(1000.)),
                    _ => None,
                })
            },
        )
        .unwrap();
    assert_eq!(deadlines, [Some(30.), Some(30.), Some(45.), None]);
}

fn real_clock_measures_work(engine: &mut ScriptEngine) {
    engine.set_clock_mode(Some(ClockMode::Real));
    let log = run_log(
        engine,
        "const start = performance.now();
         let sink = 0;
         for (let i = 0; i < 1000; i++) sink += String(i).length;
         const end = performance.now();
         log.push(end > start, Math.abs(end * 200 - Math.round(end * 200)) < 1e-6);
         out();",
    );
    engine.set_clock_mode(None);
    assert_eq!(log, "true,true");
}

/// Advance replies carry the next deadline to the browser.
#[test]
fn renderer_replies_carry_the_next_deadline() {
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let errors = client
        .open(
            b"<!doctype html><body><script>setTimeout(() => {}, 25);</script>".to_vec(),
            1000,
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(client.next_deadline(), Some(25.));
    assert!(client.advance(10.).unwrap().is_empty());
    assert_eq!(client.next_deadline(), Some(25.));
    assert!(
        client
            .evaluate("requestAnimationFrame(() => {});".into())
            .unwrap()
            .is_empty()
    );
    assert_eq!(client.next_deadline(), Some(1000. / 60.));
    assert!(client.advance(100.).unwrap().is_empty());
    assert_eq!(client.next_deadline(), None);
    client.close().unwrap();
}
