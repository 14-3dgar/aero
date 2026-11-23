#![cfg(feature = "script")]
//! Real browser-side HTTP loading and renderer IPC, without a desktop surface.
use aero::{
    net::Fetcher,
    protocol::{self, RenderRequest, Resource},
    script::{ScriptView, ScriptViewport, client::ScriptClient},
};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

struct Server {
    url: String,
    requests: Arc<Mutex<Vec<(String, bool)>>>,
    completed: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let completed = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::clone(&completed);
        let stop = Arc::new(AtomicBool::new(false));
        let log = Arc::clone(&requests);
        let stopped = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut handlers = Vec::new();
            while !stopped.load(Ordering::Acquire) {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(e) => panic!("loopback accept: {e}"),
                };
                let log = Arc::clone(&log);
                let finished = Arc::clone(&finished);
                handlers.push(thread::spawn(move || {
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut headers = Vec::new();
                let mut buffer = [0; 1024];
                while !headers.windows(4).any(|w| w == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).unwrap();
                    assert!(count > 0 && headers.len() + count <= 8192);
                    headers.extend_from_slice(&buffer[..count]);
                }
                let headers = String::from_utf8(headers).unwrap();
                let path = headers.split_ascii_whitespace().nth(1).unwrap().to_owned();
                let cookie = headers.lines().any(|h| {
                    h.to_ascii_lowercase().starts_with("cookie:") && h.contains("sid=fixture")
                });
                log.lock().unwrap().push((path.clone(), cookie));
                if path == "/pages/assets/delayed.js" || path == "/async/slow.js" || path == "/wait/slow.js" {
                    // A real network wait longer than the renderer's JS allowance.
                    thread::sleep(Duration::from_millis(400));
                }
                let (status, mime, extra, body) = response(path.split('?').next().unwrap());
                write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len()).unwrap();
                finished.lock().unwrap().push(path);
                }));
            }
            for handler in handlers {
                handler.join().unwrap();
            }
        });
        Self {
            url,
            requests,
            completed,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn response(path: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    let (mime, body) = match path {
        "/start" => {
            return (
                "302 Found",
                "text/html",
                "Location: /pages/index.html\r\nSet-Cookie: sid=fixture; Path=/\r\n",
                "",
            );
        }
        "/pages/index.html" => (
            "text/html; charset=utf-8",
            r#"<!doctype html><base href="assets/"><link rel=stylesheet href=page.css><button id=button>loading</button><script src=bootstrap.js></script><p id=late>later</p><script defer src=deferred.js></script>"#,
        ),
        "/pages/assets/page.css" => (
            "text/css",
            "@import 'nested.css'; body{margin:0} button{position:absolute;left:10px;top:10px;width:80px;height:50px;padding:0;border:0}",
        ),
        "/pages/assets/nested.css" => ("text/css", "button{background:rgb(1,200,3);color:black}"),
        "/pages/assets/bootstrap.js" => (
            "application/javascript",
            r#"
          if(innerWidth!==320 || innerHeight!==200) throw Error('initial HTTP viewport');
          if(document.getElementById('late')!==null) throw Error('parser did not block');
          const httpOrder=['blocking']; const button=document.getElementById('button');
          document.addEventListener('DOMContentLoaded',()=>{
            if(httpOrder.join(',')!=='blocking,deferred') throw Error('HTTP script order');
            button.textContent='HTTP PASS';
            setTimeout(()=>button.setAttribute('data-timer','fired'),20);
          });
        "#,
        ),
        "/pages/assets/deferred.js" => (
            "application/javascript",
            r#"
          if(document.readyState!=='interactive' || !document.getElementById('late')) throw Error('HTTP defer');
          httpOrder.push('deferred');
        "#,
        ),
        "/pages/assets/dynamic.js" => (
            "application/javascript",
            "if(document.currentScript.getAttribute('src')!=='dynamic.js' || httpOrder.join(',')!=='blocking,deferred') throw Error('HTTP dynamic preparation');httpOrder.push('dynamic');Promise.resolve().then(()=>button.setAttribute('data-dynamic','HTTP ordered PASS'));",
        ),
        "/pages/assets/delayed.js" => (
            "application/javascript",
            "document.body.setAttribute('data-delayed-http','PASS');",
        ),
        "/async/fast.js" => (
            "application/javascript",
            "if(document.currentScript.id!=='fast') throw Error('fast async identity');asyncHttpCounter++;asyncHttpTrace.push('fast');Promise.resolve().then(()=>{asyncHttpCounter++;asyncHttpTrace.push('fast-micro')});",
        ),
        "/async/slow.js" => (
            "application/javascript",
            "if(asyncHttpCounter!==2 || !asyncHttpTrace.includes('dcl') || document.currentScript.id!=='slow') throw Error('async HTTP ordering');asyncHttpTrace.push('slow');Promise.resolve().then(()=>asyncHttpTrace.push('slow-micro'));",
        ),
        "/wait/slow.js" => (
            "application/javascript",
            "if(!waitTrace.includes('timer-source') || !waitAbort.aborted || document.currentScript.id!=='slow' || waitTrace.includes('load')) throw Error('wait source ran before tasks');waitTrace.push('slow');",
        ),
        "/wait/timer.js" => (
            "application/javascript",
            "if(!waitTrace.includes('timer-micro') || document.currentScript.id!=='timer-source') throw Error('timer source checkpoint');waitTrace.push('timer-source');",
        ),
        "/pages/next.html" => (
            "text/html; charset=utf-8",
            r#"<!doctype html><p>next HTTP page</p><script>if(typeof httpOrder!=='undefined') throw Error('HTTP realm leak'); if(innerWidth!==640) throw Error('HTTP navigation viewport');</script>"#,
        ),
        "/frames/index.html" => (
            "text/html; charset=utf-8",
            r#"<!doctype html><style>body{margin:0} iframe{position:absolute;left:20px;top:30px;width:200px;height:100px;border:0}</style><body><script>
          const frame = document.createElement('iframe');
          let loads = 0;
          frame.onload = () => {
            loads++;
            const win = frame.contentWindow, doc = frame.contentDocument;
            const result = [loads, win.location.search, win.location.hash, doc.querySelector('#box') !== null, win.childFunction(2),
              doc.body.getBoundingClientRect().height, win.innerWidth + 'x' + win.innerHeight];
            doc.getElementById('box').dispatchEvent(new KeyboardEvent('keydown', {keyCode: 65, bubbles: true}));
            result.push(win.lastKey);
            win.expando = 'x';
            result.push(win.readExpando());
            document.body.setAttribute('data-frame', result.join('|'));
          };
          frame.src = 'child.html?type=svg#/charts/2';
          document.body.append(frame);
        </script>"#,
        ),
        "/frames/child.html" => (
            "text/html; charset=utf-8",
            r#"<!doctype html><link rel=stylesheet href=child.css><body><div id=box></div><script src=child.js></script>"#,
        ),
        "/frames/child.css" => (
            "text/css",
            "body{margin:0} #box{height:100px;background:rgb(200,10,30)}",
        ),
        "/frames/child.js" => (
            "application/javascript",
            "window.childFunction=n=>n*2;window.readExpando=()=>window.expando;window.ticks=0;setInterval(()=>window.ticks++,5);document.addEventListener('keydown',e=>{window.lastKey=e.keyCode;});",
        ),
        _ => return ("404 Not Found", "text/plain", "", "missing"),
    };
    ("200 OK", mime, "", body)
}

#[test]
fn redirected_http_page_scripts_resources_viewport_and_navigation_are_headless() {
    let server = Server::start();
    let fetcher = Fetcher::new();
    let response = fetcher.fetch(&format!("{}/start", server.url)).unwrap();
    assert_eq!(response.url, format!("{}/pages/index.html", server.url));
    let html = aero::net::decode_html(&response.body, response.charset.as_deref());
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let mut approved = Vec::new();
    let errors = client
        .open_with_resources_in_view(
            html,
            300,
            ScriptView {
                width: 320,
                height: 200,
                url: Some(response.url.clone()),
                ..Default::default()
            },
            &mut |url| {
                let bytes = fetcher.fetch_resource(url);
                approved.push(Resource {
                    url: url.to_owned(),
                    bytes: bytes.clone(),
                });
                bytes
            },
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        approved.len(),
        4,
        "stylesheet/import/blocking/deferred resources"
    );
    let mut request = RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some(response.url),
        resources: approved,
        discovery_only: false,
        diagnostics: false,
    };
    let first = client
        .render_with_resources(&mut request, &mut |url| {
            panic!("approved HTTP resource fetched twice: {url}")
        })
        .unwrap();
    assert!(first.dom.contains("HTTP PASS"), "{}", first.dom);
    let pixels = image::load_from_memory(&first.png).unwrap().into_rgba8();
    assert_eq!(pixels.get_pixel(15, 50).0, [1, 200, 3, 255]);
    assert_eq!(client.render(&request).unwrap().png, first.png);
    assert!(client.evaluate("requestAnimationFrame(()=>button.setAttribute('data-view',innerWidth+','+innerHeight+','+scrollY));".into()).unwrap().is_empty());
    assert!(
        client
            .advance_with_viewport(
                20.,
                Some(ScriptViewport {
                    width: 640,
                    height: 300,
                    scroll_y: 11.,
                })
            )
            .unwrap()
            .is_empty()
    );
    request.width = 640;
    request.height = 300;
    request.scroll_y = 11.;
    let resized = client.render(&request).unwrap();
    assert!(
        resized.dom.contains("data-timer=\"fired\""),
        "{}",
        resized.dom
    );
    assert!(
        resized.dom.contains("data-view=\"640,300,11\""),
        "{}",
        resized.dom
    );
    assert!(client.evaluate_with_resources("const httpDynamic=document.createElement('script');httpDynamic.async=false;httpDynamic.src='dynamic.js';document.body.appendChild(httpDynamic);if(httpOrder.length!==2) throw Error('HTTP dynamic insertion blocked');".into(), &mut |url| fetcher.fetch_resource(url)).unwrap().is_empty());
    assert!(
        client
            .render(&request)
            .unwrap()
            .dom
            .contains("data-dynamic=\"HTTP ordered PASS\"")
    );
    assert!(client.evaluate_with_resources("const delayedHttp=document.createElement('script');delayedHttp.async=false;delayedHttp.src='delayed.js';document.body.appendChild(delayedHttp);".into(), &mut |url| fetcher.fetch_resource(url)).unwrap().is_empty());
    assert!(
        client
            .render(&request)
            .unwrap()
            .dom
            .contains("data-delayed-http=\"PASS\"")
    );
    let response = fetcher
        .fetch(&format!("{}/pages/next.html", server.url))
        .unwrap();
    client.close().unwrap();
    assert!(
        client
            .open_with_resources_in_view(
                response.body,
                2000,
                ScriptView {
                    width: 640,
                    height: 300,
                    url: Some(response.url.clone()),
                    ..Default::default()
                },
                &mut |url| panic!("unexpected second-page resource: {url}")
            )
            .unwrap()
            .is_empty()
    );
    request.url = Some(response.url);
    request.resources.clear();
    request.scroll_y = 0.;
    assert!(
        client
            .render(&request)
            .unwrap()
            .dom
            .contains("next HTTP page")
    );
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        [
            "/start",
            "/pages/index.html",
            "/pages/assets/page.css",
            "/pages/assets/nested.css",
            "/pages/assets/bootstrap.js",
            "/pages/assets/deferred.js",
            "/pages/assets/dynamic.js",
            "/pages/assets/delayed.js",
            "/pages/next.html",
        ],
        "resource preparation must precede classic-script loading, with no refetches"
    );
    assert!(
        requests.iter().skip(1).all(|(_, cookie)| *cookie),
        "redirect cookie lost: {requests:?}"
    );
}

#[test]
fn concurrent_http_async_scripts_follow_response_readiness_in_one_realm() {
    use aero::script::{ScriptEngine, resources::ThreadedResources};
    let server = Server::start();
    let fetcher = Arc::new(Fetcher::new());
    let mut resources = ThreadedResources::new(move |url| fetcher.fetch_resource(url));
    let engine = ScriptEngine::new().unwrap();
    let result=engine.execute_html_with_loader(br#"<!doctype html><body><script>
      let asyncHttpCounter=0,asyncHttpTrace=[];
      document.addEventListener('DOMContentLoaded',()=>asyncHttpTrace.push('dcl'));
      globalThis.addEventListener('load',()=>document.body.setAttribute('data-http-async',asyncHttpTrace.join(',')));
    </script><script async id=slow src=slow.js></script><script async defer id=fast src=fast.js></script><p id=after>parser continues</p>"#,
        Duration::from_millis(300),ScriptView {url:Some(format!("{}/async/index.html",server.url)),..Default::default()},&mut resources).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let dump = result.document.dump();
    assert!(
        dump.contains("data-http-async=\"dcl,fast,fast-micro,slow,slow-micro\"")
            || dump.contains("data-http-async=\"fast,fast-micro,dcl,slow,slow-micro\""),
        "{dump}"
    );
    assert!(result.document.get_element_by_id("after").is_some());
    assert_eq!(
        *server.completed.lock().unwrap(),
        ["/async/fast.js", "/async/slow.js"]
    );
    assert!(result.elapsed >= Duration::from_millis(400));
}

#[test]
fn concurrent_http_resources_cross_retained_renderer_ipc_in_completion_order() {
    use aero::script::resources::ThreadedResources;
    let server = Server::start();
    let fetcher = Arc::new(Fetcher::new());
    // Populate the same browser session's cookie jar before concurrent requests.
    fetcher.fetch(&format!("{}/start", server.url)).unwrap();
    // Keep bootstrap history: the response may be read before its server worker
    // appends the completion record. Check only this test's script requests below.
    let loader = ThreadedResources::new(move |url| fetcher.fetch_resource(url));
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let errors=client.open_with_loader(br#"<!doctype html><body><script>
      let asyncHttpCounter=0,asyncHttpTrace=[];
      document.addEventListener('DOMContentLoaded',()=>asyncHttpTrace.push('dcl'));
      window.addEventListener('load',()=>document.body.setAttribute('data-http-async',asyncHttpTrace.join(',')));
      function later(src,id){const s=document.createElement('script');s.src=src;s.id=id;document.body.appendChild(s);}
    </script><script async id=slow src=slow.js></script><script async defer id=fast src=fast.js></script><button id=button>IPC</button><p id=after>parser continues</p>"#.to_vec(),300,
      ScriptView {width:320,height:200,url:Some(format!("{}/async/index.html",server.url)),..Default::default()},Box::new(loader)).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let mut request = RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some(format!("{}/async/index.html", server.url)),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: true,
    };
    let frame = client.render(&request).unwrap();
    assert!(
        frame
            .dom
            .contains("data-http-async=\"dcl,fast,fast-micro,slow,slow-micro\"")
            || frame
                .dom
                .contains("data-http-async=\"fast,fast-micro,dcl,slow,slow-micro\""),
        "{}",
        frame.dom
    );
    let completed = server
        .completed
        .lock()
        .unwrap()
        .iter()
        .filter(|path| path.starts_with("/async/"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(completed, ["/async/fast.js", "/async/slow.js"]);
    let requests = server.requests.lock().unwrap();
    let script_requests = requests
        .iter()
        .filter(|(path, _)| path.starts_with("/async/"))
        .collect::<Vec<_>>();
    assert_eq!(script_requests.len(), 2);
    assert!(script_requests.iter().all(|(_, cookie)| *cookie));
    drop(requests);
    assert!(
        client
            .evaluate("later('fast.js','fast');".into())
            .unwrap()
            .is_empty()
    );
    assert!(client.evaluate("if(asyncHttpCounter!==4) throw Error('retained eval');document.getElementById('button').addEventListener('click',()=>later('fast.js','fast'));setTimeout(()=>later('fast.js','fast'),10);requestAnimationFrame(timestamp=>{if(!Number.isFinite(timestamp)||timestamp<0||performance.now()<timestamp) throw Error('live animation clock');document.body.setAttribute('data-live-frame','done');});".into()).unwrap().is_empty());
    assert!(
        client
            .advance_with_viewport(
                1000.,
                Some(ScriptViewport {
                    width: 640,
                    height: 200,
                    scroll_y: 0.
                })
            )
            .unwrap()
            .is_empty()
    );
    assert!(
        client
            .click(
                aero::script::process::ClickTarget::ElementId("button".into()),
                1.,
                1.
            )
            .unwrap()
            .0
            .is_empty()
    );
    assert!(client.evaluate("if(asyncHttpCounter!==8||innerWidth!==640||document.currentScript!==null) throw Error('retained timer/click');".into()).unwrap().is_empty());
    assert!(
        client
            .render(&request)
            .unwrap()
            .dom
            .contains("data-live-frame=\"done\"")
    );
    // Recoverable command errors must retain the document's owned provider.
    assert!(
        client
            .click(
                aero::script::process::ClickTarget::ElementId("missing".into()),
                0.,
                0.
            )
            .is_err()
    );
    assert!(
        client
            .evaluate("later('fast.js','fast');".into())
            .unwrap()
            .is_empty()
    );
    assert!(
        client
            .evaluate(
                "if(asyncHttpCounter!==10) throw Error('provider lost after invalid click');"
                    .into()
            )
            .unwrap()
            .is_empty()
    );
    client.close().unwrap();
    assert_eq!(client.process_id(), pid);
    assert!(
        client
            .open(b"<p>concurrent IPC closed and reopened</p>".to_vec(), 1000)
            .unwrap()
            .is_empty()
    );
    request.width = 640;
    assert!(
        client
            .render(&request)
            .unwrap()
            .dom
            .contains("concurrent IPC closed and reopened")
    );
}

#[test]
fn owned_concurrent_provider_preserves_redirect_base_and_stylesheet_cache() {
    use aero::script::resources::ThreadedResources;
    let server = Server::start();
    let fetcher = Arc::new(Fetcher::new());
    let response = fetcher.fetch(&format!("{}/start", server.url)).unwrap();
    let loader_fetch = Arc::clone(&fetcher);
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let errors = client
        .open_with_loader(
            response.body,
            300,
            ScriptView {
                width: 320,
                height: 200,
                url: Some(response.url.clone()),
                ..Default::default()
            },
            Box::new(ThreadedResources::new(move |url| {
                loader_fetch.fetch_resource(url)
            })),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    // CSS and @import approved while parsing live in the retained renderer view;
    // browser frame rounds must not refetch them even with an empty frame cache.
    let mut request = RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some(response.url),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: false,
    };
    let first = client
        .render_with_resources(&mut request, &mut |url| {
            panic!("retained CSS refetched: {url}")
        })
        .unwrap();
    assert!(first.dom.contains("HTTP PASS"), "{}", first.dom);
    let pixels = image::load_from_memory(&first.png).unwrap().into_rgba8();
    assert_eq!(pixels.get_pixel(15, 50).0, [1, 200, 3, 255]);
    assert_eq!(client.render(&request).unwrap().png, first.png);
    assert!(
        client
            .advance_with_viewport(
                20.,
                Some(ScriptViewport {
                    width: 640,
                    height: 200,
                    scroll_y: 0.
                })
            )
            .unwrap()
            .is_empty()
    );
    assert!(client.evaluate("const s=document.createElement('script');s.async=false;s.src='dynamic.js';document.body.appendChild(s);".into()).unwrap().is_empty());
    request.width = 640;
    // Timers run on the renderer's real-time clock: turn the event loop until
    // the dynamic script and the page's timer have run.
    let deadline = Instant::now() + Duration::from_secs(5);
    let later = loop {
        let later = client
            .render_with_resources(&mut request, &mut |url| {
                panic!("later CSS refetched: {url}")
            })
            .unwrap();
        let done = later.dom.contains("data-dynamic=\"HTTP ordered PASS\"")
            && later.dom.contains("data-timer=\"fired\"");
        if done || Instant::now() > deadline {
            break later;
        }
        thread::sleep(Duration::from_millis(10));
        assert!(client.advance(0.).unwrap().is_empty());
    };
    assert!(
        later.dom.contains("data-dynamic=\"HTTP ordered PASS\"")
            && later.dom.contains("data-timer=\"fired\""),
        "{}",
        later.dom
    );
    client.close().unwrap();
    let requests = server.requests.lock().unwrap();
    let mut paths = requests
        .iter()
        .map(|(path, _)| path.as_str())
        .collect::<Vec<_>>();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "/pages/assets/bootstrap.js",
            "/pages/assets/deferred.js",
            "/pages/assets/dynamic.js",
            "/pages/assets/nested.css",
            "/pages/assets/page.css",
            "/pages/index.html",
            "/start"
        ]
    );
    assert!(
        requests.iter().skip(1).all(|(_, cookie)| *cookie),
        "redirect cookie lost: {requests:?}"
    );
}

#[test]
fn pending_network_sources_service_timers_abort_timeouts_and_created_requests() {
    use aero::script::resources::ThreadedResources;
    let server = Server::start();
    let fetcher = Arc::new(Fetcher::new());
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    for mode in ["blocking", "defer", "async"] {
        server.completed.lock().unwrap().clear();
        let attr = match mode {
            "blocking" => "",
            "defer" => "defer",
            _ => "async",
        };
        let html = format!(
            r#"<!doctype html><body data-mode='{mode}'><script>
          let waitTrace=[],waitAbort=AbortSignal.timeout(30);
          waitAbort.addEventListener('abort',()=>waitTrace.push('abort'));
          document.addEventListener('DOMContentLoaded',()=>waitTrace.push('dcl'));
          window.addEventListener('load',()=>{{waitTrace.push('load');document.body.setAttribute('data-wait',waitTrace.join(','));}});
          setTimeout(()=>{{
            if(document.currentScript!==null||!waitAbort.aborted) throw Error('timer context/abort order');
            const mode=document.body.getAttribute('data-mode');
            if(mode==='blocking' && (document.readyState!=='loading'||document.getElementById('later'))) throw Error('blocking parser advanced');
            if(mode==='defer' && (document.readyState!=='interactive'||!document.getElementById('later')||waitTrace.includes('dcl'))) throw Error('deferred readiness');
            if(mode==='async' && !waitTrace.includes('dcl')) throw Error('async delayed DCL');
            waitTrace.push('timer');Promise.resolve().then(()=>waitTrace.push('timer-micro'));
            const script=document.createElement('script');script.id='timer-source';script.async=false;script.src='timer.js';document.body.appendChild(script);
          }},50);
        </script><script {attr} id=slow src=slow.js></script><p id=later>later</p>"#
        );
        let owned = Arc::clone(&fetcher);
        let errors = client
            .open_with_loader(
                html.into_bytes(),
                300,
                ScriptView {
                    url: Some(format!("{}/wait/index.html", server.url)),
                    ..Default::default()
                },
                Box::new(ThreadedResources::new(move |url| owned.fetch_resource(url))),
            )
            .unwrap();
        assert!(errors.is_empty(), "{mode}: {errors:?}");
        let frame = client
            .render(&RenderRequest {
                version: protocol::VERSION,
                request_id: 1,
                html: Vec::new(),
                width: 800,
                height: 600,
                scroll_y: 0.,
                url: Some(format!("{}/wait/index.html", server.url)),
                resources: Vec::new(),
                discovery_only: false,
                diagnostics: true,
            })
            .unwrap();
        let expected = if mode == "async" {
            "dcl,abort,timer,timer-micro,timer-source,slow,load"
        } else {
            "abort,timer,timer-micro,timer-source,slow,dcl,load"
        };
        assert!(
            frame.dom.contains(&format!("data-wait=\"{expected}\"")),
            "{mode}: {}",
            frame.dom
        );
        assert_eq!(
            *server.completed.lock().unwrap(),
            ["/wait/timer.js", "/wait/slow.js"],
            "{mode}: callback-created source did not arrive while slow fetch was pending"
        );
        assert_eq!(client.process_id(), pid);
        client.close().unwrap();
    }
}

#[test]
fn progressive_http_open_returns_frames_before_slow_source_and_resumes_on_ticks() {
    use aero::script::resources::ThreadedResources;
    let server = Server::start();
    let fetcher = Arc::new(Fetcher::new());
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    for mode in ["blocking", "defer", "async"] {
        server.completed.lock().unwrap().clear();
        let attr = if mode == "blocking" { "" } else { mode };
        let html = format!(
            r#"<!doctype html><body data-mode='{mode}'><p id=early>Progressive HTTP early frame</p><script>
          let waitTrace=['timer-source'],waitAbort=AbortSignal.abort();
          document.addEventListener('DOMContentLoaded',()=>waitTrace.push('dcl'));
          window.addEventListener('load',()=>{{waitTrace.push('load');document.body.setAttribute('data-progressive-http',waitTrace.join(','));}});
          setTimeout(()=>document.body.setAttribute('data-during-load','timer'),20);
        </script><script {attr} id=slow src=slow.js></script><p id=later>Later HTTP parse</p>"#
        );
        let owned = Arc::clone(&fetcher);
        let errors = client
            .open_progressive_with_loader(
                html.into_bytes(),
                300,
                ScriptView {
                    width: 320,
                    height: 200,
                    url: Some(format!("{}/wait/index.html", server.url)),
                    ..Default::default()
                },
                Box::new(ThreadedResources::new(move |url| owned.fetch_resource(url))),
            )
            .unwrap();
        assert!(errors.is_empty(), "{mode}: {errors:?}");
        assert!(client.is_loading());
        let mut request = RenderRequest {
            version: protocol::VERSION,
            request_id: 1,
            html: Vec::new(),
            width: 320,
            height: 200,
            scroll_y: 0.,
            url: Some(format!("{}/wait/index.html", server.url)),
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: true,
        };
        let first = client.render(&request).unwrap();
        assert!(first.dom.contains("Progressive HTTP early frame"));
        assert!(
            !server
                .completed
                .lock()
                .unwrap()
                .iter()
                .any(|url| url == "/wait/slow.js"),
            "{mode}: first frame waited for network"
        );
        let state = if mode == "blocking" {
            "loading"
        } else {
            "interactive"
        };
        let later = if mode == "blocking" { "false" } else { "true" };
        assert!(client.evaluate(format!("if(document.readyState!=='{state}'||Boolean(document.getElementById('later'))!=={later}||waitTrace.includes('load')) throw Error('early HTTP parse/lifecycle');")).unwrap().is_empty());
        assert!(
            client
                .advance_with_viewport(
                    30.,
                    Some(ScriptViewport {
                        width: 640,
                        height: 200,
                        scroll_y: 0.
                    })
                )
                .unwrap()
                .is_empty()
        );
        request.width = 640;
        let deadline = Instant::now() + Duration::from_secs(2);
        while client.is_loading() && Instant::now() < deadline {
            assert!(client.advance(100.).unwrap().is_empty());
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !client.is_loading(),
            "{mode}: resource completion did not resume load"
        );
        let frame = client.render(&request).unwrap();
        let trace = if mode == "async" {
            "timer-source,dcl,slow,load"
        } else {
            "timer-source,slow,dcl,load"
        };
        assert!(
            frame
                .dom
                .contains(&format!("data-progressive-http=\"{trace}\""))
                && frame.dom.contains("Later HTTP parse")
                && frame.dom.contains("data-during-load=\"timer\""),
            "{mode}: {}",
            frame.dom
        );
        assert_eq!(client.process_id(), pid);
        client.close().unwrap();
    }
}

#[test]
fn http_iframe_navigates_paints_and_stops_timers_when_removed() {
    use aero::script::resources::ThreadedResources;
    let server = Server::start();
    let fetcher = Arc::new(Fetcher::new());
    let url = format!("{}/frames/index.html", server.url);
    let page = fetcher.fetch(&url).unwrap();
    let loader_fetch = Arc::clone(&fetcher);
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let errors = client
        .open_with_loader(
            page.body,
            1000,
            ScriptView {
                width: 320,
                height: 200,
                url: Some(url.clone()),
                ..Default::default()
            },
            Box::new(ThreadedResources::new(move |url| {
                loader_fetch.fetch_resource(url)
            })),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    // The iframe's load event is a task queued by the child's load.
    assert!(client.advance(20.).unwrap().is_empty());
    let request = RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some(url),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: false,
    };
    let frame = client.render(&request).unwrap();
    assert!(
        frame
            .dom
            .contains(r#"data-frame="1|?type=svg|#/charts/2|true|4|100|200x100|65|x""#),
        "{}",
        frame.dom
    );
    // The child document is painted into the iframe's content box.
    let pixels = image::load_from_memory(&frame.png).unwrap().into_rgba8();
    assert_eq!(pixels.get_pixel(30, 40).0, [200, 10, 30, 255]);
    assert_eq!(pixels.get_pixel(219, 129).0, [200, 10, 30, 255]);
    assert_eq!(pixels.get_pixel(10, 40).0, [255, 255, 255, 255]);
    assert_eq!(pixels.get_pixel(30, 140).0, [255, 255, 255, 255]);
    // The child's 5 ms interval runs on real time.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !client
        .evaluate("if (!(frame.contentWindow.ticks > 0)) throw Error('no ticks yet');".into())
        .unwrap()
        .is_empty()
    {
        assert!(Instant::now() < deadline, "the child's interval never ran");
        thread::sleep(Duration::from_millis(10));
        assert!(client.advance(0.).unwrap().is_empty());
    }
    // Removal discards the browsing context and its interval.
    let removal = client
        .evaluate(
            "globalThis.removed = frame.contentWindow; frame.remove(); globalThis.ticks = removed.ticks; if (!(ticks > 0) || frame.contentWindow !== null) throw Error('removal ' + ticks);"
                .into(),
        )
        .unwrap();
    assert!(removal.is_empty(), "{removal:?}");
    // Real time passes: the child's 5 ms interval would have run.
    thread::sleep(Duration::from_millis(60));
    assert!(client.advance(0.).unwrap().is_empty());
    assert!(
        client
            .evaluate(
                "if (removed.ticks !== ticks) throw Error('child timers kept running');".into()
            )
            .unwrap()
            .is_empty()
    );
    let repainted = client.render(&request).unwrap();
    let pixels = image::load_from_memory(&repainted.png)
        .unwrap()
        .into_rgba8();
    assert_eq!(pixels.get_pixel(30, 40).0, [255, 255, 255, 255]);
    client.close().unwrap();
    let mut paths: Vec<_> = server
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "/frames/child.css",
            "/frames/child.html?type=svg",
            "/frames/child.js",
            "/frames/index.html"
        ]
    );
}
