#![cfg(feature = "script")]
//! Iframes and browsing contexts (PLAN.md step 7, fixtures/script/iframe):
//! the synchronous about:blank load, src and srcdoc navigations with one load
//! event each, access between the realms (contentDocument, expandos, child
//! functions, a parent KeyboardEvent dispatched into the child), the child's
//! own viewport and layout, removal stopping the child's timers, discarded
//! windows (closed, no callbacks, collectable), subresources of about:srcdoc
//! and about:blank documents, attribute changes back to about:blank and
//! self-framing pages, and stylesheets script adds after a document's load
//! (link load/error events included).
use aero::script::{ScriptEngine, ScriptResult, ScriptView, resources::ThreadedResources};
use std::time::Duration;

const BASE: &str = "file:///fixture/iframe/";

/// Documents of another origin (cross_origin_frames).
const OTHER: &str = "https://other.test/";
const OTHER_FRAME: &str = r#"<!doctype html><body><script>
window.addEventListener('message', event => {
  let parentDocument = 'readable';
  try { parent.document; } catch (error) { parentDocument = error.name; }
  event.source.postMessage({got: event.data, origin: event.origin, fromParent: event.source === parent,
    topIsParent: top === parent, parentDocument, frameElement: frameElement, url: location.href}, '*');
});
let named = 'missing';
try { named = parent.sibling === parent.frames[1] && parent.sibling.self === parent.frames[1] ? 'sibling' : 'other'; } catch (error) { named = error.name; }
parent.postMessage('ready:' + named, '*');
</script>"#;

fn fixture(url: &str) -> Option<Vec<u8>> {
    if let Some(name) = url.strip_prefix(OTHER) {
        return match name {
            "frame.html" => Some(OTHER_FRAME.as_bytes().to_vec()),
            "second.html" => Some(b"<!doctype html><title>second</title>".to_vec()),
            _ => None,
        };
    }
    // Query and fragment are not part of the file name.
    let name = url.strip_prefix(BASE)?;
    let name = &name[..name.find(['?', '#']).unwrap_or(name.len())];
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/script/iframe/");
    std::fs::read(format!("{path}{name}")).ok()
}

fn run(engine: &ScriptEngine, html: &[u8]) -> ScriptResult {
    let mut loader = ThreadedResources::new(fixture);
    engine
        .execute_html_with_loader(
            html,
            Duration::from_secs(5),
            ScriptView {
                url: Some(format!("{BASE}index.html")),
                ..Default::default()
            },
            &mut loader,
        )
        .unwrap()
}

fn body_attribute(result: &ScriptResult, name: &str) -> Option<String> {
    let body = result.document.find_element("body")?;
    let aero::dom::NodeKind::Element(element) = &result.document.node(body).kind else {
        return None;
    };
    element.attr(name).map(str::to_owned)
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn iframes_and_browsing_contexts() {
    let mut engine = ScriptEngine::new().unwrap();
    fixture_page(&engine);
    borrowed_history_methods(&engine);
    navigation_order_and_failures(&engine);
    nested_frames_and_test_hook(&engine);
    // The gc() test hook from here on.
    engine.set_limits(aero::script::ScriptLimits {
        test_hooks: true,
        ..engine.limits()
    });
    discarded_contexts(&engine);
    inherited_base_urls_and_blank_navigations(&engine);
    names_reused_indices_and_self_removal(&engine);
    dynamic_stylesheets_and_link_events(&engine);
    preload_link_events(&engine);
    cross_origin_frames(&engine);
}

fn cross_origin_frames(engine: &ScriptEngine) {
    // A cross-origin document loads in its own realm. Each side sees the
    // other's window as a cross-origin window object: postMessage, self,
    // top, length and location navigation work, the document does not (a
    // SecurityError, contentDocument null, frameElement null). Messages
    // carry the sender's origin and window; a target origin that does not
    // match drops the message.
    let result = run(
        engine,
        br#"<!doctype html><body><script>
        const trace = [];
        const frame = document.createElement('iframe');
        frame.src = 'https://other.test/frame.html';
        addEventListener('message', event => {
          const child = frame.contentWindow;
          if (String(event.data).startsWith('ready')) {
            trace.push(event.data + ':' + event.origin + ':' + (event.source === child));
            trace.push('contentDocument:' + frame.contentDocument);
            try { child.document; } catch (error) { trace.push('document:' + error.name); }
            try { child.foo = 1; } catch (error) { trace.push('set:' + error.name); }
            trace.push('self:' + (child.self === child) + ',top:' + (child.top === window) + ',parent:' + (child.parent === window)
              + ',length:' + child.length + ',proto:' + Object.getPrototypeOf(child) + ',same:' + (frames[0] === child));
            child.postMessage('dropped', 'https://elsewhere.test');
            child.postMessage('hi', 'https://other.test');
          } else {
            trace.push('reply:' + JSON.stringify(event.data) + ':' + event.origin);
            frame.onload = () => {
              trace.push('navigated');
              document.body.setAttribute('data-trace', trace.join('|'));
            };
            child.location.href = 'https://other.test/second.html';
          }
        });
        document.body.append(frame);
        const sibling = document.createElement('iframe');
        sibling.name = 'sibling';
        document.body.append(sibling);
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some(concat!(
            "ready:sibling:https://other.test:true|contentDocument:null|document:SecurityError|set:SecurityError|",
            "self:true,top:true,parent:true,length:0,proto:null,same:true|",
            r#"reply:{"got":"hi","origin":"null","fromParent":true,"topIsParent":true,"#,
            r#""parentDocument":"SecurityError","frameElement":null,"url":"https://other.test/frame.html"}:https://other.test|"#,
            "navigated"
        ))
    );
}

fn fixture_page(engine: &ScriptEngine) {
    let html = fixture(&format!("{BASE}index.html")).unwrap();
    let result = run(engine, &html);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-log").as_deref(),
        Some("blank,loaded,removed,srcdoc")
    );
}

fn borrowed_history_methods(engine: &ScriptEngine) {
    // Methods taken from an about:blank iframe's realm act on the history
    // and location they are called on (pages borrow pristine ones).
    let result = run(
        engine,
        br#"<!doctype html><body><script>
        const frame = document.body.appendChild(document.createElement('iframe'));
        const blank = frame.contentWindow;
        const trace = [];
        blank.History.prototype.replaceState.call(history, {a: 1}, '', '?replaced');
        blank.History.prototype.pushState.call(history, {b: 2}, '', '#pushed');
        trace.push(location.search + location.hash, history.state.b, history.length);
        trace.push(Object.getOwnPropertyDescriptor(blank.Location.prototype, 'href').get.call(location).endsWith('?replaced#pushed'));
        trace.push(blank.location.href, blank.history.length, blank.History.prototype.pushState.length);
        document.body.setAttribute('data-trace', trace.join());
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some("?replaced#pushed,2,2,true,about:blank,1,2")
    );
}

fn navigation_order_and_failures(engine: &ScriptEngine) {
    // A second navigation cancels the first; only its document loads. The
    // parent's own load waits for the child's document.
    let result = run(
        engine,
        br#"<!doctype html><body><script>
        const trace = [];
        const frame = document.createElement('iframe');
        frame.src = 'child.html?first';
        document.body.append(frame);
        frame.src = 'child.html?second';
        frame.addEventListener('load', () => {
          trace.push('frame-load:' + frame.contentWindow.location.search);
          setTimeout(() => document.body.setAttribute('data-trace', trace.join()), 30);
        });
        window.addEventListener('load', () => trace.push('window-load:' + frame.contentDocument.readyState));
        </script>"#,
    );
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some("frame-load:?second,window-load:complete"),
        "{:?}",
        result.errors
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    // A failed fetch reports an error and fires no load event.
    let result = run(
        engine,
        br#"<!doctype html><body><script>
        const frame = document.createElement('iframe');
        frame.onload = () => document.body.setAttribute('data-load', 'fired');
        frame.src = 'missing.html';
        document.body.append(frame);
        </script>"#,
    );
    assert_eq!(body_attribute(&result, "data-load"), None);
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.contains("missing.html")),
        "{:?}",
        result.errors
    );
}

fn nested_frames_and_test_hook(engine: &ScriptEngine) {
    // Parser-inserted iframes, an iframe inside a child document, and the
    // discarded inner context when the outer one goes away.
    let result = run(
        engine,
        br#"<!doctype html><body><iframe id=outer srcdoc="<iframe id=inner></iframe><script>window.innerReady = frames.length;</script>"></iframe><script>
        const outer = document.getElementById('outer');
        const trace = [];
        // The parser-inserted iframe already has its about:blank document.
        trace.push(outer.contentWindow.location.href);
        outer.onload = () => {
          const child = outer.contentWindow;
          const inner = child.document.getElementById('inner');
          trace.push('outer:' + child.innerReady);
          trace.push(inner.contentWindow.parent === child && inner.contentWindow.top === window);
          const innerWindow = inner.contentWindow;
          innerWindow.setTimeout(() => trace.push('inner-timer'), 20);
          outer.remove();
          setTimeout(() => {
            trace.push(inner.contentWindow === null);
            document.body.setAttribute('data-trace', trace.join());
          }, 40);
        };
        // Pages do not get the createRealm test hook.
        trace.push(globalThis[Symbol.for('aero.agent')] === undefined);
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some("about:blank,true,outer:1,true,true")
    );
}

fn discarded_contexts(engine: &ScriptEngine) {
    let result = run(
        engine,
        br#"<!doctype html><body><script>
        const trace = [];
        const hook = globalThis[Symbol.for('aero.agent')];
        // A removed iframe's window is closed, runs no callbacks and does not
        // reach another browsing context's realm.
        const a = document.createElement('iframe');
        document.body.append(a);
        const stale = a.contentWindow;
        a.contentDocument.body.firstChild;
        a.remove();
        const b = document.createElement('iframe');
        document.body.append(b);
        trace.push(stale.closed, b.contentWindow.closed);
        try { stale.frameElement; trace.push('stale-frameElement'); } catch (e) { trace.push(e.name); }
        stale.setTimeout(() => trace.push('stale-timer'), 0);
        stale.requestAnimationFrame(() => trace.push('stale-frame'));
        // A script of the new about:blank document resolves against the
        // parent's base URL and loads.
        const script = b.contentDocument.createElement('script');
        script.src = 'mark.js';
        trace.push(script.src === new URL('mark.js', document.baseURI).href);
        b.contentDocument.head.append(script);
        // Nothing keeps a removed iframe's realm alive.
        let ref;
        (() => {
          const c = document.createElement('iframe');
          document.body.append(c);
          c.contentDocument.body.firstChild;
          ref = new WeakRef(c.contentWindow);
          c.remove();
        })();
        const finish = () => {
          if (window.marks === undefined) { setTimeout(finish, 10); return; }
          hook.gc();
          setTimeout(() => {
            trace.push('marks:' + window.marks, ref.deref() === undefined ? 'collected' : 'alive');
            document.body.setAttribute('data-trace', trace.join());
          }, 0);
        };
        setTimeout(finish, 20);
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some("true,false,TypeError,true,marks:1,collected")
    );
}

fn inherited_base_urls_and_blank_navigations(engine: &ScriptEngine) {
    // An about:srcdoc document's stylesheet and script resolve against the
    // parent's base URL; removing srcdoc (no src) navigates to a new
    // about:blank document with its own load event, as does src=about:blank.
    let result = run(
        engine,
        br#"<!doctype html><body><script>
        const trace = [];
        const frame = document.createElement('iframe');
        frame.srcdoc = '<link rel=stylesheet href="mark.css"><p>x</p><script src="mark.js"><\/script>';
        let loads = 0;
        frame.onload = () => {
          loads++;
          const win = frame.contentWindow;
          if (loads === 1) {
            trace.push(window.marks, frame.contentDocument.querySelector('p').getBoundingClientRect().width);
            frame.removeAttribute('srcdoc');
          } else if (loads === 2) {
            trace.push(win.location.href);
            frame.src = 'child.html';
          } else if (loads === 3) {
            trace.push(win.location.pathname.endsWith('child.html'));
            frame.src = 'about:blank#end';
          } else {
            trace.push(win.location.href);
            setTimeout(() => document.body.setAttribute('data-trace', trace.join()), 20);
          }
        };
        document.body.append(frame);
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some("1,123,about:blank,true,about:blank#end")
    );
    // A page may not frame one of its ancestors' URLs (fragments aside): the
    // iframe keeps its about:blank document and fires no load event.
    let result = run(
        engine,
        br#"<!doctype html><body><iframe id=same src="index.html#top"></iframe><iframe id=nested src="recurse.html"></iframe><script>
        const same = document.getElementById('same');
        same.onload = () => document.body.setAttribute('data-same-load', '');
        window.onload = () => {
          const nested = document.getElementById('nested').contentWindow;
          document.body.setAttribute('data-trace', [same.contentWindow.location.href,
            nested.location.pathname.endsWith('recurse.html'), nested.length, nested[0].location.href].join());
        };
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(body_attribute(&result, "data-same-load"), None);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some("about:blank,true,1,about:blank")
    );
}

fn names_reused_indices_and_self_removal(engine: &ScriptEngine) {
    // Named access returns the child window with that (current) name; Window
    // members are not shadowed. A window whose realm index a later frame
    // reuses (the removal's scheduler work ran in between) still throws and
    // the new frame's script loads. A child that removes its own iframe gets
    // no more callbacks. Removing `src` after a navigation loads about:blank.
    let result = run(
        engine,
        br#"<!doctype html><body><iframe name=kid></iframe><iframe name=addEventListener></iframe><script>
        const trace = [];
        const kid = document.querySelector('iframe').contentWindow;
        trace.push(window.kid === kid, typeof window.addEventListener, 'kid' in window);
        kid.name = 'renamed';
        trace.push(window.kid === undefined, window.renamed === kid);
        const a = document.createElement('iframe');
        document.body.append(a);
        const stale = a.contentWindow;
        a.remove();
        trace.push(window.renamed === kid);
        const errorName = f => { try { f(); return 'no-error'; } catch (e) { return e.name; } };
        setTimeout(() => {
          const b = document.createElement('iframe');
          document.body.append(b);
          trace.push(errorName(() => stale.frameElement), errorName(() => stale.innerWidth), stale.closed);
          const script = b.contentDocument.createElement('script');
          script.src = 'mark.js';
          b.contentDocument.head.append(script);
          const self = document.createElement('iframe');
          self.srcdoc = '<script>parent.selfClosed = [closed]; frameElement.remove(); parent.selfClosed.push(closed); setTimeout(() => { parent.selfTimer = true; }, 0); requestAnimationFrame(() => { parent.selfTimer = true; });<\/script>';
          document.body.append(self);
          const nav = document.createElement('iframe');
          nav.src = 'child.html';
          let loads = 0;
          nav.onload = () => {
            loads++;
            if (loads === 1) { nav.removeAttribute('src'); return; }
            trace.push(nav.contentWindow.location.href);
            setTimeout(() => {
              trace.push('marks:' + window.marks, String(window.selfClosed), window.selfTimer === undefined);
              document.body.setAttribute('data-trace', trace.join());
            }, 40);
          };
          document.body.append(nav);
        }, 0);
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some(
            "true,function,true,true,true,true,TypeError,TypeError,true,about:blank,marks:1,false,true,true"
        )
    );
}

fn preload_link_events(engine: &ScriptEngine) {
    // Preload links fetch their resource and fire load (error when the
    // fetch fails), without applying it: routers wait on them.
    let result = run(
        engine,
        br#"<!doctype html><head></head><body><p id=top>t</p><script>
        const trace = [];
        const add = (rel, as, href) => new Promise(done => {
          const link = document.createElement('link');
          link.rel = rel; link.as = as; link.href = href;
          link.onload = () => { trace.push(rel + ':load'); done(); };
          link.onerror = () => { trace.push(rel + ':error'); done(); };
          document.head.append(link);
        });
        window.onload = async () => {
          await add('preload', 'style', 'mark.css?preload');
          trace.push(getComputedStyle(document.getElementById('top')).width !== '123px');
          await add('modulepreload', 'script', 'child.html');
          await add('preload', 'style', 'https://other.test/second.html');
          await add('preload', 'style', 'missing.css');
          document.body.setAttribute('data-trace', trace.join());
        };
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some("preload:load,true,modulepreload:load,preload:load,preload:error")
    );
}

fn dynamic_stylesheets_and_link_events(engine: &ScriptEngine) {
    // Links fire load (error for a failed fetch, load again for a cached
    // sheet) whichever document they are in and whenever they are added: the
    // initial about:blank child, a navigated child after its load, and the
    // top-level document after its load. A discarded window has no
    // getComputedStyle.
    let result = run(
        engine,
        br#"<!doctype html><head><script>var trace = [];</script><link rel=stylesheet href="mark.css?parser" onload="trace.push('parser')"></head><body><p id=top>t</p>
        <iframe id=nav src="child.html"></iframe><script>
        const add = (doc, href, label) => new Promise(done => {
          const link = doc.createElement('link');
          link.rel = 'stylesheet';
          link.href = href;
          link.onload = () => { trace.push(label + ':load:' + link.sheet.cssRules.length); done(); };
          link.onerror = () => { trace.push(label + ':error'); done(); };
          doc.head.append(link);
        });
        const blank = document.createElement('iframe');
        document.body.append(blank);
        const blankDoc = blank.contentDocument, blankP = blankDoc.body.appendChild(blankDoc.createElement('p'));
        add(blankDoc, 'mark.css?blank', 'blank').then(() => trace.push(blank.contentWindow.getComputedStyle(blankP).width));
        window.onload = async () => {
          trace.push('window');
          const nav = document.getElementById('nav'), navDoc = nav.contentDocument;
          const navP = navDoc.body.appendChild(navDoc.createElement('p'));
          await add(navDoc, 'mark.css?nav', 'nav');
          trace.push(nav.contentWindow.getComputedStyle(navP).width);
          await add(document, 'mark.css?post', 'post');
          trace.push(getComputedStyle(document.getElementById('top')).width);
          await add(document, 'mark.css?post', 'cached');
          await add(document, 'missing.css', 'missing');
          const stale = blank.contentWindow;
          blank.remove();
          try { stale.getComputedStyle(blankP); trace.push('stale'); } catch (error) { trace.push(error.name); }
          document.body.setAttribute('data-trace', trace.join());
        };
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some(
            "parser,blank:load:1,123px,window,nav:load:1,123px,post:load:1,123px,\
             cached:load:1,missing:error,TypeError"
        )
    );
}
