//! Experimental retained-document renderer protocol. Transport stays length-bounded;
//! the host supplies resource bytes and the renderer performs no resource I/O.
use super::ScriptEngine;
use crate::protocol::{self, Frame, RenderRequest};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    io::{BufRead, Write},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    pub request_id: u64,
    pub command: Command,
}

#[derive(Serialize, Deserialize)]
pub enum Command {
    Open {
        #[serde(with = "crate::protocol::base64_vec")]
        html: Vec<u8>,
        budget_ms: u64,
        url: Option<String>,
        resource_loading: bool,
        #[serde(default)]
        view: Option<super::ScriptView>,
    },
    OpenConcurrent {
        #[serde(with = "crate::protocol::base64_vec")]
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
    },
    OpenProgressive {
        #[serde(with = "crate::protocol::base64_vec")]
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        /// The browser's cookies and storage for the document's URL.
        #[serde(default)]
        state: DocumentState,
        /// When true, `html` is only the initial prefix and more chunks follow
        /// via [`Command::FeedHtml`].
        #[serde(default)]
        streaming: bool,
    },
    /// Appends HTML bytes to a streaming document parser.
    FeedHtml {
        #[serde(with = "crate::protocol::base64_vec")]
        chunk: Vec<u8>,
        eof: bool,
    },
    SupplyCompletion(Option<super::resources::ResourceCompletion>),
    ResourceFailure(String),
    SupplyResource(protocol::Resource),
    Render(RenderRequest),
    RenderRetained(RenderRequest),
    UpdateRenderInputs(RenderRequest),
    Evaluate {
        source: String,
    },
    /// Evaluates `source` in the document realm `realm` (0: the top-level
    /// document; iframes' documents follow), for diagnostics.
    EvaluateIn {
        realm: usize,
        source: String,
    },
    Advance {
        timestamp_ms: f64,
        #[serde(default)]
        viewport: Option<super::ScriptViewport>,
    },
    /// Lays out (reusing the script observation layouts) and rasterizes the
    /// document with its frames at `viewport`; the reply is `Painted`,
    /// followed on the wire by its RGBA pixels.
    Paint {
        viewport: super::ScriptViewport,
        /// Non-zero: rasterize on the renderer's raster thread. The reply
        /// (`Painted` without pixels) comes after layout; the pixels follow
        /// later as an unsolicited `Raster` message with this id. Frames
        /// still queued when a newer paint arrives are skipped.
        #[serde(default)]
        frame_id: u64,
        /// Device pixels per CSS pixel of the frame (page zoom times the
        /// screen's scale): only the raster is larger; layout, scroll
        /// offsets and the reply stay in CSS pixels.
        #[serde(default = "unit_scale")]
        scale: f32,
    },
    Click {
        target: ClickTarget,
        x: f32,
        y: f32,
    },
    /// Trusted user input; the reply is `Input`.
    Input(InputEvent),
    /// Speculatively compiles a classic script into the renderer's stencil
    /// cache while the document HTML is still streaming in.
    Precompile {
        url: String,
        source: String,
    },
    /// Updates whether the tab is visible; hidden tabs throttle timers/rAF,
    /// suspend video frame polling, and fire `visibilitychange`.
    SetVisible {
        visible: bool,
    },
    Close,
}

/// What the browser keeps for a document's origin, given to the renderer
/// when the document opens: its `document.cookie` string (net/cookies.rs)
/// and its `localStorage` and `sessionStorage` items (storage.rs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentState {
    pub cookies: String,
    pub storage: crate::storage::StorageSnapshot,
}

/// Modifier keys held during an input event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub meta: bool,
}
impl Modifiers {
    /// The bit set `input.js` reads: 1 Shift, 2 Control, 4 Alt, 8 Meta.
    fn bits(self) -> u8 {
        u8::from(self.shift)
            | u8::from(self.control) << 1
            | u8::from(self.alt) << 2
            | u8::from(self.meta) << 3
    }
}

/// User input at the top-level document. Points are viewport coordinates
/// (CSS px); buttons are DOM `MouseEvent.button` numbers (0 primary, 1
/// auxiliary, 2 secondary). The renderer hit-tests pointer events in its
/// current layout and runs the events' default actions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    PointerMove {
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    PointerDown {
        x: f32,
        y: f32,
        button: u8,
        /// 1 for a single press, 2 for the second press of a double click…
        clicks: u8,
        modifiers: Modifiers,
    },
    PointerUp {
        x: f32,
        y: f32,
        button: u8,
        clicks: u8,
        modifiers: Modifiers,
    },
    /// The pointer left the page.
    PointerLeave,
    /// A wheel or touchpad scroll by (`dx`, `dy`) CSS px over (`x`, `y`).
    Wheel {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        modifiers: Modifiers,
    },
    /// Scroll the top-level viewport directly to `y` CSS px (scrollbar drag/click,
    /// history scroll restoration).
    ScrollTo { y: f32 },
    /// `key` and `code` are DOM `KeyboardEvent` values; `text` is what the
    /// key types (None for keys that type nothing, or shortcuts).
    KeyDown {
        key: String,
        code: String,
        text: Option<String>,
        repeat: bool,
        modifiers: Modifiers,
    },
    KeyUp {
        key: String,
        code: String,
        modifiers: Modifiers,
    },
    /// The user pasted `text` (after the key that asked for it).
    Paste { text: String },
    /// Find in page: `text` again moves to the next match (`backward`:
    /// the previous one); empty text ends finding.
    Find { text: String, backward: bool },
    /// The user picked option `index` of the opened `<select>` (-1:
    /// closed the list without choosing).
    ChooseOption { index: i32 },
    /// The files the user chose for the file input that asked
    /// (`PageState::file_picker`); `None`: they canceled the picker.
    ChooseFiles { files: Option<Vec<ChosenFile>> },
}

/// A file the user chose for a file input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChosenFile {
    pub name: String,
    /// Its MIME type, guessed from the name ("" when unknown).
    pub mime: String,
    /// Last modification, in milliseconds since the Unix epoch.
    pub last_modified_ms: f64,
    /// The content, base64-encoded.
    pub data: String,
}

/// A file input asking the browser for files.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FilePicker {
    /// Several files may be chosen.
    pub multiple: bool,
    /// The input's `accept` attribute (file types it prefers).
    pub accept: String,
}

/// A download requested by `<a download>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DownloadRequest {
    pub url: String,
    #[serde(default)]
    pub filename: String,
}

/// Page state a host follows, reported with each turn's reply.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PageState {
    /// The top-level document's scroll offset (CSS px). The page owns it:
    /// wheel input, keyboard scrolling and script change it.
    pub scroll_y: f32,
    /// A navigation of the top-level document the page started (link
    /// activation, `location`), as an absolute URL.
    pub navigation: Option<String>,
    /// New tabs the page opened (`target=_blank` links, `window.open`).
    #[serde(default)]
    pub open_windows: Vec<OpenWindow>,
    /// Downloads requested via `<a download>`.
    #[serde(default)]
    pub downloads: Vec<DownloadRequest>,
    /// A `<select>` the user opened: the browser shows its options and
    /// answers with `InputEvent::ChooseOption`.
    #[serde(default)]
    pub select_popup: Option<SelectPopup>,
    /// A right click the page let through: the browser shows its menu.
    #[serde(default)]
    pub context_menu: Option<ContextMenu>,
    /// A file input the user activated: the browser shows a file picker
    /// and answers with `InputEvent::ChooseFiles`.
    #[serde(default)]
    pub file_picker: Option<FilePicker>,
}

/// What a right click was on, for the browser's context menu.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextMenu {
    /// The pointer position (viewport CSS px).
    pub x: f32,
    pub y: f32,
    /// The absolute URL of the link under the pointer.
    pub link: Option<String>,
    /// The absolute URL of the image under the pointer.
    pub image: Option<String>,
    /// The selected text, when the click was on or in a selection.
    pub selection: String,
    /// Whether the click was in an editable control (paste works there).
    pub editable: bool,
}

/// The options of an opened `<select>`, and where it is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelectPopup {
    /// The select's border box in the viewport (CSS px).
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub options: Vec<PopupOption>,
    /// Index into `options` of the selected one (-1: none).
    pub selected: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PopupOption {
    pub label: String,
    pub disabled: bool,
    /// An `<optgroup>` heading, not an option (not counted in indices
    /// sent back).
    #[serde(default)]
    pub group: bool,
    /// An option inside an `<optgroup>` (shown indented).
    #[serde(default)]
    pub grouped: bool,
    /// The option's index in the select (-1 for a heading).
    pub index: i32,
}

/// A new top-level browsing context the page asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenWindow {
    /// The absolute URL to load in it.
    pub url: String,
    /// Opened without taking focus (a Ctrl-click or middle click).
    pub background: bool,
}

#[derive(Serialize, Deserialize)]
pub enum ClickTarget {
    Node(crate::dom::NodeId),
    ElementId(String),
    Body,
}

#[derive(Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    pub request_id: u64,
    pub result: Result<Reply, String>,
    /// Raw bytes sent after the message (a `Painted` reply's pixels).
    #[serde(skip)]
    pub pixels: Vec<u8>,
}

impl crate::client::Message for Response {
    fn trailer(&self) -> usize {
        match &self.result {
            Ok(Reply::Painted { bytes, .. } | Reply::Raster { bytes, .. }) => *bytes,
            _ => 0,
        }
    }
    fn unsolicited(&self) -> bool {
        self.request_id == 0 && matches!(self.result, Ok(Reply::Raster { .. }))
    }
    fn attach(&mut self, bytes: Vec<u8>) {
        self.pixels = bytes;
    }
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    ResourceNeeded {
        url: String,
    },
    ResourceStarted {
        id: u64,
        url: String,
    },
    RenderResourceStarted {
        id: u64,
        url: String,
    },
    ResourcePoll {
        wait: bool,
    },
    ResourceWait {
        timeout_ms: u64,
    },
    ResourceCancelled {
        id: u64,
    },
    SessionFailed {
        error: String,
    },
    Ready {
        errors: Vec<String>,
        revision: u64,
        #[serde(default)]
        loading: bool,
        /// Console output since the previous reply that carried console output.
        #[serde(default)]
        console: Vec<super::ConsoleMessage>,
        /// Document time (ms) at which the next task becomes runnable; None
        /// when nothing is scheduled. Hosts can wake for it instead of polling.
        #[serde(default)]
        next_deadline: Option<f64>,
        /// Milliseconds until that task is runnable (0 when one is runnable
        /// now), measured on the renderer's clock.
        #[serde(default)]
        next_delay_ms: Option<f64>,
        #[serde(default)]
        page: PageState,
    },
    Input {
        errors: Vec<String>,
        revision: u64,
        loading: bool,
        console: Vec<super::ConsoleMessage>,
        /// A listener cancelled the event (its default action did not run).
        default_prevented: bool,
        /// The CSS cursor keyword for the element under the pointer.
        cursor: String,
        /// Text the user copied or cut, for the system clipboard.
        clipboard: Option<String>,
        /// The `href` of the link under the pointer (top-level document).
        #[serde(default)]
        link: Option<String>,
        /// After a search: the number of matches and the active one.
        #[serde(default)]
        found: Option<(u32, u32)>,
        page: PageState,
    },
    Painted {
        revision: u64,
        loading: bool,
        #[serde(default)]
        console: Vec<super::ConsoleMessage>,
        width: u32,
        height: u32,
        scroll_y: f32,
        content_height: f32,
        display_items: usize,
        /// Subresources the layout lacked; the host fetches them and sends
        /// them as render inputs.
        missing: Vec<String>,
        /// Length of the RGBA pixel trailer (width × height × 4).
        bytes: usize,
        layout_us: u64,
        raster_us: u64,
        /// The document's title (`<title>` text, whitespace collapsed).
        #[serde(default)]
        title: String,
        /// The top-level document's URL (changes with pushState and
        /// fragment navigations).
        #[serde(default)]
        url: String,
    },
    /// A frame rasterized off the main thread (request id 0, sent between
    /// replies), followed by its RGBA pixels.
    Raster {
        frame_id: u64,
        revision: u64,
        width: u32,
        height: u32,
        scroll_y: f32,
        content_height: f32,
        display_items: usize,
        bytes: usize,
        layout_us: u64,
        raster_us: u64,
    },
    Frame(Box<Frame>),
    Rendered {
        frame: Box<Frame>,
        revision: u64,
        loading: bool,
        #[serde(default)]
        console: Vec<super::ConsoleMessage>,
    },
    Clicked {
        errors: Vec<String>,
        revision: u64,
        default_prevented: bool,
        href: Option<String>,
        #[serde(default)]
        loading: bool,
        #[serde(default)]
        console: Vec<super::ConsoleMessage>,
    },
    Closed,
}

pub(super) fn respond(output: &mut impl Write, id: u64, result: Result<Reply>) -> Result<()> {
    respond_with(output, id, result, &[])
}

/// Writes a reply followed by raw trailer bytes (see `Message::trailer`).
fn respond_with(
    output: &mut impl Write,
    id: u64,
    result: Result<Reply>,
    trailer: &[u8],
) -> Result<()> {
    let response = Response {
        version: protocol::VERSION,
        request_id: id,
        result: result.map_err(|e| format!("{e:#}")),
        pixels: Vec::new(),
    };
    if trailer.is_empty() {
        return protocol::write_message(output, &response);
    }
    // One flush for the message and its trailer: a `MessageWriter` writes
    // them as one unit, never split by the raster thread's frames.
    output.write_all(&framed(&response, trailer)?)?;
    output.flush()?;
    Ok(())
}

/// A length-prefixed JSON header (ready to be followed by raw trailer bytes).
fn framed_header(response: &Response) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(response)?;
    anyhow::ensure!(
        json.len() <= protocol::MAX_MESSAGE,
        "IPC message exceeds limit"
    );
    let mut bytes = Vec::with_capacity(4 + json.len());
    bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&json);
    Ok(bytes)
}

/// A length-prefixed message followed by raw trailer bytes.
fn framed(response: &Response, trailer: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = framed_header(response)?;
    bytes.extend_from_slice(trailer);
    Ok(bytes)
}

/// One output shared by the main loop's replies and the raster thread's
/// frames; each `send` writes a whole message.
#[derive(Clone)]
pub struct SharedOutput(Arc<Mutex<Box<dyn Write + Send>>>);
impl SharedOutput {
    pub fn new(output: impl Write + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Box::new(output))))
    }
    fn send(&self, bytes: &[u8]) -> std::io::Result<()> {
        let mut output = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("renderer output poisoned"))?;
        output.write_all(bytes)?;
        output.flush()
    }
    fn send_framed(&self, header: &[u8], trailer: &[u8]) -> std::io::Result<()> {
        let mut output = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("renderer output poisoned"))?;
        output.write_all(header)?;
        if !trailer.is_empty() {
            output.write_all(trailer)?;
        }
        output.flush()
    }
}

/// Buffers writes until `flush`, then sends them as one unit.
pub struct MessageWriter {
    shared: SharedOutput,
    buffer: Vec<u8>,
}
impl MessageWriter {
    pub fn new(shared: SharedOutput) -> Self {
        Self {
            shared,
            buffer: Vec::new(),
        }
    }
}
impl Write for MessageWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buffer.is_empty() {
            self.shared.send(&self.buffer)?;
            self.buffer.clear();
        }
        Ok(())
    }
}

struct RasterJob {
    frame_id: u64,
    /// The list, offsets and viewport as rasterized: already multiplied by
    /// `scale`.
    list: std::sync::Arc<crate::render::DisplayList>,
    offsets: crate::render::ScrollOffsets,
    viewport: super::ScriptViewport,
    scale: f32,
    revision: u64,
    layout_us: u64,
}

fn unit_scale() -> f32 {
    1.
}

/// The largest raster scale at which `viewport` still fits the rasterizer
/// (4096 px each way), at most `scale`, at least 1.
fn fitting_scale(viewport: super::ScriptViewport, width: u32, scale: f32) -> f32 {
    let largest = 4096. / (width.max(viewport.height).max(1) as f32);
    scale.min(largest).clamp(1f32.min(largest), 8.)
}

/// `list`, `offsets` and `viewport` multiplied by `scale` for rasterizing.
fn scale_frame(
    list: std::sync::Arc<crate::render::DisplayList>,
    offsets: crate::render::ScrollOffsets,
    viewport: super::ScriptViewport,
    scale: f32,
) -> (
    std::sync::Arc<crate::render::DisplayList>,
    crate::render::ScrollOffsets,
    super::ScriptViewport,
) {
    if scale == 1. {
        return (list, offsets, viewport);
    }
    let offsets = offsets
        .into_iter()
        .map(|(node, (x, y))| (node, (x * scale, y * scale)))
        .collect();
    let viewport = super::ScriptViewport {
        width: (viewport.width as f32 * scale).round() as u32,
        height: (viewport.height as f32 * scale).round() as u32,
        scroll_y: (viewport.scroll_y * scale).round(),
    };
    (std::sync::Arc::new(list.scaled(scale)), offsets, viewport)
}

/// How often the raster thread looks for new video pictures while one plays.
const PICTURE_POLL: std::time::Duration = std::time::Duration::from_millis(8);

/// What the raster thread does next.
enum Job {
    /// Rasterize a laid-out frame.
    Full(RasterJob),
    /// Only video pictures changed since the last frame: swap them into its
    /// display list and rasterize the rects they cover.
    Pictures { frame_id: u64, revision: u64 },
    /// Only the page scroll offset changed (plus possibly video pictures):
    /// shift the cached framebuffer and rasterize only exposed/pinned rows.
    Scroll {
        frame_id: u64,
        revision: u64,
        scroll_y: f32,
    },
}

struct RasterSlot {
    job: Option<Job>,
    visible: bool,
    closed: bool,
}

impl Default for RasterSlot {
    fn default() -> Self {
        Self {
            job: None,
            visible: true,
            closed: false,
        }
    }
}

/// The renderer's raster thread: it rasterizes the newest submitted paint
/// (a newer submission replaces a job that has not started) and sends the
/// pixels as an unsolicited `Raster` message, while the main thread runs
/// the page's next tasks.
pub struct Rasterizer {
    slot: Arc<(Mutex<RasterSlot>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Rasterizer {
    pub fn spawn(output: SharedOutput) -> Result<Self> {
        let slot = Arc::new((Mutex::new(RasterSlot::default()), Condvar::new()));
        let shared = Arc::clone(&slot);
        let thread = std::thread::Builder::new()
            .name("aero-raster".into())
            .spawn(move || {
                let (lock, ready) = &*shared;
                // The last full frame and its pixels, for picture updates,
                // and the video pictures generation it shows.
                let mut last: Option<(RasterJob, image::RgbaImage)> = None;
                let mut shown = 0;
                loop {
                    let job = {
                        let Ok(mut slot) = lock.lock() else {
                            return;
                        };
                        loop {
                            if let Some(job) = slot.job.take() {
                                break job;
                            }
                            if slot.closed {
                                return;
                            }
                            // While video plays on a visible tab, new pictures reach
                            // the window without waiting for the page's thread.
                            if slot.visible
                                && let Some((job, _)) = &last
                                && crate::media::active()
                            {
                                let Ok((next, timeout)) = ready.wait_timeout(slot, PICTURE_POLL)
                                else {
                                    return;
                                };
                                slot = next;
                                if timeout.timed_out()
                                    && slot.job.is_none()
                                    && crate::media::generation() != shown
                                {
                                    break Job::Pictures {
                                        frame_id: job.frame_id,
                                        revision: job.revision,
                                    };
                                }
                                continue;
                            }
                            let Ok(next) = ready.wait(slot) else {
                                return;
                            };
                            slot = next;
                        }
                    };
                    shown = crate::media::generation();
                    if let Err(error) = raster_job(&output, job, &mut last) {
                        eprintln!("raster thread: {error:#}");
                    }
                }
            })?;
        Ok(Self {
            slot,
            thread: Some(thread),
        })
    }
    fn submit(&self, job: Job) {
        let (lock, ready) = &*self.slot;
        if let Ok(mut slot) = lock.lock() {
            match (&mut slot.job, job) {
                // Don't discard an unstarted Full layout when a picture or scroll update arrives.
                (Some(Job::Full(full)), Job::Pictures { frame_id, revision }) => {
                    full.frame_id = frame_id;
                    full.revision = revision;
                }
                (
                    Some(Job::Full(full)),
                    Job::Scroll {
                        frame_id,
                        revision,
                        scroll_y,
                    },
                ) => {
                    full.frame_id = frame_id;
                    full.revision = revision;
                    full.viewport.scroll_y = scroll_y;
                }
                // Keep a pending Scroll when a picture update arrives; Scroll applies newer pictures too.
                (
                    Some(Job::Scroll {
                        frame_id: f,
                        revision: r,
                        ..
                    }),
                    Job::Pictures { frame_id, revision },
                ) => {
                    *f = frame_id;
                    *r = revision;
                }
                (slot_job, job) => *slot_job = Some(job),
            }
            ready.notify_one();
        }
    }
    fn set_visible(&self, visible: bool) {
        let (lock, ready) = &*self.slot;
        if let Ok(mut slot) = lock.lock() {
            slot.visible = visible;
            if visible {
                ready.notify_one();
            }
        }
    }
}
impl Drop for Rasterizer {
    fn drop(&mut self) {
        let (lock, ready) = &*self.slot;
        if let Ok(mut slot) = lock.lock() {
            slot.closed = true;
            ready.notify_one();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn raster_job(
    output: &SharedOutput,
    job: Job,
    last: &mut Option<(RasterJob, image::RgbaImage)>,
) -> Result<()> {
    let start = std::time::Instant::now();
    let job = match job {
        Job::Full(mut job) => {
            if job.scale != 1. {
                let (list, offsets, viewport) =
                    scale_frame(job.list, job.offsets, job.viewport, job.scale);
                job.list = list;
                job.offsets = offsets;
                job.viewport = viewport;
            }
            let updated = if let Some((old, image)) = last.as_mut()
                && old.viewport.width == job.viewport.width
                && old.viewport.height == job.viewport.height
                && old.offsets == job.offsets
            {
                let scroll_ok =
                    if old.viewport.scroll_y.to_bits() == job.viewport.scroll_y.to_bits() {
                        true
                    } else {
                        crate::render::scroll_image(
                            &old.list,
                            image,
                            old.viewport.scroll_y,
                            job.viewport.scroll_y,
                            &old.offsets,
                        )
                    };
                scroll_ok
                    && (std::sync::Arc::ptr_eq(&old.list, &job.list)
                        || crate::render::rerasterize_diff(
                            &old.list,
                            &job.list,
                            image,
                            job.viewport.scroll_y,
                            &job.offsets,
                        ))
            } else {
                false
            };
            if updated {
                if let Some((old, _)) = last.as_mut() {
                    *old = job;
                }
            } else {
                let image = crate::render::rasterize_scrolled(
                    &job.list,
                    job.viewport.height,
                    job.viewport.scroll_y,
                    &job.offsets,
                )?;
                *last = Some((job, image));
            }
            last.as_ref().expect("just stored")
        }
        Job::Pictures { frame_id, revision } => {
            let Some((job, image)) = last.as_mut() else {
                return Ok(());
            };
            let mut newer = crate::media::newer_pictures(&job.list.images);
            newer.extend(crate::render::canvas::newer_snapshots(&job.list.images));
            if newer.is_empty() {
                return Ok(());
            }
            job.frame_id = frame_id;
            job.revision = revision;
            job.layout_us = 0;
            let (height, scroll) = (job.viewport.height, job.viewport.scroll_y);
            let mut changed = vec![false; job.list.images.len()];
            if std::sync::Arc::get_mut(&mut job.list).is_none() {
                job.list = std::sync::Arc::new(job.list.paint_copy());
            }
            let list = std::sync::Arc::get_mut(&mut job.list).expect("unique list");
            for (index, picture) in newer {
                changed[index] = true;
                list.images[index] = picture;
            }
            if !crate::render::rerasterize_images(&job.list, image, scroll, &job.offsets, |index| {
                changed.get(index).copied().unwrap_or(false)
            }) {
                if std::env::var_os("AERO_TRACE").is_some() {
                    eprintln!(
                        "rerasterize_images fell back to full raster (items={})",
                        job.list.items.len()
                    );
                }
                *image =
                    crate::render::rasterize_scrolled(&job.list, height, scroll, &job.offsets)?;
            }
            last.as_ref().expect("checked above")
        }
        Job::Scroll {
            frame_id,
            revision,
            scroll_y,
        } => {
            let Some((job, image)) = last.as_mut() else {
                return Ok(());
            };
            let old_scroll = job.viewport.scroll_y;
            let new_scroll = if job.scale == 1. {
                scroll_y
            } else {
                (scroll_y * job.scale).round()
            };
            job.frame_id = frame_id;
            job.revision = revision;
            job.layout_us = 0;
            job.viewport.scroll_y = new_scroll;
            let mut newer = crate::media::newer_pictures(&job.list.images);
            newer.extend(crate::render::canvas::newer_snapshots(&job.list.images));
            let mut changed = if newer.is_empty() {
                Vec::new()
            } else {
                let mut c = vec![false; job.list.images.len()];
                if std::sync::Arc::get_mut(&mut job.list).is_none() {
                    job.list = std::sync::Arc::new(job.list.paint_copy());
                }
                let list = std::sync::Arc::get_mut(&mut job.list).expect("unique list");
                for (index, picture) in newer {
                    c[index] = true;
                    list.images[index] = picture;
                }
                c
            };
            let height = job.viewport.height;
            let scrolled_ok =
                crate::render::scroll_image(&job.list, image, old_scroll, new_scroll, &job.offsets);
            if !scrolled_ok {
                *image =
                    crate::render::rasterize_scrolled(&job.list, height, new_scroll, &job.offsets)?;
            } else if !changed.is_empty() {
                let changed_ref = std::mem::take(&mut changed);
                if !crate::render::rerasterize_images(
                    &job.list,
                    image,
                    new_scroll,
                    &job.offsets,
                    |index| changed_ref.get(index).copied().unwrap_or(false),
                ) {
                    *image = crate::render::rasterize_scrolled(
                        &job.list,
                        height,
                        new_scroll,
                        &job.offsets,
                    )?;
                }
            }
            last.as_ref().expect("checked above")
        }
    };
    let (job, image) = job;
    let raster_us = start.elapsed().as_micros() as u64;
    let (width, height) = image.dimensions();
    let pixels = image.as_raw();
    let response = Response {
        version: protocol::VERSION,
        request_id: 0,
        result: Ok(Reply::Raster {
            frame_id: job.frame_id,
            revision: job.revision,
            width,
            height,
            scroll_y: job.viewport.scroll_y / job.scale,
            content_height: job.list.content_height / job.scale,
            display_items: job.list.items.len(),
            bytes: pixels.len(),
            layout_us: job.layout_us,
            raster_us,
        }),
        pixels: Vec::new(),
    };
    let header = framed_header(&response)?;
    output.send_framed(&header, pixels)?;
    Ok(())
}

/// Ready reply fields describing the session after a turn.
fn ready(errors: Vec<String>) -> Reply {
    Reply::Ready {
        errors,
        revision: super::host::paint_revision(),
        loading: super::host::is_loading(),
        console: super::console::take(),
        next_deadline: super::event_loop::next_deadline(),
        next_delay_ms: super::event_loop::delay().map(|delay| delay.as_secs_f64() * 1000.),
        page: page_state(),
    }
}

fn page_state() -> PageState {
    PageState {
        scroll_y: super::host::scroll_y(),
        navigation: super::host::take_navigation(),
        open_windows: super::host::take_open_windows(),
        downloads: super::host::take_downloads(),
        select_popup: super::host::take_select_popup(),
        context_menu: super::host::take_context_menu(),
        file_picker: super::host::take_file_picker(),
    }
}

/// What the last paint handed to the raster thread was made from.
#[derive(Clone, Copy)]
struct LastPaint {
    revision: u64,
    pictures: u64,
    canvases: u64,
    viewport: (u32, u32, u32, u32),
    width: u32,
    content_height: f32,
    display_items: usize,
}
thread_local! { static LAST_PAINT: Cell<Option<LastPaint>> = const { Cell::new(None) }; }

/// Lays out and rasterizes the document for a `Paint` command: the reply
/// and its RGBA pixels (none when the raster thread takes the frame).
fn paint(
    viewport: super::ScriptViewport,
    frame_id: u64,
    scale: f32,
    rasterizer: Option<&Rasterizer>,
) -> Result<(Reply, Vec<u8>)> {
    anyhow::ensure!(scale.is_finite() && scale > 0., "invalid paint scale");
    let key = (
        viewport.width,
        viewport.height,
        viewport.scroll_y.to_bits(),
        scale.to_bits(),
    );
    // Only video pictures, canvas drawings or page scroll changed since the last
    // frame: no layout or display-list clone needed.
    if let Some(rasterizer) = rasterizer.filter(|_| frame_id != 0)
        && let Some(last) = LAST_PAINT.with(Cell::get)
        && last.revision == super::host::revision()
        && last.viewport.0 == viewport.width
        && last.viewport.1 == viewport.height
        && last.viewport.3 == scale.to_bits()
    {
        let scroll_changed = last.viewport.2 != viewport.scroll_y.to_bits();
        let pictures_changed = last.pictures != crate::media::generation();
        let canvases_changed = last.canvases != crate::render::canvas::generation();
        if scroll_changed || pictures_changed || canvases_changed {
            if scroll_changed {
                super::host::update_viewport(viewport)?;
            }
            if canvases_changed {
                crate::script::webgl::present();
            }
            let pictures = crate::media::generation();
            let canvases = crate::render::canvas::generation();
            let host_rev = super::host::revision();
            LAST_PAINT.with(|cell| {
                cell.set(Some(LastPaint {
                    revision: host_rev,
                    pictures,
                    canvases,
                    viewport: key,
                    ..last
                }))
            });
            let revision = super::host::paint_revision();
            if scroll_changed {
                rasterizer.submit(Job::Scroll {
                    frame_id,
                    revision,
                    scroll_y: viewport.scroll_y,
                });
            } else {
                rasterizer.submit(Job::Pictures { frame_id, revision });
            }
            let reply = Reply::Painted {
                revision,
                loading: super::host::is_loading(),
                console: super::console::take(),
                width: last.width,
                height: viewport.height,
                scroll_y: viewport.scroll_y,
                content_height: last.content_height,
                display_items: last.display_items,
                missing: Vec::new(),
                bytes: 0,
                layout_us: 0,
                raster_us: 0,
                title: super::host::title(),
                url: super::host::document_url(),
            };
            return Ok((reply, Vec::new()));
        }
    }
    let start = std::time::Instant::now();
    super::host::update_viewport(viewport)?;
    let (list, offsets, missing) = super::host::paint()?;
    let layout_us = start.elapsed().as_micros() as u64;
    if let Some(rasterizer) = rasterizer.filter(|_| frame_id != 0) {
        let revision = super::host::paint_revision();
        let reply = Reply::Painted {
            revision,
            loading: super::host::is_loading(),
            console: super::console::take(),
            width: list.width,
            height: viewport.height,
            scroll_y: viewport.scroll_y,
            content_height: list.content_height,
            display_items: list.items.len(),
            missing,
            bytes: 0,
            layout_us,
            raster_us: 0,
            title: super::host::title(),
            url: super::host::document_url(),
        };
        LAST_PAINT.with(|last| {
            last.set(Some(LastPaint {
                revision: super::host::revision(),
                pictures: crate::media::generation(),
                canvases: crate::render::canvas::generation(),
                viewport: key,
                width: list.width,
                content_height: list.content_height,
                display_items: list.items.len(),
            }))
        });
        let scale = fitting_scale(viewport, list.width, scale);
        rasterizer.submit(Job::Full(RasterJob {
            frame_id,
            list,
            offsets,
            viewport,
            scale,
            revision,
            layout_us,
        }));
        return Ok((reply, Vec::new()));
    }
    let start = std::time::Instant::now();
    let content_height = list.content_height;
    let display_items = list.items.len();
    let scale = fitting_scale(viewport, list.width, scale);
    let (list, offsets, scaled) = scale_frame(list, offsets, viewport, scale);
    let image = crate::render::rasterize_scrolled(&list, scaled.height, scaled.scroll_y, &offsets)?;
    let raster_us = start.elapsed().as_micros() as u64;
    let (width, height) = image.dimensions();
    let pixels = image.into_raw();
    Ok((
        Reply::Painted {
            revision: super::host::paint_revision(),
            loading: super::host::is_loading(),
            console: super::console::take(),
            width,
            height,
            scroll_y: viewport.scroll_y,
            content_height,
            display_items,
            missing,
            bytes: pixels.len(),
            layout_us,
            raster_us,
            title: super::host::title(),
            url: super::host::document_url(),
        },
        pixels,
    ))
}

/// Serves the renderer protocol on stdin/stdout, with a raster thread for
/// off-main-thread paints.
pub fn serve_stdio() -> Result<()> {
    let limits = renderer_limits();
    limit_memory(limits.memory_bytes);
    let shared = SharedOutput::new(std::io::stdout());
    let rasterizer = Rasterizer::spawn(shared.clone())?;
    let mut output = MessageWriter::new(shared);
    serve_with(
        &mut std::io::stdin().lock(),
        &mut output,
        Some(&rasterizer),
        limits,
    )
}

pub fn serve(input: &mut impl BufRead, output: &mut impl Write) -> Result<()> {
    serve_with(input, output, None, renderer_limits())
}

/// Hosts running local benchmarks (`aero open --benchmark`) ask for the
/// benchmark limits; pages get the conservative defaults otherwise.
fn renderer_limits() -> super::ScriptLimits {
    match std::env::var("AERO_SCRIPT_LIMITS").as_deref() {
        Ok("benchmark") => super::ScriptLimits::benchmark(),
        _ => super::ScriptLimits::default(),
    }
}

/// Caps this process's writable private memory (`RLIMIT_DATA`) at `bytes`,
/// or at half the machine's memory when that is less.
fn limit_memory(bytes: u64) {
    // SAFETY: sysconf, getrlimit and setrlimit only read and write the
    // values passed by reference.
    unsafe {
        let pages = libc::sysconf(libc::_SC_PHYS_PAGES);
        let page_size = libc::sysconf(libc::_SC_PAGESIZE);
        let physical = (pages.max(0) as u64).saturating_mul(page_size.max(0) as u64);
        let cap = if physical > 0 {
            bytes.min(physical / 2)
        } else {
            bytes
        };
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_DATA, &mut limit) != 0 {
            return;
        }
        limit.rlim_cur = cap.min(limit.rlim_max);
        if libc::setrlimit(libc::RLIMIT_DATA, &limit) != 0 {
            eprintln!("renderer: could not limit memory to {cap} bytes");
        }
    }
}

fn serve_with(
    input: &mut impl BufRead,
    output: &mut impl Write,
    rasterizer: Option<&Rasterizer>,
    limits: super::ScriptLimits,
) -> Result<()> {
    let engine = ScriptEngine::with_limits(limits)?;
    if rasterizer.is_some() {
        // A renderer process starts before its first document arrives (the
        // browser spawns it while its window opens): compile and run the
        // engine's own bootstrap now, so the code cache holds it when the
        // page comes.
        let _ = engine.execute_html(b"<!doctype html>", std::time::Duration::from_secs(5));
    }
    while !input.fill_buf()?.is_empty() {
        let request: Request = protocol::read_message(input)?;
        if request.version != protocol::VERSION {
            respond(
                output,
                request.request_id,
                Err(anyhow::anyhow!("unsupported protocol version")),
            )?;
            continue;
        }
        super::bindings::fetch::seed_state(None, DocumentState::default());
        LAST_PAINT.with(|last| last.set(None));
        let (html, budget_ms, url, resource_loading, view, concurrent, progressive, streaming) =
            match request.command {
                Command::Open {
                    html,
                    budget_ms,
                    url,
                    resource_loading,
                    view,
                } => (
                    html,
                    budget_ms,
                    url,
                    resource_loading,
                    view,
                    false,
                    false,
                    false,
                ),
                Command::OpenConcurrent {
                    html,
                    budget_ms,
                    view,
                } => (
                    html,
                    budget_ms,
                    view.url.clone(),
                    true,
                    Some(view),
                    true,
                    false,
                    false,
                ),
                Command::OpenProgressive {
                    html,
                    budget_ms,
                    view,
                    state,
                    streaming,
                } => (
                    {
                        super::bindings::fetch::seed_state(view.url.clone(), state);
                        html
                    },
                    budget_ms,
                    view.url.clone(),
                    true,
                    Some(view),
                    true,
                    true,
                    streaming,
                ),
                Command::Precompile { url, source } => {
                    engine.precompile(&url, &source);
                    respond(output, request.request_id, Ok(Reply::Closed))?;
                    continue;
                }
                Command::SetVisible { visible } => {
                    if let Some(rasterizer) = rasterizer {
                        rasterizer.set_visible(visible);
                    }
                    respond(output, request.request_id, Ok(Reply::Closed))?;
                    continue;
                }
                _ => {
                    respond(
                        output,
                        request.request_id,
                        Err(anyhow::anyhow!("open a document first")),
                    )?;
                    continue;
                }
            };
        let view = view.unwrap_or_else(|| super::ScriptView {
            url: url.clone(),
            ..Default::default()
        });
        if view.url != url {
            respond(
                output,
                request.request_id,
                Err(anyhow::anyhow!("open URL differs from the script view URL")),
            )?;
            continue;
        }
        let pending = Cell::new(Some(request.request_id));
        let mut close = None;
        let mut clicked = None;
        // The element under the pointer of an input turn (Some(None): a
        // keyboard event or nothing hit).
        let mut input_target: Option<Option<(usize, crate::dom::NodeId)>> = None;
        // Resources can be requested during parsing or later retained turns. The
        // current request id binds each reply; callbacks release transport/DOM
        // borrows before evaluation or loading resumes.
        let io = RefCell::new((&mut *input, &mut *output));
        let mut loader = |url: &str| {
            anyhow::ensure!(
                resource_loading,
                "external script elements are not implemented without a resource loader"
            );
            let mut io = io.borrow_mut();
            let (input, output) = &mut *io;
            let current_id = pending
                .get()
                .ok_or_else(|| anyhow::anyhow!("resource request outside a host turn"))?;
            respond(
                output,
                current_id,
                Ok(Reply::ResourceNeeded {
                    url: url.to_owned(),
                }),
            )?;
            let supplied: Request = protocol::read_message(input)?;
            anyhow::ensure!(
                supplied.version == protocol::VERSION && supplied.request_id == current_id,
                "invalid script resource response identity"
            );
            let Command::SupplyResource(resource) = supplied.command else {
                anyhow::bail!("expected script resource response");
            };
            anyhow::ensure!(resource.url == url, "script resource response URL mismatch");
            Ok(resource.bytes)
        };
        let mut driver = |document: &crate::dom::Document, errors: &[String]| {
            let mut io = io.borrow_mut();
            let (input, output) = &mut *io;
            if let Some(id) = pending.take() {
                let reply = if let Some(target) = clicked.take() {
                    let allowed = super::host::take_input_result().unwrap_or(false);
                    Reply::Clicked {
                        errors: errors.to_vec(),
                        revision: super::host::paint_revision(),
                        default_prevented: !allowed,
                        href: if allowed {
                            link_target(document, target)
                        } else {
                            None
                        },
                        loading: super::host::is_loading(),
                        console: super::console::take(),
                    }
                } else if let Some(target) = input_target.take() {
                    Reply::Input {
                        errors: errors.to_vec(),
                        revision: super::host::paint_revision(),
                        loading: super::host::is_loading(),
                        console: super::console::take(),
                        default_prevented: super::host::take_input_result() == Some(false),
                        cursor: target.map_or_else(
                            || "default".to_owned(),
                            |(realm, node)| cursor(document, realm, node),
                        ),
                        clipboard: super::host::take_clipboard(),
                        link: target
                            .filter(|(realm, _)| *realm == 0)
                            .and_then(|(_, node)| link_target(document, node)),
                        found: super::host::take_found(),
                        page: page_state(),
                    }
                } else {
                    ready(errors.to_vec())
                };
                respond(output, id, Ok(reply))?;
            }
            loop {
                // A native panicked: the session state cannot be trusted, so
                // the renderer ends (the browser starts a fresh one).
                anyhow::ensure!(
                    !super::host::poisoned(),
                    "renderer ended after an internal error"
                );
                if input.fill_buf()?.is_empty() {
                    return Ok(None);
                }
                let request: Request = protocol::read_message(input)?;
                let id = request.request_id;
                if request.version != protocol::VERSION {
                    respond(
                        output,
                        id,
                        Err(anyhow::anyhow!("unsupported protocol version")),
                    )?;
                    continue;
                }
                match request.command {
                    Command::SupplyResource(_)
                    | Command::SupplyCompletion(_)
                    | Command::ResourceFailure(_) => respond(
                        output,
                        id,
                        Err(anyhow::anyhow!("unsolicited script resource response")),
                    )?,
                    Command::Open { .. }
                    | Command::OpenConcurrent { .. }
                    | Command::OpenProgressive { .. } => respond(
                        output,
                        id,
                        Err(anyhow::anyhow!(
                            "close the current document before opening another"
                        )),
                    )?,
                    Command::Precompile { url, source } => {
                        engine.precompile(&url, &source);
                        respond(output, id, Ok(Reply::Closed))?;
                    }
                    Command::SetVisible { visible } => {
                        if let Some(rasterizer) = rasterizer {
                            rasterizer.set_visible(visible);
                        }
                        super::event_loop::set_hidden(!visible);
                        pending.set(Some(id));
                        return Ok(Some(super::SessionAction::EvaluateIn(vec![(
                            0,
                            format!(
                                "globalThis[Symbol.for('aero.lifecycle')]?.visibility({})",
                                !visible
                            ),
                        )])));
                    }
                    Command::FeedHtml { chunk, eof } => {
                        pending.set(Some(id));
                        return Ok(Some(super::SessionAction::FeedHtml { chunk, eof }));
                    }
                    Command::Close => {
                        pending.set(Some(id));
                        close = Some(id);
                        return Ok(None);
                    }
                    Command::UpdateRenderInputs(request) => {
                        respond(
                            output,
                            id,
                            super::host::update_render_view(&request).map(|_| ready(Vec::new())),
                        )?;
                    }
                    command @ (Command::Render(_) | Command::RenderRetained(_)) => {
                        let retained = matches!(&command, Command::RenderRetained(_));
                        let (Command::Render(mut request) | Command::RenderRetained(mut request)) =
                            command
                        else {
                            unreachable!()
                        };
                        respond(
                            output,
                            id,
                            super::host::update_render_view(&request)
                                .and_then(|resources| {
                                    request.resources = resources;
                                    protocol::render_document_frame_with(
                                        document,
                                        &request,
                                        &mut super::host::compose_frames,
                                    )
                                })
                                .map(|f| {
                                    if retained {
                                        Reply::Rendered {
                                            frame: Box::new(f),
                                            revision: super::host::paint_revision(),
                                            loading: super::host::is_loading(),
                                            console: super::console::take(),
                                        }
                                    } else {
                                        Reply::Frame(Box::new(f))
                                    }
                                }),
                        )?;
                    }
                    Command::Paint {
                        viewport,
                        frame_id,
                        scale,
                    } => match viewport
                        .validate()
                        .and_then(|()| paint(viewport, frame_id, scale, rasterizer))
                    {
                        Ok((reply, pixels)) => respond_with(output, id, Ok(reply), &pixels)?,
                        Err(error) => respond(output, id, Err(error))?,
                    },
                    Command::Click { target, x, y } => {
                        let target = match target {
                            ClickTarget::Node(node) => Some(node),
                            ClickTarget::ElementId(id) => document.get_element_by_id(&id),
                            ClickTarget::Body => document
                                .find_element("body")
                                .or_else(|| document.find_element("html")),
                        };
                        let target = target
                            .filter(|n| connected(document, *n))
                            .and_then(|n| element_target(document, n));
                        if !x.is_finite() || !y.is_finite() || target.is_none() {
                            respond(
                                output,
                                id,
                                Err(anyhow::anyhow!("invalid or stale click target")),
                            )?;
                            continue;
                        }
                        let target = target.unwrap();
                        let handle = super::host::input_handle(0, target)?;
                        pending.set(Some(id));
                        clicked = Some(target);
                        return Ok(Some(
                            format!(
                                "globalThis[Symbol.for('aero.input')].click({handle}, {x}, {y})"
                            )
                            .into(),
                        ));
                    }
                    Command::Input(event) => match input_source(&event) {
                        Ok((action, target)) => {
                            pending.set(Some(id));
                            input_target = Some(target);
                            return Ok(Some(action));
                        }
                        Err(error) => respond(output, id, Err(error))?,
                    },
                    Command::Advance {
                        timestamp_ms,
                        viewport,
                    } => {
                        if !timestamp_ms.is_finite() || timestamp_ms < 0. {
                            respond(output, id, Err(anyhow::anyhow!("invalid frame timestamp")))?;
                            continue;
                        }
                        if let Some(viewport) = viewport
                            && let Err(error) = super::host::update_viewport(viewport)
                        {
                            respond(output, id, Err(error))?;
                            continue;
                        }
                        pending.set(Some(id));
                        return Ok(Some(super::SessionAction::Advance(timestamp_ms)));
                    }
                    Command::Evaluate { source } => {
                        if source.len() > engine.limits().script_bytes {
                            respond(
                                output,
                                id,
                                Err(anyhow::anyhow!("script exceeds input size limit")),
                            )?;
                            continue;
                        }
                        pending.set(Some(id));
                        return Ok(Some(source.into()));
                    }
                    Command::EvaluateIn { realm, source } => {
                        if source.len() > engine.limits().script_bytes {
                            respond(
                                output,
                                id,
                                Err(anyhow::anyhow!("script exceeds input size limit")),
                            )?;
                            continue;
                        }
                        pending.set(Some(id));
                        return Ok(Some(super::SessionAction::EvaluateIn(vec![(
                            realm, source,
                        )])));
                    }
                }
            }
        };
        let result = if concurrent {
            // The transport loader only exchanges owned metadata/bytes. It is
            // never installed as a JS callback and cannot retain a DOM borrow.
            let mut resources = super::transport_resources::TransportResources::new(&io, &pending);
            if progressive {
                if streaming {
                    engine.with_streaming_html_session_loader(
                        &html,
                        Duration::from_millis(budget_ms),
                        view,
                        &mut resources,
                        &mut driver,
                    )
                } else {
                    engine.with_progressive_html_session_loader(
                        &html,
                        Duration::from_millis(budget_ms),
                        view,
                        &mut resources,
                        &mut driver,
                    )
                }
            } else {
                engine.with_html_session_loader(
                    &html,
                    Duration::from_millis(budget_ms),
                    view,
                    &mut resources,
                    &mut driver,
                )
            }
        } else {
            engine.drive_html(
                &html,
                Duration::from_millis(budget_ms),
                Some(&mut driver),
                view,
                if resource_loading {
                    Some(&mut loader)
                } else {
                    None
                },
            )
        };
        match result {
            Ok(_) => {
                if let Some(id) = close {
                    respond(output, id, Ok(Reply::Closed))?;
                }
            }
            Err(error) => {
                if let Some(id) = pending.get() {
                    if concurrent {
                        respond(
                            output,
                            id,
                            Ok(Reply::SessionFailed {
                                error: format!("{error:#}"),
                            }),
                        )?;
                    } else {
                        respond(output, id, Err(error))?;
                    }
                } else {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

fn connected(document: &crate::dom::Document, mut node: crate::dom::NodeId) -> bool {
    while let Some(current) = document.get(node) {
        if node == document.root {
            return true;
        }
        let Some(parent) = current.parent else {
            return false;
        };
        node = parent;
    }
    false
}
fn element_target(
    document: &crate::dom::Document,
    mut node: crate::dom::NodeId,
) -> Option<crate::dom::NodeId> {
    loop {
        let current = document.get(node)?;
        if matches!(current.kind, crate::dom::NodeKind::Element(_)) {
            return Some(node);
        }
        node = current.parent?;
    }
}
/// The realm that receives key events: the one the last press went to
/// (a pointer press in an iframe focuses its document), and the realm the
/// pointer was last over (it gets `leave` when the pointer moves to
/// another document).
#[derive(Default)]
struct InputRealms {
    keys: usize,
    pointer: usize,
}
thread_local! {
    static INPUT_REALMS: RefCell<InputRealms> = RefCell::new(InputRealms::default());
}

/// The script that dispatches `event` (`input.js`) and the element under
/// the pointer, hit-tested in the current layout through the iframes it
/// is over (the body when nothing is). Each realm's own input.js runs it,
/// so a document never dispatches trusted events into another one.
fn input_source(
    event: &InputEvent,
) -> Result<(super::SessionAction, Option<(usize, crate::dom::NodeId)>)> {
    const INPUT: &str = "globalThis[Symbol.for('aero.input')]";
    let alive = |realm: usize| super::host::realm_alive(realm);
    // Activation-triggering input (HTML: keydown other than Escape,
    // mousedown) lets the page open a tab.
    if matches!(event, InputEvent::PointerDown { .. })
        || matches!(event, InputEvent::KeyDown { key, .. } if key != "Escape")
    {
        super::host::note_user_activation();
    }
    // Pointer events: the realm hit, plus a leave in the realm the pointer
    // was over before when it changed.
    let pointer = |x: f32,
                   y: f32,
                   down: bool,
                   kind: i32,
                   extra: [f64; 3]|
     -> Result<(super::SessionAction, Option<(usize, crate::dom::NodeId)>)> {
        anyhow::ensure!(x.is_finite() && y.is_finite(), "invalid input point");
        let hit = super::host::hit_test_frames(x, y)?;
        let handle = hit
            .element
            .map_or(Ok(0), |node| super::host::input_handle(hit.realm, node))?;
        let mut calls = Vec::new();
        INPUT_REALMS.with(|realms| {
            let mut realms = realms.borrow_mut();
            if realms.pointer != hit.realm && alive(realms.pointer) {
                calls.push(super::InputCall {
                    realm: realms.pointer,
                    kind: 3,
                    target: 0,
                    args: [0.; 5],
                });
            }
            realms.pointer = hit.realm;
            if down {
                realms.keys = hit.realm;
            }
        });
        calls.push(super::InputCall {
            realm: hit.realm,
            kind,
            target: handle,
            args: [
                f64::from(hit.x),
                f64::from(hit.y),
                extra[0],
                extra[1],
                extra[2],
            ],
        });
        Ok((
            super::SessionAction::CallInput(calls),
            hit.element.map(|node| (hit.realm, node)),
        ))
    };
    let keys = |code: String| {
        let realm = INPUT_REALMS.with(|realms| realms.borrow().keys);
        let realm = if alive(realm) { realm } else { 0 };
        (super::SessionAction::EvaluateIn(vec![(realm, code)]), None)
    };
    let text = |value: &str| serde_json::to_string(value).expect("strings serialize");
    Ok(match event {
        InputEvent::PointerMove { x, y, modifiers } => {
            pointer(*x, *y, false, 0, [f64::from(modifiers.bits()), 0., 0.])?
        }
        InputEvent::PointerDown {
            x,
            y,
            button,
            clicks,
            modifiers,
        }
        | InputEvent::PointerUp {
            x,
            y,
            button,
            clicks,
            modifiers,
        } => {
            let down = matches!(event, InputEvent::PointerDown { .. });
            let kind = if down { 1 } else { 2 };
            pointer(
                *x,
                *y,
                down,
                kind,
                [
                    f64::from(*button),
                    f64::from(*clicks),
                    f64::from(modifiers.bits()),
                ],
            )?
        }
        InputEvent::PointerLeave => {
            let realm =
                INPUT_REALMS.with(|realms| std::mem::take(&mut realms.borrow_mut().pointer));
            let realm = if alive(realm) { realm } else { 0 };
            (
                super::SessionAction::CallInput(vec![super::InputCall {
                    realm,
                    kind: 3,
                    target: 0,
                    args: [0.; 5],
                }]),
                None,
            )
        }
        InputEvent::Wheel {
            x,
            y,
            dx,
            dy,
            modifiers,
        } => {
            anyhow::ensure!(dx.is_finite() && dy.is_finite(), "invalid wheel delta");
            pointer(
                *x,
                *y,
                false,
                4,
                [f64::from(*dx), f64::from(*dy), f64::from(modifiers.bits())],
            )?
        }
        InputEvent::ScrollTo { y } => {
            anyhow::ensure!(y.is_finite(), "invalid scroll target");
            (
                super::SessionAction::CallInput(vec![super::InputCall {
                    realm: 0,
                    kind: 5,
                    target: 0,
                    args: [f64::from(*y), 0., 0., 0., 0.],
                }]),
                None,
            )
        }
        InputEvent::KeyDown {
            key,
            code,
            text: typed,
            repeat,
            modifiers,
        } => {
            let typed = typed.as_deref().map_or("null".to_owned(), text);
            keys(format!(
                "{INPUT}.key('down', {}, {}, {typed}, {repeat}, {})",
                text(key),
                text(code),
                modifiers.bits()
            ))
        }
        InputEvent::KeyUp {
            key,
            code,
            modifiers,
        } => keys(format!(
            "{INPUT}.key('up', {}, {}, null, false, {})",
            text(key),
            text(code),
            modifiers.bits()
        )),
        InputEvent::Paste { text: pasted } => keys(format!("{INPUT}.paste({})", text(pasted))),
        InputEvent::Find {
            text: query,
            backward,
        } => (
            super::SessionAction::EvaluateIn(vec![(
                0,
                format!("{INPUT}.find({}, {backward})", text(query)),
            )]),
            None,
        ),
        InputEvent::ChooseOption { index } => (
            super::SessionAction::EvaluateIn(vec![(0, format!("{INPUT}.choose({index})"))]),
            None,
        ),
        // The files wait host-side; the page takes them (`takeChosenFiles`).
        InputEvent::ChooseFiles { files } => {
            super::host::set_chosen_files(files.clone());
            (
                super::SessionAction::EvaluateIn(vec![(0, format!("{INPUT}.chooseFiles()"))]),
                None,
            )
        }
    })
}

/// The cursor over element `node`: its computed CSS `cursor`, where `auto`
/// shows a pointing hand over links and a text cursor over text fields.
fn cursor(document: &crate::dom::Document, realm: usize, node: crate::dom::NodeId) -> String {
    match super::host::computed_cursor(realm, node) {
        Some(keyword) if !keyword.is_empty() && keyword != "auto" => keyword,
        // `auto` in a child document: its links and fields are not looked
        // up (only the top-level document is at hand here).
        _ if realm != 0 => "default".to_owned(),
        _ if !connected(document, node) => "default".to_owned(),
        _ => auto_cursor(document, node).to_owned(),
    }
}

/// What `cursor: auto` shows over `node`.
fn auto_cursor(document: &crate::dom::Document, mut node: crate::dom::NodeId) -> &'static str {
    loop {
        let Some(current) = document.get(node) else {
            return "default";
        };
        if let crate::dom::NodeKind::Element(element) = &current.kind
            && element.name.ns == html5ever::ns!(html)
        {
            match &*element.name.local {
                "a" | "area" if element.attr("href").is_some() => return "pointer",
                "textarea" => return "text",
                "input" if document.input_type(node).is_text_field() => return "text",
                _ => {}
            }
        }
        let Some(parent) = current.parent else {
            return "default";
        };
        node = parent;
    }
}

fn link_target(document: &crate::dom::Document, mut node: crate::dom::NodeId) -> Option<String> {
    if !connected(document, node) {
        return None;
    }
    loop {
        let current = document.get(node)?;
        if let crate::dom::NodeKind::Element(element) = &current.kind
            && &*element.name.local == "a"
            && let Some(href) = element.attr("href")
        {
            return Some(href.to_owned());
        }
        node = current.parent?;
    }
}
