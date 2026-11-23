#![cfg(feature = "script")]
use aero::{
    protocol::{self, RenderRequest},
    script::client::ScriptClient,
};
use std::path::Path;

/// Forced full GC after every source and turn (off by default since PLAN step 3).
const GC_STRESS: &[(&str, &str)] = &[("AERO_GC_STRESS", "1")];

fn request() -> RenderRequest {
    RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some("file:///fixture/index.html".into()),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: false,
    }
}

#[test]
fn resource_waits_do_not_spend_or_reset_retained_execution_budgets() {
    use std::{thread::sleep, time::Duration};
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let errors = client
        .open_with_resources(
            br#"<!doctype html><body><p id=result>waiting</p>
      <script src=initial.js></script><script>
        let budgetCount=0;
        function budgetEnqueue(src, load) {
          const script=document.createElement('script');script.async=false;script.src=src;
          if(load) script.addEventListener('load',load);
          document.body.appendChild(script);
        }
      </script>"#
                .to_vec(),
            300,
            Some("file:///fixture/index.html".into()),
            &mut |url| {
                assert_eq!(url, "file:///fixture/initial.js");
                sleep(Duration::from_millis(400));
                Some(b"document.body.setAttribute('data-initial','done')".to_vec())
            },
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let mut fetched = 0;
    let errors=client.evaluate_with_resources("budgetEnqueue('one.js',()=>{budgetCount++;});Promise.resolve().then(()=>budgetEnqueue('two.js',()=>{budgetCount++;}));".into(), &mut |_| {
        fetched+=1;sleep(Duration::from_millis(400));
        Some(b"budgetCount++;Promise.resolve().then(()=>budgetCount++);".to_vec())
    }).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(fetched, 2);
    assert!(client.evaluate("if(budgetCount!==6) throw Error('delayed source/load/microtasks');setTimeout(()=>budgetEnqueue('timer.js'),10);".into()).unwrap().is_empty());
    let errors = client
        .advance_with_resources(10., None, &mut |_| {
            sleep(Duration::from_millis(400));
            Some(
                b"budgetCount++;document.getElementById('result').textContent='Budget wait PASS'"
                    .to_vec(),
            )
        })
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("Budget wait PASS")
    );

    let errors=client.evaluate_with_resources("const until=Date.now()+180;while(Date.now()<until){};budgetEnqueue('cumulative.js');".into(), &mut |_| {
        sleep(Duration::from_millis(400));
        Some(b"document.body.setAttribute('data-cumulative','started');const sourceUntil=Date.now()+180;while(Date.now()<sourceUntil){};document.body.setAttribute('data-cumulative','wrong');".to_vec())
    }).unwrap();
    assert!(
        errors.iter().any(|error| error.contains("budget")),
        "{errors:?}"
    );
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("data-cumulative=\"started\"")
    );
    assert!(client.evaluate("if(budgetCount!==7 || document.currentScript!==null) throw Error('budget recovery/currentScript');".into()).unwrap().is_empty());

    for (src, handler) in [
        ("microtask.js", "null"),
        ("load-handler.js", "()=>{while(true){}}"),
    ] {
        let errors = client
            .evaluate_with_resources(format!("budgetEnqueue('{src}',{handler});"), &mut |_| {
                sleep(Duration::from_millis(400));
                Some(if src == "microtask.js" {
                    b"Promise.resolve().then(()=>{while(true){}});".to_vec()
                } else {
                    Vec::new()
                })
            })
            .unwrap();
        assert!(
            errors.iter().any(|error| error.contains("budget")),
            "{src}: {errors:?}"
        );
        assert!(client.evaluate("if(document.currentScript!==null) throw Error('expired callback context');budgetCount++;".into()).unwrap().is_empty());
    }
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
    assert!(client.open(br#"<body><script>let budgetCount=0;document.body.textContent='fresh budget PASS'</script>"#.to_vec(),1000).unwrap().is_empty());
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("fresh budget PASS")
    );
}

#[test]
fn ordered_external_requests_follow_retained_turns_and_recover_on_reopen() {
    use aero::script::process::ClickTarget;
    let mut client =
        ScriptClient::spawn_with_env(Path::new(env!("CARGO_BIN_EXE_aero")), GC_STRESS).unwrap();
    let pid = client.process_id();
    let mut urls = Vec::new();
    let errors = client.open_with_resources(
        br#"<!doctype html><button id=button>loading</button><script>
          let retainedOrdered = 1;
          function enqueue(src) {
            const script=document.createElement('script');script.async=false;script.src=src;
            script.addEventListener('error',()=>document.body.setAttribute('data-error-event','yes'));
            script.addEventListener('load',()=>{
              if(document.currentScript!==null) throw Error('load currentScript');
              document.body.setAttribute('data-count',retainedOrdered);
            });
            document.body.appendChild(script);
          }
          document.getElementById('button').addEventListener('click',()=>enqueue('click.js'));
        </script>"#.to_vec(), 2000, Some("file:///fixture/index.html".into()),
        &mut |url| panic!("unexpected initial request: {url}")).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let mut fetch = |url: &str| {
        urls.push(url.to_owned());
        Some(match url {
            "file:///fixture/eval.js" => br#"
              if(retainedOrdered!==1 || document.currentScript.getAttribute('src')!=='eval.js') throw Error('evaluate resource');
              retainedOrdered++; Promise.resolve().then(()=>{retainedOrdered++;});
              enqueue('nested.js');
            "#.to_vec(),
            "file:///fixture/nested.js" => b"if(retainedOrdered!==3) throw Error('external microtask checkpoint'); retainedOrdered++;".to_vec(),
            "file:///fixture/timer.js" => b"if(retainedOrdered!==4 || innerWidth!==640) throw Error('timer resource/viewport');retainedOrdered++;".to_vec(),
            "file:///fixture/click.js" => b"if(retainedOrdered!==5) throw Error('click resource'); retainedOrdered++;document.getElementById('button').textContent='Ordered retained PASS';".to_vec(),
            _ => panic!("unexpected resource: {url}"),
        })
    };
    assert!(client.evaluate_with_resources("enqueue('eval.js');if(retainedOrdered!==1) throw Error('external insertion blocked');".into(), &mut fetch).unwrap().is_empty());
    assert!(client.advance(0.).unwrap().is_empty()); // Includes a forced full GC turn.
    assert!(client.evaluate("setTimeout(()=>enqueue('timer.js'),10); setTimeout(()=>{if(retainedOrdered!==5) throw Error('source did not run before next timer');},10);".into()).unwrap().is_empty());
    assert!(
        client
            .advance_with_resources(
                10.,
                Some(aero::script::ScriptViewport {
                    width: 640,
                    height: 200,
                    scroll_y: 0.
                }),
                &mut fetch
            )
            .unwrap()
            .is_empty()
    );
    assert!(
        client
            .click_with_resources(ClickTarget::ElementId("button".into()), 1., 1., &mut fetch)
            .unwrap()
            .0
            .is_empty()
    );
    assert_eq!(
        urls,
        [
            "file:///fixture/eval.js",
            "file:///fixture/nested.js",
            "file:///fixture/timer.js",
            "file:///fixture/click.js"
        ]
    );
    let mut frame_request = request();
    frame_request.width = 640;
    let frame = client.render(&frame_request).unwrap();
    assert!(frame.dom.contains("Ordered retained PASS"));
    assert!(frame.dom.contains("data-count=\"6\""));
    // A turn without a fetch callback explicitly refuses the resource; the IPC
    // response is still supplied, so the renderer cannot be stranded waiting.
    let errors = client.evaluate("enqueue('refused.js')".into()).unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("resource unavailable"));
    assert!(
        client
            .render(&frame_request)
            .unwrap()
            .dom
            .contains("data-error-event=\"yes\"")
    );
    // An oversized script fails to load like a network error; the page goes on.
    let errors = client
        .evaluate_with_resources("enqueue('oversize.js')".into(), &mut |_| {
            Some(vec![b'x'; aero::parser::MAX_SCRIPT_BYTES + 1])
        })
        .unwrap();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("resource unavailable") || e.contains("exceeds byte limit")),
        "{errors:?}"
    );
    // A new document reuses the renderer process.
    client.close().unwrap();
    assert!(client.open(br#"<body><script>let retainedOrdered='fresh';document.body.textContent=retainedOrdered</script>"#.to_vec(),1000).unwrap().is_empty());
    assert_eq!(client.process_id(), pid);
    assert!(client.render(&request()).unwrap().dom.contains("fresh"));
}

#[test]
fn shadow_wrappers_and_manual_assignment_survive_gc_turns_and_reset_on_navigation() {
    let mut client =
        ScriptClient::spawn_with_env(Path::new(env!("CARGO_BIN_EXE_aero")), GC_STRESS).unwrap();
    let pid = client.process_id();
    let mut frame_request = request();
    let errors=client.open(br#"<!doctype html><div id=host><b id=light>light</b></div><p id=result>before</p><script>
        globalThis.host=document.getElementById('host');
        globalThis.root=host.attachShadow({mode:'closed',slotAssignment:'manual',clonable:true});
        root.innerHTML='<slot><i>fallback</i></slot>';
        globalThis.slot=root.firstChild; globalThis.light=document.getElementById('light');
        slot.assign(light); globalThis.initial=slot.assignedNodes();
        globalThis.records=0;
        globalThis.observer=new MutationObserver(entries=>{records+=entries.length;});
        observer.observe(root,{childList:true,subtree:true});
        document.getElementById('result').textContent='shadow initial PASS';
        </script>"#.to_vec(),2000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let initial = client.render(&frame_request).unwrap();
    assert!(initial.dom.contains("shadow initial PASS"));
    assert!(initial.dom.contains("#shadow-root (closed)"));
    assert!(client.evaluate(r#"
        if(host.shadowRoot!==null || root.host!==host || !(root instanceof ShadowRoot) ||
            slot.assignedNodes()[0]!==light || light.assignedSlot!==null || !root.isConnected)
            throw Error('root/assignment after GC');
        root.appendChild(document.createElement('span'));
        if(document.querySelector('slot')!==null || root.querySelector('slot')!==slot)
            throw Error('query boundary');
        host.remove();
        if(root.isConnected || slot.getRootNode({composed:true})!==host || slot.assignedNodes()[0]!==light)
            throw Error('detached root state');
        globalThis.later=document.createTextNode('later'); slot.assign(later);
        if(slot.assignedNodes().length || initial[0]!==light) throw Error('manual snapshot/future');
        document.getElementById('result').textContent='shadow detached PASS';
    "#.into()).unwrap().is_empty());
    assert!(client.advance(10.).unwrap().is_empty());
    assert!(client.evaluate(r#"
        if(records!==1) throw Error('root observer retained '+records);
        host.appendChild(later); document.body.appendChild(host);
        if(!root.isConnected || root.getRootNode({composed:true})!==document || slot.assignedNodes()[0]!==later)
            throw Error('reconnected assignment');
        const clone=host.cloneNode(false);
        try {clone.attachShadow({mode:'closed'}); throw Error('clone lost root');}
        catch(error) {if(error.name!=='NotSupportedError') throw error;}
        requestAnimationFrame(()=>{
            if(innerWidth!==640 || slot.assignedNodes()[0]!==later || root.host!==host) throw Error('rAF retained root');
            document.getElementById('result').textContent='shadow retained PASS';
        });
    "#.into()).unwrap().is_empty());
    frame_request.width = 640;
    assert!(
        client
            .advance_with_viewport(
                20.,
                Some(aero::script::ScriptViewport {
                    width: 640,
                    height: 200,
                    scroll_y: 0.
                })
            )
            .unwrap()
            .is_empty()
    );
    let final_frame = client.render(&frame_request).unwrap();
    assert!(final_frame.dom.contains("shadow retained PASS"));
    assert!(final_frame.dom.contains("later"));
    assert!(client.evaluate(r#"
        const container=document.createElement('div');
        container.appendChild(root);
        if(root.childNodes.length || root.host!==host || slot.parentNode!==container || slot.assignedNodes().length)
            throw Error('fragment move root retained');
        try {root.cloneNode();throw Error('cloned root');}
        catch(error) {if(!(error instanceof DOMException) || error.name!=='NotSupportedError') throw error;}
        document.getElementById('result').textContent='shadow moved PASS';
    "#.into()).unwrap().is_empty());
    assert!(
        client
            .render(&frame_request)
            .unwrap()
            .dom
            .contains("shadow moved PASS")
    );
    client.close().unwrap();
    let errors=client.open(br#"<p>shadow fresh PASS</p><script>
        if(typeof root!=='undefined' || typeof slot!=='undefined') throw Error('stale shadow realm');
        const freshHost=document.createElement('div'), freshRoot=freshHost.attachShadow({mode:'open'});
        if(freshHost.shadowRoot!==freshRoot || freshRoot.isConnected || freshRoot.getRootNode()!==freshRoot) throw Error('fresh root');
        </script>"#.to_vec(),2000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        client
            .render(&frame_request)
            .unwrap()
            .dom
            .contains("shadow fresh PASS")
    );
    assert_eq!(client.process_id(), pid);
}

#[test]
fn shadow_events_and_slot_notifications_survive_gc_and_reentrant_turns() {
    let mut client =
        ScriptClient::spawn_with_env(Path::new(env!("CARGO_BIN_EXE_aero")), GC_STRESS).unwrap();
    let pid = client.process_id();
    let frame = request();
    let errors=client.open(br#"<!doctype html><div id=host><b id=light></b></div><p id=result>before</p><script>
        globalThis.host=document.getElementById('host'); globalThis.light=document.getElementById('light');
        globalThis.root=host.attachShadow({mode:'closed'}); root.innerHTML='<slot></slot><i></i>';
        globalThis.slot=root.firstChild; globalThis.target=root.lastChild;
        globalThis.notifications=0; globalThis.saved=null; globalThis.trace=[];
        slot.addEventListener('slotchange', event=>{
            if(!event.isTrusted || event.composed || event.target!==slot || event.composedPath()[1]!==root)
                throw Error('slot retained flags/path');
            notifications++; saved=event;
        });
        target.addEventListener('probe', event=>{
            if(event.target!==target || event.composedPath()[0]!==target) throw Error('inside target');
            trace.push('inside');
        });
        host.addEventListener('probe', event=>{
            if(event.target!==host || event.eventPhase!==2 || event.composedPath()[0]!==host)
                throw Error('closed retarget after GC');
            trace.push('host'); event.preventDefault();
        });
        document.getElementById('result').textContent='events initial PASS';
        </script>"#.to_vec(),2000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(client.evaluate(r#"
        if(notifications!==1 || saved.target!==null || !saved.isTrusted) throw Error('initial checkpoint');
        const probe=new Event('probe',{composed:true,cancelable:true});
        if(target.dispatchEvent(probe) || trace.join(',')!=='inside,host' || probe.target!==host)
            throw Error('nonbubbling composed retained dispatch');
        light.slot='missing'; light.slot='';
        if(notifications!==1) throw Error('synchronous slot event');
        document.getElementById('result').textContent='events queued PASS';
    "#.into()).unwrap().is_empty());
    assert!(client.advance(10.).unwrap().is_empty());
    assert!(client.evaluate(r#"
        if(notifications!==2 || saved.target!==null) throw Error('coalesced retained notification');
        root.addEventListener('probe', event=>{
            if(event.target!==target) throw Error('frozen internal target');
            host.remove(); target.remove();
        },{capture:true,once:true});
        trace.length=0;
        target.dispatchEvent(new Event('probe',{bubbles:true,composed:true}));
        if(trace.join(',')!=='inside,host') throw Error('path changed during detach');
        const standalone=new EventTarget();
        standalone.dispatchEvent(saved); if(saved.isTrusted) throw Error('redispatch stayed trusted');
        document.getElementById('result').textContent='events retained PASS';
    "#.into()).unwrap().is_empty());
    assert!(
        client
            .render(&frame)
            .unwrap()
            .dom
            .contains("events retained PASS")
    );
    client.close().unwrap();
    let errors=client.open(br#"<p>events fresh PASS</p><script>
        if(typeof notifications!=='undefined' || typeof saved!=='undefined') throw Error('stale signals/event realm');
        </script>"#.to_vec(),2000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        client
            .render(&frame)
            .unwrap()
            .dom
            .contains("events fresh PASS")
    );
    assert_eq!(client.process_id(), pid);
}

#[test]
fn retained_process_mutations_resources_timeout_and_navigation() {
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    assert!(client.render(&request()).is_err());
    assert!(
        client
            .open(b"<script src='missing.js'></script>".to_vec(), 1000)
            .is_err()
    );
    let errors = client
        .open(
            br#"<link rel="stylesheet" href="site.css"><button id="count">0</button>
        <script>const button = document.getElementById('count'); let n = 0;
        button.addEventListener('click', () => button.textContent = ++n);</script>"#
                .to_vec(),
            150,
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let revision = client.revision();
    assert!(
        client
            .evaluate("button.textContent;".into())
            .unwrap()
            .is_empty()
    );
    assert_eq!(client.revision(), revision);
    assert!(client.advance(0.).unwrap().is_empty());
    assert_eq!(client.revision(), revision);
    let mut request = request();
    let first = client
        .render_with_resources(&mut request, &mut |url| {
            assert!(url.ends_with("site.css"));
            Some(b"button { color: red; }".to_vec())
        })
        .unwrap();
    assert!(client.open(b"<p>bad duplicate</p>".to_vec(), 150).is_err());
    assert!(
        client
            .evaluate("button.dispatchEvent(new Event('click'))".into())
            .unwrap()
            .is_empty()
    );
    assert!(client.revision() > revision);
    let second = client.render(&request).unwrap();
    assert_ne!(first.png, second.png);
    assert!(second.dom.contains('1'));
    assert!(
        client
            .evaluate("while (true) {}".into())
            .unwrap()
            .iter()
            .any(|e| e.contains("budget"))
    );
    assert!(
        client
            .evaluate(
                "button.dispatchEvent(new Event('click')); if(n!==2) throw Error('lost realm');"
                    .into()
            )
            .unwrap()
            .is_empty()
    );
    request.width = 0;
    assert!(client.render(&request).is_err());
    request.width = 640;
    assert!(client.render(&request).is_ok());
    let click = client
        .click(
            aero::script::process::ClickTarget::ElementId("count".into()),
            30.,
            30.,
        )
        .unwrap();
    assert!(click.0.is_empty());
    assert!(!click.1);
    assert!(client.evaluate("if(n!==3) throw Error('native click missing'); const link=document.createElement('a'); link.id='link'; link.setAttribute('href','next.html'); document.body.appendChild(link);".into()).unwrap().is_empty());
    let click = client
        .click(
            aero::script::process::ClickTarget::ElementId("link".into()),
            1.,
            1.,
        )
        .unwrap();
    assert_eq!(click.2.as_deref(), Some("next.html"));
    assert!(client.evaluate("document.getElementById('link').addEventListener('click', e => e.preventDefault()); setTimeout(() => button.textContent='timer fired', 20);".into()).unwrap().is_empty());
    let click = client
        .click(
            aero::script::process::ClickTarget::ElementId("link".into()),
            1.,
            1.,
        )
        .unwrap();
    assert!(click.1);
    assert!(click.2.is_none());
    assert!(client.advance(10.).unwrap().is_empty());
    assert!(!client.render(&request).unwrap().dom.contains("timer fired"));
    assert!(client.advance(20.).unwrap().is_empty());
    assert!(client.render(&request).unwrap().dom.contains("timer fired"));
    assert!(
        client
            .click(
                aero::script::process::ClickTarget::ElementId("missing".into()),
                0.,
                0.
            )
            .is_err()
    );
    assert!(client.evaluate("const order=[]; setTimeout(() => { order.push('task1'); Promise.resolve().then(() => { order.push('micro1'); return Promise.resolve(); }).then(() => order.push('micro2')); }, 10); setTimeout(() => order.push('task2'), 10);".into()).unwrap().is_empty());
    assert!(client.advance(30.).unwrap().is_empty());
    assert!(
        client
            .evaluate(
                "if(order.join(',') !== 'task1,micro1,micro2,task2') throw Error(order.join(','));"
                    .into()
            )
            .unwrap()
            .is_empty()
    );
    assert!(client.evaluate("const animation=[]; requestAnimationFrame(t => { animation.push('one'); queueMicrotask(() => animation.push('micro')); cancelAnimationFrame(cancelledFrame); requestAnimationFrame(() => animation.push('next')); }); const cancelledFrame=requestAnimationFrame(() => animation.push('cancelled')); requestAnimationFrame(t => animation.push('two'));".into()).unwrap().is_empty());
    assert!(client.advance(34.).unwrap().is_empty());
    assert!(
        client
            .evaluate(
                "if(animation.join(',')!=='one,micro,two') throw Error(animation.join(','));"
                    .into()
            )
            .unwrap()
            .is_empty()
    );
    assert!(client.advance(51.).unwrap().is_empty());
    assert!(
        client
            .evaluate(
                "if(animation.join(',')!=='one,micro,two,next') throw Error(animation.join(','));"
                    .into()
            )
            .unwrap()
            .is_empty()
    );
    client.close().unwrap();
    assert!(client.open(b"<p>new</p><script>if(typeof button !== 'undefined') throw Error('realm leak')</script>".to_vec(), 150).unwrap().is_empty());
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
    client.terminate().unwrap();
    assert!(client.open(Vec::new(), 150).is_err());
}

#[test]
fn painted_targets_dispatch_to_elements_and_reject_stale_documents() {
    use aero::script::process::ClickTarget;
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let html = br#"<style>
      body { margin: 0; height: 800px; }
      button { position: absolute; left: 20px; top: 20px; width: 80px; height: 50px; }
      #cover { position: absolute; left: 20px; top: 20px; width: 80px; height: 50px;
               z-index: 10; pointer-events: none; }
      #fixed { position: fixed; left: 120px; top: 20px; width: 80px; height: 50px; }
      #link { position: absolute; left: 20px; top: 100px; width: 80px; height: 40px;
              transform: translateX(100px); display: block; }
    </style><button id='count'><span id='label'>Click</span></button><div id='cover'></div>
    <button id='fixed'>Fixed</button><a id='link' href='next.html'>Next</a>
    <script>
      let count = 0, fixed = 0, blank = 0;
      document.getElementById('count').addEventListener('click', e => {
        if(e.target.nodeType !== 1) throw Error('text event target');
        if(e.clientX !== 30 || e.clientY !== 30) throw Error('coordinates');
        count++;
        document.getElementById('label').textContent = 'Count ' + count;
      });
      document.getElementById('fixed').addEventListener('click', () => fixed++);
      document.body.addEventListener('click', e => { if(e.target===document.body) blank++; });
    </script>"#;
    assert!(client.open(html.to_vec(), 1000).unwrap().is_empty());
    let mut request = request();
    let frame = client.render(&request).unwrap();
    let hit = frame
        .display_list
        .node_at(30., 30., 0., &Default::default(), 200.)
        .unwrap();
    assert!(
        client
            .click(ClickTarget::Node(hit), 30., 30.)
            .unwrap()
            .0
            .is_empty()
    );
    assert!(
        client
            .evaluate("if(count!==1) throw Error('button not activated through overlay');".into())
            .unwrap()
            .is_empty()
    );
    // Reuse the painted target after the listener replaced its text child.
    assert!(
        client
            .click(ClickTarget::Node(hit), 30., 30.)
            .unwrap()
            .0
            .is_empty()
    );
    assert!(
        client
            .evaluate("if(count!==2) throw Error('painted text target became stale');".into())
            .unwrap()
            .is_empty()
    );
    let link = frame
        .display_list
        .node_at(130., 110., 0., &Default::default(), 200.)
        .unwrap();
    assert_eq!(
        client
            .click(ClickTarget::Node(link), 130., 110.)
            .unwrap()
            .2
            .as_deref(),
        Some("next.html")
    );
    assert!(client.evaluate("document.getElementById('link').addEventListener('click', e => e.preventDefault());".into()).unwrap().is_empty());
    let cancelled = client.click(ClickTarget::Node(link), 130., 110.).unwrap();
    assert!(cancelled.1);
    assert!(cancelled.2.is_none());
    request.scroll_y = 200.;
    let scrolled = client.render(&request).unwrap();
    let fixed = scrolled
        .display_list
        .node_at(130., 30., 200., &Default::default(), 200.)
        .unwrap();
    assert!(
        client
            .click(ClickTarget::Node(fixed), 130., 30.)
            .unwrap()
            .0
            .is_empty()
    );
    assert!(
        client
            .click(ClickTarget::Body, 300., 180.)
            .unwrap()
            .0
            .is_empty()
    );
    assert!(client.evaluate("if(fixed!==1 || blank!==1) throw Error('fixed or body activation'); document.getElementById('count').remove();".into()).unwrap().is_empty());
    assert!(client.click(ClickTarget::Node(hit), 30., 30.).is_err());
    client.close().unwrap();
    assert!(client.open(html.to_vec(), 1000).unwrap().is_empty());
    assert!(client.click(ClickTarget::Node(fixed), 130., 30.).is_err());
    assert!(
        client
            .evaluate(
                "if(count || fixed || blank) throw Error('stale input crossed navigation');".into()
            )
            .unwrap()
            .is_empty()
    );
}

#[test]
fn external_scripts_pause_parser_and_defer_until_interactive() {
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let html = br#"<base href='assets/'><p id='result'></p><script>
      const order = [];
      document.addEventListener('readystatechange', () => order.push(document.readyState));
      document.addEventListener('load', e => { if(e.target.tagName==='SCRIPT') {
        if(document.currentScript !== null) throw Error('currentScript leaked to load');
        order.push('loaded:'+e.target.id);
      }}, true);
      document.addEventListener('error', e => order.push('error:'+e.target.id), true);
      document.addEventListener('DOMContentLoaded', () => order.push('dcl'));
      window.addEventListener('load', () => {
        order.push('window-load'); document.getElementById('result').textContent=order.join(',');
      });
    </script><script id='block' src='blocking.js'>throw Error('ignored inline body')</script>
    <script id='d1' defer src='defer-one.js'></script>
    <script id='missing' src='missing.js'></script>
    <script id='d2' defer src='defer-two.js'></script>
    <script nomodule src='inert.js'></script><script type='application/json' src='data.json'></script>
    <template><script src='template.js'></script></template>
    <p id='later'>later</p><script>
      order.push('inline-after'); document.getElementById('d1').setAttribute('src','changed.js');
    </script>"#;
    let mut fetched = Vec::new();
    let errors = client.open_with_resources(html.to_vec(), 2000, Some("file:///fixture/index.html".into()), &mut |url| {
        fetched.push(url.to_owned());
        let source = match url {
            "file:///fixture/assets/blocking.js" => "if(document.currentScript.id!=='block' || document.getElementById('later')) throw Error('parser ordering'); order.push('blocking:'+document.readyState); Promise.resolve().then(()=>order.push('micro'));",
            "file:///fixture/assets/defer-one.js" => "if(document.currentScript.id!=='d1' || !document.getElementById('later')) throw Error('defer ordering'); order.push('defer1:'+document.readyState); Promise.resolve().then(()=>order.push('defer-micro')); document.getElementById('result').addEventListener('click', ()=>document.getElementById('result').textContent='external listener survived');",
            "file:///fixture/assets/defer-two.js" => "order.push('defer2:'+document.readyState);",
            "file:///fixture/assets/missing.js" => return None,
            _ => panic!("unexpected resource {url}"),
        };
        Some(source.as_bytes().to_vec())
    }).unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("script resource unavailable"));
    assert_eq!(fetched.len(), 4);
    let mut request = request();
    request.url = Some("file:///fixture/index.html".into());
    let frame = client.render(&request).unwrap();
    let expected = "blocking:loading,micro,loaded:block,error:missing,inline-after,interactive,defer1:interactive,defer-micro,loaded:d1,defer2:interactive,loaded:d2,dcl,complete,window-load";
    assert!(frame.dom.contains(expected), "{}", frame.dom);
    assert!(
        client
            .click(
                aero::script::process::ClickTarget::ElementId("result".into()),
                20.,
                20.
            )
            .unwrap()
            .0
            .is_empty()
    );
    assert!(
        client
            .render(&request)
            .unwrap()
            .dom
            .contains("external listener survived")
    );
    client.close().unwrap();
    assert!(
        client
            .open_with_resources(
                b"<script async src='a.js'></script>".to_vec(),
                1000,
                request.url.clone(),
                &mut |_| panic!("unsupported mode fetched bytes")
            )
            .is_err()
    );
    // Failed opens do not desynchronize or poison the process.
    assert!(
        client
            .open_with_resources(
                b"<script src='ok.js'></script>".to_vec(),
                1000,
                request.url.clone(),
                &mut |_| Some(b"document.documentElement.id='recovered'".to_vec())
            )
            .unwrap()
            .is_empty()
    );
    assert!(client.render(&request).unwrap().dom.contains("recovered"));
    client.close().unwrap();
    // Integrity metadata is verified: a mismatch is a network error (the
    // element's error event), not a failed open.
    let errors = client
        .open_with_resources(
            b"<script src='a.js' integrity='sha256-test'></script>".to_vec(),
            1000,
            request.url.clone(),
            &mut |_| Some(b"document.documentElement.id='tampered'".to_vec()),
        )
        .unwrap();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("integrity check failed")),
        "{errors:?}"
    );
    assert!(!client.render(&request).unwrap().dom.contains("tampered"));
}

#[test]
fn external_script_resource_size_is_bounded_and_process_recovers() {
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let html = b"<script src='large.js'></script>".to_vec();
    let errors = client
        .open_with_resources(
            html,
            1000,
            Some("file:///fixture/index.html".into()),
            &mut |_| Some(vec![b' '; aero::parser::MAX_SCRIPT_BYTES + 1]),
        )
        .unwrap();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("resource unavailable") || e.contains("exceeds byte limit")),
        "{errors:?}"
    );
    client.close().unwrap();
    assert!(
        client
            .open(b"<p>recovered after resource limit</p>".to_vec(), 1000)
            .unwrap()
            .is_empty()
    );
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("recovered after resource limit")
    );
    client.close().unwrap();
    // Six scripts of 24 MiB pass the 128 MiB total: the last fails to load.
    let html = "<script src='large.js'></script>".repeat(6).into_bytes();
    let source = vec![b' '; aero::parser::MAX_SCRIPT_BYTES];
    let errors = client
        .open_with_resources(
            html,
            20000,
            Some("file:///fixture/index.html".into()),
            &mut |_| Some(source.clone()),
        )
        .unwrap();
    assert!(
        errors.iter().any(|e| e.contains("cumulative byte limit")),
        "{errors:?}"
    );
    client.close().unwrap();
    let html = "<script src='empty.js'></script>".repeat(4097).into_bytes();
    let mut fetched = 0;
    let errors = client
        .open_with_resources(
            html,
            20000,
            Some("file:///fixture/index.html".into()),
            &mut |_| {
                fetched += 1;
                Some(Vec::new())
            },
        )
        .unwrap();
    assert_eq!(fetched, 4096);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("script count exceeds limit")),
        "{errors:?}"
    );
    client.close().unwrap();
    assert!(
        client
            .open(b"<p>recovered again</p>".to_vec(), 1000)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn resource_reply_must_match_open_identity_and_requested_url() {
    use aero::script::process::{Command, Reply, Request, Response};
    use std::{
        io::BufReader,
        process::{Command as Process, Stdio},
    };
    struct Owned(std::process::Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut owned = Owned(
        Process::new(env!("CARGO_BIN_EXE_aero"))
            .arg("script-renderer")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut input = owned.0.stdin.take().unwrap();
    let mut output = BufReader::new(owned.0.stdout.take().unwrap());
    for (id, bad_id, wrong_url) in [(1, 1, true), (2, 99, false)] {
        protocol::write_message(
            &mut input,
            &Request {
                version: protocol::VERSION,
                request_id: id,
                command: Command::Open {
                    html: b"<script src='a.js'></script>".to_vec(),
                    budget_ms: 1000,
                    url: Some("file:///fixture/index.html".into()),
                    resource_loading: true,
                    view: None,
                },
            },
        )
        .unwrap();
        let reply: Response = protocol::read_message(&mut output).unwrap();
        assert!(matches!(reply.result, Ok(Reply::ResourceNeeded { .. })));
        protocol::write_message(
            &mut input,
            &Request {
                version: protocol::VERSION,
                request_id: bad_id,
                command: Command::SupplyResource(protocol::Resource {
                    url: if wrong_url {
                        "file:///fixture/b.js"
                    } else {
                        "file:///fixture/a.js"
                    }
                    .into(),
                    bytes: Some(b"throw Error('must not execute mismatched bytes')".to_vec()),
                }),
            },
        )
        .unwrap();
        let reply: Response = protocol::read_message(&mut output).unwrap();
        assert_eq!(reply.request_id, id);
        let error = reply.result.err().unwrap();
        assert!(
            error.contains(if wrong_url {
                "URL mismatch"
            } else {
                "identity"
            }),
            "{error}"
        );
    }
    protocol::write_message(
        &mut input,
        &Request {
            version: protocol::VERSION,
            request_id: 3,
            command: Command::Open {
                html: b"<p>valid after rejection</p>".to_vec(),
                budget_ms: 1000,
                url: None,
                resource_loading: false,
                view: None,
            },
        },
    )
    .unwrap();
    let reply: Response = protocol::read_message(&mut output).unwrap();
    assert!(matches!(reply.result, Ok(Reply::Ready {errors, ..}) if errors.is_empty()));
    protocol::write_message(
        &mut input,
        &Request {
            version: protocol::VERSION,
            request_id: 9,
            command: Command::Close,
        },
    )
    .unwrap();
    let reply: Response = protocol::read_message(&mut output).unwrap();
    assert!(matches!(reply.result, Ok(Reply::Closed)));
    for (open_id, wrong_url) in [(10, false), (20, true)] {
        protocol::write_message(
            &mut input,
            &Request {
                version: protocol::VERSION,
                request_id: open_id,
                command: Command::Open {
                    html: b"<body></body>".to_vec(),
                    budget_ms: 1000,
                    url: Some("file:///fixture/index.html".into()),
                    resource_loading: true,
                    view: None,
                },
            },
        )
        .unwrap();
        let reply: Response = protocol::read_message(&mut output).unwrap();
        assert!(matches!(reply.result, Ok(Reply::Ready { .. })));
        let turn_id = open_id + 1;
        protocol::write_message(&mut input,&Request {version:protocol::VERSION,request_id:turn_id,
            command:Command::Evaluate {source:"const script=document.createElement('script');script.async=false;script.src='later.js';document.body.appendChild(script)".into()}}).unwrap();
        let reply: Response = protocol::read_message(&mut output).unwrap();
        assert_eq!(reply.request_id, turn_id);
        assert!(matches!(reply.result, Ok(Reply::ResourceNeeded { .. })));
        protocol::write_message(
            &mut input,
            &Request {
                version: protocol::VERSION,
                request_id: if wrong_url { turn_id } else { open_id },
                command: Command::SupplyResource(protocol::Resource {
                    url: if wrong_url {
                        "file:///fixture/wrong.js"
                    } else {
                        "file:///fixture/later.js"
                    }
                    .into(),
                    bytes: Some(
                        b"throw Error('must not execute mismatched dynamic bytes')".to_vec(),
                    ),
                }),
            },
        )
        .unwrap();
        let reply: Response = protocol::read_message(&mut output).unwrap();
        assert_eq!(reply.request_id, turn_id);
        let error = reply.result.err().unwrap();
        assert!(
            error.contains(if wrong_url {
                "URL mismatch"
            } else {
                "identity"
            }),
            "{error}"
        );
    }
    protocol::write_message(
        &mut input,
        &Request {
            version: protocol::VERSION,
            request_id: 30,
            command: Command::Open {
                html: b"<p>dynamic protocol recovery</p>".to_vec(),
                budget_ms: 1000,
                url: None,
                resource_loading: false,
                view: None,
            },
        },
    )
    .unwrap();
    let reply: Response = protocol::read_message(&mut output).unwrap();
    assert!(matches!(reply.result,Ok(Reply::Ready {errors,..}) if errors.is_empty()));
}

#[test]
fn local_external_fixture_preserves_state_on_resize_and_resets_on_reopen() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/script")
        .canonicalize()
        .unwrap();
    let url = aero::subresource::file_url(&root.join("external.html"));
    let html = include_bytes!("../../../fixtures/script/external.html").to_vec();
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let mut fetch = |url: &str| aero::subresource::fetch_local(&root, url);
    let mut request = request();
    request.url = url.clone();
    let errors = client
        .open_with_resources(html.clone(), 2000, url.clone(), &mut fetch)
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let first = client.render(&request).unwrap();
    assert!(
        first
            .dom
            .contains("PASS: blocking, micro, deferred, DOMContentLoaded, load")
    );
    assert!(first.dom.contains("Count: 0"));
    for _ in 0..3 {
        assert!(
            client
                .click(
                    aero::script::process::ClickTarget::ElementId("count".into()),
                    50.,
                    50.
                )
                .unwrap()
                .0
                .is_empty()
        );
    }
    request.width = 640;
    assert!(client.render(&request).unwrap().dom.contains("Count: 3"));
    client.close().unwrap();
    assert!(
        client
            .open_with_resources(html, 2000, url, &mut fetch)
            .unwrap()
            .is_empty()
    );
    let reopened = client.render(&request).unwrap();
    assert!(reopened.dom.contains("Count: 0"));
    assert!(
        reopened
            .dom
            .contains("PASS: blocking, micro, deferred, DOMContentLoaded, load")
    );
    assert_eq!(client.process_id(), pid);
}

#[test]
fn supplied_view_is_available_during_parsing_and_updates_atomically_after_frames() {
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let mut frame_request = request();
    let mut supplied = Vec::new();
    let errors = client
        .open_with_resources_in_view(
            br#"<!doctype html><link rel=stylesheet href=view.css><p id=result>before</p><script>
        if(innerWidth!==320 || innerHeight!==200 || scrollY!==0) throw Error('parser view');
        globalThis.retainedWidth=()=>innerWidth;
        document.getElementById('result').textContent='initial view PASS';
        </script>"#
                .to_vec(),
            2000,
            aero::script::ScriptView {
                width: 320,
                height: 200,
                url: frame_request.url.clone(),
                ..Default::default()
            },
            &mut |url| {
                supplied.push(url.to_owned());
                Some(b"p {color:red}".to_vec())
            },
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(supplied, ["file:///fixture/view.css"]);
    // The renderer retains approved CSS even when a frame resends no bytes.
    let initial = client.render(&frame_request).unwrap();
    assert!(initial.dom.contains("initial view PASS"));
    assert!(
        initial.missing_resources.is_empty(),
        "approved stylesheet bytes were lost"
    );
    frame_request.width = 640;
    frame_request.height = 300;
    frame_request.scroll_y = 12.5;
    client.render(&frame_request).unwrap();
    assert!(client.evaluate("if(retainedWidth()!==640 || innerHeight!==300 || scrollY!==12.5 || pageYOffset!==12.5) throw Error('updated view');".into()).unwrap().is_empty());
    assert!(client.evaluate("requestAnimationFrame(()=>{if(innerWidth!==444 || innerHeight!==222 || scrollY!==7) throw Error('rAF saw old viewport'); document.getElementById('result').textContent='animation view PASS';});".into()).unwrap().is_empty());
    assert!(
        client
            .advance_with_viewport(
                20.,
                Some(aero::script::ScriptViewport {
                    width: 444,
                    height: 222,
                    scroll_y: 7.
                })
            )
            .unwrap()
            .is_empty()
    );
    assert!(client.evaluate("if(retainedWidth()!==444 || document.getElementById('result').textContent!=='animation view PASS') throw Error('view/task update');".into()).unwrap().is_empty());
    assert!(
        client
            .advance_with_viewport(
                1.,
                Some(aero::script::ScriptViewport {
                    width: 0,
                    height: 999,
                    scroll_y: 99.
                })
            )
            .is_err()
    );
    // Restore the frame view; rejected requests below must preserve it.
    client.render(&frame_request).unwrap();
    let revision = client.revision();
    frame_request.width = 0;
    assert!(client.render(&frame_request).is_err());
    frame_request.width = 999;
    frame_request.version = 99;
    assert!(client.render(&frame_request).is_err());
    frame_request.version = protocol::VERSION;
    frame_request.url = Some("file:///other/index.html".into());
    assert!(client.render(&frame_request).is_err());
    frame_request.url = Some("file:///fixture/index.html".into());
    frame_request.width = 640;
    frame_request.resources = vec![
        protocol::Resource {
            url: "file:///fixture/duplicate.css".into(),
            bytes: None,
        },
        protocol::Resource {
            url: "file:///fixture/duplicate.css".into(),
            bytes: None,
        },
    ];
    assert!(client.render(&frame_request).is_err());
    assert!(client.evaluate("if(retainedWidth()!==640 || innerHeight!==300 || scrollY!==12.5) throw Error('rejected frame changed view');".into()).unwrap().is_empty());
    assert_eq!(client.revision(), revision);
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
    assert!(client.open(b"<script>if(innerWidth!==800 || innerHeight!==600 || scrollY!==0 || typeof retainedWidth!=='undefined') throw Error('view leaked across navigation');</script>".to_vec(),2000).unwrap().is_empty());
}

#[test]
fn geometry_and_computed_styles_stay_fresh_across_turns_gc_resources_and_navigation() {
    use aero::script::{ScriptView, ScriptViewport};
    let mut client =
        ScriptClient::spawn_with_env(Path::new(env!("CARGO_BIN_EXE_aero")), GC_STRESS).unwrap();
    let pid = client.process_id();
    let mut frame_request = request();
    let errors = client.open_with_resources_in_view(br#"<!doctype html>
      <link rel=stylesheet href=geometry.css><div id=box></div>
      <img id=image src=image.png style='position:absolute;left:150px;top:20px'>
      <script>
      const box=document.getElementById('box'); const saved=box.getClientRects();
      const first=saved[0]; const read=()=>box.getBoundingClientRect();
      const savedStyle=getComputedStyle(box); const imageStyle=getComputedStyle(document.getElementById('image'));
      const initialImage=document.getElementById('image').getBoundingClientRect();
      if(first.width!==40 || first.height!==20 || savedStyle.width!=='40px') throw Error('initial layout');
      </script><style>#box{height:30px}</style><script>
      if(read().height!==30 || first.height!==20 || savedStyle.height!=='30px') throw Error('parser invalidation');
      </script>"#.to_vec(), 2000, ScriptView {
        width:320,height:200,url:frame_request.url.clone(),..Default::default()
    }, &mut |url| {
        assert_eq!(url,"file:///fixture/geometry.css");
        Some(b"body{margin:0} #box{position:absolute;left:10px;top:20px;width:40px;height:20px;background:green} @media(min-width:500px){#box{width:80px}}".to_vec())
    }).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(client.evaluate("box.style.width='120px'; if(read().width!==120 || savedStyle.width!=='120px' || first.width!==40 || saved.item(0)!==first) throw Error('mutation or retained rectangle'); first.x=999; if(read().x!==10) throw Error('rectangle changed DOM');".into()).unwrap().is_empty());
    assert!(client.evaluate("box.style.removeProperty('width'); requestAnimationFrame(()=>{const r=read(); if(r.width!==80 || r.y!==8 || r.height!==30 || savedStyle.width!=='80px' || savedStyle.height!=='30px') throw Error('animation observation'); box.setAttribute('data-geometry',r.width+','+r.y);});".into()).unwrap().is_empty());
    assert!(
        client
            .advance_with_viewport(
                20.,
                Some(ScriptViewport {
                    width: 640,
                    height: 300,
                    scroll_y: 12.
                })
            )
            .unwrap()
            .is_empty()
    );
    frame_request.width = 640;
    frame_request.height = 300;
    frame_request.scroll_y = 12.;
    let first_frame = client
        .render_with_resources(&mut frame_request, &mut |url| {
            assert_eq!(url, "file:///fixture/image.png");
            None
        })
        .unwrap();
    assert!(first_frame.dom.contains("data-geometry=\"80,8\""));
    let image = image::RgbaImage::from_pixel(17, 9, image::Rgba([0, 0, 255, 255]));
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png).unwrap();
    frame_request.resources=vec![
        protocol::Resource {url:"file:///fixture/geometry.css".into(),bytes:Some(b"#box{position:absolute;left:10px;top:20px;width:99px!important;height:45px!important;background:green}".to_vec())},
        protocol::Resource {url:"file:///fixture/image.png".into(),bytes:Some(png.into_inner())},
    ];
    let loaded = client.render(&frame_request).unwrap();
    assert_ne!(loaded.png, first_frame.png);
    assert!(client.evaluate("if(read().width!==99 || read().height!==45 || savedStyle.width!=='99px' || savedStyle.height!=='45px' || saved[0]!==first || first.width!==40 || first.height!==20) throw Error('resource or GC invalidation'); const imageRect=document.getElementById('image').getBoundingClientRect(); if(imageRect.width!==17 || imageRect.height!==9 || imageStyle.width!=='17px' || imageStyle.height!=='9px' || initialImage.width===17) throw Error('intrinsic image invalidation'); const detached=document.createElement('div'); detached.style.width='80px'; if(detached.getClientRects().length) throw Error('detached box'); box.remove(); if(read().width!==0 || box.getClientRects().length || savedStyle.length || savedStyle.width!=='') throw Error('removed box'); document.body.appendChild(box); if(read().width!==99 || savedStyle.width!=='99px') throw Error('reinserted box'); let readonly; try{savedStyle.width='1px';}catch(e){readonly=e;} if(!(readonly instanceof DOMException) || readonly.name!=='NoModificationAllowedError' || readonly.code!==7) throw Error('retained read-only style');".into()).unwrap().is_empty());
    client.close().unwrap();
    assert!(client.open_with_resources_in_view(br#"<!doctype html><div id=box style='width:13px;height:15px'></div><script>if(typeof saved!=='undefined' || typeof savedStyle!=='undefined') throw Error('observation realm leak'); if(document.getElementById('box').getBoundingClientRect().width!==13 || getComputedStyle(document.getElementById('box')).width!=='13px') throw Error('navigation reused observation');</script>"#.to_vec(),2000,ScriptView {
        width:640,height:300,url:frame_request.url.clone(),..Default::default()
    },&mut |_| None).unwrap().is_empty());
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
}

#[test]
fn abort_dependencies_listener_cleanup_and_timeout_tasks_survive_gc_and_navigation() {
    let mut client =
        ScriptClient::spawn_with_env(Path::new(env!("CARGO_BIN_EXE_aero")), GC_STRESS).unwrap();
    let pid = client.process_id();
    let errors = client.open(br#"<!doctype html><body><p id=result>before</p><script>
      globalThis.source = new AbortController(); globalThis.logs = [];
      (() => {
        const inactive = AbortSignal.any([source.signal]); globalThis.inactiveRef = new WeakRef(inactive);
        const active = AbortSignal.any([source.signal]); globalThis.activeRef = new WeakRef(active);
        active.addEventListener('abort', () => logs.push('active'));
        const removed = AbortSignal.any([source.signal]); globalThis.removedRef = new WeakRef(removed);
        const callback = () => logs.push('removed');
        removed.addEventListener('abort', callback); removed.removeEventListener('abort', callback);
        const once = AbortSignal.any([source.signal]); globalThis.onceRef = new WeakRef(once);
        once.addEventListener('abort', () => logs.push('once'), {once:true});
        once.dispatchEvent(new Event('abort'));
        const cancelled = AbortSignal.any([source.signal]); globalThis.cancelledRef = new WeakRef(cancelled);
        globalThis.target = new EventTarget();
        target.addEventListener('ping', () => logs.push('ping'), {signal:cancelled});
        const transient = new AbortController(); globalThis.transientRef = new WeakRef(transient.signal);
        globalThis.orphan = AbortSignal.any([transient.signal]); orphan.onabort = () => logs.push('orphan');
        const timed = AbortSignal.timeout(20); globalThis.timedRef = new WeakRef(timed);
        const timedDependent = AbortSignal.any([timed]); globalThis.timedDependentRef = new WeakRef(timedDependent);
        timedDependent.onabort = () => logs.push('timeout');
      })();
    </script>"#.to_vec(), 3000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let errors = client.evaluate(r#"
      if(inactiveRef.deref() || removedRef.deref() || onceRef.deref() || transientRef.deref())
        throw Error('unused signal edges retained');
      if(!activeRef.deref() || !cancelledRef.deref() || !timedRef.deref() || !timedDependentRef.deref())
        throw Error('active signals lost across GC');
      if(logs.join() !== 'once') throw Error('initial abort listeners');
      source.abort('retained'); target.dispatchEvent(new Event('ping'));
      if(logs.join() !== 'once,active') throw Error('retained cancellation '+logs);
      globalThis.target = null;
    "#.into()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let errors = client
        .evaluate(
            r#"
      if(activeRef.deref() || cancelledRef.deref()) throw Error('aborted dependent retained');
      document.getElementById('result').textContent = 'abort GC PASS';
    "#
            .into(),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(client.advance(10.).unwrap().is_empty());
    let errors = client
        .evaluate("if(logs.includes('timeout')) throw Error('early timeout');".into())
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(client.advance(20.).unwrap().is_empty());
    let errors = client
        .evaluate(
            r#"
      if(logs.join() !== 'once,active,timeout') throw Error('timeout lost across GC '+logs);
      if(timedRef.deref() || timedDependentRef.deref()) throw Error('expired timer retains signal');
      AbortSignal.timeout(100).onabort = () => {throw Error('old navigation timer')};
      document.getElementById('result').textContent = 'abort retained PASS';
    "#
            .into(),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("abort retained PASS")
    );
    client.close().unwrap();
    let errors = client.open(br#"<!doctype html><body><p id=result>fresh</p><script>
      if('source' in globalThis || 'logs' in globalThis || 'inactiveRef' in globalThis) throw Error('abort realm leaked');
      const controller = new AbortController();
      if(controller.signal.aborted || controller.signal.reason !== undefined) throw Error('fresh controller');
      AbortSignal.timeout(1).onabort = () => document.getElementById('result').textContent='abort navigation PASS';
    </script>"#.to_vec(), 2000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(client.advance(150.).unwrap().is_empty());
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("abort navigation PASS")
    );
    assert_eq!(client.process_id(), pid);
}

#[test]
fn dynamic_script_preparation_lexical_state_and_nested_failures_survive_gc_turns() {
    let mut client =
        ScriptClient::spawn_with_env(Path::new(env!("CARGO_BIN_EXE_aero")), GC_STRESS).unwrap();
    let pid = client.process_id();
    let errors=client.open(br#"<!doctype html><body><p id=result>before</p>
      <script id=empty></script><template id=template><script>retainedDynamic += 10</script></template>
      <script id=parser>
        globalThis.executed=document.createElement('script');executed.text='let retainedDynamic=1';document.body.appendChild(executed);
        globalThis.waiting=document.createElement('script');waiting.text='retainedDynamic+=2';
        globalThis.detached=document.createElement('div');globalThis.root=detached.attachShadow({mode:'closed'});
        root.appendChild(waiting);
        document.getElementById('result').textContent='dynamic initial PASS';
      </script>"#.to_vec(),1000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let errors=client.evaluate(r#"
      if(retainedDynamic!==1 || document.currentScript!==null || !(executed instanceof HTMLScriptElement)) throw Error('initial dynamic realm');
      executed.text='throw Error("started script changed")';document.body.appendChild(executed);document.body.appendChild(executed.cloneNode(true));
      if(retainedDynamic!==1) throw Error('started flags lost across GC');
      document.body.appendChild(detached);if(retainedDynamic!==3) throw Error('detached shadow state lost');
      const templateScript=document.getElementById('template').content.firstChild.cloneNode(true);
      document.body.appendChild(templateScript);if(retainedDynamic!==13) throw Error('template clone flags');
      document.getElementById('empty').text='retainedDynamic+=4';if(retainedDynamic!==17) throw Error('empty parser state');
      requestAnimationFrame(()=>{
        const later=document.createElement('script');later.text='retainedDynamic+=5;Promise.resolve().then(()=>document.getElementById("result").textContent="dynamic frame PASS")';
        document.body.appendChild(later);if(retainedDynamic!==22 || document.currentScript!==null) throw Error('frame dynamic execution');
      });
    "#.into()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(client.advance(20.).unwrap().is_empty());
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("dynamic frame PASS")
    );
    let errors=client.evaluate(r#"
      const runaway=document.createElement('script');runaway.text='while(true){}';document.body.appendChild(runaway);
    "#.into()).unwrap();
    assert!(
        errors.iter().any(|error| error.contains("budget")),
        "{errors:?}"
    );
    let errors=client.evaluate(r#"
      if(document.currentScript!==null || retainedDynamic!==22) throw Error('runaway context leaked');
      const recovered=document.createElement('script');recovered.text='retainedDynamic+=1';document.body.appendChild(recovered);
      if(retainedDynamic!==23) throw Error('native script execution did not recover');
      document.getElementById('result').textContent='dynamic recovered PASS';
    "#.into()).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("dynamic recovered PASS")
    );
    client.close().unwrap();
    let errors=client.open(br#"<!doctype html><body><p id=result>fresh</p><script>
      if(typeof retainedDynamic!=='undefined' || 'executed' in globalThis || 'waiting' in globalThis) throw Error('dynamic realm leak');
      const fresh=document.createElement('script');fresh.text='let retainedDynamic=100';document.body.appendChild(fresh);
      if(retainedDynamic!==100) throw Error('fresh lexical context');
      document.getElementById('result').textContent='dynamic navigation PASS';
    </script>"#.to_vec(),1000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        client
            .render(&request())
            .unwrap()
            .dom
            .contains("dynamic navigation PASS")
    );
    assert_eq!(client.process_id(), pid);
}
