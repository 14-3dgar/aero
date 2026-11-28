#![cfg(feature = "script")]
//! One agent, several realms and documents (PLAN.md step 4): child realms in
//! the agent's compartment sharing the kernel, cross-realm adoption and event
//! dispatch, the Window and Navigator surface, and documents made by script
//! (DOMParser, createHTMLDocument, importNode/adoptNode, replaceChildren).
use aero::script::ScriptEngine;
use std::time::Duration;

/// Runs `script` after parsing (with `check(condition, what)` and a `log`
/// array) and returns the body's `data-log` attribute, asserting no errors.
fn run_log(engine: &ScriptEngine, script: &str) -> String {
    let html = format!(
        "<!doctype html><body><div id=target><i>old</i></div><script>
         const log = [];
         const check = (condition, what) => {{ if (!condition) throw new Error('check failed: ' + what); }};
         const out = () => document.body.setAttribute('data-log', log.join());\n{script}\nout();\n</script>"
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

/// SpiderMonkey initializes once per process, so one test drives the engine
/// (and every document reuses the session's runtime).
#[test]
fn agents_realms_windows_and_script_documents() {
    // createRealm is a test hook.
    let mut engine = ScriptEngine::with_limits(aero::script::ScriptLimits {
        test_hooks: true,
        ..Default::default()
    })
    .unwrap();
    two_realms_in_one_agent(&engine);
    cross_realm_event_dispatch(&engine);
    script_documents_and_replace_children(&engine);
    window_navigator_and_media(&engine);
    media_without_preload_waits_for_play(&engine);
    cross_realm_failures_records_and_limits(&mut engine);
}

fn two_realms_in_one_agent(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const child = globalThis[Symbol.for('aero.agent')].createRealm();
         check(child !== window && child.window === child && child.self === child, 'child window');
         check(child.parent === window && child.top === window && window.parent === window && window.top === window, 'parent/top');
         check(child.frameElement === null && child.document !== document, 'child document');
         check(child.document.readyState === 'complete' && child.document.body.localName === 'body', 'about:blank loaded');
         check(child.document.defaultView === child && document.defaultView === window, 'defaultView');
         check(child.Element !== Element && child.Object !== Object, 'separate interfaces');
         check(Object.getPrototypeOf(child) === child.Window.prototype, 'child Window');
         // Wrappers use the prototypes of the realm that owns the node's document.
         const made = child.document.createElement('p');
         check(Object.getPrototypeOf(made) === child.HTMLParagraphElement.prototype && made instanceof child.Element && !(made instanceof Element), 'child prototypes');
         check(made.ownerDocument === child.document, 'child owner');
         // A node of this realm adopted into the child's document keeps its
         // identity and listeners and takes the child's prototypes.
         const div = document.createElement('div');
         div.appendChild(document.createTextNode('moved'));
         let clicks = 0;
         div.addEventListener('click', () => ++clicks);
         check(Object.getPrototypeOf(div) === HTMLDivElement.prototype, 'own prototype');
         const text = div.firstChild;
         check(child.document.adoptNode(div) === div, 'adoptNode returns the node');
         check(Object.getPrototypeOf(div) === child.HTMLDivElement.prototype && div instanceof child.Element, 'adopted prototype');
         check(Object.getPrototypeOf(text) === child.Text.prototype && div.firstChild === text, 'adopted subtree');
         check(div.ownerDocument === child.document && text.ownerDocument === child.document, 'adopted owner');
         div.dispatchEvent(new Event('click'));
         check(clicks === 1, 'listener kept');
         // Insertion adopts implicitly; moving back restores this realm's prototypes.
         const span = document.createElement('span');
         child.document.body.appendChild(span);
         check(span.parentNode === child.document.body && span.isConnected && span instanceof child.Element, 'implicit adoption');
         document.body.appendChild(span);
         check(Object.getPrototypeOf(span) === HTMLSpanElement.prototype && span.ownerDocument === document, 'adopted back');
         child.document.body.append(div);
         check(child.document.body.textContent === 'moved' && child.document.querySelector('div') === div, 'child tree');
         // Inserted scripts run in their document's realm.
         const script = child.document.createElement('script');
         script.textContent = 'globalThis.ranIn = window;';
         child.document.body.appendChild(script);
         check(child.ranIn === child && !('ranIn' in window), 'script realm');
         // Nodes of this realm's script documents and fragments move into the
         // child's document.
         const parsed = new DOMParser().parseFromString('<em>x</em><em>y</em>', 'text/html');
         child.document.body.replaceChildren(...parsed.body.childNodes);
         check(child.document.body.innerHTML === '<em>x</em><em>y</em>' && parsed.body.firstChild === null, 'cross-realm replaceChildren');
         check(child.document.body.firstChild instanceof child.Element && child.document.body.firstChild.ownerDocument === child.document, 'moved into child');
         const fragment = document.createDocumentFragment();
         fragment.append('a', 'b');
         child.document.body.replaceChildren(fragment);
         check(child.document.body.textContent === 'ab' && fragment.childNodes.length === 0, 'cross-realm fragment');
         // Timers are the child's: `this` is the child window.
         child.setTimeout(function () { log.push(this === child ? 'child timer' : 'wrong this'); out(); }, 0);
         log.push('created');",
    );
    assert_eq!(log, "created,child timer");
}

fn cross_realm_event_dispatch(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const child = globalThis[Symbol.for('aero.agent')].createRealm();
         class TodoEvent extends Event {
           #id;
           constructor(id) { super('todo', {bubbles: true, cancelable: true}); this.#id = id; }
           get id() { return this.#id; }
         }
         // Listeners created in the child realm read the parent's events.
         child.eval(`
           globalThis.seen = [];
           document.body.addEventListener('ping', e => seen.push('body:' + e.detail.n + ':' + (e.target === document.body) + ':' + e.eventPhase + ':' + (e instanceof Event)));
           window.addEventListener('ping', e => seen.push('window:' + (e.currentTarget === window)));
           document.body.addEventListener('todo', e => { seen.push('todo:' + e.id); e.preventDefault(); });
         `);
         const ping = new CustomEvent('ping', {detail: {n: 7}, bubbles: true});
         check(child.document.body.dispatchEvent(ping), 'not canceled');
         check(ping.target === child.document.body && ping.eventPhase === 0, 'event after dispatch');
         const todo = new TodoEvent(42);
         check(EventTarget.prototype.dispatchEvent.call(child.document.body, todo) === false, 'canceled in child');
         check(todo.defaultPrevented && todo.id === 42, 'subclass fields');
         log.push(...child.seen);
         // The child's constructors dispatch on this realm's nodes too.
         document.body.addEventListener('pong', e => log.push('pong:' + e.detail + ':' + (e instanceof child.CustomEvent) + ':' + (e instanceof CustomEvent)));
         document.body.dispatchEvent(new child.CustomEvent('pong', {detail: 3}));
         // Abort signals and DOMExceptions cross realms too.
         const controller = new child.AbortController();
         let aborted = false;
         document.body.addEventListener('never', () => {}, {signal: controller.signal});
         controller.signal.addEventListener('abort', () => aborted = true);
         controller.abort();
         check(aborted && AbortSignal.prototype.throwIfAborted.length === 0, 'abort');
         try { AbortSignal.prototype.throwIfAborted.call(controller.signal); } catch (error) {
           log.push(error.name + ':' + (error instanceof child.DOMException));
         }",
    );
    assert_eq!(
        log,
        "body:7:true:2:false,window:true,todo:42,pong:3:true:false,AbortError:true"
    );
}

fn script_documents_and_replace_children(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const doc = new DOMParser().parseFromString('<p id=a>one</p><p>two<b>!</b></p><script>globalThis.parsedRan = true<\\/script>', 'text/html');
         check(doc instanceof Document && doc !== document && doc.defaultView === null, 'parsed document');
         check(doc.readyState === 'complete' && doc.documentElement.localName === 'html', 'parsed tree');
         check(doc.body.childNodes.length === 3 && doc.getElementById('a').textContent === 'one', 'parsed lookups');
         check(doc.querySelector('b').ownerDocument === doc && doc.body.isConnected, 'parsed owner');
         check(document.getElementById('a') === null, 'separate documents');
         // Events in a document without a browsing context stop at the document.
         let reachedWindow = false;
         const reach = () => reachedWindow = true;
         window.addEventListener('probe', reach);
         doc.body.dispatchEvent(new Event('probe', {bubbles: true}));
         check(!reachedWindow, 'no window in path');
         window.removeEventListener('probe', reach);
         const target = document.getElementById('target');
         new MutationObserver(list => { for (const record of list) log.push(record.target.id + ':' + record.addedNodes.length + '-' + record.removedNodes.length); out(); })
           .observe(target, {childList: true});
         const first = doc.body.firstChild;
         target.replaceChildren(...doc.body.childNodes);
         check(target.innerHTML === '<p id=\"a\">one</p><p>two<b>!</b></p><script>globalThis.parsedRan = true<\\/script>', 'moved markup');
         check(doc.body.childNodes.length === 0 && target.firstChild === first, 'moved identity');
         check(first.ownerDocument === document && first.isConnected, 'moved owner');
         check(!('parsedRan' in globalThis), 'parsed scripts never run');
         check(document.getElementById('a') === first, 'connected lookup');
         log.push('moved');
         // Strings become text; no arguments empties the node.
         const holder = document.createElement('div');
         holder.replaceChildren('a', document.createElement('br'), 'b');
         check(holder.innerHTML === 'a<br>b', 'converted nodes');
         holder.replaceChildren();
         check(holder.childNodes.length === 0, 'emptied');
         // createHTMLDocument, importNode and adoptNode.
         const made = document.implementation.createHTMLDocument('T & <t>');
         check(made.head.firstChild.textContent === 'T & <t>' && made.body.childNodes.length === 0, 'created document');
         const element = made.createElement('section');
         check(element.ownerDocument === made, 'created owner');
         made.body.appendChild(element);
         const imported = document.importNode(made.body, true);
         check(imported.ownerDocument === document && imported.firstChild.localName === 'section' && imported.parentNode === null, 'imported');
         check(element.parentNode === made.body, 'import copies');
         document.adoptNode(element);
         check(element.ownerDocument === document && element.parentNode === null && made.body.childNodes.length === 0, 'adopted');
         try { document.adoptNode(made); } catch (error) { log.push(error.name); }
         try { new DOMParser().parseFromString('<a/>', 'text/xml'); } catch (error) { log.push(error.name); }",
    );
    assert_eq!(log, "moved,NotSupportedError,NotSupportedError,target:3-1");
}

fn window_navigator_and_media(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "check(Object.getPrototypeOf(window) === Window.prototype && Object.getPrototypeOf(Object.getPrototypeOf(Window.prototype)) === EventTarget.prototype && Object.prototype.toString.call(Object.getPrototypeOf(Window.prototype)) === '[object WindowProperties]', 'Window chain');
         check(window instanceof EventTarget && String(window) === '[object Window]', 'Window brand');
         try { new Window(); check(false, 'Window constructor'); } catch (error) { check(error instanceof TypeError, 'illegal constructor'); }
         check(self === window && frames === window && parent === window && top === window, 'window aliases');
         check(frameElement === null && opener === null && devicePixelRatio === 1 && screenX === 0 && screenY === 0, 'window values');
         check(name === '' && (name = 'main', name === 'main'), 'name');
         check(screen.width === innerWidth && screen.colorDepth === 24, 'screen');
         scrollTo(0, 10); scrollBy({top: 5}); scroll(0, 0);
         check(scrollY === 0, 'host-owned scrolling');
         check(matchMedia('(min-width: 500px)').matches && !matchMedia('(max-width: 500px)').matches, 'width queries');
         check(matchMedia('(min-height: 100px) and (max-height: 700px)').matches, 'height queries');
         check(matchMedia('(prefers-color-scheme: light)').matches && !matchMedia('(prefers-color-scheme: dark)').matches, 'color scheme');
         check(!matchMedia('(prefers-reduced-motion: reduce)').matches, 'reduced motion');
         const list = matchMedia('  (MIN-WIDTH: 500px) ');
         check(list.media === '(min-width: 500px)' && list instanceof MediaQueryList && list instanceof EventTarget, 'media list');
         list.addListener(() => {});
         check(getSelection().rangeCount === 0 && document.getSelection() === getSelection() && String(getSelection()) === '', 'selection');
         check(navigator.userAgent.includes('Aero/') && navigator.language === 'en-US' && navigator.languages[0] === 'en-US', 'navigator');
         check(navigator.platform === 'Linux x86_64' && navigator.vendor === 'Google Inc.' && navigator.hardwareConcurrency >= 1, 'navigator values');
         check(navigator.cookieEnabled === true && navigator.wakeLock === undefined && navigator instanceof Navigator, 'navigator shape');
         check(typeof structuredClone === 'function' && structuredClone({a: [1]}).a[0] === 1, 'structuredClone');
         navigator.clipboard.writeText('copied').then(value => { log.push('clipboard:' + value); out(); });
         log.push('window');",
    );
    assert_eq!(log, "window,clipboard:undefined");
}

/// preload=none suspends the resource fetch (no player, no decoders) until
/// play(); other preload values start loading at once.
fn media_without_preload_waits_for_play(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const video = document.createElement('video');
         video.preload = 'none';
         const source = document.createElement('source');
         source.src = 'https://media.test/clip.webm';
         video.append(source);
         document.body.append(video);
         for (const type of ['loadstart', 'suspend', 'error']) video.addEventListener(type, () => { log.push(type); out(); });
         video.load();
         log.push('loaded:' + video.networkState + ':' + (video.currentSrc === 'https://media.test/clip.webm'));
         video.play().catch(() => {});
         log.push('played:' + video.networkState);
         const eager = document.createElement('video');
         eager.src = 'https://media.test/other.webm';
         eager.load();
         log.push('eager:' + eager.networkState);",
    );
    assert!(
        log.starts_with("loaded:1:true,played:2,eager:2,loadstart,suspend"),
        "{log}"
    );
}

fn cross_realm_failures_records_and_limits(engine: &mut ScriptEngine) {
    let log = run_log(
        engine,
        "const child = globalThis[Symbol.for('aero.agent')].createRealm();
         // A rejected insertion leaves a node of another realm where it was.
         const kept = child.document.createElement('p');
         child.document.body.appendChild(kept);
         try { document.createTextNode('x').appendChild(kept); check(false, 'text parent'); } catch (error) { log.push(error.name); }
         check(kept.parentNode === child.document.body && kept.ownerDocument === child.document, 'kept in child');
         check(kept instanceof child.Element && !(kept instanceof Element), 'kept prototypes');
         const target = document.getElementById('target');
         try { child.document.body.insertBefore(target, child.document.createElement('i')); check(false, 'stray reference'); } catch (error) { log.push(error.name); }
         check(target.parentNode === document.body && target.ownerDocument === document && target instanceof Element, 'kept in parent');
         // Records queued before a move name the moved node, not a stale copy.
         let removed = null;
         new child.MutationObserver(list => {
           removed = list[1].removedNodes[0];
           log.push('moved:' + (removed === moving) + ':' + (removed.parentNode === document.body));
           out();
         }).observe(child.document.body, {childList: true});
         const moving = child.document.createElement('span');
         child.document.body.appendChild(moving);
         document.body.appendChild(moving);
         // Records of several documents reach one observer in queue order.
         const both = new MutationObserver(list => { log.push('both:' + list.map(record => record.attributeName).join('')); out(); });
         both.observe(target, {attributes: true});
         both.observe(child.document.body, {attributes: true});
         child.document.body.setAttribute('a', '');
         target.setAttribute('b', '');
         // Timer handles are per global: the child cannot cancel ours.
         const timer = setTimeout(() => { log.push('timer'); out(); }, 0);
         child.clearTimeout(timer);
         child.cancelAnimationFrame(requestAnimationFrame(() => { log.push('frame'); out(); }));
         // Script documents parse with scripting disabled and without
         // declarative shadow roots.
         const parsed = new DOMParser().parseFromString('<div><noscript><p>x</p></noscript></div><section><template shadowrootmode=open><b>s</b></template></section>', 'text/html');
         check(parsed.querySelector('noscript p') !== null, 'noscript markup');
         const section = parsed.querySelector('section');
         check(section.shadowRoot === null && section.firstElementChild.localName === 'template', 'template kept');
         check(section.firstElementChild.content.firstChild.localName === 'b', 'template content');
         // The realm limit (16 by default, the top-level realm included).
         let made = 1;
         try { for (;;) { globalThis[Symbol.for('aero.agent')].createRealm(); made++; } } catch (error) { log.push(error.name); }
         log.push('realms:' + (made + 1));",
    );
    assert_eq!(
        log,
        "TypeError,NotFoundError,TypeError,realms:16,moved:true:true,both:ab,timer,frame"
    );
    // The node budget spans every arena of the agent.
    let limits = engine.limits();
    engine.set_limits(aero::script::ScriptLimits {
        max_nodes: 3_000,
        ..limits
    });
    let log = run_log(
        engine,
        "const child = globalThis[Symbol.for('aero.agent')].createRealm();
         for (let i = 0; i < 2000; i++) child.document.body.appendChild(child.document.createElement('i'));
         try { for (let i = 0; i < 2000; i++) document.createElement('i'); check(false, 'agent budget'); } catch (error) { log.push(error.message); }
         try { new DOMParser().parseFromString('<p>x</p>'.repeat(1000), 'text/html'); check(false, 'parsed budget'); } catch (error) { log.push(error.message); }",
    );
    engine.set_limits(limits);
    assert_eq!(log, "DOM node budget exceeded,DOM node budget exceeded");
}

/// Child realms, their wrappers, listeners and timers survive a full GC after
/// every turn once page code dropped every reference to the child window; the
/// session runtime is reused by the next document without leaking globals.
#[test]
fn child_realms_survive_collection_and_runtime_is_reused() {
    use aero::script::client::ScriptClient;
    let mut client = ScriptClient::spawn_with_env(
        std::path::Path::new(env!("CARGO_BIN_EXE_aero")),
        &[("AERO_GC_STRESS", "1"), ("AERO_TEST_HOOKS", "1")],
    )
    .unwrap();
    let errors = client
        .open(
            br#"<!doctype html><body><script>
            globalThis.leaked = true;
            {
              const child = globalThis[Symbol.for('aero.agent')].createRealm();
              child.eval("globalThis.kept = {n: 1}; document.body.addEventListener('x', () => kept.n++);");
              child.setTimeout(() => { globalThis.childBody = child.document.body; }, 5);
              child.document.body.appendChild(document.createElement('div'));
            }
            </script>"#
                .to_vec(),
            2000,
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(client.evaluate("void 0".into()).unwrap().is_empty());
    assert!(client.advance(10.).unwrap().is_empty());
    let errors = client
        .evaluate(
            r#"
            if (!globalThis.childBody) throw Error('child timer did not run');
            const child = childBody.ownerDocument.defaultView;
            childBody.dispatchEvent(new Event('x'));
            if (child.kept.n !== 2 || child.parent !== window) throw Error('child realm state');
            if (!(childBody.firstChild instanceof child.Element)) throw Error('child wrapper prototype');
            "#
            .into(),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let pid = client.process_id();
    client.close().unwrap();
    let errors = client
        .open(
            b"<!doctype html><script>if ('leaked' in globalThis || 'childBody' in globalThis) throw Error('previous document leaked');</script>"
                .to_vec(),
            2000,
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        client.process_id(),
        pid,
        "one renderer process (and runtime)"
    );
    client.close().unwrap();
}
