#![cfg(feature = "script")]
//! ResizeObserver, IntersectionObserver and PerformanceObserver (GAPS.md G5,
//! G6, G10): observations made in the rendering step after animation frame
//! callbacks, against the document's layout (an 800x600 viewport).
use aero::script::ScriptEngine;
use std::time::Duration;

/// Runs `script` (with `check(condition, what)`, a `log` array and `done()`,
/// which writes the log to the body) and returns the body's `data-log`
/// attribute once every task ran, asserting no script errors.
fn run(engine: &ScriptEngine, body: &str, script: &str) -> String {
    let html = format!(
        "<!doctype html><style>body {{ margin: 0 }}</style><body>{body}<script>
         const log = [];
         const check = (condition, what) => {{ if (!condition) throw new Error('check failed: ' + what); }};
         const done = () => document.body.setAttribute('data-log', log.join(' '));
         // Resolves after the next frame's rendering step (a task queued
         // from its animation frame callback runs after the step).
         const frame = () => new Promise(resolve => requestAnimationFrame(() => setTimeout(resolve, 0)));
         const frames = async count => {{ for (let i = 0; i < count; i++) await frame(); }};\n{script}\n</script>"
    );
    let mut loader = |_: &str| -> anyhow::Result<Option<Vec<u8>>> { Ok(None) };
    let result = engine
        .execute_html_with_resources(
            html.as_bytes(),
            Duration::from_secs(10),
            Some("https://example.test/"),
            &mut loader,
        )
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
fn layout_observers() {
    let engine = ScriptEngine::new().unwrap();
    resize_observer(&engine);
    resize_observer_boxes_and_loop_limit(&engine);
    intersection_observer(&engine);
    intersection_thresholds_margins_and_roots(&engine);
    intersection_nuxt_pattern(&engine);
    observers_in_iframes(&engine);
    performance_observer(&engine);
    no_rendering_steps_without_observers(&engine);
}

fn resize_observer(engine: &ScriptEngine) {
    let log = run(
        engine,
        "<div id=box style='width: 100px; height: 50px; padding: 5px 7px; border: 2px solid'></div>
         <span id=inline>text</span><div id=hidden style='display: none'></div>",
        "const box = document.getElementById('box');
         const calls = [];
         const observer = new ResizeObserver((entries, self) => {
           check(self === observer, 'observer argument');
           calls.push(entries.map(entry => {
             const r = entry.contentRect, c = entry.contentBoxSize[0], b = entry.borderBoxSize[0];
             return `${entry.target.id}:${r.x},${r.y},${r.width}x${r.height}/${c.inlineSize}x${c.blockSize}/${b.inlineSize}x${b.blockSize}`;
           }).join(';'));
         });
         check(typeof ResizeObserverEntry === 'function' && typeof ResizeObserverSize === 'function', 'interfaces');
         try { observer.observe(document); check(false, 'non-element target'); } catch (e) { check(e instanceof TypeError, 'TypeError'); }
         try { observer.observe(box, {box: 'nope'}); check(false, 'bad box'); } catch (e) { check(e instanceof TypeError, 'box TypeError'); }
         observer.observe(box);
         observer.observe(document.getElementById('inline'));
         observer.observe(document.getElementById('hidden'));
         (async () => {
           // Callbacks run in the rendering step, after animation frame callbacks.
           await frame();
           log.push('initial=' + calls.join('|'));
           calls.length = 0;
           await frames(2);
           log.push('unchanged=' + calls.length);
           box.style.width = '120px';
           await frames(2);
           log.push('changed=' + calls.join('|'));
           calls.length = 0;
           observer.unobserve(box);
           box.style.width = '130px';
           await frames(2);
           log.push('unobserved=' + calls.length);
           observer.observe(box);
           await frame();
           log.push('reobserved=' + calls.length);
           observer.disconnect();
           box.style.width = '10px';
           await frames(2);
           log.push('disconnected=' + calls.length);
           done();
         })();",
    );
    assert_eq!(
        log,
        "initial=box:7,5,100x50/100x50/118x64;inline:0,0,0x0/0x0/0x0;hidden:0,0,0x0/0x0/0x0 \
         unchanged=0 changed=box:7,5,120x50/120x50/138x64 unobserved=0 reobserved=1 disconnected=1"
    );
}

fn resize_observer_boxes_and_loop_limit(engine: &ScriptEngine) {
    let log = run(
        engine,
        "<div id=outer style='width: 200px; height: 100px'><div id=inner style='height: 10px; padding: 3px'></div></div>",
        "const outer = document.getElementById('outer'), inner = document.getElementById('inner');
         const seen = [];
         const border = new ResizeObserver(entries => {
           for (const entry of entries) seen.push(entry.target.id + ':' + entry.borderBoxSize[0].inlineSize + 'x' + entry.borderBoxSize[0].blockSize);
         });
         border.observe(inner, {box: 'border-box'});
         // A content-box observer sees the padding change as a narrower content box.
         const content = new ResizeObserver(entries => seen.push('content:' + entries.length));
         content.observe(inner);
         const errors = [];
         addEventListener('error', event => { errors.push(event.message); event.preventDefault(); });
         (async () => {
           await frame();
           log.push(seen.join(','));
           seen.length = 0;
           inner.style.padding = '4px';
           await frames(2);
           log.push(seen.join(','));
           // Deeper first: the inner change after the outer notification is
           // delivered in the same step (depth increases).
           const order = [];
           const nested = new ResizeObserver(entries => {
             for (const entry of entries) {
               order.push(entry.target.id);
               if (entry.target === outer) inner.style.height = '20px';
             }
           });
           nested.observe(outer);
           nested.observe(inner);
           await frame();
           log.push('order=' + order.join(','));
           nested.disconnect();
           // A notification that changes a target at the same depth is skipped.
           const self = new ResizeObserver(entries => { for (const entry of entries) entry.target.style.width = (entry.contentRect.width + 1) + 'px'; });
           self.observe(outer);
           await frame();
           self.disconnect();
           log.push('errors=' + errors.length + ':' + errors[0]);
           done();
         })();",
    );
    assert_eq!(
        log,
        "inner:200x16,content:1 inner:200x18,content:1 order=outer,inner,inner \
         errors=1:ResizeObserver loop completed with undelivered notifications."
    );
}

fn intersection_observer(engine: &ScriptEngine) {
    let log = run(
        engine,
        "<div id=visible style='height: 100px'></div><div style='height: 1000px'></div><div id=below style='height: 100px'></div>",
        "const visible = document.getElementById('visible'), below = document.getElementById('below');
         const records = [];
         // Notified first (observing first): takes the records of `observer`
         // queued in the same rendering step, before its callback runs.
         let armed = false, taken = [];
         const spy = new IntersectionObserver(() => { if (armed) taken = observer.takeRecords(); });
         spy.observe(below);
         const observer = new IntersectionObserver((entries, self) => {
           check(self === observer, 'observer argument');
           for (const e of entries) {
             const b = e.boundingClientRect, i = e.intersectionRect, r = e.rootBounds;
             records.push(`${e.target.id}:${e.isIntersecting}:${e.intersectionRatio}:${b.y},${b.height}:${i.height}:${r.width}x${r.height}`);
           }
         });
         check(observer.root === null && observer.rootMargin === '0px 0px 0px 0px' && observer.thresholds.length === 1 && observer.thresholds[0] === 0, 'defaults');
         observer.observe(visible);
         observer.observe(below);
         observer.observe(visible);
         (async () => {
           await frames(2);
           log.push(records.join(';'));
           records.length = 0;
           await frames(2);
           log.push('quiet=' + records.length);
           // A style change moves the target into view.
           below.style.marginTop = '-900px';
           await frames(2);
           log.push(records.join(';'));
           records.length = 0;
           // takeRecords returns entries queued before the callback ran.
           armed = true;
           below.style.marginTop = '0px';
           await frames(2);
           log.push('taken=' + taken.length + ':' + taken.map(e => e.target.id + ':' + e.isIntersecting).join());
           await frames(2);
           log.push('after=' + records.length);
           const entry = new IntersectionObserverEntry({time: 1, target: below, intersectionRatio: 0.5, isIntersecting: true,
             boundingClientRect: {x: 1, y: 2, width: 3, height: 4}, intersectionRect: {}, rootBounds: null});
           log.push('constructed=' + entry.intersectionRatio + ',' + entry.boundingClientRect.height + ',' + entry.rootBounds);
           done();
         })();",
    );
    assert_eq!(
        log,
        "visible:true:1:0,100:100:800x600;below:false:0:1100,100:0:800x600 quiet=0 \
         below:true:1:200,100:100:800x600 taken=1:below:false after=0 constructed=0.5,4,null"
    );
}

fn intersection_thresholds_margins_and_roots(engine: &ScriptEngine) {
    let log = run(
        engine,
        "<div id=target style='height: 100px; margin-top: 550px'></div>
         <div id=scroller style='height: 100px; overflow: hidden; border: 5px solid'>
           <div style='height: 150px'></div><div id=clipped style='height: 50px'></div></div>",
        "const target = document.getElementById('target');
         const ratios = [];
         const observer = new IntersectionObserver(entries => {
           for (const e of entries) ratios.push(e.intersectionRatio.toFixed(2));
         }, {threshold: [1, 0, 0.5]});
         check(observer.thresholds.join() === '0,0.5,1', 'sorted thresholds');
         try { new IntersectionObserver(() => {}, {threshold: 2}); check(false, 'range'); } catch (e) { check(e instanceof RangeError, 'RangeError'); }
         try { new IntersectionObserver(() => {}, {rootMargin: '10em'}); check(false, 'margin'); } catch (e) { check(e.name === 'SyntaxError', 'SyntaxError'); }
         try { new IntersectionObserver(() => {}, {root: {}}); check(false, 'root'); } catch (e) { check(e instanceof TypeError, 'root TypeError'); }
         check(new IntersectionObserver(() => {}, {rootMargin: '1px 2%'}).rootMargin === '1px 2% 1px 2%', 'margin serialization');
         observer.observe(target);
         const margined = [];
         // A bottom margin of 50% grows the root by 300px: the target is inside.
         new IntersectionObserver(entries => {
           for (const e of entries) margined.push(e.isIntersecting + ':' + e.rootBounds.height);
         }, {rootMargin: '0px 0px 50%'}).observe(target);
         const clipped = [];
         const scroller = document.getElementById('scroller');
         const inner = new IntersectionObserver(entries => {
           for (const e of entries) clipped.push(e.target.id + ':' + e.isIntersecting + ':' + e.rootBounds.height);
         }, {root: scroller});
         inner.observe(document.getElementById('clipped'));
         // An overflow-clipping ancestor clips for the viewport root too.
         const viewportClip = [];
         new IntersectionObserver(entries => {
           for (const e of entries) viewportClip.push(e.isIntersecting);
         }).observe(document.getElementById('clipped'));
         // A target outside the root never intersects it.
         const outside = [];
         new IntersectionObserver(entries => {
           for (const e of entries) outside.push(e.isIntersecting + ':' + e.rootBounds);
         }, {root: scroller}).observe(target);
         (async () => {
           await frames(2);
           log.push('ratios=' + ratios.join());
           ratios.length = 0;
           // 60 of 100px visible stays between the same thresholds.
           target.style.marginTop = '540px';
           await frames(2);
           log.push('within=' + ratios.length);
           // Fully visible crosses the 1 threshold.
           target.style.marginTop = '500px';
           await frames(2);
           log.push('full=' + ratios.join());
           log.push('margin=' + margined.join());
           log.push('clipped=' + clipped.join() + ' viewport=' + viewportClip.join() + ' outside=' + outside.join());
           done();
         })();",
    );
    assert_eq!(
        log,
        "ratios=0.50 within=0 full=1.00 margin=true:900 \
         clipped=clipped:false:100 viewport=false outside=false:null"
    );
}

fn intersection_nuxt_pattern(engine: &ScriptEngine) {
    // NuxtLink: observe each link from an idle-callback fallback timer, then
    // unobserve it in the callback once it is visible and prefetch.
    let log = run(
        engine,
        "<a id=one href=/a>a</a><a id=two href=/b>b</a><div style='height: 2000px'></div><a id=far href=/c>c</a>",
        "const prefetched = [];
         let observer;
         const observe = link => setTimeout(() => {
           observer ??= new IntersectionObserver(entries => {
             for (const entry of entries) {
               if (!entry.isIntersecting && entry.intersectionRatio <= 0) continue;
               observer.unobserve(entry.target);
               prefetched.push(entry.target.id);
             }
           });
           observer.observe(link);
         }, 1);
         for (const link of document.links) observe(link);
         setTimeout(() => { log.push(prefetched.join()); done(); }, 200);",
    );
    assert_eq!(log, "one,two");
}

fn observers_in_iframes(engine: &ScriptEngine) {
    let log = run(
        engine,
        "<iframe id=frame style='width: 300px; height: 200px; border: 0' srcdoc=\"<body style='margin: 0'><div id=inside style='width: 50px; height: 20px'></div>\"></iframe>",
        "const iframe = document.getElementById('frame');
         iframe.addEventListener('load', () => {
           const win = iframe.contentWindow, inside = win.document.getElementById('inside');
           const seen = [];
           new win.ResizeObserver(entries => {
             for (const e of entries) seen.push('resize:' + e.contentRect.width + 'x' + e.contentRect.height);
           }).observe(inside);
           new win.IntersectionObserver(entries => {
             for (const e of entries) seen.push('intersect:' + e.isIntersecting + ':' + e.rootBounds.width + 'x' + e.rootBounds.height);
           }).observe(inside);
           // An observer of the parent realm observing the frame's element.
           new ResizeObserver(entries => seen.push('parent:' + entries[0].contentRect.width)).observe(inside);
           setTimeout(() => { log.push(seen.sort().join()); done(); }, 100);
         });",
    );
    assert_eq!(log, "intersect:true:300x200,parent:50,resize:50x20");
}

fn performance_observer(engine: &ScriptEngine) {
    let log = run(
        engine,
        "",
        "check(PerformanceObserver.supportedEntryTypes.join() === 'mark,measure,navigation,paint', 'supported types');
         performance.mark('early');
         const lists = [];
         const observer = new PerformanceObserver((list, self) => {
           check(self === observer && list instanceof PerformanceObserverEntryList, 'callback arguments');
           lists.push(list.getEntries().map(entry => entry.entryType + ':' + entry.name).join('+'));
         });
         observer.observe({entryTypes: ['mark', 'measure', 'bogus']});
         try { observer.observe({type: 'mark'}); check(false, 'mode change'); } catch (e) { check(e.name === 'InvalidModificationError', 'mode'); }
         try { observer.observe({}); check(false, 'no types'); } catch (e) { check(e instanceof TypeError, 'TypeError'); }
         performance.mark('a');
         performance.measure('a-to-now', 'a');
         const buffered = [];
         new PerformanceObserver(list => buffered.push(...list.getEntriesByType('mark').map(e => e.name))).observe({type: 'mark', buffered: true});
         const taken = new PerformanceObserver(() => log.push('taken-callback'));
         taken.observe({type: 'measure'});
         performance.measure('m2');
         const records = taken.takeRecords();
         const paints = [];
         new PerformanceObserver(list => paints.push(...list.getEntries().map(e => e.name))).observe({type: 'paint', buffered: true});
         const navigations = [];
         new PerformanceObserver(list => navigations.push(...list.getEntries().map(e => e.entryType + ':' + (e.loadEventEnd >= e.domContentLoadedEventEnd)))).observe({type: 'navigation', buffered: true});
         addEventListener('load', () => setTimeout(() => {
           const nav = performance.getEntriesByType('navigation')[0];
           check(nav instanceof PerformanceNavigationTiming && nav.name === location.href && nav.duration >= 0, 'navigation entry');
           check(performance.timing.navigationStart > 0 && typeof performance.toJSON().timing === 'object', 'legacy timing');
           log.push(lists.join('|'), buffered.join(), 'taken=' + records.length, paints.join(), navigations.join());
           done();
         }, 0));",
    );
    assert_eq!(
        log,
        "mark:a+measure:a-to-now+measure:m2 early,a taken=1 first-paint,first-contentful-paint navigation:true"
    );
}

fn no_rendering_steps_without_observers(engine: &ScriptEngine) {
    // Without observers no frame is scheduled for them: with nothing else
    // scheduled the virtual clock does not move. A disconnected observer
    // stops scheduling too.
    let log = run(
        engine,
        "<div id=box></div>",
        "const box = document.getElementById('box');
         const start = performance.now();
         setTimeout(() => {
           box.style.width = '10px';
           setTimeout(() => {
             log.push('idle=' + (performance.now() - start < 100));
             const observer = new ResizeObserver(() => {});
             observer.observe(box);
             requestAnimationFrame(() => setTimeout(() => {
               observer.disconnect();
               const before = performance.now();
               box.style.width = '20px';
               setTimeout(() => {
                 log.push('after-disconnect=' + (performance.now() - before < 10));
                 done();
               }, 0);
             }, 0));
           }, 0);
         }, 0);",
    );
    assert_eq!(log, "idle=true after-disconnect=true");
}
