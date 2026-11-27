#![cfg(feature = "script")]
//! The Fetch API (docs/speedometer/GAPS.md G2): fetch() through the agent's
//! resource loader with Headers, Request and Response; relative URLs against
//! `<base>` and an about:srcdoc child's inherited base; network errors,
//! aborts, fetches after the load event and from discarded iframes; the
//! renderer-process (IPC broker) path. Also G9: unhandled rejections inside
//! awaited async chains are reported.
use aero::script::{ScriptEngine, ScriptResult, ScriptView, resources::ThreadedResources};
use std::time::Duration;

const BASE: &str = "https://site.test/app/";

/// A loader request's URL: page requests arrive encoded.
fn requested_url(asked: &str) -> String {
    aero::net::HttpRequest::decode(asked).map_or_else(|| asked.to_owned(), |request| request.url)
}

fn resource(url: &str) -> Option<Vec<u8>> {
    let Some(request) = aero::net::HttpRequest::decode(url) else {
        return plain(url);
    };
    // The echo endpoint answers with what it received.
    let body = if request.url == "https://site.test/app/echo" {
        let headers: Vec<String> = request
            .headers
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        format!(
            "{} {} [{}] {}",
            request.method,
            request.url,
            headers.join(";"),
            String::from_utf8_lossy(&request.body)
        )
        .into_bytes()
    } else if matches!(request.method.as_str(), "GET" | "HEAD") {
        plain(&request.url)?
    } else {
        return None;
    };
    if request.script.is_none() {
        return Some(body);
    }
    // A page request is answered with what the browser reports about it.
    let kind = match request.url.rsplit_once('.').map(|(_, extension)| extension) {
        Some("txt") => "text/plain",
        Some("json") => "application/json",
        _ => "",
    };
    Some(
        aero::net::FetchedResponse {
            kind: "basic".into(),
            url: request.url,
            redirected: false,
            status: 200,
            status_text: "OK".into(),
            headers: if kind.is_empty() {
                Vec::new()
            } else {
                vec![("content-type".into(), kind.into())]
            },
            body,
        }
        .encode(),
    )
}

fn plain(url: &str) -> Option<Vec<u8>> {
    let name = url.strip_prefix("https://site.test/")?;
    Some(match name {
        "app/data/greeting.txt" => b"hello \xc3\xa9".to_vec(),
        "app/data/value.json" => br#"{"answer": 42, "list": [1, 2]}"#.to_vec(),
        "data/top.json" => br#"{"where": "top"}"#.to_vec(),
        "app/sub/item.json" => br#"{"where": "sub"}"#.to_vec(),
        "app/data/binary.bin" => vec![0xff, 0x00, 0x41],
        "app/data/bom.txt" => b"\xef\xbb\xbfbom".to_vec(),
        "app/slow.txt" => {
            std::thread::sleep(Duration::from_millis(300));
            b"slow".to_vec()
        }
        _ => return None,
    })
}

fn run(engine: &ScriptEngine, html: &str) -> ScriptResult {
    let mut loader = ThreadedResources::new(resource);
    engine
        .execute_html_with_loader(
            html.as_bytes(),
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

/// Runs `script` (which calls `done(text)` once) and returns that text.
fn log(engine: &ScriptEngine, script: &str) -> String {
    let html = format!(
        "<!doctype html><body><script>\
         const done = text => document.body.setAttribute('data-log', text);\
         (async () => {{ {script} }})().catch(error => done('error: ' + error));\
         </script>"
    );
    let result = run(engine, &html);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    body_attribute(&result, "data-log").unwrap_or_else(|| panic!("no result: {:?}", result.console))
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn fetch_api() {
    let engine = ScriptEngine::new().unwrap();
    text_and_json(&engine);
    headers_requests_and_responses(&engine);
    failures(&engine);
    requests_with_bodies(&engine);
    relative_urls(&engine);
    aborts(&engine);
    load_event_and_discarded_realms(&engine);
    unhandled_rejections(&engine);
    queueing_blobs_and_conformance(&engine);
    xml_http_requests(&engine);
}

fn xml_http_requests(engine: &ScriptEngine) {
    // XMLHttpRequest over the same page requests: readyState and progress
    // events in order, response types, echoed bodies, network errors, abort.
    assert_eq!(
        log(
            engine,
            "const request = (setup) => new Promise(resolve => {\
               const xhr = new XMLHttpRequest(), events = [];\
               xhr.onreadystatechange = () => events.push(xhr.readyState);\
               for (const type of ['loadstart', 'progress', 'load', 'error', 'abort', 'loadend']) xhr.addEventListener(type, () => events.push(type));\
               xhr.addEventListener('loadend', () => resolve([xhr, events.join()]));\
               setup(xhr);\
             });\
             const [json, jsonEvents] = await request(xhr => { xhr.open('GET', 'data/value.json'); xhr.responseType = 'json'; xhr.send(); });\
             const [echo] = await request(xhr => { xhr.open('POST', 'echo'); xhr.setRequestHeader('X-A', '1'); xhr.send('hi'); });\
             const [missing, missingEvents] = await request(xhr => { xhr.open('GET', 'missing.txt'); xhr.send(); });\
             const [aborted, abortEvents] = await request(xhr => { xhr.open('GET', 'slow.txt'); xhr.send(); xhr.abort(); });\
             let sync; try { const xhr = new XMLHttpRequest(); xhr.open('GET', 'data/value.json', false); xhr.send(); } catch (error) { sync = error.name; }\
             done([json.status, json.response.answer, json.getResponseHeader('Content-Type'), json.responseURL, jsonEvents,\
               echo.responseText, missing.status, missingEvents, aborted.readyState, abortEvents, sync,\
               XMLHttpRequest.DONE, Object.prototype.toString.call(json.upload)].join('|'));"
        ),
        "200|42|application/json|https://site.test/app/data/value.json|1,loadstart,2,3,progress,4,load,loadend|\
         POST https://site.test/app/echo [x-a=1;Content-Type=text/plain;charset=UTF-8] hi|0|1,loadstart,4,error,loadend|\
         0|1,loadstart,4,abort,loadend|NetworkError|4|[object XMLHttpRequestUpload]"
    );
}

fn text_and_json(engine: &ScriptEngine) {
    assert_eq!(
        log(
            engine,
            "const response = await fetch('data/greeting.txt');\
             const text = await response.text();\
             const json = await (await fetch('data/value.json')).json();\
             const bytes = new Uint8Array(await (await fetch('data/binary.bin')).arrayBuffer());\
             const bom = await (await fetch('data/bom.txt')).text();\
             const blob = await (await fetch('data/value.json')).blob();\
             const data = await (await fetch('data:text/plain,a%20b')).text();\
             done([response.ok, response.status, response.statusText, response.url, response.type,\
               response.headers.get('content-type'), response.bodyUsed, text, json.answer, json.list.length,\
               [...bytes].join('.'), bom, blob.type, blob.size, data].join('|'));"
        ),
        "true|200|OK|https://site.test/app/data/greeting.txt|basic|text/plain|true|hello é|42|2|255.0.65|bom|application/json|30|a b"
    );
    // Clones read the same body; a consumed body rejects.
    assert_eq!(
        log(
            engine,
            "const response = await fetch('data/value.json');\
             const copy = response.clone();\
             const first = await response.text();\
             const second = await copy.json();\
             let again;\
             try { await response.text(); } catch (error) { again = error.constructor.name; }\
             let cloned;\
             try { response.clone(); } catch (error) { cloned = error.constructor.name; }\
             done([first.length, second.answer, again, cloned].join('|'));"
        ),
        "30|42|TypeError|TypeError"
    );
    // A clone made after `body` was looked at reads its own stream: peeking
    // at a clone's first chunk leaves the original readable (and a locked
    // body cannot be cloned).
    assert_eq!(
        log(
            engine,
            "const response = await fetch('data/value.json');\
             const looked = typeof response.body.getReader;\
             const peek = response.clone().body.getReader();\
             const first = await peek.read();\
             await peek.cancel();\
             const reader = response.body.getReader();\
             const own = await reader.read();\
             let locked;\
             try { response.clone(); } catch (error) { locked = error.constructor.name; }\
             done([looked, first.value.byteLength, own.value.byteLength, locked].join('|'));"
        ),
        "function|30|30|TypeError"
    );
}

fn headers_requests_and_responses(engine: &ScriptEngine) {
    assert_eq!(
        log(
            engine,
            "const headers = new Headers({'X-B': ' 2 ', 'x-a': '1'});\
             headers.append('X-A', '3');\
             headers.append('Set-Cookie', 'a=1'); headers.append('set-cookie', 'b=2');\
             const pairs = [...headers].map(([name, value]) => name + '=' + value).join(',');\
             let bad;\
             try { headers.set('bad name', 'x'); } catch (error) { bad = error.constructor.name; }\
             const request = new Request('data/value.json', {method: 'post', body: 'x', headers: [['Accept', 'text/plain']]});\
             const copy = new Request(request, {method: 'PUT'});\
             let getBody;\
             try { new Request('a', {body: 'x'}); } catch (error) { getBody = error.constructor.name; }\
             const response = new Response('made', {status: 201, statusText: 'Made', headers: {'X-Y': 'z'}});\
             const json = Response.json({a: 1});\
             const redirect = Response.redirect('/elsewhere', 301);\
             let immutable;\
             try { redirect.headers.set('x', 'y'); } catch (error) { immutable = error.constructor.name; }\
             let range;\
             try { new Response('', {status: 99}); } catch (error) { range = error.constructor.name; }\
             const error = Response.error();\
             done([pairs, bad, request.method, request.url, request.headers.get('accept'),\
               request.headers.get('content-type'), await copy.text(), copy.method, getBody,\
               response.status, response.ok, response.statusText, response.headers.get('content-type'),\
               await response.text(), json.headers.get('content-type'), await json.text(),\
               redirect.status, redirect.headers.get('location'), immutable, range, error.type, error.status,\
               typeof fetch, String(new Headers()), request.signal.aborted].join('|'));"
        ),
        "set-cookie=a=1,set-cookie=b=2,x-a=1, 3,x-b=2|TypeError|POST|https://site.test/app/data/value.json|text/plain|\
         text/plain;charset=UTF-8|x|PUT|TypeError|201|true|Made|text/plain;charset=UTF-8|made|application/json|\
         {\"a\":1}|301|https://site.test/elsewhere|TypeError|RangeError|error|0|function|[object Headers]|false"
    );
}

fn failures(engine: &ScriptEngine) {
    assert_eq!(
        log(
            engine,
            "const outcome = async (...args) => {\
               try { await fetch(...args); return 'resolved'; } catch (error) { return error.constructor.name + ':' + error.message; }\
             };\
             done([await outcome('missing.json'), await outcome('https://other.test/x.json'),\
               await outcome('data:,x', {method: 'POST', body: '{}'}),\
               await outcome('ftp://site.test/x')].join('|'));"
        ),
        "TypeError:Failed to fetch|\
         TypeError:Failed to fetch|\
         TypeError:Failed to fetch: POST requests need an http(s) URL|\
         TypeError:Failed to fetch: unsupported URL scheme ftp:"
    );
}

fn requests_with_bodies(engine: &ScriptEngine) {
    // Methods, headers and bodies reach the browser side; the response URL is
    // the request's.
    assert_eq!(
        log(
            engine,
            "const post = await fetch('echo', {method: 'POST', headers: {'Content-Type': 'application/json', 'X-A': '1'},\
               body: JSON.stringify({n: 1})});\
             const put = await fetch('echo', {method: 'put', body: new URLSearchParams({a: 'b c'})});\
             const bytes = await fetch('echo', {method: 'PATCH', body: new Uint8Array([104, 105])});\
             done([await post.text(), post.url, await put.text(), await bytes.text()].join('|'));"
        ),
        "POST https://site.test/app/echo [content-type=application/json;x-a=1] {\"n\":1}|\
         https://site.test/app/echo|\
         PUT https://site.test/app/echo [content-type=application/x-www-form-urlencoded;charset=UTF-8] a=b+c|\
         PATCH https://site.test/app/echo [] hi"
    );
}

fn relative_urls(engine: &ScriptEngine) {
    // `<base href>` and an about:srcdoc child's inherited base.
    let result = run(
        engine,
        r#"<!doctype html><head><base href="sub/"></head><body><script>
        const record = (key, value) => document.body.setAttribute('data-' + key, value);
        fetch('item.json').then(r => r.json()).then(json => record('base', json.where));
        fetch('../../data/top.json').then(r => r.json()).then(json => record('up', json.where));
        const frame = document.createElement('iframe');
        frame.srcdoc = '<script>fetch("item.json").then(r => r.json()).then(json => parent.document.body.setAttribute("data-child", json.where));<\/script>';
        document.body.append(frame);
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(body_attribute(&result, "data-base").as_deref(), Some("sub"));
    assert_eq!(body_attribute(&result, "data-up").as_deref(), Some("top"));
    assert_eq!(
        body_attribute(&result, "data-child").as_deref(),
        Some("sub")
    );
}

fn aborts(engine: &ScriptEngine) {
    assert_eq!(
        log(
            engine,
            "const controller = new AbortController();\
             const pending = fetch('slow.txt', {signal: controller.signal});\
             controller.abort();\
             let first;\
             try { await pending; } catch (error) { first = error.name; }\
             let before;\
             try { await fetch('slow.txt', {signal: AbortSignal.abort('why')}); } catch (error) { before = error; }\
             const later = new AbortController();\
             const request = new Request('slow.txt', {signal: later.signal});\
             const third = fetch(request);\
             setTimeout(() => later.abort(new Error('late')), 0);\
             let late;\
             try { await third; } catch (error) { late = error.message; }\
             done([first, before, late, request.signal.aborted].join('|'));"
        ),
        "AbortError|why|late|true"
    );
}

fn load_event_and_discarded_realms(engine: &ScriptEngine) {
    // A fetch does not delay the load event; one started after it still
    // completes. A discarded iframe's fetch never settles and breaks nothing.
    let result = run(
        engine,
        r#"<!doctype html><body><script>
        const trace = [];
        const early = fetch('slow.txt').then(r => r.text()).then(text => trace.push('early:' + text));
        window.addEventListener('load', () => {
          trace.push('load');
          const after = fetch('data/value.json').then(r => r.json()).then(json => trace.push('after:' + json.answer));
          Promise.all([early, after]).then(() => document.body.setAttribute('data-trace', trace.join()));
        });
        const frame = document.createElement('iframe');
        frame.srcdoc = '<script>fetch("slow.txt").then(() => parent.document.body.setAttribute("data-child", "settled"), () => parent.document.body.setAttribute("data-child", "rejected"));<\/script>';
        frame.onload = () => frame.remove();
        document.body.append(frame);
        </script>"#,
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        body_attribute(&result, "data-trace").as_deref(),
        Some("load,after:42,early:slow")
    );
    assert_eq!(body_attribute(&result, "data-child"), None);
}

fn unhandled_rejections(engine: &ScriptEngine) {
    // G9: a rejection inside an awaited Promise.all chain is reported once.
    let result = run(
        engine,
        "<!doctype html><script>
        (async () => { await Promise.all([ (async () => { undefinedFn(); })() ]); })();
        </script>",
    );
    let reports: Vec<_> = result
        .console
        .iter()
        .filter(|message| message.level == "error" && message.text.contains("undefinedFn"))
        .collect();
    assert_eq!(reports.len(), 1, "{:?} {:?}", result.console, result.errors);
    assert!(
        reports[0].text.starts_with("Uncaught (in promise)"),
        "{reports:?}"
    );
    // The same failure after a fetch (the Perf-Dashboard shape).
    let result = run(
        engine,
        "<!doctype html><script>
        (async () => {
          await Promise.all(['data/value.json'].map(async url => { const r = await fetch(url); missingAfterFetch(r); }));
        })();
        </script>",
    );
    let reports = result
        .console
        .iter()
        .filter(|message| message.level == "error" && message.text.contains("missingAfterFetch"))
        .count();
    assert_eq!(reports, 1, "{:?} {:?}", result.console, result.errors);
    // In an iframe's realm, after a fetch there.
    let result = run(
        engine,
        r#"<!doctype html><body><script>
        const frame = document.createElement('iframe');
        frame.srcdoc = '<script>(async () => { await Promise.all([fetch("data/value.json").then(r => missingInFrame(r))]); })();<\/script>';
        document.body.append(frame);
        </script>"#,
    );
    let reports = result
        .console
        .iter()
        .filter(|message| message.level == "error" && message.text.contains("missingInFrame"))
        .count();
    assert_eq!(reports, 1, "{:?} {:?}", result.console, result.errors);
}

fn queueing_blobs_and_conformance(engine: &ScriptEngine) {
    // More requests than the loader keeps in flight queue rather than fail.
    assert_eq!(
        log(
            engine,
            "const all = await Promise.allSettled(Array.from({length: 300}, () => fetch('data/value.json').then(r => r.json())));\
             done(all.filter(result => result.status === 'fulfilled' && result.value.answer === 42).length);"
        ),
        "300"
    );
    // A blob: URL answers in a networking task, with its length and type.
    assert_eq!(
        log(
            engine,
            "const url = URL.createObjectURL(new Blob(['abc'], {type: 'text/x-a'}));\
             let settled = false;\
             const blobDone = fetch(url).then(r => { settled = true; return r; });\
             for (let turn = 0; turn < 10; ++turn) await null;\
             const early = settled;\
             const response = await blobDone;\
             let head;\
             try { await fetch(url, {method: 'HEAD'}); } catch (error) { head = error.constructor.name; }\
             done([early, [...response.headers].join(';'), await response.text(), head].join('|'));"
        ),
        "false|content-length,3;content-type,text/x-a|abc|TypeError"
    );
    // An abort after the response arrives errors its unread body; a clone
    // shares the abort, a body read before it is unaffected.
    assert_eq!(
        log(
            engine,
            "const controller = new AbortController();\
             const response = await fetch('data/value.json', {signal: controller.signal});\
             const copy = response.clone();\
             const read = await (await fetch('data/greeting.txt', {signal: controller.signal})).text();\
             controller.abort(new Error('gone'));\
             const outcome = async promise => { try { await promise; return 'read'; } catch (error) { return error.message; } };\
             done([await outcome(response.text()), await outcome(copy.json()), read.length].join('|'));"
        ),
        "gone|gone|7"
    );
    // WebIDL conversions, signal and mode members, header guards, body moves
    // and iterators.
    assert_eq!(
        log(
            engine,
            "const name = fn => { try { fn(); return 'ok'; } catch (error) { return error.constructor.name; } };\
             const signalled = new Request('a', {signal: new AbortController().signal});\
             const posted = new Request('a', {method: 'POST', body: 'x'});\
             const moved = new Request(posted);\
             const cloned = moved.clone();\
             const request = new Request('a', {headers: {Cookie: 'c', 'Sec-X': '1', 'X-Ok': '2'}});\
             request.headers.set('Host', 'h'); request.headers.append('Proxy-Auth', 'p');\
             const response = new Response('', {headers: {'Set-Cookie': 'a', 'X-Ok': '1'}});\
             response.headers.append('set-cookie2', 'b');\
             done([name(() => new Response(null, {status: Infinity})), name(() => new Response(null, {status: NaN})),\
               Response.redirect('/x', 302.5).status, new Request(signalled, {signal: null}).signal === signalled.signal,\
               name(() => new Request('a', {mode: 'navigate'})), [...request.headers].join(';'),\
               String(response.headers.get('set-cookie')), response.headers.has('set-cookie2'), response.headers.get('x-ok'),\
               posted.bodyUsed, moved.bodyUsed, cloned.bodyUsed, await cloned.text(), name(() => new Headers().get()),\
               name(() => new Headers().append('a')), Object.prototype.toString.call(new Headers().entries()),\
               [...new Headers([['b', '2'], ['a', '1']]).keys()].join()].join('|'));"
        ),
        "RangeError|RangeError|302|false|TypeError|x-ok,2|null|false|1|true|false|false|x|TypeError|\
         TypeError|[object Headers Iterator]|a,b"
    );
}

/// The renderer-process path: fetches go through the IPC resource broker.
#[test]
fn fetch_through_the_script_process_broker() {
    use aero::{protocol, script::client::ScriptClient};
    let mut client = ScriptClient::spawn(std::path::Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let mut requested = Vec::new();
    let errors = client
        .open_with_resources(
            br#"<!doctype html><body><p id=out>waiting</p><script>
            fetch('data/value.json').then(r => r.json()).then(json => { document.getElementById('out').textContent = 'parse:' + json.answer; });
            </script>"#
                .to_vec(),
            2000,
            Some(format!("{BASE}index.html")),
            &mut |url| {
                requested.push(requested_url(url));
                resource(url)
            },
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(requested, [format!("{BASE}data/value.json")]);
    let errors = client
        .evaluate_with_resources(
            "fetch('data/greeting.txt').then(r => r.text()).then(text => { document.getElementById('out').textContent += ',eval:' + text; });\
             fetch('missing.txt').catch(error => { document.getElementById('out').textContent += ',' + error.message; });"
                .into(),
            &mut |url| resource(url),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let frame = client
        .render(&protocol::RenderRequest {
            version: protocol::VERSION,
            request_id: 1,
            html: Vec::new(),
            width: 320,
            height: 200,
            scroll_y: 0.,
            url: Some(format!("{BASE}index.html")),
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: false,
        })
        .unwrap();
    assert!(
        frame.dom.contains("parse:42,eval:hello é,Failed to fetch"),
        "{}",
        frame.dom
    );
    client.close().unwrap();
}
