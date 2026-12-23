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
mod bookmarks;
mod downloads;
mod history;
mod instance;
mod session;
#[cfg(feature = "script")]
mod uploads;

const TAB_STRIP: f32 = 34.;
const TOOLBAR: f32 = 44.;
/// Where the web surface starts in the window.
const PAGE_TOP: f32 = TAB_STRIP + TOOLBAR;

/// The document of a new tab.
const BLANK_PAGE: &str = "<!doctype html><title>New Tab</title>";

/// What a browser tab shows.
#[derive(Clone, Debug, PartialEq)]
enum Location {
    /// A local file (and the query and fragment of its URL, e.g.
    /// `?suites=…`); it and its links stay inside `Browser::root`.
    File(PathBuf, String),
    /// An `http(s):` URL, fetched in this process (`aero::net`).
    Web(String),
    /// A new tab's empty page (about:blank).
    Blank,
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
            Location::Blank => "about:blank".into(),
        }
    }
}

/// The URL a web location shows: a form submission (an encoded
/// `net::HttpRequest`) shows the URL it was sent to.
fn web_url(location: &str) -> String {
    aero::net::HttpRequest::decode(location)
        .map_or_else(|| location.to_owned(), |request| request.url)
}

/// One page of the window: its session history and its renderer.
struct Tab {
    /// Identifies the tab across reorders and closes (element ids, frames
    /// that arrive after the tab moved).
    id: u64,
    executable: PathBuf,
    root: PathBuf,
    location: Location,
    history: Vec<HistoryEntry>,
    /// Locations gone back from, most recent last.
    forward: Vec<HistoryEntry>,
    /// Scroll offset to restore once a Back/Forward/Reload navigation paints.
    pending_scroll: Option<f32>,
    fetcher: Arc<aero::net::Fetcher>,
    /// localStorage and sessionStorage of every origin (profile.rs).
    storage: Arc<aero::storage::WebStorage>,
    /// Where the page's modal dialogs go to be shown.
    dialogs: async_channel::Sender<PendingDialog>,
    navigation: aero::navigation::NavigationLoader,
    document: Option<aero::navigation::DocumentLoad>,
    epoch: u64,
    /// The web surface's size (CSS px: its window size divided by `zoom`).
    viewport: (u32, u32),
    /// The web surface's size in window pixels.
    surface: (u32, u32),
    /// Page zoom (CSS px are `zoom` window pixels), and window pixels per
    /// screen pixel.
    zoom: f32,
    screen_scale: f32,
    failed_epoch: Option<u64>,
    /// Why the current document failed (shown in place of the page).
    failure: Option<String>,
    /// Whether the "not responding" banner is shown.
    hung: bool,
    image: Option<Arc<RenderImage>>,
    /// Logical size (window pixels) of `image`, so resizing never stretches a
    /// stale frame before the newly laid-out frame arrives.
    image_size: (f32, f32),
    /// Edge background color (0xRRGGBB) sampled from `image` to pad newly
    /// exposed area while growing the window without flashing white on dark pages.
    image_bg: u32,
    /// Whether `image` was part of a rendered window frame (so GPUI may
    /// hold a texture of it).
    image_shown: bool,
    /// Replaced frames whose GPU textures are released at the next render.
    retired: Vec<Arc<RenderImage>>,
    /// A message about the page (loading, a refused navigation).
    status: String,
    /// Paint statistics of the last frame (shown with `AERO_SHOW_TIMINGS`).
    metrics: String,
    title: String,
    /// The live document's URL as the page last reported it (history
    /// pushState / replaceState and fragment changes keep the document).
    page_url: Option<String>,
    /// Scroll offset and document height of the presented frame.
    presented: (f32, f32),
    /// The URL and title last recorded in the history.
    recorded: Option<(String, String)>,
    /// The document shown before the navigation in progress, to return to
    /// when the navigation turns out to be a download.
    shown: Option<Shown>,
    /// A message shown for a while over the page (a finished download).
    notice: Option<(String, std::time::Instant)>,
    /// A restored tab not loaded yet: it loads `location` when first shown.
    deferred: bool,
    /// The `<select>` list the page opened, and how many it opened.
    #[cfg(feature = "script")]
    select_popup: Option<aero::script::process::SelectPopup>,
    popups: u64,
    /// The context menu of the page's last right click.
    #[cfg(feature = "script")]
    context_menu: Option<aero::script::process::ContextMenu>,
    page: Page,
}

/// One back/forward session history entry with its saved scroll position.
#[derive(Clone)]
struct HistoryEntry {
    location: Location,
    scroll_y: f32,
}

/// What a tab showed before a navigation.
struct Shown {
    location: Location,
    epoch: u64,
    document: Option<aero::navigation::DocumentLoad>,
    page_url: Option<String>,
    /// Whether the navigation added a history entry.
    remembered: bool,
}

/// How long a notice stays over the page.
const NOTICE: std::time::Duration = std::time::Duration::from_secs(8);

/// A dialog a page opened, waiting for the user's answer.
struct PendingDialog {
    /// Set by the window when it receives the dialog.
    id: u64,
    tab: u64,
    /// The navigation whose page opened it.
    epoch: u64,
    dialog: aero::dialog::Dialog,
    reply: std::sync::mpsc::Sender<aero::dialog::Answer>,
}

/// An entry of the page context menu.
#[derive(Clone)]
enum MenuAction {
    OpenInNewTab(String),
    CopyText(String),
    Search(String),
    Paste,
    Back,
    Forward,
    Reload,
    ToggleBookmark,
}

/// Saved state of a closed tab so Ctrl+Shift+T restores its history, scroll
/// position, and strip position.
struct ClosedTab {
    location: Location,
    root: PathBuf,
    history: Vec<HistoryEntry>,
    forward: Vec<HistoryEntry>,
    scroll_y: f32,
    index: usize,
}

/// Actions offered when right-clicking a tab in the tab strip.
#[derive(Clone)]
enum TabMenuAction {
    Reload(u64),
    Duplicate(u64),
    Close(u64),
    CloseOthers(u64),
    CloseRight(u64),
    ReopenClosed,
}

/// What a tab asks of the window.
enum TabRequest {
    /// Put text the user copied on the clipboard.
    Copy(String),
    /// Open a new tab for a URL the page opened.
    Open { url: String, background: bool },
    /// A navigation saved a file; `blank`: the tab has nothing to show.
    /// Save a navigation's response (`body` is None when it was taken
    /// already); `blank`: the tab was opened only for it.
    Download {
        name: String,
        size: Option<u64>,
        body: Option<Box<dyn std::io::Read + Send>>,
        blank: bool,
    },
    /// Start a download requested via `<a download>`.
    #[cfg(feature = "script")]
    DownloadUrl { url: String, filename: String },
    /// A file input of the page shown at `epoch` asks for files.
    #[cfg(feature = "script")]
    PickFiles {
        epoch: u64,
        picker: aero::script::process::FilePicker,
    },
}

/// What every new tab shares: the network, storage and renderer settings.
struct TabFactory {
    executable: PathBuf,
    fetcher: Arc<aero::net::Fetcher>,
    storage: Arc<aero::storage::WebStorage>,
    resource_pool: aero::resources::ThreadedResourcePool,
    dialogs: async_channel::Sender<PendingDialog>,
    scripts: bool,
    benchmark: bool,
    /// Wakes the window when a live page has a frame or an event.
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl TabFactory {
    fn page(&self) -> Page {
        if self.scripts {
            #[cfg(feature = "script")]
            {
                let wake = Arc::clone(&self.wake);
                return Page::Live(LiveShell {
                    page: aero::live::LivePage::spawn(
                        self.executable.clone(),
                        aero::live::LiveOptions {
                            benchmark: self.benchmark,
                            bgra: true,
                        },
                        self.resource_pool.clone(),
                        Arc::new(move || wake()),
                    ),
                    opened: None,
                    size: None,
                    scale: 1.,
                    visible: true,
                });
            }
        }
        Page::Static(StaticPage {
            renderer: Arc::new(Mutex::new(None)),
            resource_pool: self.resource_pool.clone(),
            clock: std::time::Instant::now(),
            scroll: 0.,
            requested: None,
            pending: false,
            loading_resources: false,
            list: None,
            presented_scroll: 0.,
            content_height: 0.,
        })
    }

    /// A tab showing `location` (not navigated yet: epoch 0).
    fn tab(&self, id: u64, location: Location, root: PathBuf, viewport: (u32, u32)) -> Tab {
        Tab {
            id,
            executable: self.executable.clone(),
            root,
            location,
            history: Vec::new(),
            forward: Vec::new(),
            pending_scroll: None,
            fetcher: Arc::clone(&self.fetcher),
            storage: Arc::clone(&self.storage),
            dialogs: self.dialogs.clone(),
            navigation: aero::navigation::NavigationLoader::http_with_wake(
                Arc::clone(&self.fetcher),
                Arc::clone(&self.wake),
            ),
            document: None,
            epoch: 0,
            viewport,
            surface: viewport,
            zoom: 1.,
            screen_scale: 1.,
            failed_epoch: None,
            failure: None,
            hung: false,
            image: None,
            image_size: (viewport.0 as f32, viewport.1 as f32),
            image_bg: 0xffffff,
            image_shown: false,
            retired: Vec::new(),
            status: String::new(),
            metrics: String::new(),
            title: String::new(),
            page_url: None,
            presented: (0., 0.),
            recorded: None,
            shown: None,
            notice: None,
            deferred: false,
            #[cfg(feature = "script")]
            select_popup: None,
            popups: 0,
            #[cfg(feature = "script")]
            context_menu: None,
            page: self.page(),
        }
    }
}

/// The window: a tab strip, the toolbar of the shown tab, its page and a
/// status line.
struct Browser {
    tabs: Vec<Tab>,
    /// The shown tab.
    active: usize,
    /// Closed tabs, most recent last (Ctrl+Shift+T).
    closed: Vec<ClosedTab>,
    next_id: u64,
    factory: TabFactory,
    /// Images of closed tabs, released at the next render.
    retired: Vec<Arc<RenderImage>>,
    /// Keyboard focus of the web surface.
    focus: FocusHandle,
    address_focus: FocusHandle,
    /// The address being typed, while the address bar has focus.
    address: Option<address::LineEdit>,
    /// Original typed address text preserved while arrowing through suggestions.
    address_typed: Option<String>,
    /// Dialogs pages opened, oldest first; each tab shows its first.
    dialogs: Vec<PendingDialog>,
    /// The dialog shown last, and a shown prompt's text.
    shown_dialog: Option<u64>,
    dialog_edit: address::LineEdit,
    dialog_focus: FocusHandle,
    /// Checkbox state on the current dialog to suppress further dialogs from this page.
    dialog_suppress_checked: bool,
    /// Number of dialogs shown per `(tab_id, epoch)` (offers suppression from the 2nd onward).
    dialog_counts: std::collections::HashMap<(u64, u64), u32>,
    /// Pages `(tab_id, epoch)` whose dialogs the user chose to suppress.
    suppressed_dialogs: std::collections::HashSet<(u64, u64)>,
    /// Avoids double-calling `drive_tabs` when `woken` just drove before `render()`.
    just_drove: bool,
    /// The shown select list: (tab id, its `popups` count) when it opened,
    /// the highlighted entry, its scroll handle, type-ahead buffer, and focus.
    shown_popup: Option<(u64, u64)>,
    popup_highlight: usize,
    popup_scroll: gpui::ScrollHandle,
    popup_typeahead: (String, std::time::Instant),
    popup_focus: FocusHandle,
    /// Highlighted entry in the page context menu for keyboard navigation.
    menu_highlight: Option<usize>,
    /// Right-click context menu on a tab in the tab strip: (tab_id, window_x).
    tab_menu: Option<(u64, f32)>,
    /// Page zoom of each site (host) zoomed away from 100%.
    zooms: std::collections::HashMap<String, f32>,
    /// The session as last saved.
    saved_session: session::Session,
    /// Last window title passed to `window.set_window_title` (avoids per-frame IPC).
    window_title: String,
    /// Pages visited in this profile (address bar suggestions).
    history: history::History,
    bookmarks: bookmarks::Bookmarks,
    /// History entries (URL, title) matching the typed address, and the one
    /// picked with the arrow keys.
    suggestions: Vec<(String, String)>,
    suggestion: Option<usize>,
    /// The find bar's text, while it is open (Ctrl+F).
    find: Option<address::LineEdit>,
    find_focus: FocusHandle,
    /// Downloads still listed (running, or ended a short while ago).
    downloads: Vec<Arc<downloads::Progress>>,
    /// Active scrollbar thumb drag: pointer offset from top of thumb (window px).
    scrollbar_drag: Option<f32>,
    /// Smooth interpolation state for discrete mouse-wheel notches.
    #[cfg(feature = "script")]
    smooth_scroll: Option<SmoothScroll>,
}

#[cfg(feature = "script")]
struct SmoothScroll {
    tab_id: u64,
    x: f32,
    y: f32,
    remaining_dx: f32,
    remaining_dy: f32,
    modifiers: aero::script::process::Modifiers,
    last: std::time::Instant,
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
    /// The raster scale sent to the driver.
    scale: f32,
    /// Whether this tab was last told it is visible.
    visible: bool,
}
#[cfg(not(feature = "script"))]
enum LiveShell {}

struct FrameUpdate {
    pixels: Option<(protocol::Frame, Arc<RenderImage>)>,
    loading_resources: bool,
}

impl Tab {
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
                Location::File(..) | Location::Blank => None,
            },
        )?;
        let remembered = remember && self.location != Location::Blank;
        self.shown = (self.epoch > 0 && self.location != Location::Blank).then(|| Shown {
            location: self.location.clone(),
            epoch: self.epoch,
            document: self.document.clone(),
            page_url: self.page_url.clone(),
            remembered,
        });
        if remembered {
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
            self.history.push(HistoryEntry {
                location: entry,
                scroll_y: self.presented.0,
            });
            self.forward.clear();
        }
        self.pending_scroll = None;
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
        // The shown page stays until the new one paints.
        self.presented = (0., 0.);
        self.status = "Loading…".into();
        Ok(())
    }

    /// Whether a web navigation is still waiting for its response (the
    /// shown page stays until then: the response may be a download).
    fn awaiting_response(&self) -> bool {
        matches!(self.location, Location::Web(_))
            && self
                .document
                .as_ref()
                .is_some_and(|load| load.epoch() == self.epoch && matches!(load.poll(), Ok(None)))
    }

    /// The navigation's response when it is a file to save: saves it and
    /// goes back to the page shown before.
    fn take_download(&mut self) -> Option<TabRequest> {
        let load = self.document.as_ref()?;
        let document = load.poll().ok().flatten()?;
        let download = document.download.as_ref()?;
        let body = download.take_body();
        let (name, size) = (download.file_name.clone(), download.size);
        let blank = !self.restore_shown();
        Some(TabRequest::Download {
            name,
            size,
            body,
            blank,
        })
    }

    /// Goes back to the page shown before the navigation in progress (a
    /// download, or the user stopped it); false when there was none.
    fn restore_shown(&mut self) -> bool {
        self.status.clear();
        let Some(shown) = self.shown.take() else {
            self.location = Location::Blank;
            self.document = None;
            return false;
        };
        if shown.remembered {
            self.history.pop();
        }
        if matches!(self.page, Page::Static(_)) {
            // Static pages render per navigation: load the page again.
            let _ = self.navigate(shown.location, false);
        } else {
            self.location = shown.location;
            self.epoch = shown.epoch;
            self.document = shown.document;
            self.page_url = shown.page_url;
        }
        self.status.clear();
        true
    }

    /// Stops a navigation waiting for its response or an in-progress live load.
    fn stop(&mut self) -> bool {
        if self.awaiting_response() {
            self.restore_shown();
            return true;
        }
        if self.load_progress().is_some() {
            #[cfg(feature = "script")]
            if let Page::Live(live) = &self.page {
                live.page.stop();
            }
            self.status.clear();
            return true;
        }
        false
    }

    /// How far the shown page has loaded (None: loaded): waiting for the
    /// response, for the first frame, or for the rest of its resources.
    fn load_progress(&self) -> Option<f32> {
        if self.failed_epoch == Some(self.epoch) || self.location == Location::Blank {
            return None;
        }
        if self.awaiting_response() {
            return Some(0.2);
        }
        if self.status == "Loading…" {
            return Some(0.5);
        }
        let resources = match &self.page {
            Page::Static(page) => page.loading_resources,
            #[cfg(feature = "script")]
            Page::Live(live) => live.page.is_loading(),
            #[cfg(not(feature = "script"))]
            Page::Live(never) => match *never {},
        };
        resources.then_some(0.8)
    }

    /// The URL the address bar shows: the document's after redirects once
    /// it has loaded, else the location being loaded.
    fn shown_url(&self) -> String {
        match &self.location {
            Location::Web(_) => self
                .document_url()
                .map_or_else(|| self.location.label(), String::from),
            Location::File(..) => self.location.label(),
            Location::Blank => String::new(),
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
            Location::Blank => url::Url::parse("about:blank").ok(),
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
        let Some(entry) = stack.last().cloned() else {
            return;
        };
        let current = HistoryEntry {
            location: self.location.clone(),
            scroll_y: self.presented.0,
        };
        if let Err(error) = self.navigate(entry.location, false) {
            self.status = format!("Navigation failed: {error:#}");
            return;
        }
        if entry.scroll_y > 0. {
            self.pending_scroll = Some(entry.scroll_y);
            if let Page::Static(page) = &mut self.page {
                page.scroll = entry.scroll_y;
            }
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
            Page::Live(_) => self.presented.0,
        };
        // The page's current URL (after pushState), not the one it loaded.
        let location = match (&self.location, &self.page_url) {
            (Location::Web(_), Some(url)) => Location::Web(url.clone()),
            (location, _) => location.clone(),
        };
        match self.navigate(location, false) {
            Ok(()) => {
                if scroll > 0. {
                    self.pending_scroll = Some(scroll);
                }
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
        let (location, root) = match address::parse_or_search(text) {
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

    /// Replaces the shown frame. One never rendered has no GPU texture and
    /// goes at once: a window that is not drawing (covered, minimized) still
    /// takes every frame of its page, which must not pile up until it draws.
    fn retire_image(&mut self) {
        if let Some(image) = self.image.take()
            && std::mem::take(&mut self.image_shown)
        {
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
            Location::Blank => None,
            Location::Web(url) => Some(
                document
                    .as_ref()
                    .and_then(|load| load.poll().ok().flatten())
                    .map_or_else(|| web_url(url), |document| document.url.clone()),
            ),
        };
        let dialogs = self.dialogs.clone();
        let (tab, epoch) = (self.id, self.epoch);
        Arc::new(move |url| {
            if let Some(dialog) = aero::dialog::Dialog::decode(url) {
                // The page waits here (on its driver's thread) until the
                // user answers; a closed tab or window answers Cancel.
                let (reply, answer) = std::sync::mpsc::channel();
                dialogs
                    .send_blocking(PendingDialog {
                        id: 0,
                        tab,
                        epoch,
                        dialog,
                        reply,
                    })
                    .ok()?;
                return serde_json::to_vec(&answer.recv().ok()?).ok();
            }
            let page = page();
            if let Some(access) = aero::storage::StorageAccess::decode(url) {
                return storage.access(&access, page.as_deref());
            }
            match page {
                Some(page) if aero::net::is_network_url(&page) => aero::net::is_network_url(url)
                    .then(|| fetcher.fetch_resource_from(url, Some(&page)))
                    .flatten(),
                Some(_) => aero::subresource::fetch_local(&root, url),
                None => None,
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
            Location::Blank => Ok((BLANK_PAGE.as_bytes().to_vec(), Some("about:blank".into()))),
            Location::Web(_) => {
                let load = document
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("missing document load"))?;
                anyhow::ensure!(load.epoch() == epoch, "stale document load");
                let document = load.wait()?;
                Ok((document.full_html()?, Some(document.url.clone())))
            }
        }
    }

    /// Opens the current document in the live driver, sends viewport
    /// changes, and presents its newest frame and events.
    /// `present`: whether to take the newest frame (the shown tab); a
    /// background tab's newest frame waits until it is shown.
    #[cfg(feature = "script")]
    fn drive_live(&mut self, present: bool) -> Vec<TabRequest> {
        let mut requests = Vec::new();
        let opened = match &self.page {
            Page::Live(live) => live.opened,
            Page::Static(_) => return requests,
        };
        if opened != Some(self.epoch) && self.failed_epoch != Some(self.epoch) {
            if self.awaiting_response() {
                return requests;
            }
            if let Some(download) = self.take_download() {
                requests.push(download);
                return requests;
            }
        }
        let Page::Live(live) = &mut self.page else {
            return requests;
        };
        if live.visible != present {
            live.visible = present;
            live.page.set_visible(present);
        }
        if live.opened != Some(self.epoch) {
            if self.failed_epoch == Some(self.epoch) {
                return requests;
            }
            live.opened = Some(self.epoch);
            live.size = Some(self.viewport);
            let epoch = self.epoch;
            let location = self.location.clone();
            let document = self.document.clone();
            let source: aero::live::StreamingDocumentSource = Box::new(move || match &location {
                Location::File(path, suffix) => Ok(aero::live::DocumentInput::Complete {
                    html: super::read_html(path)?,
                    url: file_document_url(path, suffix),
                }),
                Location::Blank => Ok(aero::live::DocumentInput::Complete {
                    html: BLANK_PAGE.as_bytes().to_vec(),
                    url: Some("about:blank".into()),
                }),
                Location::Web(_) => {
                    let load = document
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("missing document load"))?;
                    anyhow::ensure!(load.epoch() == epoch, "stale document load");
                    let document = load.wait()?;
                    if let Some(rx) = document.stream.as_ref().and_then(|s| s.take_receiver()) {
                        Ok(aero::live::DocumentInput::Stream {
                            url: Some(document.url.clone()),
                            rx,
                        })
                    } else {
                        Ok(aero::live::DocumentInput::Complete {
                            html: document.full_html()?,
                            url: Some(document.url.clone()),
                        })
                    }
                }
            });
            let fetch = self.subresource_fetch();
            let Page::Live(live) = &mut self.page else {
                unreachable!()
            };
            live.page
                .open_streaming(self.epoch, source, fetch, self.viewport);
        } else if present && live.size != Some(self.viewport) {
            live.size = Some(self.viewport);
            live.page.resize(self.viewport.0, self.viewport.1);
        }
        let Page::Live(live) = &mut self.page else {
            unreachable!()
        };
        let scale = self.zoom * self.screen_scale;
        if present && live.scale != scale {
            live.scale = scale;
            live.page.set_scale(scale);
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
                aero::live::LiveEvent::Copy { text } => requests.push(TabRequest::Copy(text)),
                aero::live::LiveEvent::ContextMenu { epoch, menu } if epoch == self.epoch => {
                    self.context_menu = Some(menu);
                    self.popups += 1;
                }
                aero::live::LiveEvent::FilePicker { epoch, picker } if epoch == self.epoch => {
                    requests.push(TabRequest::PickFiles { epoch, picker })
                }
                aero::live::LiveEvent::SelectPopup { epoch, popup } if epoch == self.epoch => {
                    self.select_popup = Some(popup);
                    self.popups += 1;
                }
                aero::live::LiveEvent::OpenTab { url, background } => {
                    requests.push(TabRequest::Open { url, background })
                }
                aero::live::LiveEvent::Download { url, filename } => {
                    requests.push(TabRequest::DownloadUrl { url, filename })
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
        if present
            && let Some(frame) = live.page.take_frame()
            && frame.epoch == self.epoch
        {
            let loading = live.page.is_loading();
            let bg = frame
                .pixels
                .chunks_exact(4)
                .next_back()
                .map_or(0xffffff, |px| {
                    ((px[2] as u32) << 16) | ((px[1] as u32) << 8) | (px[0] as u32)
                });
            let logical_w = frame.width as f32 / self.screen_scale.max(0.25);
            let logical_h = frame.height as f32 / self.screen_scale.max(0.25);
            if let Some(buffer) =
                image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels)
            {
                static LIVE_TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *LIVE_TRACE
                    .get_or_init(|| std::env::var_os("AERO_LIVE_TRACE").is_some_and(|v| v == "1"))
                {
                    static PRESENTED: std::sync::OnceLock<
                        std::sync::Mutex<(std::time::Instant, u32)>,
                    > = std::sync::OnceLock::new();
                    let counter = PRESENTED
                        .get_or_init(|| std::sync::Mutex::new((std::time::Instant::now(), 0)));
                    if let Ok(mut guard) = counter.lock() {
                        guard.1 += 1;
                        if guard.0.elapsed() >= std::time::Duration::from_secs(1) {
                            eprintln!("live gpui presented={}/s", guard.1);
                            *guard = (std::time::Instant::now(), 0);
                        }
                    }
                }
                self.retire_image();
                self.image = Some(Arc::new(RenderImage::new(smallvec::smallvec![
                    image::Frame::new(buffer)
                ])));
                self.image_size = (logical_w, logical_h);
                self.image_bg = bg;
                self.presented = (frame.scroll_y, frame.content_height);
                if let Some(target) = self.pending_scroll {
                    let max_scroll = (frame.content_height - self.viewport.1 as f32).max(0.);
                    if max_scroll >= target || (!loading && max_scroll > 0.) {
                        self.pending_scroll = None;
                        self.scroll_to(target.min(max_scroll));
                    }
                }
                self.status.clear();
                self.metrics = format!(
                    "{} paint items · layout {:.1} ms · raster {:.1} ms",
                    frame.display_items,
                    frame.layout_us as f64 / 1000.,
                    frame.raster_us as f64 / 1000.
                );
            }
        }
        if let Some(url) = navigate {
            self.follow_link(url);
        }
        requests
    }

    #[cfg(not(feature = "script"))]
    fn drive_live(&mut self, _: bool) -> Vec<TabRequest> {
        Vec::new()
    }

    /// Sends user input to a live page.
    #[cfg(feature = "script")]
    fn live_input(&self, event: aero::script::process::InputEvent) {
        if let Page::Live(live) = &self.page {
            live.page.input(self.epoch, event);
        }
    }

    /// Asks for a frame of a static page, or drives a live one.
    fn request_frame(&mut self, present: bool, cx: &mut Context<Browser>) -> Vec<TabRequest> {
        if self.deferred {
            return Vec::new();
        }
        if !matches!(self.page, Page::Static(_)) {
            return self.drive_live(present);
        }
        if self.awaiting_response() {
            return Vec::new();
        }
        if let Some(download) = self.take_download() {
            return vec![download];
        }
        let Page::Static(page) = &mut self.page else {
            return Vec::new();
        };
        if self.failed_epoch == Some(self.epoch) || !present {
            return Vec::new();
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
            return Vec::new();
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
        let id = self.id;
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |browser: &mut Browser, cx| {
                let Some(this) = browser.tabs.iter_mut().find(|tab| tab.id == id) else {
                    return;
                };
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
                            this.status.clear();
                            this.metrics = format!(
                                "{} nodes · {} paint items",
                                frame.timings.nodes, frame.timings.display_items
                            );
                            page.content_height = frame.display_list.content_height;
                            page.list = Some(frame.display_list);
                            page.presented_scroll = scroll;
                            this.presented = (scroll, page.content_height);
                            this.retire_image();
                            this.image = Some(image);
                            this.image_size = (key.1 as f32, key.2 as f32);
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
        Vec::new()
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

    /// Scrollbar geometry: `(shown_height, thumb_height, thumb_top, max_scroll)`.
    fn scrollbar_metrics(&self) -> Option<(f32, f32, f32, f32)> {
        let (scroll, content) = self.presented;
        let height = self.viewport.1 as f32;
        if content <= height + 1. {
            return None;
        }
        let max_scroll = content - height;
        let shown = self.surface.1 as f32;
        let thumb = (shown * height / content).max(24.).min(shown);
        let top = (scroll / max_scroll).clamp(0., 1.) * (shown - thumb);
        Some((shown, thumb, top, max_scroll))
    }

    fn scroll_to(&mut self, y: f32) {
        let max_scroll = (self.presented.1 - self.viewport.1 as f32).max(0.);
        let y = y.clamp(0., max_scroll);
        match &mut self.page {
            Page::Static(page) => page.scroll = y,
            #[cfg(feature = "script")]
            Page::Live(live) => {
                live.page.input(
                    self.epoch,
                    aero::script::process::InputEvent::ScrollTo { y },
                );
            }
            #[cfg(not(feature = "script"))]
            Page::Live(never) => match *never {},
        }
    }

    /// The URL of the link under the pointer (absolute), if any.
    fn hovered_link(&self) -> Option<String> {
        #[cfg(feature = "script")]
        if let Page::Live(live) = &self.page {
            let href = live.page.link();
            if href.is_empty() {
                return None;
            }
            return Some(
                self.document_url()
                    .and_then(|base| base.join(href.trim()).ok())
                    .map_or(href, String::from),
            );
        }
        None
    }

    /// The bubble at the bottom left of the page: the link under the
    /// pointer, else a message about the page.
    fn status_bubble(&self) -> Option<gpui::Div> {
        let notice = self
            .notice
            .as_ref()
            .filter(|(_, since)| since.elapsed() < NOTICE)
            .map(|(text, _)| text.clone());
        let text = self
            .hovered_link()
            .or(notice)
            .or_else(|| (!self.status.is_empty()).then(|| self.status.clone()))
            .or_else(|| {
                static SHOW_TIMINGS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                (*SHOW_TIMINGS.get_or_init(|| std::env::var_os("AERO_SHOW_TIMINGS").is_some()))
                    .then(|| self.metrics.clone())
            })
            .filter(|text| !text.is_empty())?;
        Some(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .max_w(px(self.surface.0 as f32 * 0.6))
                .px_2()
                .py(px(3.))
                .bg(rgb(0xf3f5f7))
                .border_t_1()
                .border_r_1()
                .border_color(rgb(0xd5dbe3))
                .rounded_tr(px(4.))
                .text_xs()
                .text_color(rgb(0x202934))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(text),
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
}

impl Browser {
    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// Adds a tab for `location` after the shown one; `root` (for local
    /// files) defaults to the shown tab's.
    fn add_tab(&mut self, location: Location, root: Option<PathBuf>, select: bool) {
        let (root, viewport) = match self.tabs.get(self.active) {
            Some(tab) => (root.unwrap_or_else(|| tab.root.clone()), tab.viewport),
            None => (root.unwrap_or_default(), (1000, 680)),
        };
        self.next_id += 1;
        let mut tab = self
            .factory
            .tab(self.next_id, Location::Blank, root, viewport);
        if let Err(error) = tab.navigate(location, false) {
            tab.status = format!("Navigation refused: {error:#}");
        }
        self.insert_tab(tab, select);
    }

    /// Loads the shown tab if it was restored without loading.
    fn load_deferred(&mut self) {
        let tab = self.tab_mut();
        if std::mem::take(&mut tab.deferred) {
            let location = std::mem::replace(&mut tab.location, Location::Blank);
            if let Err(error) = tab.navigate(location, false) {
                tab.status = format!("Navigation refused: {error:#}");
            }
        }
    }

    /// The open web tabs, as saved for the next start.
    fn session(&self) -> session::Session {
        let mut saved = session::Session::default();
        for (index, tab) in self.tabs.iter().enumerate() {
            if !matches!(tab.location, Location::Web(_)) {
                continue;
            }
            if index <= self.active {
                saved.active = saved.tabs.len();
            }
            saved.tabs.push(if tab.deferred {
                tab.location.label()
            } else {
                tab.shown_url()
            });
        }
        saved
    }

    /// Opens an address another `aero` invocation handed over: in a new
    /// tab (a new blank one when it is empty).
    fn open_handed(&mut self, address: &str, window: &mut Window) {
        let directory = std::env::current_dir().unwrap_or_default();
        let start = (!address.is_empty())
            .then(|| start_location(address, &directory))
            .transpose();
        match start {
            Ok(Some((location, root))) => self.add_tab(location, Some(root), true),
            Ok(None) => {
                self.add_tab(Location::Blank, None, true);
                self.edit_address(window);
            }
            Err(error) => eprintln!("aero: cannot open {address}: {error:#}"),
        }
    }

    /// Adds a tab at the end that loads `location` when first shown.
    fn add_deferred_tab(&mut self, location: Location, root: PathBuf) {
        self.next_id += 1;
        let viewport = self.tabs.first().map_or((1000, 680), |tab| tab.viewport);
        let mut tab = self.factory.tab(self.next_id, location, root, viewport);
        tab.deferred = true;
        self.tabs.push(tab);
    }

    fn insert_tab(&mut self, tab: Tab, select: bool) {
        let at = if self.tabs.is_empty() {
            0
        } else {
            self.active + 1
        };
        self.tabs.insert(at, tab);
        if select {
            self.active = at;
            self.address = None;
        }
    }

    /// Opens a link the page in tab `from` opened, resolved like a link
    /// of that tab's document.
    fn open_link_in_tab(&mut self, from: usize, url: String, background: bool) {
        let Some(opener) = self.tabs.get(from) else {
            return;
        };
        self.next_id += 1;
        let mut tab = self.factory.tab(
            self.next_id,
            opener.location.clone(),
            opener.root.clone(),
            opener.viewport,
        );
        tab.page_url.clone_from(&opener.page_url);
        tab.document.clone_from(&opener.document);
        tab.follow_link(url);
        if tab.epoch == 0 {
            // The link could not be followed (its scheme, a local file).
            let status = std::mem::take(&mut tab.status);
            self.tabs[from].status = status;
            return;
        }
        tab.history.clear();
        let at = from + 1;
        self.tabs.insert(at, tab);
        if !background {
            self.active = at;
            self.address = None;
        } else if at <= self.active {
            self.active += 1;
        }
    }

    fn select_tab(&mut self, index: usize, window: &mut Window) {
        if index < self.tabs.len() && index != self.active {
            self.close_find(window);
            self.active = index;
            self.address = None;
            self.load_deferred();
            if self.tab().location == Location::Blank {
                self.edit_address(window);
            } else {
                window.focus(&self.focus);
            }
        }
    }

    /// Closes tab `index`; closing the last one closes the window.
    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            window.remove_window();
            return;
        }
        let closing_active = index == self.active;
        if closing_active {
            self.close_find(window);
        }
        let mut tab = self.tabs.remove(index);
        if tab.location != Location::Blank {
            self.closed.push(ClosedTab {
                location: tab.location.clone(),
                root: tab.root.clone(),
                history: std::mem::take(&mut tab.history),
                forward: std::mem::take(&mut tab.forward),
                scroll_y: tab.presented.0,
                index,
            });
            if self.closed.len() > 32 {
                self.closed.remove(0);
            }
        }
        self.retired.append(&mut tab.retired);
        self.retired.extend(tab.image.take());
        if index < self.active || self.active == self.tabs.len() {
            self.active -= 1;
        }
        if closing_active {
            self.address = None;
            self.address_typed = None;
            self.suggestions.clear();
            self.suggestion = None;
            self.load_deferred();
            if self.tab().location == Location::Blank {
                self.edit_address(window);
            } else {
                window.focus(&self.focus);
            }
        }
        cx.notify();
    }

    fn reopen_tab(&mut self, window: &mut Window) {
        let Some(closed) = self.closed.pop() else {
            return;
        };
        let viewport = self
            .tabs
            .get(self.active)
            .map_or((1000, 680), |t| t.viewport);
        self.next_id += 1;
        let mut tab = self
            .factory
            .tab(self.next_id, Location::Blank, closed.root, viewport);
        tab.history = closed.history;
        tab.forward = closed.forward;
        if closed.scroll_y > 0. {
            tab.pending_scroll = Some(closed.scroll_y);
        }
        if let Err(error) = tab.navigate(closed.location, false) {
            tab.status = format!("Navigation refused: {error:#}");
        }
        let at = closed.index.min(self.tabs.len());
        self.tabs.insert(at, tab);
        self.active = at;
        self.address = None;
        self.address_typed = None;
        window.focus(&self.focus);
    }

    fn duplicate_tab(&mut self, index: usize, window: &mut Window) {
        let Some(src) = self.tabs.get(index) else {
            return;
        };
        let location = src.location.clone();
        let root = src.root.clone();
        let viewport = src.viewport;
        let scroll_y = src.presented.0;
        self.next_id += 1;
        let mut tab = self
            .factory
            .tab(self.next_id, Location::Blank, root, viewport);
        if scroll_y > 0. {
            tab.pending_scroll = Some(scroll_y);
        }
        if let Err(error) = tab.navigate(location, false) {
            tab.status = format!("Navigation refused: {error:#}");
        }
        let at = index + 1;
        self.tabs.insert(at, tab);
        self.active = at;
        self.address = None;
        self.address_typed = None;
        window.focus(&self.focus);
    }

    /// Drives every tab's page (the shown one presents its frames) and acts
    /// on what they ask.
    fn drive_tabs(&mut self, cx: &mut Context<Self>) {
        if self.tab().deferred {
            self.load_deferred();
        }
        let mut requests = Vec::new();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let present = index == self.active;
            let epoch = tab.epoch;
            let mut asked = tab.request_frame(present, cx);
            // A navigation opens its document right away.
            if tab.epoch != epoch {
                asked.extend(tab.request_frame(present, cx));
            }
            requests.extend(asked.into_iter().map(|request| (tab.id, request)));
        }
        self.record_history();
        for (id, request) in requests {
            match request {
                TabRequest::Copy(text) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text))
                }
                TabRequest::Open { url, background } => {
                    if let Some(from) = self.tabs.iter().position(|tab| tab.id == id) {
                        self.open_link_in_tab(from, url, background);
                    }
                }
                TabRequest::Download {
                    name,
                    size,
                    body,
                    blank,
                } => {
                    let index = self.tabs.iter().position(|tab| tab.id == id);
                    // A tab opened only for the download goes away again.
                    if blank
                        && self.tabs.len() > 1
                        && let Some(index) = index
                    {
                        let mut tab = self.tabs.remove(index);
                        self.retired.append(&mut tab.retired);
                        self.retired.extend(tab.image.take());
                        if index < self.active || self.active == self.tabs.len() {
                            self.active -= 1;
                        }
                        if self.tab().deferred {
                            self.load_deferred();
                        }
                    }
                    let Some(body) = body else {
                        continue;
                    };
                    let progress = downloads::start(name, size, body, self.factory.wake.clone());
                    self.downloads.push(progress.clone());
                    // Repaints until it is no longer listed.
                    cx.spawn(async move |this, cx| {
                        while progress.shown() {
                            cx.background_executor()
                                .timer(std::time::Duration::from_secs(1))
                                .await;
                        }
                        let _ = this.update(cx, |this: &mut Browser, cx| {
                            this.downloads.retain(|d| d.shown());
                            cx.notify();
                        });
                    })
                    .detach();
                }
                #[cfg(feature = "script")]
                TabRequest::DownloadUrl { url, filename } => {
                    let progress = downloads::start_url(
                        url,
                        filename,
                        self.factory.fetcher.clone(),
                        self.factory.wake.clone(),
                    );
                    self.downloads.push(progress.clone());
                    cx.spawn(async move |this, cx| {
                        while progress.shown() {
                            cx.background_executor()
                                .timer(std::time::Duration::from_secs(1))
                                .await;
                        }
                        let _ = this.update(cx, |this: &mut Browser, cx| {
                            this.downloads.retain(|d| d.shown());
                            cx.notify();
                        });
                    })
                    .detach();
                }
                #[cfg(feature = "script")]
                TabRequest::PickFiles { epoch, picker } => {
                    let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: picker.multiple,
                        prompt: None,
                    });
                    cx.spawn(async move |this, cx| {
                        let chosen = match paths.await {
                            Ok(Ok(Some(paths))) => Some(paths),
                            Ok(Err(error)) => {
                                eprintln!("aero: file picker: {error:#}");
                                None
                            }
                            _ => None,
                        };
                        let files = match chosen {
                            Some(paths) => {
                                cx.background_executor()
                                    .spawn(async move { uploads::read(&paths) })
                                    .await
                            }
                            None => None,
                        };
                        let _ = this.update(cx, |this: &mut Browser, _| {
                            if let Some(tab) = this.tabs.iter().find(|tab| tab.id == id)
                                && tab.epoch == epoch
                            {
                                tab.live_input(aero::script::process::InputEvent::ChooseFiles {
                                    files,
                                });
                            }
                        });
                    })
                    .detach();
                }
            }
        }
    }

    /// Records the pages tabs show (once painted) and their titles.
    fn record_history(&mut self) {
        for tab in &mut self.tabs {
            let shown = matches!(tab.location, Location::Web(_))
                && tab.failed_epoch != Some(tab.epoch)
                && tab.image.is_some()
                && tab.status.is_empty();
            if !shown {
                continue;
            }
            let url = tab.shown_url();
            match &tab.recorded {
                Some((recorded, title)) if *recorded == url => {
                    if *title != tab.title {
                        self.history.retitle(&url, &tab.title);
                    }
                }
                _ => self.history.visit(&url, &tab.title),
            }
            tab.recorded = Some((url, tab.title.clone()));
        }
    }

    /// Sends user input to the shown tab's live page.
    #[cfg(feature = "script")]
    fn live_input(&self, event: aero::script::process::InputEvent) {
        self.tab().live_input(event);
    }

    /// Advances smooth mouse-wheel scrolling by one animation frame; returns
    /// `true` while more frames are needed.
    #[cfg(feature = "script")]
    fn step_smooth_scroll(&mut self) -> bool {
        let active_id = self.tab().id;
        let Some(mut state) = self.smooth_scroll.take() else {
            return false;
        };
        if state.tab_id != active_id {
            return false;
        }
        let dt = state.last.elapsed().as_secs_f32().clamp(0.001, 0.05);
        state.last = std::time::Instant::now();
        let (dx, dy, done) = if state.remaining_dx.abs() < 1.0 && state.remaining_dy.abs() < 1.0 {
            (state.remaining_dx, state.remaining_dy, true)
        } else {
            let frac = 1.0 - (-dt / 0.045).exp();
            let dx = state.remaining_dx * frac;
            let dy = state.remaining_dy * frac;
            state.remaining_dx -= dx;
            state.remaining_dy -= dy;
            (dx, dy, false)
        };
        if dx != 0. || dy != 0. {
            self.live_input(aero::script::process::InputEvent::Wheel {
                x: state.x,
                y: state.y,
                dx,
                dy,
                modifiers: state.modifiers,
            });
        }
        if !done {
            self.smooth_scroll = Some(state);
        }
        !done
    }

    fn open_find(&mut self, window: &mut Window) {
        let text = self.find.take().map(|edit| edit.text).unwrap_or_default();
        self.find = Some(address::LineEdit::selected(text));
        window.focus(&self.find_focus);
    }

    /// Closes the find bar and clears the page's find highlights.
    fn close_find(&mut self, window: &mut Window) {
        if self.find.take().is_some() {
            self.search(String::new(), false);
            window.focus(&self.focus);
        }
    }

    /// Searches the shown page for `text`: the same text again moves to the
    /// next (`backward`: previous) match.
    fn search(&mut self, text: String, backward: bool) {
        #[cfg(feature = "script")]
        self.live_input(aero::script::process::InputEvent::Find { text, backward });
        #[cfg(not(feature = "script"))]
        let _ = (text, backward);
    }

    /// Keys typed into the find bar.
    fn find_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &mut self.find else {
            return;
        };
        let keystroke = &event.keystroke;
        let before = edit.text.clone();
        match keystroke.key.as_str() {
            "escape" => self.close_find(window),
            "enter" => {
                let text = edit.text.clone();
                self.search(text, keystroke.modifiers.shift);
            }
            _ if edit_line(edit, keystroke, cx) => {
                if edit.text != before {
                    let text = edit.text.clone();
                    self.search(text, false);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The find bar over the top right of the page.
    fn find_bar(&self, window: &Window, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let edit = self.find.as_ref()?;
        #[cfg(feature = "script")]
        let (count, active) = match &self.tab().page {
            Page::Live(live) => live.page.found(),
            Page::Static(_) => (0, 0),
        };
        #[cfg(not(feature = "script"))]
        let (count, active) = (0u32, 0u32);
        let field = div()
            .id("find-field")
            .track_focus(&self.find_focus)
            .w(px(220.))
            .h(px(28.))
            .px_2()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(if self.find_focus.is_focused(window) {
                0x3b82f6
            } else {
                0xd5dbe3
            }))
            .bg(rgb(0xffffff))
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.find_focus);
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(Self::find_key));
        let label = if edit.text.is_empty() {
            String::new()
        } else if count == 0 {
            "No results".into()
        } else {
            format!("{} of {count}", active + 1)
        };
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .w(px(26.))
                .h(px(26.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|button| button.bg(rgb(0xe2e7ed)))
                .child(label)
        };
        Some(
            div()
                .absolute()
                .top(px(6.))
                .right(px(16.))
                .flex()
                .items_center()
                .gap_1()
                .p(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(0xd5dbe3))
                .bg(rgb(0xffffff))
                .text_sm()
                .child(line_edit_view(field, edit))
                .child(
                    div()
                        .min_w(px(72.))
                        .px_1()
                        .text_xs()
                        .text_color(rgb(0x4a5563))
                        .child(label),
                )
                .child(
                    button("find-previous", "↑").on_click(cx.listener(|this, _, _, cx| {
                        if let Some(text) = this.find.as_ref().map(|edit| edit.text.clone()) {
                            this.search(text, true);
                        }
                        cx.notify();
                    })),
                )
                .child(
                    button("find-next", "↓").on_click(cx.listener(|this, _, _, cx| {
                        if let Some(text) = this.find.as_ref().map(|edit| edit.text.clone()) {
                            this.search(text, false);
                        }
                        cx.notify();
                    })),
                )
                .child(
                    button("find-close", "×").on_click(cx.listener(|this, _, window, cx| {
                        this.close_find(window);
                        cx.notify();
                    })),
                ),
        )
    }

    /// Closes the shown tab's select list: picks entry `entry` (None:
    /// closes it without choosing).
    #[cfg(feature = "script")]
    fn close_popup(&mut self, entry: Option<usize>, window: &mut Window) {
        let tab = self.tab_mut();
        let Some(popup) = tab.select_popup.take() else {
            return;
        };
        let index = entry
            .and_then(|entry| popup.options.get(entry))
            .filter(|option| !option.disabled && !option.group)
            .map_or(-1, |option| option.index);
        tab.live_input(aero::script::process::InputEvent::ChooseOption { index });
        window.focus(&self.focus);
    }

    /// Keys typed while a select list is open.
    #[cfg(feature = "script")]
    fn popup_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(popup) = &self.tabs[self.active].select_popup else {
            return;
        };
        let choosable = |entry: &usize| {
            popup
                .options
                .get(*entry)
                .is_some_and(|option| !option.disabled && !option.group)
        };
        let count = popup.options.len();
        let current = self.popup_highlight;
        let mut moved = false;
        match event.keystroke.key.as_str() {
            "down" => {
                if let Some(next) = (current + 1..count).find(choosable) {
                    self.popup_highlight = next;
                    moved = true;
                }
            }
            "up" => {
                if let Some(previous) = (0..current).rev().find(choosable) {
                    self.popup_highlight = previous;
                    moved = true;
                }
            }
            "pagedown" => {
                let target = (current + 10).min(count.saturating_sub(1));
                if let Some(next) = (target..count)
                    .find(choosable)
                    .or_else(|| (current + 1..=target).rev().find(choosable))
                {
                    self.popup_highlight = next;
                    moved = true;
                }
            }
            "pageup" => {
                let target = current.saturating_sub(10);
                if let Some(prev) = (0..=target)
                    .rev()
                    .find(choosable)
                    .or_else(|| (target..current).find(choosable))
                {
                    self.popup_highlight = prev;
                    moved = true;
                }
            }
            "home" => {
                if let Some(first) = (0..count).find(choosable) {
                    self.popup_highlight = first;
                    moved = true;
                }
            }
            "end" => {
                if let Some(last) = (0..count).rev().find(choosable) {
                    self.popup_highlight = last;
                    moved = true;
                }
            }
            "enter" | "space" => self.close_popup(Some(current), window),
            "escape" | "tab" => self.close_popup(None, window),
            _ if !event.keystroke.modifiers.control
                && !event.keystroke.modifiers.alt
                && !event.keystroke.modifiers.platform
                && let Some(ch) = event.keystroke.key_char.as_deref()
                && !ch.is_empty()
                && !ch.chars().any(char::is_control) =>
            {
                let now = std::time::Instant::now();
                if now.duration_since(self.popup_typeahead.1)
                    > std::time::Duration::from_millis(800)
                {
                    self.popup_typeahead.0.clear();
                }
                self.popup_typeahead.0.push_str(&ch.to_lowercase());
                self.popup_typeahead.1 = now;
                let prefix = self.popup_typeahead.0.clone();
                let found = ((current + 1)..count).chain(0..=current).find(|i| {
                    choosable(i)
                        && popup.options[*i]
                            .label
                            .trim()
                            .to_lowercase()
                            .starts_with(&prefix)
                });
                if let Some(idx) = found {
                    self.popup_highlight = idx;
                    moved = true;
                }
            }
            _ => {}
        }
        if moved {
            self.popup_scroll.scroll_to_item(self.popup_highlight);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The entries of a context menu (None: a separator).
    #[cfg(feature = "script")]
    fn menu_entries(
        &self,
        menu: &aero::script::process::ContextMenu,
    ) -> Vec<Option<(String, MenuAction)>> {
        let mut entries = Vec::new();
        if let Some(link) = &menu.link {
            entries.push(Some((
                "Open link in new tab".into(),
                MenuAction::OpenInNewTab(link.clone()),
            )));
            entries.push(Some((
                "Copy link address".into(),
                MenuAction::CopyText(link.clone()),
            )));
            entries.push(None);
        }
        if let Some(image) = &menu.image {
            entries.push(Some((
                "Open image in new tab".into(),
                MenuAction::OpenInNewTab(image.clone()),
            )));
            entries.push(Some((
                "Copy image address".into(),
                MenuAction::CopyText(image.clone()),
            )));
            entries.push(None);
        }
        if !menu.selection.trim().is_empty() {
            entries.push(Some((
                "Copy".into(),
                MenuAction::CopyText(menu.selection.clone()),
            )));
            let shown: String = menu.selection.trim().chars().take(24).collect();
            let ellipsis = if menu.selection.trim().chars().count() > 24 {
                "…"
            } else {
                ""
            };
            entries.push(Some((
                format!("Search for \u{201c}{shown}{ellipsis}\u{201d}"),
                MenuAction::Search(menu.selection.trim().to_owned()),
            )));
            entries.push(None);
        }
        if menu.editable {
            entries.push(Some(("Paste".into(), MenuAction::Paste)));
            entries.push(None);
        }
        let tab = self.tab();
        if !tab.history.is_empty() {
            entries.push(Some(("Back".into(), MenuAction::Back)));
        }
        if !tab.forward.is_empty() {
            entries.push(Some(("Forward".into(), MenuAction::Forward)));
        }
        entries.push(Some(("Reload".into(), MenuAction::Reload)));
        if matches!(tab.location, Location::Web(_)) {
            let label = if self.bookmarks.contains(&tab.shown_url()) {
                "Remove bookmark"
            } else {
                "Bookmark page"
            };
            entries.push(Some((label.into(), MenuAction::ToggleBookmark)));
        }
        entries
    }

    /// Runs a context menu entry and closes the menu.
    #[cfg(feature = "script")]
    fn menu_action(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_mut().context_menu = None;
        self.menu_highlight = None;
        window.focus(&self.focus);
        match action {
            MenuAction::OpenInNewTab(url) => self.open_link_in_tab(self.active, url, true),
            MenuAction::CopyText(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text))
            }
            MenuAction::Search(text) => {
                let url = address::search_url(&text);
                self.open_link_in_tab(self.active, url, false);
            }
            MenuAction::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.live_input(aero::script::process::InputEvent::Paste { text });
                }
            }
            MenuAction::Back => self.tab_mut().traverse(false),
            MenuAction::Forward => self.tab_mut().traverse(true),
            MenuAction::Reload => self.tab_mut().reload(),
            MenuAction::ToggleBookmark => self.toggle_bookmark(),
        }
    }

    /// The shown tab's context menu at the pointer.
    #[cfg(feature = "script")]
    fn context_menu_view(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        const ROW: f32 = 28.;
        let tab = self.tab();
        let menu = tab.context_menu.as_ref()?;
        let entries = self.menu_entries(menu);
        let height = entries
            .iter()
            .map(|entry| if entry.is_some() { ROW } else { 9. })
            .sum::<f32>()
            + 10.;
        let width = 230.;
        let (surface_width, surface_height) = (tab.surface.0 as f32, tab.surface.1 as f32);
        let (x, y) = (menu.x * tab.zoom, menu.y * tab.zoom);
        let left = if x + width > surface_width {
            (x - width).max(0.)
        } else {
            x
        };
        let top = if y + height > surface_height {
            (y - height).max(0.)
        } else {
            y
        };
        let rows = entries.into_iter().enumerate().map(|(index, entry)| {
            let Some((label, action)) = entry else {
                return div()
                    .id(("menu-separator", index))
                    .my(px(4.))
                    .h(px(1.))
                    .bg(rgb(0xe3e7ed));
            };
            let highlighted = self.menu_highlight == Some(index);
            div()
                .id(("menu-entry", index))
                .h(px(ROW))
                .flex()
                .items_center()
                .px_3()
                .text_sm()
                .text_color(rgb(0x202934))
                .overflow_hidden()
                .whitespace_nowrap()
                .cursor_pointer()
                .when(highlighted, |row| row.bg(rgb(0xe2ebf8)))
                .hover(|row| row.bg(rgb(0xeef2f7)))
                .child(label)
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.menu_highlight != Some(index) {
                        this.menu_highlight = Some(index);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.menu_action(action.clone(), window, cx);
                    cx.notify();
                }))
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.tab_mut().context_menu = None;
                    this.menu_highlight = None;
                    window.focus(&this.focus);
                    cx.notify();
                }))
                .child(
                    div()
                        .id("context-menu")
                        .track_focus(&self.popup_focus)
                        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                            let Some(menu) = this.tab().context_menu.clone() else {
                                return;
                            };
                            let entries = this.menu_entries(&menu);
                            let actionable =
                                |i: &usize| entries.get(*i).is_some_and(Option::is_some);
                            match event.keystroke.key.as_str() {
                                "escape" => {
                                    this.tab_mut().context_menu = None;
                                    this.menu_highlight = None;
                                    window.focus(&this.focus);
                                }
                                "down" => {
                                    let start = this.menu_highlight.map_or(0, |i| i + 1);
                                    this.menu_highlight =
                                        (start..entries.len()).chain(0..start).find(actionable);
                                }
                                "up" => {
                                    let cur = this.menu_highlight.unwrap_or(entries.len());
                                    this.menu_highlight = (0..cur)
                                        .rev()
                                        .chain((cur..entries.len()).rev())
                                        .find(actionable);
                                }
                                "enter" => {
                                    if let Some(idx) = this.menu_highlight
                                        && let Some(Some((_, action))) = entries.get(idx)
                                    {
                                        this.menu_action(action.clone(), window, cx);
                                    }
                                }
                                _ => {}
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .py(px(4.))
                        .flex()
                        .flex_col()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgb(0xc3cad4))
                        .bg(rgb(0xffffff))
                        .children(rows),
                ),
        )
    }

    /// The shown tab's open select list, under (or above) its select.
    #[cfg(feature = "script")]
    fn popup_view(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        const ROW: f32 = 26.;
        let tab = self.tab();
        let popup = tab.select_popup.as_ref()?;
        let zoom = tab.zoom;
        let (surface_width, surface_height) = (tab.surface.0 as f32, tab.surface.1 as f32);
        let height = (popup.options.len() as f32 * ROW + 2.).min(320.);
        let width = (popup.width * zoom).max(120.).min(surface_width);
        let left = (popup.x * zoom).clamp(0., (surface_width - width).max(0.));
        let below = (popup.y + popup.height) * zoom;
        let top = if below + height > surface_height && popup.y * zoom - height >= 0. {
            popup.y * zoom - height
        } else {
            below.min((surface_height - height).max(0.))
        };
        let rows = popup.options.iter().enumerate().map(|(entry, option)| {
            let highlighted = entry == self.popup_highlight;
            let row = div()
                .id(("select-option", entry))
                .h(px(ROW))
                .flex_none()
                .flex()
                .items_center()
                .px_2()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_sm();
            if option.group {
                return row
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(0x4a5563))
                    .child(option.label.clone());
            }
            let selected = usize::try_from(popup.selected).ok() == Some(entry);
            let row = row
                .pl(px(if option.grouped { 20. } else { 8. }))
                .gap_1()
                .child(
                    div()
                        .w(px(14.))
                        .flex_none()
                        .child(if selected { "✓" } else { "" }),
                )
                .child(option.label.clone());
            if option.disabled {
                return row.text_color(rgb(0x9aa3ae));
            }
            row.text_color(rgb(if highlighted { 0xffffff } else { 0x202934 }))
                .when(highlighted, |row| row.bg(rgb(0x1d4f91)))
                .cursor_pointer()
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.popup_highlight != entry {
                        this.popup_highlight = entry;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_popup(Some(entry), window);
                    cx.notify();
                }))
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.close_popup(None, window);
                    cx.notify();
                }))
                .child(
                    div()
                        .id("select-list")
                        .track_focus(&self.popup_focus)
                        .track_scroll(&self.popup_scroll)
                        .on_key_down(cx.listener(Self::popup_key))
                        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .max_h(px(height))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .py(px(1.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(rgb(0xa9b3c1))
                        .bg(rgb(0xffffff))
                        .children(rows),
                ),
        )
    }

    /// The dialog the shown tab shows (its oldest).
    fn active_dialog(&self) -> Option<usize> {
        let id = self.tab().id;
        self.dialogs.iter().position(|dialog| dialog.tab == id)
    }

    /// Closes dialog `index` with the user's answer; the page goes on.
    fn answer_dialog(&mut self, index: usize, accepted: bool, window: &mut Window) {
        let pending = self.dialogs.remove(index);
        if std::mem::take(&mut self.dialog_suppress_checked) {
            self.suppressed_dialogs.insert((pending.tab, pending.epoch));
        }
        let value = if accepted && pending.dialog.kind == aero::dialog::Kind::Prompt {
            std::mem::take(&mut self.dialog_edit.text)
        } else {
            String::new()
        };
        let _ = pending.reply.send(aero::dialog::Answer { accepted, value });
        self.shown_dialog = None;
        window.focus(&self.focus);
    }

    /// Keys typed while a dialog is shown.
    fn dialog_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.active_dialog() else {
            return;
        };
        let keystroke = &event.keystroke;
        let prompt = self.dialogs[index].dialog.kind == aero::dialog::Kind::Prompt;
        match keystroke.key.as_str() {
            "enter" => self.answer_dialog(index, true, window),
            "escape" => self.answer_dialog(index, false, window),
            _ if prompt && edit_line(&mut self.dialog_edit, keystroke, cx) => {}
            _ => {}
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The shown tab's dialog over its page.
    fn dialog_view(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        let index = self.active_dialog()?;
        let pending = &self.dialogs[index];
        let dialog = &pending.dialog;
        let origin = url::Url::parse(&dialog.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "This page".into());
        let show_suppress = self
            .dialog_counts
            .get(&(pending.tab, pending.epoch))
            .copied()
            .unwrap_or(0)
            >= 2;
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .px_4()
                .py_1()
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(if primary { 0x1d4f91 } else { 0xc3cad4 }))
                .bg(rgb(if primary { 0x1d4f91 } else { 0xffffff }))
                .text_color(rgb(if primary { 0xffffff } else { 0x202934 }))
                .cursor_pointer()
                .child(label)
        };
        let id = pending.id;
        let answer = |accepted: bool| {
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                if let Some(index) = this.dialogs.iter().position(|d| d.id == id) {
                    this.answer_dialog(index, accepted, window);
                    cx.notify();
                }
            })
        };
        let (on_cancel, on_ok) = (answer(false), answer(true));
        let field = (dialog.kind == aero::dialog::Kind::Prompt).then(|| {
            line_edit_view(
                div()
                    .id("dialog-field")
                    .h(px(30.))
                    .px_2()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(0x3b82f6))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor(CursorStyle::IBeam)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.dialog_focus);
                            cx.stop_propagation();
                        }),
                    ),
                &self.dialog_edit,
            )
        });
        let suppress_row = show_suppress.then(|| {
            let checked = self.dialog_suppress_checked;
            div()
                .id("dialog-suppress")
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(rgb(0x4a5563))
                .cursor_pointer()
                .child(
                    div()
                        .w(px(14.))
                        .h(px(14.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(rgb(if checked { 0x1d4f91 } else { 0x9aa5b4 }))
                        .bg(rgb(if checked { 0x1d4f91 } else { 0xffffff }))
                        .text_color(rgb(0xffffff))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(if checked { "✓" } else { "" }),
                )
                .child("Prevent this page from creating additional dialogs")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.dialog_suppress_checked = !this.dialog_suppress_checked;
                    window.focus(&this.dialog_focus);
                    cx.notify();
                }))
        });
        let cancel = dialog.kind != aero::dialog::Kind::Alert;
        Some(
            div()
                .id("dialog-backdrop")
                .absolute()
                .inset_0()
                .bg(gpui::rgba(0x2029_3433))
                .flex()
                .justify_center()
                .items_start()
                .pt(px(60.))
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    window.focus(&this.dialog_focus);
                    cx.stop_propagation();
                }))
                .on_scroll_wheel(cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .id("dialog")
                        .track_focus(&self.dialog_focus)
                        .on_key_down(cx.listener(Self::dialog_key))
                        .w(px(440.))
                        .p_5()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(rgb(0xc3cad4))
                        .bg(rgb(0xffffff))
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(format!("{origin} says")),
                        )
                        .child(
                            div().text_sm().max_h(px(320.)).overflow_hidden().children(
                                dialog
                                    .message
                                    .lines()
                                    .take(40)
                                    .map(|line| div().child(line.to_owned())),
                            ),
                        )
                        .children(field)
                        .children(suppress_row)
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .when(cancel, |row| {
                                    row.child(
                                        button("dialog-cancel", "Cancel", false)
                                            .on_click(on_cancel),
                                    )
                                })
                                .child(button("dialog-ok", "OK", true).on_click(on_ok)),
                        ),
                ),
        )
    }

    /// A new tab's page: the most visited sites.
    fn new_tab_page(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        if self.tab().location != Location::Blank {
            return None;
        }
        let bookmarked: Vec<(String, String)> = self
            .bookmarks
            .list
            .iter()
            .rev()
            .take(12)
            .map(|bookmark| (bookmark.url.clone(), bookmark.title.clone()))
            .collect();
        let sites: Vec<(String, String)> = self
            .history
            .top(8)
            .into_iter()
            .map(|entry| (entry.url.clone(), entry.title.clone()))
            .collect();
        let heading =
            |text: &'static str| div().pt_3().pb_2().text_color(rgb(0x4a5563)).child(text);
        let bookmark_rows = self.site_rows("bookmark", bookmarked, cx);
        let site_rows = self.site_rows("top-site", sites, cx);
        Some(
            div()
                .id("new-tab-page")
                .absolute()
                .inset_0()
                .overflow_y_scroll()
                .bg(rgb(0xffffff))
                .flex()
                .justify_center()
                .pt(px(48.))
                .pb(px(48.))
                .child(
                    div()
                        .w(px(520.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(!bookmark_rows.is_empty(), |column| {
                            column.child(heading("Bookmarks")).children(bookmark_rows)
                        })
                        .when(!site_rows.is_empty(), |column| {
                            column.child(heading("Most visited")).children(site_rows)
                        }),
                ),
        )
    }

    /// Clickable rows of (url, title) pages for the new-tab page.
    fn site_rows(
        &self,
        id: &'static str,
        pages: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<gpui::Div>> {
        pages
            .into_iter()
            .enumerate()
            .map(|(index, (url, title))| {
                let host = url::Url::parse(&url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .unwrap_or_else(|| url.clone());
                div()
                    .id((id, index))
                    .px_3()
                    .py_2()
                    .rounded(px(6.))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .hover(|row| row.bg(rgb(0xeef2f7)))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(if title.is_empty() {
                                host.clone()
                            } else {
                                title
                            }),
                    )
                    .child(div().text_xs().text_color(rgb(0x6b7684)).child(host))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener({
                            let url = url.clone();
                            move |this, _, _, cx| {
                                if let Ok((location, root)) = address::parse(&url) {
                                    this.add_tab(location, root, false);
                                    cx.notify();
                                }
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            let mods = event.modifiers();
                            if mods.control || mods.platform {
                                if let Ok((location, root)) = address::parse(&url) {
                                    this.add_tab(location, root, false);
                                    cx.notify();
                                }
                                return;
                            }
                            this.close_address(window);
                            this.tab_mut().open_address(&url);
                            cx.notify();
                        }),
                    )
            })
            .collect()
    }

    /// The label of a tab in the strip.
    fn tab_label(tab: &Tab) -> String {
        if !tab.title.is_empty() {
            return tab.title.clone();
        }
        match &tab.location {
            Location::Blank => "New Tab".into(),
            _ => {
                let url = tab.shown_url();
                url::Url::parse(&url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .unwrap_or(url)
            }
        }
    }

    fn tab_strip(&self, cx: &mut Context<Self>) -> gpui::Div {
        let tabs = self.tabs.iter().enumerate().map(|(index, tab)| {
            let active = index == self.active;
            let id = tab.id;
            let loading = tab.load_progress().is_some();
            div()
                .id(("tab", id))
                .h(px(TAB_STRIP - 6.))
                .min_w(px(110.))
                .max_w(px(220.))
                .flex_1()
                .flex()
                .items_center()
                .gap_1()
                .pl_2()
                .pr_1()
                .rounded_t(px(6.))
                .when(active, |tab| tab.bg(rgb(0xffffff)))
                .when(!active, |tab| tab.hover(|tab| tab.bg(rgb(0xe2e7ed))))
                .text_sm()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.tab_menu = None;
                        if let Some(index) = this.tabs.iter().position(|tab| tab.id == id) {
                            this.select_tab(index, window);
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                        this.tab_menu = Some((id, f32::from(event.position.x)));
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .on_mouse_up(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        if let Some(index) = this.tabs.iter().position(|tab| tab.id == id) {
                            this.close_tab(index, window, cx);
                        }
                    }),
                )
                .when(loading, |tab| {
                    tab.child(
                        div()
                            .w(px(7.))
                            .h(px(7.))
                            .flex_none()
                            .rounded_full()
                            .bg(rgb(0x3b82f6)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(rgb(if loading { 0x4a5563 } else { 0x202934 }))
                        .child(Self::tab_label(tab)),
                )
                .child(
                    div()
                        .id(("close-tab", id))
                        .flex_none()
                        .w(px(20.))
                        .h(px(20.))
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(0x4a5563))
                        .hover(|close| close.bg(rgb(0xd5dbe3)))
                        .child("×")
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(index) = this.tabs.iter().position(|tab| tab.id == id) {
                                this.close_tab(index, window, cx);
                            }
                        })),
                )
        });
        div()
            .h(px(TAB_STRIP))
            .flex_none()
            .flex()
            .items_end()
            .gap_1()
            .px_2()
            .child(
                div()
                    .id("tab-strip-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .flex()
                    .items_end()
                    .gap_1()
                    .children(tabs),
            )
            .child(
                div()
                    .id("new-tab")
                    .flex_none()
                    .mb(px(4.))
                    .w(px(26.))
                    .h(px(26.))
                    .rounded(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|button| button.bg(rgb(0xe2e7ed)))
                    .child("+")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.tab_menu = None;
                        this.add_tab(Location::Blank, None, true);
                        this.edit_address(window);
                        cx.notify();
                    })),
            )
    }

    fn tab_menu_view(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let (tab_id, x) = self.tab_menu?;
        let index = self.tabs.iter().position(|t| t.id == tab_id)?;
        let mut entries: Vec<Option<(&'static str, TabMenuAction)>> = vec![
            Some(("Reload tab", TabMenuAction::Reload(tab_id))),
            Some(("Duplicate tab", TabMenuAction::Duplicate(tab_id))),
            None,
            Some(("Close tab", TabMenuAction::Close(tab_id))),
        ];
        if self.tabs.len() > 1 {
            entries.push(Some((
                "Close other tabs",
                TabMenuAction::CloseOthers(tab_id),
            )));
        }
        if index + 1 < self.tabs.len() {
            entries.push(Some((
                "Close tabs to the right",
                TabMenuAction::CloseRight(tab_id),
            )));
        }
        if !self.closed.is_empty() {
            entries.push(None);
            entries.push(Some(("Reopen closed tab", TabMenuAction::ReopenClosed)));
        }
        let left = x.clamp(4., (self.tab().surface.0 as f32 - 210.).max(4.));
        let rows = entries.into_iter().enumerate().map(|(i, entry)| {
            let Some((label, action)) = entry else {
                return div()
                    .id(("tab-menu-sep", i))
                    .my(px(4.))
                    .h(px(1.))
                    .bg(rgb(0xe3e7ed));
            };
            div()
                .id(("tab-menu-entry", i))
                .h(px(28.))
                .flex()
                .items_center()
                .px_3()
                .text_sm()
                .text_color(rgb(0x202934))
                .cursor_pointer()
                .hover(|row| row.bg(rgb(0xeef2f7)))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.tab_menu = None;
                    match action {
                        TabMenuAction::Reload(id) => {
                            if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == id) {
                                tab.reload();
                            }
                        }
                        TabMenuAction::Duplicate(id) => {
                            if let Some(idx) = this.tabs.iter().position(|t| t.id == id) {
                                this.duplicate_tab(idx, window);
                            }
                        }
                        TabMenuAction::Close(id) => {
                            if let Some(idx) = this.tabs.iter().position(|t| t.id == id) {
                                this.close_tab(idx, window, cx);
                            }
                        }
                        TabMenuAction::CloseOthers(id) => {
                            if let Some(keep) = this.tabs.iter().position(|t| t.id == id) {
                                for idx in (0..this.tabs.len()).rev() {
                                    if idx != keep {
                                        this.close_tab(idx, window, cx);
                                    }
                                }
                            }
                        }
                        TabMenuAction::CloseRight(id) => {
                            if let Some(at) = this.tabs.iter().position(|t| t.id == id) {
                                for idx in (at + 1..this.tabs.len()).rev() {
                                    this.close_tab(idx, window, cx);
                                }
                            }
                        }
                        TabMenuAction::ReopenClosed => this.reopen_tab(window),
                    }
                    cx.notify();
                }))
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                    this.tab_menu = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("tab-context-menu")
                        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                        .absolute()
                        .left(px(left))
                        .top(px(TAB_STRIP - 2.))
                        .w(px(204.))
                        .py(px(4.))
                        .flex()
                        .flex_col()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgb(0xc3cad4))
                        .bg(rgb(0xffffff))
                        .children(rows),
                ),
        )
    }

    fn edit_address(&mut self, window: &mut Window) {
        self.tab_menu = None;
        self.address_typed = None;
        self.address = Some(address::LineEdit::selected(self.tab().shown_url()));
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
        let count = self.tabs.len();
        // While a page-modal dialog (alert/confirm/prompt) is active, keep
        // shortcuts isolated so Ctrl+L/F/etc. cannot steal focus behind it,
        // while still allowing tab switching/closing and Escape dismissal.
        if let Some(dialog_index) = self.active_dialog() {
            match (keystroke.key.as_str(), command, alt, shift) {
                ("escape", false, false, false) => {
                    self.answer_dialog(dialog_index, false, window);
                }
                ("w", true, false, false) | ("f4", true, false, false) => {
                    self.close_tab(self.active, window, cx)
                }
                ("tab", true, false, false) | ("pagedown", true, false, false) => {
                    self.select_tab((self.active + 1) % count, window)
                }
                ("tab", true, false, true) | ("pageup", true, false, false) => {
                    self.select_tab((self.active + count - 1) % count, window)
                }
                _ => return,
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        match (keystroke.key.as_str(), command, alt, shift) {
            ("l", true, false, false)
            | ("k", true, false, false)
            | ("e", true, false, false)
            | ("d", false, true, false)
            | ("f6", false, false, false) => self.edit_address(window),
            ("f11", false, false, false) => window.toggle_fullscreen(),
            ("left", false, true, false) => self.tab_mut().traverse(false),
            ("right", false, true, false) => self.tab_mut().traverse(true),
            ("r", true, false, _) | ("f5", _, false, false) => self.tab_mut().reload(),
            ("t", true, false, false) => {
                self.add_tab(Location::Blank, None, true);
                self.edit_address(window);
            }
            ("t", true, false, true) => self.reopen_tab(window),
            ("f", true, false, false) => self.open_find(window),
            ("d", true, false, false) => self.toggle_bookmark(),
            ("=" | "+", true, false, _) => self.zoom(1),
            ("-", true, false, _) => self.zoom(-1),
            ("0", true, false, false) => self.zoom(0),
            ("g", true, false, shift) | ("f3", false, false, shift) => {
                if let Some(text) = self.find.as_ref().map(|edit| edit.text.clone()) {
                    self.search(text, shift);
                } else {
                    self.open_find(window);
                }
            }
            ("w", true, false, false) | ("f4", true, false, false) => {
                self.close_tab(self.active, window, cx)
            }
            ("tab", true, false, false) | ("pagedown", true, false, false) => {
                self.select_tab((self.active + 1) % count, window)
            }
            ("tab", true, false, true) | ("pageup", true, false, false) => {
                self.select_tab((self.active + count - 1) % count, window)
            }
            (digit @ ("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8"), true, false, false) => {
                let index = digit.parse::<usize>().unwrap_or(1) - 1;
                if index < count {
                    self.select_tab(index, window);
                }
            }
            ("9", true, false, false) => self.select_tab(count - 1, window),
            ("escape", false, false, false) if self.tab_menu.take().is_some() => {}
            ("escape", false, false, false) if self.tab().load_progress().is_some() => {
                self.tab_mut().stop();
            }
            // Escape stops a page stuck in a script.
            ("escape", false, false, false) if self.tab().hung => {
                let tab = self.tab_mut();
                #[cfg(feature = "script")]
                if let Page::Live(live) = &tab.page {
                    live.page.stop();
                }
                tab.hung = false;
            }
            // Escape from page focus closes the find bar.
            ("escape", false, false, false)
                if self.find.is_some() && self.address.is_none() && self.shown_popup.is_none() =>
            {
                self.close_find(window);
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
        let before = edit.text.clone();
        let count = self.suggestions.len();
        match keystroke.key.as_str() {
            "escape" if count > 0 => {
                if let Some(typed) = self.address_typed.take() {
                    edit.text = typed;
                    edit.move_to(address::Motion::End, false);
                }
                self.suggestions.clear();
                self.suggestion = None;
            }
            "escape" => {
                self.address = None;
                self.address_typed = None;
                window.focus(&self.focus);
            }
            "enter" => {
                let command = keystroke.modifiers.control || keystroke.modifiers.platform;
                let typed = std::mem::take(&mut edit.text);
                let mut text = match self.suggestion.and_then(|i| self.suggestions.get(i)) {
                    Some((url, _)) => url.clone(),
                    None => typed,
                };
                if command {
                    let trimmed = text.trim();
                    if !trimmed.is_empty()
                        && !trimmed.contains(char::is_whitespace)
                        && !trimmed.contains("://")
                        && !trimmed.contains('.')
                    {
                        text = format!("https://www.{trimmed}.com/");
                    }
                }
                self.close_address(window);
                self.tab_mut().open_address(&text);
            }
            "down" if count > 0 => {
                if self.suggestion.is_none() {
                    self.address_typed = Some(edit.text.clone());
                }
                let next = self.suggestion.map_or(0, |i| (i + 1) % count);
                self.suggestion = Some(next);
                if let Some((url, _)) = self.suggestions.get(next) {
                    edit.text.clone_from(url);
                    edit.move_to(address::Motion::End, false);
                }
            }
            "up" if count > 0 => {
                if self.suggestion.is_none() {
                    self.address_typed = Some(edit.text.clone());
                }
                let prev = self
                    .suggestion
                    .map_or(count - 1, |i| (i + count - 1) % count);
                self.suggestion = Some(prev);
                if let Some((url, _)) = self.suggestions.get(prev) {
                    edit.text.clone_from(url);
                    edit.move_to(address::Motion::End, false);
                }
            }
            _ if edit_line(edit, keystroke, cx) => {
                if edit.text != before {
                    self.address_typed = None;
                    let text = edit.text.clone();
                    self.suggest(&text);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Bookmarks, then history pages, for the typed address.
    fn suggest(&mut self, text: &str) {
        const SHOWN: usize = 6;
        let mut suggestions: Vec<(String, String)> = self
            .bookmarks
            .matching(text)
            .into_iter()
            .take(3)
            .map(|bookmark| (bookmark.url.clone(), bookmark.title.clone()))
            .collect();
        for entry in self.history.suggest(text, SHOWN) {
            if suggestions.len() < SHOWN && !suggestions.iter().any(|(url, _)| *url == entry.url) {
                suggestions.push((entry.url.clone(), entry.title.clone()));
            }
        }
        self.suggestions = suggestions;
        self.suggestion = None;
    }

    /// Bookmarks the shown page, or removes its bookmark.
    fn toggle_bookmark(&mut self) {
        let tab = self.tab();
        if !matches!(tab.location, Location::Web(_)) {
            return;
        }
        let (url, title) = (tab.shown_url(), tab.title.clone());
        let added = self.bookmarks.toggle(&url, &title);
        let tab = self.tab_mut();
        tab.notice = Some((
            if added {
                "Bookmarked"
            } else {
                "Bookmark removed"
            }
            .into(),
            std::time::Instant::now(),
        ));
    }

    /// Leaves the address bar for the page.
    fn close_address(&mut self, window: &mut Window) {
        self.address = None;
        self.address_typed = None;
        self.suggestions.clear();
        self.suggestion = None;
        window.focus(&self.focus);
    }

    /// The history pages matching the typed address, under the address bar.
    fn suggestion_list(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if self.address.is_none() || self.suggestions.is_empty() {
            return None;
        }
        let rows = self
            .suggestions
            .iter()
            .enumerate()
            .map(|(index, (url, title))| {
                let url = url.clone();
                div()
                    .id(("suggestion", index))
                    .px_3()
                    .py(px(5.))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .when(self.suggestion == Some(index), |row| row.bg(rgb(0xe2ebf8)))
                    .hover(|row| row.bg(rgb(0xeef2f7)))
                    .child(
                        div()
                            .text_sm()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(if title.is_empty() {
                                url.clone()
                            } else {
                                title.clone()
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x2a62b8))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(url.clone()),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.close_address(window);
                            this.tab_mut().open_address(&url);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
            });
        Some(
            div()
                .absolute()
                .top(px(TAB_STRIP + TOOLBAR - 4.))
                .left(px(108.))
                .right(px(8.))
                .py_1()
                .bg(rgb(0xffffff))
                .border_1()
                .border_color(rgb(0xd5dbe3))
                .rounded(px(6.))
                .children(rows),
        )
    }

    fn address_bar(&self, window: &Window, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let focused = self.address_focus.is_focused(window);
        let shown = self.tab().shown_url();
        let security_badge: Option<gpui::AnyElement> = (!focused)
            .then(|| {
                if shown.starts_with("https://") {
                    Some(lock_icon(0x52606d))
                } else if shown.starts_with("http://")
                    && !shown.starts_with("http://localhost")
                    && !shown.starts_with("http://127.0.0.1")
                    && !shown.starts_with("http://[::1]")
                {
                    Some(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(0xb45309))
                            .child("\u{26a0}\u{fe0e}")
                            .into_any_element(),
                    )
                } else if shown.starts_with("file://") {
                    Some(file_icon(0x52606d))
                } else {
                    None
                }
            })
            .flatten();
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
            .gap_1()
            .overflow_hidden()
            .whitespace_nowrap()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if this.address.is_none() {
                        this.edit_address(window);
                    } else if let Some(edit) = &mut this.address {
                        if event.click_count >= 2 {
                            edit.select_all();
                        } else if edit.anchor != edit.caret {
                            edit.move_to(address::Motion::End, false);
                        }
                    }
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(Self::address_key));
        let Some(edit) = self.address.as_ref().filter(|_| focused) else {
            return field
                .children(security_badge)
                .child(div().truncate().child(shown));
        };
        line_edit_view(field, edit)
    }

    /// The page point of a window position (CSS px of the viewport).
    fn surface_point(&self, position: gpui::Point<gpui::Pixels>) -> (f32, f32) {
        let zoom = self.tab().zoom;
        (
            f32::from(position.x) / zoom,
            (f32::from(position.y) - PAGE_TOP) / zoom,
        )
    }

    /// The zoom of pages at `url`'s host (1 when not zoomed).
    fn zoom_of(&self, url: &str) -> f32 {
        zoom_key(url)
            .and_then(|key| self.zooms.get(&key).copied())
            .unwrap_or(1.)
    }

    /// Zooms the shown page's site one step in (1), out (-1) or back to
    /// 100% (0).
    fn zoom(&mut self, step: i32) {
        let tab = self.tab();
        if matches!(tab.page, Page::Static(_)) {
            return;
        }
        let Some(key) = zoom_key(&tab.shown_url()) else {
            return;
        };
        let current = self.zoom_of(&tab.shown_url());
        let next = match step {
            0 => 1.,
            1 => ZOOM_LEVELS
                .iter()
                .copied()
                .find(|level| *level > current + 0.001)
                .unwrap_or(current),
            _ => ZOOM_LEVELS
                .iter()
                .rev()
                .copied()
                .find(|level| *level < current - 0.001)
                .unwrap_or(current),
        };
        if next == 1. {
            self.zooms.remove(&key);
        } else {
            self.zooms.insert(key, next);
        }
        save_zooms(&self.zooms);
    }

    /// Shown in place of a page that failed to load or whose renderer ended.
    fn failure_panel(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let tab = self.tab();
        let reason = tab.failure.as_ref()?;
        if tab.failed_epoch != Some(tab.epoch) {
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
                            this.tab_mut().reload();
                            cx.notify();
                        })),
                ),
        )
    }

    /// Offered while a page's script keeps its renderer busy.
    fn hang_banner(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.tab().hung {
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
                            let tab = this.tab_mut();
                            #[cfg(feature = "script")]
                            if let Page::Live(live) = &tab.page {
                                live.page.stop();
                            }
                            tab.hung = false;
                            cx.notify();
                        })),
                ),
        )
    }

    /// The downloads list at the bottom right of the page: each with its
    /// progress, and a way to cancel it while it runs.
    fn downloads_view(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let shown: Vec<_> = self.downloads.iter().filter(|d| d.shown()).collect();
        if shown.is_empty() {
            return None;
        }
        let rows = shown.into_iter().enumerate().map(|(index, progress)| {
            let running = progress.state() == downloads::State::Running;
            let bar = progress.fraction().filter(|_| running).map(|fraction| {
                div()
                    .h(px(3.))
                    .w_full()
                    .bg(rgb(0xd5dbe3))
                    .child(div().h_full().w(gpui::relative(fraction)).bg(rgb(0x1d4f91)))
            });
            let cancel = running.then(|| {
                let progress = progress.clone();
                div()
                    .id(("cancel-download", index))
                    .px_2()
                    .rounded(px(4.))
                    .text_color(rgb(0x1d4f91))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0xe4e9ef)))
                    .child("Cancel")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        progress.cancel();
                        cx.notify();
                    }))
            });
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(progress.summary()),
                        )
                        .children(cancel),
                )
                .children(bar)
        });
        Some(
            div()
                .absolute()
                .bottom_0()
                .right_0()
                .w(px(360.))
                .p_2()
                .flex()
                .flex_col()
                .gap_2()
                .bg(rgb(0xf3f5f7))
                .border_t_1()
                .border_l_1()
                .border_color(rgb(0xd5dbe3))
                .rounded_tl(px(4.))
                .text_xs()
                .text_color(rgb(0x202934))
                .children(rows),
        )
    }

    /// Interactive vertical scrollbar overlay (click track to jump, drag thumb).
    fn scrollbar(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        let (_, thumb, top, _) = self.tab().scrollbar_metrics()?;
        let dragging = self.scrollbar_drag.is_some();
        Some(
            div()
                .id("scrollbar-track")
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(px(14.))
                .cursor_default()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        #[cfg(feature = "script")]
                        {
                            this.smooth_scroll = None;
                        }
                        let y = f32::from(event.position.y) - PAGE_TOP;
                        let Some((_, thumb, top, _)) = this.tab().scrollbar_metrics() else {
                            return;
                        };
                        if y >= top && y <= top + thumb {
                            this.scrollbar_drag = Some(y - top);
                        } else {
                            this.scrollbar_drag = Some(thumb / 2.);
                            this.drag_scrollbar(y, cx);
                        }
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(top))
                        .right(px(2.))
                        .w(px(if dragging { 8. } else { 6. }))
                        .h(px(thumb))
                        .rounded(px(4.))
                        .bg(gpui::rgba(if dragging { 0x2029_34aa } else { 0x2029_3466 }))
                        .hover(|thumb| thumb.w(px(8.)).bg(gpui::rgba(0x2029_3499))),
                ),
        )
    }

    fn drag_scrollbar(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(offset) = self.scrollbar_drag else {
            return;
        };
        let Some((shown, thumb, _, max_scroll)) = self.tab().scrollbar_metrics() else {
            return;
        };
        let travel = (shown - thumb).max(1.);
        let frac = ((y - offset) / travel).clamp(0., 1.);
        self.tab_mut().scroll_to(frac * max_scroll);
        cx.notify();
    }

    fn web_surface(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let tab = self.tab();
        let surface = div()
            .id("web-surface")
            .track_focus(&self.focus)
            .w_full()
            .flex_1()
            .overflow_hidden()
            .bg(rgb(tab.image_bg))
            .relative()
            .cursor(tab.cursor())
            .children(tab.image.as_ref().map(|image| {
                img(image.clone())
                    .w(px(tab.image_size.0))
                    .h(px(tab.image_size.1))
                    .flex_shrink_0()
            }))
            .children(self.scrollbar(cx))
            .children(tab.status_bubble())
            .children(self.downloads_view(cx))
            .children(self.failure_panel(cx))
            .children(self.hang_banner(cx));
        match &tab.page {
            Page::Static(_) => surface
                .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                    if this.scrollbar_drag.is_some() {
                        this.drag_scrollbar(f32::from(event.position.y) - PAGE_TOP, cx);
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| {
                        this.scrollbar_drag = None;
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| {
                        this.scrollbar_drag = None;
                    }),
                )
                .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, cx| {
                    let this = this.tab_mut();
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
                        let (x, y) = this.surface_point(event.position);
                        let this = this.tab_mut();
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

/// Editing keys of a one-line field (caret motion, deletion, clipboard,
/// typing); whether `keystroke` was one.
fn edit_line(
    edit: &mut address::LineEdit,
    keystroke: &gpui::Keystroke,
    cx: &mut Context<Browser>,
) -> bool {
    let extend = keystroke.modifiers.shift;
    let command = keystroke.modifiers.control || keystroke.modifiers.platform;
    match keystroke.key.as_str() {
        "backspace" if command => edit.delete_word(false),
        "delete" if command => edit.delete_word(true),
        "backspace" => edit.delete(false),
        "delete" => edit.delete(true),
        "left" if command => edit.move_to(address::Motion::WordLeft, extend),
        "right" if command => edit.move_to(address::Motion::WordRight, extend),
        "left" => edit.move_to(address::Motion::Left, extend),
        "right" => edit.move_to(address::Motion::Right, extend),
        "home" => edit.move_to(address::Motion::Start, extend),
        "end" => edit.move_to(address::Motion::End, extend),
        "z" if command && extend => {
            edit.redo();
        }
        "z" if command => {
            edit.undo();
        }
        "y" if command => {
            edit.redo();
        }
        "a" if command => edit.select_all(),
        "c" | "x" if command => {
            let selected = edit.selected_text();
            if !selected.is_empty() {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(selected.to_owned()));
                if keystroke.key == "x" {
                    edit.insert("");
                }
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
        _ => return false,
    }
    true
}

/// A minimal vector-drawn padlock badge for HTTPS URLs (no color emoji).
fn lock_icon(color: u32) -> gpui::AnyElement {
    let tone = rgb(color);
    div()
        .flex_none()
        .w(px(12.))
        .h(px(12.))
        .mr(px(2.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(6.))
                .h(px(4.))
                .rounded_t(px(3.))
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(tone),
        )
        .child(
            div()
                .w(px(10.))
                .h(px(7.))
                .rounded(px(1.5))
                .bg(tone)
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(2.)).h(px(2.)).rounded_full().bg(rgb(0xffffff))),
        )
        .into_any_element()
}

/// A minimal document outline badge for local `file://` URLs (no color emoji).
fn file_icon(color: u32) -> gpui::AnyElement {
    let tone = rgb(color);
    div()
        .flex_none()
        .w(px(12.))
        .h(px(12.))
        .mr(px(2.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(9.))
                .h(px(11.))
                .rounded(px(1.5))
                .border_1()
                .border_color(tone)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(2.))
                .child(div().w(px(5.)).h(px(1.)).bg(tone))
                .child(div().w(px(5.)).h(px(1.)).bg(tone)),
        )
        .into_any_element()
}

/// A one-line field's text with its selection and caret (keeps caret visible on long URLs).
fn line_edit_view(
    field: gpui::Stateful<gpui::Div>,
    edit: &address::LineEdit,
) -> gpui::Stateful<gpui::Div> {
    let range = edit.selection();
    let caret = || div().w(px(1.)).h(px(18.)).flex_none().bg(rgb(0x202934));
    let selected = div()
        .bg(rgb(0xbfdbfe))
        .child(edit.text[range.clone()].to_owned());
    let caret_first = edit.caret == range.start;
    let align_end = edit.text.len() > 64 && edit.caret > edit.text.len() / 2;
    field
        .when(align_end, |field| field.justify_end())
        .child(edit.text[..range.start].to_owned())
        .when(caret_first, |field| field.child(caret()))
        .child(selected)
        .when(!caret_first, |field| field.child(caret()))
        .child(edit.text[range.end..].to_owned())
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
    fn point(this: &Browser, position: gpui::Point<gpui::Pixels>) -> (f32, f32) {
        this.surface_point(position)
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
        cx: &mut Context<Browser>,
    ) {
        if this.scrollbar_drag.take().is_some() {
            cx.notify();
            return;
        }
        let Some(button) = button(event.button) else {
            return;
        };
        let (x, y) = point(this, event.position);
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
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if this.scrollbar_drag.is_some() {
                    this.drag_scrollbar(f32::from(event.position.y) - super::PAGE_TOP, cx);
                    return;
                }
                let (x, y) = point(this, event.position);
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
                    let (x, y) = point(this, event.position);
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
            .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, cx| {
                if event.modifiers.control {
                    let dy = f32::from(event.delta.pixel_delta(px(40.)).y);
                    if dy != 0. {
                        this.zoom(if dy > 0. { 1 } else { -1 });
                        cx.notify();
                    }
                    return;
                }
                let (x, y) = point(this, event.position);
                let delta = event.delta.pixel_delta(px(40.));
                let zoom = this.tab().zoom;
                let dx = -f32::from(delta.x) / zoom;
                let dy = -f32::from(delta.y) / zoom;
                let mods = modifiers(event.modifiers);
                if matches!(event.delta, gpui::ScrollDelta::Lines(_)) {
                    let tab_id = this.tab().id;
                    // Send an immediate first slice so frame-0 responds with zero lag,
                    // then ease out the remaining delta over subsequent animation frames.
                    let immediate = 0.25;
                    let (step_dx, step_dy) = (dx * immediate, dy * immediate);
                    let (rem_dx, rem_dy) = (dx - step_dx, dy - step_dy);
                    this.live_input(InputEvent::Wheel {
                        x,
                        y,
                        dx: step_dx,
                        dy: step_dy,
                        modifiers: mods,
                    });
                    match &mut this.smooth_scroll {
                        Some(s) if s.tab_id == tab_id => {
                            // Cancel opposite-direction momentum immediately on reversal.
                            if s.remaining_dy.signum() != rem_dy.signum() && rem_dy != 0. {
                                s.remaining_dy = 0.;
                            }
                            if s.remaining_dx.signum() != rem_dx.signum() && rem_dx != 0. {
                                s.remaining_dx = 0.;
                            }
                            s.remaining_dx += rem_dx;
                            s.remaining_dy += rem_dy;
                            s.x = x;
                            s.y = y;
                            s.modifiers = mods;
                            s.last = std::time::Instant::now();
                        }
                        slot => {
                            *slot = Some(super::SmoothScroll {
                                tab_id,
                                x,
                                y,
                                remaining_dx: rem_dx,
                                remaining_dy: rem_dy,
                                modifiers: mods,
                                last: std::time::Instant::now(),
                            });
                        }
                    }
                    cx.notify();
                } else {
                    this.smooth_scroll = None;
                    this.live_input(InputEvent::Wheel {
                        x,
                        y,
                        dx,
                        dy,
                        modifiers: mods,
                    });
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                let (key, code, text) = dom_key(&event.keystroke);
                let shortcut =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                let paste = shortcut && key.eq_ignore_ascii_case("v");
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
        let surface = (
            f32::from(bounds.width).clamp(64., 4096.) as u32,
            (f32::from(bounds.height) - PAGE_TOP).clamp(1., 4096.) as u32,
        );
        let screen_scale = window.scale_factor();
        let zooms: Vec<f32> = self
            .tabs
            .iter()
            .map(|tab| match &tab.page {
                Page::Static(_) => 1.,
                #[cfg(feature = "script")]
                Page::Live(_) => self.zoom_of(&tab.shown_url()),
                #[cfg(not(feature = "script"))]
                Page::Live(never) => match *never {},
            })
            .collect();
        let mut geometry_changed = false;
        for (tab, zoom) in self.tabs.iter_mut().zip(zooms) {
            let new_viewport = (
                ((surface.0 as f32 / zoom).round() as u32).clamp(64, 4096),
                ((surface.1 as f32 / zoom).round() as u32).clamp(1, 4096),
            );
            if tab.surface != surface
                || tab.zoom != zoom
                || tab.screen_scale != screen_scale
                || tab.viewport != new_viewport
            {
                geometry_changed = true;
            }
            tab.surface = surface;
            tab.zoom = zoom;
            tab.screen_scale = screen_scale;
            tab.viewport = new_viewport;
        }
        if !std::mem::take(&mut self.just_drove) || geometry_changed {
            self.drive_tabs(cx);
        }
        // Dialogs of pages that are gone answer Cancel.
        let tabs = &self.tabs;
        self.dialogs.retain(|dialog| {
            tabs.iter()
                .any(|tab| tab.id == dialog.tab && tab.epoch == dialog.epoch)
        });
        self.dialog_counts.retain(|&(tab_id, epoch), _| {
            tabs.iter()
                .any(|tab| tab.id == tab_id && tab.epoch == epoch)
        });
        self.suppressed_dialogs.retain(|&(tab_id, epoch)| {
            tabs.iter()
                .any(|tab| tab.id == tab_id && tab.epoch == epoch)
        });
        if let Some(index) = self.active_dialog() {
            let pending = &self.dialogs[index];
            if self.shown_dialog != Some(pending.id) {
                self.shown_dialog = Some(pending.id);
                self.dialog_suppress_checked = false;
                self.dialog_edit = address::LineEdit::selected(pending.dialog.default.clone());
                window.focus(&self.dialog_focus);
            }
        }
        #[cfg(feature = "script")]
        {
            let tab = self.tab();
            let key = (tab.id, tab.popups);
            match (&tab.select_popup, &tab.context_menu) {
                (Some(popup), _) if self.shown_popup != Some(key) => {
                    self.popup_highlight = usize::try_from(popup.selected).unwrap_or(0);
                    self.popup_scroll.scroll_to_item(self.popup_highlight);
                    self.popup_typeahead.0.clear();
                    self.shown_popup = Some(key);
                    window.focus(&self.popup_focus);
                }
                (None, Some(_)) if self.shown_popup != Some(key) => {
                    self.menu_highlight = None;
                    self.shown_popup = Some(key);
                    window.focus(&self.popup_focus);
                }
                (None, None) => self.shown_popup = None,
                _ => {}
            }
        }
        let waiting = self.active_dialog().is_some();
        let tab = self.tab_mut();
        // A page waiting for the user in a dialog is not hung.
        tab.hung = tab.failed_epoch != Some(tab.epoch) && !waiting && tab.page_hung();
        let loading_static = matches!(&tab.page, Page::Static(page) if page.loading_resources)
            && tab.failed_epoch != Some(tab.epoch);
        // This frame draws the shown tab's page image (web_surface).
        let tab = self.tab_mut();
        tab.image_shown |= tab.image.is_some();
        let mut retired = std::mem::take(&mut self.retired);
        for tab in &mut self.tabs {
            retired.append(&mut tab.retired);
        }
        for image in retired {
            let _ = window.drop_image(image);
        }
        #[cfg(feature = "script")]
        let animating_scroll = self.step_smooth_scroll();
        #[cfg(not(feature = "script"))]
        let animating_scroll = false;
        if loading_static || animating_scroll {
            window.request_animation_frame();
        }
        let title = if self.tab().title.is_empty() {
            "Aero".to_owned()
        } else {
            format!("{} — Aero", self.tab().title)
        };
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
        if self.address.is_some() && !self.address_focus.is_focused(window) {
            self.address = None;
            self.suggestions.clear();
            self.suggestion = None;
        }
        let strip = self.tab_strip(cx);
        let tab_menu = self.tab_menu_view(cx);
        let suggestions = self.suggestion_list(cx);
        let find = self.find_bar(window, cx);
        let dialog = self.dialog_view(cx);
        let start = self.new_tab_page(cx);
        #[cfg(feature = "script")]
        let popup = self.popup_view(cx).or_else(|| self.context_menu_view(cx));
        #[cfg(not(feature = "script"))]
        let popup: Option<gpui::Div> = None;
        let star = matches!(self.tab().location, Location::Web(_)).then(|| {
            let bookmarked = self.bookmarks.contains(&self.tab().shown_url());
            div()
                .id("bookmark")
                .w(px(30.))
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|star| star.bg(rgb(0xeef2f7)))
                .text_color(rgb(if bookmarked { 0x1d4f91 } else { 0x6b7684 }))
                .child(if bookmarked { "★" } else { "☆" })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_bookmark();
                    cx.notify();
                }))
        });
        let zoom = self.tab().zoom;
        let zoom_badge = (zoom != 1.).then(|| {
            div()
                .id("zoom")
                .px_2()
                .py_1()
                .rounded(px(4.))
                .text_sm()
                .text_color(rgb(0x4a5563))
                .cursor_pointer()
                .hover(|badge| badge.bg(rgb(0xeef2f7)))
                .child(format!("{}%", (zoom * 100.).round()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.zoom(0);
                    cx.notify();
                }))
        });
        let surface = self
            .web_surface(cx)
            .children(start)
            .children(find)
            .children(popup)
            .children(dialog);
        let session = self.session();
        if session != self.saved_session {
            let to_save = session.clone();
            cx.background_executor()
                .spawn(async move {
                    to_save.save();
                })
                .detach();
            self.saved_session = session;
        }
        let address = self.address_bar(window, cx);
        let button = |id: &'static str, label: &'static str, enabled: bool| {
            div()
                .id(id)
                .w(px(30.))
                .h(px(30.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(if enabled { 0x202934 } else { 0xa3acb8 }))
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .hover(|button| button.bg(rgb(0xe2e7ed)))
                })
                .child(label)
        };
        let (back, forward) = (
            !self.tab().history.is_empty(),
            !self.tab().forward.is_empty(),
        );
        div()
            .size_full()
            .capture_key_down(cx.listener(Self::shortcut))
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if this.scrollbar_drag.is_some() {
                    this.drag_scrollbar(f32::from(event.position.y) - PAGE_TOP, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.scrollbar_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(|this, _, _, cx| {
                    this.tab_mut().traverse(false);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(|this, _, _, cx| {
                    this.tab_mut().traverse(true);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .flex()
            .flex_col()
            .bg(rgb(0xeff2f5))
            .text_color(rgb(0x202934))
            .relative()
            .child(strip)
            .child(
                div()
                    .h(px(TOOLBAR))
                    .flex_none()
                    .relative()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .bg(rgb(0xffffff))
                    .border_b_1()
                    .border_color(rgb(0xd5dbe3))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if this.address.is_some() {
                                this.close_address(window);
                                cx.notify();
                            }
                        }),
                    )
                    .children(self.tab().load_progress().map(|progress| {
                        div()
                            .absolute()
                            .left_0()
                            .bottom(px(-1.))
                            .h(px(2.))
                            .w(gpui::relative(progress))
                            .bg(rgb(0x3b82f6))
                    }))
                    .child(
                        button("back", "←", back).on_click(cx.listener(|this, _, _, cx| {
                            this.tab_mut().traverse(false);
                            cx.notify();
                        })),
                    )
                    .child(button("forward", "→", forward).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.tab_mut().traverse(true);
                            cx.notify();
                        },
                    )))
                    .child(if self.tab().load_progress().is_some() {
                        button("stop", "✕", true).on_click(cx.listener(|this, _, _, cx| {
                            this.tab_mut().stop();
                            cx.notify();
                        }))
                    } else {
                        button("reload", "↻", true).on_click(cx.listener(|this, _, _, cx| {
                            this.tab_mut().reload();
                            cx.notify();
                        }))
                    })
                    .child(div().w(px(6.)))
                    .child(address)
                    .children(zoom_badge)
                    .children(star),
            )
            .child(surface)
            .children(suggestions)
            .children(tab_menu)
    }
}

/// Page zoom steps (Ctrl +/-).
const ZOOM_LEVELS: [f32; 13] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3.,
];

/// What zoom levels are kept by: the URL's host for network URLs, or full
/// file URL for local files so local documents do not share one zoom level.
fn zoom_key(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    if url.scheme() == "file" {
        return Some(url.as_str().to_owned());
    }
    Some(
        url.host_str()
            .map_or_else(|| url.scheme().to_owned(), str::to_owned),
    )
}

fn load_zooms() -> std::collections::HashMap<String, f32> {
    let Some(path) = aero::profile::directory().map(|dir| dir.join("zooms.json")) else {
        return std::collections::HashMap::new();
    };
    std::fs::read(path)
        .ok()
        .and_then(|bytes| {
            serde_json::from_slice::<std::collections::HashMap<String, f32>>(&bytes).ok()
        })
        .map(|mut map| {
            map.retain(|_, v| v.is_finite() && (0.25..=5.0).contains(v));
            map
        })
        .unwrap_or_default()
}

fn save_zooms(zooms: &std::collections::HashMap<String, f32>) {
    let Some(path) = aero::profile::directory().map(|dir| dir.join("zooms.json")) else {
        return;
    };
    let Ok(bytes) = serde_json::to_vec(zooms) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("aero-zoom-io".into())
        .spawn(move || {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        });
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

/// The tab location of an address given on the command line (or handed
/// over by another invocation), and the directory its local files load
/// from.
fn start_location(text: &str, directory: &std::path::Path) -> Result<(Location, PathBuf)> {
    if matches!(text, "about:blank" | "about:newtab") {
        return Ok((Location::Blank, directory.to_path_buf()));
    }
    if aero::net::is_network_url(text) {
        return Ok((Location::Web(text.to_owned()), directory.to_path_buf()));
    }
    let (path, suffix) = local_document(text)?;
    let path = path
        .canonicalize()
        .map_err(|error| anyhow::anyhow!("open {}: {error}", path.display()))?;
    let root = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("document has no parent"))?
        .to_path_buf();
    Ok((Location::File(path, suffix), root))
}

/// Opens the browser window. `benchmark` runs scripted pages with the
/// benchmark resource limits (local workloads such as Speedometer).
pub fn open(input: Option<PathBuf>, scripts: bool, benchmark: bool) -> Result<()> {
    anyhow::ensure!(
        !scripts || cfg!(feature = "script"),
        "rebuild with --features 'desktop script' to enable scripting"
    );
    let executable = std::env::current_exe()?.canonicalize()?;
    // The tabs to open, and the shown one: the page asked for, else the
    // last session's tabs, else a new tab.
    let directory = std::env::current_dir()?;
    let start = input
        .map(|input| start_location(&input.to_string_lossy(), &directory))
        .transpose()?;
    // A browser already running on this profile opens it instead.
    let instance = if benchmark {
        instance::Instance::Primary(None)
    } else {
        let address = match &start {
            Some((Location::File(path, suffix), _)) => {
                aero::subresource::file_url(path).unwrap_or_default() + suffix
            }
            Some((location, _)) => location.label(),
            None => String::new(),
        };
        instance::claim(&address)
    };
    let instance::Instance::Primary(handed) = instance else {
        return Ok(());
    };
    // The first page's renderer starts while the window opens.
    #[cfg(feature = "script")]
    if scripts {
        aero::live::prespawn(executable.clone(), benchmark);
    }
    let (start_tabs, start_active) = match start {
        Some(start) => (vec![start], 0),
        None => {
            let saved = session::Session::load();
            let tabs: Vec<(Location, PathBuf)> = saved
                .tabs
                .into_iter()
                .filter(|url| aero::net::is_network_url(url))
                .map(|url| (Location::Web(url), directory.clone()))
                .collect();
            if tabs.is_empty() {
                (vec![(Location::Blank, directory)], 0)
            } else {
                let active = saved.active.min(tabs.len() - 1);
                (tabs, active)
            }
        }
    };
    let fetcher = Arc::new(aero::net::Fetcher::with_profile(
        Arc::new(aero::profile::cookie_jar()),
        aero::profile::http_cache_dir(),
    ));
    let storage = aero::profile::web_storage();
    let resource_pool = aero::resources::ThreadedResourcePool::new();
    // Live pages wake the window when they have a frame or an event; one
    // pending wake is enough.
    let (wake, woken) = async_channel::bounded::<()>(1);
    let (dialogs, dialog_requests) = async_channel::unbounded::<PendingDialog>();
    let factory = TabFactory {
        executable,
        fetcher,
        storage,
        resource_pool,
        dialogs,
        scripts,
        benchmark,
        wake: Arc::new(move || {
            let _ = wake.try_send(());
        }),
    };
    let mut start = Some((factory, start_tabs, start_active));
    let mut handed = handed;
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1100.), px(800.)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    // Matches the desktop entry (scripts/install-desktop.sh).
                    app_id: Some("aero".into()),
                    ..Default::default()
                },
                |window, cx| {
                    let (factory, start_tabs, start_active) = start.take().expect("one window");
                    let browser = cx.new(|cx| {
                        cx.spawn(async move |this, cx| {
                            // Events (navigations, failures) are acted on here,
                            // not only when the window next paints: a covered or
                            // hidden window gets no frames, and its page would
                            // never follow a link.
                            while woken.recv().await.is_ok() {
                                let driven = this.update(cx, |this: &mut Browser, cx| {
                                    this.drive_tabs(cx);
                                    this.just_drove = true;
                                    cx.notify();
                                });
                                if driven.is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                        cx.spawn(async move |this, cx| {
                            while let Ok(dialog) = dialog_requests.recv().await {
                                let shown = this.update(cx, |this: &mut Browser, cx| {
                                    let key = (dialog.tab, dialog.epoch);
                                    if this.suppressed_dialogs.contains(&key) {
                                        let _ = dialog.reply.send(aero::dialog::Answer {
                                            accepted: false,
                                            value: String::new(),
                                        });
                                        return;
                                    }
                                    *this.dialog_counts.entry(key).or_insert(0) += 1;
                                    this.next_id += 1;
                                    this.dialogs.push(PendingDialog {
                                        id: this.next_id,
                                        ..dialog
                                    });
                                    cx.notify();
                                });
                                if shown.is_err() {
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
                                    let tab = this.tab();
                                    let hung = tab.failed_epoch != Some(tab.epoch)
                                        && this.active_dialog().is_none()
                                        && tab.page_hung();
                                    if hung != tab.hung {
                                        cx.notify();
                                    }
                                });
                                if alive.is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                        let mut browser = Browser {
                            tabs: Vec::new(),
                            active: 0,
                            closed: Vec::new(),
                            next_id: 0,
                            factory,
                            retired: Vec::new(),
                            focus: cx.focus_handle(),
                            address_focus: cx.focus_handle(),
                            address: None,
                            address_typed: None,
                            find: None,
                            find_focus: cx.focus_handle(),
                            saved_session: session::Session::default(),
                            window_title: String::new(),
                            zooms: load_zooms(),
                            shown_popup: None,
                            popup_highlight: 0,
                            popup_scroll: gpui::ScrollHandle::new(),
                            popup_typeahead: (String::new(), std::time::Instant::now()),
                            popup_focus: cx.focus_handle(),
                            menu_highlight: None,
                            tab_menu: None,
                            dialogs: Vec::new(),
                            shown_dialog: None,
                            dialog_edit: address::LineEdit::default(),
                            dialog_focus: cx.focus_handle(),
                            dialog_suppress_checked: false,
                            dialog_counts: std::collections::HashMap::new(),
                            suppressed_dialogs: std::collections::HashSet::new(),
                            just_drove: false,
                            history: history::History::profile(),
                            bookmarks: bookmarks::Bookmarks::profile(),
                            suggestions: Vec::new(),
                            suggestion: None,
                            downloads: Vec::new(),
                            scrollbar_drag: None,
                            #[cfg(feature = "script")]
                            smooth_scroll: None,
                        };
                        // Preserve restored tab order; only the active tab loads eagerly.
                        for (location, root) in start_tabs {
                            browser.add_deferred_tab(location, root);
                        }
                        browser.active = start_active.min(browser.tabs.len().saturating_sub(1));
                        browser.load_deferred();
                        browser.saved_session = browser.session();
                        browser
                    });
                    let focus = browser.read(cx).focus.clone();
                    window.focus(&focus);
                    browser
                },
            )
            .expect("open Aero window");
        // Addresses later invocations hand over open in new tabs here.
        if let Some(handed) = handed.take() {
            cx.spawn(async move |cx| {
                while let Ok(address) = handed.recv().await {
                    let opened = window.update(cx, |browser, window, cx| {
                        browser.open_handed(&address, window);
                        window.activate_window();
                        cx.notify();
                    });
                    if opened.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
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
