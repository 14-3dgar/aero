//! The browser window: a toolbar, one web surface showing the page's
//! rasterized frames, and a status line. No DOM nodes become GPUI views.
//! Scripted pages run live in a renderer process (`aero::live`) that gets
//! the window's input and scrolls itself; without scripts, frames are
//! rendered on request (`PageRenderer`) and the window scrolls them.
use aero::{
    page::{PageFetch, PageRenderer},
    protocol::{self, RenderRequest},
    render::DisplayList,
};
use anyhow::Result;
use gpui::{
    App, Application, Bounds, Context, CursorStyle, FocusHandle, MouseButton, RenderImage, Window,
    WindowBounds, WindowOptions, div, img, prelude::*, px, rgb, size,
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

mod address;

const TOOLBAR: f32 = 52.;
const STATUS_LINE: f32 = 28.;

/// What a browser tab shows.
#[derive(Clone, Debug, PartialEq)]
enum Location {
    /// A local file (and the query and fragment of its URL, e.g.
    /// `?suites=…`); it and its links stay inside `Browser::root`.
    File(PathBuf, String),
    /// An `http(s):` URL, fetched in this process (`aero::net`).
    Web(String),
}

/// The `file:` URL of a local document, with its query and fragment.
fn file_document_url(path: &std::path::Path, suffix: &str) -> Option<String> {
    aero::subresource::file_url(path).map(|url| format!("{url}{suffix}"))
}

impl Location {
    fn label(&self) -> String {
        match self {
            Location::File(path, suffix) => format!("file://{}{suffix}", path.display()),
            Location::Web(url) => web_url(url),
        }
    }
}

/// The URL a web location shows: a form submission (an encoded
/// `net::HttpRequest`) shows the URL it was sent to.
fn web_url(location: &str) -> String {
    aero::net::HttpRequest::decode(location)
        .map_or_else(|| location.to_owned(), |request| request.url)
}

struct Browser {
    executable: PathBuf,
    root: PathBuf,
    location: Location,
    history: Vec<Location>,
    /// Locations gone back from, most recent last.
    forward: Vec<Location>,
    fetcher: Arc<aero::net::Fetcher>,
    /// localStorage and sessionStorage of every origin (profile.rs).
    storage: Arc<aero::storage::WebStorage>,
    navigation: aero::navigation::NavigationLoader,
    document: Option<aero::navigation::DocumentLoad>,
    epoch: u64,
    /// The web surface's size (CSS px).
    viewport: (u32, u32),
    failed_epoch: Option<u64>,
    /// Why the current document failed (shown in place of the page).
    failure: Option<String>,
    /// Whether the "not responding" banner is shown.
    hung: bool,
    image: Option<Arc<RenderImage>>,
    /// Replaced frames whose GPU textures are released at the next render.
    retired: Vec<Arc<RenderImage>>,
    status: String,
    title: String,
    /// The live document's URL as the page last reported it (history
    /// pushState / replaceState and fragment changes keep the document).
    page_url: Option<String>,
    /// Scroll offset and document height of the presented frame.
    presented: (f32, f32),
    /// Keyboard focus of the web surface.
    focus: FocusHandle,
    address_focus: FocusHandle,
    /// The address being typed, while the address bar has focus.
    address: Option<address::LineEdit>,
    page: Page,
}

enum Page {
    Static(StaticPage),
    /// Uninhabited without the `script` feature.
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    Live(LiveShell),
}

/// A page without scripts: frames rendered on request, scrolled by the window.
struct StaticPage {
    renderer: Arc<Mutex<Option<PageRenderer>>>,
    resource_pool: aero::resources::ThreadedResourcePool,
    clock: std::time::Instant,
    scroll: f32,
    requested: Option<(u64, u32, u32, u32, u64)>,
    pending: bool,
    loading_resources: bool,
    list: Option<DisplayList>,
    presented_scroll: f32,
    /// Height of the presented document (scroll range).
    content_height: f32,
}

/// The window's side of a live scripted page (`aero::live`).
#[cfg(feature = "script")]
struct LiveShell {
    page: aero::live::LivePage,
    /// The navigation epoch whose document was sent to the driver.
    opened: Option<u64>,
    size: Option<(u32, u32)>,
}
#[cfg(not(feature = "script"))]
enum LiveShell {}

struct FrameUpdate {
    pixels: Option<(protocol::Frame, Arc<RenderImage>)>,
    loading_resources: bool,
}

impl Browser {
    fn navigate(&mut self, location: Location, remember: bool) -> Result<()> {
        let location = match location {
            Location::File(path, suffix) => {
                let path = path.canonicalize()?;
                anyhow::ensure!(
                    path.starts_with(&self.root) && path.is_file(),
                    "local links must stay inside {}",
                    self.root.display()
                );
                Location::File(path, suffix)
            }
            web => web,
        };
        let epoch = self
            .epoch
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("navigation epochs exhausted"))?;
        let document = self.navigation.navigate(
            epoch,
            match &location {
                Location::Web(url) => Some(url.as_str()),
                Location::File(..) => None,
            },
        )?;
        if remember {
            // A submitted form is remembered as a plain visit of the page it
            // led to: going back does not send the form again.
            let entry = match &self.location {
                Location::Web(url) if aero::net::HttpRequest::decode(url).is_some() => {
                    Location::Web(
                        self.document_url()
                            .map_or_else(|| web_url(url), String::from),
                    )
                }
                location => location.clone(),
            };
            self.history.push(entry);
            self.forward.clear();
        }
        self.location = location;
        self.epoch = epoch;
        self.page_url = None;
        self.document = document;
        self.failed_epoch = None;
        self.failure = None;
        self.hung = false;
        if let Page::Static(page) = &mut self.page {
            page.pending = false;
            page.loading_resources = false;
            page.requested = None;
            page.scroll = 0.;
            page.list = None;
        }
        self.retire_image();
        self.presented = (0., 0.);
        self.status = "Loading…".into();
        Ok(())
    }

    /// The URL the address bar shows: the document's after redirects once
    /// it has loaded, else the location being loaded.
    fn shown_url(&self) -> String {
        match &self.location {
            Location::Web(_) => self
                .document_url()
                .map_or_else(|| self.location.label(), String::from),
            Location::File(..) => self.location.label(),
        }
    }

    /// The current document's URL (after redirects, for web pages).
    fn document_url(&self) -> Option<url::Url> {
        match &self.location {
            Location::File(path, suffix) => {
                file_document_url(path, suffix).and_then(|url| url::Url::parse(&url).ok())
            }
            Location::Web(_) if let Some(url) = &self.page_url => url::Url::parse(url).ok(),
            Location::Web(url) => {
                let fetched = self
                    .document
                    .as_ref()
                    .and_then(|load| load.poll().ok().flatten())
                    .map(|document| document.url.clone());
                url::Url::parse(&fetched.unwrap_or_else(|| web_url(url))).ok()
            }
        }
    }

    /// Follows a link (relative to the current document) or a navigation a
    /// page requested.
    fn follow_link(&mut self, href: String) {
        // A form submission with a body (POST): the page's renderer built it.
        if let Some(request) = aero::net::HttpRequest::decode(&href) {
            if !aero::net::is_network_url(&request.url) {
                self.status = format!("Form submission to {} is not supported", request.url);
                return;
            }
            if let Err(error) = self.navigate(Location::Web(href), true) {
                self.status = format!("Navigation refused: {error:#}");
            }
            return;
        }
        let Some(target) = self
            .document_url()
            .and_then(|base| base.join(href.trim()).ok())
        else {
            self.status = format!("Unusable link {href}");
            return;
        };
        let mut without_fragment = target.clone();
        without_fragment.set_fragment(None);
        if let Some(mut current) = self.document_url() {
            current.set_fragment(None);
            if current == without_fragment && target.fragment().is_some() {
                self.status = "In-page anchors need scripts (run without --no-scripts)".into();
                return;
            }
        }
        // Navigating to the document's own URL (a reload) replaces its
        // history entry instead of adding one.
        let remember = self.document_url().is_none_or(|current| current != target);
        let next = match target.scheme() {
            "http" | "https" => Location::Web(target.into()),
            // Web pages never open local files.
            "file" if matches!(self.location, Location::File(..)) => match target.to_file_path() {
                Ok(path) => Location::File(path, target[url::Position::AfterPath..].to_owned()),
                Err(()) => {
                    self.status = format!("Unusable link {href}");
                    return;
                }
            },
            scheme => {
                self.status = format!("{scheme}: links are not supported");
                return;
            }
        };
        if let Err(error) = self.navigate(next, remember) {
            self.status = format!("Navigation refused: {error:#}");
        }
    }

    /// Moves through the session history: back to the previous location, or
    /// (`forward`) to the one gone back from.
    fn traverse(&mut self, forward: bool) {
        let stack = if forward {
            &self.forward
        } else {
            &self.history
        };
        let Some(location) = stack.last().cloned() else {
            return;
        };
        let current = self.location.clone();
        if let Err(error) = self.navigate(location, false) {
            self.status = format!("Navigation failed: {error:#}");
            return;
        }
        let (from, to) = if forward {
            (&mut self.forward, &mut self.history)
        } else {
            (&mut self.history, &mut self.forward)
        };
        from.pop();
        to.push(current);
    }

    fn reload(&mut self) {
        let scroll = match &self.page {
            Page::Static(page) => page.scroll,
            Page::Live(_) => 0.,
        };
        // The page's current URL (after pushState), not the one it loaded.
        let location = match (&self.location, &self.page_url) {
            (Location::Web(_), Some(url)) => Location::Web(url.clone()),
            (location, _) => location.clone(),
        };
        match self.navigate(location, false) {
            Ok(()) => {
                if let Page::Static(page) = &mut self.page {
                    page.scroll = scroll;
                }
            }
            Err(error) => self.status = format!("Reload failed: {error:#}"),
        }
    }

    /// Navigates to an address typed into the address bar; a local file
    /// becomes the new root for its links.
    fn open_address(&mut self, text: &str) {
        let (location, root) = match address::parse(text) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.status = format!("{error:#}");
                return;
            }
        };
        let previous = root.map(|root| std::mem::replace(&mut self.root, root));
        if let Err(error) = self.navigate(location, true) {
            self.status = format!("Navigation refused: {error:#}");
            if let Some(previous) = previous {
                self.root = previous;
            }
        }
    }

    fn edit_address(&mut self, window: &mut Window) {
        self.address = Some(address::LineEdit::selected(self.shown_url()));
        window.focus(&self.address_focus);
    }

    /// Window shortcuts, before the focused element sees the key.
    fn shortcut(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let gpui::Modifiers {
            control,
            alt,
            platform,
            shift,
            ..
        } = keystroke.modifiers;
        let command = control || platform;
        match (keystroke.key.as_str(), command, alt, shift) {
            ("l", true, false, false) | ("d", false, true, false) | ("f6", false, false, false) => {
                self.edit_address(window)
            }
            ("left", false, true, false) => self.traverse(false),
            ("right", false, true, false) => self.traverse(true),
            ("r", true, false, false) | ("f5", false, false, false) => self.reload(),
            // Escape stops a page stuck in a script.
            ("escape", false, false, false) if self.hung => {
                #[cfg(feature = "script")]
                if let Page::Live(live) = &self.page {
                    live.page.stop();
                }
                self.hung = false;
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Keys typed into the address bar.
    fn address_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &mut self.address else {
            return;
        };
        let keystroke = &event.keystroke;
        let extend = keystroke.modifiers.shift;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        match keystroke.key.as_str() {
            "escape" => {
                self.address = None;
                window.focus(&self.focus);
            }
            "enter" => {
                let text = std::mem::take(&mut edit.text);
                self.address = None;
                window.focus(&self.focus);
                self.open_address(&text);
            }
            "backspace" => edit.delete(false),
            "delete" => edit.delete(true),
            "left" => edit.move_to(address::Motion::Left, extend),
            "right" => edit.move_to(address::Motion::Right, extend),
            "home" => edit.move_to(address::Motion::Start, extend),
            "end" => edit.move_to(address::Motion::End, extend),
            "a" if command => edit.select_all(),
            "c" | "x" if command => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    edit.selected_text().to_owned(),
                ));
                if keystroke.key == "x" {
                    edit.insert("");
                }
            }
            "v" if command => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    edit.insert(&text);
                }
            }
            "space" if !command => edit.insert(" "),
            _ if !command && keystroke.key_char.is_some() => {
                edit.insert(keystroke.key_char.as_deref().unwrap_or_default())
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn address_bar(&self, window: &Window, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let focused = self.address_focus.is_focused(window);
        let field = div()
            .id("address")
            .track_focus(&self.address_focus)
            .flex_1()
            .h(px(30.))
            .px_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(if focused { 0x3b82f6 } else { 0xd5dbe3 }))
            .bg(rgb(0xffffff))
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.address.is_none() {
                        this.edit_address(window);
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(Self::address_key));
        let Some(edit) = self.address.as_ref().filter(|_| focused) else {
            return field.child(div().truncate().child(self.shown_url()));
        };
        let range = edit.selection();
        let caret = || div().w(px(1.)).h(px(18.)).flex_none().bg(rgb(0x202934));
        let selected = div()
            .bg(rgb(0xbfdbfe))
            .child(edit.text[range.clone()].to_owned());
        let caret_first = edit.caret == range.start;
        field
            .child(edit.text[..range.start].to_owned())
            .when(caret_first, |field| field.child(caret()))
            .child(selected)
            .when(!caret_first, |field| field.child(caret()))
            .child(edit.text[range.end..].to_owned())
    }

    fn retire_image(&mut self) {
        if let Some(image) = self.image.take() {
            self.retired.push(image);
        }
    }

    /// The fetcher of navigation `epoch`'s subresources: local files stay
    /// inside `root`, web pages only reach the network. It also answers the
    /// renderer's cookie and storage accesses for the page's origin.
    fn subresource_fetch(&self) -> PageFetch {
        let location = self.location.clone();
        let root = self.root.clone();
        let fetcher = self.fetcher.clone();
        let storage = self.storage.clone();
        let document = self.document.clone();
        // The page's URL after redirects (its load has finished by the time
        // the renderer fetches anything).
        let page = move || match &location {
            Location::File(path, suffix) => file_document_url(path, suffix),
            Location::Web(url) => Some(
                document
                    .as_ref()
                    .and_then(|load| load.poll().ok().flatten())
                    .map_or_else(|| web_url(url), |document| document.url.clone()),
            ),
        };
        Arc::new(move |url| {
            let page = page();
            if let Some(access) = aero::storage::StorageAccess::decode(url) {
                return storage.access(&access, page.as_deref());
            }
            match page {
                Some(page) if aero::net::is_network_url(&page) => aero::net::is_network_url(url)
                    .then(|| fetcher.fetch_resource_from(url, Some(&page)))
                    .flatten(),
                _ => aero::subresource::fetch_local(&root, url),
            }
        })
    }

    /// The current document's HTML and URL; waits for a web document.
    fn document_source(
        &self,
    ) -> impl FnOnce() -> Result<(Vec<u8>, Option<String>)> + Send + 'static {
        let epoch = self.epoch;
        let location = self.location.clone();
        let document = self.document.clone();
        move || match &location {
            Location::File(path, suffix) => {
                Ok((super::read_html(path)?, file_document_url(path, suffix)))
            }
            Location::Web(_) => {
                let load = document
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("missing document load"))?;
                anyhow::ensure!(load.epoch() == epoch, "stale document load");
                let document = load.wait()?;
                Ok((document.html.clone(), Some(document.url.clone())))
            }
        }
    }

    /// Opens the current document in the live driver, sends viewport
    /// changes, and presents its newest frame and events.
    #[cfg(feature = "script")]
    fn drive_live(&mut self, cx: &mut Context<Self>) {
        let Page::Live(live) = &mut self.page else {
            return;
        };
        if live.opened != Some(self.epoch) {
            if self.failed_epoch == Some(self.epoch) {
                return;
            }
            live.opened = Some(self.epoch);
            live.size = Some(self.viewport);
            let source = Box::new(self.document_source());
            let fetch = self.subresource_fetch();
            let Page::Live(live) = &mut self.page else {
                unreachable!()
            };
            live.page.open(self.epoch, source, fetch, self.viewport);
        } else if live.size != Some(self.viewport) {
            live.size = Some(self.viewport);
            live.page.resize(self.viewport.0, self.viewport.1);
        }
        let Page::Live(live) = &mut self.page else {
            unreachable!()
        };
        let mut navigate = None;
        for event in live.page.take_events() {
            match event {
                aero::live::LiveEvent::Navigate { epoch, url } if epoch == self.epoch => {
                    navigate = Some(url);
                }
                aero::live::LiveEvent::Copy { text } => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
                aero::live::LiveEvent::Failed { epoch, error } if epoch == self.epoch => {
                    self.failed_epoch = Some(epoch);
                    self.status = format!("Page failed: {error}");
                    self.failure = Some(error);
                }
                _ => {}
            }
        }
        self.title = live.page.title();
        let url = live.page.url();
        if !url.is_empty() && self.page_url.as_deref() != Some(url.as_str()) {
            self.page_url = Some(url);
        }
        if let Some(frame) = live.page.take_frame()
            && frame.epoch == self.epoch
        {
            let mut pixels = frame.pixels;
            // GPUI's RenderImage contract is BGRA; the engine paints RGBA.
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            if let Some(buffer) = image::RgbaImage::from_raw(frame.width, frame.height, pixels) {
                self.retire_image();
                self.image = Some(Arc::new(RenderImage::new(smallvec::smallvec![
                    image::Frame::new(buffer)
                ])));
                self.presented = (frame.scroll_y, frame.content_height);
                self.status = format!(
                    "{} paint items · layout {:.1} ms · raster {:.1} ms · development build",
                    frame.display_items,
                    frame.layout_us as f64 / 1000.,
                    frame.raster_us as f64 / 1000.
                );
            }
        }
        if let Some(url) = navigate {
            self.follow_link(url);
        }
    }

    #[cfg(not(feature = "script"))]
    fn drive_live(&mut self, _: &mut Context<Self>) {}

    /// Sends user input to a live page.
    #[cfg(feature = "script")]
    fn live_input(&self, event: aero::script::process::InputEvent) {
        if let Page::Live(live) = &self.page {
            live.page.input(self.epoch, event);
        }
    }

    fn request_frame(&mut self, cx: &mut Context<Self>) {
        let Page::Static(page) = &mut self.page else {
            self.drive_live(cx);
            return;
        };
        if self.failed_epoch == Some(self.epoch) {
            return;
        }
        let key = (
            self.epoch,
            self.viewport.0,
            self.viewport.1,
            page.scroll.to_bits(),
            if page.loading_resources {
                page.clock.elapsed().as_millis() as u64 / 16
            } else {
                0
            },
        );
        if page.pending || page.requested == Some(key) {
            return;
        }
        page.pending = true;
        page.requested = Some(key);
        let scroll = page.scroll;
        let renderer = page.renderer.clone();
        let resource_pool = page.resource_pool.clone();
        let source = self.document_source();
        let fetch = self.subresource_fetch();
        let navigation = self.navigation.clone();
        let executable = self.executable.clone();
        let task = cx.background_executor().spawn(async move {
            let (html, url) = source()?;
            let mut request = RenderRequest {
                version: protocol::VERSION,
                request_id: key.0,
                html,
                width: key.1,
                height: key.2,
                scroll_y: scroll,
                url,
                resources: Vec::new(),
                discovery_only: false,
                diagnostics: false,
            };
            anyhow::ensure!(navigation.is_current(key.0), "navigation cancelled");
            let mut owner = renderer
                .lock()
                .map_err(|_| anyhow::anyhow!("renderer owner poisoned"))?;
            anyhow::ensure!(navigation.is_current(key.0), "navigation cancelled");
            if owner.is_none() {
                *owner = Some(PageRenderer::new(&executable, false, resource_pool)?);
            }
            let renderer = owner.as_mut().expect("renderer just created");
            let result = renderer.render(key.0, &mut request, &fetch);
            let loading_resources = renderer.resources_loading();
            if result.is_err() {
                *owner = None;
            }
            drop(owner);
            let Some(frame) = result? else {
                return Ok(FrameUpdate {
                    pixels: None,
                    loading_resources,
                });
            };
            let mut pixels = image::load_from_memory(&frame.png)?.into_rgba8();
            // GPUI's RenderImage contract is BGRA; the engine/PNG stays RGBA.
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
                pixels
            )]));
            Ok::<_, anyhow::Error>(FrameUpdate {
                pixels: Some((frame, image)),
                loading_resources,
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.epoch != key.0 {
                    return;
                }
                let Page::Static(page) = &mut this.page else {
                    return;
                };
                page.pending = false;
                match result {
                    Ok(update) => {
                        page.loading_resources = update.loading_resources;
                        if let Some((frame, image)) = update.pixels {
                            this.status = format!(
                                "{} nodes · {} paint items · development build",
                                frame.timings.nodes, frame.timings.display_items
                            );
                            page.content_height = frame.display_list.content_height;
                            page.list = Some(frame.display_list);
                            page.presented_scroll = scroll;
                            this.presented = (scroll, page.content_height);
                            this.retire_image();
                            this.image = Some(image);
                        }
                    }
                    Err(error) => {
                        page.list = None;
                        this.failed_epoch = Some(key.0);
                        this.status = format!("Load failed: {error:#}");
                        this.failure = Some(format!("{error:#}"));
                        this.retire_image();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The surface point of a window position (CSS px of the viewport).
    fn surface_point(position: gpui::Point<gpui::Pixels>) -> (f32, f32) {
        (f32::from(position.x), f32::from(position.y) - TOOLBAR)
    }

    fn cursor(&self) -> CursorStyle {
        match &self.page {
            Page::Static(_) => CursorStyle::Arrow,
            #[cfg(feature = "script")]
            Page::Live(live) => css_cursor(&live.page.cursor()),
            #[cfg(not(feature = "script"))]
            Page::Live(never) => match *never {},
        }
    }

    /// A thin indicator of the visible part of a document taller than the
    /// viewport.
    fn scroll_thumb(&self) -> Option<gpui::Div> {
        let (scroll, content) = self.presented;
        let height = self.viewport.1 as f32;
        if content <= height + 1. {
            return None;
        }
        let thumb = (height * height / content).max(24.).min(height);
        let top = (scroll / (content - height)).clamp(0., 1.) * (height - thumb);
        Some(
            div()
                .absolute()
                .top(px(top))
                .right(px(2.))
                .w(px(6.))
                .h(px(thumb))
                .rounded(px(3.))
                .bg(gpui::rgba(0x2029_3466)),
        )
    }

    /// Whether the live page has kept its renderer busy for so long that the
    /// user should be offered to stop it.
    fn page_hung(&self) -> bool {
        const HUNG_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
        match &self.page {
            #[cfg(feature = "script")]
            Page::Live(live) => live.page.busy_for().is_some_and(|busy| busy >= HUNG_AFTER),
            _ => false,
        }
    }

    /// Shown in place of a page that failed to load or whose renderer ended.
    fn failure_panel(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let reason = self.failure.as_ref()?;
        if self.failed_epoch != Some(self.epoch) {
            return None;
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .bg(rgb(0xffffff))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .px_8()
                .child(
                    div()
                        .text_xl()
                        .text_color(rgb(0x202934))
                        .child("This page stopped working"),
                )
                .child(
                    div()
                        .max_w(px(560.))
                        .text_sm()
                        .text_color(rgb(0x4a5563))
                        .child(reason.clone()),
                )
                .child(
                    div()
                        .id("reload-failed")
                        .mt_2()
                        .px_4()
                        .py_1()
                        .rounded(px(4.))
                        .bg(rgb(0x1d4f91))
                        .text_color(rgb(0xffffff))
                        .cursor_pointer()
                        .child("Reload")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reload();
                            cx.notify();
                        })),
                ),
        )
    }

    /// Offered while a page's script keeps its renderer busy.
    fn hang_banner(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.hung {
            return None;
        }
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .bg(rgb(0xfdecc8))
                .border_b_1()
                .border_color(rgb(0xd9b25c))
                .text_sm()
                .child(div().flex_1().child("This page is not responding."))
                .child(
                    div()
                        .id("stop-hung")
                        .px_3()
                        .py_1()
                        .rounded(px(4.))
                        .bg(rgb(0x1d4f91))
                        .text_color(rgb(0xffffff))
                        .cursor_pointer()
                        .child("Stop page")
                        .on_click(cx.listener(|this, _, _, cx| {
                            #[cfg(feature = "script")]
                            if let Page::Live(live) = &this.page {
                                live.page.stop();
                            }
                            this.hung = false;
                            cx.notify();
                        })),
                ),
        )
    }

    fn web_surface(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let surface = div()
            .id("web-surface")
            .track_focus(&self.focus)
            .w_full()
            .flex_1()
            .overflow_hidden()
            .bg(rgb(0xffffff))
            .relative()
            .cursor(self.cursor())
            .children(self.image.as_ref().map(|image| {
                img(image.clone())
                    .w(px(self.viewport.0 as f32))
                    .h(px(self.viewport.1 as f32))
            }))
            .children(self.scroll_thumb())
            .children(self.failure_panel(cx))
            .children(self.hang_banner(cx));
        match &self.page {
            Page::Static(_) => surface
                .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, cx| {
                    let height = this.viewport.1 as f32;
                    let Page::Static(page) = &mut this.page else {
                        return;
                    };
                    let maximum = (page.content_height - height).max(0.);
                    page.scroll = (page.scroll - f32::from(event.delta.pixel_delta(px(24.)).y))
                        .clamp(0., maximum);
                    cx.notify();
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                        let (x, y) = Self::surface_point(event.position);
                        let Page::Static(page) = &this.page else {
                            return;
                        };
                        if let Some(href) = page
                            .list
                            .as_ref()
                            .and_then(|list| list.link_at(x, y + page.presented_scroll))
                            .map(str::to_owned)
                        {
                            this.follow_link(href);
                            cx.notify();
                        }
                    }),
                ),
            #[cfg(feature = "script")]
            Page::Live(_) => live_input::listeners(surface, cx),
            #[cfg(not(feature = "script"))]
            Page::Live(never) => match *never {},
        }
    }
}

/// The platform cursor for a CSS `cursor` keyword (the keywords it has no
/// cursor for show the arrow).
#[cfg_attr(not(feature = "script"), allow(dead_code))]
fn css_cursor(keyword: &str) -> CursorStyle {
    match keyword {
        "pointer" => CursorStyle::PointingHand,
        "text" => CursorStyle::IBeam,
        "vertical-text" => CursorStyle::IBeamCursorForVerticalLayout,
        "crosshair" | "cell" => CursorStyle::Crosshair,
        "grab" => CursorStyle::OpenHand,
        "grabbing" => CursorStyle::ClosedHand,
        "not-allowed" | "no-drop" => CursorStyle::OperationNotAllowed,
        "alias" => CursorStyle::DragLink,
        "copy" => CursorStyle::DragCopy,
        "context-menu" => CursorStyle::ContextualMenu,
        "e-resize" => CursorStyle::ResizeRight,
        "w-resize" => CursorStyle::ResizeLeft,
        "ew-resize" => CursorStyle::ResizeLeftRight,
        "n-resize" => CursorStyle::ResizeUp,
        "s-resize" => CursorStyle::ResizeDown,
        "ns-resize" => CursorStyle::ResizeUpDown,
        "nesw-resize" | "ne-resize" | "sw-resize" => CursorStyle::ResizeUpLeftDownRight,
        "nwse-resize" | "nw-resize" | "se-resize" => CursorStyle::ResizeUpRightDownLeft,
        "col-resize" => CursorStyle::ResizeColumn,
        "row-resize" => CursorStyle::ResizeRow,
        "none" => CursorStyle::None,
        _ => CursorStyle::Arrow,
    }
}
/// Window input for live pages, as `InputEvent`s in viewport coordinates.
#[cfg(feature = "script")]
mod live_input {
    use super::Browser;
    use aero::script::process::{InputEvent, Modifiers};
    use gpui::{Context, MouseButton, prelude::*, px};

    fn modifiers(modifiers: gpui::Modifiers) -> Modifiers {
        Modifiers {
            shift: modifiers.shift,
            control: modifiers.control,
            alt: modifiers.alt,
            meta: modifiers.platform,
        }
    }
    /// The DOM `MouseEvent.button` of a GPUI button.
    fn button(button: MouseButton) -> Option<u8> {
        match button {
            MouseButton::Left => Some(0),
            MouseButton::Middle => Some(1),
            MouseButton::Right => Some(2),
            _ => None,
        }
    }
    fn point(position: gpui::Point<gpui::Pixels>) -> (f32, f32) {
        Browser::surface_point(position)
    }

    /// The DOM `key`, `code` and typed text of a GPUI keystroke.
    pub(super) fn dom_key(keystroke: &gpui::Keystroke) -> (String, String, Option<String>) {
        let name = keystroke.key.as_str();
        let named = match name {
            "enter" => Some("Enter"),
            "tab" => Some("Tab"),
            "backspace" => Some("Backspace"),
            "escape" => Some("Escape"),
            "delete" => Some("Delete"),
            "insert" => Some("Insert"),
            "left" => Some("ArrowLeft"),
            "right" => Some("ArrowRight"),
            "up" => Some("ArrowUp"),
            "down" => Some("ArrowDown"),
            "home" => Some("Home"),
            "end" => Some("End"),
            "pageup" => Some("PageUp"),
            "pagedown" => Some("PageDown"),
            "shift" => Some("Shift"),
            "control" => Some("Control"),
            "alt" => Some("Alt"),
            "platform" => Some("Meta"),
            _ => None,
        };
        if let Some(key) = named {
            let code = match key {
                "Shift" | "Control" | "Alt" | "Meta" => format!("{key}Left"),
                _ => key.to_owned(),
            };
            return (key.to_owned(), code, None);
        }
        if let Some(number) = name.strip_prefix('f')
            && number.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n))
        {
            let key = format!("F{number}");
            return (key.clone(), key, None);
        }
        let typed = if name == "space" {
            Some(" ".to_owned())
        } else {
            keystroke
                .key_char
                .clone()
                .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
        };
        let key = typed.clone().unwrap_or_else(|| name.to_owned());
        let shortcut = keystroke.modifiers.control || keystroke.modifiers.platform;
        (key, code(name), typed.filter(|_| !shortcut))
    }
    /// The DOM `KeyboardEvent.code` of a GPUI key name (US layout).
    fn code(name: &str) -> String {
        let mut chars = name.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_alphabetic() => format!("Key{}", c.to_ascii_uppercase()),
            (Some(c), None) if c.is_ascii_digit() => format!("Digit{c}"),
            _ => match name {
                "space" => "Space",
                "-" => "Minus",
                "=" => "Equal",
                "[" => "BracketLeft",
                "]" => "BracketRight",
                "\\" => "Backslash",
                ";" => "Semicolon",
                "'" => "Quote",
                "," => "Comma",
                "." => "Period",
                "/" => "Slash",
                "`" => "Backquote",
                _ => "",
            }
            .to_owned(),
        }
    }

    fn pointer_up(
        this: &mut Browser,
        event: &gpui::MouseUpEvent,
        _: &mut gpui::Window,
        _: &mut Context<Browser>,
    ) {
        let Some(button) = button(event.button) else {
            return;
        };
        let (x, y) = point(event.position);
        this.live_input(InputEvent::PointerUp {
            x,
            y,
            button,
            clicks: event.click_count.min(255) as u8,
            modifiers: modifiers(event.modifiers),
        });
    }

    pub(super) fn listeners(
        surface: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Browser>,
    ) -> gpui::Stateful<gpui::Div> {
        surface
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, _| {
                let (x, y) = point(event.position);
                this.live_input(InputEvent::PointerMove {
                    x,
                    y,
                    modifiers: modifiers(event.modifiers),
                });
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                if !hovered {
                    this.live_input(InputEvent::PointerLeave);
                }
            }))
            .on_any_mouse_down(
                cx.listener(|this, event: &gpui::MouseDownEvent, window, _| {
                    window.focus(&this.focus);
                    let Some(button) = button(event.button) else {
                        return;
                    };
                    let (x, y) = point(event.position);
                    this.live_input(InputEvent::PointerDown {
                        x,
                        y,
                        button,
                        clicks: event.click_count.min(255) as u8,
                        modifiers: modifiers(event.modifiers),
                    });
                }),
            )
            // Releases outside the page end a press that started on it.
            .on_mouse_up(MouseButton::Left, cx.listener(pointer_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(pointer_up))
            .on_mouse_up(MouseButton::Right, cx.listener(pointer_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(pointer_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(pointer_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(pointer_up))
            .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, _| {
                let (x, y) = point(event.position);
                let delta = event.delta.pixel_delta(px(40.));
                this.live_input(InputEvent::Wheel {
                    x,
                    y,
                    dx: -f32::from(delta.x),
                    dy: -f32::from(delta.y),
                    modifiers: modifiers(event.modifiers),
                });
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                let (key, code, text) = dom_key(&event.keystroke);
                let shortcut =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                let paste = shortcut && key == "v";
                this.live_input(InputEvent::KeyDown {
                    key,
                    code,
                    text,
                    repeat: event.is_held,
                    modifiers: modifiers(event.keystroke.modifiers),
                });
                if paste && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    this.live_input(InputEvent::Paste { text });
                }
                cx.stop_propagation();
            }))
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, cx| {
                let (key, code, _) = dom_key(&event.keystroke);
                this.live_input(InputEvent::KeyUp {
                    key,
                    code,
                    modifiers: modifiers(event.keystroke.modifiers),
                });
                cx.stop_propagation();
            }))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn keystrokes_map_to_dom_keys() {
            let key = |text: &str| super::dom_key(&gpui::Keystroke::parse(text).unwrap());
            assert_eq!(key("enter"), ("Enter".into(), "Enter".into(), None));
            assert_eq!(key("space").2.as_deref(), Some(" "));
            assert_eq!(key("ctrl-a"), ("a".into(), "KeyA".into(), None));
            assert_eq!(key("f5"), ("F5".into(), "F5".into(), None));
        }
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bounds = window.viewport_size();
        self.viewport = (
            f32::from(bounds.width).clamp(64., 4096.) as u32,
            (f32::from(bounds.height) - TOOLBAR - STATUS_LINE).clamp(1., 4096.) as u32,
        );
        self.request_frame(cx);
        self.hung = self.failed_epoch != Some(self.epoch) && self.page_hung();
        for image in self.retired.drain(..) {
            let _ = window.drop_image(image);
        }
        if let Page::Static(page) = &self.page
            && page.loading_resources
            && self.failed_epoch != Some(self.epoch)
        {
            window.request_animation_frame();
        }
        let title = if self.title.is_empty() {
            "Aero".to_owned()
        } else {
            format!("{} — Aero", self.title)
        };
        window.set_window_title(&title);
        if self.address.is_some() && !self.address_focus.is_focused(window) {
            self.address = None;
        }
        let surface = self.web_surface(cx);
        let address = self.address_bar(window, cx);
        div()
            .size_full()
            .capture_key_down(cx.listener(Self::shortcut))
            .flex()
            .flex_col()
            .bg(rgb(0xeff2f5))
            .text_color(rgb(0x202934))
            .child(
                div()
                    .h(px(TOOLBAR))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .child(
                        div()
                            .id("back")
                            .cursor_pointer()
                            .child("←")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.traverse(false);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("forward")
                            .cursor_pointer()
                            .child("→")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.traverse(true);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("reload")
                            .cursor_pointer()
                            .child("↻")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reload();
                                cx.notify();
                            })),
                    )
                    .child(div().font_weight(gpui::FontWeight::BOLD).child("Aero"))
                    .child(address),
            )
            .child(surface)
            .child(
                div()
                    .h(px(STATUS_LINE))
                    .flex_none()
                    .px_3()
                    .text_xs()
                    .flex()
                    .items_center()
                    .child(self.status.clone()),
            )
    }
}

/// A local document argument: a path, a path followed by `?query` or
/// `#fragment`, or a `file:` URL. Returns the file and the URL suffix.
fn local_document(text: &str) -> Result<(PathBuf, String)> {
    if let Ok(url) = url::Url::parse(text)
        && url.scheme() == "file"
    {
        let path = url
            .to_file_path()
            .map_err(|_| anyhow::anyhow!("invalid file URL {text}"))?;
        return Ok((path, url[url::Position::AfterPath..].to_owned()));
    }
    if !std::path::Path::new(text).is_file()
        && let Some(split) = text.find(['?', '#'])
        && std::path::Path::new(&text[..split]).is_file()
    {
        return Ok((text[..split].into(), text[split..].to_owned()));
    }
    Ok((text.into(), String::new()))
}

/// Opens the browser window. `benchmark` runs scripted pages with the
/// benchmark resource limits (local workloads such as Speedometer).
pub fn open(input: PathBuf, scripts: bool, benchmark: bool) -> Result<()> {
    anyhow::ensure!(
        !scripts || cfg!(feature = "script"),
        "rebuild with --features 'desktop script' to enable scripting"
    );
    let executable = std::env::current_exe()?.canonicalize()?;
    let text = input.to_string_lossy().into_owned();
    let (location, root) = if aero::net::is_network_url(&text) {
        (Location::Web(text), std::env::current_dir()?)
    } else {
        let (path, suffix) = local_document(&text)?;
        let path = path
            .canonicalize()
            .map_err(|error| anyhow::anyhow!("open {}: {error}", path.display()))?;
        let root = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("document has no parent"))?
            .to_path_buf();
        (Location::File(path, suffix), root)
    };
    let fetcher = Arc::new(aero::net::Fetcher::with_cookies(Arc::new(
        aero::profile::cookie_jar(),
    )));
    let storage = aero::profile::web_storage();
    let navigation = aero::navigation::NavigationLoader::http(Arc::clone(&fetcher));
    let document = navigation.navigate(
        1,
        match &location {
            Location::Web(url) => Some(url.as_str()),
            Location::File(..) => None,
        },
    )?;
    let resource_pool = aero::resources::ThreadedResourcePool::new();
    // The live driver wakes the window when it has a frame or an event; one
    // pending wake is enough.
    let (wake, woken) = async_channel::bounded::<()>(1);
    let page = if scripts {
        #[cfg(feature = "script")]
        {
            Page::Live(LiveShell {
                page: aero::live::LivePage::spawn(
                    executable.clone(),
                    aero::live::LiveOptions { benchmark },
                    resource_pool.clone(),
                    Arc::new(move || {
                        let _ = wake.try_send(());
                    }),
                ),
                opened: None,
                size: None,
            })
        }
        #[cfg(not(feature = "script"))]
        unreachable!("checked above")
    } else {
        drop(wake);
        let _ = benchmark;
        Page::Static(StaticPage {
            renderer: Arc::new(Mutex::new(None)),
            resource_pool,
            clock: std::time::Instant::now(),
            scroll: 0.,
            requested: None,
            pending: false,
            loading_resources: false,
            list: None,
            presented_scroll: 0.,
            content_height: 0.,
        })
    };
    let mut page = Some(page);
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1000.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                let browser = cx.new(|cx| {
                    cx.spawn(async move |this, cx| {
                        // Events (navigations, failures) are acted on here,
                        // not only when the window next paints: a covered or
                        // hidden window gets no frames, and its page would
                        // never follow a link.
                        while woken.recv().await.is_ok() {
                            let driven = this.update(cx, |this: &mut Browser, cx| {
                                let epoch = this.epoch;
                                this.drive_live(cx);
                                // A navigation opens its document right away.
                                if this.epoch != epoch {
                                    this.drive_live(cx);
                                }
                                cx.notify();
                            });
                            if driven.is_err() {
                                break;
                            }
                        }
                    })
                    .detach();
                    // A page stuck in a script sends no frames: check twice a
                    // second whether to offer stopping it.
                    cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(500))
                                .await;
                            let alive = this.update(cx, |this: &mut Browser, cx| {
                                let hung =
                                    this.failed_epoch != Some(this.epoch) && this.page_hung();
                                if hung != this.hung {
                                    cx.notify();
                                }
                            });
                            if alive.is_err() {
                                break;
                            }
                        }
                    })
                    .detach();
                    Browser {
                        executable,
                        root,
                        location,
                        history: Vec::new(),
                        forward: Vec::new(),
                        fetcher,
                        storage,
                        navigation,
                        document,
                        epoch: 1,
                        viewport: (1000, 680),
                        failed_epoch: None,
                        failure: None,
                        hung: false,
                        image: None,
                        retired: Vec::new(),
                        status: "Loading…".into(),
                        title: String::new(),
                        page_url: None,
                        presented: (0., 0.),
                        focus: cx.focus_handle(),
                        address_focus: cx.focus_handle(),
                        address: None,
                        page: page.take().expect("one window"),
                    }
                });
                let focus = browser.read(cx).focus.clone();
                window.focus(&focus);
                browser
            },
        )
        .expect("open Aero window");
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                // Not from inside the close: on X11 GPUI calls this while it
                // holds its client state, which quit borrows again (a panic
                // on every window close).
                cx.defer(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
    Ok(())
}
