#![cfg(feature = "script")]
use aero::{
    protocol::{self, RenderRequest},
    script::{
        ScriptView,
        process::{Command, Reply, Request, Response},
        resources::ResourceCompletion,
    },
};
use std::{
    collections::HashMap,
    process::{Child, ChildStdin, Command as Process, Stdio},
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
    time::Duration,
};

struct Raw {
    child: Child,
    input: ChildStdin,
    replies: Receiver<anyhow::Result<Response>>,
    reader: Option<JoinHandle<()>>,
}
impl Raw {
    fn new() -> Self {
        let mut child = Process::new(env!("CARGO_BIN_EXE_aero"))
            .arg("script-renderer")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let (send, replies) = mpsc::channel();
        let reader = thread::spawn(move || {
            loop {
                let response = protocol::read_message(&mut output);
                let terminal = response.is_err();
                if send.send(response).is_err() || terminal {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            replies,
            reader: Some(reader),
        }
    }
    fn send(&mut self, id: u64, command: Command) {
        protocol::write_message(
            &mut self.input,
            &Request {
                version: protocol::VERSION,
                request_id: id,
                command,
            },
        )
        .unwrap();
    }
    fn next(&mut self, id: u64) -> Result<Reply, String> {
        let response = self
            .replies
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .unwrap();
        assert_eq!(response.version, protocol::VERSION);
        assert_eq!(response.request_id, id);
        match response.result {
            Ok(Reply::SessionFailed { error }) => Err(error),
            other => other,
        }
    }
    fn open(&mut self, id: u64, html: &[u8]) {
        self.send(
            id,
            Command::OpenConcurrent {
                html: html.to_vec(),
                budget_ms: 2000,
                view: ScriptView {
                    url: Some("file:///fixture/index.html".into()),
                    ..Default::default()
                },
            },
        );
    }
    fn completion(&mut self, turn: u64, id: u64, url: &str, source: &str) {
        self.send(
            turn,
            Command::SupplyCompletion(Some(ResourceCompletion {
                id,
                url: url.into(),
                bytes: Some(source.as_bytes().to_vec()),
            })),
        );
    }
}
impl Drop for Raw {
    fn drop(&mut self) {
        // Only this helper's owned child is terminated on success or panic.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[test]
fn concurrent_transport_retains_readiness_dependencies_and_turn_identity() {
    let mut raw = Raw::new();
    raw.open(1, br#"<!doctype html><body><script>
      let trace=[];let dependency=0;
      document.addEventListener('DOMContentLoaded',()=>trace.push('dcl'));
      window.addEventListener('load',()=>{
        if(trace.join(',')!=='dcl,fast,micro,ordered1,ordered2,slow') throw Error(trace.join(','));
        document.body.setAttribute('data-trace',trace.join(','));
      });
      for(const src of ['ordered1.js','ordered2.js']) {
        const s=document.createElement('script');s.async=false;s.src=src;document.body.appendChild(s);
      }
    </script><script async src=slow.js></script><script async src=fast.js></script>"#);
    let mut pending = HashMap::new();
    let mut tokens = Vec::new();
    let order = ["fast.js", "ordered2.js", "ordered1.js", "slow.js"];
    let mut supplied = 0;
    for _ in 0..256 {
        match raw.next(1).unwrap() {
            Reply::ResourceStarted { id, url } => {
                assert!(!tokens.contains(&id));
                tokens.push(id);
                assert!(pending.insert(url, id).is_none());
            }
            Reply::ResourcePoll { wait: false } => raw.send(1, Command::SupplyCompletion(None)),
            Reply::ResourcePoll { wait: true } => {
                let name = order[supplied];
                let url = format!("file:///fixture/{name}");
                let id = pending.remove(&url).unwrap();
                let source = match name {
                    "fast.js" => {
                        "if(document.currentScript.getAttribute('src')!=='fast.js') throw Error('currentScript');trace.push('fast');Promise.resolve().then(()=>trace.push('micro'));"
                    }
                    "ordered1.js" => {
                        "if(dependency!==0) throw Error('ordered1');dependency=1;trace.push('ordered1');"
                    }
                    "ordered2.js" => {
                        "if(dependency!==1) throw Error('ordered2');dependency=2;trace.push('ordered2');"
                    }
                    "slow.js" => "trace.push('slow');",
                    _ => unreachable!(),
                };
                raw.completion(1, id, &url, source);
                supplied += 1;
            }
            Reply::Ready { errors, .. } => {
                assert!(errors.is_empty(), "{errors:?}");
                assert_eq!(supplied, 4);
                break;
            }
            _ => panic!("unexpected concurrent reply"),
        }
    }
    assert!(pending.is_empty());
    raw.send(
        2,
        Command::Render(RenderRequest {
            version: protocol::VERSION,
            request_id: 2,
            html: Vec::new(),
            width: 320,
            height: 200,
            scroll_y: 0.,
            url: Some("file:///fixture/index.html".into()),
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: true,
        }),
    );
    let Reply::Frame(frame) = raw.next(2).unwrap() else {
        panic!("expected frame")
    };
    assert!(
        frame
            .dom
            .contains("data-trace=\"dcl,fast,micro,ordered1,ordered2,slow\"")
    );
    raw.send(3, Command::Evaluate { source: "const s=document.createElement('script');s.src='fast.js';document.body.appendChild(s);".into() });
    let mut started = false;
    let mut completed = false;
    let mut ready = false;
    for _ in 0..64 {
        match raw.next(3).unwrap() {
            Reply::ResourceStarted { id, url } => {
                assert!(!tokens.contains(&id));
                started = true;
                pending.insert(url, id);
            }
            Reply::ResourcePoll { wait } => {
                if wait {
                    let url = "file:///fixture/fast.js";
                    raw.completion(
                        3,
                        pending.remove(url).unwrap(),
                        url,
                        "if(dependency!==2) throw Error('retained global');trace.push('retained');",
                    );
                    completed = true;
                } else {
                    raw.send(3, Command::SupplyCompletion(None));
                }
            }
            Reply::Ready { errors, .. } => {
                assert!(errors.is_empty(), "{errors:?}");
                ready = true;
                break;
            }
            _ => panic!("unexpected retained reply"),
        }
    }
    assert!(started && completed && ready);
    raw.send(4, Command::Evaluate { source:"if(trace.at(-1)!=='retained'||document.currentScript!==null) throw Error('retained result');".into() });
    assert!(matches!(raw.next(4).unwrap(), Reply::Ready { errors, .. } if errors.is_empty()));
    raw.send(5, Command::Close);
    assert!(matches!(raw.next(5).unwrap(), Reply::Closed));
}

#[test]
fn concurrent_transport_rejects_invalid_replies_and_cancels_before_reopen() {
    let mut raw = Raw::new();
    let mut previous = None;
    for (turn, invalid) in [(10, "URL"), (20, "token"), (30, "turn"), (40, "empty")] {
        raw.open(turn, b"<script src=a.js></script>");
        let Reply::ResourceStarted { id, url } = raw.next(turn).unwrap() else {
            panic!("expected start")
        };
        assert_ne!(previous, Some(id));
        previous = Some(id);
        assert!(matches!(
            raw.next(turn).unwrap(),
            Reply::ResourcePoll { .. }
        ));
        if invalid == "empty" {
            raw.send(turn, Command::SupplyCompletion(None));
        } else {
            raw.completion(
                if invalid == "turn" { turn - 1 } else { turn },
                if invalid == "token" { id + 1 } else { id },
                if invalid == "URL" {
                    "file:///fixture/wrong.js"
                } else {
                    &url
                },
                "throw Error('invalid bytes executed')",
            );
        }
        // The first poll can be non-blocking; a missing blocking result is invalid.
        let mut rejected = false;
        let mut cancelled = false;
        for _ in 0..32 {
            match raw.next(turn) {
                Ok(Reply::ResourcePoll { .. }) if invalid == "empty" => {
                    raw.send(turn, Command::SupplyCompletion(None))
                }
                Ok(Reply::ResourceCancelled { id: cancelled_id }) => {
                    assert_eq!(cancelled_id, id);
                    cancelled = true;
                }
                Err(error) => {
                    assert!(
                        error.contains(match invalid {
                            "URL" => "URL mismatch",
                            "token" => "unknown or repeated",
                            "turn" => "identity",
                            _ => "missing awaited",
                        }),
                        "{error}"
                    );
                    rejected = true;
                    break;
                }
                _ => panic!("unexpected protocol rejection reply"),
            }
        }
        assert!(rejected && cancelled);
    }
    raw.open(
        50,
        b"<body><script>document.body.textContent='concurrent recovery PASS'</script>",
    );
    assert!(matches!(raw.next(50).unwrap(),Reply::Ready { errors,.. } if errors.is_empty()));
    raw.send(51, Command::Close);
    assert!(matches!(raw.next(51).unwrap(), Reply::Closed));
}

#[test]
fn owned_provider_failure_and_interrupted_pending_work_cancel_and_reopen() {
    use aero::script::{client::ScriptClient, resources::ResourceLoader};
    use std::{
        path::Path,
        sync::{Arc, Mutex},
    };
    #[derive(Default)]
    struct Log {
        started: Vec<u64>,
        cancelled: Vec<u64>,
    }
    struct Provider {
        log: Arc<Mutex<Log>>,
        failure: bool,
    }
    impl ResourceLoader for Provider {
        fn start(&mut self, id: u64, _: &str) -> anyhow::Result<()> {
            self.log.lock().unwrap().started.push(id);
            if self.failure {
                anyhow::bail!("fixture provider start failure");
            }
            Ok(())
        }
        fn poll(&mut self) -> anyhow::Result<Option<ResourceCompletion>> {
            Ok(None)
        }
        fn wait(&mut self) -> anyhow::Result<ResourceCompletion> {
            panic!("unexpected fixture resource wait")
        }
        fn cancel(&mut self, id: u64) {
            self.log.lock().unwrap().cancelled.push(id);
        }
        fn blocking(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(None)
        }
    }
    let view = ScriptView {
        url: Some("file:///fixture/index.html".into()),
        ..Default::default()
    };
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let failed = Arc::new(Mutex::new(Log::default()));
    let error = client
        .open_with_loader(
            b"<script src=a.js></script>".to_vec(),
            1000,
            view.clone(),
            Box::new(Provider {
                log: Arc::clone(&failed),
                failure: true,
            }),
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("fixture provider start failure"),
        "{error}"
    );
    {
        let log = failed.lock().unwrap();
        assert_eq!(log.started.len(), 1);
        assert_eq!(log.cancelled, log.started);
    }
    let interrupted = Arc::new(Mutex::new(Log::default()));
    let errors = client
        .open_with_loader(
            b"<script async src=pending.js></script><script>while(true){}</script>".to_vec(),
            100,
            view.clone(),
            Box::new(Provider {
                log: Arc::clone(&interrupted),
                failure: false,
            }),
        )
        .unwrap();
    assert!(errors.iter().any(|e| e.contains("budget")), "{errors:?}");
    {
        let log = interrupted.lock().unwrap();
        assert_eq!(log.started.len(), 1);
        assert!(log.cancelled.is_empty());
        assert_ne!(log.started, failed.lock().unwrap().started);
    }
    client.close().unwrap();
    {
        let log = interrupted.lock().unwrap();
        assert_eq!(log.cancelled, log.started);
    }
    assert!(
        client
            .open_with_loader(
                b"<p>owned provider recovery PASS</p>".to_vec(),
                1000,
                view,
                Box::new(Provider {
                    log: Arc::clone(&interrupted),
                    failure: false
                })
            )
            .unwrap()
            .is_empty()
    );
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
    // Drop also cancels outstanding owned work after a renderer transport failure.
    let dropped = Arc::new(Mutex::new(Log::default()));
    let errors = client
        .open_with_loader(
            b"<script async src=pending.js></script><script>while(true){}</script>".to_vec(),
            100,
            ScriptView {
                url: Some("file:///fixture/index.html".into()),
                ..Default::default()
            },
            Box::new(Provider {
                log: Arc::clone(&dropped),
                failure: false,
            }),
        )
        .unwrap();
    assert!(errors.iter().any(|e| e.contains("budget")));
    client.terminate().unwrap();
    let log = dropped.lock().unwrap();
    assert_eq!(log.started.len(), 1);
    assert_eq!(log.cancelled, log.started);
}

#[test]
fn common_async_fixture_uses_owned_local_resources_over_retained_ipc() {
    use aero::script::{client::ScriptClient, resources::ThreadedResources};
    use std::path::Path;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/script")
        .canonicalize()
        .unwrap();
    let path = root.join("async.html");
    let view = ScriptView {
        width: 640,
        height: 400,
        url: aero::subresource::file_url(&path),
        ..Default::default()
    };
    let policy_root = root.clone();
    let loader =
        ThreadedResources::new(move |url| aero::subresource::fetch_local(&policy_root, url));
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let errors = client
        .open_with_loader(
            std::fs::read(path).unwrap(),
            2000,
            view.clone(),
            Box::new(loader),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let frame = client
        .render(&RenderRequest {
            version: protocol::VERSION,
            request_id: 1,
            html: Vec::new(),
            width: 640,
            height: 400,
            scroll_y: 0.,
            url: view.url,
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: true,
        })
        .unwrap();
    assert!(
        frame.dom.contains("Async scripts PASS") && frame.dom.contains("data-async=\"complete\""),
        "{}",
        frame.dom
    );
    assert!(!frame.png.is_empty());
    let errors=client.evaluate("if(document.currentScript!==null) throw Error('fixture context leaked');const s=document.createElement('script');s.src='file:///etc/passwd';let refused=false;s.addEventListener('error',()=>{refused=true});document.body.appendChild(s);".into()).unwrap();
    assert_eq!(errors, ["script resource unavailable: file:///etc/passwd"]);
    assert!(
        client
            .evaluate("if(!refused) throw Error('local resource escaped document root');".into())
            .unwrap()
            .is_empty()
    );
    client.close().unwrap();
}

#[test]
fn ready_resources_get_a_turn_between_timers_and_load_does_not_drain_timers() {
    let mut raw = Raw::new();
    raw.open(1,br#"<!doctype html><body><script>
      let fairTimerCount=0,fairMicroCount=0;
      for(let i=0;i<100;i++) setTimeout(()=>{fairTimerCount++;Promise.resolve().then(()=>fairMicroCount++);},0);
      window.addEventListener('load',()=>{
        if(fairTimerCount>=100) throw Error('load waited for unrelated timers');
        document.body.setAttribute('data-load-timers',fairTimerCount);
      });
    </script><script async src=fair.js></script>"#);
    let mut pending = None;
    let mut ready = false;
    for _ in 0..32 {
        match raw.next(1).unwrap() {
            Reply::ResourceStarted { id, url } => pending = Some((id, url)),
            Reply::ResourcePoll { .. } | Reply::ResourceWait { .. } => {
                let (id, url) = pending.take().unwrap();
                // Deliver before any timer is pumped, making task readiness
                // deterministic rather than dependent on localhost latency.
                raw.completion(1,id,&url,"if(fairTimerCount<1||fairTimerCount>=100||fairMicroCount!==fairTimerCount) throw Error('ready source starved/checkpoint');document.body.setAttribute('data-source-timers',fairTimerCount);");
            }
            Reply::Ready { errors, .. } => {
                assert!(errors.is_empty(), "{errors:?}");
                ready = true;
                break;
            }
            _ => panic!("unexpected fairness reply"),
        }
    }
    assert!(ready && pending.is_none());
    raw.send(2,Command::Evaluate {source:"if(fairTimerCount>=100||!document.body.hasAttribute('data-source-timers')||!document.body.hasAttribute('data-load-timers')) throw Error('fairness/load result');".into()});
    assert!(matches!(raw.next(2).unwrap(),Reply::Ready {errors,..} if errors.is_empty()));
    raw.send(
        3,
        Command::Advance {
            timestamp_ms: 1000.,
            viewport: None,
        },
    );
    assert!(matches!(raw.next(3).unwrap(),Reply::Ready {errors,..} if errors.is_empty()));
    raw.send(
        4,
        Command::Evaluate {
            source:
                "if(fairTimerCount!==100||fairMicroCount!==100) throw Error('later timer drain');"
                    .into(),
        },
    );
    assert!(matches!(raw.next(4).unwrap(),Reply::Ready {errors,..} if errors.is_empty()));
    raw.send(5, Command::Close);
    assert!(matches!(raw.next(5).unwrap(), Reply::Closed));
}

#[test]
fn runaway_wait_timer_stops_before_fetch_finishes_and_close_discards_late_source() {
    use aero::script::{client::ScriptClient, resources::ThreadedResources};
    use std::{
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };
    let (started, entered) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let finished = Arc::new(AtomicBool::new(false));
    let ended = Arc::clone(&finished);
    let provider = ThreadedResources::new(move |_| {
        started.send(()).unwrap();
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        ended.store(true, Ordering::Release);
        Some(b"document.body.setAttribute('data-late-source','wrong');".to_vec())
    });
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let errors = client
        .open_with_loader(
            br#"<!doctype html><body><script>
      let interruptedTimerRealm=true;
      setTimeout(()=>{document.body.setAttribute('data-wait-timer','started');while(true){}},20);
      window.addEventListener('load',()=>document.body.setAttribute('data-load','wrong'));
    </script><script async src=pending.js></script>"#
                .to_vec(),
            100,
            ScriptView {
                url: Some("file:///fixture/index.html".into()),
                ..Default::default()
            },
            Box::new(provider),
        )
        .unwrap();
    assert!(
        errors.iter().any(|error| error.contains("budget")),
        "{errors:?}"
    );
    entered.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(
        !finished.load(Ordering::Acquire),
        "timer was not interrupted while resource was pending"
    );
    let frame = client
        .render(&RenderRequest {
            version: protocol::VERSION,
            request_id: 1,
            html: Vec::new(),
            width: 800,
            height: 600,
            scroll_y: 0.,
            url: Some("file:///fixture/index.html".into()),
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: true,
        })
        .unwrap();
    assert!(frame.dom.contains("data-wait-timer=\"started\""));
    assert!(
        !frame.dom.contains("data-late-source=\"wrong\"")
            && !frame.dom.contains("data-load=\"wrong\""),
        "{}",
        frame.dom
    );
    release.send(()).unwrap();
    client.close().unwrap();
    assert!(finished.load(Ordering::Acquire));
    assert!(client.open(b"<body><script>if(typeof interruptedTimerRealm!=='undefined') throw Error('wait timer realm leak');document.body.textContent='wait timer recovery PASS'</script>".to_vec(),1000).unwrap().is_empty());
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
}

#[test]
fn progressive_open_paints_and_dispatches_input_while_parser_is_blocked() {
    use aero::script::{
        ScriptViewport, client::ScriptClient, process::ClickTarget, resources::ThreadedResources,
    };
    use std::{
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let (started, entered) = mpsc::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let ended = Arc::clone(&finished);
    let provider = ThreadedResources::new(move |url| {
        assert_eq!(url, "file:///fixture/slow.js");
        started.send(()).unwrap();
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        ended.store(true, Ordering::Release);
        Some(br#"if(document.getElementById('later')||innerWidth!==640||document.currentScript.id!=='slow'||button!==document.getElementById('control')||!document.body.hasAttribute('data-clicked')) throw Error('progressive blocking source/view/input');progressTrace.push('source');Promise.resolve().then(()=>progressTrace.push('source-micro'));"#.to_vec())
    });
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    let errors=client.open_progressive_with_loader(br#"<!doctype html><style>body{margin:0}button{position:absolute;left:10px;top:10px;width:80px;height:50px;padding:0;border:0;background:rgb(1,200,3)}</style><body><button id=control>Early frame</button><script>
      let progressTrace=[];const button=document.getElementById('control');
      button.addEventListener('click',()=>{if(document.readyState!=='loading'||document.getElementById('later')||document.currentScript!==null) throw Error('early input state');document.body.setAttribute('data-clicked','yes');progressTrace.push('click');});
      document.addEventListener('DOMContentLoaded',()=>progressTrace.push('dcl'));
      window.addEventListener('load',()=>{progressTrace.push('load');document.body.setAttribute('data-progress',progressTrace.join(','));});
    </script><script id=slow src=slow.js></script><p id=later>Later parse</p><script>if(!document.getElementById('later')) throw Error('parser did not resume');progressTrace.push('later');</script>"#.to_vec(),2000,ScriptView {width:320,height:200,url:Some("file:///fixture/index.html".into()),..Default::default()},Box::new(provider)).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(client.is_loading());
    entered.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(!finished.load(Ordering::Acquire));
    let mut request = RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some("file:///fixture/index.html".into()),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: true,
    };
    let frame = client.render(&request).unwrap();
    assert!(
        frame.dom.contains("Early frame") && !frame.dom.contains("<p id=\"later\""),
        "{}",
        frame.dom
    );
    let pixels = image::load_from_memory(&frame.png).unwrap().into_rgba8();
    assert_eq!(pixels.get_pixel(15, 50).0, [1, 200, 3, 255]);
    let target = frame
        .display_list
        .node_at(15., 20., 0., &Default::default(), 200.)
        .expect("painted early target");
    assert!(
        client
            .click(ClickTarget::Node(target), 15., 20.)
            .unwrap()
            .0
            .is_empty()
    );
    assert!(client.is_loading());
    assert!(client.evaluate("if(document.readyState!=='loading'||!document.body.hasAttribute('data-clicked')) throw Error('retained early evaluation');".into()).unwrap().is_empty());
    assert!(
        client
            .advance_with_viewport(
                10.,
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
    assert!(
        client
            .render(&request)
            .unwrap()
            .dom
            .contains("data-clicked=\"yes\"")
    );
    assert!(!finished.load(Ordering::Acquire));
    release.send(()).unwrap();
    for _ in 0..100 {
        assert!(client.advance(100.).unwrap().is_empty());
        if !client.is_loading() {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(!client.is_loading());
    assert!(finished.load(Ordering::Acquire));
    let final_frame = client.render(&request).unwrap();
    assert!(
        final_frame.dom.contains("Later parse")
            && final_frame
                .dom
                .contains("data-progress=\"click,source,source-micro,later,dcl,load\""),
        "{}",
        final_frame.dom
    );
    assert!(client.evaluate("if(document.readyState!=='complete'||document.currentScript!==null) throw Error('progressive final state');".into()).unwrap().is_empty());
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
}

#[test]
fn a_runaway_external_script_after_slow_ones_is_stopped_by_its_own_budget() {
    use aero::script::{client::ScriptClient, resources::ThreadedResources};
    use std::{path::Path, sync::Mutex};
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let provider = ThreadedResources::new(move |_| {
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        Some(b"document.body.setAttribute('data-budget-source','started');for(;;){}".to_vec())
    });
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    assert!(client.open_progressive_with_loader(b"<body><script>const initialUntil=Date.now()+180;while(Date.now()<initialUntil){};</script><script src=slow.js></script><p id=later>later</p>".to_vec(),300,ScriptView {url:Some("file:///fixture/index.html".into()),..Default::default()},Box::new(provider)).unwrap().is_empty());
    assert!(client.is_loading());
    for _ in 0..5 {
        assert!(client.advance(1000.).unwrap().is_empty());
        assert!(client.is_loading());
    }
    release.send(()).unwrap();
    let mut errors = Vec::new();
    for _ in 0..100 {
        errors.extend(client.advance(1000.).unwrap());
        if !client.is_loading() {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(!client.is_loading());
    assert!(errors.iter().any(|e| e.contains("budget")), "{errors:?}");
    // The slow first script and host ticks while slow.js loaded do not use up
    // slow.js's own budget; it runs until its own limit stops it, which ends
    // the load.
    assert!(client.evaluate("if(document.currentScript!==null||document.body.getAttribute('data-budget-source')!=='started'||document.getElementById('later')) throw Error('runaway script not stopped or load went on');".into()).unwrap().is_empty());
    client.close().unwrap();
    assert!(
        client
            .open(b"<p>progressive budget recovery PASS</p>".to_vec(), 1000)
            .unwrap()
            .is_empty()
    );
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
}

#[test]
fn progressive_close_cancels_paused_parser_without_lifecycle_or_late_execution() {
    use aero::script::{client::ScriptClient, resources::ResourceLoader};
    use std::{
        path::Path,
        sync::{Arc, Mutex},
    };
    #[derive(Default)]
    struct State {
        started: Vec<u64>,
        cancelled: Vec<u64>,
    }
    struct Pending(Arc<Mutex<State>>);
    impl ResourceLoader for Pending {
        fn start(&mut self, id: u64, _: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().started.push(id);
            Ok(())
        }
        fn poll(&mut self) -> anyhow::Result<Option<ResourceCompletion>> {
            Ok(None)
        }
        fn wait(&mut self) -> anyhow::Result<ResourceCompletion> {
            panic!("progressive parser waited for network")
        }
        fn cancel(&mut self, id: u64) {
            self.0.lock().unwrap().cancelled.push(id);
        }
        fn blocking(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(None)
        }
    }
    let log = Arc::new(Mutex::new(State::default()));
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    assert!(client.open_progressive_with_loader(b"<body><script>let pausedOnly=true;window.addEventListener('load',()=>{throw Error('closed load ran')});</script><script src=pending.js></script><p id=later>must not parse</p>".to_vec(),1000,ScriptView {url:Some("file:///fixture/index.html".into()),..Default::default()},Box::new(Pending(Arc::clone(&log)))).unwrap().is_empty());
    assert!(client.is_loading());
    assert!(client.advance(0.).unwrap().is_empty());
    client.close().unwrap();
    assert!(!client.is_loading());
    {
        let log = log.lock().unwrap();
        assert_eq!(log.started.len(), 1);
        assert_eq!(log.started, log.cancelled);
    }
    assert!(client.open(b"<script>if(typeof pausedOnly!=='undefined') throw Error('paused realm leak')</script>".to_vec(),1000).unwrap().is_empty());
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
}

#[test]
fn progressive_completions_bind_to_resuming_turn_and_reject_old_open_identity() {
    let mut raw = Raw::new();
    raw.send(
        10,
        Command::OpenProgressive {
            html: b"<script src=slow.js></script><p>later</p>".to_vec(),
            budget_ms: 1000,
            view: ScriptView {
                url: Some("file:///fixture/index.html".into()),
                ..Default::default()
            },
            state: Default::default(),
            streaming: false,
        },
    );
    let mut pending = None;
    let mut ready = false;
    for _ in 0..16 {
        match raw.next(10).unwrap() {
            Reply::ResourceStarted { id, url } => pending = Some((id, url)),
            Reply::ResourcePoll { wait: false } => raw.send(10, Command::SupplyCompletion(None)),
            Reply::Ready {
                errors, loading, ..
            } => {
                assert!(errors.is_empty());
                assert!(loading);
                ready = true;
                break;
            }
            _ => panic!("progressive open waited instead of yielding"),
        }
    }
    assert!(ready);
    let (token, url) = pending.unwrap();
    raw.send(
        11,
        Command::Advance {
            timestamp_ms: 0.,
            viewport: None,
        },
    );
    assert!(matches!(
        raw.next(11).unwrap(),
        Reply::ResourcePoll { wait: false }
    ));
    raw.completion(
        10,
        token,
        &url,
        "throw Error('old open completion executed')",
    );
    let mut cancelled = false;
    let mut rejected = false;
    for _ in 0..8 {
        match raw.next(11) {
            Ok(Reply::ResourceCancelled { id }) => {
                assert_eq!(id, token);
                cancelled = true;
            }
            Err(error) => {
                assert!(error.contains("identity"), "{error}");
                rejected = true;
                break;
            }
            _ => panic!("unexpected stale progressive result"),
        }
    }
    assert!(cancelled && rejected);
    raw.open(
        20,
        b"<body><script>document.body.textContent='progressive identity recovery PASS'</script>",
    );
    assert!(
        matches!(raw.next(20).unwrap(),Reply::Ready {errors,loading:false,..} if errors.is_empty())
    );
    raw.send(21, Command::Close);
    assert!(matches!(raw.next(21).unwrap(), Reply::Closed));
}

#[test]
fn shared_fetch_pool_closes_live_load_and_reopens_without_old_results_or_policy() {
    use aero::script::{client::ScriptClient, resources::ThreadedResourcePool};
    use std::{
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Instant,
    };
    let pool = ThreadedResourcePool::new();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let (started, entered) = mpsc::channel();
    let finished = Arc::new(AtomicUsize::new(0));
    let ended = Arc::clone(&finished);
    let old = pool.loader(move |url| {
        assert!(
            url.starts_with("file:///old/"),
            "old policy used for new document"
        );
        started.send(url.to_owned()).unwrap();
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        ended.fetch_add(1, Ordering::AcqRel);
        Some(vec![b' '; aero::parser::MAX_SCRIPT_BYTES + 1])
    });
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let pid = client.process_id();
    assert!(client.open_progressive_with_loader(br#"<!doctype html><body><script>let retiredMarker='old';window.addEventListener('load',()=>{throw Error('closed load fired')});</script><script async src=a.js></script><script async src=b.js></script><script async src=c.js></script><script async src=d.js></script><script async src=e.js></script><script async src=f.js></script><script async src=g.js></script><script async src=h.js></script><script async src=i.js></script><script async src=j.js></script><script async src=k.js></script><script async src=l.js></script><script src=queued.js></script><p>Old parse must stay paused</p>"#.to_vec(),2000,ScriptView{url:Some("file:///old/index.html".into()),..Default::default()},Box::new(old)).unwrap().is_empty());
    assert!(client.is_loading());
    // One async script per fetch worker occupies them all; queued.js waits.
    for _ in 0..12 {
        entered.recv_timeout(Duration::from_secs(1)).unwrap();
    }
    let before = Instant::now();
    client.close().unwrap();
    assert!(
        before.elapsed() < Duration::from_millis(500),
        "Close waited for live I/O"
    );
    assert_eq!(
        finished.load(Ordering::Acquire),
        0,
        "Close waited for old callbacks"
    );
    let (fresh_started, fresh_entered) = mpsc::channel();
    let fresh = pool.loader(move |url| {
        fresh_started.send(url.to_owned()).unwrap();
        assert_eq!(url,"file:///new/new.js", "document fetch policy leaked");
        Some(br#"if(typeof retiredMarker!=='undefined'||document.currentScript.id!=='new-source') throw Error('old realm or identity leaked');document.body.setAttribute('data-new-pool','PASS');"#.to_vec())
    });
    assert!(
        client
            .open_progressive_with_loader(
                b"<!doctype html><body><p>New responsive realm</p>".to_vec(),
                2000,
                ScriptView {
                    url: Some("file:///new/index.html".into()),
                    ..Default::default()
                },
                Box::new(fresh)
            )
            .unwrap()
            .is_empty()
    );
    assert!(!client.is_loading());
    assert!(client.evaluate("if(typeof retiredMarker!=='undefined') throw Error('old realm');const s=document.createElement('script');s.id='new-source';s.src='new.js';document.body.appendChild(s);".into()).unwrap().is_empty());
    assert!(client.advance(10.).unwrap().is_empty());
    assert_eq!(finished.load(Ordering::Acquire), 0);
    release.send(()).unwrap(); // A freed slot runs new work; other old I/O stays live.
    assert_eq!(
        fresh_entered.recv_timeout(Duration::from_secs(1)).unwrap(),
        "file:///new/new.js"
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut frame;
    loop {
        assert!(client.advance(20.).unwrap().is_empty());
        frame = client
            .render(&RenderRequest {
                version: protocol::VERSION,
                request_id: 1,
                html: Vec::new(),
                width: 320,
                height: 200,
                scroll_y: 0.,
                url: Some("file:///new/index.html".into()),
                resources: Vec::new(),
                discovery_only: false,
                diagnostics: true,
            })
            .unwrap();
        if frame.dom.contains("data-new-pool=\"PASS\"") || Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        frame.dom.contains("data-new-pool=\"PASS\"") && frame.dom.contains("New responsive realm"),
        "{}",
        frame.dom
    );
    assert_eq!(finished.load(Ordering::Acquire), 1);
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
    for _ in 1..12 {
        release.send(()).unwrap();
    }
    drop(pool);
    assert_eq!(finished.load(Ordering::Acquire), 12);
    assert!(
        entered.try_recv().is_err(),
        "cancelled old queued URL fetched"
    );
}

#[test]
fn typed_stylesheet_transport_rejects_identity_and_byte_violations_before_reopen() {
    let mut raw = Raw::new();
    let mut previous = None;
    for (turn, invalid) in [(60, "URL"), (70, "token"), (80, "turn"), (90, "size")] {
        raw.open(turn,b"<body><link rel=stylesheet href=style.css><script>document.body.setAttribute('data-executed','yes')</script>");
        let Reply::RenderResourceStarted { id, url } = raw.next(turn).unwrap() else {
            panic!("expected typed stylesheet start")
        };
        assert_ne!(previous, Some(id));
        previous = Some(id);
        assert!(matches!(
            raw.next(turn).unwrap(),
            Reply::ResourcePoll { .. }
        ));
        raw.send(
            if invalid == "turn" { turn - 1 } else { turn },
            Command::SupplyCompletion(Some(ResourceCompletion {
                id: if invalid == "token" { id + 1 } else { id },
                url: if invalid == "URL" {
                    "file:///fixture/wrong.css".into()
                } else {
                    url
                },
                bytes: Some(if invalid == "size" {
                    vec![b' '; aero::subresource::MAX_RESOURCE_BYTES as usize + 1]
                } else {
                    b"throw Error('CSS cannot execute')".to_vec()
                }),
            })),
        );
        let mut cancelled = false;
        let mut rejected = false;
        for _ in 0..8 {
            match raw.next(turn) {
                Ok(Reply::ResourceCancelled { id: cancelled_id }) => {
                    assert_eq!(cancelled_id, id);
                    cancelled = true;
                }
                Err(error) => {
                    assert!(
                        error.contains(match invalid {
                            "URL" => "URL mismatch",
                            "token" => "unknown or repeated",
                            "turn" => "identity",
                            _ => "render resource exceeds byte limit",
                        }),
                        "{error}"
                    );
                    rejected = true;
                    break;
                }
                _ => panic!("invalid CSS completion must not resume a source"),
            }
        }
        assert!(cancelled && rejected);
    }
    raw.open(
        100,
        b"<body><script>document.body.textContent='stylesheet recovery PASS'</script>",
    );
    assert!(matches!(raw.next(100).unwrap(),Reply::Ready {errors,..} if errors.is_empty()));
    raw.send(101, Command::Close);
    assert!(matches!(raw.next(101).unwrap(), Reply::Closed));
}
