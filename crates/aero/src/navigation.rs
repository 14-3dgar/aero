//! Browser-owned whole-document loading with wakeable navigation retirement.
//! No DOM, VM, or window references enter fetch workers. Cancellation retires
//! delivery/waiters; the supplied fetch policy still bounds already-running I/O.
use anyhow::{Result, bail, ensure};
use std::{
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

const WORKERS: usize = 2;
type Fetch = dyn Fn(&str) -> Result<LoadedDocument> + Send + Sync;

/// Chunks of a streaming UTF-8 HTML document body.
pub enum HtmlStreamMsg {
    Data(Vec<u8>),
    Eof,
    Err(String),
}

/// Streaming HTML body receiver; a live renderer can take the receiver once to
/// parse chunks as they arrive, while non-streaming callers can call
/// [`Self::collect_all`].
pub struct HtmlStream {
    rx: Mutex<Option<std::sync::mpsc::Receiver<HtmlStreamMsg>>>,
    collected: Mutex<Option<Vec<u8>>>,
}

impl std::fmt::Debug for HtmlStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HtmlStream").finish_non_exhaustive()
    }
}

impl HtmlStream {
    fn new(rx: std::sync::mpsc::Receiver<HtmlStreamMsg>) -> Self {
        Self {
            rx: Mutex::new(Some(rx)),
            collected: Mutex::new(None),
        }
    }

    /// Takes the chunk receiver once (for a streaming live document).
    pub fn take_receiver(&self) -> Option<std::sync::mpsc::Receiver<HtmlStreamMsg>> {
        self.rx.lock().ok()?.take()
    }

    /// Drains any remaining chunks into a single `Vec<u8>` (fallback for
    /// static rendering or callers that need the complete HTML).
    pub fn collect_all(&self) -> Result<Vec<u8>> {
        if let Some(html) = self.collected.lock().ok().and_then(|c| c.clone()) {
            return Ok(html);
        }
        let Some(rx) = self.take_receiver() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for msg in rx {
            match msg {
                HtmlStreamMsg::Data(chunk) => out.extend_from_slice(&chunk),
                HtmlStreamMsg::Eof => break,
                HtmlStreamMsg::Err(e) => bail!("{e}"),
            }
        }
        if let Ok(mut slot) = self.collected.lock() {
            *slot = Some(out.clone());
        }
        Ok(out)
    }
}

#[derive(Debug)]
pub struct LoadedDocument {
    pub html: Vec<u8>,
    pub url: String,
    /// The response is a file to save, not a document to show
    /// (`Content-Disposition: attachment`, or a type browsers cannot show).
    pub download: Option<Download>,
    /// Present when the response body is streaming concurrently from the
    /// network so a live renderer can start parsing at TTFB.
    pub stream: Option<HtmlStream>,
}

impl LoadedDocument {
    /// Returns the full HTML bytes, draining [`Self::stream`] if present.
    pub fn full_html(&self) -> Result<Vec<u8>> {
        if let Some(stream) = &self.stream {
            stream.collect_all()
        } else {
            Ok(self.html.clone())
        }
    }
}

/// A navigation response to save as a file.
pub struct Download {
    /// The file name the server suggested, else the URL's last segment.
    pub file_name: String,
    /// The size the server announced.
    pub size: Option<u64>,
    /// The content, still arriving; taken by whoever saves it.
    body: Mutex<Option<Box<dyn std::io::Read + Send>>>,
}

impl std::fmt::Debug for Download {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Download")
            .field("file_name", &self.file_name)
            .field("size", &self.size)
            .finish()
    }
}

impl Download {
    /// The content to save (once: later calls get None).
    pub fn take_body(&self) -> Option<Box<dyn std::io::Read + Send>> {
        self.body.lock().ok()?.take()
    }
}

impl LoadedDocument {
    pub fn from_response(response: crate::net::Response) -> Result<Self> {
        Self::from_response_with_fetcher(response, None)
    }

    pub fn from_response_with_fetcher(
        mut response: crate::net::Response,
        fetcher: Option<Arc<crate::net::Fetcher>>,
    ) -> Result<Self> {
        let header = |name: &str| {
            response
                .headers
                .iter()
                .find(|(header, _)| header.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        };
        let disposition = header("content-disposition");
        let attachment = disposition.is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
        });
        let viewer = response.mime_type.as_deref().map(viewer);
        if attachment || matches!(viewer, Some(Viewer::None)) {
            ensure!(
                response.status < 400,
                "the server answered {} {}",
                response.status,
                response.status_text
            );
            ensure!(
                crate::net::is_network_url(&response.url),
                "invalid document response URL"
            );
            let file_name = disposition
                .and_then(disposition_file_name)
                .unwrap_or_else(|| file_name(&response.url));
            let (size, body): (_, Box<dyn std::io::Read + Send>) = match response.pending {
                Some(pending) => (pending.content_length(), Box::new(pending.into_reader())),
                None => (
                    Some(response.body.len() as u64),
                    Box::new(std::io::Cursor::new(response.body)),
                ),
            };
            return Ok(Self {
                html: Vec::new(),
                url: response.url,
                download: Some(Download {
                    file_name: safe_file_name(&file_name),
                    size,
                    body: Mutex::new(Some(body)),
                }),
                stream: None,
            });
        }
        let utf8_charset = response
            .charset
            .as_deref()
            .is_none_or(|c| c.eq_ignore_ascii_case("utf-8") || c.eq_ignore_ascii_case("utf8"));
        if let Some(pending) = response.pending.take() {
            if matches!(viewer, None | Some(Viewer::Html))
                && utf8_charset
                && let Some(fetcher) = fetcher
                && crate::net::is_network_url(&response.url)
            {
                let page_url = response.url.clone();
                let preloads = crate::preload::Preloads::new(Arc::new({
                    let page = page_url.clone();
                    let fetcher = Arc::clone(&fetcher);
                    move |u: &str| fetcher.fetch_resource_from(u, Some(&page))
                }));
                let (tx, rx) = std::sync::mpsc::channel::<HtmlStreamMsg>();
                let stream_url = page_url.clone();
                let perf_nav = std::env::var_os("AERO_PERF").is_some();
                let nav_t0 = perf_nav.then(std::time::Instant::now);
                std::thread::Builder::new()
                    .name("aero-body".into())
                    .spawn(move || {
                        use std::io::Read as _;
                        let mut reader = pending
                            .into_reader()
                            .take(crate::parser::MAX_HTML_BYTES as u64 + 1);
                        let mut prefix = Vec::new();
                        let mut seen: std::collections::HashSet<String> = Default::default();
                        let mut last_scanned = 0usize;
                        let mut head_done = false;
                        let mut total = 0usize;
                        let mut buf = [0u8; 32 * 1024];
                        loop {
                            match reader.read(&mut buf) {
                                Ok(0) => {
                                    if let Some(t0) = nav_t0 {
                                        eprintln!(
                                            "perf nav html_stream_eof={:.1}ms bytes={total} url={stream_url}",
                                            t0.elapsed().as_secs_f64() * 1000.0
                                        );
                                    }
                                    let _ = tx.send(HtmlStreamMsg::Eof);
                                    break;
                                }
                                Ok(n) => {
                                    total += n;
                                    if total > crate::parser::MAX_HTML_BYTES {
                                        let _ = tx.send(HtmlStreamMsg::Err(
                                            "HTML exceeds input size limit".into(),
                                        ));
                                        break;
                                    }
                                    let chunk = &buf[..n];
                                    if !head_done && prefix.len() <= 256 * 1024 {
                                        prefix.extend_from_slice(chunk);
                                        let saw_head_end = prefix
                                            .windows(7)
                                            .any(|w| w.eq_ignore_ascii_case(b"</head>"));
                                        if last_scanned == 0
                                            || saw_head_end
                                            || prefix.len() - last_scanned >= 64 * 1024
                                        {
                                            last_scanned = prefix.len();
                                            if saw_head_end {
                                                head_done = true;
                                            }
                                            let discovered: Vec<String> =
                                                crate::preload::scan(&prefix, &stream_url)
                                                    .into_iter()
                                                    .filter(|u| seen.insert(u.clone()))
                                                    .collect();
                                            if !discovered.is_empty() {
                                                preloads.start(discovered);
                                            }
                                        }
                                    }
                                    if tx.send(HtmlStreamMsg::Data(chunk.to_vec())).is_err() {
                                        break;
                                    }
                                }
                                Err(err) => {
                                    let _ = tx.send(HtmlStreamMsg::Err(format!(
                                        "reading {stream_url}: {err}"
                                    )));
                                    break;
                                }
                            }
                        }
                    })
                    .map_err(|e| anyhow::anyhow!("spawning HTML stream reader: {e}"))?;
                let document = Self {
                    html: Vec::new(),
                    url: response.url,
                    download: None,
                    stream: Some(HtmlStream::new(rx)),
                };
                document.validate()?;
                return Ok(document);
            } else {
                response.body = pending.read()?;
            }
        }
        ensure!(
            response.body.len() <= crate::parser::MAX_HTML_BYTES,
            "HTML exceeds input size limit"
        );
        let html = match viewer {
            None | Some(Viewer::Html) => {
                crate::net::decode_html(&response.body, response.charset.as_deref())
            }
            Some(Viewer::Text) => text_document(&response),
            Some(Viewer::Image) => image_document(&response.url),
            Some(Viewer::None) => unreachable!("downloads returned above"),
        };
        let document = Self {
            html,
            url: response.url,
            download: None,
            stream: None,
        };
        document.validate()?;
        Ok(document)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.html.len() <= crate::parser::MAX_HTML_BYTES,
            "HTML exceeds input size limit"
        );
        ensure!(
            crate::net::is_network_url(&self.url),
            "invalid document response URL"
        );
        Ok(())
    }
}

/// How a response of a MIME type is shown.
enum Viewer {
    Html,
    /// As preformatted text (plain text, JSON, XML, scripts, styles).
    Text,
    /// The image alone, centered.
    Image,
    None,
}

fn viewer(mime: &str) -> Viewer {
    match mime {
        "text/html" | "application/xhtml+xml" => Viewer::Html,
        _ if mime.starts_with("image/") => Viewer::Image,
        _ if mime.starts_with("text/")
            || mime.ends_with("+json")
            || mime.ends_with("+xml")
            || matches!(
                mime,
                "application/json"
                    | "application/xml"
                    | "application/javascript"
                    | "application/x-javascript"
                    | "application/ecmascript"
                    | "application/manifest+json"
            ) =>
        {
            Viewer::Text
        }
        _ => Viewer::None,
    }
}

fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            _ => escaped.push(c),
        }
    }
    escaped
}

/// The `filename*` (RFC 5987, UTF-8) or `filename` parameter of a
/// `Content-Disposition` header (RFC 6266).
fn disposition_file_name(value: &str) -> Option<String> {
    let mut plain = None;
    for parameter in value.split(';').skip(1) {
        let Some((name, raw)) = parameter.split_once('=') else {
            continue;
        };
        let (name, raw) = (name.trim().to_ascii_lowercase(), raw.trim());
        if name == "filename*" {
            let (charset, rest) = raw.split_once('\'')?;
            let encoded = rest.split_once('\'').map_or(rest, |(_, encoded)| encoded);
            if charset.eq_ignore_ascii_case("utf-8") {
                return String::from_utf8(percent_decode(encoded)).ok();
            }
        } else if name == "filename" {
            plain = Some(raw.trim_matches('"').replace("\\\"", "\""));
        }
    }
    plain.filter(|name| !name.is_empty())
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(&high), Some(&low)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(high), Some(low)) = (hex(high), hex(low))
        {
            decoded.push((high * 16 + low) as u8);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    decoded
}

/// A file name safe to create in the downloads directory: no directories,
/// no hidden or empty names.
fn safe_file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim().trim_start_matches('.').trim();
    if name.is_empty() {
        "download".into()
    } else {
        name.chars().take(200).collect()
    }
}

/// The last path segment of a URL, as a viewer document's title.
fn file_name(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|url| {
            url.path_segments()?
                .rev()
                .find(|segment| !segment.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| url.to_owned())
}

/// A text response shown like browsers do: one wrapped `<pre>`.
fn text_document(response: &crate::net::Response) -> Vec<u8> {
    let bytes = crate::net::decode_html(&response.body, response.charset.as_deref());
    let text = String::from_utf8_lossy(&bytes);
    format!(
        "<!doctype html><meta charset=utf-8><meta name=color-scheme content=\"light dark\"><title>{}</title>\
         <pre style=\"word-wrap: break-word; white-space: pre-wrap\">{}</pre>",
        escape_html(&file_name(&response.url)),
        escape_html(&text)
    )
    .into_bytes()
}

/// An image response: the image centered on a dark page.
fn image_document(url: &str) -> Vec<u8> {
    format!(
        "<!doctype html><meta charset=utf-8><title>{}</title>\
         <body style=\"margin: 0; min-height: 100vh; display: flex; align-items: center; justify-content: center; background: #0e0e0e\">\
         <img src=\"{}\" style=\"max-width: 100%; max-height: 100vh\"></body>",
        escape_html(&file_name(url)),
        escape_html(url)
    )
    .into_bytes()
}

enum Delivery {
    Pending,
    Ready(std::result::Result<Arc<LoadedDocument>, Arc<str>>),
    Cancelled,
}
struct LoadState {
    delivery: Mutex<Delivery>,
    wake: Condvar,
}

/// Clones share one navigation result, including failures, without refetching.
/// Retired requests wake all waiters and can never publish a later response.
#[derive(Clone)]
pub struct DocumentLoad {
    epoch: u64,
    state: Arc<LoadState>,
}
impl DocumentLoad {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn poll(&self) -> Result<Option<Arc<LoadedDocument>>> {
        Self::result(
            &self
                .state
                .delivery
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }
    pub fn wait(&self) -> Result<Arc<LoadedDocument>> {
        let mut delivery = self
            .state
            .delivery
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while matches!(*delivery, Delivery::Pending) {
            delivery = self
                .state
                .wake
                .wait(delivery)
                .unwrap_or_else(|e| e.into_inner());
        }
        Ok(Self::result(&delivery)?.expect("terminal document result"))
    }
    fn result(delivery: &Delivery) -> Result<Option<Arc<LoadedDocument>>> {
        match delivery {
            Delivery::Pending => Ok(None),
            Delivery::Ready(Ok(document)) => Ok(Some(Arc::clone(document))),
            Delivery::Ready(Err(error)) => bail!("{error}"),
            Delivery::Cancelled => bail!("navigation cancelled"),
        }
    }
    fn cancel(&self) {
        *self
            .state
            .delivery
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Delivery::Cancelled;
        self.state.wake.notify_all();
    }
    fn publish(&self, result: Result<LoadedDocument>) {
        let mut delivery = self
            .state
            .delivery
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if matches!(*delivery, Delivery::Pending) {
            *delivery = Delivery::Ready(
                result
                    .map(Arc::new)
                    .map_err(|e| Arc::from(format!("{e:#}"))),
            );
            self.state.wake.notify_all();
        }
    }
}
struct Job {
    url: String,
    load: DocumentLoad,
}
struct QueueState {
    epoch: u64,
    current: Option<DocumentLoad>,
    queued: Option<Job>,
    stopped: bool,
}
struct Queue {
    state: Mutex<QueueState>,
    wake: Condvar,
}
struct Inner {
    queue: Arc<Queue>,
    workers: Vec<JoinHandle<()>>,
}
impl Drop for Inner {
    fn drop(&mut self) {
        {
            let mut state = self
                .queue
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.stopped = true;
            if let Some(load) = state.current.take() {
                load.cancel();
            }
            state.queued.take();
            self.queue.wake.notify_all();
        }
        for worker in self.workers.drain(..) {
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

/// Two fixed fetch workers and one replaceable queued navigation. Running old
/// requests never hold cache/queue locks across I/O. A new epoch wakes retired
/// waiters immediately, including when both workers are occupied. Final loader
/// ownership joins workers under the callback's timeout policy.
#[derive(Clone)]
pub struct NavigationLoader(Arc<Inner>);
impl NavigationLoader {
    pub fn http(fetcher: Arc<crate::net::Fetcher>) -> Self {
        Self::http_with_wake(fetcher, Arc::new(|| {}))
    }
    pub fn http_with_wake(
        fetcher: Arc<crate::net::Fetcher>,
        on_ready: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::new_with_wake(
            move |url| {
                let request = crate::net::HttpRequest::decode(url);
                LoadedDocument::from_response_with_fetcher(
                    fetcher.navigate(url, request.as_ref())?,
                    Some(Arc::clone(&fetcher)),
                )
            },
            on_ready,
        )
    }
    pub fn new(fetch: impl Fn(&str) -> Result<LoadedDocument> + Send + Sync + 'static) -> Self {
        Self::new_with_wake(fetch, Arc::new(|| {}))
    }
    fn new_with_wake(
        fetch: impl Fn(&str) -> Result<LoadedDocument> + Send + Sync + 'static,
        on_ready: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let fetch: Arc<Fetch> = Arc::new(fetch);
        let queue = Arc::new(Queue {
            state: Mutex::new(QueueState {
                epoch: 0,
                current: None,
                queued: None,
                stopped: false,
            }),
            wake: Condvar::new(),
        });
        let mut workers = Vec::new();
        for _ in 0..WORKERS {
            let queue = Arc::clone(&queue);
            let fetch = Arc::clone(&fetch);
            let on_ready = Arc::clone(&on_ready);
            workers.push(thread::spawn(move || {
                loop {
                    let job = {
                        let mut state = queue
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        while state.queued.is_none() && !state.stopped {
                            state = queue
                                .wake
                                .wait(state)
                                .unwrap_or_else(|e| e.into_inner());
                        }
                        if state.stopped {
                            break;
                        }
                        state.queued.take().expect("queued document")
                    };
                    if job.load.poll().is_err() {
                        continue;
                    }
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetch(&job.url)))
                            .unwrap_or_else(|_| {
                                Err(anyhow::anyhow!("document fetch worker panicked"))
                            })
                            .and_then(|document| {
                                document.validate()?;
                                Ok(document)
                            });
                    job.load.publish(result);
                    on_ready();
                }
            }));
        }
        Self(Arc::new(Inner { queue, workers }))
    }
    /// Must be called by the browser before dispatching frame work. None retires
    /// web delivery for a local-file navigation; epochs cannot move backwards.
    pub fn navigate(&self, epoch: u64, url: Option<&str>) -> Result<Option<DocumentLoad>> {
        if let Some(url) = url {
            ensure!(
                crate::net::is_network_url(url),
                "document URL must be HTTP(S)"
            );
        }
        let mut state = self
            .0
            .queue
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ensure!(epoch > state.epoch, "stale navigation epoch");
        if let Some(old) = state.current.take() {
            old.cancel();
        }
        state.queued.take();
        state.epoch = epoch;
        let Some(url) = url else {
            return Ok(None);
        };
        let load = DocumentLoad {
            epoch,
            state: Arc::new(LoadState {
                delivery: Mutex::new(Delivery::Pending),
                wake: Condvar::new(),
            }),
        };
        state.current = Some(load.clone());
        state.queued = Some(Job {
            url: url.into(),
            load: load.clone(),
        });
        self.0.queue.wake.notify_one();
        Ok(Some(load))
    }
    pub fn is_current(&self, epoch: u64) -> bool {
        self.0
            .queue
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .epoch
            == epoch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::Duration,
    };

    #[test]
    fn navigation_wakes_retired_waiters_and_keeps_only_latest_bounded_work() {
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let (started, entered) = mpsc::channel();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let ended = Arc::new(AtomicUsize::new(0));
        let running = Arc::clone(&active);
        let maximum = Arc::clone(&peak);
        let finished = Arc::clone(&ended);
        let loader = NavigationLoader::new(move |url| {
            maximum.fetch_max(running.fetch_add(1, Ordering::AcqRel) + 1, Ordering::AcqRel);
            started.send(url.to_owned()).unwrap();
            if url.contains("slow") {
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                finished.fetch_add(1, Ordering::AcqRel);
            }
            running.fetch_sub(1, Ordering::AcqRel);
            Ok(LoadedDocument {
                html: url.as_bytes().to_vec(),
                url: url.into(),
                download: None,
                stream: None,
            })
        });
        let first = loader
            .navigate(1, Some("http://fixture/slow-first"))
            .unwrap()
            .unwrap();
        assert_eq!(
            entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "http://fixture/slow-first"
        );
        let waiter = first.clone();
        let (woke, waiting) = mpsc::channel();
        let wait = thread::spawn(move || {
            woke.send(waiter.wait().unwrap_err().to_string()).unwrap();
        });
        let second = loader
            .navigate(2, Some("http://fixture/slow-second"))
            .unwrap()
            .unwrap();
        assert_eq!(
            waiting.recv_timeout(Duration::from_secs(1)).unwrap(),
            "navigation cancelled"
        );
        wait.join().unwrap();
        assert_eq!(
            entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "http://fixture/slow-second"
        );
        assert_eq!(ended.load(Ordering::Acquire), 0);
        for epoch in 3..=100 {
            let load = loader
                .navigate(epoch, Some("http://fixture/replaced-queue"))
                .unwrap()
                .unwrap();
            assert!(load.poll().unwrap().is_none());
            if epoch < 100 {
                assert!(loader.is_current(epoch));
            }
        }
        assert!(second.poll().unwrap_err().to_string().contains("cancelled"));
        assert_eq!(
            loader
                .0
                .queue
                .state
                .lock()
                .unwrap()
                .queued
                .as_ref()
                .unwrap()
                .load
                .epoch(),
            100
        );
        assert!(loader.navigate(99, Some("http://fixture/stale")).is_err());
        assert!(loader.navigate(101, Some("file:///outside")).is_err());
        assert!(loader.is_current(100));
        assert!(loader.navigate(101, None).unwrap().is_none());
        assert!(loader.0.queue.state.lock().unwrap().queued.is_none());
        let latest = loader
            .navigate(102, Some("http://fixture/fresh"))
            .unwrap()
            .unwrap();
        release.send(()).unwrap();
        let response = latest.wait().unwrap();
        assert_eq!(response.url, "http://fixture/fresh");
        assert!(Arc::ptr_eq(&response, &latest.wait().unwrap()));
        assert!(Arc::ptr_eq(&response, &latest.poll().unwrap().unwrap()));
        assert_eq!(
            entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "http://fixture/fresh"
        );
        assert_eq!(ended.load(Ordering::Acquire), 1);
        let reload = loader
            .navigate(103, Some("http://fixture/fresh"))
            .unwrap()
            .unwrap();
        assert_eq!(reload.wait().unwrap().url, "http://fixture/fresh");
        assert!(latest.poll().is_err());
        assert_eq!(
            entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "http://fixture/fresh"
        );
        assert!(peak.load(Ordering::Acquire) <= WORKERS);
        release.send(()).unwrap();
        drop(loader);
        assert_eq!(ended.load(Ordering::Acquire), 2);
        assert_eq!(active.load(Ordering::Acquire), 0);
        assert!(
            entered.try_recv().is_err(),
            "superseded queued URLs were fetched"
        );
        assert!(
            reload.poll().is_err(),
            "final owner did not retire result handles"
        );
    }

    #[test]
    fn failures_are_cached_and_workers_recover_with_validated_documents() {
        let count = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::clone(&count);
        let loader = NavigationLoader::new(move |url| {
            attempts.fetch_add(1, Ordering::AcqRel);
            match url {
                "http://fixture/panic" => panic!("fixture failure"),
                "http://fixture/large" => Ok(LoadedDocument {
                    html: vec![0; crate::parser::MAX_HTML_BYTES + 1],
                    url: url.into(),
                    download: None,
                    stream: None,
                }),
                "http://fixture/invalid" => Ok(LoadedDocument {
                    html: Vec::new(),
                    url: "file:///privileged".into(),
                    download: None,
                    stream: None,
                }),
                _ => Ok(LoadedDocument {
                    html: b"<body>recovered".to_vec(),
                    url: url.into(),
                    download: None,
                    stream: None,
                }),
            }
        });
        for (epoch, url, message) in [
            (1, "panic", "worker panicked"),
            (2, "large", "size limit"),
            (3, "invalid", "response URL"),
        ] {
            let load = loader
                .navigate(epoch, Some(&format!("http://fixture/{url}")))
                .unwrap()
                .unwrap();
            assert!(load.wait().unwrap_err().to_string().contains(message));
            assert!(load.wait().unwrap_err().to_string().contains(message));
            assert_eq!(count.load(Ordering::Acquire), epoch as usize);
        }
        let load = loader
            .navigate(4, Some("http://fixture/good"))
            .unwrap()
            .unwrap();
        assert_eq!(load.wait().unwrap().html, b"<body>recovered");
        assert_eq!(count.load(Ordering::Acquire), 4);
    }

    #[test]
    fn response_validation_preserves_charset_and_supported_error_documents() {
        let response = |mime: &str| crate::net::Response {
            url: "http://fixture/final".into(),
            status: 404,
            mime_type: Some(mime.into()),
            charset: Some("windows-1252".into()),
            body: b"<body>caf\xe9".to_vec(),
            status_text: String::new(),
            headers: Vec::new(),
            redirected: false,
            pending: None,
        };
        assert_eq!(
            LoadedDocument::from_response(response("text/html"))
                .unwrap()
                .html,
            "<body>café".as_bytes()
        );
        // Types no viewer shows are downloads (not from error responses).
        assert!(
            LoadedDocument::from_response(response("application/octet-stream"))
                .unwrap_err()
                .to_string()
                .contains("404")
        );
        let mut file = response("application/zip");
        file.status = 200;
        let download = LoadedDocument::from_response(file)
            .unwrap()
            .download
            .unwrap();
        assert_eq!(download.file_name, "final");
        // An attachment, named by the server.
        let mut attachment = response("text/html");
        attachment.status = 200;
        attachment.headers = vec![(
            "Content-Disposition".into(),
            "attachment; filename=\"a b.txt\"; filename*=UTF-8''r%C3%A9sum%C3%A9.pdf".into(),
        )];
        let download = LoadedDocument::from_response(attachment)
            .unwrap()
            .download
            .unwrap();
        assert_eq!(download.file_name, "résumé.pdf");
        assert_eq!(safe_file_name("../.hidden/x"), "_.hidden_x");
        // Text is shown escaped in a <pre>, images in an image document.
        let text = |mime: &str, body: &[u8]| {
            let mut response = response(mime);
            response.body = body.to_vec();
            response.charset = None;
            String::from_utf8(LoadedDocument::from_response(response).unwrap().html).unwrap()
        };
        let json = text("application/json", br#"{"a": "<b>"}"#);
        assert!(json.contains("<title>final</title>"), "{json}");
        assert!(
            json.contains("{&quot;a&quot;: &quot;&lt;b&gt;&quot;}</pre>"),
            "{json}"
        );
        assert!(text("text/plain", b"x < y").contains(">x &lt; y</pre>"));
        assert!(text("image/png", b"").contains("<img src=\"http://fixture/final\""));
    }
}
