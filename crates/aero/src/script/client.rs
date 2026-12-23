//! Browser-side client for the experimental retained script renderer.
use super::process::{ClickTarget, Command, InputEvent, PageState, Reply, Request, Response};
use crate::{
    client::{ProcessClient, ProcessEvent},
    protocol::{self, Frame, RenderRequest},
};
use anyhow::Result;
use std::path::Path;

type ResourceFetcher<'a> = dyn FnMut(&str) -> Option<Vec<u8>> + 'a;

pub struct ScriptClient {
    transport: ProcessClient<Response>,
    next_id: u64,
    revision: u64,
    broker: Option<super::broker::ResourceBroker>,
    loading: bool,
    next_deadline: Option<f64>,
    next_delay_ms: Option<f64>,
    /// Console output of the replies since the last `take_console`.
    console: Vec<super::ConsoleMessage>,
    /// The page's scroll offset, from the latest reply that reported it.
    scroll_y: f32,
    /// A navigation the page requested, until `take_navigation`.
    navigation: Option<String>,
    /// Tabs the page opened, until `take_open_windows`.
    open_windows: Vec<super::process::OpenWindow>,
    /// Downloads requested via `<a download>`, until `take_downloads`.
    downloads: Vec<super::process::DownloadRequest>,
    /// A `<select>` list the page opened, until `take_select_popup`.
    select_popup: Option<super::process::SelectPopup>,
    /// A file input asking for files, until `take_file_picker`.
    file_picker: Option<super::process::FilePicker>,
    /// A right click the page let through, until `take_context_menu`.
    context_menu: Option<super::process::ContextMenu>,
}

/// What a page did with an input event (`ScriptClient::input`).
pub struct InputOutcome {
    pub errors: Vec<String>,
    pub default_prevented: bool,
    /// The CSS cursor keyword for the element under the pointer.
    pub cursor: String,
    /// Text the user copied or cut, for the system clipboard.
    pub clipboard: Option<String>,
    /// The `href` of the link under the pointer, as written.
    pub link: Option<String>,
    /// After a search: the number of matches and the active one.
    pub found: Option<(u32, u32)>,
}

/// One rasterized frame of a retained document (`ScriptClient::paint`, or
/// a live client's sink for `paint_async`).
pub struct PaintedFrame {
    /// The `paint_async` id (0 for synchronous paints).
    pub frame_id: u64,
    pub revision: u64,
    pub width: u32,
    pub height: u32,
    pub scroll_y: f32,
    pub content_height: f32,
    pub display_items: usize,
    /// Subresources the layout lacked (fetch them and send render inputs).
    pub missing: Vec<String>,
    /// RGBA, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
    pub layout_us: u64,
    pub raster_us: u64,
    /// The document's title (empty for off-thread frames: `QueuedPaint`
    /// carries it).
    pub title: String,
    /// The top-level document's URL (empty for off-thread frames).
    pub url: String,
}

/// What `paint_async` reports once layout is done (the pixels follow).
pub struct QueuedPaint {
    pub revision: u64,
    pub content_height: f32,
    pub missing: Vec<String>,
    pub layout_us: u64,
    pub title: String,
    pub url: String,
}

impl ScriptClient {
    /// Spawns a renderer whose off-thread frames (`paint_async`) are passed
    /// to `on_frame` on the client's reader thread as they arrive.
    pub fn spawn_live(
        executable: &Path,
        env: &[(&str, &str)],
        mut on_frame: Box<dyn FnMut(PaintedFrame) + Send>,
    ) -> Result<Self> {
        let sink: crate::client::Sink<Response> = Box::new(move |response: Response| {
            if let Ok(Reply::Raster {
                frame_id,
                revision,
                width,
                height,
                scroll_y,
                content_height,
                display_items,
                bytes,
                layout_us,
                raster_us,
            }) = response.result
                && response.pixels.len() == bytes
                && bytes == width as usize * height as usize * 4
            {
                on_frame(PaintedFrame {
                    frame_id,
                    revision,
                    width,
                    height,
                    scroll_y,
                    content_height,
                    display_items,
                    missing: Vec::new(),
                    pixels: response.pixels,
                    layout_us,
                    raster_us,
                    title: String::new(),
                    url: String::new(),
                });
            }
        });
        Ok(Self::with_transport(ProcessClient::spawn_with_sink(
            executable,
            "script-renderer",
            env,
            Some(sink),
        )?))
    }

    pub fn spawn(executable: &Path) -> Result<Self> {
        Self::spawn_with_env(executable, &[])
    }
    /// Spawns the renderer with extra environment variables (for example
    /// `AERO_GC_STRESS=1`).
    pub fn spawn_with_env(executable: &Path, env: &[(&str, &str)]) -> Result<Self> {
        Ok(Self::with_transport(ProcessClient::spawn_with_env(
            executable,
            "script-renderer",
            env,
        )?))
    }
    fn with_transport(transport: ProcessClient<Response>) -> Self {
        Self {
            transport,
            next_id: 1,
            revision: 0,
            broker: None,
            loading: false,
            next_deadline: None,
            next_delay_ms: None,
            console: Vec::new(),
            scroll_y: 0.,
            navigation: None,
            open_windows: Vec::new(),
            downloads: Vec::new(),
            select_popup: None,
            file_picker: None,
            context_menu: None,
        }
    }
    fn send(&mut self, command: Command) -> Result<Reply> {
        self.send_with_loader(command, None)
    }
    fn send_with_loader(
        &mut self,
        command: Command,
        fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<Reply> {
        Ok(self.exchange(command, fetch)?.0)
    }
    /// One request and its reply, with the raw bytes that followed it.
    fn exchange(
        &mut self,
        command: Command,
        mut fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<(Reply, Vec<u8>)> {
        anyhow::ensure!(
            self.broker.is_none() || fetch.is_none(),
            "resource loader is already owned by this document"
        );
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("request ids exhausted"))?;
        let mut resources = 0;
        let broker = &mut self.broker;
        let result = self.transport.request_events(
            &Request {
                version: protocol::VERSION,
                request_id: id,
                command,
            },
            |response| {
                anyhow::ensure!(
                    response.version == protocol::VERSION && response.request_id == id,
                    "stale or incompatible script response"
                );
                if matches!(response.result, Ok(Reply::ResourceNeeded { .. })) {
                    resources += 1;
                    anyhow::ensure!(
                        resources <= super::loading::MAX_SCRIPT_RESOURCES,
                        "script resource request limit exceeded"
                    );
                }
                if let Some(broker) = broker
                    && let Ok(reply) = &response.result
                    && let Some(event) = broker.event(reply)?
                {
                    return Ok(match event {
                        ProcessEvent::Done => ProcessEvent::Done,
                        ProcessEvent::Continue(command) => {
                            ProcessEvent::Continue(command.map(|command| Request {
                                version: protocol::VERSION,
                                request_id: id,
                                command,
                            }))
                        }
                    });
                }
                let Ok(Reply::ResourceNeeded { url }) = &response.result else {
                    return Ok(ProcessEvent::Done);
                };
                Ok(ProcessEvent::Continue(Some(Request {
                    version: protocol::VERSION,
                    request_id: id,
                    command: Command::SupplyResource(protocol::Resource {
                        url: url.clone(),
                        bytes: fetch.as_mut().and_then(|fetch| fetch(url)),
                    }),
                })))
            },
        );
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                self.broker.take();
                self.loading = false;
                return Err(error);
            }
        };
        if response.version != protocol::VERSION || response.request_id != id {
            let _ = self.transport.terminate();
            anyhow::bail!("stale or incompatible script response");
        }
        let pixels = response.pixels;
        let mut reply = response.result.map_err(anyhow::Error::msg)?;
        if let Reply::Ready { console, .. }
        | Reply::Clicked { console, .. }
        | Reply::Rendered { console, .. }
        | Reply::Painted { console, .. }
        | Reply::Input { console, .. } = &mut reply
            && self.console.len() < 10_000
        {
            self.console.append(console);
        }
        if let Reply::SessionFailed { error } = reply {
            self.broker.take();
            self.loading = false;
            anyhow::bail!(error);
        }
        if let Reply::Ready {
            next_deadline,
            next_delay_ms,
            ..
        } = &reply
        {
            self.next_deadline = *next_deadline;
            self.next_delay_ms = *next_delay_ms;
        }
        if let Reply::Ready { page, .. } | Reply::Input { page, .. } = &mut reply {
            let PageState {
                scroll_y,
                navigation,
                open_windows,
                downloads,
                select_popup,
                context_menu,
                file_picker,
            } = std::mem::take(page);
            if file_picker.is_some() {
                self.file_picker = file_picker;
            }
            self.scroll_y = scroll_y;
            self.open_windows.extend(open_windows);
            self.downloads.extend(downloads);
            if select_popup.is_some() {
                self.select_popup = select_popup;
            }
            if context_menu.is_some() {
                self.context_menu = context_menu;
            }
            if navigation.is_some() {
                self.navigation = navigation;
            }
        }
        match &reply {
            Reply::Ready {
                revision, loading, ..
            }
            | Reply::Clicked {
                revision, loading, ..
            }
            | Reply::Rendered {
                revision, loading, ..
            }
            | Reply::Painted {
                revision, loading, ..
            }
            | Reply::Input {
                revision, loading, ..
            } => {
                self.revision = *revision;
                self.loading = *loading;
            }
            _ => {}
        }
        Ok((reply, pixels))
    }

    /// Owns one concurrent provider through parsing and all retained turns.
    /// Close or fatal session failure cancels outstanding resource work.
    pub fn open_with_loader(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        loader: Box<dyn super::resources::ResourceLoader + Send>,
    ) -> Result<Vec<String>> {
        self.open_owned(html, budget_ms, view, loader, None, false)
    }
    /// Return at the first pending script load so the host can paint or dispatch
    /// input. Later commands resume the same parser/realm without waiting for I/O.
    pub fn open_progressive_with_loader(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        loader: Box<dyn super::resources::ResourceLoader + Send>,
    ) -> Result<Vec<String>> {
        self.open_owned(
            html,
            budget_ms,
            view,
            loader,
            Some(Default::default()),
            false,
        )
    }
    /// `open_progressive_with_loader` for a document that starts with the
    /// browser's cookies and storage for its URL.
    pub fn open_progressive_with_state(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        state: super::process::DocumentState,
        loader: Box<dyn super::resources::ResourceLoader + Send>,
    ) -> Result<Vec<String>> {
        self.open_owned(html, budget_ms, view, loader, Some(state), false)
    }
    /// Like [`Self::open_progressive_with_state`], but `html` is only an initial
    /// prefix and more bytes follow via [`Self::feed_html`].
    pub fn open_streaming_with_state(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        state: super::process::DocumentState,
        loader: Box<dyn super::resources::ResourceLoader + Send>,
    ) -> Result<Vec<String>> {
        self.open_owned(html, budget_ms, view, loader, Some(state), true)
    }
    /// Appends HTML bytes to a streaming document parser.
    pub fn feed_html(&mut self, chunk: Vec<u8>, eof: bool) -> Result<Vec<String>> {
        match self.send(Command::FeedHtml { chunk, eof })? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected feed_html response"),
        }
    }
    fn open_owned(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        loader: Box<dyn super::resources::ResourceLoader + Send>,
        // Some: progressive, with the document's browser state.
        progressive: Option<super::process::DocumentState>,
        streaming: bool,
    ) -> Result<Vec<String>> {
        view.validate()?;
        anyhow::ensure!(
            self.broker.is_none(),
            "close the current resource document before opening another"
        );
        self.broker = Some(super::broker::ResourceBroker::new(loader)?);
        let command = if let Some(state) = progressive {
            Command::OpenProgressive {
                html,
                budget_ms,
                view,
                state,
                streaming,
            }
        } else {
            Command::OpenConcurrent {
                html,
                budget_ms,
                view,
            }
        };
        let result = self.send(command);
        match result {
            Ok(Reply::Ready { errors, .. }) => Ok(errors),
            Ok(_) => {
                self.broker.take();
                anyhow::bail!("unexpected concurrent open response")
            }
            Err(error) => {
                self.broker.take();
                Err(error)
            }
        }
    }
    pub fn open(&mut self, html: Vec<u8>, budget_ms: u64) -> Result<Vec<String>> {
        match self.send(Command::Open {
            html,
            budget_ms,
            url: None,
            resource_loading: false,
            view: None,
        })? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected open response"),
        }
    }
    pub fn open_with_resources(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        url: Option<String>,
        fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Vec<String>> {
        self.open_with_resources_in_view(
            html,
            budget_ms,
            super::ScriptView {
                url,
                ..Default::default()
            },
            fetch,
        )
    }

    pub fn open_with_resources_in_view(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Vec<String>> {
        view.validate()?;
        match self.send_with_loader(
            Command::Open {
                html,
                budget_ms,
                url: view.url.clone(),
                resource_loading: true,
                view: Some(view),
            },
            Some(fetch),
        )? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected open response"),
        }
    }
    pub fn evaluate(&mut self, source: String) -> Result<Vec<String>> {
        self.evaluate_with_loader(source, None)
    }
    /// Evaluates `source` in document realm `realm` (diagnostics).
    pub fn evaluate_in(&mut self, realm: usize, source: String) -> Result<Vec<String>> {
        match self.send_with_loader(Command::EvaluateIn { realm, source }, None)? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected evaluation response"),
        }
    }
    pub fn evaluate_with_resources(
        &mut self,
        source: String,
        fetch: &mut ResourceFetcher<'_>,
    ) -> Result<Vec<String>> {
        self.evaluate_with_loader(source, Some(fetch))
    }
    fn evaluate_with_loader(
        &mut self,
        source: String,
        fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<Vec<String>> {
        match self.send_with_loader(Command::Evaluate { source }, fetch)? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected evaluation response"),
        }
    }
    pub fn click(
        &mut self,
        target: ClickTarget,
        x: f32,
        y: f32,
    ) -> Result<(Vec<String>, bool, Option<String>)> {
        self.click_with_loader(target, x, y, None)
    }
    pub fn click_with_resources(
        &mut self,
        target: ClickTarget,
        x: f32,
        y: f32,
        fetch: &mut ResourceFetcher<'_>,
    ) -> Result<(Vec<String>, bool, Option<String>)> {
        self.click_with_loader(target, x, y, Some(fetch))
    }
    fn click_with_loader(
        &mut self,
        target: ClickTarget,
        x: f32,
        y: f32,
        fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<(Vec<String>, bool, Option<String>)> {
        match self.send_with_loader(Command::Click { target, x, y }, fetch)? {
            Reply::Clicked {
                errors,
                default_prevented,
                href,
                ..
            } => Ok((errors, default_prevented, href)),
            _ => anyhow::bail!("unexpected click response"),
        }
    }
    pub fn advance(&mut self, timestamp_ms: f64) -> Result<Vec<String>> {
        self.advance_with_viewport(timestamp_ms, None)
    }

    /// Supplies the current host viewport before timers and animation callbacks.
    pub fn advance_with_viewport(
        &mut self,
        timestamp_ms: f64,
        viewport: Option<super::ScriptViewport>,
    ) -> Result<Vec<String>> {
        self.advance_with_loader(timestamp_ms, viewport, None)
    }
    pub fn advance_with_resources(
        &mut self,
        timestamp_ms: f64,
        viewport: Option<super::ScriptViewport>,
        fetch: &mut ResourceFetcher<'_>,
    ) -> Result<Vec<String>> {
        self.advance_with_loader(timestamp_ms, viewport, Some(fetch))
    }
    fn advance_with_loader(
        &mut self,
        timestamp_ms: f64,
        viewport: Option<super::ScriptViewport>,
        fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<Vec<String>> {
        if let Some(viewport) = viewport {
            viewport.validate()?;
        }
        anyhow::ensure!(
            timestamp_ms.is_finite() && timestamp_ms >= 0.,
            "invalid frame timestamp"
        );
        match self.send_with_loader(
            Command::Advance {
                timestamp_ms,
                viewport,
            },
            fetch,
        )? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected frame advance response"),
        }
    }
    /// Merge approved viewport/resource inputs before the next VM task, without
    /// painting, executing JS or resuming an initial parser/source dependency.
    pub fn update_render_inputs(&mut self, request: &RenderRequest) -> Result<()> {
        match self.send(Command::UpdateRenderInputs(request.clone()))? {
            Reply::Ready { errors, .. } if errors.is_empty() => Ok(()),
            _ => anyhow::bail!("unexpected render input update response"),
        }
    }
    pub fn render(&mut self, request: &RenderRequest) -> Result<Frame> {
        match self.send(Command::RenderRetained(request.clone()))? {
            Reply::Rendered { frame, .. } => Ok(*frame),
            _ => anyhow::bail!("unexpected render response"),
        }
    }
    pub fn render_with_resources(
        &mut self,
        request: &mut RenderRequest,
        fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Frame> {
        crate::client::render_with_resources(request, fetch, &mut |request| self.render(request))
    }
    /// Lays out and rasterizes the document at `viewport` (the layout is the
    /// one script observations use, so unchanged subtrees are replayed).
    pub fn paint(&mut self, viewport: super::ScriptViewport) -> Result<PaintedFrame> {
        viewport.validate()?;
        match self.exchange(
            Command::Paint {
                viewport,
                frame_id: 0,
                scale: 1.,
            },
            None,
        )? {
            (
                Reply::Painted {
                    revision,
                    width,
                    height,
                    scroll_y,
                    content_height,
                    display_items,
                    missing,
                    bytes,
                    layout_us,
                    raster_us,
                    title,
                    url,
                    ..
                },
                pixels,
            ) => {
                anyhow::ensure!(
                    pixels.len() == bytes && bytes == width as usize * height as usize * 4,
                    "painted frame size mismatch"
                );
                Ok(PaintedFrame {
                    frame_id: 0,
                    revision,
                    width,
                    height,
                    scroll_y,
                    content_height,
                    display_items,
                    missing,
                    pixels,
                    layout_us,
                    raster_us,
                    title,
                    url,
                })
            }
            _ => anyhow::bail!("unexpected paint response"),
        }
    }
    /// Lays out the document at `viewport` and has the renderer's raster
    /// thread paint it; the frame reaches the `spawn_live` sink with
    /// `frame_id` (non-zero). A frame not started before the next paint is
    /// skipped.
    pub fn paint_async(
        &mut self,
        viewport: super::ScriptViewport,
        frame_id: u64,
        scale: f32,
    ) -> Result<QueuedPaint> {
        viewport.validate()?;
        anyhow::ensure!(frame_id != 0, "asynchronous paints need a frame id");
        match self.exchange(
            Command::Paint {
                viewport,
                frame_id,
                scale,
            },
            None,
        )? {
            (
                Reply::Painted {
                    revision,
                    content_height,
                    missing,
                    bytes: 0,
                    layout_us,
                    title,
                    url,
                    ..
                },
                _,
            ) => Ok(QueuedPaint {
                revision,
                content_height,
                missing,
                layout_us,
                title,
                url,
            }),
            _ => anyhow::bail!("unexpected paint response"),
        }
    }
    /// Milliseconds until the next task is runnable, from the latest Ready
    /// reply (0 when one is runnable now); None when nothing was scheduled.
    pub fn next_delay_ms(&self) -> Option<f64> {
        self.next_delay_ms
    }
    /// Dispatches trusted user input and runs its default actions.
    pub fn input(&mut self, event: InputEvent) -> Result<InputOutcome> {
        match self.send(Command::Input(event))? {
            Reply::Input {
                errors,
                default_prevented,
                cursor,
                clipboard,
                link,
                found,
                ..
            } => Ok(InputOutcome {
                errors,
                default_prevented,
                cursor,
                clipboard,
                link,
                found,
            }),
            _ => anyhow::bail!("unexpected input response"),
        }
    }
    /// The page's scroll offset as of the latest turn (pages scroll
    /// themselves: wheel and key input, script); pass it back with the
    /// viewport of later turns.
    pub fn scroll_y(&self) -> f32 {
        self.scroll_y
    }
    /// A navigation of the document the page requested (link activation,
    /// `location`, form submission), as an absolute URL.
    pub fn take_navigation(&mut self) -> Option<String> {
        self.navigation.take()
    }
    /// Tabs the page opened (`target=_blank` links, `window.open`).
    pub fn take_context_menu(&mut self) -> Option<super::process::ContextMenu> {
        self.context_menu.take()
    }
    pub fn take_file_picker(&mut self) -> Option<super::process::FilePicker> {
        self.file_picker.take()
    }

    pub fn take_select_popup(&mut self) -> Option<super::process::SelectPopup> {
        self.select_popup.take()
    }
    pub fn take_open_windows(&mut self) -> Vec<super::process::OpenWindow> {
        std::mem::take(&mut self.open_windows)
    }
    pub fn take_downloads(&mut self) -> Vec<super::process::DownloadRequest> {
        std::mem::take(&mut self.downloads)
    }
    /// Console messages the page logged since the last call.
    pub fn take_console(&mut self) -> Vec<super::ConsoleMessage> {
        std::mem::take(&mut self.console)
    }
    pub fn precompile(&mut self, url: String, source: String) -> Result<()> {
        let _ = self.send(Command::Precompile { url, source })?;
        Ok(())
    }
    pub fn set_visible(&mut self, visible: bool) -> Result<()> {
        let _ = self.send(Command::SetVisible { visible })?;
        Ok(())
    }
    pub fn close(&mut self) -> Result<()> {
        match self.send(Command::Close)? {
            Reply::Closed => {
                self.broker.take();
                self.loading = false;
                Ok(())
            }
            _ => anyhow::bail!("unexpected close response"),
        }
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// Frame discovery skips stylesheets already owned by the native scheduler.
    pub fn stylesheet_pending(&self, url: &str) -> bool {
        self.broker
            .as_ref()
            .is_some_and(|broker| broker.pending_stylesheet(url))
    }
    pub fn is_loading(&self) -> bool {
        self.loading
    }
    /// Document time (ms) of the next runnable task, from the latest Ready
    /// reply (Advance, Evaluate, open); None when nothing was scheduled.
    pub fn next_deadline(&self) -> Option<f64> {
        self.next_deadline
    }
    pub fn process_id(&self) -> u32 {
        self.transport.process_id()
    }
    /// A handle that ends this client's renderer from another thread.
    pub fn killer(&self) -> crate::client::RendererKiller {
        self.transport.killer()
    }
    pub fn terminate(&mut self) -> Result<()> {
        let result = self.transport.terminate();
        self.broker.take();
        self.loading = false;
        result
    }
}
