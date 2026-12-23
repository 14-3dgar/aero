//! A live scripted page: a driver thread runs one retained script renderer
//! on its real-time event loop (timers, animation frames, posted tasks and
//! resource completions run when due, not when the window repaints) and
//! paints the document whenever it changed, at most once per display frame.
//! As in a browser, the page's thread only lays the frame out (between an
//! animation frame's callbacks and the next task); the renderer's raster
//! thread turns it into pixels meanwhile, and the window picks up the newest
//! frame on its own vsync and forwards input.
use crate::{
    client::RendererKiller,
    page::PageFetch,
    protocol::{self, RenderRequest},
    render_resources::RenderResources,
    resources::ThreadedResourcePool,
    script::{ScriptView, ScriptViewport, client::ScriptClient, process::InputEvent},
};
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Where a renderer sends its frames; settable after spawning, so a renderer
/// can start before the page that will use it exists.
type FrameSink = Arc<Mutex<Option<Box<dyn FnMut(crate::script::client::PaintedFrame) + Send>>>>;

/// A renderer started ahead of its first page (see [`prespawn`]).
struct Spare {
    benchmark: bool,
    client: ScriptClient,
    sink: FrameSink,
}

static SPARE: Mutex<Option<Spare>> = Mutex::new(None);

fn spawn_renderer(
    executable: &std::path::Path,
    benchmark: bool,
) -> Result<(ScriptClient, FrameSink)> {
    let env: &[(&str, &str)] = if benchmark {
        &[("AERO_SCRIPT_LIMITS", "benchmark")]
    } else {
        &[]
    };
    let sink: FrameSink = Arc::new(Mutex::new(None));
    let target = Arc::clone(&sink);
    let client = ScriptClient::spawn_live(
        executable,
        env,
        Box::new(move |frame| {
            if let Ok(mut target) = target.lock()
                && let Some(deliver) = target.as_mut()
            {
                deliver(frame);
            }
        }),
    )?;
    Ok((client, sink))
}

/// Starts the renderer of the first live page now, so that its process
/// start and engine warm-up overlap the window opening (a browser makes its
/// first renderer at startup, not when the first page is ready). The first
/// [`LivePage`] with the same `benchmark` setting takes it.
pub fn prespawn(executable: PathBuf, benchmark: bool) {
    std::thread::Builder::new()
        .name("aero-prespawn".into())
        .spawn(move || {
            if let Ok((client, sink)) = spawn_renderer(&executable, benchmark)
                && let Ok(mut spare) = SPARE.lock()
                && spare.is_none()
            {
                *spare = Some(Spare {
                    benchmark,
                    client,
                    sink,
                });
            }
        })
        .ok();
}

/// Speculatively compiles a large classic script on the idle prespawned
/// renderer (`SPARE`) while the page's HTML is still streaming in, so its
/// stencil is already in `code_cache` when the parser reaches `<script src>`.
#[allow(dead_code)]
pub(crate) fn precompile_on_spare(url: String, bytes: Vec<u8>) {
    if bytes.len() < 32 * 1024 {
        return;
    }
    let Ok(source) = String::from_utf8(bytes) else {
        return;
    };
    if let Ok(mut spare) = SPARE.lock()
        && let Some(spare) = spare.as_mut()
    {
        let perf = std::env::var_os("AERO_PERF").is_some();
        let t_pre = perf.then(Instant::now);
        let _ = spare.client.precompile(url.clone(), source);
        if let Some(t) = t_pre {
            eprintln!(
                "perf precompile_on_spare={:.1}ms url={url}",
                t.elapsed().as_secs_f64() * 1000.0
            );
        }
    }
}

/// Shortest time between two paints (125 Hz cap: avoids 60 Hz beat jitter and
/// supports 120 Hz displays; `RasterSlot` and `Shared::frame` drop stale frames).
const FRAME_INTERVAL: Duration = Duration::from_micros(8_000);
/// How often a loading page is polled for resource completions.
const LOADING_POLL: Duration = Duration::from_millis(4);
/// Active VM budget of each script during load and of each turn (ms): a
/// script that runs longer is stopped alone; the load as a whole gets several
/// times this (benchmarks get longer budgets).
const BUDGET_MS: u64 = 10_000;
const BENCHMARK_BUDGET_MS: u64 = 30_000;
/// A renderer serves at most this many documents, or until it holds this
/// much memory, before the next document gets a fresh one: caches and
/// allocator growth from earlier pages are given back to the system.
const RENDERER_DOCUMENTS: u32 = 20;
const RENDERER_RECYCLE_BYTES: u64 = 768 << 20;
/// While a page is open and idle, how often the driver checks that its
/// renderer is still alive (a crash is shown without waiting for input).
const LIVENESS_POLL: Duration = Duration::from_millis(250);
/// How long the driver may be in one renderer call before leaving its page
/// (a navigation, closing the window) ends the renderer instead of waiting.
const UNRESPONSIVE: Duration = Duration::from_millis(500);

/// `AERO_LIVE_TRACE=1` prints one line per paint and per raster to stderr.
fn trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("AERO_LIVE_TRACE").is_some_and(|v| v == "1"))
}

/// `AERO_FRAME_DUMP=<file.png>` writes the newest page frame there, at most
/// twice a second (a view of the page that does not depend on the window
/// being visible on screen). A writer thread saves the latest frame, so the
/// last one of a burst is never dropped.
fn dump_frame(width: u32, height: u32, pixels: &[u8]) {
    static PATH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    static LATEST: Mutex<Option<image::RgbaImage>> = Mutex::new(None);
    if PATH
        .get_or_init(|| {
            let path = std::env::var_os("AERO_FRAME_DUMP").map(PathBuf::from)?;
            let target = path.clone();
            std::thread::Builder::new()
                .name("aero-frame-dump".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_millis(500));
                        let Some(image) = LATEST.lock().ok().and_then(|mut latest| latest.take())
                        else {
                            continue;
                        };
                        // Written beside the target and renamed, so readers never
                        // see half a file.
                        let partial = target.with_extension("partial.png");
                        if image.save(&partial).is_ok() {
                            let _ = std::fs::rename(&partial, &target);
                        }
                    }
                })
                .ok()?;
            Some(path)
        })
        .is_none()
    {
        return;
    }
    if let Some(image) = image::RgbaImage::from_raw(width, height, pixels.to_vec())
        && let Ok(mut latest) = LATEST.lock()
    {
        *latest = Some(image);
    }
}

/// Input to a live page: either a complete HTML buffer or a streaming channel
/// that delivers chunks as they arrive from the network.
pub enum DocumentInput {
    Complete {
        html: Vec<u8>,
        url: Option<String>,
    },
    Stream {
        url: Option<String>,
        rx: std::sync::mpsc::Receiver<crate::navigation::HtmlStreamMsg>,
    },
}

/// Where a document comes from: called on the driver thread, so a web
/// document can be awaited there. Returns (HTML, document URL).
pub type DocumentSource = Box<dyn FnOnce() -> Result<(Vec<u8>, Option<String>)> + Send>;
/// Streaming variant of [`DocumentSource`].
pub type StreamingDocumentSource = Box<dyn FnOnce() -> Result<DocumentInput> + Send>;

/// The newest painted frame of a live page.
pub struct LiveFrame {
    pub epoch: u64,
    pub width: u32,
    pub height: u32,
    pub scroll_y: f32,
    pub content_height: f32,
    pub display_items: usize,
    /// RGBA, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
    /// Layout (style, layout, frame compositing) and raster time.
    pub layout_us: u64,
    pub raster_us: u64,
}

/// Something the window should act on.
pub enum LiveEvent {
    /// The page navigated (a link, `location`, a form) to this absolute URL.
    Navigate { epoch: u64, url: String },
    /// The page opened a new tab (a `target=_blank` link, `window.open`).
    OpenTab { url: String, background: bool },
    /// The page requested a file download (`<a download>`).
    Download { url: String, filename: String },
    /// A file input asks for files.
    FilePicker {
        epoch: u64,
        picker: crate::script::process::FilePicker,
    },
    /// The page opened a `<select>`'s list of options.
    SelectPopup {
        epoch: u64,
        popup: crate::script::process::SelectPopup,
    },
    /// The user right-clicked the page (and it did not cancel the menu).
    ContextMenu {
        epoch: u64,
        menu: crate::script::process::ContextMenu,
    },
    /// The user copied text from the page.
    Copy { text: String },
    /// The document's session failed; it stays on its last frame.
    Failed { epoch: u64, error: String },
}

enum Command {
    Open {
        epoch: u64,
        source: StreamingDocumentSource,
        fetch: PageFetch,
        size: (u32, u32),
    },
    Resize(u32, u32),
    /// Device pixels per CSS pixel of the frames (zoom times screen scale).
    Scale(f32),
    Input {
        epoch: u64,
        event: InputEvent,
    },
    /// Updates whether the tab is visible (suppresses painting and throttles
    /// background timers/rAF when hidden).
    SetVisible(bool),
    /// Resource completion or preload arrived: wake driver immediately.
    Wake,
}

struct Shared {
    frame: Option<LiveFrame>,
    events: Vec<LiveEvent>,
    /// The cursor over the element under the pointer, and the title of the
    /// open document.
    cursor: String,
    title: String,
    /// The `href` of the link under the pointer (empty: none).
    link: String,
    /// The last search's (match count, active match).
    found: (u32, u32),
    /// The open document's URL as it now is (pushState, fragments).
    url: String,
    /// Whether the open document is still loading (scripts, stylesheets,
    /// images).
    loading: bool,
    /// Since when the driver has been in a renderer call, and how to end that
    /// renderer.
    busy: Option<(Instant, RendererKiller)>,
    /// Current renderer killer (even when idle) so tab drop terminates it promptly.
    killer: Option<RendererKiller>,
    /// Minimum frame_id accepted for the current navigation epoch (paired
    /// atomically under the Shared lock with `frame_epoch` so stale frames
    /// from an earlier document can never be stamped with a newer epoch).
    accept_from: u64,
    frame_epoch: u64,
    /// Whether this tab is currently shown (hidden tabs drop frames & do not wake UI).
    visible: bool,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            frame: None,
            events: Vec::new(),
            cursor: String::new(),
            title: String::new(),
            link: String::new(),
            found: (0, 0),
            url: String::new(),
            loading: false,
            busy: None,
            killer: None,
            accept_from: u64::MAX,
            frame_epoch: 0,
            visible: true,
        }
    }
}

/// Options for the renderer process of a live page.
#[derive(Clone, Default)]
pub struct LiveOptions {
    /// Run documents with `ScriptLimits::benchmark` (local benchmarks such as
    /// Speedometer) instead of the default browsing limits.
    pub benchmark: bool,
    /// Swizzle painted frames from RGBA to BGRA off the UI thread (for GPUI).
    pub bgra: bool,
}

pub struct LivePage {
    commands: Option<Sender<Command>>,
    shared: Arc<Mutex<Shared>>,
    closing: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LivePage {
    /// Starts the driver thread; `wake` is called (from it) when a frame or
    /// an event is ready.
    pub fn spawn(
        executable: PathBuf,
        options: LiveOptions,
        resource_pool: ThreadedResourcePool,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (commands, receiver) = mpsc::channel();
        let driver_wake = commands.clone();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let closing = Arc::new(AtomicBool::new(false));
        let driver = Driver {
            executable,
            options,
            resource_pool,
            outbox: Outbox {
                shared: Arc::clone(&shared),
                wake,
            },
            closing: Arc::clone(&closing),
            driver_wake: Arc::new(move || {
                let _ = driver_wake.send(Command::Wake);
            }),
            client: None,
            client_documents: 0,
            session: None,
            next_frame: 1,
            scale: 1.,
            visible: true,
            stats: Stats::default(),
            probe: std::env::var("AERO_LIVE_PROBE")
                .ok()
                .map(|expression| (expression, Instant::now())),
        };
        let thread = std::thread::Builder::new()
            .name("aero-live-page".into())
            .spawn(move || {
                let mut driver = driver;
                // A bug in the driver fails the open page instead of leaving
                // the window without a driver: the next document starts over.
                while std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    driver.run(&receiver)
                }))
                .is_err()
                {
                    driver.fail(anyhow::anyhow!("internal error in the page driver"));
                }
                driver.close();
            })
            .expect("spawn live page driver");
        Self {
            commands: Some(commands),
            shared,
            closing,
            thread: Some(thread),
        }
    }

    /// Replaces the current document (closing its session) with navigation
    /// `epoch`'s, shown in a viewport of `size` (width, height) CSS px.
    pub fn open(&self, epoch: u64, source: DocumentSource, fetch: PageFetch, size: (u32, u32)) {
        self.open_streaming(
            epoch,
            Box::new(move || {
                let (html, url) = source()?;
                Ok(DocumentInput::Complete { html, url })
            }),
            fetch,
            size,
        );
    }

    /// Like [`Self::open`], accepting a [`StreamingDocumentSource`] so network
    /// HTML can begin parsing as soon as the first chunk arrives.
    pub fn open_streaming(
        &self,
        epoch: u64,
        source: StreamingDocumentSource,
        fetch: PageFetch,
        size: (u32, u32),
    ) {
        self.end_busy_renderer(UNRESPONSIVE);
        self.send(Command::Open {
            epoch,
            source,
            fetch,
            size,
        });
    }
    /// Rasterizes frames `scale` device pixels per CSS pixel (page zoom
    /// times the screen's scale factor); kept across documents.
    pub fn set_scale(&self, scale: f32) {
        self.send(Command::Scale(scale));
    }

    pub fn resize(&self, width: u32, height: u32) {
        self.send(Command::Resize(width, height));
    }
    /// Sets whether this page's tab is currently visible in the browser window.
    /// Hidden pages skip painting, suspend animation frames, and throttle timers.
    pub fn set_visible(&self, visible: bool) {
        self.send(Command::SetVisible(visible));
    }
    /// User input for navigation `epoch`'s document (dropped for others).
    /// Pointer moves queued behind a newer one are skipped.
    pub fn input(&self, epoch: u64, event: InputEvent) {
        self.send(Command::Input { epoch, event });
    }
    /// The newest frame painted since the last call.
    pub fn take_frame(&self) -> Option<LiveFrame> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .frame
            .take()
    }
    /// The CSS cursor keyword for the element under the pointer.
    pub fn cursor(&self) -> String {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cursor
            .clone()
    }
    /// The `href` of the link under the pointer, as written (empty: none).
    pub fn link(&self) -> String {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .link
            .clone()
    }
    /// The last search's (match count, active match).
    pub fn found(&self) -> (u32, u32) {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).found
    }
    /// The open document's title.
    pub fn title(&self) -> String {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .title
            .clone()
    }
    /// The open document's current URL (empty until its first paint).
    pub fn url(&self) -> String {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .url
            .clone()
    }
    /// Whether the open document is still loading its scripts, stylesheets
    /// or images.
    pub fn is_loading(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .loading
    }
    /// How long the page has kept the driver in one renderer call (a script
    /// in a long loop), when it is in one.
    pub fn busy_for(&self) -> Option<Duration> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .busy
            .as_ref()
            .map(|(since, _)| since.elapsed())
    }
    /// Ends the page's renderer if the page is busy (the user stopped an
    /// unresponsive page); the page then fails and the next one gets a fresh
    /// renderer.
    pub fn stop(&self) {
        self.end_busy_renderer(Duration::ZERO);
    }
    pub fn take_events(&self) -> Vec<LiveEvent> {
        std::mem::take(&mut self.shared.lock().unwrap_or_else(|e| e.into_inner()).events)
    }
    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }
    /// Ends the renderer when the driver has been waiting on it for at least
    /// `after`: its document is being left, and a script stuck in a loop would
    /// otherwise hold the driver until its budget runs out.
    fn end_busy_renderer(&self, after: Duration) {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((since, killer)) = &shared.busy
            && since.elapsed() >= after
        {
            killer.kill();
        }
    }
}

impl Drop for LivePage {
    fn drop(&mut self) {
        // Mark closing first so the driver exits quietly without reporting a
        // spurious failure when we terminate the renderer and disconnect.
        self.closing.store(true, Ordering::Release);
        self.commands.take();
        let killer = {
            let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, busy_killer)) = shared.busy.take() {
                busy_killer.kill();
            }
            shared.killer.take()
        };
        if let Some(killer) = killer {
            killer.kill();
        }
        if let Some(thread) = self.thread.take()
            && thread.is_finished()
        {
            let _ = thread.join();
        }
    }
}

/// The open document of the driver.
struct Session {
    epoch: u64,
    url: Option<String>,
    viewport: ScriptViewport,
    resources: RenderResources,
    /// (revision, viewport, scale) of the last paint.
    painted: Option<(u64, u32, u32, u32, u32)>,
    last_paint: Option<Instant>,
    /// Render inputs arrived since the last paint.
    inputs_changed: bool,
    /// Remaining HTML chunks of a streaming network document.
    html_stream: Option<std::sync::mpsc::Receiver<crate::navigation::HtmlStreamMsg>>,
    /// Preload pool for streamed HTML chunks (incremental scanner lives in a driver thread-local).
    preloads: Option<Arc<crate::preload::Preloads>>,
    precompile_tx: Option<std::sync::mpsc::Sender<(String, String)>>,
    /// Speculatively fetched scripts queued for off-thread stencil compilation.
    precompile_rx: Option<std::sync::mpsc::Receiver<(String, String)>>,
}

thread_local! {
    static STREAM_SCANNER: std::cell::RefCell<Option<(u64, crate::preload::StreamingScanner)>> =
        const { std::cell::RefCell::new(None) };
}

/// The driver's side of `Shared`: what it publishes, and the window's wake.
struct Outbox {
    shared: Arc<Mutex<Shared>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
impl Outbox {
    fn publish(&self, f: impl FnOnce(&mut Shared)) {
        let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut shared);
        drop(shared);
        (self.wake)();
    }
    /// Publishes a changed value (and wakes the window) only when it differs.
    fn update(&self, value: &str, field: fn(&mut Shared) -> &mut String) {
        let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if field(&mut shared) != value {
            value.clone_into(field(&mut shared));
            drop(shared);
            (self.wake)();
        }
    }
    /// Takes the page's scroll offset for the next turns and forwards a
    /// navigation it requested.
    fn follow_page(&self, session: &mut Session, client: &mut ScriptClient) {
        session.viewport.scroll_y = client.scroll_y();
        if let Some(url) = client.take_navigation() {
            let epoch = session.epoch;
            self.publish(|shared| shared.events.push(LiveEvent::Navigate { epoch, url }));
        }
        if let Some(picker) = client.take_file_picker() {
            let epoch = session.epoch;
            self.publish(|shared| shared.events.push(LiveEvent::FilePicker { epoch, picker }));
        }
        if let Some(popup) = client.take_select_popup() {
            let epoch = session.epoch;
            self.publish(|shared| shared.events.push(LiveEvent::SelectPopup { epoch, popup }));
        }
        if let Some(menu) = client.take_context_menu() {
            let epoch = session.epoch;
            self.publish(|shared| shared.events.push(LiveEvent::ContextMenu { epoch, menu }));
        }
        let opened = client.take_open_windows();
        if !opened.is_empty() {
            self.publish(|shared| {
                shared
                    .events
                    .extend(opened.into_iter().map(|open| LiveEvent::OpenTab {
                        url: open.url,
                        background: open.background,
                    }))
            });
        }
        let downloads = client.take_downloads();
        if !downloads.is_empty() {
            self.publish(|shared| {
                shared
                    .events
                    .extend(downloads.into_iter().map(|dl| LiveEvent::Download {
                        url: dl.url,
                        filename: dl.filename,
                    }))
            });
        }
    }
}

struct Driver {
    executable: PathBuf,
    options: LiveOptions,
    resource_pool: ThreadedResourcePool,
    outbox: Outbox,
    closing: Arc<AtomicBool>,
    /// Wakes `Driver::run` when a background subresource completes.
    driver_wake: Arc<dyn Fn() + Send + Sync>,
    client: Option<ScriptClient>,
    /// Documents the current renderer has opened.
    client_documents: u32,
    session: Option<Session>,
    /// Id of the next asynchronous paint.
    next_frame: u64,
    /// Device pixels per CSS pixel of painted frames.
    scale: f32,
    /// Whether this tab is currently shown (hidden tabs skip paints and throttle).
    visible: bool,
    stats: Stats,
    /// `AERO_LIVE_PROBE`: an expression logged to the console twice a second.
    probe: Option<(String, Instant)>,
}

/// Driver activity per second, for `AERO_LIVE_TRACE`.
struct Stats {
    since: Instant,
    turns: u32,
    loading_turns: u32,
    advance: Duration,
    waited: Duration,
}
impl Default for Stats {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            turns: 0,
            loading_turns: 0,
            advance: Duration::ZERO,
            waited: Duration::ZERO,
        }
    }
}

impl Driver {
    fn spawn_client(&self) -> Result<ScriptClient> {
        let spare = SPARE
            .lock()
            .ok()
            .and_then(|mut spare| spare.take_if(|spare| spare.benchmark == self.options.benchmark))
            .filter(|spare| !spare.client.killer().exited());
        let (client, sink) = match spare {
            Some(spare) => (spare.client, spare.sink),
            None => spawn_renderer(&self.executable, self.options.benchmark)?,
        };
        if let Ok(mut sink) = sink.lock() {
            *sink = Some(self.frame_sink());
        }
        Ok(client)
    }

    /// Hands this page's frames to the window.
    fn frame_sink(&self) -> Box<dyn FnMut(crate::script::client::PaintedFrame) + Send> {
        let shared = Arc::clone(&self.outbox.shared);
        let wake = Arc::clone(&self.outbox.wake);
        let bgra = self.options.bgra;
        Box::new(move |mut frame| {
            if trace() {
                eprintln!(
                    "live raster id={} raster_us={} items={}",
                    frame.frame_id, frame.raster_us, frame.display_items
                );
            }
            {
                let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.visible || frame.frame_id < guard.accept_from {
                    return;
                }
            }
            dump_frame(frame.width, frame.height, &frame.pixels);
            if bgra {
                for pixel in frame.pixels.chunks_exact_mut(4) {
                    let [r, g, b, a] = [pixel[0], pixel[1], pixel[2], pixel[3]];
                    pixel[0] = b;
                    pixel[1] = g;
                    pixel[2] = r;
                    pixel[3] = a;
                }
            }
            let published = {
                let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.visible || frame.frame_id < guard.accept_from {
                    false
                } else {
                    let epoch = guard.frame_epoch;
                    guard.frame = Some(LiveFrame {
                        epoch,
                        width: frame.width,
                        height: frame.height,
                        scroll_y: frame.scroll_y,
                        content_height: frame.content_height,
                        display_items: frame.display_items,
                        pixels: frame.pixels,
                        layout_us: frame.layout_us,
                        raster_us: frame.raster_us,
                    });
                    true
                }
            };
            if published {
                wake();
            }
        })
    }

    fn run(&mut self, commands: &Receiver<Command>) {
        let mut wait: Option<Duration> = None;
        loop {
            let idle = Instant::now();
            // With a page open, wake up now and then to notice a renderer
            // that ended on its own.
            let timeout = match (wait, &self.client) {
                (wait, Some(_)) if self.session.is_some() => {
                    Some(wait.map_or(LIVENESS_POLL, |wait| wait.min(LIVENESS_POLL)))
                }
                (wait, _) => wait,
            };
            let command = match timeout {
                None => commands.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(wait) => commands.recv_timeout(wait),
            };
            if self.closing.load(Ordering::Acquire) {
                break;
            }
            if self.session.is_some()
                && let Some(client) = &self.client
                && client.killer().exited()
            {
                self.fail(anyhow::anyhow!("renderer exited"));
                wait = None;
                continue;
            }
            self.stats.waited += idle.elapsed();
            self.set_busy(true);
            match command {
                Ok(command) => {
                    // Apply everything queued before running the page again;
                    // coalesce consecutive pointer moves (keep newest) and
                    // consecutive wheel events with the same epoch/modifiers
                    // (sum deltas, keep newest pointer position).
                    let mut queued: Vec<Command> = std::iter::once(command)
                        .chain(commands.try_iter())
                        .collect();
                    // If a newer navigation Open is already queued, drop superseded
                    // Opens and obsolete inputs/wakes that preceded it (keep Resize/Scale).
                    if let Some(last_open) = queued
                        .iter()
                        .rposition(|cmd| matches!(cmd, Command::Open { .. }))
                    {
                        let mut filtered = Vec::with_capacity(queued.len());
                        for (i, cmd) in queued.into_iter().enumerate() {
                            if i < last_open
                                && matches!(
                                    cmd,
                                    Command::Open { .. } | Command::Input { .. } | Command::Wake
                                )
                            {
                                continue;
                            }
                            filtered.push(cmd);
                        }
                        queued = filtered;
                    }
                    let mut queued = queued.into_iter().peekable();
                    while let Some(mut command) = queued.next() {
                        if matches!(command, Command::Wake) {
                            continue;
                        }
                        if (is_pointer_move(&command) && queued.peek().is_some_and(is_pointer_move))
                            || (is_scroll_to(&command) && queued.peek().is_some_and(is_scroll_to))
                        {
                            continue;
                        }
                        if let Command::Input {
                            epoch,
                            event:
                                InputEvent::Wheel {
                                    x,
                                    y,
                                    dx,
                                    dy,
                                    modifiers,
                                },
                        } = &mut command
                        {
                            while let Some(Command::Input {
                                epoch: next_epoch,
                                event:
                                    InputEvent::Wheel {
                                        x: next_x,
                                        y: next_y,
                                        dx: next_dx,
                                        dy: next_dy,
                                        modifiers: next_mods,
                                    },
                            }) = queued.peek()
                                && *next_epoch == *epoch
                                && *next_mods == *modifiers
                            {
                                *x = *next_x;
                                *y = *next_y;
                                *dx += *next_dx;
                                *dy += *next_dy;
                                queued.next();
                            }
                        }
                        self.handle(command);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            wait = match self.step() {
                Ok(wait) => wait,
                Err(error) => {
                    self.fail(error);
                    None
                }
            };
            self.set_busy(false);
        }
    }

    /// Closes the open document when the window goes away.
    fn close(&mut self) {
        if let Some(mut client) = self.client.take() {
            let _ = client.terminate();
        }
        self.outbox
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .killer = None;
    }

    /// Publishes that the driver is (or is no longer) in renderer calls.
    fn set_busy(&self, busy: bool) {
        let busy = busy
            .then(|| {
                self.client
                    .as_ref()
                    .map(|client| (Instant::now(), client.killer()))
            })
            .flatten();
        self.outbox
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .busy = busy;
    }

    fn handle(&mut self, command: Command) {
        let result = match command {
            Command::Open {
                epoch,
                source,
                fetch,
                size,
            } => self.open(epoch, source, fetch, size),
            Command::Resize(width, height) => {
                if let Some(session) = &mut self.session {
                    session.viewport.width = width;
                    session.viewport.height = height;
                }
                Ok(())
            }
            Command::Input { epoch, event } => self.input(epoch, event),
            Command::Scale(scale) => {
                if scale.is_finite() && scale > 0. {
                    self.scale = scale;
                }
                Ok(())
            }
            Command::SetVisible(visible) => {
                if self.visible != visible {
                    self.visible = visible;
                    {
                        let mut shared =
                            self.outbox.shared.lock().unwrap_or_else(|e| e.into_inner());
                        shared.visible = visible;
                        if !visible {
                            shared.frame = None;
                        }
                    }
                    if let Some(client) = &mut self.client {
                        let _ = client.set_visible(visible);
                    }
                    if visible && let Some(session) = &mut self.session {
                        session.inputs_changed = true;
                        session.last_paint = None;
                    }
                }
                Ok(())
            }
            Command::Wake => Ok(()),
        };
        if let Err(error) = result {
            self.fail(error);
        }
    }

    fn open(
        &mut self,
        epoch: u64,
        source: StreamingDocumentSource,
        fetch: PageFetch,
        (width, height): (u32, u32),
    ) -> Result<()> {
        let viewport = ScriptViewport {
            width,
            height,
            scroll_y: 0.,
        };
        // Every subresource request of the document goes through its
        // speculative fetches (started once its markup is here).
        let preloads = crate::preload::Preloads::new(fetch);
        let fetch = preloads.fetch();
        // Reuse the renderer when its previous document closes cleanly,
        // unless it served many documents or grew large.
        if self.session.take().is_some()
            && let Some(client) = &mut self.client
            && client.close().is_err()
        {
            self.client = None;
        }
        if let Some(client) = &mut self.client
            && (self.client_documents >= RENDERER_DOCUMENTS
                || resident_bytes(client.process_id()) > RENDERER_RECYCLE_BYTES)
        {
            let _ = client.terminate();
            self.client = None;
        }
        let session = Session {
            epoch,
            url: None,
            viewport,
            resources: RenderResources::new(
                self.resource_pool
                    .render_loader({
                        let fetch = Arc::clone(&fetch);
                        move |url| fetch(url)
                    })
                    .with_wake(Arc::clone(&self.driver_wake)),
            ),
            painted: None,
            last_paint: None,
            inputs_changed: false,
            html_stream: None,
            preloads: None,
            precompile_tx: None,
            precompile_rx: None,
        };
        // A failed open still owns the epoch (its error is reported for it).
        let input = match source() {
            Ok(document) => document,
            Err(error) => {
                self.session = Some(session);
                return Err(error);
            }
        };
        let (html, url, html_stream) = match input {
            DocumentInput::Complete { html, url } => (html, url, None),
            DocumentInput::Stream { url, rx } => {
                // Wait for the first chunk (and drain any already-buffered ones)
                // so the parser starts immediately with real bytes.
                let mut initial = Vec::new();
                let mut eof = false;
                match rx.recv() {
                    Ok(crate::navigation::HtmlStreamMsg::Data(chunk)) => {
                        initial.extend_from_slice(&chunk);
                    }
                    Ok(crate::navigation::HtmlStreamMsg::Eof) | Err(_) => {
                        eof = true;
                    }
                    Ok(crate::navigation::HtmlStreamMsg::Err(msg)) => {
                        self.session = Some(session);
                        anyhow::bail!("{msg}");
                    }
                }
                while !eof {
                    match rx.try_recv() {
                        Ok(crate::navigation::HtmlStreamMsg::Data(chunk)) => {
                            initial.extend_from_slice(&chunk);
                        }
                        Ok(crate::navigation::HtmlStreamMsg::Eof)
                        | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            eof = true;
                        }
                        Ok(crate::navigation::HtmlStreamMsg::Err(msg)) => {
                            self.session = Some(session);
                            anyhow::bail!("{msg}");
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    }
                }
                (initial, url, (!eof).then_some(rx))
            }
        };
        let mut precompile_tx = None;
        let mut precompile_rx = None;
        STREAM_SCANNER.with(|s| *s.borrow_mut() = None);
        if let Some(url) = &url {
            let (tx, rx) = std::sync::mpsc::channel();
            if html_stream.is_some() {
                if let Some(mut s) = crate::preload::StreamingScanner::new(url) {
                    let classified = s.feed(&html);
                    preloads.start_with_precompile(classified, Some(tx.clone()));
                    STREAM_SCANNER.with(|slot| *slot.borrow_mut() = Some((epoch, s)));
                }
                precompile_tx = Some(tx);
            } else {
                let classified = crate::preload::scan_classified(&html, url);
                preloads.start_with_precompile(classified, Some(tx));
            }
            precompile_rx = Some(rx);
        }
        let client = match self.client.take() {
            Some(client) => client,
            None => {
                self.client_documents = 0;
                self.spawn_client()?
            }
        };
        self.client_documents += 1;
        let client = self.client.insert(client);
        let killer = client.killer();
        let busy = (Instant::now(), killer.clone());
        // Update accept_from and frame_epoch atomically under Shared so in-flight
        // frames from an earlier document can never be stamped with this epoch.
        {
            let mut shared = self.outbox.shared.lock().unwrap_or_else(|e| e.into_inner());
            shared.accept_from = self.next_frame;
            shared.frame_epoch = epoch;
            shared.frame = None;
            shared.killer = Some(killer);
            shared.busy = Some(busy);
        }
        let is_streaming = html_stream.is_some();
        self.session = Some(Session {
            url: url.clone(),
            html_stream,
            preloads: Some(preloads),
            precompile_tx,
            precompile_rx,
            ..session
        });
        self.outbox.publish(|shared| {
            shared.cursor.clear();
            shared.link.clear();
            shared.found = (0, 0);
            shared.loading = true;
            shared.title.clear();
            shared.url.clear();
        });
        let state = document_state(url.as_deref(), &fetch);
        let loader = self
            .resource_pool
            .loader(move |url| fetch(url))
            .with_wake(Arc::clone(&self.driver_wake));
        let budget = if self.options.benchmark {
            BENCHMARK_BUDGET_MS
        } else {
            BUDGET_MS
        };
        let view = ScriptView {
            width: viewport.width,
            height: viewport.height,
            scroll_y: viewport.scroll_y,
            url,
            resources: Vec::new(),
        };
        let errors = if is_streaming {
            client.open_streaming_with_state(html, budget, view, state, Box::new(loader))?
        } else {
            client.open_progressive_with_state(html, budget, view, state, Box::new(loader))?
        };
        report(&errors, "page script");
        if !self.visible {
            let _ = client.set_visible(false);
        }
        let session = self.session.as_mut().expect("just opened");
        self.outbox.follow_page(session, client);
        Ok(())
    }

    fn input(&mut self, epoch: u64, event: InputEvent) -> Result<()> {
        let (Some(session), Some(client)) = (&mut self.session, &mut self.client) else {
            return Ok(());
        };
        if session.epoch != epoch {
            return Ok(());
        }
        let kind = input_kind(&event);
        let started = trace().then(Instant::now);
        let pointer = matches!(
            event,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerDown { .. }
                | InputEvent::PointerUp { .. }
                | InputEvent::PointerLeave
                | InputEvent::Wheel { .. }
        );
        let outcome = client.input(event)?;
        if let Some(started) = started {
            eprintln!(
                "live input kind={kind} us={}",
                started.elapsed().as_micros()
            );
        }
        report(&outcome.errors, "page input");
        if pointer {
            self.outbox
                .update(&outcome.cursor, |shared| &mut shared.cursor);
            self.outbox
                .update(outcome.link.as_deref().unwrap_or_default(), |shared| {
                    &mut shared.link
                });
        }
        if let Some(found) = outcome.found {
            self.outbox.publish(|shared| shared.found = found);
        }
        if let Some(text) = outcome.clipboard {
            self.outbox
                .publish(|shared| shared.events.push(LiveEvent::Copy { text }));
        }
        self.outbox.follow_page(session, client);
        Ok(())
    }

    /// Runs the page until nothing is runnable (or after an animation frame),
    /// paints it if it changed, and returns how long to wait for the next task
    /// (None: until a command arrives).
    fn step(&mut self) -> Result<Option<Duration>> {
        let (Some(session), Some(client)) = (&mut self.session, &mut self.client) else {
            return Ok(None);
        };
        // Forward any speculatively fetched `<head>` scripts to the renderer's
        // non-blocking off-thread stencil compiler.
        if let Some(rx) = &session.precompile_rx {
            let mut disconnected = false;
            loop {
                match rx.try_recv() {
                    Ok((url, source)) => {
                        let _ = client.precompile(url, source);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected {
                session.precompile_rx = None;
            }
        }
        // Feed any newly-arrived HTML chunks of a streaming document.
        if let Some(rx) = &session.html_stream {
            let mut chunk = Vec::new();
            let mut eof = false;
            loop {
                match rx.try_recv() {
                    Ok(crate::navigation::HtmlStreamMsg::Data(bytes)) => {
                        chunk.extend_from_slice(&bytes);
                    }
                    Ok(crate::navigation::HtmlStreamMsg::Eof)
                    | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        eof = true;
                        break;
                    }
                    Ok(crate::navigation::HtmlStreamMsg::Err(msg)) => {
                        session.html_stream = None;
                        anyhow::bail!("{msg}");
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
            if eof {
                session.html_stream = None;
            }
            if !chunk.is_empty()
                && let Some(preloads) = &session.preloads
            {
                let newly = STREAM_SCANNER.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    match slot.as_mut() {
                        Some((ep, scanner)) if *ep == session.epoch => scanner.feed(&chunk),
                        _ => Vec::new(),
                    }
                });
                if !newly.is_empty() {
                    preloads.start_with_precompile(newly, session.precompile_tx.clone());
                }
            }
            if eof {
                STREAM_SCANNER.with(|slot| *slot.borrow_mut() = None);
                session.precompile_tx = None;
            }
            if !chunk.is_empty() || eof {
                let errors = client.feed_html(chunk, eof)?;
                report(&errors, "page html");
            }
        }
        // Render inputs (images, fonts) fetched for earlier paints.
        if session.resources.poll()? {
            let request = RenderRequest {
                version: protocol::VERSION,
                request_id: session.epoch,
                html: Vec::new(),
                width: session.viewport.width,
                height: session.viewport.height,
                scroll_y: session.viewport.scroll_y,
                url: session.url.clone(),
                // The renderer keeps earlier inputs: send only new ones.
                resources: session.resources.take_new_inputs().to_vec(),
                discovery_only: false,
                diagnostics: false,
            };
            client.update_render_inputs(&request)?;
            session.inputs_changed = true;
        }
        let advance = Instant::now();
        let errors = client.advance_with_viewport(0., Some(session.viewport))?;
        report(&errors, "page task");
        self.outbox.follow_page(session, client);
        if let Some((expression, last)) = &mut self.probe
            && last.elapsed() >= Duration::from_millis(500)
        {
            *last = Instant::now();
            // `AERO_LIVE_PROBE_REALMS=n`: also in the first n-1 frames'
            // documents (cross-origin ones included: this is diagnostics).
            let realms = std::env::var("AERO_LIVE_PROBE_REALMS")
                .ok()
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 32);
            for realm in 0..realms {
                let source = format!(
                    "try {{ console.log('probe[{realm}]:', JSON.stringify({expression})) }} catch (e) {{ console.log('probe error:', String(e)) }}"
                );
                let errors = if realm == 0 {
                    client.evaluate(source)?
                } else {
                    client.evaluate_in(realm, source).unwrap_or_default()
                };
                report(&errors, "probe");
            }
        }
        // The renderer already prints the page console to stderr.
        client.take_console();
        if trace() {
            let stats = &mut self.stats;
            stats.advance += advance.elapsed();
            stats.turns += 1;
            stats.loading_turns += u32::from(client.is_loading());
            if stats.since.elapsed() >= Duration::from_secs(1) {
                eprintln!(
                    "live stats turns={} loading_turns={} advance_ms={} waited_ms={} delay={:?}",
                    stats.turns,
                    stats.loading_turns,
                    stats.advance.as_millis(),
                    stats.waited.as_millis(),
                    client.next_delay_ms()
                );
                *stats = Stats::default();
            }
        }
        let viewport = session.viewport;
        let scale = self.scale;
        let key = (
            client.revision(),
            viewport.width,
            viewport.height,
            viewport.scroll_y.to_bits(),
            scale.to_bits(),
        );
        // A page may ask for a timer centuries away (or NaN): clamp it.
        let mut wait = client.next_delay_ms().map(|ms| {
            Duration::try_from_secs_f64(ms.max(0.) / 1000.)
                .unwrap_or(Duration::MAX)
                .min(Duration::from_secs(3600))
        });
        if self.probe.is_some() {
            wait = Some(wait.map_or(Duration::from_millis(500), |w| {
                w.min(Duration::from_millis(500))
            }));
        }
        if self.visible && (session.painted != Some(key) || session.inputs_changed) {
            let since = session.last_paint.map_or(FRAME_INTERVAL, |t| t.elapsed());
            if since >= FRAME_INTERVAL {
                session.last_paint = Some(Instant::now());
                let frame_id = self.next_frame;
                self.next_frame += 1;
                let started = Instant::now();
                let frame = client.paint_async(viewport, frame_id, scale)?;
                if trace() {
                    eprintln!(
                        "live paint id={frame_id} layout_us={} round_trip_us={}",
                        frame.layout_us,
                        started.elapsed().as_micros()
                    );
                }
                session.painted = Some((
                    frame.revision,
                    viewport.width,
                    viewport.height,
                    viewport.scroll_y.to_bits(),
                    scale.to_bits(),
                ));
                session.inputs_changed = false;
                self.outbox.update(&frame.title, |shared| &mut shared.title);
                self.outbox.update(&frame.url, |shared| &mut shared.url);
                let missing: Vec<String> = frame
                    .missing
                    .iter()
                    .filter(|url| !client.stylesheet_pending(url))
                    .cloned()
                    .collect();
                session.resources.discover(&missing)?;
            } else {
                let due = FRAME_INTERVAL - since;
                wait = Some(wait.map_or(due, |wait| wait.min(due)));
            }
        }
        let (Some(session), Some(client)) = (&self.session, &self.client) else {
            return Ok(wait);
        };
        let loading =
            client.is_loading() || session.resources.is_loading() || session.html_stream.is_some();
        // Subresource completions wake `Driver::run` directly via `Command::Wake`.
        // Only poll at `LOADING_POLL` while streaming HTML chunks or awaiting
        // background script precompilation; otherwise sleep until the next
        // completion/timer wakeup (bounded by LIVENESS_POLL).
        if session.html_stream.is_some() || session.precompile_rx.is_some() {
            wait = Some(wait.map_or(LOADING_POLL, |wait| wait.min(LOADING_POLL)));
        }
        let mut shared = self.outbox.shared.lock().unwrap_or_else(|e| e.into_inner());
        if shared.loading != loading {
            shared.loading = loading;
            drop(shared);
            (self.outbox.wake)();
        }
        Ok(wait)
    }

    fn fail(&mut self, error: anyhow::Error) {
        if self.closing.load(Ordering::Acquire) {
            self.session = None;
            return;
        }
        let epoch = self.session.as_ref().map_or(0, |session| session.epoch);
        eprintln!("page session failed: {error:#}");
        STREAM_SCANNER.with(|slot| *slot.borrow_mut() = None);
        self.set_busy(false);
        let error = describe_failure(&error);
        // The renderer may be in any state after a failure: start a new one
        // for the next document.
        if let Some(mut client) = self.client.take() {
            let _ = client.terminate();
        }
        self.session = None;
        self.outbox.publish(|shared| {
            shared.killer = None;
            shared.loading = false;
            shared.events.push(LiveEvent::Failed { epoch, error });
        });
    }
}

/// Resident memory of a process (0 when unknown), from /proc.
/// The browser's cookies and storage for a document at `url`; the page
/// fetch answers encoded reads (net/cookies.rs, storage.rs) like resources.
fn document_state(url: Option<&str>, fetch: &PageFetch) -> crate::script::process::DocumentState {
    let Some(url) = url else {
        return Default::default();
    };
    let cookies = if crate::net::is_network_url(url) {
        fetch(&crate::net::CookieAccess::Read { url: url.into() }.encode())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let storage = fetch(&crate::storage::StorageAccess::Read { url: url.into() }.encode())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    crate::script::process::DocumentState { cookies, storage }
}

fn resident_bytes(pid: u32) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/statm"))
        .ok()
        .and_then(|statm| statm.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map_or(0, |pages| pages * 4096)
}

/// What to tell the user about a failed page: a renderer that went away
/// (crashed, ran out of memory, or was stopped) reads as such instead of
/// as the IPC error the driver saw.
fn describe_failure(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    let ended = [
        "read IPC",
        "failed to fill whole buffer",
        "Broken pipe",
        "renderer exited",
        "ended after an internal error",
    ];
    if ended.iter().any(|needle| text.contains(needle)) {
        "The page's renderer process ended: it crashed, ran out of memory or was stopped.".into()
    } else {
        text
    }
}

fn is_pointer_move(command: &Command) -> bool {
    matches!(
        command,
        Command::Input {
            event: InputEvent::PointerMove { .. },
            ..
        }
    )
}

fn is_scroll_to(command: &Command) -> bool {
    matches!(
        command,
        Command::Input {
            event: InputEvent::ScrollTo { .. },
            ..
        }
    )
}

fn input_kind(event: &InputEvent) -> &'static str {
    match event {
        InputEvent::PointerMove { .. } => "move",
        InputEvent::PointerDown { .. } => "down",
        InputEvent::PointerUp { .. } => "up",
        InputEvent::PointerLeave => "leave",
        InputEvent::Wheel { .. } => "wheel",
        InputEvent::ScrollTo { .. } => "scroll",
        InputEvent::KeyDown { .. } => "keydown",
        InputEvent::KeyUp { .. } => "keyup",
        InputEvent::Paste { .. } => "paste",
        InputEvent::Find { .. } => "find",
        InputEvent::ChooseOption { .. } => "choose",
        InputEvent::ChooseFiles { .. } => "files",
    }
}

fn report(errors: &[String], kind: &str) {
    for error in errors {
        eprintln!("{kind}: {error}");
    }
}
