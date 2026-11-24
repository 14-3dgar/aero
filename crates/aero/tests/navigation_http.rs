//! Browser document retirement, real HTTP session policy and native renderer IPC.
use aero::{
    navigation::NavigationLoader,
    net::Fetcher,
    protocol::{self, RenderRequest},
};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

struct ServerGuard {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn superseded_http_wait_wakes_before_response_and_new_redirected_document_renders() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&requests);
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let (started, entered) = mpsc::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let ended = Arc::clone(&finished);
    let server = thread::spawn(move || {
        let mut handlers = Vec::new();
        while !stopped.load(Ordering::Acquire) {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(error) => panic!("loopback accept: {error}"),
            };
            let log = Arc::clone(&log);
            let gate = Arc::clone(&gate);
            let started = started.clone();
            let ended = Arc::clone(&ended);
            handlers.push(thread::spawn(move || {
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut headers=Vec::new();let mut buffer=[0;1024];
                while !headers.windows(4).any(|w|w==b"\r\n\r\n") {
                    let count=stream.read(&mut buffer).unwrap();
                    assert!(count>0 && headers.len()+count<=8192);headers.extend_from_slice(&buffer[..count]);
                }
                let text=String::from_utf8(headers).unwrap();
                let path=text.split_ascii_whitespace().nth(1).unwrap();
                let cookie=text.lines().any(|h|h.to_ascii_lowercase().starts_with("cookie:")&&h.contains("nav=fixture"));
                log.lock().unwrap().push((path.to_owned(),cookie));
                let (status,mime,extra,body):(&str,&str,&str,&[u8])=match path {
                    "/slow"=>{started.send(()).unwrap();let _=gate.lock().unwrap().recv_timeout(Duration::from_secs(3));ended.store(true,Ordering::Release);("200 OK","text/html","",b"<body>retired slow content")}
                    "/redirect"=>("302 Found","text/html","Location: /pages/final\r\nSet-Cookie: nav=fixture; Path=/\r\n",b""),
                    "/pages/final"=>("200 OK","text/html; charset=windows-1252","",b"<!doctype html><body><p>caf\xe9 navigation PASS</p><a href=next>next</a>"),
                    "/binary"=>("200 OK","image/png","",b"wrong document MIME"),
                    _=>("404 Not Found","text/plain","",b"error document remains displayable"),
                };
                write!(stream,"HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",body.len()).unwrap();
                stream.write_all(body).unwrap();
            }));
        }
        for handler in handlers {
            handler.join().unwrap();
        }
    });
    let server = ServerGuard {
        stop,
        thread: Some(server),
    };
    let loader = NavigationLoader::http(Arc::new(Fetcher::new()));
    let old = loader
        .navigate(1, Some(&format!("{base}/slow")))
        .unwrap()
        .unwrap();
    entered.recv_timeout(Duration::from_secs(1)).unwrap();
    let waiting = old.clone();
    let (woke, observed) = mpsc::channel();
    let waiter = thread::spawn(move || {
        woke.send(waiting.wait().unwrap_err().to_string()).unwrap();
    });
    let fresh = loader
        .navigate(2, Some(&format!("{base}/redirect")))
        .unwrap()
        .unwrap();
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(1)).unwrap(),
        "navigation cancelled"
    );
    waiter.join().unwrap();
    let document = fresh.wait().unwrap();
    assert_eq!(document.url, format!("{base}/pages/final"));
    assert!(String::from_utf8_lossy(&document.html).contains("café navigation PASS"));
    assert!(
        !finished.load(Ordering::Acquire),
        "new document waited for superseded response"
    );
    assert!(
        Arc::ptr_eq(&document, &fresh.wait().unwrap()),
        "viewport frame refetched document"
    );
    let mut renderer =
        aero::client::RendererClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let frame = renderer
        .render(&RenderRequest {
            version: protocol::VERSION,
            request_id: 1,
            html: document.html.clone(),
            width: 320,
            height: 200,
            scroll_y: 0.,
            url: Some(document.url.clone()),
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: true,
        })
        .unwrap();
    assert!(
        frame.dom.contains("café navigation PASS") && !frame.dom.contains("retired slow content"),
        "{}",
        frame.dom
    );
    assert_eq!(
        url::Url::parse(&document.url)
            .unwrap()
            .join("next")
            .unwrap()
            .as_str(),
        format!("{base}/pages/next")
    );
    let reload = loader.navigate(3, Some(&document.url)).unwrap().unwrap();
    assert_eq!(reload.wait().unwrap().url, document.url);
    assert!(fresh.poll().is_err());
    // An image response opens in the image viewer document.
    let image = loader
        .navigate(4, Some(&format!("{base}/binary")))
        .unwrap()
        .unwrap();
    let viewer = String::from_utf8(image.wait().unwrap().html.clone()).unwrap();
    assert!(
        viewer.contains(&format!("<img src=\"{base}/binary\"")),
        "{viewer}"
    );
    let error_document = loader
        .navigate(5, Some(&format!("{base}/missing")))
        .unwrap()
        .unwrap();
    // A plain-text error page is shown in the text viewer.
    let error_html = String::from_utf8(error_document.wait().unwrap().html.clone()).unwrap();
    assert!(
        error_html.contains(">error document remains displayable</pre>"),
        "{error_html}"
    );
    let final_requests = requests.lock().unwrap();
    let loaded = final_requests
        .iter()
        .filter(|(path, _)| path == "/pages/final")
        .collect::<Vec<_>>();
    assert_eq!(loaded.len(), 2);
    assert!(loaded.iter().all(|(_, cookie)| *cookie));
    assert_eq!(
        final_requests
            .iter()
            .filter(|(path, _)| path == "/binary")
            .count(),
        1
    );
    drop(final_requests);
    release.send(()).unwrap();
    drop(loader);
    assert!(old.poll().is_err(), "late response revived a retired load");
    assert!(
        error_document.poll().is_err(),
        "final shutdown did not retire handles"
    );
    drop(server);
}
