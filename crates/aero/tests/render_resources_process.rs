//! Partial native frames, bounded asynchronous resource discovery and later paint.
use aero::{
    page::{PageFetch, PageRenderer},
    protocol::{self, RenderRequest},
    resources::ThreadedResourcePool,
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

fn request(html: Vec<u8>) -> RenderRequest {
    RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html,
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some("file:///fixture/index.html".into()),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: true,
    }
}

#[test]
fn partial_frames_paint_before_css_and_image_and_update_nested_imports_without_refetch() {
    let pool = ThreadedResourcePool::new();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let (started, entered) = mpsc::channel();
    let count = Arc::new(AtomicUsize::new(0));
    let requests = Arc::clone(&count);
    let fetch: PageFetch = Arc::new(move |url| {
        requests.fetch_add(1, Ordering::AcqRel);
        started.send(url.to_owned()).unwrap();
        match url {
            "file:///fixture/root.css" => {
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                Some(b"@import 'nested.css';@font-face{font-family:FrameAsync;src:url(font.ttf)}body{margin:0}#control{font-family:FrameAsync;position:absolute;left:10px;top:10px;width:80px;height:50px}".to_vec())
            }
            "file:///fixture/nested.css" => Some(b"#control{background:rgb(1,200,3)}".to_vec()),
            "file:///fixture/image.png" => {
                Some(include_bytes!("../../../fixtures/html/img/gradient.png").to_vec())
            }
            "file:///fixture/font.ttf" => {
                Some(include_bytes!("../../../assets/fonts/DejaVuSans.ttf").to_vec())
            }
            "file:///fixture/missing.png" => None,
            _ => panic!("unexpected frame URL {url}"),
        }
    });
    let mut renderer =
        PageRenderer::new(Path::new(env!("CARGO_BIN_EXE_aero")), false, pool.clone()).unwrap();
    let pid = renderer.process_id();
    let mut req=request(b"<!doctype html><link rel=stylesheet href=root.css><body><div id=control>Early frame</div><img src=image.png width=20 height=20 style='position:absolute;left:100px;top:10px'><img src=missing.png alt=unavailable>".to_vec());
    let first = renderer.render(1, &mut req, &fetch).unwrap().unwrap();
    assert!(!first.png.is_empty() && first.dom.contains("Early frame"));
    assert!(renderer.resources_loading());
    for _ in 0..3 {
        entered.recv_timeout(Duration::from_secs(1)).unwrap();
    }
    let early = image::load_from_memory(&first.png).unwrap().to_rgba8();
    assert_ne!(early.get_pixel(15, 55).0, [1, 200, 3, 255]);
    let deadline = Instant::now() + Duration::from_secs(1);
    let image_frame = loop {
        if let Some(frame) = renderer.render(1, &mut req, &fetch).unwrap() {
            let pixels = image::load_from_memory(&frame.png).unwrap().to_rgba8();
            if pixels.get_pixel(110, 20) != early.get_pixel(110, 20) {
                break frame;
            }
        }
        assert!(
            Instant::now() < deadline,
            "ready image was held behind pending CSS"
        );
        thread::sleep(Duration::from_millis(2));
    };
    assert!(renderer.resources_loading());
    let painted = image::load_from_memory(&image_frame.png)
        .unwrap()
        .to_rgba8();
    assert_ne!(
        painted.get_pixel(110, 20),
        early.get_pixel(110, 20),
        "ready image not painted before CSS"
    );
    assert!(image_frame.dom.contains("Early frame"));
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut final_frame = image_frame;
    while renderer.resources_loading() && Instant::now() < deadline {
        if let Some(frame) = renderer.render(1, &mut req, &fetch).unwrap() {
            final_frame = frame;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        !renderer.resources_loading(),
        "imports/font did not complete"
    );
    assert!(
        final_frame.missing_resources.is_empty(),
        "{:?}",
        final_frame.missing_resources
    );
    let pixels = image::load_from_memory(&final_frame.png)
        .unwrap()
        .to_rgba8();
    assert_eq!(pixels.get_pixel(15, 55).0, [1, 200, 3, 255]);
    assert_eq!(count.load(Ordering::Acquire), 5);
    assert_eq!(req.resources.len(), 5);
    assert!(
        renderer.render(1, &mut req, &fetch).unwrap().is_none(),
        "unchanged static frame rerasterized"
    );
    assert_eq!(renderer.process_id(), pid);
}

#[cfg(feature = "script")]
#[test]
fn async_render_inputs_reach_retained_geometry_before_timer_tasks_and_reject_bad_updates() {
    use aero::{
        render_resources::RenderResources,
        script::{ScriptView, client::ScriptClient},
    };
    let pool = ThreadedResourcePool::new();
    let mut resources=RenderResources::new(pool.render_loader(|url| {assert_eq!(url,"file:///fixture/later.css");Some(b"#box{position:absolute;left:10px;top:10px;width:80px;height:50px;background:rgb(1,200,3)}".to_vec())}));
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    assert!(
        client
            .open_progressive_with_loader(
                b"<!doctype html><body><div id=box>retained resources</div>".to_vec(),
                2000,
                ScriptView {
                    width: 320,
                    height: 200,
                    url: Some("file:///fixture/index.html".into()),
                    ..Default::default()
                },
                Box::new(pool.loader(|_| panic!("unexpected classic source fetch")))
            )
            .unwrap()
            .is_empty()
    );
    assert!(client.evaluate("const box=document.getElementById('box');const link=document.createElement('link');link.setAttribute('rel','stylesheet');link.setAttribute('href','later.css');document.head.appendChild(link);setTimeout(()=>{if(box.getBoundingClientRect().width!==80||getComputedStyle(box).backgroundColor!=='rgb(1, 200, 3)') throw Error('resource inputs arrived after task');box.setAttribute('data-resource-task','PASS');},20);".into()).unwrap().is_empty());
    let mut req = request(Vec::new());
    let first = client.render(&req).unwrap();
    resources.discover(&first.missing_resources).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while resources.inputs().is_empty() && Instant::now() < deadline {
        resources.poll().unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(resources.inputs().len(), 1);
    req.resources = resources.inputs().to_vec();
    client.update_render_inputs(&req).unwrap();
    assert!(client.advance(1000.).unwrap().is_empty());
    let frame = client.render(&req).unwrap();
    assert!(
        frame.dom.contains("data-resource-task=\"PASS\""),
        "{}",
        frame.dom
    );
    let pixels = image::load_from_memory(&frame.png).unwrap().to_rgba8();
    assert_eq!(pixels.get_pixel(15, 55).0, [1, 200, 3, 255]);
    let mut refused = req.clone();
    refused.url = Some("file:///outside.html".into());
    refused.resources[0].bytes = Some(b"#box{width:1px}".to_vec());
    assert!(client.update_render_inputs(&refused).is_err());
    assert!(client.evaluate("if(box.getBoundingClientRect().width!==80) throw Error('rejected metadata changed geometry');".into()).unwrap().is_empty());
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
}

#[cfg(feature = "script")]
#[test]
fn actual_page_css_waits_suspend_inline_and_external_scripts_but_allow_async_input_and_timers() {
    for inline in [false, true] {
        let pool = ThreadedResourcePool::new();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let (import_release, import_gate) = mpsc::channel();
        let import_gate = Mutex::new(import_gate);
        let urls = Arc::new(Mutex::new(Vec::new()));
        let fetched = Arc::clone(&urls);
        let blocked =
            br#"if (box.getBoundingClientRect().width !== 80) throw Error('CSS dependency '+box.getBoundingClientRect().width);
            if (document.getElementById('tail')) throw Error('parser resumed early');
            trace.push('blocking'); box.setAttribute('data-blocking', 'done');"#;
        let fetch: PageFetch = Arc::new(move |url| {
            fetched.lock().unwrap().push(url.to_owned());
            match url {
                "file:///fixture/root.css" => {
                    gate.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
                    Some(b"@import 'nested.css';body{margin:0}#box{position:absolute;left:10px;top:10px;height:50px}".to_vec())
                },
                "file:///fixture/nested.css" => {
                    import_gate.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
                    Some(b"#box{width:80px;background:rgb(1,200,3)}".to_vec())
                },
                "file:///fixture/async.js" => Some(br#"globalThis.trace=['async'];globalThis.box=document.getElementById('box');
                    box.setAttribute('data-async', 'done');box.addEventListener('click',()=>box.setAttribute('data-click','done'));
                    setTimeout(()=>box.setAttribute('data-timer','done'),0);
                    document.addEventListener('DOMContentLoaded',()=>{trace.push('DCL');box.setAttribute('data-dcl',trace.join(','))});
                    addEventListener('load',()=>box.setAttribute('data-load',trace.join(',')));"#.to_vec()),
                "file:///fixture/defer.js" => Some(br#"if(!document.getElementById('tail') || box.getBoundingClientRect().width!==80) throw Error('defer dependency');trace.push('defer');box.setAttribute('data-defer','done');"#.to_vec()),
                "file:///fixture/blocking.js" => Some(blocked.to_vec()),
                _ => panic!("unexpected stylesheet test URL {url}"),
            }
        });
        let html = format!(
            "<!doctype html><body><div id=box>Early</div><link rel=stylesheet href=root.css><script async src=async.js></script><script defer src=defer.js></script>{}<div id=tail>Tail</div>",
            if inline {
                format!("<script>{}</script>", String::from_utf8_lossy(blocked))
            } else {
                "<script src=blocking.js></script>".into()
            }
        );
        let mut req = request(html.into_bytes());
        let mut renderer =
            PageRenderer::new(Path::new(env!("CARGO_BIN_EXE_aero")), true, pool.clone()).unwrap();
        let pid = renderer.process_id();
        let started = Instant::now();
        let first = renderer.render(1, &mut req, &fetch).unwrap().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "initial CSS held the first host frame"
        );
        assert!(first.dom.contains("Early") && !first.dom.contains("id=\"tail\""));
        assert!(renderer.resources_loading());
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut early = Some(first);
        let mut last_dom = String::new();
        let async_frame = loop {
            if let Some(frame) = early
                .take()
                .or_else(|| renderer.render(1, &mut req, &fetch).unwrap())
            {
                assert!(
                    !frame.dom.contains("data-blocking=\"done\"")
                        && !frame.dom.contains("data-defer=\"done\"")
                );
                if frame.dom.contains("data-async=\"done\"")
                    && frame.dom.contains("data-timer=\"done\"")
                {
                    break frame;
                }
                last_dom = frame.dom;
            }
            assert!(
                Instant::now() < deadline,
                "async/timer held behind CSS: {last_dom}"
            );
            thread::sleep(Duration::from_millis(2));
        };
        let target = async_frame
            .display_list
            .node_at(15., 15., 0., &Default::default(), 200.)
            .expect("early control hit target");
        renderer.click(1, Some(target), 15., 15.).unwrap();
        let clicked = renderer.render(1, &mut req, &fetch).unwrap().unwrap();
        assert!(
            clicked.dom.contains("data-click=\"done\""),
            "{}",
            clicked.dom
        );
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            renderer.render(1, &mut req, &fetch).unwrap();
            if urls
                .lock()
                .unwrap()
                .iter()
                .any(|url| url.ends_with("nested.css"))
            {
                break;
            }
            assert!(Instant::now() < deadline, "import not discovered");
            thread::sleep(Duration::from_millis(2));
        }
        // Import is an independent pending dependency after the root arrived.
        let frame = renderer.render(1, &mut req, &fetch).unwrap();
        if let Some(frame) = frame {
            assert!(!frame.dom.contains("data-blocking=\"done\""));
        }
        import_release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let final_frame = loop {
            if let Some(frame) = renderer.render(1, &mut req, &fetch).unwrap()
                && frame.dom.contains("data-load")
            {
                break frame;
            }
            assert!(
                Instant::now() < deadline,
                "lifecycle did not complete after CSS"
            );
            thread::sleep(Duration::from_millis(2));
        };
        assert!(
            final_frame.dom.contains("data-blocking=\"done\"")
                && final_frame.dom.contains("data-defer=\"done\""),
            "{}",
            final_frame.dom
        );
        assert!(
            final_frame
                .dom
                .contains("data-dcl=\"async,blocking,defer,DCL\""),
            "{}",
            final_frame.dom
        );
        let pixels = image::load_from_memory(&final_frame.png)
            .unwrap()
            .to_rgba8();
        assert_eq!(pixels.get_pixel(15, 55).0, [1, 200, 3, 255]);
        let urls = urls.lock().unwrap();
        assert_eq!(
            urls.iter().filter(|url| url.ends_with("root.css")).count(),
            1
        );
        assert_eq!(
            urls.iter()
                .filter(|url| url.ends_with("nested.css"))
                .count(),
            1
        );
        assert_eq!(urls.len(), if inline { 4 } else { 5 });
        assert_eq!(renderer.process_id(), pid);
        assert!(!renderer.resources_loading());
    }
}

#[cfg(feature = "script")]
#[test]
fn css_without_defer_does_not_delay_domcontentloaded_and_close_retires_pending_styles() {
    use aero::script::{ScriptView, client::ScriptClient};
    let pool = ThreadedResourcePool::new();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let (entered, started) = mpsc::channel();
    let loader = pool.loader(move |_| {
        entered.send(()).unwrap();
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        Some(b"body{color:rgb(1,200,3)}".to_vec())
    });
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let errors = client.open_progressive_with_loader(br#"<!doctype html><body><script>
        document.addEventListener('DOMContentLoaded',()=>document.body.setAttribute('data-dcl','done'));
        addEventListener('load',()=>document.body.setAttribute('data-load','done'));
        </script><link rel=stylesheet href=root.css>"#.to_vec(),2000,ScriptView {
            url:Some("file:///fixture/index.html".into()),..Default::default()
        },Box::new(loader)).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    started.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(client.is_loading());
    assert!(client.stylesheet_pending("file:///fixture/root.css"));
    let frame = client.render(&request(Vec::new())).unwrap();
    assert!(
        frame.dom.contains("data-dcl=\"done\"") && !frame.dom.contains("data-load=\"done\""),
        "{}",
        frame.dom
    );
    let before = Instant::now();
    client.close().unwrap();
    assert!(
        before.elapsed() < Duration::from_secs(1),
        "Close waited for a running stylesheet callback"
    );
    assert!(!client.stylesheet_pending("file:///fixture/root.css"));
    let errors = client
        .open_progressive_with_loader(
            b"<body id=fresh>Fresh realm".to_vec(),
            2000,
            ScriptView {
                url: Some("file:///fixture/index.html".into()),
                ..Default::default()
            },
            Box::new(pool.loader(|_| panic!("new realm should not fetch old stylesheet"))),
        )
        .unwrap();
    assert!(errors.is_empty());
    release.send(()).unwrap();
    assert!(client.advance(1000.).unwrap().is_empty());
    let frame = client.render(&request(Vec::new())).unwrap();
    assert!(frame.dom.contains("Fresh realm") && !frame.dom.contains("root.css"));
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
}

#[cfg(feature = "script")]
#[test]
fn native_stylesheet_delivery_invalidates_page_pixels_without_dom_mutation() {
    let pool = ThreadedResourcePool::new();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let count = Arc::new(AtomicUsize::new(0));
    let fetched = Arc::clone(&count);
    let fetch: PageFetch = Arc::new(move |url| {
        assert_eq!(url, "file:///fixture/root.css");
        fetched.fetch_add(1, Ordering::AcqRel);
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        Some(b"body{margin:0}#control{position:absolute;left:10px;top:10px;width:80px;height:50px;background:rgb(1,200,3)}".to_vec())
    });
    let mut renderer =
        PageRenderer::new(Path::new(env!("CARGO_BIN_EXE_aero")), true, pool.clone()).unwrap();
    let mut req=request(b"<!doctype html><body><div id=control>Static content</div><link rel=stylesheet href=root.css>".to_vec());
    let first = renderer.render(1, &mut req, &fetch).unwrap().unwrap();
    assert_ne!(
        image::load_from_memory(&first.png)
            .unwrap()
            .to_rgba8()
            .get_pixel(15, 55)
            .0,
        [1, 200, 3, 255]
    );
    assert!(renderer.resources_loading());
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let final_frame = loop {
        if let Some(frame) = renderer.render(1, &mut req, &fetch).unwrap()
            && image::load_from_memory(&frame.png)
                .unwrap()
                .to_rgba8()
                .get_pixel(15, 55)
                .0
                == [1, 200, 3, 255]
        {
            break frame;
        }
        assert!(
            Instant::now() < deadline,
            "CSS pixels were reused despite native input changes"
        );
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(
        final_frame.dom, first.dom,
        "fixture must not rely on script DOM mutation for invalidation"
    );
    assert!(!renderer.resources_loading());
    assert_eq!(count.load(Ordering::Acquire), 1);
    assert!(renderer.render(1, &mut req, &fetch).unwrap().is_none());
}

#[cfg(feature = "script")]
#[test]
fn approved_css_still_drains_after_initial_execution_budget_interruption() {
    use aero::script::{ScriptView, client::ScriptClient};
    let pool = ThreadedResourcePool::new();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let loader = pool.loader(move |url| {
        if url.ends_with("root.css") {
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Some(b"body{background:rgb(1,200,3)}".to_vec())
        } else {
            assert!(url.ends_with("interrupt.js"));
            Some(b"while(true){}".to_vec())
        }
    });
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let mut errors=client.open_progressive_with_loader(b"<!doctype html><body><link rel=stylesheet href=root.css><script async src=interrupt.js></script>After interruption".to_vec(),250,ScriptView {
        url:Some("file:///fixture/index.html".into()),..Default::default()
    },Box::new(loader)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !errors
        .iter()
        .any(|error| error.contains("script execution budget exceeded"))
    {
        errors.extend(client.advance(1000.).unwrap());
        assert!(
            Instant::now() < deadline,
            "initial async script did not exhaust its active budget"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert!(!client.is_loading());
    assert!(client.stylesheet_pending("file:///fixture/root.css"));
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while client.stylesheet_pending("file:///fixture/root.css") {
        assert!(client.advance(1000.).unwrap().is_empty());
        assert!(
            Instant::now() < deadline,
            "approved stylesheet completion failed to drain"
        );
        thread::sleep(Duration::from_millis(2));
    }
    let frame = client.render(&request(Vec::new())).unwrap();
    assert!(
        frame.missing_resources.is_empty(),
        "owned CSS was consumed by transport but not supplied to the live view"
    );
    assert_eq!(
        image::load_from_memory(&frame.png)
            .unwrap()
            .to_rgba8()
            .get_pixel(300, 180)
            .0,
        [1, 200, 3, 255]
    );
    assert!(
        client
            .evaluate("document.body.setAttribute('data-recovered','yes')".into())
            .unwrap()
            .is_empty()
    );
    client.close().unwrap();
}

#[cfg(feature = "script")]
#[test]
fn dynamic_initial_stylesheets_delay_load_without_blocking_parser_scripts() {
    let cases = [
        (
            "",
            "const link=document.createElement('link');link.rel='stylesheet';link.href='root.css';document.body.appendChild(link);",
        ),
        (
            "<link id=seed rel=stylesheet href=root.css disabled>",
            "document.getElementById('seed').disabled=false;",
        ),
        (
            "<link id=seed rel=stylesheet href='data:text/css,'>",
            "const copy=document.getElementById('seed').cloneNode(true);copy.href='root.css';document.body.appendChild(copy);",
        ),
        (
            "<div id=container></div>",
            "document.getElementById('container').innerHTML='<link rel=stylesheet href=root.css>';",
        ),
    ];
    for (seed, insert) in cases {
        let pool = ThreadedResourcePool::new();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let count = Arc::new(AtomicUsize::new(0));
        let fetched = Arc::clone(&count);
        let fetch: PageFetch = Arc::new(move |url| {
            if url == "file:///fixture/defer.js" {
                return Some(b"if(!document.getElementById('tail') || document.readyState!=='interactive') throw Error('dynamic style defer readiness');document.body.setAttribute('data-defer','done');".to_vec());
            }
            assert_eq!(url, "file:///fixture/root.css");
            fetched.fetch_add(1, Ordering::AcqRel);
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Some(b"#box{width:80px;background:rgb(1,200,3)}".to_vec())
        });
        let html = format!(
            "<!doctype html><body><div id=box>Owned style</div>{seed}<script>{insert}document.addEventListener('DOMContentLoaded',()=>document.body.setAttribute('data-dcl','done'));addEventListener('load',()=>document.body.setAttribute('data-load','done'));</script><script>document.body.setAttribute('data-inline','done')</script><script defer src=defer.js></script><div id=tail>Tail</div>"
        );
        let mut req = request(html.into_bytes());
        let mut renderer =
            PageRenderer::new(Path::new(env!("CARGO_BIN_EXE_aero")), true, pool.clone()).unwrap();
        let mut first = Some(renderer.render(1, &mut req, &fetch).unwrap().unwrap());
        let deadline = Instant::now() + Duration::from_secs(1);
        let early = loop {
            if let Some(frame) = first
                .take()
                .or_else(|| renderer.render(1, &mut req, &fetch).unwrap())
                && frame.dom.contains("data-dcl=\"done\"")
            {
                break frame;
            }
            assert!(
                Instant::now() < deadline,
                "dynamic stylesheet delayed deferred execution or DOMContentLoaded"
            );
            thread::sleep(Duration::from_millis(2));
        };
        assert!(early.dom.contains("data-defer=\"done\""));
        assert!(
            early.dom.contains("data-inline=\"done\"")
                && early.dom.contains("data-dcl=\"done\"")
                && early.dom.contains("id=\"tail\""),
            "dynamic CSS blocked parser: {}",
            early.dom
        );
        assert!(!early.dom.contains("data-load=\"done\""));
        assert!(renderer.resources_loading());
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(frame) = renderer.render(1, &mut req, &fetch).unwrap()
                && frame.dom.contains("data-load=\"done\"")
            {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            count.load(Ordering::Acquire),
            1,
            "pending dynamic URL fetched twice"
        );
        assert!(!renderer.resources_loading());
    }
}

#[cfg(feature = "script")]
#[test]
fn removed_changed_media_and_replaced_parser_sheets_retire_obsolete_pending_fetches() {
    for action in ["remove", "media", "href", "style-disabled"] {
        let pool = ThreadedResourcePool::new();
        let (release_css, gate_css) = mpsc::channel();
        let gate_css = Mutex::new(gate_css);
        let (release_js, gate_js) = mpsc::channel();
        let gate_js = Mutex::new(gate_js);
        let urls = Arc::new(Mutex::new(Vec::new()));
        let fetched = Arc::clone(&urls);
        let change = match action {
            "remove" => "sheet.parentNode.removeChild(sheet)",
            "media" => "sheet.media='(min-width:99999px)'",
            "style-disabled" => "sheet.disabled=true",
            _ => "sheet.href='new.css'",
        };
        let fetch: PageFetch = Arc::new(move |url| {
            fetched.lock().unwrap().push(url.to_owned());
            match url {
                "file:///fixture/root.css" => {
                    gate_css
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap();
                    Some(b"#box{width:999px;background:red}".to_vec())
                }
                "file:///fixture/change.js" => {
                    gate_js
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap();
                    Some(
                        format!("const sheet=document.getElementById('sheet');{change};")
                            .into_bytes(),
                    )
                }
                "file:///fixture/new.css" => Some(b"#box{width:80px}".to_vec()),
                _ => panic!("unexpected obsolete-owner URL {url}"),
            }
        });
        let expected = if action == "href" { 80 } else { 304 };
        let sheet = if action == "style-disabled" {
            "<style id=sheet>@import 'root.css';</style>"
        } else {
            "<link id=sheet rel=stylesheet href=root.css>"
        };
        let html = format!(
            "<!doctype html><body><div id=box>Ownership</div><script>addEventListener('load',()=>document.body.setAttribute('data-load','done'));</script>{sheet}<script async src=change.js></script><script>if(document.getElementById('box').getBoundingClientRect().width!=={expected}) throw Error('obsolete stylesheet geometry');document.body.setAttribute('data-resolved','done');</script><div id=tail>Tail</div>"
        );
        let mut req = request(html.into_bytes());
        let mut renderer =
            PageRenderer::new(Path::new(env!("CARGO_BIN_EXE_aero")), true, pool.clone()).unwrap();
        let early = renderer.render(1, &mut req, &fetch).unwrap().unwrap();
        assert!(!early.dom.contains("data-resolved=\"done\"") && renderer.resources_loading());
        release_js.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let resolved = loop {
            if let Some(frame) = renderer.render(1, &mut req, &fetch).unwrap()
                && frame.dom.contains("data-load=\"done\"")
            {
                break frame;
            }
            assert!(
                Instant::now() < deadline,
                "obsolete stylesheet still blocked {action}"
            );
            thread::sleep(Duration::from_millis(2));
        };
        assert!(
            resolved.dom.contains("data-resolved=\"done\""),
            "{}",
            resolved.dom
        );
        assert!(!renderer.resources_loading());
        release_css.send(()).unwrap();
        assert_eq!(
            urls.lock()
                .unwrap()
                .iter()
                .filter(|url| url.ends_with("root.css"))
                .count(),
            1
        );
        assert_eq!(
            urls.lock().unwrap().len(),
            if action == "href" { 3 } else { 2 }
        );
    }
}
