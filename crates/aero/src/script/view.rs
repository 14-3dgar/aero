//! Owned rendering inputs shared by script queries and retained renderer frames.
use crate::{
    protocol::{RenderRequest, Resource},
    subresource::MAX_RESOURCE_BYTES,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};

const MAX_VIEW_RESOURCES: usize = 4096;
pub(super) const MAX_VIEW_BYTES: usize = 192 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptViewport {
    pub width: u32,
    pub height: u32,
    pub scroll_y: f32,
}

impl ScriptViewport {
    pub fn validate(self) -> Result<()> {
        anyhow::ensure!(
            (64..=4096).contains(&self.width) && (1..=4096).contains(&self.height),
            "invalid viewport dimensions"
        );
        anyhow::ensure!(
            self.scroll_y.is_finite() && self.scroll_y >= 0.,
            "invalid scroll offset"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScriptView {
    pub width: u32,
    pub height: u32,
    pub scroll_y: f32,
    pub url: Option<String>,
    pub resources: Vec<Resource>,
}

impl Default for ScriptView {
    fn default() -> Self {
        Self {
            width: 800,
            height: 600,
            scroll_y: 0.,
            url: None,
            resources: Vec::new(),
        }
    }
}

impl ScriptView {
    pub fn validate(&self) -> Result<()> {
        self.viewport().validate()?;
        validate_resources(&self.resources)?;
        Ok(())
    }

    pub fn viewport(&self) -> ScriptViewport {
        ScriptViewport {
            width: self.width,
            height: self.height,
            scroll_y: self.scroll_y,
        }
    }

    pub(super) fn device(&self) -> aero_style::Device {
        aero_style::Device {
            viewport_width: self.width as f32,
            viewport_height: self.height as f32,
            ..Default::default()
        }
    }
}

fn validate_resources(resources: &[Resource]) -> Result<usize> {
    anyhow::ensure!(
        resources.len() <= MAX_VIEW_RESOURCES,
        "script view resource count exceeds limit"
    );
    let mut bytes = 0usize;
    let mut urls = std::collections::HashSet::new();
    for resource in resources {
        anyhow::ensure!(
            urls.insert(&resource.url),
            "duplicate script view resource URL"
        );
        let size = resource.bytes.as_ref().map_or(0, Vec::len);
        anyhow::ensure!(
            size <= MAX_RESOURCE_BYTES as usize,
            "script view resource exceeds byte limit"
        );
        bytes = bytes
            .checked_add(size)
            .ok_or_else(|| anyhow::anyhow!("script view resource bytes overflow"))?;
    }
    anyhow::ensure!(
        bytes <= MAX_VIEW_BYTES,
        "script view resources exceed cumulative byte limit"
    );
    Ok(bytes)
}

pub(super) struct ViewState {
    pub inputs: ScriptView,
    pub generation: u64,
    /// Bumped when the URL or the resources change (not the viewport): kept
    /// layout results stay valid across scrolling.
    pub resource_generation: u64,
    /// The base URL an about:blank or about:srcdoc child document inherits
    /// from its creator (subresources resolve against it, not the URL).
    pub fallback_base: Option<String>,
    /// The inputs of the last stylesheet pass (document version, resource
    /// generation, viewport) and whether a parser stylesheet blocked then.
    style_sync: Option<((u64, u64, u32, u32), bool)>,
    /// Set once the document could render with a body and no blocking
    /// stylesheet pending: later parser stylesheets no longer hold back
    /// painting (only scripts).
    rendering: bool,
    /// The URL each stylesheet link fired `load`/`error` for (a link fires
    /// again when its URL changes).
    link_events: std::collections::HashMap<crate::dom::NodeId, String>,
    url_locked: bool,
    resource_bytes: usize,
    /// Subresources a child frame document's last paint lacked: the browser
    /// fetches them for the top-level view, which passes them on.
    pub requested: Vec<String>,
    /// Cached `image_load` results keyed by `(node, node_touched, parent_touched)`,
    /// invalidated when `(resource_generation, sheet_epoch, viewport_width)` changes.
    image_load_key: (u64, u64, u32),
    image_loads: aero_style::FxHashMap<(crate::dom::NodeId, u64, u64), crate::render::ImageLoad>,
}

impl ViewState {
    pub fn new(inputs: ScriptView) -> Result<Self> {
        inputs.validate()?;
        Ok(Self {
            url_locked: inputs.url.is_some(),
            resource_bytes: inputs
                .resources
                .iter()
                .map(|r| r.bytes.as_ref().map_or(0, Vec::len))
                .sum(),
            inputs,
            generation: 0,
            resource_generation: 0,
            fallback_base: None,
            style_sync: None,
            rendering: false,
            link_events: std::collections::HashMap::new(),
            requested: Vec::new(),
            image_load_key: (u64::MAX, u64::MAX, u32::MAX),
            image_loads: Default::default(),
        })
    }

    pub fn image_load(
        &mut self,
        document: &crate::dom::Document,
        node: crate::dom::NodeId,
    ) -> crate::render::ImageLoad {
        let env_key = (
            self.resource_generation,
            document.sheet_epoch(),
            self.inputs.width,
        );
        if self.image_load_key != env_key {
            self.image_loads.clear();
            self.image_load_key = env_key;
        }
        let parent_touched = document
            .get(node)
            .and_then(|n| n.parent)
            .map_or(0, |p| document.touched(p));
        let key = (node, document.touched(node), parent_touched);
        if let Some(cached) = self.image_loads.get(&key) {
            return cached.clone();
        }
        let url = self
            .inputs
            .url
            .as_deref()
            .or(self.fallback_base.as_deref());
        let load = crate::render::image_load(
            document,
            node,
            &self.inputs.resources,
            url,
            self.inputs.width as f32,
        );
        if self.image_loads.len() > 2048 {
            self.image_loads.clear();
        }
        self.image_loads.insert(key, load.clone());
        load
    }

    /// Whether painting waits for parser-inserted stylesheets still loading
    /// (render-blocking, as in browsers: no flash of unstyled content).
    /// Rendering starts for good once the document has a body and nothing
    /// blocks.
    pub fn render_blocked(&mut self, has_body: impl FnOnce() -> bool) -> bool {
        if self.rendering {
            return false;
        }
        let blocking = self.style_sync.is_some_and(|(_, blocking)| blocking);
        if !blocking && has_body() {
            self.rendering = true;
        }
        blocking
    }

    /// The URL the document's subresources resolve against (before any
    /// `<base href>`).
    pub fn resource_url(&self) -> Option<&str> {
        self.fallback_base.as_deref().or(self.inputs.url.as_deref())
    }

    // Validate prospective count/bytes before touching the live resource set.
    pub fn supply(&mut self, resource: Resource) -> Result<()> {
        let index = self
            .inputs
            .resources
            .iter()
            .position(|r| r.url == resource.url);
        let size = resource.bytes.as_ref().map_or(0, Vec::len);
        anyhow::ensure!(
            size <= MAX_RESOURCE_BYTES as usize,
            "script view resource exceeds byte limit"
        );
        anyhow::ensure!(
            index.is_some() || self.inputs.resources.len() < MAX_VIEW_RESOURCES,
            "script view resource count exceeds limit"
        );
        let previous = index.map_or(0, |i| {
            self.inputs.resources[i].bytes.as_ref().map_or(0, Vec::len)
        });
        let total = (self.resource_bytes - previous)
            .checked_add(size)
            .ok_or_else(|| anyhow::anyhow!("script view resource bytes overflow"))?;
        anyhow::ensure!(
            total <= MAX_VIEW_BYTES,
            "script view resources exceed cumulative byte limit"
        );
        if let Some(index) = index {
            if self.inputs.resources[index].bytes == resource.bytes {
                return Ok(());
            }
            self.inputs.resources[index] = resource;
        } else {
            self.inputs.resources.push(resource);
        }
        self.resource_bytes = total;
        self.generation = self.generation.saturating_add(1);
        self.resource_generation = self.resource_generation.saturating_add(1);
        Ok(())
    }

    /// Layouts do not depend on the scroll offset (frames and hit tests
    /// apply it), so scrolling alone keeps the view's generation.
    pub fn viewport(&mut self, viewport: ScriptViewport) -> Result<()> {
        viewport.validate()?;
        self.inputs.scroll_y = viewport.scroll_y;
        if viewport.width != self.inputs.width || viewport.height != self.inputs.height {
            self.inputs.width = viewport.width;
            self.inputs.height = viewport.height;
            self.generation = self.generation.saturating_add(1);
        }
        Ok(())
    }

    /// Applies a frame request: its viewport, and its resources merged into
    /// the retained ones (a request carries only new or changed resources).
    /// Resources past the view's count or byte limits are skipped: the page
    /// renders without them.
    pub fn render_inputs(&mut self, request: &RenderRequest) -> Result<()> {
        validate_resources(&request.resources)?;
        let viewport = ScriptViewport {
            width: request.width,
            height: request.height,
            scroll_y: request.scroll_y,
        };
        viewport.validate()?;
        // Legacy opens supplied no document URL. Their first valid frame may
        // establish it; subsequent frames cannot change document identity.
        if self.url_locked {
            anyhow::ensure!(
                request.url == self.inputs.url,
                "render URL differs from the script document URL"
            );
        }
        let mut content = !self.url_locked && request.url != self.inputs.url;
        for resource in &request.resources {
            let size = resource.bytes.as_ref().map_or(0, Vec::len);
            if size > MAX_RESOURCE_BYTES as usize {
                continue;
            }
            match self
                .inputs
                .resources
                .iter()
                .position(|r| r.url == resource.url)
            {
                Some(index) => {
                    let old = &self.inputs.resources[index];
                    if old.bytes == resource.bytes {
                        continue;
                    }
                    let rest = self.resource_bytes - old.bytes.as_ref().map_or(0, Vec::len);
                    if rest + size > MAX_VIEW_BYTES {
                        continue;
                    }
                    self.resource_bytes = rest + size;
                    self.inputs.resources[index] = resource.clone();
                }
                None => {
                    if self.inputs.resources.len() >= MAX_VIEW_RESOURCES
                        || self.resource_bytes + size > MAX_VIEW_BYTES
                    {
                        continue;
                    }
                    self.resource_bytes += size;
                    self.inputs.resources.push(resource.clone());
                }
            }
            content = true;
        }
        if !self.url_locked {
            self.inputs.url = request.url.clone();
        }
        self.inputs.scroll_y = request.scroll_y;
        let changed =
            content || request.width != self.inputs.width || request.height != self.inputs.height;
        self.inputs.width = request.width;
        self.inputs.height = request.height;
        if content {
            self.resource_generation = self.resource_generation.saturating_add(1);
        }
        if changed {
            self.generation = self.generation.saturating_add(1);
        }
        self.url_locked = true;
        Ok(())
    }
}

/// Discovery borrows are released before any owned resource job is started.
pub(super) fn missing_styles(
    document: &std::rc::Rc<std::cell::RefCell<crate::dom::Document>>,
    view: &std::rc::Rc<std::cell::RefCell<ViewState>>,
) -> Vec<String> {
    let document = document.borrow();
    let view = view.borrow();
    let mut resources =
        crate::subresource::Subresources::new(view.resource_url(), &view.inputs.resources);
    crate::style::discover_stylesheet_resources(&document, view.inputs.device(), &mut resources);
    resources.into_missing()
}

/// Preload link URLs of the document not yet among the view's resources:
/// when the host supplies stylesheets (`start` false below), paint reports
/// them with the other missing resources so they load too.
pub(super) fn missing_preloads(
    document: &std::rc::Rc<std::cell::RefCell<crate::dom::Document>>,
    view: &std::rc::Rc<std::cell::RefCell<ViewState>>,
) -> Vec<String> {
    let (Ok(document), Ok(view)) = (document.try_borrow(), view.try_borrow()) else {
        return Vec::new();
    };
    let resources =
        crate::subresource::Subresources::new(view.resource_url(), &view.inputs.resources);
    crate::style::preload_links(&document)
        .into_iter()
        .filter_map(|(_, href)| resources.resolve(&href, None))
        .filter(|url| url.scheme() != "data")
        .map(|url| url.to_string())
        .filter(|url| !view.inputs.resources.iter().any(|r| &r.url == url))
        .collect()
}

/// Supplies `realm`'s completed stylesheets to its view, starts the ones its
/// document now depends on (cancelling those it no longer does) unless
/// `start` is false (the host supplies them as render inputs), and queues
/// the `load`/`error` events of links whose sheets are in. True while a
/// parser-inserted stylesheet blocks scripts.
pub(super) fn synchronize_async_styles(
    scheduler: &mut super::scheduling::Scheduler<'_>,
    realm: usize,
    start: bool,
    document: &std::rc::Rc<std::cell::RefCell<crate::dom::Document>>,
    view: &std::rc::Rc<std::cell::RefCell<ViewState>>,
) -> Result<bool> {
    while let Some(resource) = scheduler.take_style(realm) {
        view.borrow_mut().supply(resource)?;
    }
    // Nothing that decides the sheets changed: no DOM mutation, resource or
    // viewport change since the last pass.
    let key = {
        let view = view.borrow();
        (
            document.borrow().version(),
            view.generation,
            view.inputs.width,
            view.inputs.height,
        )
    };
    if let Some((last, blocking)) = view.borrow().style_sync
        && last == key
    {
        return Ok(blocking);
    }
    let (active, blocking, events) = {
        let document = document.borrow();
        let view = view.borrow();
        let mut resources =
            crate::subresource::Subresources::new(view.resource_url(), &view.inputs.resources);
        let mut active = std::collections::HashSet::new();
        let mut blocking = false;
        let mut events = Vec::new();
        for (node, urls) in
            crate::style::stylesheet_dependencies(&document, view.inputs.device(), &mut resources)
        {
            let crate::dom::NodeKind::Element(element) = &document.node(node).kind else {
                continue;
            };
            blocking |= element.parser_stylesheet && !urls.is_empty();
            if urls.is_empty()
                && &*element.name.local == "link"
                && let Some(url) = element
                    .attr("href")
                    .and_then(|href| resources.resolve(href, None))
            {
                // The sheet and its imports are in: `load`, or `error` when
                // the link's own fetch failed.
                let loaded = if url.scheme() == "data" {
                    crate::subresource::decode_data_url(url.as_str()).is_some()
                } else {
                    view.inputs
                        .resources
                        .iter()
                        .any(|r| r.url == url.as_str() && r.bytes.is_some())
                };
                events.push((node, url.to_string(), loaded));
            }
            active.extend(urls);
        }
        // Preload links fetch with the sheets and fire their event once
        // their resource is in (never render-blocking).
        for (node, href) in crate::style::preload_links(&document) {
            let Some(url) = resources.resolve(&href, None) else {
                continue;
            };
            if url.scheme() == "data" {
                let loaded = crate::subresource::decode_data_url(url.as_str()).is_some();
                events.push((node, url.to_string(), loaded));
                continue;
            }
            match view.inputs.resources.iter().find(|r| r.url == url.as_str()) {
                Some(resource) => events.push((node, url.to_string(), resource.bytes.is_some())),
                None => {
                    active.insert(url.to_string());
                }
            }
        }
        (active, blocking, events)
    };
    {
        let mut view = view.borrow_mut();
        let fired = std::mem::take(&mut view.link_events);
        for (node, url, loaded) in events {
            if fired.get(&node) != Some(&url) {
                scheduler.queue_style_event(realm, node, loaded);
            }
            view.link_events.insert(node, url);
        }
        view.style_sync = Some((key, blocking));
    }
    if !start {
        return Ok(blocking);
    }
    scheduler.retain_styles(realm, &active);
    let mut urls: Vec<_> = active.into_iter().collect();
    urls.sort();
    scheduler.start_styles(realm, urls)?;
    Ok(blocking)
}

/// Resolve parsed stylesheet links/imports before preparing a classic script.
/// Resource I/O happens only after releasing both DOM and view borrows.
/// The style parser limits import nesting to four, so six discovery rounds cover
/// the root link, every accepted import level and the final no-missing pass.
pub(super) fn synchronize_styles(
    document: &std::rc::Rc<std::cell::RefCell<crate::dom::Document>>,
    view: &std::rc::Rc<std::cell::RefCell<ViewState>>,
    loader: Option<&mut super::ScriptLoader<'_>>,
) -> Result<()> {
    let Some(loader) = loader else {
        return Ok(());
    };
    for _ in 0..6 {
        let missing = missing_styles(document, view);
        if missing.is_empty() {
            return Ok(());
        }
        for url in missing {
            let bytes = loader(&url)?;
            view.borrow_mut().supply(Resource { url, bytes })?;
        }
    }
    anyhow::bail!("stylesheet resource discovery exceeded round limit")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_inputs_do_not_change_the_live_view() {
        let mut state = ViewState::new(ScriptView::default()).unwrap();
        state
            .supply(Resource {
                url: "file:///style.css".into(),
                bytes: Some(b"body{color:red}".to_vec()),
            })
            .unwrap();
        let generation = state.generation;
        assert!(
            state
                .supply(Resource {
                    url: "file:///big.css".into(),
                    bytes: Some(vec![0; MAX_RESOURCE_BYTES as usize + 1])
                })
                .is_err()
        );
        assert_eq!(state.inputs.resources.len(), 1);
        assert_eq!(state.generation, generation);
        let request = RenderRequest {
            version: crate::protocol::VERSION,
            request_id: 1,
            html: Vec::new(),
            width: 0,
            height: 600,
            scroll_y: 0.,
            url: None,
            resources: Vec::new(),
            discovery_only: false,
            diagnostics: false,
        };
        assert!(state.render_inputs(&request).is_err());
        assert_eq!(state.inputs.width, 800);
        assert_eq!(state.generation, generation);
    }

    #[test]
    fn resource_caps_are_atomic_and_replacements_release_byte_capacity() {
        let mut state = ViewState::new(ScriptView {
            resources: (0..MAX_VIEW_RESOURCES)
                .map(|i| Resource {
                    url: format!("file:///{i}.css"),
                    bytes: None,
                })
                .collect(),
            ..Default::default()
        })
        .unwrap();
        assert!(
            state
                .supply(Resource {
                    url: "file:///extra.css".into(),
                    bytes: None
                })
                .is_err()
        );
        assert_eq!(state.generation, 0);
        state
            .supply(Resource {
                url: "file:///0.css".into(),
                bytes: Some(b"body{}".to_vec()),
            })
            .unwrap();
        assert_eq!(state.inputs.resources.len(), MAX_VIEW_RESOURCES);
        assert_eq!(state.generation, 1);
        state
            .supply(Resource {
                url: "file:///0.css".into(),
                bytes: Some(b"body{}".to_vec()),
            })
            .unwrap();
        assert_eq!(state.generation, 1);

        // Enough full-size resources to fill the byte budget.
        let full = MAX_VIEW_BYTES / MAX_RESOURCE_BYTES as usize;
        assert_eq!(full * MAX_RESOURCE_BYTES as usize, MAX_VIEW_BYTES);
        let mut state = ViewState::new(ScriptView {
            resources: std::iter::once("one".to_owned())
                .chain((1..full).map(|i| format!("full{i}")))
                .map(|name| Resource {
                    url: format!("file:///{name}.css"),
                    bytes: Some(vec![0; MAX_RESOURCE_BYTES as usize]),
                })
                .collect(),
            ..Default::default()
        })
        .unwrap();
        assert!(
            state
                .supply(Resource {
                    url: "file:///three.css".into(),
                    bytes: Some(vec![0])
                })
                .is_err()
        );
        assert_eq!(state.inputs.resources.len(), full);
        assert_eq!(state.generation, 0);
        state
            .supply(Resource {
                url: "file:///one.css".into(),
                bytes: None,
            })
            .unwrap();
        state
            .supply(Resource {
                url: "file:///three.css".into(),
                bytes: Some(vec![0; MAX_RESOURCE_BYTES as usize]),
            })
            .unwrap();
        assert_eq!(state.resource_bytes, MAX_VIEW_BYTES);
        assert_eq!(state.generation, 2);
    }

    #[test]
    fn stylesheet_discovery_releases_borrows_and_retains_approved_imports() {
        use std::{cell::RefCell, rc::Rc};
        let document = Rc::new(RefCell::new(
            crate::parser::parse(
                b"<!doctype html><link rel=stylesheet href=main.css><div id=box></div>",
            )
            .unwrap(),
        ));
        let view = Rc::new(RefCell::new(
            ViewState::new(ScriptView {
                width: 320,
                url: Some("file:///fixture/index.html".into()),
                resources: vec![Resource {
                    url: "file:///fixture/main.css".into(),
                    bytes: Some(b"@import 'nested.css'; #box {width:123px}".to_vec()),
                }],
                ..Default::default()
            })
            .unwrap(),
        ));
        let mut fetched = Vec::new();
        synchronize_styles(
            &document,
            &view,
            Some(&mut |url| {
                assert!(document.try_borrow_mut().is_ok());
                assert!(view.try_borrow_mut().is_ok());
                fetched.push(url.to_owned());
                Ok(Some(
                    b"@import 'main.css'; @media (max-width: 400px) {#box {height:45px}}".to_vec(),
                ))
            }),
        )
        .unwrap();
        assert_eq!(fetched, ["file:///fixture/nested.css"]);
        synchronize_styles(
            &document,
            &view,
            Some(&mut |_| panic!("cached styles requested again")),
        )
        .unwrap();
        let document = document.borrow();
        let view = view.borrow();
        let mut resources = crate::subresource::Subresources::new(
            view.inputs.url.as_deref(),
            &view.inputs.resources,
        );
        let styled =
            crate::style::style_document_with(&document, view.inputs.device(), &mut resources)
                .unwrap();
        let element =
            crate::style::DomElement::new(&document, document.get_element_by_id("box").unwrap())
                .unwrap();
        assert_eq!(
            styled.tree.styles[&element].serialize(aero_style::LonghandId::Width),
            "123px"
        );
        assert_eq!(
            styled.tree.styles[&element].serialize(aero_style::LonghandId::Height),
            "45px"
        );
        assert!(resources.into_missing().is_empty());
    }
}
