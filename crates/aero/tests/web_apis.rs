#![cfg(feature = "script")]
//! URL, Location, History and Document metadata (PLAN.md step 6.1), plus Web
//! Storage, TextEncoder/TextDecoder, base64 and crypto.
use aero::script::ScriptEngine;
use std::time::Duration;

const URL: &str = "https://example.test/app/index.html?mode=1";

/// Runs `script` after parsing a document at `url` (with `check(condition,
/// what)` and a `log` array) and returns the body's `data-log` attribute once
/// every task ran, asserting no script errors.
fn run_page(engine: &ScriptEngine, url: &str, head: &str, script: &str) -> String {
    let html = format!(
        "{head}<body><div id=target><a id=link href='other.html?q=1#top'>link</a></div><script>
         const log = [];
         const check = (condition, what) => {{ if (!condition) throw new Error('check failed: ' + what); }};
         const out = () => document.body.setAttribute('data-log', log.join());\n{script}\nout();\n</script>"
    );
    let mut loader = |_: &str| -> anyhow::Result<Option<Vec<u8>>> { Ok(None) };
    let result = engine
        .execute_html_with_resources(
            html.as_bytes(),
            Duration::from_secs(5),
            Some(url),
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

fn run_log(engine: &ScriptEngine, script: &str) -> String {
    run_page(
        engine,
        URL,
        "<!doctype html><head><title> Aero \n Test </title></head>",
        script,
    )
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn urls_navigation_storage_and_encoding() {
    // Some sections use the createRealm test hook.
    let engine = ScriptEngine::with_limits(aero::script::ScriptLimits {
        test_hooks: true,
        ..Default::default()
    })
    .unwrap();
    url_parsing_and_setters(&engine);
    search_params(&engine);
    location_and_fragment_navigation(&engine);
    history_entries_and_popstate(&engine);
    document_attributes(&engine);
    anchors(&engine);
    web_storage(&engine);
    webgl(&engine);
    form_data_bodies(&engine);
    platform_interfaces(&engine);
    focus_scrolls_into_view(&engine);
    document_all(&engine);
    title_ignores_svg_titles(&engine);
    image_load_events(&engine);
    scope_selector(&engine);
    import_scripts_over_the_network(&engine);
    websockets(&engine);
    webassembly_promises(&engine);
    worker_messages_belong_to_the_receiving_realm(&engine);
    dedicated_workers(&engine);
    streams(&engine);
    encoding_base64_and_crypto(&engine);
    review_edge_cases(&engine);
}

fn url_parsing_and_setters(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const url = new URL('HTTPS://user:pw@Example.COM:8080/a/./b/../c?x=1#frag');
         check(url.href === 'https://user:pw@example.com:8080/a/c?x=1#frag', 'href ' + url.href);
         check(url.origin === 'https://example.com:8080' && url.protocol === 'https:' && url.host === 'example.com:8080', 'origin/host');
         check(url.hostname === 'example.com' && url.port === '8080' && url.username === 'user' && url.password === 'pw', 'credentials');
         check(url.pathname === '/a/c' && url.search === '?x=1' && url.hash === '#frag', 'path/search/hash');
         check(String(url) === url.href && url.toJSON() === url.href && JSON.stringify({url}) === '{\"url\":\"' + url.href + '\"}', 'stringifiers');
         check(new URL('../x?y#z', 'https://a.test/b/c/d').href === 'https://a.test/b/x?y#z', 'relative');
         check(new URL('https://a.test:443/').port === '' && new URL('file:///tmp/x').origin === 'null', 'default port, opaque origin');
         try { new URL('nope'); check(false, 'invalid'); } catch (error) { check(error instanceof TypeError, 'TypeError'); }
         try { new URL('/x', 'also-bad'); check(false, 'invalid base'); } catch (error) { check(error instanceof TypeError, 'base TypeError'); }
         check(URL.canParse('https://a.test') && !URL.canParse('x') && URL.canParse('x', 'https://a.test/'), 'canParse');
         check(URL.parse('x') === null && URL.parse('/p', 'https://a.test').href === 'https://a.test/p', 'parse');
         url.protocol = 'http'; url.port = '80'; url.hostname = 'b.test'; url.pathname = 'q r'; url.hash = ''; url.username = '';
         check(url.href === 'http://:pw@b.test/q%20r?x=1' || url.href === 'http://b.test/q%20r?x=1', 'setters ' + url.href);
         url.password = '';
         check(url.href === 'http://b.test/q%20r?x=1', 'password ' + url.href);
         url.port = 'junk';
         check(url.port === '', 'invalid port ignored');
         url.href = 'https://c.test/?k=v';
         check(url.host === 'c.test' && url.searchParams.get('k') === 'v', 'href setter');
         try { url.href = 'bad'; check(false, 'href setter throws'); } catch (error) { check(error instanceof TypeError && url.host === 'c.test', 'href TypeError'); }
         check(new URL('https://a.test/\\uD800').pathname === '/%EF%BF%BD', 'USVString conversion');
         for (const name of ['href', 'search', 'searchParams', 'hash']) {
           const descriptor = Object.getOwnPropertyDescriptor(URL.prototype, name);
           check(descriptor.configurable && typeof descriptor.get === 'function', 'accessor ' + name);
         }
         check(Object.prototype.toString.call(url) === '[object URL]', 'toStringTag');
         log.push('url');",
    );
    assert_eq!(log, "url");
}

fn search_params(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const params = new URLSearchParams('?a=1&b=2&a=3&c=%20x+y&d');
         check(params.get('a') === '1' && params.getAll('a').join() === '1,3' && params.get('c') === ' x y' && params.get('d') === '', 'parse');
         check(params.has('b') && !params.has('z') && params.has('a', '3') && !params.has('a', '4') && params.size === 5, 'has/size');
         params.append('e', 'é&=');
         params.set('a', 'one');
         params.delete('b');
         params.delete('d', 'nope');
         check(params.toString() === 'a=one&c=+x+y&d=&e=%C3%A9%26%3D', 'serialize ' + params);
         params.sort();
         check([...params.keys()].join() === 'a,c,d,e', 'sorted keys');
         check([...params.values()].join('|') === 'one| x y||é&=', 'values');
         check([...params].map(pair => pair.join('=')).join('&') === 'a=one&c= x y&d=&e=é&=', 'entries');
         const seen = [];
         params.forEach(function (value, key, object) { seen.push(key); check(object === params && Number(this) === 7, 'forEach this'); }, 7);
         check(seen.join() === 'a,c,d,e', 'forEach');
         check(new URLSearchParams({x: '1', y: 2}).toString() === 'x=1&y=2', 'record');
         check(new URLSearchParams([['x', '1'], ['x', '2']]).getAll('x').join() === '1,2', 'pairs');
         check(new URLSearchParams(new Map([['m', 'n']])).get('m') === 'n', 'iterable pairs');
         check(new URLSearchParams(params).toString() === params.toString(), 'copy');
         try { new URLSearchParams([['only-one']]); check(false, 'pair length'); } catch (error) { check(error instanceof TypeError, 'pair TypeError'); }
         check(new URLSearchParams('a=b ~!*()\\'').toString() === 'a=b+%7E%21*%28%29%27', 'urlencoded set');
         // Live iteration: entries appended during iteration are visited.
         const live = new URLSearchParams('a=1'), order = [];
         for (const [key] of live) { order.push(key); if (key === 'a') live.append('b', '2'); }
         check(order.join() === 'a,b', 'live iteration');
         const iterator = live[Symbol.iterator]();
         check(Object.prototype.toString.call(iterator) === '[object URLSearchParams Iterator]' && typeof iterator[Symbol.iterator] === 'function', 'iterator');
         // URL.searchParams is linked both ways.
         const url = new URL('https://a.test/p?x=1#h');
         const linked = url.searchParams;
         check(url.searchParams === linked, 'same object');
         linked.append('y', 'a b');
         check(url.href === 'https://a.test/p?x=1&y=a+b#h', 'params update URL ' + url.href);
         url.search = '?z=9';
         check(linked.get('z') === '9' && !linked.has('x'), 'URL updates params');
         linked.delete('z');
         check(url.href === 'https://a.test/p#h' && url.search === '', 'empty query removed ' + url.href);
         url.href = 'https://b.test/?q=1';
         check(linked.get('q') === '1', 'href updates params');
         log.push('params');",
    );
    assert_eq!(log, "params");
}

fn location_and_fragment_navigation(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "check(location.href === 'https://example.test/app/index.html?mode=1' && String(location) === location.href, 'href');
         check(location.protocol === 'https:' && location.host === 'example.test' && location.hostname === 'example.test' && location.port === '', 'host parts');
         check(location.origin === 'https://example.test' && location.pathname === '/app/index.html' && location.search === '?mode=1' && location.hash === '', 'path parts');
         check(document.location === location && window.location === location && location instanceof Location, 'identity');
         check(new URLSearchParams(location.search).get('mode') === '1', 'search params');
         addEventListener('hashchange', event => {
           check(event instanceof HashChangeEvent && event.isTrusted && !event.bubbles, 'hashchange event');
           log.push('hashchange:' + event.oldURL.split('#')[1] + '>' + event.newURL.split('#')[1]);
           if (event.newURL.endsWith('#c')) out();
         });
         onpopstate = event => { check(event instanceof PopStateEvent, 'popstate class'); log.push('popstate:' + event.state); };
         check(typeof onpopstate === 'function', 'onpopstate');
         location.hash = 'a';
         log.push('sync:' + location.hash + ':' + history.length);
         // Same fragment: no navigation.
         location.hash = '#a';
         location.assign('#b');
         // The same URL again replaces the entry.
         location.href = location.href;
         log.push('len:' + history.length);
         location.replace('#c');
         log.push('replaced:' + history.length + ':' + document.URL.split('#')[1]);
         try { location.assign('http://['); check(false, 'assign throws'); } catch (error) { check(error instanceof DOMException && error.name === 'SyntaxError', 'SyntaxError'); }
         const descriptor = Object.getOwnPropertyDescriptor(Location.prototype, 'hash');
         check(descriptor.configurable && descriptor.get && descriptor.set, 'accessor on prototype');
         const event = new HashChangeEvent('hashchange', {oldURL: 'o', newURL: 'n'});
         check(event.oldURL === 'o' && event.newURL === 'n' && new PopStateEvent('x', {state: 5}).state === 5, 'constructors');",
    );
    assert_eq!(
        log,
        "popstate:null,sync:#a:2,popstate:null,popstate:null,len:3,popstate:null,replaced:3:c,\
         hashchange:undefined>a,hashchange:a>b,hashchange:b>c"
    );
}

fn history_entries_and_popstate(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "check(history.length === 1 && history.state === null && history instanceof History, 'initial');
         const state = {n: 1, list: [1, 2]};
         history.pushState(state, '', 'page?x=1');
         check(history.state !== state && history.state.list[1] === 2, 'state is a clone');
         check(location.href === 'https://example.test/app/page?x=1' && document.URL === location.href && history.length === 2, 'pushed URL');
         check(document.baseURI === location.href && document.body.baseURI === location.href, 'baseURI follows');
         history.pushState({n: 2}, '', '/root#frag');
         history.replaceState({n: 3}, '');
         check(history.state.n === 3 && location.pathname === '/root' && location.hash === '#frag' && history.length === 3, 'replace keeps URL');
         try { history.pushState(null, '', 'https://other.test/'); check(false, 'cross origin'); } catch (error) { check(error.name === 'SecurityError', 'SecurityError'); }
         try { history.pushState(() => 1, ''); check(false, 'clone'); } catch (error) { check(error.name === 'DataCloneError', 'DataCloneError'); }
         try { history.pushState({}); check(false, 'arguments'); } catch (error) { check(error instanceof TypeError, 'TypeError'); }
         let hashchanges = 0;
         addEventListener('hashchange', () => ++hashchanges);
         const steps = [() => history.back(), () => history.back(), () => history.forward(), () => { history.go(5); history.go(1); }];
         addEventListener('popstate', event => {
           log.push(location.pathname + location.search + location.hash + '=' + JSON.stringify(event.state));
           if (steps.length) setTimeout(steps.shift(), 0); else setTimeout(() => { log.push('hashchanges:' + hashchanges); out(); }, 0);
         });
         // Traversal is queued: nothing changes synchronously.
         history.back();
         log.push('queued:' + location.pathname);
         steps.shift();",
    );
    // go(5) is out of range and does nothing. Leaving and re-entering
    // '/root#frag' changes the fragment, so each queues a hashchange.
    assert_eq!(
        log,
        "queued:/root,/app/page?x=1={\"n\":1,\"list\":[1,2]},/app/index.html?mode=1=null,\
         /app/page?x=1={\"n\":1,\"list\":[1,2]},/root#frag={\"n\":3},hashchanges:2"
    );
}

fn document_attributes(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "check(document.title === 'Aero Test', 'title ' + JSON.stringify(document.title));
         document.title = ' New  title ';
         check(document.querySelector('title').textContent === ' New  title ' && document.title === 'New title', 'title setter');
         const parsed = new DOMParser().parseFromString('<p>x</p>', 'text/html');
         check(parsed.title === '', 'no title');
         parsed.title = 'Made';
         check(parsed.head.firstChild.localName === 'title' && parsed.title === 'Made', 'title created in head');
         check(parsed.location === null && parsed.URL === location.href && document.implementation.createHTMLDocument('').URL === 'about:blank' && parsed.defaultView === null && parsed.cookie === '', 'script documents');
         check(document.URL === location.href && document.documentURI === location.href && document.baseURI === location.href, 'URLs');
         check(document.defaultView === window && document.activeElement === document.body && document.hasFocus(), 'focus');
         check(document.visibilityState === 'visible' && document.hidden === false && document.readyState === 'loading', 'visibility');
         check(document.referrer === '' && document.characterSet === 'UTF-8' && document.charset === 'UTF-8' && document.inputEncoding === 'UTF-8', 'encoding');
         check(document.compatMode === 'CSS1Compat' && document.contentType === 'text/html', 'mode');
         check(document.dir === '', 'dir');
         document.dir = 'RTL';
         check(document.documentElement.getAttribute('dir') === 'RTL' && document.dir === 'rtl', 'dir setter');
         document.dir = 'sideways';
         check(document.dir === '', 'invalid dir');
         check(document.cookie === '', 'no cookies');
         document.cookie = 'a=1; path=/';
         document.cookie = 'b = 2 ; Max-Age=60';
         document.cookie = 'c=3; HttpOnly';
         document.cookie = 'a=4';
         check(document.cookie === 'a=4; b=2', 'cookies ' + document.cookie);
         document.cookie = 'b=; max-age=0';
         document.cookie = 'a=x; expires=Thu, 01 Jan 1970 00:00:00 GMT';
         check(document.cookie === '', 'expired ' + document.cookie);
         check(navigator.cookieEnabled, 'cookieEnabled');
         for (const name of ['title', 'cookie', 'URL', 'location', 'activeElement', 'dir']) {
           const descriptor = Object.getOwnPropertyDescriptor(Document.prototype, name);
           check(descriptor && descriptor.configurable && typeof descriptor.get === 'function', 'accessor ' + name);
         }
         check(!Object.prototype.hasOwnProperty.call(document, 'title'), 'not own');
         log.push('document');",
    );
    assert_eq!(log, "document");
    let quirks = run_page(
        engine,
        URL,
        "<html>",
        "check(document.compatMode === 'BackCompat', 'quirks'); log.push('quirks');",
    );
    assert_eq!(quirks, "quirks");
}

fn anchors(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const link = document.getElementById('link');
         check(link instanceof HTMLAnchorElement && link instanceof Element, 'interface');
         check(link.href === 'https://example.test/app/other.html?q=1#top' && link.getAttribute('href') === 'other.html?q=1#top', 'resolved href');
         check(link.protocol === 'https:' && link.host === 'example.test' && link.pathname === '/app/other.html' && link.search === '?q=1' && link.hash === '#top', 'decomposition');
         check(link.origin === 'https://example.test' && String(link) === link.href && link.text === 'link', 'origin/text');
         link.hash = 'next';
         link.search = '';
         check(link.getAttribute('href') === 'https://example.test/app/other.html#next', 'setters ' + link.getAttribute('href'));
         link.target = '_self';
         check(link.getAttribute('target') === '_self' && link.rel === '', 'reflection');
         const bare = document.createElement('a');
         check(bare.href === '' && bare.protocol === ':' && bare.host === '', 'no href');
         // A click on a fragment link navigates the document; a canceled one does not.
         const fragment = document.createElement('a');
         fragment.href = '#section';
         const span = fragment.appendChild(document.createElement('span'));
         document.body.appendChild(fragment);
         addEventListener('hashchange', event => { log.push('hashchange:' + location.hash); out(); });
         fragment.addEventListener('click', event => { if (event.target === fragment) event.preventDefault(); });
         fragment.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
         log.push('canceled:' + location.hash);
         span.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
         log.push('clicked:' + location.hash);
         // Non-bubbling clicks on descendants do not reach the anchor's activation.
         const other = document.createElement('a');
         other.href = '#other';
         const inner = other.appendChild(document.createElement('b'));
         document.body.appendChild(other);
         inner.dispatchEvent(new MouseEvent('click'));
         log.push('inner:' + location.hash);",
    );
    assert_eq!(
        log,
        "canceled:,clicked:#section,inner:#section,hashchange:#section"
    );
}

fn web_storage(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "check(localStorage instanceof Storage && localStorage === window.localStorage && localStorage.length === 0, 'empty');
         localStorage.setItem('a', 1);
         localStorage.b = {toString() { return 'two'; }};
         localStorage['key'] = 'shadowed';
         check(localStorage.getItem('a') === '1' && localStorage.b === 'two' && localStorage.length === 3, 'items');
         check(typeof localStorage.key === 'function' && localStorage.getItem('key') === 'shadowed', 'prototype names win');
         check('a' in localStorage && !('z' in localStorage) && localStorage.z === undefined && localStorage.getItem('z') === null, 'in/missing');
         // 'key' is neither an own key nor enumerable: Storage.prototype has it (not visible).
         check(Reflect.ownKeys(localStorage).join() === 'a,b' && Object.keys(localStorage).join() === 'a,b' && JSON.stringify(localStorage) === '{\"a\":\"1\",\"b\":\"two\"}', 'keys');
         check(localStorage.key(0) === 'a' && localStorage.key(2) === 'key' && localStorage.key(3) === null, 'key()');
         delete localStorage.a;
         localStorage.removeItem('b');
         check(localStorage.length === 1 && !('a' in localStorage), 'delete');
         Object.defineProperty(localStorage, 'd', {value: 4});
         check(localStorage.getItem('d') === '4', 'defineProperty');
         sessionStorage.setItem('s', 'session');
         check(sessionStorage.length === 1 && localStorage.getItem('s') === null, 'separate areas');
         try { localStorage.setItem('big', 'x'.repeat(6 * 1024 * 1024)); check(false, 'quota'); } catch (error) { check(error.name === 'QuotaExceededError' && localStorage.getItem('big') === null, 'QuotaExceededError'); }
         try { Storage.prototype.getItem.call({}, 'a'); check(false, 'brand'); } catch (error) { check(error instanceof TypeError, 'brand TypeError'); }
         // Realms of one origin share the area.
         const child = globalThis[Symbol.for('aero.agent')].createRealm(location.href);
         check(child.localStorage.getItem('d') === '4' && child.localStorage !== localStorage, 'shared by origin');
         localStorage.clear();
         check(localStorage.length === 0 && child.localStorage.length === 0, 'clear');
         log.push('storage');",
    );
    assert_eq!(log, "storage");
}

fn encoding_base64_and_crypto(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const encoder = new TextEncoder();
         const bytes = encoder.encode('aé€😀\\uD800');
         check(encoder.encoding === 'utf-8' && bytes instanceof Uint8Array && bytes.join() === '97,195,169,226,130,172,240,159,152,128,239,191,189', 'encode ' + bytes.join());
         check(encoder.encode().length === 0, 'encode()');
         const target = new Uint8Array(5);
         const result = encoder.encodeInto('a€😀', target);
         check(result.read === 2 && result.written === 4 && target.join() === '97,226,130,172,0', 'encodeInto');
         const decoder = new TextDecoder();
         check(decoder.encoding === 'utf-8' && !decoder.fatal && !decoder.ignoreBOM, 'decoder shape');
         check(decoder.decode(bytes) === 'aé€😀\\uFFFD' && decoder.decode(bytes.buffer) === 'aé€😀\\uFFFD' && decoder.decode(new DataView(bytes.buffer, 1, 2)) === 'é', 'decode');
         check(decoder.decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x41])) === 'A' && new TextDecoder('utf8', {ignoreBOM: true}).decode(new Uint8Array([0xEF, 0xBB, 0xBF])) === '\\uFEFF', 'BOM');
         check(decoder.decode(new Uint8Array([0xC3, 0x28, 0xF0, 0x9F, 0x41, 0xED, 0xA0, 0x80])) === '\\uFFFD(\\uFFFDA\\uFFFD\\uFFFD\\uFFFD', 'maximal subparts');
         const streaming = new TextDecoder();
         check(streaming.decode(new Uint8Array([0xF0, 0x9F]), {stream: true}) === '' && streaming.decode(new Uint8Array([0x98, 0x80]), {stream: true}) === '😀' && streaming.decode() === '', 'streaming');
         check(streaming.decode(new Uint8Array([0xE2, 0x82]), {stream: true}) === '' && streaming.decode() === '\\uFFFD', 'flush');
         try { new TextDecoder('utf-8', {fatal: true}).decode(new Uint8Array([0xFF])); check(false, 'fatal'); } catch (error) { check(error instanceof TypeError, 'fatal TypeError'); }
         try { new TextDecoder('latin2'); check(false, 'label'); } catch (error) { check(error instanceof RangeError, 'RangeError'); }
         const le = new TextDecoder('utf-16le');
         check(le.encoding === 'utf-16le' && le.decode(new Uint8Array([0xFF, 0xFE, 0x41, 0, 0x3D, 0xD8, 0x00, 0xDE])) === 'A\\u{1F600}', 'utf-16le');
         check(new TextDecoder('utf-16be').decode(new Uint8Array([0, 0x41, 0xD8, 0x3D])) === 'A\\uFFFD', 'utf-16be lone lead');
         const split = new TextDecoder('utf-16');
         check(split.decode(new Uint8Array([0x41]), {stream: true}) === '' && split.decode(new Uint8Array([0])) === 'A', 'utf-16 stream');
         const latin = new TextDecoder('latin1');
         check(latin.encoding === 'windows-1252' && latin.decode(new Uint8Array([0x80, 0xE9, 0x41])) === '\\u20AC\\u00E9A', 'windows-1252');
         try { decoder.decode('text'); check(false, 'source'); } catch (error) { check(error instanceof TypeError, 'source TypeError'); }
         check(btoa('') === '' && btoa('f') === 'Zg==' && btoa('fo') === 'Zm8=' && btoa('foo') === 'Zm9v' && btoa('\\xFF\\xFE') === '//4=', 'btoa');
         check(atob('Zg') === 'f' && atob(' Zm9v\\n') === 'foo' && atob('//4=') === '\\xFF\\xFE' && atob('') === '', 'atob');
         for (const bad of ['Z', 'Zg=', 'Zm9v=', '*', 'Zg===']) {
           try { atob(bad); check(false, 'atob ' + bad); } catch (error) { check(error.name === 'InvalidCharacterError', 'atob error ' + bad); }
         }
         try { btoa('€'); check(false, 'btoa'); } catch (error) { check(error.name === 'InvalidCharacterError', 'btoa error'); }
         const random = new Uint32Array(64);
         check(crypto.getRandomValues(random) === random && random.some(value => value !== 0), 'getRandomValues');
         check(crypto.getRandomValues(new Uint8Array(65536)).length === 65536, '64KiB');
         try { crypto.getRandomValues(new Uint8Array(65537)); check(false, 'quota'); } catch (error) { check(error.name === 'QuotaExceededError', 'QuotaExceededError'); }
         try { crypto.getRandomValues(new Float32Array(1)); check(false, 'type'); } catch (error) { check(error.name === 'TypeMismatchError', 'TypeMismatchError'); }
         const uuid = crypto.randomUUID();
         check(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(uuid) && uuid !== crypto.randomUUID(), 'randomUUID ' + uuid);
         check(crypto instanceof Crypto && typeof queueMicrotask === 'function', 'globals');
         log.push('encoding');",
    );
    assert_eq!(log, "encoding");
}

/// Base URLs of other documents, Location/History edge cases, link targets,
/// Storage/cookie ordering, label trimming and member enumerability.
fn review_edge_cases(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "// A document made by script resolves against its own <base>.
         const made = document.implementation.createHTMLDocument('');
         const base = made.head.appendChild(made.createElement('base'));
         base.setAttribute('href', 'http://other.test/dir/');
         const away = made.body.appendChild(made.createElement('a'));
         away.setAttribute('href', 'x/y');
         check(away.href === 'http://other.test/dir/x/y' && away.host === 'other.test', 'own base ' + away.href);
         check(away.baseURI === 'http://other.test/dir/' && made.body.baseURI === 'http://other.test/dir/', 'baseURI');
         check(made.URL === 'about:blank' && document.body.baseURI === location.href, 'urls');
         const parsed = new DOMParser().parseFromString('<a href=p>p</a>', 'text/html');
         check(parsed.URL === location.href && parsed.querySelector('a').href === 'https://example.test/app/p', 'DOMParser URL');
         // Location.protocol: bad schemes throw, non-http(s) results are ignored.
         history.replaceState({n: 0}, '');
         try { location.protocol = '1bad'; check(false, 'protocol throws'); } catch (error) { check(error.name === 'SyntaxError', 'protocol SyntaxError'); }
         location.protocol = 'ftp';
         check(history.state.n === 0 && location.protocol === 'https:', 'protocol ignored');
         try { location.href = 'http://[::'; check(false, 'href throws'); } catch (error) { check(error instanceof DOMException && error.name === 'SyntaxError', 'href SyntaxError'); }
         // Links: downloads and named targets stay; _blank opens a tab (not
         // this window); a disconnected <a> navigates.
         const named = document.body.appendChild(document.createElement('a'));
         named.href = '#named'; named.target = 'other';
         named.dispatchEvent(new MouseEvent('click'));
         const download = document.body.appendChild(document.createElement('a'));
         download.href = '#dl'; download.setAttribute('download', '');
         download.dispatchEvent(new MouseEvent('click'));
         check(location.hash === '', 'no navigation for target/download ' + location.hash);
         const loose = document.createElement('a');
         loose.href = '#loose';
         loose.dispatchEvent(new MouseEvent('click'));
         check(location.hash === '#loose', 'disconnected anchor');
         const blank = document.body.appendChild(document.createElement('a'));
         blank.href = '#blank'; blank.target = '_blank';
         blank.dispatchEvent(new MouseEvent('click'));
         check(CSS.supports('display', 'grid') && !CSS.supports('colr', 'x') && CSS.supports('(display: flex) or (x: y)')
           && CSS.escape('1a b') === '\\\\31 a\\\\ b' && CSS.escape('-') === '\\\\-' && String(CSS) === '[object CSS]', 'CSS namespace');
         check(window.target === document.getElementById('target') && target.id === 'target' && 'target' in window
           && typeof notAnId === 'undefined', 'named elements');
         window.target = 1;
         check(target === 1, 'globals shadow named elements');
         check(location.hash === '#loose', '_blank leaves the window');
         // History state is deserialized again on each traversal.
         history.pushState({n: 1}, '');
         history.state.n = 2;
         check(history.state.n === 2, 'live state');
         history.pushState({n: 3}, '');
         addEventListener('popstate', () => { log.push('pop:' + history.state.n); out(); });
         history.back();
         check(URL.parse('x') === null, 'parse null');
         try { URL.parse(Symbol()); check(false, 'URL.parse symbol'); } catch (error) { check(error instanceof TypeError, 'parse conversion'); }
         localStorage.clear();
         localStorage.setItem('key', 'hidden'); localStorage.setItem('foo', 'bar');
         check(Reflect.ownKeys(localStorage).join() === 'foo' && Object.keys(localStorage).join() === 'foo', 'visible names');
         localStorage.removeItem('key'); localStorage.removeItem('foo');
         document.cookie = 'a=1'; document.cookie = 'b=2'; document.cookie = 'a=3';
         check(document.cookie === 'a=3; b=2', 'cookie order ' + document.cookie);
         try { new TextDecoder(' utf-8\\u00a0'); check(false, 'label'); } catch (error) { check(error instanceof RangeError, 'label RangeError'); }
         check(new TextDecoder('\\tutf-8 ').encoding === 'utf-8', 'ASCII trim');
         check(Object.keys(URL.prototype).includes('href') && Object.keys(URL).includes('parse'), 'URL enumerable');
         const members = [];
         for (const key in localStorage) members.push(key);
         check(members.includes('getItem') && Object.keys(Location.prototype).includes('assign'), 'enumerable members');
         log.push('sync');",
    );
    assert_eq!(log, "sync,pop:1");
}

fn platform_interfaces(engine: &ScriptEngine) {
    // platform.js: interfaces pages probe or polyfill around (a missing
    // CDATASection crashed YouTube's Shady DOM polyfill).
    let result = run_log(
        engine,
        "check(Object.getPrototypeOf(CDATASection.prototype) === Text.prototype, 'CDATASection');
         check(document instanceof HTMLDocument && Object.getPrototypeOf(HTMLDocument.prototype) === Document.prototype
           && document.implementation.createHTMLDocument('t') instanceof HTMLDocument, 'HTMLDocument');
         check(new XMLSerializer().serializeToString(Object.assign(document.createElement('p'), {textContent: 'a<b'})) === '<p>a&lt;b</p>', 'serialize');
         check(new DOMPoint(1, 2).matrixTransform(new DOMMatrix().translate(3, 4)).x === 4, 'point');
         check(new StorageEvent('storage', {key: 'k'}).key === 'k' && new TouchEvent('touchstart').touches.length === 0, 'events');
         const file = new File(['hi'], 'a/b.txt', {type: 'text/plain', lastModified: 5});
         check(file instanceof Blob && file.name === 'a:b.txt' && file.lastModified === 5 && file.size === 2, 'file');
         check(document.fonts.status === 'loaded' && document.fonts.check('1em x') && visualViewport.scale === 1, 'fonts, viewport');
         check(new Audio('x.mp3') instanceof HTMLAudioElement && navigator.vendor === 'Google Inc.', 'audio, vendor');
         check(navigator.sendBeacon('/log', 'event=1') === true && navigator.sendBeacon('https://example.test/b') === true, 'beacon');
         check(navigator.sendBeacon('/log', 'x'.repeat(70000)) === false, 'beacon quota');
         const memory = performance.memory;
         check(memory.usedJSHeapSize > 0 && memory.usedJSHeapSize <= memory.jsHeapSizeLimit, 'performance.memory');
         let refused = false;
         try { navigator.sendBeacon('ftp://example.test/'); } catch (error) { refused = error instanceof TypeError; }
         check(refused, 'beacon scheme');
         const reader = new FileReader();
         reader.onload = () => { log.push(reader.result); out(); };
         reader.readAsDataURL(file);
         navigator.geolocation.getCurrentPosition(() => {}, error => { log.push('geo ' + error.code); out(); });
         navigator.permissions.query({name: 'geolocation'}).then(status => { log.push(status.state); out(); });
         scheduler.postTask(() => 7).then(value => { log.push('task ' + value); out(); });",
    );
    let mut parts: Vec<&str> = result.split(',').collect();
    parts.sort_unstable();
    assert_eq!(
        parts,
        [
            "aGk=",
            "data:text/plain;base64",
            "geo 1",
            "prompt",
            "task 7"
        ]
    );
}

fn focus_scrolls_into_view(engine: &ScriptEngine) {
    // focus() reveals the element in its scroll containers with the least
    // movement; preventScroll leaves them alone.
    let result = run_log(
        engine,
        "document.body.insertAdjacentHTML('beforeend', '<div id=box style=\"height:100px;overflow:auto\">' +
           '<div style=\"height:300px\"></div><button id=first>a</button><div style=\"height:300px\"></div><button id=second>b</button></div>');
         const box = document.getElementById('box');
         document.getElementById('first').focus({preventScroll: true});
         log.push(box.scrollTop);
         // Focusing the focused element does nothing, scrolling included.
         document.getElementById('first').focus();
         log.push(box.scrollTop);
         document.getElementById('first').blur();
         document.getElementById('first').focus();
         log.push(box.scrollTop > 200 && box.scrollTop < 320);
         document.getElementById('second').focus();
         log.push(box.scrollTop > 500);",
    );
    assert_eq!(result, "0,0,true,true");
}

fn document_all(engine: &ScriptEngine) {
    // document.all is falsy and typeof "undefined" yet distinct from undefined.
    let result = run_log(
        engine,
        "const all = document.all;
         log.push(typeof all, !all, all == null, all === undefined, undefined === all, all === document.all);
         log.push(all.length === document.getElementsByTagName('*').length, all[0] === undefined, all.item(0) === document.documentElement);
         log.push(Object.prototype.toString.call(all));",
    );
    assert_eq!(
        result,
        "undefined,true,true,false,false,true,true,true,true,[object HTMLAllCollection]"
    );
}

fn title_ignores_svg_titles(engine: &ScriptEngine) {
    let result = run_log(
        engine,
        "const saved = document.title;
         document.body.insertAdjacentHTML('afterbegin', '<svg id=icon><title>icon</title></svg>');
         document.head.querySelectorAll('title').forEach(t => t.remove());
         log.push(document.title === '');
         document.title = 'page';
         log.push(document.title, document.head.querySelector('title').textContent, document.getElementById('icon').textContent);
         document.getElementById('icon').remove();
         document.title = saved;",
    );
    assert_eq!(result, "true,page,page,icon");
}

fn dedicated_workers(engine: &ScriptEngine) {
    // A blob: worker sees a worker scope, echoes cloned messages, reports
    // uncaught errors to the Worker and stops on terminate().
    let result = run_log(
        engine,
        "const source = `
           const facts = [typeof window, typeof document, self === globalThis, String(self), location.protocol,
             typeof importScripts, typeof setTimeout];
           importScripts('data:text/javascript,self.imported%20%3D%207');
           onmessage = e => {
             if (e.data === 'boom') throw new Error('kaboom');
             setTimeout(() => postMessage({echo: e.data, facts, imported: self.imported}), 0);
           };
         `;
         const worker = new Worker(URL.createObjectURL(new Blob([source])));
         const sent = {list: [1, 2]};
         worker.onmessage = e => {
           log.push(JSON.stringify(e.data), e.data.echo !== sent);
           worker.postMessage('boom');
         };
         worker.onerror = e => {
           log.push(e.message);
           e.preventDefault();
           worker.terminate();
           worker.postMessage('after');
           setTimeout(out, 50);
         };
         worker.postMessage(sent);
         try { new Worker('https://elsewhere.invalid/w.js'); } catch (e) { log.push(e.name); }",
    );
    assert_eq!(
        result,
        "SecurityError,{\"echo\":{\"list\":[1,2]},\"facts\":[\"undefined\",\"undefined\",true,\"[object DedicatedWorkerGlobalScope]\",\"blob:\",\"function\",\"function\"],\"imported\":7},true,Uncaught Error: kaboom"
    );
}

fn streams(engine: &ScriptEngine) {
    let result = run_log(
        engine,
        "const list = values => new ReadableStream({start(c) { for (const v of values) c.enqueue(v); c.close(); }});
         (async () => {
           const read = async stream => { const out = []; for await (const v of stream) out.push(v); return out.join(''); };
           let i = 0;
           const [a, b] = new ReadableStream({pull(c) { i < 3 ? c.enqueue(i++) : c.close(); }}, {highWaterMark: 0}).tee();
           log.push(await read(a), await read(b));
           log.push(await read(list(['x', 'y']).pipeThrough(new TransformStream({transform(chunk, c) { c.enqueue(chunk.toUpperCase()); }}))));
           const written = [];
           await list([1, 2]).pipeTo(new WritableStream({write(c) { written.push(c); }, close() { written.push('closed'); }}));
           log.push(written.join(' '));
           log.push(await new Response(list(['he', 'llo']).pipeThrough(new TextEncoderStream())).text());
           const response = new Response('héllo');
           log.push(await read(response.body.pipeThrough(new TextDecoderStream())), response.bodyUsed);
           const reader = new ReadableStream({type: 'bytes', start(c) { c.enqueue(new Uint8Array([1, 2, 3])); c.close(); }}).getReader({mode: 'byob'});
           log.push([...(await reader.read(new Uint8Array(2))).value].join('+'), [...(await reader.read(new Uint8Array(4))).value].join('+'));
           try { await new ReadableStream({start(c) { c.error(new Error('nope')); }}).getReader().read(); } catch (e) { log.push(e.message); }
           out();
         })();",
    );
    assert_eq!(result, "012,012,XY,1 2 closed,hello,héllo,true,1+2,3,nope");
}

fn image_load_events(engine: &ScriptEngine) {
    // A 64x40 PNG loads (load event, natural size); undecodable bytes fire error.
    let result = run_log(
        engine,
        "const good = document.createElement('img');
         good.onload = () => { log.push('load', good.naturalWidth, good.naturalHeight, good.complete); out(); };
         good.src = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAEAAAAAoCAIAAADBrGu+AAAAV0lEQVR4nO3PQQkAMAzAwAqrfyZrIvY4BoEIuMzZ/brhgga0oAEtaEALGtCCBrSgAS1oQAsa0IIGtKABLWhACxrQgga0oAEtaEALGtCCBrSgAS1oQAseu6I+gLWOzJlMAAAAAElFTkSuQmCC';
         const bad = document.createElement('img');
         bad.onerror = () => { log.push('error', bad.naturalWidth, bad.complete); out(); };
         bad.src = 'data:image/png;base64,AAAA';
         document.body.append(good, bad);",
    );
    assert_eq!(result, "load,64,40,true,error,0,true");
    // An image never inserted (new Image()) loads too.
    let result = run_log(
        engine,
        "const image = new Image();
         image.onload = () => { log.push('load', image.naturalWidth, image.complete); out(); };
         image.src = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAEAAAAAoCAIAAADBrGu+AAAAV0lEQVR4nO3PQQkAMAzAwAqrfyZrIvY4BoEIuMzZ/brhgga0oAEtaEALGtCCBrSgAS1oQAsa0IIGtKABLWhACxrQgga0oAEtaEALGtCCBrSgAS1oQAseu6I+gLWOzJlMAAAAAElFTkSuQmCC';",
    );
    assert_eq!(result, "load,64,true");
    // width and height: the attribute, else the natural size (not rendered).
    let result = run_log(
        engine,
        "const sized = new Image(40, 20);
         const image = new Image();
         image.onload = () => { log.push(image.width, image.height, sized.width, sized.height); out(); };
         image.src = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAEAAAAAoCAIAAADBrGu+AAAAV0lEQVR4nO3PQQkAMAzAwAqrfyZrIvY4BoEIuMzZ/brhgga0oAEtaEALGtCCBrSgAS1oQAsa0IIGtKABLWhACxrQgga0oAEtaEALGtCCBrSgAS1oQAseu6I+gLWOzJlMAAAAAElFTkSuQmCC';",
    );
    assert_eq!(result, "64,40,40,20");
}

/// `:scope` is the element a query runs on, and `:root` for document queries.
fn scope_selector(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "const tree = document.createElement('ul');
         tree.innerHTML = '<li class=n>a<ul><li class=n>b</li></ul></li><li class=n>c</li>';
         document.body.append(tree);
         const item = tree.firstElementChild;
         log.push(tree.querySelectorAll(':scope > .n').length, item.querySelectorAll(':scope > ul > .n').length,
           tree.matches(':scope'), item.closest(':scope') === item, item.closest(':scope ul') === null,
           document.querySelector(':scope') === document.documentElement,
           document.querySelectorAll(':scope > body').length);",
    );
    assert_eq!(log, "2,1,true,true,true,true,1");
}

/// `importScripts` loads http(s) scripts, waiting for them; a failed load
/// throws a NetworkError.
fn import_scripts_over_the_network(engine: &ScriptEngine) {
    let html = "<body><script>
         const source = `importScripts('https://example.test/lib.js');
           let missing = '';
           try { importScripts('https://example.test/missing.js'); } catch (e) { missing = e.name; }
           postMessage([self.libValue, missing].join());`;
         const worker = new Worker(URL.createObjectURL(new Blob([source])));
         worker.onmessage = e => document.body.setAttribute('data-log', e.data);
         </script>";
    let mut loader = |url: &str| -> anyhow::Result<Option<Vec<u8>>> {
        Ok((url == "https://example.test/lib.js").then(|| b"self.libValue = 42;".to_vec()))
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
    let body = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(body).kind else {
        unreachable!()
    };
    assert_eq!(element.attr("data-log"), Some("42,NetworkError"));
}

/// WebSocket over scripted browser answers (net/sockets.rs has the real
/// sockets): events, ordered sends, the close handshake and API errors.
fn websockets(engine: &ScriptEngine) {
    let html = "<body><script>
         const log = [];
         try { new WebSocket('ftp://x.test/'); } catch (e) { log.push(e.name); }
         try { new WebSocket('wss://x.test/#a'); } catch (e) { log.push(e.name); }
         try { new WebSocket('wss://x.test/', ['a', 'a']); } catch (e) { log.push(e.name); }
         const ws = new WebSocket('https://example.test/chat', 'chat');
         log.push(ws.url, ws.readyState);
         try { ws.send('early'); } catch (e) { log.push(e.name); }
         ws.binaryType = 'arraybuffer';
         ws.onopen = () => {
           log.push('open', ws.protocol, ws.readyState);
           ws.send('a'); ws.send(new Uint8Array([1, 2]));
           log.push(ws.bufferedAmount);
         };
         ws.onmessage = e => {
           log.push(typeof e.data === 'string' ? e.data : new Uint8Array(e.data).join('.'), e.origin);
           if (e.data === 'echo') {
             try { ws.close(1001); } catch (e) { log.push(e.name); }
             ws.close(1000, 'bye');
             log.push(ws.readyState);
           }
         };
         ws.onclose = e => {
           log.push('close', e.code, e.reason, e.wasClean, ws.readyState, e instanceof CloseEvent);
           document.body.setAttribute('data-log', log.join());
         };
         </script>";
    let sent = std::cell::RefCell::new(Vec::new());
    let polls = std::cell::Cell::new(0);
    let mut loader = |url: &str| -> anyhow::Result<Option<Vec<u8>>> {
        let Some(access) = aero::net::SocketAccess::decode(url) else {
            return Ok(None);
        };
        let answer = match access {
            aero::net::SocketAccess::Open { url, protocols } => {
                assert_eq!(
                    (url.as_str(), protocols),
                    ("wss://example.test/chat", vec!["chat".to_string()])
                );
                r#"{"id":7,"protocol":"chat","extensions":""}"#.to_string()
            }
            aero::net::SocketAccess::Send { frames, .. } => {
                sent.borrow_mut()
                    .push(serde_json::to_string(&frames).unwrap());
                "{}".into()
            }
            aero::net::SocketAccess::Poll { .. } => {
                polls.set(polls.get() + 1);
                let closing = sent.borrow().iter().any(|frames| frames.contains("close"));
                if closing {
                    r#"{"events":[{"kind":"closed","code":1000,"reason":"bye","clean":true}]}"#
                        .into()
                } else if polls.get() == 1 {
                    r#"{"events":[{"kind":"binary","data":"AQI="},{"kind":"text","data":"echo"}]}"#
                        .into()
                } else {
                    r#"{"events":[]}"#.into()
                }
            }
        };
        Ok(Some(answer.into_bytes()))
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
    let body = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(body).kind else {
        unreachable!()
    };
    assert_eq!(
        element.attr("data-log"),
        Some(
            "SyntaxError,SyntaxError,SyntaxError,wss://example.test/chat,0,InvalidStateError,open,chat,1,3,\
             1.2,wss://example.test,echo,wss://example.test,InvalidAccessError,2,close,1000,bye,true,3,true"
        )
    );
    let sent = sent.borrow().join("|");
    // One batch in flight at a time, in order, the close last.
    assert_eq!(
        sent,
        r#"[{"kind":"text","data":"a"}]|[{"kind":"binary","data":"AQI="}]|[{"kind":"close","code":1000,"reason":"bye"}]"#
    );
}

/// WebAssembly's promise APIs compile off the JS thread and settle in a
/// later task; the streaming ones read a Response first.
fn webassembly_promises(engine: &ScriptEngine) {
    let html = "<body><script>
         // (module (func (export \"f\") (result i32) i32.const 42))
         const bytes = Uint8Array.from(atob('AGFzbQEAAAABBQFgAAF/AwIBAAcFAQFmAAAKBgEEAEEqCw=='), c => c.charCodeAt(0));
         const wasm = type => new Response(bytes, {headers: {'content-type': type}});
         Promise.all([
           WebAssembly.instantiate(bytes).then(r => r.instance.exports.f()),
           WebAssembly.compile(bytes).then(m => new WebAssembly.Instance(m).exports.f()),
           WebAssembly.instantiateStreaming(wasm('application/wasm')).then(r => r.instance.exports.f()),
           WebAssembly.compileStreaming(Promise.resolve(wasm('text/plain'))).catch(e => e.name),
           WebAssembly.compile(new Uint8Array([1, 2])).catch(e => e.name),
         ]).then(results => document.body.setAttribute('data-log', results.join()));
         </script>";
    let result = engine
        .execute_html(html.as_bytes(), Duration::from_secs(5))
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let body = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(body).kind else {
        unreachable!()
    };
    assert_eq!(
        element.attr("data-log"),
        Some("42,42,42,TypeError,CompileError")
    );
}

/// Worker messages are deserialized in the realm that receives them, so
/// `instanceof` and prototype checks see that realm's built-ins (Twitch's
/// player hands buffers from its worker to SourceBuffer.appendBuffer).
fn worker_messages_belong_to_the_receiving_realm(engine: &ScriptEngine) {
    let result = run_log(
        engine,
        "const source = `onmessage = e => {
             const d = e.data;
             postMessage({buffer: new Uint8Array([1, 2, 3]).buffer, view: new Uint16Array(2),
               seen: [d.buffer instanceof ArrayBuffer, d.view instanceof Float32Array, Object.getPrototypeOf(d) === Object.prototype]});
           };`;
         const worker = new Worker(URL.createObjectURL(new Blob([source])));
         worker.onmessage = e => {
           const d = e.data;
           log.push(...d.seen, d.buffer instanceof ArrayBuffer, d.view instanceof Uint16Array,
             Object.getPrototypeOf(d) === Object.prototype, Array.isArray(d.seen) && d.seen instanceof Array);
           out();
         };
         worker.postMessage({buffer: new ArrayBuffer(4), view: new Float32Array(1)});",
    );
    assert_eq!(result, "true,true,true,true,true,true,true");
}

/// WebGL draws through GLES and reads back what it drew (where the machine
/// has GLES; elsewhere getContext gives null).
fn webgl(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        r#"
        const canvas = document.createElement('canvas');
        canvas.width = 4; canvas.height = 4;
        const gl = canvas.getContext('webgl');
        if (gl === null) { log.push('none'); } else {
          check(canvas.getContext('2d') === null && canvas.getContext('webgl') === gl, 'one context per canvas');
          check(gl instanceof WebGLRenderingContext && gl.drawingBufferWidth === 4, 'context');
          const shader = (type, source) => {
            const s = gl.createShader(type); gl.shaderSource(s, source); gl.compileShader(s);
            check(gl.getShaderParameter(s, gl.COMPILE_STATUS), gl.getShaderInfoLog(s));
            return s;
          };
          const program = gl.createProgram();
          gl.attachShader(program, shader(gl.VERTEX_SHADER, 'attribute vec2 p; void main() { gl_Position = vec4(p, 0., 1.); }'));
          gl.attachShader(program, shader(gl.FRAGMENT_SHADER, 'precision mediump float; uniform vec4 c; void main() { gl_FragColor = c; }'));
          gl.linkProgram(program);
          check(gl.getProgramParameter(program, gl.LINK_STATUS), 'link');
          gl.useProgram(program);
          check(gl.getParameter(gl.CURRENT_PROGRAM) === program, 'current program');
          const buffer = gl.createBuffer();
          gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
          check(gl.getParameter(gl.ARRAY_BUFFER_BINDING) === buffer, 'buffer binding');
          gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
          gl.enableVertexAttribArray(0);
          gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
          gl.uniform4f(gl.getUniformLocation(program, 'c'), 0, 1, 0, 1);
          gl.clearColor(1, 0, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          gl.drawArrays(gl.TRIANGLES, 0, 3);
          const pixel = new Uint8Array(4);
          gl.readPixels(1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
          log.push(pixel.join(' '), gl.getError(), gl.getUniformLocation(program, 'missing'));
          check(gl.getExtension('OES_vertex_array_object').createVertexArrayOES() instanceof WebGLVertexArrayObjectOES, 'VAO extension');
          check(canvas.getContext('webgl2') === null, 'other version');
          // Boolean arguments reach GLES as booleans.
          gl.colorMask(true, false, true, false);
          gl.depthMask(false);
          log.push(gl.getParameter(gl.COLOR_WRITEMASK).join(' '), gl.getParameter(gl.DEPTH_WRITEMASK));
          gl.colorMask(true, true, true, true);
          gl.clearColor(0.2, 0.4, 0.6, 0.8);
          gl.clear(gl.COLOR_BUFFER_BIT);
          gl.readPixels(1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
          log.push(pixel.join(' '));
          // Results larger than one value and short buffers stay in bounds.
          check(gl.getUniform(program, gl.getUniformLocation(program, 'c')) !== undefined, 'vec4 uniform');
          gl.readPixels(0, 0, 4, 4, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 64, 64, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 4, 4, 0, gl.RGBA, gl.UNSIGNED_BYTE, 4096);
        }
        "#,
    );
    assert!(
        log == "none" || log == "0 255 0 255,0,,true false true false,false,51 102 153 204",
        "{log}"
    );
}

/// A FormData body goes out as multipart/form-data, with Blob entries as files.
fn form_data_bodies(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        r#"
        const data = new FormData();
        data.append('a"b', 'one\ntwo');
        data.append('file', new Blob(['xy'], {type: 'text/plain'}), 'n.txt');
        check(data.get('file') instanceof File && data.get('file').name === 'n.txt', 'file entry');
        const response = new Response(data);
        const type = response.headers.get('content-type');
        const boundary = type.split('boundary=')[1];
        response.text().then(text => {
          log.push(type.split(';')[0], text.split(boundary).join('B').replace(/\r\n/g, '|'));
          out();
        });
        "#,
    );
    assert_eq!(
        log,
        "multipart/form-data,--B|Content-Disposition: form-data; name=\"a%22b\"||one|two|--B|Content-Disposition: form-data; name=\"file\"; filename=\"n.txt\"|Content-Type: text/plain||xy|--B--|"
    );
}
