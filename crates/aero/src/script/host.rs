//! The agent: every document and realm of one renderer session. A slab of
//! document entries (one per realm: its document arena, view, observation
//! cache, loader state and rooted global) shares one handle table, so a
//! handle names a node in any realm (its `NodeId` carries the arena id).
//! Natives find the calling realm through a reserved slot on its global.
use crate::dom::{
    Document, NodeId, NodeKind,
    mutation::{Mutation, ObserverOptions},
};
use mozjs::gc::RootedTraceableBox;
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use mozjs::{
    context::{JSContext, RawJSContext},
    conversions::{ConversionResult, FromJSValConvertible},
    jsapi::{CallArgs, Heap, JSObject, Value},
    jsval::{StringValue, UndefinedValue},
    rooted,
    rust::{Handle, ToString},
};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    ptr::NonNull,
    rc::Rc,
};

/// Realms per agent. Node kind codes keep the realm in their low bits.
pub(super) const MAX_REALMS: usize = 1 << REALM_BITS;
pub(super) const REALM_BITS: u32 = 10;

/// One realm's document (browsing context) and its per-document state.
pub(super) struct DocEntry {
    pub(super) document: Rc<RefCell<Document>>,
    pub(super) view: Rc<RefCell<super::view::ViewState>>,
    observations: super::observation::ObservationCache,
    /// Invalidations of this document's observations that its version does
    /// not record (shadow root attachment, manual slot assignment), see
    /// `ObservationCache`.
    pub(super) epoch: u64,
    current_script: Option<NodeId>,
    external_count: usize,
    loading: bool,
    external_scripts: VecDeque<super::loading::ExternalRequest>,
    /// The realm's global, rooted while the entry lives. Set once the realm
    /// exists; Rust otherwise holds only handles.
    global: Option<RootedTraceableBox<Heap<*mut JSObject>>>,
    /// The realm that created this one (a child browsing context).
    pub(super) parent: Option<usize>,
    /// The iframe element (in the parent realm's document) whose browsing
    /// context shows this document.
    pub(super) frame: Option<NodeId>,
    /// The realm is a dedicated worker's global scope (workers.js).
    pub(super) worker: bool,
    /// The document's URL once a same-document navigation (history.pushState,
    /// a fragment navigation) changed it; the view's URL otherwise. Resource
    /// loads keep resolving against the view's URL.
    url: Option<String>,
    /// Iframe load events queued in this realm and not yet run; they delay
    /// the document's own load event.
    pub(super) frame_loads: usize,
}
impl DocEntry {
    /// The document's current URL (None for a legacy open without one).
    pub(super) fn url(&self) -> Option<String> {
        self.url
            .clone()
            .or_else(|| self.view.borrow().inputs.url.clone())
    }
    fn new(
        document: Rc<RefCell<Document>>,
        view: Rc<RefCell<super::view::ViewState>>,
        parent: Option<usize>,
    ) -> Self {
        Self {
            document,
            view,
            observations: Default::default(),
            epoch: 0,
            current_script: None,
            external_count: 0,
            loading: true,
            external_scripts: VecDeque::new(),
            global: None,
            parent,
            frame: None,
            worker: false,
            url: None,
            frame_loads: 0,
        }
    }
}

/// Node → script handle, per arena by slot index (each entry keeps the
/// generation it was made for). Adoption across arenas leaves the old node
/// naming the handle too.
#[derive(Default)]
struct HandleIndex {
    arenas: Vec<(u64, Vec<(u32, u32)>)>,
}

impl HandleIndex {
    fn slots(&self, arena: u64) -> Option<&Vec<(u32, u32)>> {
        self.arenas
            .iter()
            .find(|(id, _)| *id == arena)
            .map(|(_, slots)| slots)
    }
    fn get(&self, node: NodeId) -> Option<u32> {
        let &(generation, handle) = self.slots(node.arena())?.get(node.arena_index())?;
        (handle != 0 && generation == node.generation()).then_some(handle)
    }
    fn contains_key(&self, node: &NodeId) -> bool {
        self.get(*node).is_some()
    }
    fn remove(&mut self, node: NodeId) {
        let arena = node.arena();
        if let Some((_, slots)) = self.arenas.iter_mut().find(|(id, _)| *id == arena)
            && let Some(slot) = slots.get_mut(node.arena_index())
            && slot.0 == node.generation()
        {
            *slot = (0, 0);
        }
    }
    fn insert(&mut self, node: NodeId, handle: u32) {
        let arena = node.arena();
        let slots = match self.arenas.iter().position(|(id, _)| *id == arena) {
            Some(i) => &mut self.arenas[i].1,
            None => {
                self.arenas.push((arena, Vec::new()));
                &mut self.arenas.last_mut().expect("just pushed").1
            }
        };
        let index = node.arena_index();
        if slots.len() <= index {
            slots.resize(index + 1, (0, 0));
        }
        slots[index] = (node.generation(), handle);
    }
    /// Drops an arena's entries, returning its (node index, handle) pairs.
    fn remove_arena(&mut self, arena: u64) -> Vec<(u32, u32)> {
        match self.arenas.iter().position(|(id, _)| *id == arena) {
            Some(i) => self.arenas.swap_remove(i).1,
            None => Vec::new(),
        }
    }
}

pub(super) struct Agent {
    /// Realm index → document entry. Index 0 is the top-level document.
    docs: Vec<Option<DocEntry>>,
    /// Arena id → realm index; the top-level arena is checked first.
    arenas: HashMap<u64, usize>,
    top_arena: u64,
    nodes: Vec<NodeId>,
    ids: HandleIndex,
    pub(super) mutation_bytes: usize,
    reported_errors: Vec<String>,
    input_result: Option<bool>,
    /// A navigation of the top-level document the page requested
    /// (`requestNavigation`), until the host takes it with a reply.
    navigation: Option<String>,
    /// Text the user copied from the page (`setClipboard`), for the host.
    clipboard: Option<String>,
    /// New top-level browsing contexts (tabs) the page asked for
    /// (`openWindow`), until the host takes them with a reply.
    open_windows: Vec<super::process::OpenWindow>,
    /// Downloads requested via `<a download>`, until the host takes them.
    downloads: Vec<super::process::DownloadRequest>,
    /// A `<select>` list the page opened (`openSelect`), until the host
    /// takes it with a reply.
    select_popup: Option<super::process::SelectPopup>,
    /// A file input the page activated (`openFilePicker`), until the host
    /// takes it.
    file_picker: Option<super::process::FilePicker>,
    /// The files the user chose for it, until the page takes them
    /// (`takeChosenFiles`); the inner `None` is a canceled picker.
    chosen_files: Option<Option<Vec<super::process::ChosenFile>>>,
    /// A right click the page let through (`contextMenu`), until the host
    /// takes it with a reply.
    context_menu: Option<super::process::ContextMenu>,
    /// The painted text selection: its realm and range (`paintSelection`).
    selection: Option<(usize, crate::render::selection::TextRange)>,
    /// Find in page in the top-level document: the query and the active
    /// match (`findText`).
    find: Option<(String, usize)>,
    /// The last search's (match count, active match), until the host takes
    /// it with a reply.
    found: Option<(u32, u32)>,
    /// Render revision of the whole agent: any document's change dirties
    /// every observation cache (conservative, never stale).
    revision: u64,
    pub(super) pending_scripts: Vec<NodeId>,
    /// An insertion detached its child from a not-yet-started script parent;
    /// the same operation runs again after that script executed.
    pub(super) rerun_insertion: bool,
    dynamic_depth: usize,
    dynamic_bytes: usize,
    allow_async: bool,
    pub(super) limits: super::ScriptLimits,
    pub(super) selectors: HashMap<String, Rc<[aero_style::selector::Selector]>>,
    pub(super) kinds: super::bindings::Kinds,
    /// Handles of nodes moved to another realm's arena since the kernel last
    /// asked; their wrappers take the new realm's prototypes.
    adopted: Vec<u32>,
    /// Browsing contexts of iframe elements (browsing_context.rs).
    pub(super) frames: aero_style::FxHashMap<NodeId, Frame>,
    /// Indices of removed realms whose scheduler requests may still be
    /// pending; they are reused only once `release_realms` ran for them.
    retired: Vec<usize>,
    /// Handles of nodes of discarded documents, for the kernel to forget
    /// their wrappers (`takeDiscarded`).
    discarded_handles: Vec<u32>,
    /// Handles the kernel released (their wrappers were collected), reused
    /// by `id`.
    free_handles: Vec<u32>,
    /// Handles retargeted by adoption across arenas: the old node keeps
    /// naming them, so they are never reused.
    pinned_handles: aero_style::FxHashSet<u32>,
    /// Live nodes over every arena at which the next wrapper sweep runs
    /// (`sweep_due`).
    sweep_at: usize,
    /// Canvas bitmap bytes at which to sweep: detached canvases keep their
    /// bitmaps until a sweep lets their wrappers die.
    sweep_at_bitmaps: usize,
}

/// Live nodes below which no wrapper sweep runs.
/// Canvas bitmap growth (bytes) that triggers a wrapper sweep.
const SWEEP_MIN_BITMAP_BYTES: usize = 256 << 20;
const SWEEP_MIN_NODES: usize = 20_000;

/// The child browsing context of an iframe element: the realm of its current
/// document and the number of navigations started (a superseded navigation's
/// response is ignored).
pub(super) struct Frame {
    pub realm: usize,
    pub navigation: u64,
}

#[derive(Debug)]
pub(super) struct DomError {
    pub(super) name: &'static str,
    pub(super) message: &'static str,
}
impl std::fmt::Display for DomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}
impl std::error::Error for DomError {}

enum MarkupChange {
    Children(NodeId),
    Element {
        parent: NodeId,
        element: NodeId,
    },
    Insert {
        parent: NodeId,
        before: Option<NodeId>,
    },
}
thread_local! { static AGENT: RefCell<Option<Agent>> = const { RefCell::new(None) }; }

/// Installs the session's agent with its top-level document as realm 0.
/// Further documents join it with `Agent::add_document`.
pub(super) struct AgentGuard;
impl AgentGuard {
    pub fn install(
        document: Rc<RefCell<Document>>,
        view: Rc<RefCell<super::view::ViewState>>,
        allow_async: bool,
        limits: super::ScriptLimits,
    ) -> anyhow::Result<Self> {
        AGENT.with(|agent| {
            let mut agent = agent.borrow_mut();
            // The runtime is shared by the session and borrowed by the driver
            // for the whole run, so a second agent cannot start on this thread.
            debug_assert!(agent.is_none(), "one agent per session thread");
            POISONED.with(|poisoned| poisoned.set(false));
            super::bindings::reset_canvas_images();
            super::bindings::reset_media();
            super::webgl::reset();
            *agent = Some(Agent::new(document, view, allow_async, limits));
            Ok(Self)
        })
    }
}
impl Drop for AgentGuard {
    fn drop(&mut self) {
        // The document's media, WebGL contexts, and unconsumed precompiled stencils stop with it.
        super::bindings::reset_media();
        super::webgl::reset();
        super::code_cache::clear_pending();
        AGENT.with(|slot| {
            let taken = slot.try_borrow_mut().ok().and_then(|mut slot| slot.take());
            if let Some(agent) = taken {
                // Registrations/records belong to the realms, not to the DOM
                // snapshot returned after their callbacks and wrappers are gone.
                for entry in agent.docs.iter().flatten() {
                    let mut document = entry.document.borrow_mut();
                    document.observers = Default::default();
                    document.take_signal_slots();
                }
            }
        });
    }
}
/// Counts one more external script of a realm's document against the limit.
pub(super) fn reserve_external(realm: usize) -> anyhow::Result<()> {
    AGENT.with(|slot| {
        let mut slot = slot
            .try_borrow_mut()
            .map_err(|_| anyhow::anyhow!("reentrant DOM borrow"))?;
        let agent = slot
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no active document"))?;
        let limit = agent.limits.script_resources;
        let entry = agent.entry_mut(realm)?;
        anyhow::ensure!(
            entry.external_count < limit,
            "external script count exceeds limit"
        );
        entry.external_count += 1;
        Ok(())
    })
}
/// The active agent's limits; the defaults when no agent is installed.
pub(super) fn limits() -> super::ScriptLimits {
    AGENT
        .with(|slot| {
            slot.try_borrow()
                .ok()
                .and_then(|slot| slot.as_ref().map(|agent| agent.limits))
        })
        .unwrap_or_default()
}
/// The top-level document URL, used to name inline script sources.
pub(super) fn document_url() -> String {
    realm_url(0)
}
/// The URL of a realm's document; about:blank when it has none.
pub(super) fn realm_url(realm: usize) -> String {
    AGENT
        .with(|slot| {
            let slot = slot.try_borrow().ok()?;
            let entry = slot.as_ref()?.docs.get(realm)?.as_ref()?;
            entry.url()
        })
        .unwrap_or_else(|| "about:blank".into())
}
/// Whether `url` is about:blank or about:srcdoc (any query or fragment):
/// such documents take their origin and base URL from their creator.
pub(super) fn is_local_document_url(url: &str) -> bool {
    url::Url::parse(url)
        .is_ok_and(|url| url.scheme() == "about" && matches!(url.path(), "blank" | "srcdoc"))
}
/// The URL whose origin a realm has: its document's, or for about:blank
/// documents the creator's (an initial about:blank inherits its origin).
pub(super) fn origin_url(mut realm: usize) -> String {
    AGENT
        .with(|slot| {
            let slot = slot.try_borrow().ok()?;
            let agent = slot.as_ref()?;
            loop {
                let entry = agent.docs.get(realm)?.as_ref()?;
                let url = entry.url();
                match (url, entry.parent) {
                    (Some(url), Some(parent)) if is_local_document_url(&url) => realm = parent,
                    (url, _) => return url,
                }
            }
        })
        .unwrap_or_else(|| "about:blank".into())
}
/// The document base URL of a realm (`<base href>` or its document URL);
/// an about:blank document uses its creator's.
pub(super) fn base_url(realm: usize) -> Option<String> {
    AGENT.with(|slot| slot.try_borrow().ok()?.as_ref()?.base_url(realm, None))
}
/// Whether realm `realm`'s load event waits for queued iframe load events.
pub(super) fn delays_load(realm: usize) -> bool {
    AGENT.with(|slot| {
        slot.try_borrow().ok().is_some_and(|slot| {
            slot.as_ref()
                .and_then(|agent| agent.entry(realm).ok())
                .is_some_and(|entry| entry.frame_loads > 0)
        })
    })
}
/// Makes the indices of discarded realms reusable (their scheduler requests
/// are gone).
pub(super) fn release_realms(realms: &[usize]) {
    let _ = with_agent(|agent| {
        agent.release_realms(realms);
        Ok(())
    });
}
/// Reports an error outside any running source (an async module failure).
pub(super) fn report_error(message: &str) {
    AGENT.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut()
            && let Some(agent) = slot.as_mut()
        {
            agent.report_error(message);
        }
    });
}
/// The handle of a script element of any realm (for its load/error event).
pub(super) fn script_handle(node: NodeId) -> anyhow::Result<u32> {
    with_agent(|agent| {
        let realm = agent.doc_index(node)?;
        anyhow::ensure!(
            agent.entry(realm)?.document.borrow().get(node).is_some(),
            "stale script element"
        );
        Ok(agent.id(node))
    })
}
/// The next dynamically inserted external script of any document (the
/// top-level document's first).
pub(super) fn take_external() -> Option<super::loading::ExternalRequest> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()?
            .as_mut()?
            .docs
            .iter_mut()
            .flatten()
            .find_map(|entry| entry.external_scripts.pop_front())
    })
}
/// The realm whose document owns `node`, if it still exists.
pub(super) fn node_realm(node: NodeId) -> Option<usize> {
    AGENT.with(|slot| slot.try_borrow().ok()?.as_ref()?.doc_index(node).ok())
}

/// Sets the currently running script of the node's document, or clears the
/// top-level document's.
pub(super) fn set_current_script(node: Option<NodeId>) {
    AGENT.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return;
        };
        let Some(agent) = slot.as_mut() else {
            return;
        };
        let index = node
            .and_then(|node| agent.doc_index(node).ok())
            .unwrap_or(0);
        let Some(entry) = agent.docs.get_mut(index).and_then(Option::as_mut) else {
            return;
        };
        entry.current_script = node.filter(|node| {
            let document = entry.document.borrow();
            document
                .tree_root(*node)
                .is_some_and(|root| document.shadow_data(root).is_none())
        });
    });
}

pub(super) fn take_reported_errors() -> Vec<String> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()
            .and_then(|mut slot| {
                slot.as_mut()
                    .map(|agent| std::mem::take(&mut agent.reported_errors))
            })
            .unwrap_or_default()
    })
}

pub(super) fn update_render_view(
    request: &crate::protocol::RenderRequest,
) -> anyhow::Result<Vec<crate::protocol::Resource>> {
    // Reject malformed frame metadata before changing any retained script state.
    crate::protocol::validate_request(request)?;
    AGENT.with(|slot| {
        let slot = slot
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("reentrant DOM borrow"))?;
        let agent = slot
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no active document"))?;
        let mut view = agent.top().view.borrow_mut();
        view.render_inputs(request)?;
        // Child frame documents get the resources their paints asked for.
        for frame in agent.frames.values() {
            let Ok(entry) = agent.entry(frame.realm) else {
                continue;
            };
            let mut child = entry.view.borrow_mut();
            let requested = std::mem::take(&mut child.requested);
            for resource in &view.inputs.resources {
                if requested.contains(&resource.url) {
                    // Past the child's limits it renders without them.
                    let _ = child.supply(resource.clone());
                }
            }
        }
        Ok(view.inputs.resources.clone())
    })
}

/// Paints the documents of the top-level document's browsing contexts (and
/// theirs, nested) into its frame display list, which kept its box metrics.
pub(super) fn compose_frames(list: &mut crate::render::DisplayList) {
    AGENT.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return;
        };
        let Some(agent) = slot.as_mut() else {
            return;
        };
        for (frame, child) in agent.child_frames(0) {
            if let Some(content) = list.content_box(frame)
                && let Some(painted) = agent.frame_paint(child, 1)
            {
                list.embed(frame, &painted, content);
            }
        }
    });
}

/// The top-level document's paint items at its current viewport, with every
/// browsing context composited in, and the subresources its layout lacked.
/// Uses (and refreshes) the observation snapshots, so a paint after script
/// layout reads replays their layout and the next read reuses the paint's.
pub(super) fn paint() -> anyhow::Result<(
    std::sync::Arc<crate::render::DisplayList>,
    crate::render::ScrollOffsets,
    Vec<String>,
)> {
    with_agent(|agent| {
        let mut list = agent
            .frame_paint(0, 0)
            .ok_or_else(|| anyhow::anyhow!("the document cannot be laid out now"))?;
        let viewport = {
            let view = agent.top().view.borrow();
            (view.inputs.width as f32, view.inputs.height as f32)
        };
        let (offsets, mut missing) = agent.observe(0, |document, snapshot| {
            let offsets = &document.scroll_offsets;
            let mut thumb_map: aero_style::FxHashMap<NodeId, Vec<crate::render::Rect>> =
                aero_style::FxHashMap::default();
            for item in &list.items {
                if let crate::render::DisplayItem::PushScroll { node, .. } = *item
                    && !thumb_map.contains_key(&node)
                {
                    let offset = offsets.get(&node).copied().unwrap_or_default();
                    let rects = snapshot.scrollbar_thumbs(document, node, viewport, offset);
                    if !rects.is_empty() {
                        thumb_map.insert(node, rects);
                    }
                }
            }
            if !thumb_map.is_empty() {
                let mut owned = list.paint_copy();
                owned.add_scrollbars(|node| thumb_map.get(&node).cloned().unwrap_or_default());
                list = std::sync::Arc::new(owned);
            }
            (offsets.clone(), snapshot.missing().to_vec())
        })?;
        {
            let top = agent.top();
            for url in super::view::missing_preloads(&top.document, &top.view) {
                if !missing.contains(&url) {
                    missing.push(url);
                }
            }
        }
        // The browser fetches for the top-level view: child frame documents'
        // lacking subresources go out with its own.
        let children: Vec<usize> = agent.frames.values().map(|frame| frame.realm).collect();
        for realm in children {
            let Ok(wanted) = agent.observe(realm, |_, snapshot| snapshot.missing().to_vec()) else {
                continue;
            };
            if let Ok(entry) = agent.entry(realm) {
                entry.view.borrow_mut().requested.clone_from(&wanted);
            }
            for url in wanted {
                if !missing.contains(&url) {
                    missing.push(url);
                }
            }
        }
        Ok((list, offsets, missing))
    })
}

/// The computed `cursor` keyword of an element of realm `realm`'s document.
pub(super) fn computed_cursor(realm: usize, node: NodeId) -> Option<String> {
    with_agent(|agent| {
        let entry = agent.entry_mut(realm)?;
        let document = Rc::clone(&entry.document);
        let document = document
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        entry
            .observations
            .cursor_of(&document, &view, entry.epoch, node)
    })
    .ok()
}

/// Where a pointer at top-level viewport point (`x`, `y`) lands: the
/// innermost browsing context whose iframe content box holds it (child
/// documents paint unscrolled at their iframe's content box), the element
/// hit there (the body, else the root element, when nothing is) and the
/// point in that document's viewport.
pub(super) fn realm_alive(realm: usize) -> bool {
    with_agent(|agent| Ok(agent.entry(realm).is_ok())).unwrap_or(false)
}
pub(super) struct PointerHit {
    pub realm: usize,
    pub element: Option<NodeId>,
    pub x: f32,
    pub y: f32,
}
pub(super) fn hit_test_frames(x: f32, y: f32) -> anyhow::Result<PointerHit> {
    with_agent(|agent| {
        let (mut realm, mut x, mut y) = (0, x, y);
        loop {
            let (scroll, height) = {
                let view = agent.entry(realm)?.view.borrow();
                (view.inputs.scroll_y, view.inputs.height as f32)
            };
            let hit = agent.observe_reuse_interaction(realm, |document, snapshot| {
                snapshot.node_at(document, x, y, scroll, height)
            })?;
            let document = Rc::clone(&agent.entry(realm)?.document);
            let element = {
                let document = document.borrow();
                let mut node = hit;
                while let Some(id) = node
                    && !matches!(document.node(id).kind, NodeKind::Element(_))
                {
                    node = document.node(id).parent;
                }
                node.filter(|&id| document.is_connected(id)).or_else(|| {
                    document
                        .find_element("body")
                        .or_else(|| document.find_element("html"))
                })
            };
            if let Some(frame) = element
                && let Some(child) = agent.frames.get(&frame).map(|frame| frame.realm)
                && agent.entry(child).is_ok()
                && let Some(content) = agent
                    .observe_reuse_interaction(realm, |_, snapshot| snapshot.content_box(frame))?
            {
                let (local_x, local_y) = (x - content.x, y - (content.y - scroll));
                if local_x >= 0.
                    && local_y >= 0.
                    && local_x < content.width
                    && local_y < content.height
                {
                    (realm, x, y) = (child, local_x, local_y);
                    continue;
                }
            }
            return Ok(PointerHit {
                realm,
                element,
                x,
                y,
            });
        }
    })
}

pub(super) fn update_viewport(viewport: super::ScriptViewport) -> anyhow::Result<()> {
    AGENT.with(|slot| {
        let slot = slot
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("reentrant DOM borrow"))?;
        let agent = slot
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no active document"))?;
        let mut view = agent.top().view.borrow_mut();
        let before = view.inputs.viewport();
        view.viewport(viewport)?;
        if (before.width, before.height) != (viewport.width, viewport.height) {
            note_resized(0);
        }
        Ok(())
    })
}

thread_local! {
    /// Realms whose viewport changed size since the last turn: they get a
    /// `resize` event (and media query `change` events) next turn.
    static RESIZED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

fn note_resized(realm: usize) {
    RESIZED.with(|resized| {
        let mut resized = resized.borrow_mut();
        if !resized.contains(&realm) {
            resized.push(realm);
        }
    });
}

/// The realms resized since the last call (see `RESIZED`).
pub(super) fn take_resized() -> Vec<usize> {
    RESIZED.with(|resized| std::mem::take(&mut *resized.borrow_mut()))
}

pub(super) fn mark_parser_progress() {
    AGENT.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut()
            && let Some(agent) = slot.as_mut()
        {
            agent.revision = agent.revision.saturating_add(1);
            // The parser attaches declarative shadow roots without a version
            // change (`attach_shadow_fragment`), and the caller does not name
            // the parsed document: parser progress invalidates the
            // observations of every document that may have gained one (has
            // shadow trees, or cannot be checked right now). A parsing child
            // frame leaves a shadow-free top document's layout cached.
            for entry in agent.docs.iter_mut().flatten() {
                if entry
                    .document
                    .try_borrow()
                    .map_or(true, |document| document.has_shadow_trees())
                {
                    entry.epoch = entry.epoch.wrapping_add(1);
                }
            }
        }
    });
}

/// The revision the browser repaints on: the render revision plus the
/// video pictures and canvas drawings since (they change pixels, not the document).
pub(super) fn paint_revision() -> u64 {
    revision()
        .wrapping_add(crate::media::generation())
        .wrapping_add(crate::render::canvas::generation())
}

pub(super) fn revision() -> u64 {
    AGENT.with(|slot| {
        slot.try_borrow()
            .ok()
            .as_ref()
            .and_then(|slot| slot.as_ref())
            .map_or(0, |agent| {
                // Approved CSS/viewport inputs can change pixels without a DOM mutation.
                let views: u64 = agent
                    .docs
                    .iter()
                    .flatten()
                    .map(|entry| entry.view.borrow().generation)
                    .fold(0, u64::saturating_add);
                agent.revision.saturating_add(views)
            })
    })
}

pub(super) fn input_handle(realm: usize, node: NodeId) -> anyhow::Result<u32> {
    AGENT.with(|slot| {
        let mut slot = slot
            .try_borrow_mut()
            .map_err(|_| anyhow::anyhow!("reentrant DOM borrow"))?;
        let agent = slot
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no active document"))?;
        anyhow::ensure!(
            agent.entry(realm)?.document.borrow().get(node).is_some(),
            "stale input target"
        );
        agent.input_result = None;
        Ok(agent.id(node))
    })
}
pub(super) fn take_navigation() -> Option<String> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()?
            .as_mut()
            .and_then(|agent| agent.navigation.take())
    })
}
pub(super) fn take_context_menu() -> Option<super::process::ContextMenu> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()
            .and_then(|mut slot| slot.as_mut().and_then(|agent| agent.context_menu.take()))
    })
}
pub(super) fn take_file_picker() -> Option<super::process::FilePicker> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()
            .and_then(|mut slot| slot.as_mut().and_then(|agent| agent.file_picker.take()))
    })
}
pub(super) fn set_chosen_files(files: Option<Vec<super::process::ChosenFile>>) {
    AGENT.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut()
            && let Some(agent) = slot.as_mut()
        {
            agent.chosen_files = Some(files);
        }
    });
}
pub(super) fn take_select_popup() -> Option<super::process::SelectPopup> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()
            .and_then(|mut slot| slot.as_mut().and_then(|agent| agent.select_popup.take()))
    })
}
pub(super) fn take_open_windows() -> Vec<super::process::OpenWindow> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()
            .and_then(|mut slot| {
                slot.as_mut()
                    .map(|agent| std::mem::take(&mut agent.open_windows))
            })
            .unwrap_or_default()
    })
}
pub(super) fn take_downloads() -> Vec<super::process::DownloadRequest> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()
            .and_then(|mut slot| {
                slot.as_mut()
                    .map(|agent| std::mem::take(&mut agent.downloads))
            })
            .unwrap_or_default()
    })
}

/// How long a user's press or key keeps the page allowed to open a tab
/// (HTML's transient activation duration; Chrome uses 5 s).
const ACTIVATION_DURATION: std::time::Duration = std::time::Duration::from_secs(5);
thread_local! {
    static USER_ACTIVATION: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}
/// Records trusted input that activates the page (a press, a key).
pub(super) fn note_user_activation() {
    USER_ACTIVATION.with(|at| at.set(Some(std::time::Instant::now())));
}
/// Whether the page has transient activation; using it ends it.
fn consume_user_activation() -> bool {
    USER_ACTIVATION.with(|at| {
        let active = at
            .get()
            .is_some_and(|at| at.elapsed() < ACTIVATION_DURATION);
        at.set(None);
        active
    })
}
pub(super) fn take_found() -> Option<(u32, u32)> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()?
            .as_mut()
            .and_then(|agent| agent.found.take())
    })
}
pub(super) fn take_clipboard() -> Option<String> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()?
            .as_mut()
            .and_then(|agent| agent.clipboard.take())
    })
}
/// The top-level document's scroll offset (0 without a document).
pub(super) fn scroll_y() -> f32 {
    AGENT.with(|slot| {
        slot.try_borrow().ok().map_or(0., |slot| {
            slot.as_ref()
                .map_or(0., |agent| agent.top().view.borrow().inputs.scroll_y)
        })
    })
}
/// The top-level document's title: its first HTML `<title>` element's text with
/// whitespace collapsed.
pub(super) fn title() -> String {
    AGENT.with(|slot| {
        let Ok(slot) = slot.try_borrow() else {
            return String::new();
        };
        let Some(document) = slot
            .as_ref()
            .and_then(|agent| agent.top().document.try_borrow().ok())
        else {
            return String::new();
        };
        document
            .first_html_element(document.root, "title")
            .map(|title| {
                document
                    .text_content(title)
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    })
}
pub(super) fn take_input_result() -> Option<bool> {
    AGENT.with(|slot| {
        slot.try_borrow_mut()
            .ok()?
            .as_mut()
            .and_then(|agent| agent.input_result.take())
    })
}

#[derive(Deserialize)]
struct Request {
    op: String,
    #[serde(default)]
    id: u32,
    #[serde(default)]
    args: Vec<Json>,
}
impl Request {
    fn text(&self, i: usize) -> anyhow::Result<&str> {
        self.args
            .get(i)
            .and_then(Json::as_str)
            .ok_or_else(|| anyhow::anyhow!("expected string argument"))
    }
    fn number(&self, i: usize) -> anyhow::Result<u32> {
        self.args
            .get(i)
            .and_then(Json::as_u64)
            .and_then(|i| u32::try_from(i).ok())
            .ok_or_else(|| anyhow::anyhow!("expected node argument"))
    }
}

/// Post-operation bookkeeping read while the agent is borrowed.
pub(super) struct Settled {
    pub(super) error: Option<&'static str>,
    pub(super) pending: bool,
    pub(super) scripts: Vec<NodeId>,
    pub(super) rerun: bool,
    /// Some document's iframes need their browsing contexts updated.
    pub(super) frames: bool,
}
impl Settled {
    /// An observer error replaces the operation's own result.
    pub(super) fn check<T>(&self, result: anyhow::Result<T>) -> anyhow::Result<T> {
        match self.error {
            Some(error) => Err(anyhow::anyhow!(error)),
            None => result,
        }
    }
}

/// The first rendering of a document: after an animation frame, each realm
/// document that finished parsing and was never laid out is styled and laid
/// out, as a browser renders a loaded document at its first rendering
/// opportunity. Later frames stay lazy: layout runs when script reads it
/// (nothing is displayed in between).
pub(super) fn update_rendering() {
    let _ = with_agent(|agent| {
        for realm in 0..agent.docs.len() {
            let ready = agent.docs[realm].as_ref().is_some_and(|entry| {
                !entry.observations.laid_out()
                    && entry.document.try_borrow().is_ok_and(|document| {
                        document.parsers == 0
                            && document.children(document.root).any(|c| {
                                matches!(document.node(c).kind, crate::dom::NodeKind::Element(_))
                            })
                    })
            });
            if ready {
                let _ = agent.observe(realm, |_, _| ());
            }
        }
        Ok(())
    });
}

thread_local! {
    /// Set when Rust code panicked inside a native: the agent's state may be
    /// half-changed, so no native runs on it any more and the session ends.
    static POISONED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The `catch_unwind` fallback of every native: marks the session poisoned
/// and stops the running script (a native returning false with no pending
/// exception is an uncatchable termination).
pub(crate) fn native_panicked(_: Box<dyn std::any::Any + Send>) -> bool {
    POISONED.with(|poisoned| poisoned.set(true));
    eprintln!("aero: internal error in a script native; ending the page session");
    false
}

/// Whether a native panicked in this session (see `native_panicked`).
pub(crate) fn poisoned() -> bool {
    POISONED.with(std::cell::Cell::get)
}

/// Runs `f` with the active agent borrowed mutably.
pub(super) fn with_agent<T>(f: impl FnOnce(&mut Agent) -> anyhow::Result<T>) -> anyhow::Result<T> {
    anyhow::ensure!(
        !poisoned(),
        "the page session ended after an internal error"
    );
    AGENT.with(|slot| {
        let mut binding = slot
            .try_borrow_mut()
            .map_err(|_| anyhow::anyhow!("reentrant DOM borrow"))?;
        let agent = binding
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no active document"))?;
        f(agent)
    })
}

/// The realm of the running code (or native): the index in its global's
/// reserved slot. Natives run in the realm that created their function.
pub(super) fn current_realm(raw: *mut RawJSContext) -> usize {
    // SAFETY: Reads one reserved slot of the current global on the VM thread.
    unsafe {
        let global = mozjs::jsapi::CurrentGlobalOrNull(raw);
        if global.is_null() {
            return 0;
        }
        let mut slot = UndefinedValue();
        mozjs::glue::JS_GetReservedSlot(global, super::realm::REALM_SLOT, &mut slot);
        if slot.is_int32() {
            usize::try_from(slot.to_int32()).unwrap_or(0)
        } else {
            0
        }
    }
}

impl Agent {
    fn new(
        document: Rc<RefCell<Document>>,
        view: Rc<RefCell<super::view::ViewState>>,
        allow_async: bool,
        limits: super::ScriptLimits,
    ) -> Self {
        let arena = document.borrow().arena_id();
        Agent {
            docs: vec![Some(DocEntry::new(document, view, None))],
            arenas: HashMap::from([(arena, 0)]),
            top_arena: arena,
            nodes: Vec::new(),
            ids: Default::default(),
            mutation_bytes: 0,
            reported_errors: Vec::new(),
            input_result: None,
            navigation: None,
            clipboard: None,
            open_windows: Vec::new(),
            downloads: Vec::new(),
            select_popup: None,
            file_picker: None,
            chosen_files: None,
            context_menu: None,
            selection: None,
            find: None,
            found: None,
            revision: 0,
            pending_scripts: Vec::new(),
            rerun_insertion: false,
            dynamic_depth: 0,
            dynamic_bytes: 0,
            allow_async,
            limits,
            selectors: HashMap::new(),
            kinds: Default::default(),
            adopted: Vec::new(),
            frames: Default::default(),
            retired: Vec::new(),
            discarded_handles: Vec::new(),
            free_handles: Vec::new(),
            pinned_handles: Default::default(),
            sweep_at: SWEEP_MIN_NODES,
            sweep_at_bitmaps: SWEEP_MIN_BITMAP_BYTES,
        }
    }
    fn top(&self) -> &DocEntry {
        self.docs[0].as_ref().expect("top-level document")
    }
    fn top_mut(&mut self) -> &mut DocEntry {
        self.docs[0].as_mut().expect("top-level document")
    }
    /// Every live realm with its document entry, in realm order.
    pub(super) fn realms(&self) -> impl Iterator<Item = (usize, &DocEntry)> {
        self.docs
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| Some((index, entry.as_ref()?)))
    }
    pub(super) fn entry(&self, realm: usize) -> anyhow::Result<&DocEntry> {
        self.docs
            .get(realm)
            .and_then(Option::as_ref)
            .ok_or_else(|| anyhow::anyhow!("no such realm"))
    }
    /// The document base URL of a realm (`<base href>` or its document URL);
    /// an about:blank document uses its creator's. `borrowed` is the realm's
    /// document when the caller already borrows it.
    pub(super) fn base_url(&self, mut realm: usize, borrowed: Option<&Document>) -> Option<String> {
        let first = realm;
        loop {
            let entry = self.docs.get(realm)?.as_ref()?;
            let mut url = entry.url();
            if url.as_deref().is_none_or(is_local_document_url)
                && let Some(fallback) = &entry.view.borrow().fallback_base
            {
                url = Some(fallback.clone());
            }
            match (url.as_deref(), entry.parent) {
                (url, Some(parent)) if url.is_none_or(is_local_document_url) => realm = parent,
                (url, _) => {
                    let base = |document: &Document| {
                        super::loading::document_base(document, url)
                            .base()
                            .map(|base| base.to_string())
                    };
                    return match borrowed {
                        Some(document) if realm == first => base(document),
                        _ => base(&*entry.document.try_borrow().ok()?),
                    };
                }
            }
        }
    }
    /// Records a same-document navigation of a realm's document.
    pub(super) fn set_document_url(&mut self, realm: usize, url: String) -> anyhow::Result<()> {
        self.entry_mut(realm)?.url = Some(url);
        Ok(())
    }
    pub(super) fn entry_mut(&mut self, realm: usize) -> anyhow::Result<&mut DocEntry> {
        self.docs
            .get_mut(realm)
            .and_then(Option::as_mut)
            .ok_or_else(|| anyhow::anyhow!("no such realm"))
    }
    /// The realm whose arena owns `node`.
    pub(super) fn doc_index(&self, node: NodeId) -> anyhow::Result<usize> {
        if node.arena() == self.top_arena {
            return Ok(0);
        }
        self.arenas
            .get(&node.arena())
            .copied()
            .ok_or_else(|| anyhow::anyhow!("node belongs to a discarded document"))
    }
    /// Adds a realm document (a child browsing context of `parent`); returns
    /// its realm index. The realm's global is attached with `set_global`.
    pub(super) fn add_document(
        &mut self,
        document: Document,
        view: super::view::ViewState,
        parent: usize,
    ) -> anyhow::Result<usize> {
        self.entry(parent)?;
        anyhow::ensure!(
            self.arenas.len() < self.limits.max_realms,
            "realm limit exceeded"
        );
        // A child document's subresources resolve against its creator's
        // base URL while its own URL is about:blank or about:srcdoc.
        let mut view = view;
        if view.fallback_base.is_none()
            && view.inputs.url.as_deref().is_none_or(is_local_document_url)
        {
            view.fallback_base = self.base_url(parent, None);
        }
        let retired = &self.retired;
        let free = self
            .docs
            .iter()
            .enumerate()
            .position(|(index, entry)| entry.is_none() && !retired.contains(&index));
        let index = match free {
            Some(index) => index,
            None => {
                anyhow::ensure!(self.docs.len() < MAX_REALMS, "realm limit exceeded");
                self.docs.push(None);
                self.docs.len() - 1
            }
        };
        self.arenas.insert(document.arena_id(), index);
        let mut entry = DocEntry::new(
            Rc::new(RefCell::new(document)),
            Rc::new(RefCell::new(view)),
            Some(parent),
        );
        entry.loading = false;
        self.docs[index] = Some(entry);
        Ok(index)
    }
    /// Drops a realm document: one that never became a working realm (its
    /// creation failed) or a discarded browsing context's; its index can be
    /// reused.
    pub(super) fn remove_document(&mut self, realm: usize) {
        if realm == 0 {
            return;
        }
        let Some(entry) = self.docs.get_mut(realm).and_then(Option::take) else {
            return;
        };
        let arena = entry.document.borrow().arena_id();
        self.arenas.remove(&arena);
        self.retired.push(realm);
        // Code of the old global (a kept contentWindow) no longer reaches
        // this index, which a later browsing context may reuse.
        if let Some(global) = &entry.global {
            let invalid = mozjs::jsval::Int32Value(MAX_REALMS as i32);
            // SAFETY: The global is rooted by the entry; setting a reserved
            // slot to an int needs no context or barrier.
            unsafe {
                mozjs::jsapi::JS_SetReservedSlot(global.get(), super::realm::REALM_SLOT, &invalid);
            }
        }
        // Handles of the document's nodes keep failing (their arena is gone)
        // but no longer pin wrappers: the kernel drops them.
        for (_, handle) in self.ids.remove_arena(arena) {
            if handle != 0 && self.nodes[handle as usize - 1].arena() == arena {
                self.discarded_handles.push(handle);
            }
        }
    }
    /// Makes the indices of discarded realms reusable once the scheduler
    /// dropped their requests.
    pub(super) fn release_realms(&mut self, realms: &[usize]) {
        self.retired.retain(|realm| !realms.contains(realm));
    }
    /// Takes the handles of nodes whose documents were discarded.
    pub(super) fn take_discarded(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.discarded_handles)
    }
    pub(super) fn set_global(&mut self, realm: usize, global: *mut JSObject) -> anyhow::Result<()> {
        let root = RootedTraceableBox::new(Heap::default());
        root.set(global);
        self.entry_mut(realm)?.global = Some(root);
        Ok(())
    }
    /// The layout snapshot of a realm's document (see `ObservationCache`).
    pub(super) fn observe<T>(
        &mut self,
        realm: usize,
        f: impl FnOnce(&Document, &super::observation::Snapshot) -> T,
    ) -> anyhow::Result<T> {
        let entry = self.entry_mut(realm)?;
        let document = Rc::clone(&entry.document);
        let document = document
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let snapshot = entry.observations.get(&document, &view, entry.epoch)?;
        Ok(f(&document, snapshot))
    }
    pub(super) fn observe_reuse_interaction<T>(
        &mut self,
        realm: usize,
        f: impl FnOnce(&Document, &super::observation::Snapshot) -> T,
    ) -> anyhow::Result<T> {
        let entry = self.entry_mut(realm)?;
        let document = Rc::clone(&entry.document);
        let document = document
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let snapshot = entry
            .observations
            .get_reuse_interaction(&document, &view, entry.epoch)?;
        Ok(f(&document, snapshot))
    }
    fn observe_for_paint<T>(
        &mut self,
        realm: usize,
        f: impl FnOnce(&Document, &super::observation::Snapshot) -> T,
    ) -> anyhow::Result<T> {
        let entry = self.entry_mut(realm)?;
        let document = Rc::clone(&entry.document);
        let document = document
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let snapshot = entry
            .observations
            .get_for_paint(&document, &view, entry.epoch)?;
        Ok(f(&document, snapshot))
    }
    /// The browsing contexts of realm `realm`'s document: (iframe, realm).
    fn child_frames(&self, realm: usize) -> Vec<(NodeId, usize)> {
        // Each document is painted right after its iframe's own paint, so
        // the order of this list does not matter.
        self.frames
            .iter()
            .filter(|(node, _)| self.doc_index(**node).ok() == Some(realm))
            .map(|(node, frame)| (*node, frame.realm))
            .collect()
    }
    /// The paint items of realm `realm`'s document with its own browsing
    /// contexts composited in (nesting is bounded).
    fn frame_paint(
        &mut self,
        realm: usize,
        depth: usize,
    ) -> Option<std::sync::Arc<crate::render::DisplayList>> {
        // `AERO_PAINT_TIMINGS=1`: per-realm layout and display-list copy times.
        static TIMING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let timing = *TIMING.get_or_init(|| std::env::var_os("AERO_PAINT_TIMINGS").is_some());
        // WebGL canvases drawn since the last frame show what they drew.
        crate::script::webgl::present();
        if self.render_blocked(realm) {
            // Nothing of the document shows until its stylesheets are in.
            let width = self.entry(realm).ok()?.view.borrow().inputs.width;
            return Some(std::sync::Arc::new(crate::render::DisplayList {
                items: Vec::new(),
                boxes: Vec::new(),
                content_height: 0.,
                width,
                images: Vec::new(),
            }));
        }
        let start = std::time::Instant::now();
        self.observe_for_paint(realm, |_, _| ()).ok()?;
        let layout = start.elapsed();
        let selection = self
            .selection
            .filter(|(owner, _)| *owner == realm)
            .map(|(_, range)| range);
        let find = self.find.clone().filter(|_| realm == 0);
        let list = self
            .observe_for_paint(realm, |document, snapshot| {
                if selection.is_none() && find.is_none() {
                    return snapshot.display_list_arc(document);
                }
                let mut list = snapshot.display_list(document).paint_copy();
                if let Some(range) = selection {
                    crate::render::selection::highlight(&mut list, document, range);
                }
                if let Some((query, active)) = find.as_ref() {
                    crate::render::selection::highlight_found(&mut list, document, query, *active);
                }
                std::sync::Arc::new(list)
            })
            .ok()?;
        if timing {
            eprintln!(
                "paint realm={realm} layout_us={} copy_us={} items={}",
                layout.as_micros(),
                (start.elapsed() - layout).as_micros(),
                list.items.len()
            );
        }
        if depth < 8 {
            let children = self.child_frames(realm);
            if !children.is_empty() {
                let mut owned = list.paint_copy();
                for (frame, child) in children {
                    let content = self
                        .observe(realm, |_, snapshot| snapshot.content_box(frame))
                        .ok()
                        .flatten();
                    let Some(content) = content else {
                        continue;
                    };
                    // The frame's document lays out in the iframe's content box
                    // as it now is (CSS or script may have resized it since the
                    // document was created).
                    if content.width > 0.
                        && content.height > 0.
                        && let Ok(entry) = self.entry(child)
                    {
                        let mut view = entry.view.borrow_mut();
                        let current = view.inputs.viewport();
                        let width = (content.width.round() as u32).clamp(64, 4096);
                        let height = (content.height.round() as u32).clamp(1, 4096);
                        if (width, height) != (current.width, current.height)
                            && view
                                .viewport(super::ScriptViewport {
                                    width,
                                    height,
                                    scroll_y: current.scroll_y,
                                })
                                .is_ok()
                        {
                            note_resized(child);
                        }
                    }
                    if let Some(painted) = self.frame_paint(child, depth + 1) {
                        owned.embed(frame, &painted, content);
                    }
                }
                return Some(std::sync::Arc::new(owned));
            }
        }
        Some(list)
    }
    /// Whether realm `realm`'s document still waits for render-blocking
    /// stylesheets before it shows.
    fn render_blocked(&self, realm: usize) -> bool {
        let Ok(entry) = self.entry(realm) else {
            return false;
        };
        let document = &entry.document;
        entry
            .view
            .borrow_mut()
            .render_blocked(|| document.borrow().find_element("body").is_some())
    }
    /// The realm's global (null before it was attached).
    pub(super) fn global(&self, realm: usize) -> *mut JSObject {
        self.docs
            .get(realm)
            .and_then(Option::as_ref)
            .and_then(|entry| entry.global.as_ref())
            .map_or(std::ptr::null_mut(), |global| global.get())
    }
    /// Takes the handles of nodes moved between realms since the last call.
    pub(super) fn take_adopted(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.adopted)
    }
    /// The node budget left to `document`'s arena: the budget covers every
    /// arena of the agent, so the other arenas' nodes count against it.
    pub(super) fn node_budget(&self, document: &Document) -> usize {
        // Free slots of the document's own arena are reused first, so they
        // add to its budget (budgets count live nodes, `Document::live_len`).
        let free = document.len() - document.live_len();
        if self.arenas.len() == 1 {
            return self.limits.max_nodes + free;
        }
        let others: usize = self
            .docs
            .iter()
            .flatten()
            .filter_map(|entry| entry.document.try_borrow().ok())
            .filter(|other| other.arena_id() != document.arena_id())
            .map(|other| other.live_len())
            .sum();
        self.limits.max_nodes.saturating_sub(others) + free
    }
    /// Fails when one more node would exceed the node budget.
    pub(super) fn reserve_node(&self, document: &Document) -> anyhow::Result<()> {
        anyhow::ensure!(
            document.len() < self.node_budget(document),
            "DOM node budget exceeded"
        );
        Ok(())
    }
    /// Called between tasks: the DOM write budget is per task.
    pub(super) fn end_task_accounting(&mut self) {
        self.mutation_bytes = 0;
    }
    /// Charges mutation bytes against the per-task budget.
    pub(super) fn charge(&mut self, bytes: usize) -> anyhow::Result<()> {
        anyhow::ensure!(
            bytes
                <= self
                    .limits
                    .mutation_bytes
                    .saturating_sub(self.mutation_bytes),
            "DOM mutation byte budget exceeded"
        );
        // Bounds what one task can write; memory over time is bounded by the
        // node budget, node reclamation and the renderer's memory limit.
        self.mutation_bytes += bytes;
        Ok(())
    }
    pub(super) fn remaining_bytes(&self) -> usize {
        self.limits
            .mutation_bytes
            .saturating_sub(self.mutation_bytes)
    }
    /// `[clientTop, clientLeft, clientWidth, clientHeight, scrollWidth,
    /// scrollHeight]` of an element of realm `index`'s document (zeros when
    /// it is not rendered).
    pub(super) fn scroll_metrics_of(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
    ) -> anyhow::Result<[f32; 6]> {
        self.scroll_metrics_mode_of(document, index, node, true)
    }

    pub(super) fn scroll_metrics_mode_of(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
        need_scroll: bool,
    ) -> anyhow::Result<[f32; 6]> {
        anyhow::ensure!(
            matches!(document.node(node).kind, NodeKind::Element(_)),
            "not an element"
        );
        if document.owner_document(node) != Some(document.root) || !document.in_document(node) {
            return Ok([0.; 6]);
        }
        let entry = self.entry_mut(index)?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let size = (view.inputs.width as f32, view.inputs.height as f32);
        if !need_scroll {
            let root = document
                .children(document.root)
                .find(|id| matches!(document.node(*id).kind, NodeKind::Element(_)));
            if root == Some(node) {
                return Ok([0., 0., size.0, size.1, size.0, size.1]);
            }
        }
        let snapshot = entry.observations.get(document, &view, entry.epoch)?;
        let m = snapshot.scroll_metrics_mode(document, node, size, need_scroll);
        Ok([
            m.client_top,
            m.client_left,
            m.client_width,
            m.client_height,
            m.scroll_width,
            m.scroll_height,
        ])
    }
    /// The axes along which an element of realm `index`'s document scrolls:
    /// both for scroll containers (`overflow` hidden, scroll or auto on an
    /// element other than the root, as `render` paints them), and for the
    /// `user` only those whose `overflow` is scroll or auto.
    fn scroll_axes(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
        user: bool,
    ) -> anyhow::Result<(bool, bool)> {
        if document.node(node).parent == Some(document.root) || !document.in_document(node) {
            return Ok((false, false));
        }
        let entry = self.entry_mut(index)?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let styles = entry
            .observations
            .styles_for(document, &view, entry.epoch, Some(node))?;
        // CSS Overflow 3 §3.2: when the root has `overflow: visible` on both
        // axes, HTML `<body>`'s overflow propagates to the viewport instead of
        // turning `<body>` into an element scroll container.
        if let Some(el) = crate::style::DomElement::new(document, node)
            && el.is_html()
            && aero_style::Element::local_name(&el) == "body"
            && let Some(parent) = document.node(node).parent
            && document.node(parent).parent == Some(document.root)
        {
            let root_x = styles.resolved(parent, "", "overflow-x");
            let root_y = styles.resolved(parent, "", "overflow-y");
            if root_x == "visible" && root_y == "visible" {
                return Ok((false, false));
            }
        }
        let [x, y] =
            ["overflow-x", "overflow-y"].map(|property| styles.resolved(node, "", property));
        let container = [&x, &y]
            .iter()
            .any(|value| matches!(value.as_str(), "hidden" | "scroll" | "auto"));
        let scrollable = |value: &str| container && (!user || matches!(value, "scroll" | "auto"));
        Ok((scrollable(&x), scrollable(&y)))
    }
    /// The load state of an `<img>` of realm `index`'s document, from the
    /// resources fetched for its view.
    pub(super) fn image_load_of(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
    ) -> anyhow::Result<crate::render::ImageLoad> {
        let entry = self.entry_mut(index)?;
        let mut view = entry.view.borrow_mut();
        Ok(view.image_load(document, node))
    }
    /// The scroll position `(scrollLeft, scrollTop)` of an element of realm
    /// `index`'s document, within its current scroll range.
    pub(super) fn scroll_offset_of(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
    ) -> anyhow::Result<(f32, f32)> {
        let Some(&(x, y)) = document.scroll_offsets.get(&node) else {
            return Ok((0., 0.));
        };
        let (max_x, max_y) = self.scroll_range(document, index, node)?;
        Ok((x.min(max_x), y.min(max_y)))
    }
    /// The largest scroll position of an element's scroll area.
    fn scroll_range(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
    ) -> anyhow::Result<(f32, f32)> {
        let [.., client_width, client_height, scroll_width, scroll_height] =
            self.scroll_metrics_of(document, index, node)?;
        let range = |scroll: f32, client: f32| (scroll.round() - client.round()).max(0.);
        Ok((
            range(scroll_width, client_width),
            range(scroll_height, client_height),
        ))
    }
    /// Scrolls a scroll container of realm `index`'s document to `left`,
    /// `top` (`None` keeps an axis), clamped to its scroll range and rounded
    /// to pixels; whether it moved. Other elements do not scroll, and the
    /// `user` scrolls only along `overflow: scroll` or `auto` axes.
    pub(super) fn scroll_element(
        &mut self,
        document: &mut Document,
        index: usize,
        node: NodeId,
        left: Option<f32>,
        top: Option<f32>,
        user: bool,
    ) -> anyhow::Result<bool> {
        let (along_x, along_y) = self.scroll_axes(document, index, node, user)?;
        let (left, top) = (left.filter(|_| along_x), top.filter(|_| along_y));
        if left.is_none() && top.is_none() {
            return Ok(false);
        }
        let (max_x, max_y) = self.scroll_range(document, index, node)?;
        let (x0, y0) = self.scroll_offset_of(document, index, node)?;
        let clamp = |value: f32, max: f32| {
            if value.is_finite() {
                value.clamp(0., max).round()
            } else {
                0.
            }
        };
        let x = left.map_or(x0, |left| clamp(left, max_x));
        let y = top.map_or(y0, |top| clamp(top, max_y));
        if (x, y) == (x0, y0) {
            return Ok(false);
        }
        if (x, y) == (0., 0.) {
            document.scroll_offsets.remove(&node);
        } else {
            document.scroll_offsets.insert(node, (x, y));
        }
        self.touch();
        Ok(true)
    }
    /// Scrolls realm `index`'s viewport to `y`, clamped to its scroll range
    /// (layout is brought up to date first); returns the new offset. Only
    /// the top-level viewport scrolls: frames do not paint a scroll offset
    /// of their own yet, so theirs stays 0.
    fn scroll_viewport(&mut self, index: usize, y: f32) -> anyhow::Result<f32> {
        if index != 0 {
            return Ok(0.);
        }
        let entry = self.entry(index)?;
        let (document, view) = (Rc::clone(&entry.document), Rc::clone(&entry.view));
        let document = document
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        let Some(root) = document
            .children(document.root)
            .find(|&child| matches!(document.node(child).kind, NodeKind::Element(_)))
        else {
            return Ok(0.);
        };
        let [.., client_height, _, scroll_height] =
            self.scroll_metrics_of(&document, index, root)?;
        let y = if y.is_nan() { 0. } else { y };
        let y = y.clamp(0., (scroll_height - client_height).max(0.)).round();
        let mut view = view.borrow_mut();
        if view.inputs.scroll_y != y {
            view.inputs.scroll_y = y;
            if index != 0 {
                self.touch();
            } else {
                super::event_loop::note_scroll();
            }
        }
        Ok(y)
    }
    /// The element at viewport point (`x`, `y`) of `node`, which must be
    /// realm `index`'s document (else None); text hits report their element.
    pub(super) fn element_from_point(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
        x: f32,
        y: f32,
    ) -> anyhow::Result<Option<NodeId>> {
        if node != document.root {
            return Ok(None);
        }
        let entry = self.entry_mut(index)?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let (width, height, scroll) = (
            view.inputs.width as f32,
            view.inputs.height as f32,
            view.inputs.scroll_y,
        );
        if !(x >= 0. && y >= 0. && x < width && y < height) {
            return Ok(None);
        }
        let snapshot = entry.observations.get(document, &view, entry.epoch)?;
        let mut hit = snapshot.node_at(document, x, y, scroll, height);
        while let Some(id) = hit
            && !matches!(document.node(id).kind, NodeKind::Element(_))
        {
            hit = document.node(id).parent;
        }
        Ok(hit)
    }
    /// The client rects (border boxes in viewport coordinates) of an element.
    pub(super) fn client_rects_of(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
    ) -> anyhow::Result<Vec<crate::render::Rect>> {
        anyhow::ensure!(
            matches!(document.node(node).kind, NodeKind::Element(_)),
            "not an element"
        );
        if document.owner_document(node) != Some(document.root) || !document.in_document(node) {
            return Ok(Vec::new());
        }
        let entry = self.entry_mut(index)?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let snapshot = entry.observations.get(document, &view, entry.epoch)?;
        Ok(snapshot.rects(
            node,
            view.inputs.scroll_y,
            &document.scroll_offsets,
            view.inputs.height as f32,
        ))
    }
    /// The resolved value of `property` for an element (or its `pseudo`);
    /// layout-independent properties skip layout.
    pub(super) fn computed_resolved(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
        pseudo: &str,
        property: &str,
    ) -> anyhow::Result<String> {
        anyhow::ensure!(
            matches!(document.node(node).kind, NodeKind::Element(_)),
            "not an element"
        );
        if document.owner_document(node) != Some(document.root) || !document.in_document(node) {
            return Ok(String::new());
        }
        let entry = self.entry_mut(index)?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let (observations, epoch) = (&mut entry.observations, entry.epoch);
        Ok(if super::observation::layout_independent(property) {
            observations
                .styles_for(document, &view, epoch, Some(node))?
                .resolved(node, pseudo, property)
        } else {
            observations
                .get(document, &view, epoch)?
                .resolved(node, pseudo, property)
        })
    }
    /// The offset parent and border box of `node`, an element of realm
    /// `index`'s document; None when it has no layout box (only a realm's own
    /// document has layout; elements of documents made by script are never
    /// rendered).
    pub(super) fn offset_of(
        &mut self,
        document: &Document,
        index: usize,
        node: NodeId,
    ) -> anyhow::Result<Option<(Option<NodeId>, crate::render::Rect)>> {
        anyhow::ensure!(
            matches!(document.node(node).kind, NodeKind::Element(_)),
            "not an element"
        );
        if document.owner_document(node) != Some(document.root) || !document.in_document(node) {
            return Ok(None);
        }
        let entry = self.entry_mut(index)?;
        let view = Rc::clone(&entry.view);
        let view = view.borrow();
        let snapshot = entry.observations.get(document, &view, entry.epoch)?;
        Ok(snapshot.offset(document, node))
    }
    /// Conservative invalidation: failed/no-op mutations may dirty a frame,
    /// but a successful visible mutation must never be missed.
    pub(super) fn touch(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }
    /// Takes observer errors, pending delivery state, inserted script
    /// candidates and a deferred insertion after an operation, over every
    /// document of the agent (mutation observers are per agent).
    pub(super) fn settle(&mut self) -> Settled {
        let mut error = None;
        let mut pending = false;
        let mut reactions = false;
        let mut frames = false;
        for entry in self.docs.iter().flatten() {
            let Ok(mut document) = entry.document.try_borrow_mut() else {
                continue;
            };
            // Removed subtrees script cannot name (no handle) go back to the
            // arena.
            document.reclaim_detached(|node| self.ids.contains_key(&node));
            if error.is_none() {
                error = document.observers.take_error();
            }
            pending |= document.observers.pending() || document.slots_pending();
            reactions |= document.reactions_pending();
            frames |= document.frames_dirty();
        }
        super::bindings::set_reactions_pending(reactions);
        let scripts = if self.pending_scripts.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut self.pending_scripts)
                .into_iter()
                .filter(|node| {
                    self.doc_index(*node).is_ok_and(|index| {
                        self.docs[index].as_ref().is_some_and(|entry| {
                            entry
                                .document
                                .try_borrow()
                                .is_ok_and(|document| super::loading::is_script(&document, *node))
                        })
                    })
                })
                .collect()
        };
        Settled {
            error,
            pending,
            scripts,
            rerun: std::mem::take(&mut self.rerun_insertion),
            frames,
        }
    }
    pub(super) fn id(&mut self, node: NodeId) -> u32 {
        if let Some(id) = self.ids.get(node) {
            return id;
        }
        if let Some(id) = self.free_handles.pop() {
            self.nodes[id as usize - 1] = node;
            self.ids.insert(node, id);
            return id;
        }
        let id = self.nodes.len() as u32 + 1;
        self.nodes.push(node);
        self.ids.insert(node, id);
        id
    }
    /// Live nodes over every arena of the agent.
    fn live_nodes(&self) -> usize {
        self.docs
            .iter()
            .flatten()
            .filter_map(|entry| entry.document.try_borrow().ok())
            .map(|document| document.live_len())
            .sum()
    }
    /// Whether enough nodes accumulated since the last wrapper sweep (the
    /// live count doubled, or it nears the node budget) for another.
    pub(super) fn sweep_due(&self) -> bool {
        if !self.adopted.is_empty() {
            return false;
        }
        let live = self.live_nodes();
        live >= self.sweep_at.min(self.limits.max_nodes / 2)
            || super::bindings::canvas_bitmap_bytes() >= self.sweep_at_bitmaps
    }
    /// The wrapper sweep's candidates: for each detached subtree that script
    /// kept (see `Document::kept_roots`), the handles of its nodes, flat as
    /// `count, handle…`. Subtrees without handles go straight back to the
    /// reclaim queue.
    /// `current` is the calling native's document (borrowed by it).
    pub(super) fn sweep_groups(&mut self, current: &mut Document) -> Vec<u32> {
        let mut out = Vec::new();
        for entry in self.docs.iter().flatten() {
            let mut borrowed = entry.document.try_borrow_mut().ok();
            let document: &mut Document = match borrowed.as_deref_mut() {
                Some(document) => document,
                // RefCell::as_ptr does not borrow: this is the caller's document.
                None if std::ptr::eq(entry.document.as_ptr(), &*current) => &mut *current,
                None => continue,
            };
            document.reclaim_detached(|node| self.ids.contains_key(&node));
            for root in document.kept_roots() {
                let start = out.len();
                out.push(0);
                document.detached_subtree(root, |node| {
                    if let Some(handle) = self.ids.get(node) {
                        out.push(handle);
                    }
                });
                let count = out.len() - start - 1;
                if count == 0 {
                    out.truncate(start);
                } else {
                    out[start] = count as u32;
                }
            }
        }
        out
    }
    /// Forgets a handle whose wrapper the kernel found collected; its node
    /// becomes reclaimable and the handle reusable.
    pub(super) fn release_handle(&mut self, handle: u32) {
        let Some(&node) = handle
            .checked_sub(1)
            .and_then(|index| self.nodes.get(index as usize))
        else {
            return;
        };
        if self.ids.get(node) != Some(handle) {
            return;
        }
        self.ids.remove(node);
        if !self.pinned_handles.contains(&handle) {
            self.free_handles.push(handle);
        }
    }
    /// Ends a wrapper sweep: frees the kept subtrees nothing names any more
    /// and sets the next sweep's threshold.
    pub(super) fn finish_sweep(&mut self) {
        for entry in self.docs.iter().flatten() {
            let Ok(mut document) = entry.document.try_borrow_mut() else {
                continue;
            };
            document.requeue_kept();
            document.reclaim_detached(|node| self.ids.contains_key(&node));
        }
        let live = self.live_nodes();
        // Near the budget, sweep again after 5% more nodes; otherwise once the
        // live count doubled.
        let near = self.limits.max_nodes / 4 * 3;
        self.sweep_at = if live * 2 >= near {
            (live + live / 20).max(live + 1000)
        } else {
            (live * 2).max(SWEEP_MIN_NODES.min(self.limits.max_nodes / 2))
        };
        // Sweep again once canvas bitmaps grew by 256 MiB from what is
        // alive now.
        let bitmaps = super::bindings::canvas_bitmap_bytes();
        self.sweep_at_bitmaps = bitmaps.saturating_add(SWEEP_MIN_BITMAP_BYTES);
    }
    fn optional(&mut self, node: Option<NodeId>) -> Json {
        node.map_or(Json::Null, |n| json!(self.id(n)))
    }
    pub(super) fn node(&self, id: u32) -> anyhow::Result<NodeId> {
        id.checked_sub(1)
            .and_then(|i| self.nodes.get(i as usize))
            .copied()
            .ok_or_else(|| anyhow::anyhow!("invalid node handle"))
    }
    /// The kind code of a node: its kind id above the realm index of its arena.
    pub(super) fn kind_code(&self, kind: i32, node: NodeId) -> anyhow::Result<i32> {
        anyhow::ensure!(kind < 1 << (31 - REALM_BITS), "node kind limit exceeded");
        Ok(kind << REALM_BITS | self.doc_index(node)? as i32)
    }
    /// Moves `node`'s subtree from its own arena into `target` (another
    /// realm's arena): the subtree is copied with all node state, the old one
    /// detached, and every handle retargeted to the copy, so wrappers and
    /// their listeners keep their identity. Observer registrations on the
    /// moved nodes stay with the old nodes. Returns the moved node.
    pub(super) fn move_across(
        &mut self,
        target: &mut Document,
        node: NodeId,
    ) -> anyhow::Result<NodeId> {
        let source = Rc::clone(&self.entry(self.doc_index(node)?)?.document);
        let mut source = source
            .try_borrow_mut()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        let kind = &source
            .get(node)
            .ok_or_else(|| anyhow::anyhow!("invalid node handle"))?
            .kind;
        if matches!(kind, NodeKind::Document) {
            anyhow::bail!(DomError {
                name: "NotSupportedError",
                message: "documents cannot be adopted"
            });
        }
        if source.shadow_data(node).is_some() {
            anyhow::bail!(DomError {
                name: "HierarchyRequestError",
                message: "shadow roots cannot be adopted"
            });
        }
        let (moved, pairs, bytes) = super::tree::transplant(
            target,
            &source,
            node,
            self.remaining_bytes(),
            self.node_budget(target),
        )?;
        self.mutation_bytes += bytes;
        if let Some(parent) = source.node(node).parent {
            source.detach(node).map_err(anyhow::Error::msg)?;
            self.pending_scripts.push(parent);
        }
        // The old ids keep resolving to the same handles: mutation records
        // queued in the source document (the removal above among them) name
        // the old nodes, and must deliver the moved wrappers.
        for (old, new) in pairs {
            if let Some(handle) = self.ids.get(old) {
                self.nodes[handle as usize - 1] = new;
                self.ids.insert(new, handle);
                self.adopted.push(handle);
                self.pinned_handles.insert(handle);
            }
        }
        if !self.adopted.is_empty() {
            super::bindings::set_adopted_pending(true);
        }
        Ok(moved)
    }
    fn mutation_record(&mut self, record: Mutation) -> Json {
        json!({"type": record.kind, "target": self.id(record.target),
            "attributeName": record.attribute_name, "attributeNamespace": record.attribute_namespace,
            "oldValue": record.old_value,
            "addedNodes": record.added.into_iter().map(|n| self.id(n)).collect::<Vec<_>>(),
            "removedNodes": record.removed.into_iter().map(|n| self.id(n)).collect::<Vec<_>>(),
            "previousSibling": self.optional(record.previous), "nextSibling": self.optional(record.next)})
    }
    fn report_error(&mut self, message: &str) {
        if self.reported_errors.len() < 100 {
            self.reported_errors
                .push(message.chars().take(4096).collect());
        }
    }
    /// Parses `text` as a fragment in `context` and applies `change` with it
    /// (innerHTML, outerHTML, insertAdjacentHTML), within the mutation byte
    /// and node budgets.
    fn apply_markup(
        &mut self,
        document: &mut Document,
        change: MarkupChange,
        context: NodeId,
        text: &str,
        body_context: bool,
    ) -> anyhow::Result<()> {
        let remaining = self
            .limits
            .mutation_bytes
            .saturating_sub(self.mutation_bytes);
        anyhow::ensure!(text.len() <= remaining, "DOM mutation byte budget exceeded");
        let budget = self.node_budget(document);
        if let MarkupChange::Children(target) = change
            && let Some((plan, bytes)) = super::tree::try_fast_fragment_plan(
                document,
                context,
                text,
                body_context,
                remaining - text.len(),
                budget,
            )?
        {
            self.mutation_bytes += bytes + text.len();
            self.revision = self.revision.saturating_add(1);
            document
                .replace_children_with_plan(target, plan)
                .map_err(anyhow::Error::msg)?;
            self.pending_scripts.push(target);
            return Ok(());
        }
        let (fragment, bytes) = super::tree::parse_fragment_into(
            document,
            context,
            text,
            body_context,
            remaining - text.len(),
            budget,
        )?;
        self.mutation_bytes += bytes + text.len();
        if matches!(change, MarkupChange::Insert { .. }) && fragment.is_none() {
            return Ok(());
        }
        self.revision = self.revision.saturating_add(1);
        let changed_parent = match &change {
            MarkupChange::Children(parent)
            | MarkupChange::Element { parent, .. }
            | MarkupChange::Insert { parent, .. } => *parent,
        };
        if let Some(fragment) = fragment {
            document.record_created_reactions(fragment, changed_parent);
        }
        match change {
            MarkupChange::Children(target) => {
                document.replace_children_with_fragment(target, fragment)
            }
            MarkupChange::Element { parent, element } => match fragment {
                Some(fragment) => document.replace_node(parent, fragment, element),
                None => document.detach(element),
            },
            MarkupChange::Insert { parent, before } => document
                .insert_node(parent, fragment.expect("nonempty insertion"), before)
                .map(|_| ()),
        }
        .map_err(anyhow::Error::msg)?;
        self.pending_scripts.push(changed_parent);
        Ok(())
    }

    /// `innerHTML` setter of an element or shadow root (the typed native).
    pub(super) fn set_inner_html(
        &mut self,
        document: &mut Document,
        node: NodeId,
        text: &str,
    ) -> anyhow::Result<()> {
        let children = match &document.node(node).kind {
            NodeKind::Element(element) => element.template.unwrap_or(node),
            _ if document.shadow_data(node).is_some() => node,
            _ => anyhow::bail!("not an element or shadow root"),
        };
        self.apply_markup(
            document,
            MarkupChange::Children(children),
            node,
            text,
            false,
        )
    }

    /// The custom element reactions of every realm document, flat (see the
    /// `takeReactions` native).
    pub(super) fn take_reaction_items(&mut self) -> anyhow::Result<Vec<super::bindings::Item>> {
        use super::bindings::Item;
        use crate::dom::custom::Reaction;
        let reactions = self.each_document(|document| document.take_reactions())?;
        super::bindings::set_reactions_pending(false);
        let mut items = Vec::with_capacity(reactions.len() * 2);
        let text = |value: Option<String>| value.map_or(Item::Null, Item::Str);
        for reaction in reactions {
            match reaction {
                Reaction::Created(node) => {
                    items.extend([Item::Int(0), Item::Int(self.id(node) as i32)])
                }
                Reaction::Connected(node) => {
                    items.extend([Item::Int(1), Item::Int(self.id(node) as i32)])
                }
                Reaction::Disconnected(node) => {
                    items.extend([Item::Int(2), Item::Int(self.id(node) as i32)])
                }
                Reaction::Attribute {
                    node,
                    local,
                    namespace,
                    old,
                    value,
                } => items.extend([
                    Item::Int(3),
                    Item::Int(self.id(node) as i32),
                    Item::Str(local),
                    text(namespace),
                    text(old),
                    text(value),
                ]),
            }
        }
        Ok(items)
    }
    /// Runs `f` on every realm document in realm order (observer delivery
    /// spans the agent).
    fn each_document<T>(
        &self,
        mut f: impl FnMut(&mut Document) -> Vec<T>,
    ) -> anyhow::Result<Vec<T>> {
        let mut items = Vec::new();
        for entry in self.docs.iter().flatten() {
            let mut document = entry
                .document
                .try_borrow_mut()
                .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
            items.extend(f(&mut document));
        }
        Ok(items)
    }
    fn call(&mut self, request: &Request, realm: usize) -> anyhow::Result<Json> {
        let limits = self.limits;
        // Agent-wide and realm operations: no node argument.
        match request.op.as_str() {
            "viewport" => {
                let view = self.entry(realm)?.view.borrow();
                return Ok(
                    json!({"width":view.inputs.width, "height":view.inputs.height, "scrollY":view.inputs.scroll_y}),
                );
            }
            "observerCheckpoint" => return Ok(Json::Null),
            "cssProperties" => return Ok(json!(super::cssom::properties())),
            "observerBatch" => {
                let mut observers =
                    self.each_document(|document| document.observers.take_batch())?;
                observers.sort_unstable();
                observers.dedup();
                let slots = self.each_document(|document| document.take_signal_slots())?;
                return Ok(
                    json!({"observers":observers,"slots":slots.into_iter().map(|slot|self.id(slot)).collect::<Vec<_>>()}),
                );
            }
            "observerRecords" | "observerNotify" => {
                let observer = request.number(0)?;
                let notify = request.op == "observerNotify";
                let mut records = self.each_document(|document| {
                    if notify {
                        document.observers.notify(observer)
                    } else {
                        document.observers.take_records(observer)
                    }
                })?;
                // Each document's records are in order; merge them by the
                // order they were queued in.
                records.sort_by_key(|record| record.order);
                return Ok(json!(
                    records
                        .into_iter()
                        .map(|r| self.mutation_record(r))
                        .collect::<Vec<_>>()
                ));
            }
            "observersLive" => {
                // Observers that still observe a node of some document: the
                // others only had registrations in discarded documents.
                let mut observers =
                    self.each_document(|document| document.observers.observers().collect())?;
                observers.sort_unstable();
                observers.dedup();
                return Ok(json!(observers));
            }
            "observerDisconnect" => {
                let observer = request.number(0)?;
                self.each_document(|document| {
                    document.observers.disconnect(observer);
                    Vec::<()>::new()
                })?;
                return Ok(Json::Null);
            }
            "scrollViewport" => {
                let y = request
                    .args
                    .first()
                    .and_then(Json::as_f64)
                    .ok_or_else(|| anyhow::anyhow!("expected scroll offset"))?;
                return Ok(json!(self.scroll_viewport(realm, y as f32)?));
            }
            "requestNavigation" => {
                // The top-level document navigates the window; a child
                // document navigates its browsing context (GET only).
                // With a method, headers (JSON) and a body (code units
                // 0..=255): a form submission that sends a body.
                if realm == 0 {
                    let url = request.text(0)?.to_owned();
                    self.navigation = Some(match request.args.get(1).and_then(Json::as_str) {
                        Some(method) => {
                            let headers =
                                request.args.get(2).and_then(Json::as_str).unwrap_or("[]");
                            let body: Vec<u8> = request
                                .args
                                .get(3)
                                .and_then(Json::as_str)
                                .unwrap_or("")
                                .chars()
                                .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
                                .collect();
                            anyhow::ensure!(
                                body.len() <= crate::net::MAX_REQUEST_BODY,
                                "form submission too large"
                            );
                            crate::net::HttpRequest {
                                method: method.to_owned(),
                                url,
                                headers: serde_json::from_str(headers)?,
                                body,
                                script: None,
                            }
                            .encode()
                        }
                        None => url,
                    });
                } else if request.args.len() == 1 {
                    // A child document's location navigates its frame.
                    let url = request.text(0)?.to_owned();
                    super::browsing_context::navigate_realm(self, realm, url)?;
                }
                return Ok(Json::Null);
            }
            "cssSupports" => {
                let first = request.text(0)?;
                return Ok(json!(match request.args.get(1).and_then(Json::as_str) {
                    Some(value) => aero_style::supports_declaration(first, value),
                    None => aero_style::supports_condition(first),
                }));
            }
            "setClipboard" => {
                self.clipboard = Some(request.text(0)?.to_owned());
                return Ok(Json::Null);
            }
            "caretFromPoint" => {
                // The text position under realm-viewport point (x, y).
                let point = |i: usize| {
                    request
                        .args
                        .get(i)
                        .and_then(Json::as_f64)
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| anyhow::anyhow!("expected a point"))
                };
                let (x, y) = (point(0)? as f32, point(1)? as f32);
                let scroll = self.entry(realm)?.view.borrow().inputs.scroll_y;
                let caret = {
                    let entry = self.entry_mut(realm)?;
                    let document = Rc::clone(&entry.document);
                    let document = document
                        .try_borrow()
                        .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
                    let view = Rc::clone(&entry.view);
                    let view = view.borrow();
                    let snapshot =
                        entry
                            .observations
                            .get_reuse_interaction(&document, &view, entry.epoch)?;
                    crate::render::selection::caret_at(
                        snapshot.display_list(&document),
                        &document,
                        x,
                        y,
                        scroll,
                        &document.scroll_offsets,
                    )
                };
                return Ok(match caret {
                    Some((node, offset)) => json!([self.id(node), offset]),
                    None => Json::Null,
                });
            }
            "paintSelection" => {
                // The realm's selection to highlight; no arguments: none.
                let range = if request.args.len() == 4 {
                    Some(crate::render::selection::TextRange {
                        start: (self.node(request.number(0)?)?, request.number(1)?),
                        end: (self.node(request.number(2)?)?, request.number(3)?),
                    })
                } else {
                    None
                };
                let next = range.map(|range| (realm, range));
                // A realm clears only its own selection.
                let other = self.selection.is_some_and(|(owner, _)| owner != realm);
                if (next.is_some() || !other) && self.selection != next {
                    self.selection = next;
                    self.revision = self.revision.saturating_add(1);
                }
                return Ok(Json::Null);
            }
            "findText" => {
                // Find in page: a new query starts at its first match, the
                // same one moves to the next (or previous) match; an empty
                // query ends finding. Returns the count, the active match
                // and its top (document coordinates).
                let query = request.text(0)?.to_owned();
                let backward = request.args.get(1).and_then(Json::as_bool) == Some(true);
                if query.is_empty() {
                    if self.find.take().is_some() {
                        self.revision = self.revision.saturating_add(1);
                    }
                    self.found = Some((0, 0));
                    return Ok(json!({"count": 0, "active": 0, "top": null}));
                }
                let count = |agent: &mut Self, active: usize| {
                    agent.observe(0, |document, snapshot| {
                        crate::render::selection::find(
                            snapshot.display_list(document),
                            document,
                            &query,
                            active,
                        )
                    })
                };
                let mut active = match &self.find {
                    Some((current, active)) if *current == query => *active,
                    _ => 0,
                };
                let repeat = self
                    .find
                    .as_ref()
                    .is_some_and(|(current, _)| *current == query);
                let found = count(self, active)?;
                if repeat && found.count > 0 {
                    active = if backward {
                        (active + found.count - 1) % found.count
                    } else {
                        (active + 1) % found.count
                    };
                } else if found.count > 0 {
                    active = active.min(found.count - 1);
                }
                let found = count(self, active)?;
                self.find = Some((query, active));
                self.found = Some((
                    u32::try_from(found.count).unwrap_or(u32::MAX),
                    u32::try_from(active).unwrap_or(u32::MAX),
                ));
                self.revision = self.revision.saturating_add(1);
                return Ok(
                    json!({"count": found.count, "active": active, "top": found.active_top}),
                );
            }
            "selectedText" => {
                let Some((owner, range)) = self.selection.filter(|(owner, _)| *owner == realm)
                else {
                    return Ok(json!(""));
                };
                let text = self.observe(owner, |document, snapshot| {
                    crate::render::selection::selected_text(
                        snapshot.display_list(document),
                        document,
                        range,
                    )
                })?;
                return Ok(json!(text));
            }
            "openWindow" => {
                // A new tab for an absolute URL. Only with transient user
                // activation, which opening consumes (popup blocking).
                const MAX_OPEN: usize = 16;
                let url = request.text(0)?.to_owned();
                let background = request.args.get(1).and_then(Json::as_bool) == Some(true);
                let opened = consume_user_activation() && self.open_windows.len() < MAX_OPEN;
                if opened {
                    self.open_windows
                        .push(super::process::OpenWindow { url, background });
                }
                return Ok(json!(opened));
            }
            "downloadUrl" => {
                const MAX_DOWNLOADS: usize = 8;
                let url = request.text(0)?.to_owned();
                let filename = request.text(1).unwrap_or("").to_owned();
                let allowed = consume_user_activation() && self.downloads.len() < MAX_DOWNLOADS;
                if allowed {
                    self.downloads
                        .push(super::process::DownloadRequest { url, filename });
                }
                return Ok(json!(allowed));
            }
            "contextMenu" => {
                let mut menu: super::process::ContextMenu = serde_json::from_str(request.text(0)?)
                    .map_err(|error| anyhow::anyhow!("invalid context menu: {error}"))?;
                // Keep what the browser shows and copies reasonable.
                const MAX_TEXT: usize = 1 << 20;
                if menu.selection.len() > MAX_TEXT {
                    let mut end = MAX_TEXT;
                    while !menu.selection.is_char_boundary(end) {
                        end -= 1;
                    }
                    menu.selection.truncate(end);
                }
                menu.link = menu.link.filter(|url| url.len() <= 8192);
                menu.image = menu.image.filter(|url| url.len() <= 8192);
                self.context_menu = Some(menu);
                return Ok(Json::Null);
            }
            "openFilePicker" => {
                let picker: super::process::FilePicker = serde_json::from_str(request.text(0)?)
                    .map_err(|error| anyhow::anyhow!("invalid file picker: {error}"))?;
                anyhow::ensure!(picker.accept.len() <= 4096, "accept list too long");
                self.file_picker = Some(picker);
                return Ok(Json::Null);
            }
            // The chosen files (null: canceled, or none waiting).
            "takeChosenFiles" => {
                return Ok(match self.chosen_files.take().flatten() {
                    Some(files) => json!(files),
                    None => Json::Null,
                });
            }
            "openSelect" => {
                let popup: super::process::SelectPopup = serde_json::from_str(request.text(0)?)
                    .map_err(|error| anyhow::anyhow!("invalid select popup: {error}"))?;
                anyhow::ensure!(popup.options.len() <= 10_000, "too many options");
                self.select_popup = Some(popup);
                return Ok(Json::Null);
            }
            "inputResult" => {
                self.input_result = Some(
                    request
                        .args
                        .first()
                        .and_then(Json::as_bool)
                        .ok_or_else(|| anyhow::anyhow!("expected dispatch result"))?,
                );
                return Ok(Json::Null);
            }

            "reportError" => {
                self.report_error(request.text(0)?);
                return Ok(Json::Null);
            }
            "document" => {
                let root = self.entry(realm)?.document.borrow().root;
                return Ok(json!(self.id(root)));
            }
            "currentScript" => {
                let script = self.entry(realm)?.current_script;
                return Ok(self.optional(script));
            }
            // CSSOM rule lists keep each rule's source text.
            "cssRules" => return Ok(json!(super::cssom::split_rules(request.text(0)?))),
            // A declaration block given as text (CSSStyleRule.style): applies
            // one operation and returns the serialized block and the result.
            "declaration" => {
                use super::cssom::DeclarationBlock;
                let mut block = DeclarationBlock::parse(request.text(0)?)?;
                let value = match request.text(1)? {
                    "get" => json!(block.value(request.text(2)?)),
                    "priority" => json!(block.priority(request.text(2)?)),
                    "names" => json!(block.names),
                    "remove" => json!(block.remove(request.text(2)?)),
                    "set" => {
                        block.set(request.text(2)?, request.text(3)?, request.text(4)?)?;
                        Json::Null
                    }
                    "text" => {
                        block = DeclarationBlock::parse(request.text(2)?)?;
                        Json::Null
                    }
                    _ => anyhow::bail!("unknown declaration operation"),
                };
                return Ok(json!({"text": block.serialize(), "value": value}));
            }
            // Custom element reactions of every document, in order per
            // document: [kind, element, local name, namespace, old, value].
            "defineCustom" => {
                let name = request.text(0)?.to_owned();
                self.entry(realm)?
                    .document
                    .try_borrow_mut()
                    .map_err(|_| anyhow::anyhow!("document is in use by parser"))?
                    .define_custom_name(&name, Default::default());
                return Ok(Json::Null);
            }
            _ => {}
        }
        let node = self.node(request.id)?;
        let index = self.doc_index(node)?;
        let entry = self.entry(index)?;
        let (shared, view_state) = (Rc::clone(&entry.document), Rc::clone(&entry.view));
        let mut document = shared
            .try_borrow_mut()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        anyhow::ensure!(document.get(node).is_some(), "stale node handle");
        anyhow::ensure!(
            document.len() <= limits.max_nodes,
            "DOM node budget exceeded"
        );
        if matches!(request.op.as_str(), "setText" | "setAttribute") {
            self.charge(
                request
                    .args
                    .iter()
                    .filter_map(Json::as_str)
                    .map(str::len)
                    .sum(),
            )?;
        }
        if matches!(
            request.op.as_str(),
            "setText" | "setAttribute" | "removeAttribute" | "attachShadow" | "assignSlot"
        ) {
            self.touch();
        }
        if request.op == "attachShadow" {
            // The only one of these that leaves the document version alone
            // (the others mutate through `get_mut`; `assign_slot` bumps it).
            let entry = self.entry_mut(index)?;
            entry.epoch = entry.epoch.wrapping_add(1);
        }
        match request.op.as_str() {
            "linkHref" => {
                let NodeKind::Element(element) = &document.node(node).kind else {
                    anyhow::bail!("not an HTML link element");
                };
                anyhow::ensure!(
                    element.name.ns == html5ever::ns!(html) && &*element.name.local == "link",
                    "not an HTML link element"
                );
                let Some(href) = element.attr("href") else {
                    return Ok(json!(""));
                };
                return Ok(json!(
                    super::loading::document_base(&document, view_state.borrow().resource_url())
                        .resolve(href, None)
                        .map_or_else(|| href.to_owned(), |url| url.to_string())
                ));
            }
            "styleDisabled" => {
                let associated = document.is_connected(node);
                let NodeKind::Element(element) = &mut document
                    .get_mut(node)
                    .ok_or_else(|| anyhow::anyhow!("stale node handle"))?
                    .kind
                else {
                    anyhow::bail!("not an HTML style element");
                };
                anyhow::ensure!(
                    element.name.ns == html5ever::ns!(html) && &*element.name.local == "style",
                    "not an HTML style element"
                );
                let associated = associated
                    && element.attr("type").is_none_or(|value| {
                        value.trim().is_empty() || value.eq_ignore_ascii_case("text/css")
                    });
                if let Some(value) = request.args.first() {
                    let value = value
                        .as_bool()
                        .ok_or_else(|| anyhow::anyhow!("expected disabled boolean"))?;
                    if associated && element.stylesheet_disabled != value {
                        element.stylesheet_disabled = value;
                        self.revision = self.revision.saturating_add(1);
                    }
                }
                let disabled = associated && element.stylesheet_disabled;
                document.track_disabled_style(node, disabled);
                Ok(json!(disabled))
            }
            "scriptText" | "scriptSrc" | "scriptAsync" => {
                anyhow::ensure!(
                    super::loading::is_script(&document, node),
                    "not an HTML script element"
                );
                if request.op == "scriptText" {
                    return Ok(json!(super::loading::child_text(&document, node)));
                }
                if request.op == "scriptSrc" {
                    let NodeKind::Element(element) = &document.node(node).kind else {
                        unreachable!()
                    };
                    let Some(src) = element.attr("src") else {
                        return Ok(json!(""));
                    };
                    let view = view_state.borrow();
                    return Ok(json!(
                        super::loading::document_base(&document, view.resource_url())
                            .resolve(src, None)
                            .map_or_else(|| src.to_owned(), |url| url.to_string())
                    ));
                }
                if request.args.is_empty() {
                    let NodeKind::Element(element) = &document.node(node).kind else {
                        unreachable!()
                    };
                    return Ok(json!(
                        element.script.force_async || element.attr("async").is_some()
                    ));
                }
                let value = request.args[0]
                    .as_bool()
                    .ok_or_else(|| anyhow::anyhow!("expected boolean async flag"))?;
                let NodeKind::Element(element) = &mut document
                    .get_mut(node)
                    .ok_or_else(|| anyhow::anyhow!("stale node handle"))?
                    .kind
                else {
                    unreachable!()
                };
                element.script.force_async = false;
                if value {
                    document.set_attribute(node, "async", "")
                } else {
                    document.remove_attribute(node, "async")
                }
                .map_err(anyhow::Error::msg)?;
                self.revision = self.revision.saturating_add(1);
                Ok(Json::Null)
            }
            "eventPath" => {
                let composed = request
                    .args
                    .first()
                    .and_then(Json::as_bool)
                    .ok_or_else(|| anyhow::anyhow!("expected composed flag"))?;
                let path = document.event_path(node, composed, request.text(1)?);
                Ok(
                    json!({"clearTarget":path.clear_target,"entries":path.entries.into_iter().map(|entry|json!({"invocation":self.optional(entry.invocation),"target":self.id(entry.target),"atTarget":entry.at_target,"rootClosed":entry.root_closed,"slotClosed":entry.slot_closed})).collect::<Vec<_>>()}),
                )
            }
            "attachShadow" => {
                let options: crate::dom::shadow::ShadowOptions = serde_json::from_value(
                    request
                        .args
                        .first()
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("expected shadow options"))?,
                )?;
                anyhow::ensure!(
                    document.shadow_root(node).is_some()
                        || document.len() < self.node_budget(&document),
                    "DOM node budget exceeded"
                );
                let root = document
                    .attach_shadow(node, options)
                    .map_err(|message| DomError {
                        name: "NotSupportedError",
                        message,
                    })?;
                Ok(json!(self.id(root)))
            }
            "shadowRoot" => {
                use crate::dom::shadow::ShadowMode;
                anyhow::ensure!(
                    matches!(document.node(node).kind, NodeKind::Element(_)),
                    "not an element"
                );
                Ok(self.optional(document.shadow_root(node).filter(|root| {
                    document.shadow_data(*root).unwrap().options.mode == ShadowMode::Open
                })))
            }
            "shadowInfo" => {
                let data = document
                    .shadow_data(node)
                    .ok_or_else(|| anyhow::anyhow!("not a shadow root"))?;
                Ok(
                    json!({"host":self.id(data.host),"mode":data.options.mode.as_str(),"slotAssignment":data.options.slot_assignment.as_str(),"delegatesFocus":data.options.delegates_focus,"clonable":data.options.clonable,"serializable":data.options.serializable}),
                )
            }
            "treeRoot" => {
                let composed = request
                    .args
                    .first()
                    .and_then(Json::as_bool)
                    .ok_or_else(|| anyhow::anyhow!("expected composed flag"))?;
                Ok(self.optional(if composed {
                    document.shadow_including_root(node)
                } else {
                    document.tree_root(node)
                }))
            }
            "assignedSlot" => {
                use crate::dom::shadow::ShadowMode;
                anyhow::ensure!(
                    matches!(
                        document.node(node).kind,
                        NodeKind::Element(_) | NodeKind::Text(_)
                    ),
                    "not a slottable"
                );
                Ok(self.optional(document.assigned_slot(node).filter(|slot| {
                    document
                        .tree_root(*slot)
                        .and_then(|root| document.shadow_data(root))
                        .is_some_and(|data| data.options.mode == ShadowMode::Open)
                })))
            }
            "assignedNodes" | "assignSlot" => {
                anyhow::ensure!(document.is_slot(node), "not a slot");
                if request.op == "assignSlot" {
                    let handles: Vec<_> = request
                        .args
                        .first()
                        .and_then(Json::as_array)
                        .ok_or_else(|| anyhow::anyhow!("expected slottables"))?
                        .iter()
                        .map(|value| {
                            let slottable = self.node(
                                value
                                    .as_u64()
                                    .and_then(|n| u32::try_from(n).ok())
                                    .ok_or_else(|| anyhow::anyhow!("invalid slottable handle"))?,
                            )?;
                            anyhow::ensure!(
                                document.get(slottable).is_some(),
                                "slottable belongs to another document"
                            );
                            Ok(slottable)
                        })
                        .collect::<anyhow::Result<_>>()?;
                    document
                        .assign_slot(node, &handles)
                        .map_err(anyhow::Error::msg)?;
                    Ok(Json::Null)
                } else {
                    let flatten = request
                        .args
                        .first()
                        .and_then(Json::as_bool)
                        .ok_or_else(|| anyhow::anyhow!("expected flatten flag"))?;
                    Ok(json!(
                        document
                            .assigned_nodes(node, flatten)
                            .into_iter()
                            .map(|node| self.id(node))
                            .collect::<Vec<_>>()
                    ))
                }
            }
            "rootId" => {
                anyhow::ensure!(
                    matches!(
                        document.node(node).kind,
                        NodeKind::Document | NodeKind::Fragment
                    ),
                    "not a document or fragment"
                );
                let value = request.text(0)?;
                let mut pending: Vec<_> = document.children(node).collect();
                pending.reverse();
                let mut found = None;
                while let Some(node) = pending.pop() {
                    if matches!(&document.node(node).kind,NodeKind::Element(e) if e.attr("id")==Some(value))
                    {
                        found = Some(node);
                        break;
                    }
                    let mut child = document.node(node).last_child;
                    while let Some(node) = child {
                        pending.push(node);
                        child = document.node(node).previous_sibling;
                    }
                }
                Ok(self.optional(found))
            }
            // Upgrade candidates in shadow-including tree order: elements of
            // `node`'s subtree named `name` (any defined name for null).
            "customCandidates" => {
                let name = request.args.first().and_then(Json::as_str);
                let nodes = document.custom_candidates(node, name);
                Ok(json!(
                    nodes
                        .into_iter()
                        .map(|node| self.id(node))
                        .collect::<Vec<_>>()
                ))
            }
            "setAdoptedSheets" => {
                anyhow::ensure!(
                    matches!(document.node(node).kind, NodeKind::Document)
                        || document.shadow_data(node).is_some(),
                    "not a document or shadow root"
                );
                let sheets: Vec<std::sync::Arc<str>> = request
                    .args
                    .first()
                    .and_then(Json::as_array)
                    .ok_or_else(|| anyhow::anyhow!("expected style sheet texts"))?
                    .iter()
                    .map(|text| text.as_str().map(Into::into))
                    .collect::<Option<_>>()
                    .ok_or_else(|| anyhow::anyhow!("expected style sheet texts"))?;
                self.charge(sheets.iter().map(|text| text.len()).sum())?;
                document.set_adopted_sheets(node, sheets);
                self.touch();
                Ok(Json::Null)
            }
            // The source of an element's sheet: a `<style>` element's text
            // (or its CSSOM-edited rules), a `<link>`'s loaded resource.
            "sheetText" => {
                let NodeKind::Element(element) = &document.node(node).kind else {
                    anyhow::bail!("not a style sheet owner");
                };
                let local = &*element.name.local;
                if local == "style" {
                    return Ok(match document.sheet_text(node) {
                        Some(text) => json!({"text": text, "edited": true}),
                        None => json!({"text": document.text_content(node), "edited": false}),
                    });
                }
                let edited = document.sheet_text(node).map(str::to_owned);
                if let Some(text) = edited {
                    return Ok(json!({"text": text, "edited": true}));
                }
                let Some(href) = element.attr("href") else {
                    return Ok(json!({"text": null, "edited": false}));
                };
                let view = view_state.borrow();
                let url = super::loading::document_base(&document, view.resource_url())
                    .resolve(href, None);
                let text = url.and_then(|url| {
                    view.inputs
                        .resources
                        .iter()
                        .find(|resource| resource.url == url.as_str())
                        .and_then(|resource| resource.bytes.as_ref())
                        .map(|bytes| crate::style::decode_stylesheet(bytes))
                });
                Ok(json!({"text": text, "edited": false}))
            }
            // A cheap stand-in for `sheetText` that changes whenever it may:
            // CSSOM rule lists re-read the (possibly large) text only then.
            "sheetStamp" => {
                let NodeKind::Element(element) = &document.node(node).kind else {
                    anyhow::bail!("not a style sheet owner");
                };
                let edited = document
                    .sheet_text(node)
                    .map_or(-1, |text| text.len() as i64);
                let loaded = match element.attr("href") {
                    Some(href) if &*element.name.local != "style" => {
                        let view = view_state.borrow();
                        super::loading::document_base(&document, view.resource_url())
                            .resolve(href, None)
                            .and_then(|url| {
                                view.inputs
                                    .resources
                                    .iter()
                                    .find(|resource| resource.url == url.as_str())
                                    .and_then(|resource| resource.bytes.as_ref())
                                    .map(|bytes| bytes.len() as i64)
                            })
                            .unwrap_or(-1)
                    }
                    _ => -1,
                };
                Ok(json!(format!("{}:{edited}:{loaded}", document.version())))
            }
            "setSheetText" => {
                let text = request
                    .args
                    .first()
                    .and_then(Json::as_str)
                    .map(str::to_owned);
                self.charge(text.as_ref().map_or(0, String::len))?;
                document.set_sheet_text(node, text);
                self.touch();
                Ok(Json::Null)
            }
            "sheetOwners" => {
                anyhow::ensure!(
                    node == document.root,
                    "only a realm's document has style sheets"
                );
                let owners = crate::style::stylesheet_owner_nodes(&document);
                Ok(json!(
                    owners
                        .into_iter()
                        .map(|node| self.id(node))
                        .collect::<Vec<_>>()
                ))
            }
            "scrollMetrics" => Ok(json!(self.scroll_metrics_of(&document, index, node)?)),
            "elementFromPoint" => {
                let number = |i: usize| {
                    request
                        .args
                        .get(i)
                        .and_then(Json::as_f64)
                        .ok_or_else(|| anyhow::anyhow!("expected coordinates"))
                };
                let (x, y) = (number(0)? as f32, number(1)? as f32);
                let hit = self.element_from_point(&document, index, node, x, y)?;
                Ok(self.optional(hit))
            }
            "offset" => {
                let Some((parent, rect)) = self.offset_of(&document, index, node)? else {
                    return Ok(
                        json!({"parent": null, "top": 0, "left": 0, "width": 0, "height": 0}),
                    );
                };
                Ok(
                    json!({"parent": self.optional(parent), "top": rect.y, "left": rect.x,
                    "width": rect.width, "height": rect.height}),
                )
            }
            "innerText" => {
                anyhow::ensure!(
                    matches!(document.node(node).kind, NodeKind::Element(_)),
                    "not an element"
                );
                // Only a realm's own document has layout; elements of documents
                // made by script are never rendered.
                let rendered = document.owner_document(node) == Some(document.root)
                    && document.in_document(node);
                let view = view_state.borrow();
                let snapshot = if rendered {
                    let entry = self.entry_mut(index)?;
                    Some(entry.observations.get(&document, &view, entry.epoch)?)
                } else {
                    None
                };
                Ok(json!(
                    snapshot
                        .and_then(|snapshot| snapshot.inner_text(&document, node))
                        .unwrap_or_else(|| document.text_content(node))
                ))
            }
            "computedResolved" => Ok(json!(self.computed_resolved(
                &document,
                index,
                node,
                request.text(0)?,
                request.text(1)?
            )?)),
            "clientRects" => Ok(json!(
                self.client_rects_of(&document, index, node)?
                    .into_iter()
                    .map(super::observation::rect_json)
                    .collect::<Vec<_>>()
            )),
            "computedNames" => {
                anyhow::ensure!(
                    matches!(document.node(node).kind, NodeKind::Element(_)),
                    "not an element"
                );
                let view = view_state.borrow();
                let entry = self.entry_mut(index)?;
                let styles =
                    entry
                        .observations
                        .styles_for(&document, &view, entry.epoch, Some(node))?;
                Ok(json!(styles.names(node, request.text(0)?)))
            }
            "innerHTML" | "outerHTML" | "adjacentHTML" => {
                if request.args.is_empty() && request.op != "adjacentHTML" {
                    return Ok(json!(if request.op == "innerHTML" {
                        super::markup::inner(&document, node)?
                    } else {
                        super::markup::outer(&document, node)?
                    }));
                }
                let children = match &document.node(node).kind {
                    NodeKind::Element(element) => element.template.unwrap_or(node),
                    _ if request.op == "innerHTML" && document.shadow_data(node).is_some() => node,
                    _ => anyhow::bail!("not an element or shadow root"),
                };
                let (change, context, text, body_context) = match request.op.as_str() {
                    "innerHTML" => (
                        MarkupChange::Children(children),
                        node,
                        request.text(0)?,
                        false,
                    ),
                    "outerHTML" => {
                        let Some(parent) = document.node(node).parent else {
                            return Ok(Json::Null);
                        };
                        anyhow::ensure!(
                            !matches!(document.node(parent).kind, NodeKind::Document),
                            "cannot replace the document element"
                        );
                        (
                            MarkupChange::Element {
                                parent,
                                element: node,
                            },
                            parent,
                            request.text(0)?,
                            false,
                        )
                    }
                    _ => {
                        let position = request.text(0)?.to_ascii_lowercase();
                        let (parent, before) = match position.as_str() {
                            "beforebegin" | "afterend" => {
                                let parent = document.node(node).parent.ok_or_else(|| {
                                    anyhow::anyhow!("adjacent insertion requires a parent")
                                })?;
                                anyhow::ensure!(
                                    !matches!(document.node(parent).kind, NodeKind::Document),
                                    "adjacent insertion cannot use a document parent"
                                );
                                (
                                    parent,
                                    if position == "beforebegin" {
                                        Some(node)
                                    } else {
                                        document.node(node).next_sibling
                                    },
                                )
                            }
                            "afterbegin" => (node, document.node(node).first_child),
                            "beforeend" => (node, None),
                            _ => anyhow::bail!("invalid adjacent HTML position"),
                        };
                        let body_context = matches!(&document.node(parent).kind, NodeKind::Element(e) if e.name.ns == html5ever::ns!(html) && &*e.name.local == "html");
                        (
                            MarkupChange::Insert { parent, before },
                            parent,
                            request.text(1)?,
                            body_context,
                        )
                    }
                };
                self.apply_markup(&mut document, change, context, text, body_context)?;
                Ok(Json::Null)
            }
            "cssGet" | "cssSet" | "cssRemove" | "cssText" | "cssNames" | "cssPriority" => {
                use super::bindings::CssOp;
                let op = match request.op.as_str() {
                    "cssGet" => CssOp::Get(request.text(0)?),
                    "cssPriority" => CssOp::Priority(request.text(0)?),
                    "cssNames" => CssOp::Names,
                    "cssRemove" => CssOp::Remove(request.text(0)?),
                    "cssSet" => CssOp::Set(request.text(0)?, request.text(1)?, request.text(2)?),
                    _ if request.args.is_empty() => CssOp::Text(None),
                    _ => CssOp::Text(Some(request.text(0)?)),
                };
                self.css(&mut document, node, op)
            }
            "observe" => {
                let options: ObserverOptions = serde_json::from_value(
                    request
                        .args
                        .get(1)
                        .ok_or_else(|| anyhow::anyhow!("expected observer options"))?
                        .clone(),
                )?;
                document
                    .observers
                    .observe(request.number(0)?, node, options)
                    .map_err(anyhow::Error::msg)?;
                Ok(Json::Null)
            }
            "templateContent" => {
                let NodeKind::Element(e) = &document.node(node).kind else {
                    anyhow::bail!("not a template");
                };
                Ok(self.optional(e.template))
            }
            "clone" => {
                if document.shadow_data(node).is_some() {
                    anyhow::bail!(DomError {
                        name: "NotSupportedError",
                        message: "cannot clone a shadow root"
                    });
                }
                let deep = request
                    .args
                    .first()
                    .and_then(Json::as_bool)
                    .ok_or_else(|| anyhow::anyhow!("expected clone depth"))?;
                let budget = self.node_budget(&document);
                let (cloned, bytes) = super::tree::clone_node(
                    &mut document,
                    node,
                    deep,
                    limits.mutation_bytes.saturating_sub(self.mutation_bytes),
                    budget,
                )?;
                self.mutation_bytes += bytes;
                if let Some(owner) = document.owner_document(node)
                    && owner != document.root
                {
                    document.adopt_into(cloned, owner);
                }
                Ok(json!(self.id(cloned)))
            }
            "collectionNames" => {
                let members = super::collections::members(
                    &document,
                    node,
                    request.text(0)?,
                    request.text(1)?,
                )?;
                Ok(json!(
                    super::collections::names(&document, &members)
                        .into_iter()
                        .map(|(name, node)| (name, self.id(node)))
                        .collect::<Vec<_>>()
                ))
            }
            "setText" => {
                self.set_text(&mut document, node, request.text(0)?)?;
                Ok(Json::Null)
            }
            "getAttribute" => Ok(json!(super::bindings::attribute(
                &document,
                node,
                request.text(0)?
            )?)),
            "setAttribute" => {
                self.set_attribute(&mut document, node, request.text(0)?, request.text(1)?)?;
                Ok(Json::Null)
            }
            "removeAttribute" => {
                document
                    .remove_attribute(node, request.text(0)?)
                    .map_err(anyhow::Error::msg)?;
                Ok(Json::Null)
            }
            _ => anyhow::bail!("unknown DOM operation"),
        }
    }
}

pub(super) unsafe extern "C" fn dispatch(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    // Catch Rust panics inside the callback; unwinding across C is forbidden.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        let realm = current_realm(raw.as_ptr());
        if argc != 1 {
            mozjs::error::throw_type_error(&mut cx, c"host call needs one request");
            return false;
        }
        let value = Handle::from_raw(args.get(0));
        let Ok(ConversionResult::Success(text)) = String::from_jsval(&mut cx, value, ()) else {
            return false;
        };
        // Conversion may invoke JS; take the DOM borrow only after it completes,
        // and release it before allocating the return string or reporting errors.
        let request = (|| -> anyhow::Result<Request> {
            anyhow::ensure!(
                text.len() <= limits().script_bytes,
                "DOM operation exceeds size limit"
            );
            Ok(serde_json::from_str(&text)?)
        })();
        if std::env::var_os("AERO_TRACE_CALLS").is_some()
            && let Ok(request) = &request
        {
            eprintln!("aero-call {}", request.op);
        }
        loop {
            let result = request
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error}"))
                .and_then(|request| {
                    with_agent(|agent| {
                        let result = agent.call(request, realm);
                        let settled = agent.settle();
                        Ok((settled.check(result), settled))
                    })
                });
            let mut settled = None;
            let response = match result {
                Ok((Ok(result), outcome)) => {
                    let response = json!({"value":result,"mutationPending":outcome.pending});
                    settled = Some(outcome);
                    response
                }
                Ok((Err(error), outcome)) => error_response(&error, outcome.pending),
                Err(error) => error_response(&error, delivery_pending()),
            }
            .to_string();
            let chars = super::bindings::encode_utf16(&response);
            rooted!(&in(cx) let string = JS_NewUCStringCopyN(&mut cx,chars.as_ptr(),chars.len()));
            if string.get().is_null() {
                return false;
            }
            args.rval().set(StringValue(&*string.get()));
            let Some(Settled {
                pending,
                scripts,
                rerun,
                frames,
                ..
            }) = settled
            else {
                break;
            };
            // Return storage is rooted and every TLS/DOM borrow ended before JS.
            if !after_mutation(&mut cx, pending, scripts, frames) {
                return false;
            }
            if !rerun {
                break;
            }
        }
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// Whether any document has observer or slotchange delivery pending.
pub(super) fn delivery_pending() -> bool {
    AGENT.with(|slot| {
        slot.try_borrow().ok().is_some_and(|slot| {
            slot.as_ref().is_some_and(|agent| {
                agent.docs.iter().flatten().any(|entry| {
                    entry.document.try_borrow().is_ok_and(|document| {
                        document.observers.pending() || document.slots_pending()
                    })
                })
            })
        })
    })
}

fn error_response(error: &anyhow::Error, pending: bool) -> Json {
    json!({"error":error.to_string(),"exception":error.downcast_ref::<DomError>().map(|error|error.name),"mutationPending":pending})
}

/// Shared post-mutation path for the JSON and native bridges, run after the
/// return value is stored and every borrow ended: browsing contexts of
/// connected and disconnected iframes (with their synchronous about:blank
/// loads), then deliver observer records before inserted scripts run (when
/// both are pending), then run the scripts. False when the VM failed and an
/// exception or interruption is pending.
pub(super) fn after_mutation(
    cx: &mut JSContext,
    pending: bool,
    scripts: Vec<NodeId>,
    frames: bool,
) -> bool {
    if frames && !super::browsing_context::update(cx) {
        return false;
    }
    if pending && !scripts.is_empty() {
        // SAFETY: Called by the owning VM thread inside an active realm with no
        // native borrow held; the result value is rooted.
        unsafe {
            rooted!(&in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx.raw_cx()));
            rooted!(&in(cx) let mut value = UndefinedValue());
            let options = mozjs::rust::CompileOptionsWrapper::new(
                cx,
                c"aero-script-checkpoint.js".to_owned(),
                1,
            );
            if mozjs::rust::evaluate_script(
                cx,
                global.handle(),
                "globalThis[Symbol.for('aero.observers')].flush()",
                value.handle_mut(),
                options,
            )
            .is_err()
            {
                return false;
            }
        }
    }
    execute_inserted_scripts(cx, scripts);
    true
}

struct DynamicScriptGuard {
    realm: usize,
    previous: Option<NodeId>,
}
impl Drop for DynamicScriptGuard {
    fn drop(&mut self) {
        AGENT.with(|slot| {
            if let Ok(mut slot) = slot.try_borrow_mut()
                && let Some(agent) = slot.as_mut()
            {
                if let Ok(entry) = agent.entry_mut(self.realm) {
                    entry.current_script = self.previous;
                }
                agent.dynamic_depth -= 1;
            }
        });
    }
}

/// Prepares and runs inserted script elements, each in the realm of its own
/// document (a parent can insert scripts into a child realm's document).
fn execute_inserted_scripts(cx: &mut JSContext, candidates: Vec<NodeId>) {
    use super::loading::Prepared;
    use mozjs::rust::CompileOptionsWrapper;
    for node in candidates {
        let source = AGENT.with(|slot| {
            let mut slot = slot.try_borrow_mut().ok()?;
            let agent = slot.as_mut()?;
            let realm = agent.doc_index(node).ok()?;
            let limits = agent.limits;
            let allow_async = agent.allow_async;
            let entry = agent.entry_mut(realm).ok()?;
            let prepared = super::loading::prepare(&mut entry.document.borrow_mut(), node, false)?;
            let source = match prepared {
                Prepared::Inline(source) => source,
                Prepared::Module {
                    src,
                    code,
                    line,
                    asynchronous,
                    integrity,
                } => {
                    if entry.external_count >= limits.script_resources {
                        agent.report_error("external script count exceeds limit");
                        return None;
                    }
                    let resources = super::loading::document_base(
                        &entry.document.borrow(),
                        entry.view.borrow().resource_url(),
                    );
                    let root = match src {
                        Some(src) => super::loading::ModuleRoot::Url(
                            resources.resolve(&src, None).map(|url| url.to_string()),
                        ),
                        None => super::loading::ModuleRoot::Inline {
                            code,
                            line,
                            base: resources
                                .base()
                                .map_or_else(|| "about:blank".into(), |url| url.to_string()),
                        },
                    };
                    entry.external_count += 1;
                    // Module graphs of every realm are driven by the session
                    // (the module maps are per realm), so the request joins
                    // the top-level queue.
                    agent
                        .top_mut()
                        .external_scripts
                        .push_back(super::loading::ExternalRequest {
                            node,
                            url: None,
                            asynchronous,
                            fetch: super::loading::Fetch {
                                integrity,
                                charset: None,
                            },
                            module: Some((realm, root)),
                        });
                    return None;
                }
                Prepared::ImportMap { code, external } => {
                    let result = if external {
                        Err("external import maps are not supported".to_owned())
                    } else {
                        let base = super::loading::document_base(
                            &entry.document.borrow(),
                            entry.view.borrow().resource_url(),
                        )
                        .base()
                        .map(|url| url.to_string());
                        super::modules::register_import_map(realm, base.as_deref(), &code)
                    };
                    if let Err(error) = result {
                        agent.report_error(&error);
                    }
                    return None;
                }
                Prepared::External {
                    src,
                    asynchronous,
                    fetch,
                    ..
                } => {
                    if asynchronous && !allow_async {
                        agent.report_error(
                            "dynamic async external script loading is not implemented",
                        );
                        return None;
                    }
                    if entry.external_count >= limits.script_resources {
                        agent.report_error("external script count exceeds limit");
                        return None;
                    }
                    let url = if src.trim().is_empty() {
                        None
                    } else {
                        super::loading::document_base(
                            &entry.document.borrow(),
                            entry.view.borrow().resource_url(),
                        )
                        .resolve(&src, None)
                        .map(|url| url.to_string())
                    };
                    // Child realm loads are queued on their own document; the
                    // session drives the top-level document's queue.
                    entry.external_count += 1;
                    entry
                        .external_scripts
                        .push_back(super::loading::ExternalRequest {
                            node,
                            url,
                            asynchronous,
                            fetch,
                            module: None,
                        });
                    return None;
                }
            };
            if agent.dynamic_depth >= 64 {
                agent.report_error("dynamic script nesting limit exceeded");
                return None;
            }
            if source.code.len() > limits.script_bytes
                || source.code.len()
                    > limits
                        .total_script_bytes
                        .saturating_sub(agent.dynamic_bytes)
            {
                agent.report_error("dynamic script byte budget exceeded");
                return None;
            }
            agent.dynamic_bytes += source.code.len();
            agent.dynamic_depth += 1;
            let global = agent.global(realm);
            let entry = agent.entry_mut(realm).ok()?;
            let guard = DynamicScriptGuard {
                realm,
                previous: entry.current_script,
            };
            entry.current_script = {
                let document = entry.document.borrow();
                document
                    .tree_root(node)
                    .filter(|root| document.shadow_data(*root).is_none())
                    .map(|_| node)
            };
            Some((source, guard, global))
        });
        let Some((source, guard, global)) = source else {
            continue;
        };
        // SAFETY: Called by the owning VM thread with an active script realm. All
        // native borrows ended before evaluation, and every VM value is rooted.
        let error = unsafe {
            let global = if global.is_null() {
                mozjs::jsapi::CurrentGlobalOrNull(cx.raw_cx())
            } else {
                global
            };
            rooted!(&in(cx) let global = global);
            rooted!(&in(cx) let mut value = UndefinedValue());
            let (name, line) = source.origin(document_url);
            let name =
                std::ffi::CString::new(name.replace('\0', "%00")).expect("NUL bytes replaced");
            let options = CompileOptionsWrapper::new(cx, name, line);
            super::modules::evaluate_classic(
                cx,
                global.handle(),
                &source.code,
                value.handle_mut(),
                options,
                source.name.as_deref(),
            )
            .is_err()
            .then(|| {
                let mut realm = AutoRealm::new_from_handle(cx, global.handle());
                let (_, cx) = realm.global_and_reborrow();
                report_exception(cx)
            })
            .flatten()
        };
        drop(guard);
        if let Some(error) = error {
            AGENT.with(|slot| {
                if let Ok(mut slot) = slot.try_borrow_mut()
                    && let Some(agent) = slot.as_mut()
                {
                    agent.report_error(&error)
                }
            });
        }
        // Nested script execution does not introduce a microtask checkpoint while
        // the invoking author script remains on the VM stack.
    }
}

/// Clears the pending exception and describes it as `message (file:line:col)`
/// followed by the stack captured with an Error object, when there is one.
pub(super) fn take_exception(cx: &mut JSContext) -> String {
    rooted!(&in(cx) let mut exception = UndefinedValue());
    take_exception_value(cx, exception.handle_mut()).0
}

/// Where an exception was thrown: file, line and column (empty and 0 when
/// unknown).
type Location = (String, u32, u32);

/// `take_exception`, also storing the exception value and returning where it
/// was thrown.
fn take_exception_value(
    cx: &mut JSContext,
    mut exception: mozjs::rust::MutableHandleValue,
) -> (String, Location) {
    let unknown = || (String::new(), 0, 0);
    unsafe {
        if !JS_IsExceptionPending(cx) {
            return ("script interrupted or VM failure".into(), unknown());
        }
        let info = mozjs::rust::error_info_from_exception_stack(cx, exception.reborrow());
        JS_ClearPendingException(cx);
        let Some(info) = info else {
            return ("unprintable script exception".into(), unknown());
        };
        rooted!(&in(cx) let string = ToString(cx, exception.handle()));
        let mut text = match NonNull::new(string.get()) {
            Some(string) => mozjs::conversions::jsstr_to_string(cx, string),
            None => {
                JS_ClearPendingException(cx);
                info.message
            }
        };
        if !info.filename.is_empty() {
            text = format!("{text} ({}:{}:{})", info.filename, info.line, info.col);
        }
        if exception.get().is_object() {
            rooted!(&in(cx) let object = exception.get().to_object());
            rooted!(&in(cx) let stack = ExceptionStackOrNull(object.handle()));
            rooted!(&in(cx) let mut trace = std::ptr::null_mut::<mozjs::jsapi::JSString>());
            if !stack.get().is_null()
                && BuildStackString(
                    cx,
                    std::ptr::null_mut(),
                    stack.handle(),
                    trace.handle_mut(),
                    0,
                    mozjs::jsapi::StackFormat::Default,
                )
                && let Some(trace) = NonNull::new(trace.get())
            {
                let trace = mozjs::conversions::jsstr_to_string(cx, trace);
                let trace = trace.trim_end();
                if !trace.is_empty() {
                    text.push('\n');
                    text.push_str(trace);
                }
            }
            JS_ClearPendingException(cx);
        }
        (text, (info.filename, info.line, info.col))
    }
}

/// Global reserved slot holding the realm's error kernel (ui_events.js):
/// `report(0, error, file, line, column)` fires `error` at the global for an
/// uncaught exception, `report(1, promise, reason)` fires
/// `unhandledrejection`; each returns true when the event was canceled.
pub(super) const ERROR_SLOT: u32 = 4;

/// `errorInit(report)`: stores the calling realm's error kernel.
pub(super) unsafe extern "C" fn error_init(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let kernel = args.get(0).get();
        let global = mozjs::jsapi::CurrentGlobalOrNull(raw);
        if !kernel.is_object() || global.is_null() {
            let Some(raw) = NonNull::new(raw) else {
                return false;
            };
            let mut cx = JSContext::from_ptr(raw);
            mozjs::error::throw_type_error(&mut cx, c"expected an error kernel");
            return false;
        }
        mozjs::jsapi::JS_SetReservedSlot(global, ERROR_SLOT, &kernel);
        args.rval().set(UndefinedValue());
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// Calls the current realm's error kernel with `arguments`; true when the
/// event it fired was canceled. Exceptions of the kernel itself are dropped
/// (listener exceptions were reported inside it).
///
/// # Safety
/// The caller entered a realm; `arguments` is rooted.
unsafe fn call_error_kernel(
    cx: &mut JSContext,
    arguments: &mozjs::jsapi::HandleValueArray,
) -> bool {
    unsafe {
        let global = mozjs::jsapi::CurrentGlobalOrNull(cx.raw_cx());
        if global.is_null() {
            return false;
        }
        rooted!(&in(cx) let global = global);
        let mut slot = UndefinedValue();
        mozjs::glue::JS_GetReservedSlot(global.get(), ERROR_SLOT, &mut slot);
        rooted!(&in(cx) let kernel = slot);
        if !kernel.get().is_object() {
            return false;
        }
        rooted!(&in(cx) let mut result = UndefinedValue());
        let ok = JS_CallFunctionValue(
            cx,
            global.handle(),
            kernel.handle(),
            arguments,
            result.handle_mut(),
        );
        if !ok {
            JS_ClearPendingException(cx);
        }
        ok && result.get().is_boolean() && result.get().to_boolean()
    }
}

/// HTML "report the exception" for the pending exception, in the realm the
/// caller entered: fires `error` (an ErrorEvent) at its global, so
/// `window.onerror` and error listeners see it. Returns the console text
/// unless a listener canceled the event. A termination (no exception) is
/// never dispatched.
pub(super) fn report_exception(cx: &mut JSContext) -> Option<String> {
    unsafe {
        if !JS_IsExceptionPending(cx) {
            return Some(take_exception(cx));
        }
        rooted!(&in(cx) let mut exception = UndefinedValue());
        let (text, (file, line, column)) = take_exception_value(cx, exception.handle_mut());
        rooted!(&in(cx) let file = super::bindings::new_string(cx, &file));
        if file.get().is_null() {
            JS_ClearPendingException(cx);
            return Some(text);
        }
        rooted!(&in(cx) let arguments = mozjs::gc::ValueArray::new([
            mozjs::jsval::Int32Value(0),
            exception.get(),
            StringValue(&*file.get()),
            mozjs::jsval::DoubleValue(f64::from(line)),
            mozjs::jsval::DoubleValue(f64::from(column)),
        ]));
        let canceled = call_error_kernel(cx, &mozjs::jsapi::HandleValueArray::from(&arguments));
        (!canceled).then_some(text)
    }
}

/// Fires `unhandledrejection` (a PromiseRejectionEvent) at the global of the
/// realm the caller entered; true when a listener canceled it.
///
/// # Safety
/// `promise` and `reason` are rooted by the caller.
pub(super) unsafe fn report_rejection(
    cx: &mut JSContext,
    promise: *mut JSObject,
    reason: Value,
) -> bool {
    unsafe {
        rooted!(&in(cx) let arguments = mozjs::gc::ValueArray::new([
            mozjs::jsval::Int32Value(1),
            mozjs::jsval::ObjectValue(promise),
            reason,
        ]));
        call_error_kernel(cx, &mozjs::jsapi::HandleValueArray::from(&arguments))
    }
}

pub(super) fn set_loading(loading: bool) {
    AGENT.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut()
            && let Some(agent) = slot.as_mut()
        {
            agent.top_mut().loading = loading;
        }
    });
}
pub(super) fn is_loading() -> bool {
    AGENT.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|slot| slot.as_ref().map(|agent| agent.top().loading))
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Agent {
        fn call0(&mut self, request: &Request) -> anyhow::Result<Json> {
            self.call(request, 0)
        }
    }

    #[test]
    fn host_observations_refresh_after_cssom_markup_parser_and_view_changes() {
        let document = Rc::new(RefCell::new(
            crate::parser::parse(
                br#"<!doctype html><style>
        #box{width:10px;height:20px}@media(min-width:500px){#box{width:50px}}
        </style><div id=box></div>"#,
            )
            .unwrap(),
        ));
        let node = document.borrow().get_element_by_id("box").unwrap();
        let view = Rc::new(RefCell::new(
            super::super::view::ViewState::new(super::super::ScriptView {
                width: 320,
                height: 200,
                ..Default::default()
            })
            .unwrap(),
        ));
        let _guard = AgentGuard::install(
            Rc::clone(&document),
            Rc::clone(&view),
            false,
            Default::default(),
        )
        .unwrap();
        let call = |op: &str, args| {
            AGENT.with(|slot| {
                let mut slot = slot.borrow_mut();
                let agent = slot.as_mut().unwrap();
                let id = agent.id(node);
                agent.call(
                    &Request {
                        op: op.to_owned(),
                        id,
                        args,
                    },
                    0,
                )
            })
        };
        let builds = || {
            AGENT.with(|slot| {
                slot.borrow().as_ref().unwrap().docs[0]
                    .as_ref()
                    .unwrap()
                    .observations
                    .builds
            })
        };
        let rects = call("clientRects", Vec::new()).unwrap();
        assert_eq!(rects[0]["width"], json!(10.));
        call("cssGet", vec![json!("width")]).unwrap();
        assert_eq!(call("clientRects", Vec::new()).unwrap(), rects);
        assert_eq!(builds(), 1);
        call("cssSet", vec![json!("width"), json!("20px"), json!("")]).unwrap();
        call("innerHTML", vec![json!("<span>changed</span>")]).unwrap();
        assert_eq!(builds(), 1, "mutations do not synchronously observe layout");
        assert_eq!(
            call("clientRects", Vec::new()).unwrap()[0]["width"],
            json!(20.)
        );
        assert_eq!(builds(), 2);
        document
            .borrow_mut()
            .set_attribute(node, "style", "width:30px")
            .unwrap();
        mark_parser_progress();
        assert_eq!(
            call("clientRects", Vec::new()).unwrap()[0]["width"],
            json!(30.)
        );
        assert_eq!(builds(), 3);
        // Parser progress that changed nothing keeps a shadow-free
        // document's observations (a child frame parsing, for one).
        mark_parser_progress();
        call("clientRects", Vec::new()).unwrap();
        assert_eq!(builds(), 3, "shadow-free documents keep their layout");
        // A declarative shadow root attached by the parser leaves the
        // document version alone; parser progress still invalidates.
        {
            let mut document = document.borrow_mut();
            let root = document.create(NodeKind::Fragment);
            document
                .attach_shadow_fragment(node, root, Default::default(), true)
                .unwrap();
        }
        mark_parser_progress();
        call("clientRects", Vec::new()).unwrap();
        assert_eq!(builds(), 4, "parser progress invalidates observations");
        call("removeAttribute", vec![json!("style")]).unwrap();
        update_viewport(super::super::ScriptViewport {
            width: 640,
            height: 300,
            scroll_y: 5.,
        })
        .unwrap();
        assert_eq!(
            call("clientRects", Vec::new()).unwrap()[0]["width"],
            json!(50.)
        );
        assert_eq!(
            call("computedResolved", vec![json!(""), json!("width")]).unwrap(),
            json!("50px")
        );
        assert_eq!(builds(), 5);
        assert_eq!(
            rects[0]["width"],
            json!(10.),
            "old response remains a snapshot"
        );
    }

    #[test]
    fn rejected_html_fragments_preserve_live_tree_and_allow_clearing_at_node_capacity() {
        let document = Rc::new(RefCell::new(
            crate::parser::parse(b"<div id=box><b>old</b></div>").unwrap(),
        ));
        let node = document.borrow().get_element_by_id("box").unwrap();
        let mut host = Agent::new(
            Rc::clone(&document),
            Rc::new(RefCell::new(
                super::super::view::ViewState::new(Default::default()).unwrap(),
            )),
            false,
            Default::default(),
        );
        host.top_mut().loading = false;
        assert_eq!(host.id(node), 1);
        let request = |text: String| Request {
            op: "innerHTML".into(),
            id: 1,
            args: vec![json!(text)],
        };
        let before = document.borrow().dump();
        let count = document.borrow().len();
        assert!(
            host.call0(&request("x".repeat(crate::parser::MAX_HTML_BYTES + 1)))
                .unwrap_err()
                .to_string()
                .contains("exceed")
        );
        assert_eq!(document.borrow().len(), count);
        assert_eq!(document.borrow().dump(), before);
        assert_eq!(host.mutation_bytes, 0);
        assert!(
            host.call0(&request("<div>".repeat(600)))
                .unwrap_err()
                .to_string()
                .contains("depth limit")
        );
        assert_eq!(document.borrow().len(), count);
        assert_eq!(document.borrow().dump(), before);
        let text = "<p>new</p>".to_owned();
        host.mutation_bytes = host.limits.mutation_bytes - text.len();
        assert!(
            host.call0(&request(text))
                .unwrap_err()
                .to_string()
                .contains("mutation byte budget")
        );
        assert_eq!(document.borrow().len(), count);
        assert_eq!(document.borrow().dump(), before);
        assert_eq!(host.revision, 0);
        for op in ["outerHTML", "adjacentHTML"] {
            let args = if op == "outerHTML" {
                vec![json!("<p>new</p>")]
            } else {
                vec![json!("beforeend"), json!("<p>new</p>")]
            };
            assert!(
                host.call0(&Request {
                    op: op.into(),
                    id: 1,
                    args
                })
                .unwrap_err()
                .to_string()
                .contains("mutation byte budget")
            );
            assert_eq!(document.borrow().len(), count);
            assert_eq!(document.borrow().dump(), before);
            assert_eq!(host.revision, 0);
        }
        host.mutation_bytes = 0;
        while document.borrow().len() < crate::parser::MAX_NODES {
            document.borrow_mut().create(NodeKind::Fragment);
        }
        assert!(
            host.call0(&request("<p>new</p>".into()))
                .unwrap_err()
                .to_string()
                .contains("node budget")
        );
        assert_eq!(document.borrow().dump(), before);
        host.call0(&request(String::new())).unwrap();
        assert_eq!(document.borrow().len(), crate::parser::MAX_NODES);
        assert!(document.borrow().node(node).first_child.is_none());
        assert_eq!(host.revision, 1);
        host.call0(&Request {
            op: "adjacentHTML".into(),
            id: 1,
            args: vec![json!("beforeend"), json!("")],
        })
        .unwrap();
        assert_eq!(host.revision, 1);
        host.call0(&Request {
            op: "outerHTML".into(),
            id: 1,
            args: vec![json!("")],
        })
        .unwrap();
        assert!(document.borrow().node(node).parent.is_none());
        assert_eq!(document.borrow().len(), crate::parser::MAX_NODES);
        assert_eq!(host.revision, 2);
    }

    #[test]
    fn rejected_cssom_mutations_preserve_native_block_attribute_and_revision() {
        let document = Rc::new(RefCell::new(
            crate::parser::parse(b"<div id=box></div>").unwrap(),
        ));
        let node = document.borrow().get_element_by_id("box").unwrap();
        let mut host = Agent::new(
            Rc::clone(&document),
            Rc::new(RefCell::new(
                super::super::view::ViewState::new(Default::default()).unwrap(),
            )),
            false,
            Default::default(),
        );
        host.top_mut().loading = false;
        assert_eq!(host.id(node), 1);
        let request = |op: &str, args: Vec<Json>| Request {
            op: op.to_owned(),
            id: 1,
            args,
        };
        let pending = format!("margin:var(--gap,{}); --gap:3px", "x".repeat(1024));
        host.call0(&request("cssText", vec![json!(pending)]))
            .unwrap();
        assert!(host.mutation_bytes >= pending.len());
        host.call0(&request(
            "cssSet",
            vec![json!("margin-left"), json!("20px"), json!("")],
        ))
        .unwrap();
        let before = document.borrow().node(node).kind.clone();
        let revision = host.revision;
        host.mutation_bytes = host.limits.mutation_bytes - 1;
        assert!(
            host.call0(&request(
                "cssSet",
                vec![json!("padding"), json!("8px"), json!("")]
            ))
            .unwrap_err()
            .to_string()
            .contains("byte budget")
        );
        let document = document.borrow();
        let (NodeKind::Element(before), NodeKind::Element(after)) =
            (&before, &document.node(node).kind)
        else {
            unreachable!()
        };
        assert_eq!(after.attr("style"), before.attr("style"));
        assert_eq!(after.inline_style, before.inline_style);
        assert_eq!(host.revision, revision);
    }

    #[test]
    fn observations_are_per_document_and_style_reads_skip_layout() {
        let view = || super::super::view::ViewState::new(Default::default()).unwrap();
        let top = Rc::new(RefCell::new(
            crate::parser::parse(b"<div id=a style='width:10px;height:5px'></div>").unwrap(),
        ));
        let a = top.borrow().get_element_by_id("a").unwrap();
        let mut host = Agent::new(
            Rc::clone(&top),
            Rc::new(RefCell::new(view())),
            false,
            Default::default(),
        );
        host.top_mut().loading = false;
        let child = crate::parser::parse(
            b"<style>p{color:red;width:30px;height:4px}</style><p id=b>x</p><div id=h>y</div>",
        )
        .unwrap();
        let (b, h) = (
            child.get_element_by_id("b").unwrap(),
            child.get_element_by_id("h").unwrap(),
        );
        let realm = host.add_document(child, view(), 0).unwrap();
        let (a, b, h) = (host.id(a), host.id(b), host.id(h));
        let request = |op: &str, id, args| Request {
            op: op.to_owned(),
            id,
            args,
        };
        let builds = |host: &Agent, realm: usize| {
            let cache = &host.docs[realm].as_ref().unwrap().observations;
            (cache.builds, cache.style_builds)
        };
        let width = |host: &mut Agent, id, realm| {
            host.call(&request("clientRects", id, Vec::new()), realm)
                .unwrap()[0]["width"]
                .clone()
        };
        assert_eq!(width(&mut host, a, 0), json!(10.));
        assert_eq!(width(&mut host, b, realm), json!(30.));
        host.call(
            &request("setAttribute", b, vec![json!("style"), json!("color:blue")]),
            realm,
        )
        .unwrap();
        assert_eq!(width(&mut host, a, 0), json!(10.));
        assert_eq!(
            builds(&host, 0),
            (1, 0),
            "another document's mutation keeps this snapshot"
        );
        let resolved = |host: &mut Agent, property: &str| {
            host.call(
                &request("computedResolved", b, vec![json!(""), json!(property)]),
                realm,
            )
            .unwrap()
        };
        assert_eq!(resolved(&mut host, "color"), json!("rgb(0, 0, 255)"));
        assert_eq!(resolved(&mut host, "display"), json!("block"));
        assert_eq!(builds(&host, realm), (1, 1), "style reads share a cascade");
        assert_eq!(resolved(&mut host, "width"), json!("30px"));
        assert_eq!(resolved(&mut host, "color"), json!("rgb(0, 0, 255)"));
        assert_eq!(builds(&host, realm), (2, 1));
        assert_eq!(width(&mut host, h, realm), json!(784.));
        host.call(
            &request(
                "attachShadow",
                h,
                vec![
                    json!({"mode": "open", "delegatesFocus": false, "serializable": false,
                    "clonable": false, "slotAssignment": "named"}),
                ],
            ),
            realm,
        )
        .unwrap();
        assert!(
            host.call(&request("clientRects", h, Vec::new()), realm)
                .unwrap()[0]["height"]
                == json!(0.),
            "an attached shadow root hides the light children"
        );
        assert_eq!(builds(&host, realm), (3, 1));
        assert_eq!(builds(&host, 0), (1, 0));
    }
}
