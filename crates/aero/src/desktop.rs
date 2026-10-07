//! Browser controls host one raster WebSurface; no DOM nodes become GPUI views.
use aero::{
    page::{PageFetch, PageRenderer},
    protocol::{self, RenderRequest},
    render::DisplayList,
};
use anyhow::Result;
use gpui::{
    App, Application, Bounds, Context, MouseButton, RenderImage, Window, WindowBounds,
    WindowOptions, div, img, prelude::*, px, rgb, size,
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

const TOOLBAR: f32 = 52.;

/// What a browser tab shows.
#[derive(Clone, Debug, PartialEq)]
enum Location {
    /// A local file; it and its links stay inside `Browser::root`.
    File(PathBuf),
    /// An `http(s):` URL, fetched in this process (`aero::net`).
    Web(String),
}

impl Location {
    fn label(&self) -> String {
        match self {
            Location::File(path) => format!("file://{}", path.display()),
            Location::Web(url) => url.clone(),
        }
    }
}


struct Browser {
    executable: PathBuf,
    root: PathBuf,
    location: Location,
    history: Vec<Location>,
    fetcher: Arc<aero::net::Fetcher>,
    navigation: aero::navigation::NavigationLoader,
    document: Option<aero::navigation::DocumentLoad>,
    epoch: u64,
    scroll: f32,
    viewport: (u32, u32),
    requested: Option<(u64, u32, u32, u32, u64)>,
    pending: bool,
    loading_resources: bool,
    failed_epoch: Option<u64>,
    image: Option<Arc<RenderImage>>,
    list: Option<DisplayList>,
    presented_scroll: f32,
    presented_height: f32,
    pressed: Option<(u64, Option<aero::dom::NodeId>)>,
    clicks: Vec<SurfaceClick>,
    status: String,
    renderer: Arc<Mutex<Option<PageRenderer>>>,
    resource_pool: aero::resources::ThreadedResourcePool,
    scripts: bool,
    clock: std::time::Instant,
}

struct SurfaceClick {
    node: Option<aero::dom::NodeId>,
    x: f32,
    y: f32,
}
struct FrameUpdate {
    pixels: Option<(protocol::Frame, Arc<RenderImage>)>,
    href: Option<String>,
    input_errors: Vec<String>,
    loading_resources: bool,
}


impl Browser {
    fn navigate(&mut self, location: Location, remember: bool) -> Result<()> {
        let location = match location {
            Location::File(path) => {
                let path = path.canonicalize()?;
                anyhow::ensure!(
                    path.starts_with(&self.root) && path.is_file(),
                    "local links must stay inside {}",
                    self.root.display()
                );
                Location::File(path)
            }
            web => web,
        };
        let epoch = self.epoch.checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("navigation epochs exhausted"))?;
        let document = self.navigation.navigate(
            epoch,
            match &location {
                Location::Web(url) => Some(url.as_str()),
                Location::File(_) => None,
            },
        )?;
        if remember {
            self.history.push(self.location.clone());
        }
        self.location = location;
        self.epoch = epoch;
        self.document = document;
        self.pending = false;
        self.loading_resources = false;
        self.requested = None;
        self.failed_epoch = None;
        self.scroll = 0.;
        self.pressed = None;
        self.clicks.clear();
        self.list = None;
        self.image = None;
        self.status = "Loading…".into();
        Ok(())
    }

    /// The current document's URL (after redirects, for web pages).
    fn document_url(&self) -> Option<url::Url> {
        match &self.location {
            Location::File(path) => url::Url::from_file_path(path).ok(),
            Location::Web(url) => {
                let fetched = self.document.as_ref()
                    .and_then(|load| load.poll().ok().flatten())
                    .map(|document| document.url.clone());
                url::Url::parse(fetched.as_deref().unwrap_or(url)).ok()
            }
        }
    }

    fn follow_link(&mut self, href: String) {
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
                self.status = "In-page anchors are not supported yet".into();
                return;
            }
        }
        let next = match target.scheme() {
            "http" | "https" => Location::Web(target.into()),
            // Web pages never open local files.
            "file" if matches!(self.location, Location::File(_)) => match target.to_file_path() {
                Ok(path) => Location::File(path),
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
        if let Err(error) = self.navigate(next, true) {
            self.status = format!("Navigation refused: {error:#}");
        }
    }

    fn hit_target(&self, x: f32, y: f32) -> Option<aero::dom::NodeId> {
        self.list
            .as_ref()?
            .node_at(x, y, self.presented_scroll, self.presented_height)
    }

    fn request_frame(&mut self, cx: &mut Context<Self>) {
        if self.failed_epoch == Some(self.epoch) {
            return;
        }
        let key = (
            self.epoch,
            self.viewport.0,
            self.viewport.1,
            self.scroll.to_bits(),
            if self.scripts || self.loading_resources {
                self.clock.elapsed().as_millis() as u64 / 16
            } else {
                0
            },
        );
        if self.pending || self.requested == Some(key) {
            return;
        }
        self.pending = true;
        self.requested = Some(key);
        let location = self.location.clone();
        let fetcher = self.fetcher.clone();
        let document = self.document.clone();
        let navigation = self.navigation.clone();
        let scroll = self.scroll;
        let renderer = self.renderer.clone();
        let executable = self.executable.clone();
        let root = self.root.clone();
        let scripts = self.scripts;
        let resource_pool = self.resource_pool.clone();
        let clicks = std::mem::take(&mut self.clicks);
        let task = cx.background_executor().spawn(async move {
            let (html, url) = match &location {
                Location::File(path) => {
                    (super::read_html(path)?, aero::subresource::file_url(path))
                }
                Location::Web(_) => {
                    let load = document.as_ref()
                        .ok_or_else(|| anyhow::anyhow!("missing document load"))?;
                    anyhow::ensure!(load.epoch() == key.0, "stale document load");
                    let document = load.wait()?;
                    (document.html.clone(), Some(document.url.clone()))
                }
            };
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
                *owner = Some(PageRenderer::new(
                    &executable,
                    scripts,
                    resource_pool,
                )?);
            }
            let mut input_errors = Vec::new();
            // Owned by this navigation's loader; no renderer-side I/O or
            // mutable borrowing of the GPUI window crosses fetch workers.
            let fetch: PageFetch = Arc::new(move |url| match &location {
                Location::File(_) => aero::subresource::fetch_local(&root, url),
                Location::Web(_) if aero::net::is_network_url(url) => fetcher.fetch_resource(url),
                Location::Web(_) => None,
            });
            for click in clicks {
                match owner.as_mut().unwrap().click(key.0, click.node, click.x, click.y) {
                    Ok(Some(href)) => {
                        return Ok(FrameUpdate {
                            pixels: None,
                            href: Some(href),
                            input_errors,
                            loading_resources: false,
                        });
                    }
                    Ok(None) => {}
                    Err(error) => input_errors.push(format!("Input refused: {error:#}")),
                }
            }
            let result = owner
                .as_mut()
                .unwrap()
                .render(key.0, &mut request, &fetch);
            if result.is_err() {
                *owner = None;
            }
            let frame = result?;
            let loading_resources = owner.as_ref().is_some_and(PageRenderer::resources_loading);
            drop(owner);
            let Some(frame) = frame else {
                return Ok(FrameUpdate {
                    pixels: None,
                    href: None,
                    input_errors,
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
                href: None,
                input_errors,
                loading_resources,
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.epoch == key.0 {
                    this.pending = false;
                    match result {
                        Ok(update) => {
                            this.loading_resources = update.loading_resources;
                            if let Some((frame, image)) = update.pixels {
                                this.status = format!(
                                    "{} nodes · {} paint items · development build",
                                    frame.timings.nodes, frame.timings.display_items
                                );
                                this.list = Some(frame.display_list);
                                this.image = Some(image);
                                this.presented_scroll = scroll;
                                this.presented_height = key.2 as f32;
                            }
                            if let Some(error) = update.input_errors.last() {
                                this.status.clone_from(error);
                            }
                            if let Some(href) = update.href {
                                this.follow_link(href);
                            }
                        }
                        Err(error) => {
                            this.failed_epoch = Some(key.0);
                            this.status = format!("Load failed: {error:#}");
                            this.image = None;
                            this.list = None;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bounds = window.viewport_size();
        self.viewport = (
            f32::from(bounds.width).clamp(64., 4096.) as u32,
            (f32::from(bounds.height) - TOOLBAR - 28.).clamp(1., 4096.) as u32,
        );
        self.request_frame(cx);
        if (self.scripts || self.loading_resources) && self.failed_epoch != Some(self.epoch) {
            window.request_animation_frame();
        }
        let surface = div()
            .id("web-surface")
            .w_full()
            .flex_1()
            .overflow_hidden()
            .bg(rgb(0xffffff))
            .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, cx| {
                let maximum = this
                    .list
                    .as_ref()
                    .map_or(0., |l| (l.content_height - this.viewport.1 as f32).max(0.));
                this.scroll = (this.scroll - f32::from(event.delta.pixel_delta(px(24.)).y))
                    .clamp(0., maximum);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    let x = f32::from(event.position.x);
                    let y = f32::from(event.position.y) - TOOLBAR;
                    if this.scripts {
                        if this.list.is_some() {
                            this.pressed = Some((this.epoch, this.hit_target(x, y)));
                        }
                    } else if let Some(href) = this
                        .list
                        .as_ref()
                        .and_then(|l| l.link_at(x, y + this.presented_scroll))
                        .map(str::to_owned)
                    {
                        this.follow_link(href);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, _, cx| {
                    if !this.scripts {
                        return;
                    }
                    let x = f32::from(event.position.x);
                    let y = f32::from(event.position.y) - TOOLBAR;
                    let node = this.hit_target(x, y);
                    if this.pressed.take() == Some((this.epoch, node)) && this.clicks.len() < 256 {
                        // Queue input before the next frame. A navigation clears remaining
                        // input, and renderer-side connectivity checks reject detached hits.
                        this.clicks.push(SurfaceClick { node, x, y });
                        this.requested = None;
                        cx.notify();
                    }
                }),
            )
            .children(self.image.as_ref().map(|image| {
                img(image.clone())
                    .w(px(self.viewport.0 as f32))
                    .h(px(self.viewport.1 as f32))
            }));
        div()
            .size_full()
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
                                if let Some(location) = this.history.last().cloned() {
                                    match this.navigate(location, false) {
                                        Ok(()) => {
                                            this.history.pop();
                                        }
                                        Err(e) => this.status = e.to_string(),
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("reload")
                            .cursor_pointer()
                            .child("↻")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let scroll = this.scroll;
                                match this.navigate(this.location.clone(), false) {
                                    Ok(()) => this.scroll = scroll,
                                    Err(error) => this.status = format!("Reload failed: {error:#}"),
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().font_weight(gpui::FontWeight::BOLD).child("Aero"))
                    .child(
                        div()
                            .flex_1()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0xffffff))
                            .truncate()
                            .child(self.location.label()),
                    ),
            )
            .child(surface)
            .child(
                div()
                    .h(px(28.))
                    .flex_none()
                    .px_3()
                    .text_xs()
                    .flex()
                    .items_center()
                    .child(self.status.clone()),
            )
    }
}

pub fn open(input: PathBuf, scripts: bool) -> Result<()> {
    anyhow::ensure!(
        !scripts || cfg!(feature = "script"),
        "rebuild with --features 'desktop script' to enable scripting"
    );
    let executable = std::env::current_exe()?.canonicalize()?;
    let text = input.to_string_lossy().into_owned();
    let (location, root) = if aero::net::is_network_url(&text) {
        (Location::Web(text), std::env::current_dir()?)
    } else {
        let path = input.canonicalize()?;
        let root = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("document has no parent"))?
            .to_path_buf();
        (Location::File(path), root)
    };
    let fetcher = Arc::new(aero::net::Fetcher::new());
    let navigation = aero::navigation::NavigationLoader::http(Arc::clone(&fetcher));
    let document = navigation.navigate(
        1,
        match &location {
            Location::Web(url) => Some(url.as_str()),
            Location::File(_) => None,
        },
    )?;
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1000.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| Browser {
                    executable,
                    scripts,
                    clock: std::time::Instant::now(),
                    root,
                    location,
                    history: Vec::new(),
                    fetcher,
                    navigation,
                    document,
                    epoch: 1,
                    scroll: 0.,
                    viewport: (1000, 680),
                    requested: None,
                    pending: false,
                    loading_resources: false,
                    failed_epoch: None,
                    image: None,
                    list: None,
                    presented_scroll: 0.,
                    presented_height: 680.,
                    pressed: None,
                    clicks: Vec::new(),
                    status: "Loading…".into(),
                    renderer: Arc::new(Mutex::new(None)),
                    resource_pool: aero::resources::ThreadedResourcePool::new(),
                })
            },
        )
        .expect("open Aero window");
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    Ok(())
}
