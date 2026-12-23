//! Browsing contexts of iframe elements and the loader of each document.
//!
//! Every document being loaded has a `DocumentLoader` (its parser, the
//! parser-blocking script and the paused script); the top-level document's
//! is driven by the session (`mod.rs`), the others are child loads stepped
//! from the same resource loop. All of them share the session's `Scheduler`,
//! whose script lists and stylesheets are per document, so a parser-blocking
//! script blocks only its own document and network completions reach the
//! document that asked for them.
//!
//! An iframe inserted into a connected document gets a browsing context at
//! once (`update`, run after every mutation): a child realm with an initial
//! about:blank document, in the agent's compartment. Without `src` or
//! `srcdoc` the iframe load event steps run during the insertion. A `src`
//! (resolved against the embedding document's base URL) or `srcdoc` starts
//! a navigation: its document fetch replaces any earlier one, and when the
//! response arrives (`commit`) a new realm and document replace the old ones
//! (contentWindow and contentDocument switch then) and the child load runs.
//! The child's window `load` queues a task in the embedding realm that fires
//! `load` at the iframe (iframe.js). Removing the iframe discards the
//! context: its loads, timers, animation frames and idle callbacks.
//! Cross-origin documents get realms of their own origin, which script sees
//! through cross-origin window objects (window.js).
//! References: https://html.spec.whatwg.org/#the-iframe-element,
//! #navigate, #garbage-collection-and-browsing-contexts.
use super::{
    ScriptView, SourceStep,
    host::{self, Frame, with_agent},
    loading::{self, Source},
    modules,
    scheduling::{DocumentResponse, Schedule, Scheduler},
    view::{self, ViewState},
};
use crate::dom::{Document, NodeId};
use anyhow::Result;
use mozjs::context::JSContext;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

/// The parser state of one loading document.
pub(super) struct DocumentLoader {
    pub realm: usize,
    pub document: Rc<RefCell<Document>>,
    pub view: Rc<RefCell<ViewState>>,
    parser: crate::parser::ScriptParser,
    /// The parser reached the end of the input (deferred scripts remain).
    parsed: bool,
    /// A parser script held back while reactions or observers run first.
    paused_script: Option<NodeId>,
    /// The parser-blocking external script (a scheduler id).
    blocking: Option<u64>,
    /// A parser-inserted inline script waiting for blocking stylesheets.
    inline_blocking: Option<Source>,
    /// After the load, the host (a progressive renderer process) supplies
    /// the stylesheets of newly inserted links; this loader only fires their
    /// events.
    pub host_styles: bool,
}

impl Drop for DocumentLoader {
    fn drop(&mut self) {
        self.finish_parsing();
    }
}

/// One step of a document's parser loop.
pub(super) enum ParseStep {
    /// Evaluate this source (in its realm) next.
    Ready(Source),
    /// State changed; step again after the caller refreshed resources.
    Continue,
    /// Waiting for a resource (a blocking script, deferred scripts or
    /// stylesheets).
    Blocked,
    /// Parsing and the deferred scripts are done.
    Done,
}

impl DocumentLoader {
    pub fn new(
        realm: usize,
        document: Rc<RefCell<Document>>,
        view: Rc<RefCell<ViewState>>,
        bytes: &[u8],
        max_nodes: usize,
    ) -> Result<Self> {
        let parser = crate::parser::ScriptParser::new(bytes, Rc::clone(&document), max_nodes)?;
        document.borrow_mut().parsers += 1;
        Ok(Self {
            parser,
            realm,
            document,
            view,
            parsed: false,
            paused_script: None,
            blocking: None,
            inline_blocking: None,
            host_styles: false,
        })
    }

    pub fn new_streaming(
        realm: usize,
        document: Rc<RefCell<Document>>,
        view: Rc<RefCell<ViewState>>,
        initial_bytes: &[u8],
        max_nodes: usize,
    ) -> Result<Self> {
        let mut parser =
            crate::parser::ScriptParser::new_streaming(Rc::clone(&document), max_nodes);
        if !initial_bytes.is_empty() {
            parser.feed(initial_bytes, false)?;
        }
        document.borrow_mut().parsers += 1;
        Ok(Self {
            parser,
            realm,
            document,
            view,
            parsed: false,
            paused_script: None,
            blocking: None,
            inline_blocking: None,
            host_styles: false,
        })
    }

    pub fn feed_html(&mut self, bytes: &[u8], eof: bool) -> Result<()> {
        if !self.parsed {
            self.parser.feed(bytes, eof)?;
        }
        Ok(())
    }

    /// The parser no longer holds nodes of the document (its open elements).
    fn finish_parsing(&mut self) {
        if !self.parsed {
            self.parsed = true;
            if let Ok(mut document) = self.document.try_borrow_mut() {
                document.parsers = document.parsers.saturating_sub(1);
            }
        }
    }

    /// Internal code evaluated in this document's realm.
    fn realm_source(&self, code: &str) -> Source {
        let mut source = Source::inline(code.into());
        source.realm = Some(self.realm);
        source
    }
    pub fn lifecycle(&self, hook: &str) -> Source {
        self.realm_source(&format!("globalThis[Symbol.for('aero.lifecycle')].{hook}"))
    }
    /// Starts and supplies this document's stylesheets (asynchronous
    /// loaders); true while a parser-inserted sheet blocks scripts.
    pub fn synchronize_styles(&self, scheduler: &mut Scheduler<'_>) -> Result<bool> {
        let start = !self.host_styles || host::is_loading();
        view::synchronize_async_styles(scheduler, self.realm, start, &self.document, &self.view)
    }
    /// Serial loaders fetch stylesheets before each parser script.
    fn serial_styles(&self, scheduler: &mut Scheduler<'_>, allow_async: bool) -> Result<()> {
        if !allow_async && let Some(loader) = scheduler.loader.as_deref_mut() {
            view::synchronize_styles(
                &self.document,
                &self.view,
                Some(&mut |url| loader.blocking(url)),
            )?;
        }
        Ok(())
    }

    /// Advances the parser to its next script: a source to run, or why it
    /// waits. `styles_pending` holds scripts back behind blocking sheets.
    pub fn parse_step(
        &mut self,
        scheduler: &mut Scheduler<'_>,
        styles_pending: bool,
        allow_async: bool,
    ) -> Result<ParseStep> {
        if self.inline_blocking.is_some() || self.blocking.is_some() {
            if !styles_pending && let Some(source) = self.inline_blocking.take() {
                return Ok(ParseStep::Ready(source));
            }
            if !styles_pending
                && let Some(id) = self.blocking
                && let Some(source) = scheduler.take(id)
            {
                self.blocking = None;
                return Ok(ParseStep::Ready(source));
            }
            return Ok(ParseStep::Blocked);
        }
        if self.parsed {
            self.serial_styles(scheduler, allow_async)?;
            if scheduler.deferred_front(self.realm).is_none() {
                return Ok(ParseStep::Done);
            }
            if !styles_pending && let Some(source) = scheduler.take_deferred(self.realm) {
                return Ok(ParseStep::Ready(source));
            }
            return Ok(ParseStep::Blocked);
        }
        let node = if let Some(node) = self.paused_script.take() {
            node
        } else {
            let next = self.parser.next_script()?;
            host::mark_parser_progress();
            match next {
                crate::parser::NextScript::Script(node) => node,
                crate::parser::NextScript::NeedMoreHtml => {
                    self.serial_styles(scheduler, allow_async)?;
                    if allow_async {
                        self.synchronize_styles(scheduler)?;
                    }
                    return Ok(ParseStep::Blocked);
                }
                crate::parser::NextScript::Done => {
                    self.serial_styles(scheduler, allow_async)?;
                    if allow_async {
                        self.synchronize_styles(scheduler)?;
                    }
                    self.finish_parsing();
                    return Ok(if scheduler.deferred_front(self.realm).is_some() {
                        ParseStep::Ready(self.lifecycle("interactive()"))
                    } else {
                        ParseStep::Done
                    });
                }
            }
        };
        // Custom element reactions to parsed elements run before the
        // script, then pending observer records are delivered.
        if self.document.borrow().reactions_pending() {
            self.paused_script = Some(node);
            return Ok(ParseStep::Ready(
                self.realm_source("globalThis[Symbol.for('aero.customElements')]()"),
            ));
        }
        if self.document.borrow().observers.pending() {
            self.paused_script = Some(node);
            return Ok(ParseStep::Ready(
                self.realm_source("globalThis[Symbol.for('aero.observers')].flush()"),
            ));
        }
        self.serial_styles(scheduler, allow_async)?;
        let prepared = loading::prepare(&mut self.document.borrow_mut(), node, true);
        let url = self.view.borrow().resource_url().map(str::to_owned);
        match prepared {
            None => {}
            Some(loading::Prepared::Module {
                src,
                code,
                line,
                asynchronous,
                integrity,
            }) => {
                if let Err(error) = host::reserve_external(self.realm) {
                    // Past the per-document script limit, further scripts
                    // fail to load (they fire `error`); the page goes on.
                    let mut source = self.realm_source("");
                    source.error = Some(error.to_string());
                    source.event = Some((node, "error"));
                    return Ok(ParseStep::Ready(source));
                }
                let resources = loading::document_base(&self.document.borrow(), url.as_deref());
                let root = match src {
                    Some(src) => loading::ModuleRoot::Url(
                        resources.resolve(&src, None).map(|url| url.to_string()),
                    ),
                    None => loading::ModuleRoot::Inline {
                        code,
                        line,
                        base: resources
                            .base()
                            .map_or_else(|| "about:blank".into(), |url| url.to_string()),
                    },
                };
                // Parser-inserted modules join the deferred list in document
                // order (with classic defer scripts) unless they are async.
                let schedule = if asynchronous {
                    Schedule::Async
                } else {
                    Schedule::Deferred
                };
                let id = scheduler.start_module(self.realm, node, schedule)?;
                modules::request_graph(id, node, self.realm, root, integrity);
            }
            Some(loading::Prepared::ImportMap { code, external }) => {
                let result = if external {
                    Err("external import maps are not supported".to_owned())
                } else {
                    let base = loading::document_base(&self.document.borrow(), url.as_deref())
                        .base()
                        .map(|url| url.to_string());
                    modules::register_import_map(self.realm, base.as_deref(), &code)
                };
                if let Err(error) = result {
                    let mut source = self.realm_source("");
                    source.error = Some(error);
                    return Ok(ParseStep::Ready(source));
                }
            }
            Some(loading::Prepared::Inline(source)) => {
                if !allow_async {
                    return Ok(ParseStep::Ready(source));
                }
                self.inline_blocking = Some(source);
            }
            Some(loading::Prepared::External {
                src,
                defer,
                asynchronous,
                fetch,
            }) => {
                anyhow::ensure!(
                    scheduler.loader.is_some(),
                    "external script elements are not implemented without a resource loader"
                );
                anyhow::ensure!(
                    !asynchronous || allow_async,
                    "async script elements are not implemented by the serial resource loader"
                );
                if let Err(error) = host::reserve_external(self.realm) {
                    // Past the per-document script limit, further scripts
                    // fail to load (they fire `error`); the page goes on.
                    let mut source = self.realm_source("");
                    source.error = Some(error.to_string());
                    source.event = Some((node, "error"));
                    return Ok(ParseStep::Ready(source));
                }
                let url = if src.trim().is_empty() {
                    None
                } else {
                    loading::document_base(&self.document.borrow(), url.as_deref())
                        .resolve(&src, None)
                        .map(|url| url.to_string())
                };
                let schedule = if asynchronous {
                    Schedule::Async
                } else if defer {
                    Schedule::Deferred
                } else {
                    Schedule::Blocking
                };
                let id = scheduler.start_fetch(self.realm, node, url, schedule, fetch)?;
                if schedule == Schedule::Blocking {
                    self.blocking = Some(id);
                }
            }
        }
        Ok(ParseStep::Continue)
    }
}

/// The load of a navigated child document.
struct ChildLoad {
    loader: DocumentLoader,
    /// The realm of the iframe's document (whose `load` waits for this one).
    parent: usize,
    /// DOMContentLoaded ran; waiting for the document's resources.
    parsed: bool,
}

/// What a navigation loads.
enum Target {
    Url(String),
    Srcdoc(String),
    /// A new about:blank document (a later `src` change to about:blank or
    /// removal of both attributes), with its URL (about:blank, maybe with a
    /// query or fragment).
    Blank(String),
}
struct Request {
    frame: NodeId,
    navigation: u64,
    target: Target,
}

/// Session state the resource loop picks up: navigations to start, child
/// loads to step, and discarded documents and frames whose requests the
/// scheduler must drop.
#[derive(Default)]
struct State {
    loads: Vec<ChildLoad>,
    requests: VecDeque<Request>,
    discarded: Vec<usize>,
    discarded_frames: Vec<NodeId>,
    /// Worker realms that closed (`close()`, `terminate()`), discarded at
    /// the next update: their own code may still be running.
    closed_workers: Vec<usize>,
}
thread_local! { static STATE: RefCell<Option<State>> = const { RefCell::new(None) }; }

fn with_state<T: Default>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|slot| match slot.try_borrow_mut() {
        Ok(mut slot) => slot.as_mut().map(f).unwrap_or_default(),
        Err(_) => T::default(),
    })
}

/// The browsing context state of one session.
pub(super) struct FramesGuard;
impl FramesGuard {
    pub fn install() -> Self {
        STATE.with(|slot| *slot.borrow_mut() = Some(State::default()));
        Self
    }
}
impl Drop for FramesGuard {
    fn drop(&mut self) {
        let state = STATE.with(|slot| slot.borrow_mut().take());
        drop(state);
    }
}

const INITIAL_DOCUMENT: &[u8] = b"<html><head></head><body></body></html>";

/// The viewport of an iframe's document: the iframe's content box in its
/// document's layout, or 300x150 (clamped to the accepted viewport range).
fn frame_size(agent: &mut host::Agent, parent: usize, frame: NodeId) -> (u32, u32) {
    let size = agent
        .observe(parent, |_, snapshot| snapshot.content_size(frame))
        .ok()
        .flatten()
        .filter(|(width, height)| *width > 0. && *height > 0.);
    let (width, height) = size.unwrap_or((300., 150.));
    (
        (width.round() as u32).clamp(64, 4096),
        (height.round() as u32).clamp(1, 4096),
    )
}

/// What processing an iframe's `srcdoc`/`src` attributes asks for.
enum Next {
    /// Nothing: the URL is one of the embedding documents' (an iframe may
    /// not nest its own ancestors).
    Stay,
    /// The URL matches about:blank: the initial insertion keeps the initial
    /// document and runs the iframe load event steps at once; later
    /// changes navigate to a new about:blank document (with this URL).
    Blank(String),
    Navigate(Target),
}

/// Processes an iframe's attributes. `src` resolves against the iframe's
/// document base URL; a missing or unparsable one is about:blank.
/// Reference: https://html.spec.whatwg.org/#shared-attribute-processing-steps-for-iframe-and-frame-elements.
fn navigation_target(parent: usize, src: Option<String>, srcdoc: Option<String>) -> Next {
    if let Some(srcdoc) = srcdoc {
        return Next::Navigate(Target::Srcdoc(srcdoc));
    }
    let Some(src) = src.filter(|src| !src.trim().is_empty()) else {
        return Next::Blank("about:blank".into());
    };
    let base = host::base_url(parent).and_then(|base| url::Url::parse(&base).ok());
    let Ok(mut url) = url::Url::options()
        .base_url(base.as_ref())
        .parse(src.trim())
    else {
        return Next::Blank("about:blank".into());
    };
    if url.scheme() == "about" && url.path() == "blank" {
        return Next::Blank(url.into());
    }
    let target = url.to_string();
    url.set_fragment(None);
    // An ancestor's document with the same URL (fragments aside) stops the
    // navigation, so a page framing itself does not recurse.
    let recursive = with_agent(|agent| {
        let mut realm = Some(parent);
        while let Some(index) = realm {
            let entry = agent.entry(index)?;
            if let Some(ancestor) = entry
                .url()
                .and_then(|ancestor| url::Url::parse(&ancestor).ok())
                && ancestor[..url::Position::AfterQuery] == url[..url::Position::AfterQuery]
            {
                return Ok(true);
            }
            realm = entry.parent;
        }
        Ok(false)
    })
    .unwrap_or(false);
    if recursive {
        Next::Stay
    } else {
        Next::Navigate(Target::Url(target))
    }
}

/// Starts a navigation of `frame`'s browsing context: later ones supersede
/// it. Cross-origin documents get realms of their own origin in the agent's
/// compartment; iframe.js and window.js hand script cross-origin window
/// objects for them (#cross-origin-objects).
fn navigate(frame: NodeId, target: Target) {
    let navigation = with_agent(|agent| {
        let frame = agent
            .frames
            .get_mut(&frame)
            .ok_or_else(|| anyhow::anyhow!("no browsing context"))?;
        frame.navigation += 1;
        Ok(frame.navigation)
    });
    let Ok(navigation) = navigation else {
        return;
    };
    queue_navigation(frame, navigation, target);
}

/// Navigates the browsing context that shows realm `realm`'s document (its
/// `location` was set, by its own script or a cross-origin one) to `url`.
/// The host calls it with the agent borrowed.
pub(super) fn navigate_realm(agent: &mut host::Agent, realm: usize, url: String) -> Result<()> {
    let (frame, navigation) = agent
        .frames
        .iter_mut()
        .find(|(_, frame)| frame.realm == realm)
        .map(|(id, frame)| {
            frame.navigation += 1;
            (*id, frame.navigation)
        })
        .ok_or_else(|| anyhow::anyhow!("no browsing context"))?;
    queue_navigation(frame, navigation, Target::Url(url));
    Ok(())
}

fn queue_navigation(frame: NodeId, navigation: u64, target: Target) {
    with_state(|state| {
        state.requests.retain(|request| request.frame != frame);
        state.requests.push_back(Request {
            frame,
            navigation,
            target,
        });
    });
}

/// The `src` and `srcdoc` attributes of an iframe in realm `parent`'s
/// document, if it is still connected there.
fn frame_attributes(parent: usize, frame: NodeId) -> Option<(Option<String>, Option<String>)> {
    with_agent(|agent| {
        let document = agent.entry(parent)?.document.try_borrow()?;
        if !document.is_connected(frame) {
            return Ok(None);
        }
        let crate::dom::NodeKind::Element(element) = &document.node(frame).kind else {
            return Ok(None);
        };
        Ok(Some((
            element.attr("src").map(str::to_owned),
            element.attr("srcdoc").map(str::to_owned),
        )))
    })
    .ok()
    .flatten()
}

/// Runs one of iframe.js's hooks in realm `realm`.
fn frames_hook(cx: &mut JSContext, realm: usize, call: &str) -> bool {
    super::realm::run_in_realm(
        cx,
        realm,
        &format!("globalThis[Symbol.for('aero.frames')].{call}"),
    )
}

/// Creates the browsing context of an iframe just connected to realm
/// `parent`'s document: an about:blank realm, then the iframe's navigation,
/// or its load event at once. False when the VM was terminated.
fn create(cx: &mut JSContext, frame: NodeId, parent: usize) -> bool {
    if with_agent(|agent| Ok(agent.frames.contains_key(&frame))).unwrap_or(true) {
        return true;
    }
    let Some((src, srcdoc)) = frame_attributes(parent, frame) else {
        return true;
    };
    let (width, height) =
        with_agent(|agent| Ok(frame_size(agent, parent, frame))).unwrap_or((300, 150));
    let created = (|| -> Result<_> {
        let document = crate::parser::parse(INITIAL_DOCUMENT)?;
        let view = ViewState::new(ScriptView {
            width,
            height,
            url: Some("about:blank".into()),
            ..Default::default()
        })?;
        Ok((document, view))
    })();
    let (document, view) = match created {
        Ok(created) => created,
        Err(error) => {
            host::report_error(&format!("iframe browsing context: {error}"));
            return true;
        }
    };
    let realm = match super::realm::create_child(cx, parent, document, view, Some(frame), false) {
        Ok(realm) => realm,
        Err(None) => return false,
        Err(Some(error)) => {
            host::report_error(&format!("iframe browsing context: {error}"));
            return true;
        }
    };
    let handle = with_agent(|agent| {
        agent.frames.insert(
            frame,
            Frame {
                realm,
                navigation: 0,
            },
        );
        Ok(agent.id(frame))
    });
    let Ok(handle) = handle else {
        return true;
    };
    if !super::realm::run_in_realm(
        cx,
        realm,
        "globalThis[Symbol.for('aero.lifecycle')].blank()",
    ) {
        return false;
    }
    let next = navigation_target(parent, src, srcdoc);
    if !frames_hook(
        cx,
        parent,
        &format!("attached({handle}, {})", matches!(next, Next::Blank(_))),
    ) {
        return false;
    }
    if let Next::Navigate(target) = next {
        navigate(frame, target);
    }
    true
}

/// Discards realm `realm` (a document replaced by a navigation or of a
/// removed browsing context): its own browsing contexts first, its loads,
/// its scheduler requests and module map, then the document itself.
fn discard_realm(cx: &mut JSContext, realm: usize) -> bool {
    super::bindings::realm_discarded();
    let nested: Vec<NodeId> = with_agent(|agent| {
        Ok(agent
            .frames
            .keys()
            .copied()
            .filter(|node| agent.doc_index(*node).ok() == Some(realm))
            .collect())
    })
    .unwrap_or_default();
    for frame in nested {
        if !discard_frame(cx, frame) {
            return false;
        }
    }
    // Its dedicated workers go with it.
    let workers: Vec<usize> = with_agent(|agent| {
        Ok(agent
            .realms()
            .filter(|(_, entry)| entry.worker && entry.parent == Some(realm))
            .map(|(index, _)| index)
            .collect())
    })
    .unwrap_or_default();
    for worker in workers {
        if !discard_worker(cx, worker) {
            return false;
        }
    }
    with_state(|state| {
        state.loads.retain(|load| load.loader.realm != realm);
        state.discarded.push(realm);
    });
    modules::discard_realm(realm);
    let _ = with_agent(|agent| {
        agent.remove_document(realm);
        Ok(())
    });
    true
}

/// Discards the realm of a dedicated worker (closed, or its owner went):
/// its document, then the owner's records of it. False when the VM was
/// terminated.
fn discard_worker(cx: &mut JSContext, realm: usize) -> bool {
    let owner = with_agent(|agent| {
        Ok(agent
            .entry(realm)
            .ok()
            .filter(|entry| entry.worker)
            .and_then(|entry| entry.parent))
    })
    .ok()
    .flatten();
    let Some(owner) = owner else {
        return true;
    };
    discard_realm(cx, realm) && frames_hook(cx, owner, &format!("discarded({realm})"))
}

/// Queues the discard of a worker realm that closed (`workerClosed`).
pub(super) fn worker_closed(realm: usize) {
    with_state(|state| state.closed_workers.push(realm));
}

/// Discards the worker realms that closed since the last call (between
/// tasks and before browsing context updates). False when the VM was
/// terminated.
pub(super) fn discard_closed_workers(cx: &mut JSContext) -> bool {
    for worker in with_state(|state| std::mem::take(&mut state.closed_workers)) {
        if !discard_worker(cx, worker) {
            return false;
        }
    }
    true
}

/// Discards the browsing context of `frame` (removed from its document).
fn discard_frame(cx: &mut JSContext, frame: NodeId) -> bool {
    let removed = with_agent(|agent| {
        Ok(agent
            .frames
            .remove(&frame)
            .map(|state| (state.realm, agent.doc_index(frame).unwrap_or(0))))
    })
    .ok()
    .flatten();
    let Some((realm, parent)) = removed else {
        return true;
    };
    with_state(|state| {
        state.requests.retain(|request| request.frame != frame);
        state.discarded_frames.push(frame);
    });
    // Then the embedding realm's hook cancels the child's callbacks and
    // drops the wrappers of its nodes.
    discard_realm(cx, realm) && frames_hook(cx, parent, &format!("discarded({realm})"))
}

/// Brings browsing contexts up to date with the documents' iframes after a
/// mutation (or the parser) changed them: connected iframes get one,
/// disconnected ones lose theirs, and `src`/`srcdoc` changes navigate.
/// False when the VM was terminated.
pub(super) fn update(cx: &mut JSContext) -> bool {
    enum Change {
        Create(NodeId, usize),
        Discard(NodeId),
        Navigate(NodeId, usize),
    }
    let changes = with_agent(|agent| {
        let mut changes = Vec::new();
        for (realm, entry) in agent.realms() {
            let Ok(mut document) = entry.document.try_borrow_mut() else {
                continue;
            };
            if !document.frames_dirty() {
                continue;
            }
            let (elements, navigations) = document.take_frame_changes();
            for frame in elements {
                match (
                    document.is_connected(frame),
                    agent.frames.contains_key(&frame),
                ) {
                    (true, false) => changes.push(Change::Create(frame, realm)),
                    (false, true) => changes.push(Change::Discard(frame)),
                    _ => {}
                }
            }
            let mut seen = std::collections::HashSet::new();
            for frame in navigations {
                if seen.insert(frame)
                    && agent.frames.contains_key(&frame)
                    && document.is_connected(frame)
                {
                    changes.push(Change::Navigate(frame, realm));
                }
            }
        }
        Ok(changes)
    })
    .unwrap_or_default();
    if !discard_closed_workers(cx) {
        return false;
    }
    for change in changes {
        let ok = match change {
            Change::Create(frame, parent) => create(cx, frame, parent),
            Change::Discard(frame) => discard_frame(cx, frame),
            Change::Navigate(frame, parent) => {
                if let Some((src, srcdoc)) = frame_attributes(parent, frame) {
                    match navigation_target(parent, src, srcdoc) {
                        Next::Stay => {}
                        Next::Blank(url) => navigate(frame, Target::Blank(url)),
                        Next::Navigate(target) => navigate(frame, target),
                    }
                }
                true
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Commits a navigation's response: a new realm and document replace the
/// iframe's current ones and the document's load starts. False when the VM
/// was terminated.
pub(super) fn commit(cx: &mut JSContext, response: DocumentResponse) -> bool {
    let DocumentResponse {
        frame,
        navigation,
        url,
        bytes,
    } = response;
    let current = with_agent(|agent| {
        let Some(state) = agent.frames.get(&frame) else {
            return Ok(None);
        };
        if state.navigation != navigation {
            return Ok(None);
        }
        let old = state.realm;
        let parent = agent.doc_index(frame)?;
        Ok(Some((parent, old, frame_size(agent, parent, frame))))
    })
    .ok()
    .flatten();
    let Some((parent, old, (width, height))) = current else {
        return true;
    };
    let Some(bytes) = bytes else {
        host::report_error(&format!("iframe document unavailable: {url}"));
        return true;
    };
    let view = ViewState::new(ScriptView {
        width,
        height,
        url: Some(url),
        ..Default::default()
    });
    let view = match view {
        Ok(view) => view,
        Err(error) => {
            host::report_error(&format!("iframe navigation: {error}"));
            return true;
        }
    };
    let realm =
        match super::realm::create_child(cx, parent, Document::new(), view, Some(frame), false) {
            Ok(realm) => realm,
            Err(None) => return false,
            Err(Some(error)) => {
                host::report_error(&format!("iframe navigation: {error}"));
                return true;
            }
        };
    let switched = with_agent(|agent| {
        if let Some(state) = agent.frames.get_mut(&frame) {
            state.realm = realm;
        }
        let entry = agent.entry(realm)?;
        Ok((
            Rc::clone(&entry.document),
            Rc::clone(&entry.view),
            agent.id(frame),
        ))
    });
    let Ok((document, view, handle)) = switched else {
        return true;
    };
    match DocumentLoader::new(realm, document, view, &bytes, host::limits().max_nodes) {
        Ok(loader) => with_state(|state| {
            state.loads.push(ChildLoad {
                loader,
                parent,
                parsed: false,
            })
        }),
        Err(error) => host::report_error(&format!("iframe document: {error}")),
    }
    if !discard_realm(cx, old) {
        return false;
    }
    frames_hook(cx, parent, &format!("committed({handle}, {old})"))
}

/// Resource-loop work of browsing contexts: drops the requests of discarded
/// documents, starts navigations, hands a navigation's response to the
/// session (`SourceStep::Navigate`, committed with the VM), and steps child
/// loads to their next source. None when there is nothing to do now.
pub(super) fn poll(scheduler: &mut Scheduler<'_>) -> Result<Option<SourceStep>> {
    let (discarded, frames, requests) = with_state(|state| {
        (
            std::mem::take(&mut state.discarded),
            std::mem::take(&mut state.discarded_frames),
            std::mem::take(&mut state.requests),
        )
    });
    for realm in &discarded {
        scheduler.discard(*realm);
    }
    host::release_realms(&discarded);
    for frame in frames {
        scheduler.cancel_document(frame);
    }
    for Request {
        frame,
        navigation,
        target,
    } in requests
    {
        match target {
            Target::Srcdoc(html) => scheduler.supply_document(DocumentResponse {
                frame,
                navigation,
                url: "about:srcdoc".into(),
                bytes: Some(html.into_bytes()),
            }),
            Target::Blank(url) => scheduler.supply_document(DocumentResponse {
                frame,
                navigation,
                url,
                bytes: Some(INITIAL_DOCUMENT.to_vec()),
            }),
            Target::Url(url) if scheduler.loader.is_none() => {
                host::report_error(&format!("iframe navigation needs a resource loader: {url}"));
            }
            Target::Url(url) => {
                if let Err(error) = scheduler.start_document(frame, navigation, url) {
                    host::report_error(&format!("iframe navigation: {error}"));
                }
            }
        }
    }
    scheduler.poll()?;
    while let Some(response) = scheduler.take_document_response() {
        let current = with_agent(|agent| {
            Ok(agent
                .frames
                .get(&response.frame)
                .is_some_and(|frame| frame.navigation == response.navigation))
        })
        .unwrap_or(false);
        if current {
            return Ok(Some(SourceStep::Navigate(response)));
        }
    }
    // Child documents past their load (or with the synchronous initial
    // about:blank one) still load the stylesheets script inserts.
    let loading: Vec<usize> =
        with_state(|state| state.loads.iter().map(|load| load.loader.realm).collect());
    let loaded: Vec<_> = with_agent(|agent| {
        Ok(agent
            .realms()
            .filter(|(realm, _)| *realm != 0 && !loading.contains(realm))
            .map(|(realm, entry)| (realm, Rc::clone(&entry.document), Rc::clone(&entry.view)))
            .collect())
    })
    .unwrap_or_default();
    for (realm, document, view) in loaded {
        if let Err(error) = view::synchronize_async_styles(scheduler, realm, true, &document, &view)
        {
            host::report_error(&format!("iframe stylesheets: {error}"));
        }
    }
    let mut loads = with_state(|state| std::mem::take(&mut state.loads));
    if loads.is_empty() {
        return Ok(None);
    }
    // A document's load also waits for its own browsing contexts' loads.
    let mut busy: Vec<usize> = loads.iter().map(|load| load.parent).collect();
    let _ = with_agent(|agent| {
        for frame in agent.frames.keys() {
            if scheduler.document_pending(*frame)
                && let Ok(parent) = agent.doc_index(*frame)
            {
                busy.push(parent);
            }
        }
        Ok(())
    });
    let mut step = None;
    let mut index = 0;
    while step.is_none() && index < loads.len() {
        let waiting = busy.contains(&loads[index].loader.realm);
        match step_load(&mut loads[index], scheduler, waiting) {
            Ok(Some((source, finished))) => {
                step = Some(SourceStep::Ready(source));
                if finished {
                    loads.remove(index);
                }
            }
            Ok(None) => index += 1,
            Err(error) => {
                // The load stops; the session goes on.
                host::report_error(&format!("iframe document: {error}"));
                loads.remove(index);
            }
        }
    }
    with_state(|state| {
        // Loads committed meanwhile come after the existing ones.
        loads.append(&mut state.loads);
        state.loads = loads;
    });
    Ok(step)
}

/// Whether the top-level document's load waits: a child load is not done
/// or an iframe load event is still queued in it.
pub(super) fn delays_load() -> bool {
    with_state(|state| !state.loads.is_empty()) || host::delays_load(0)
}

/// The next source of a child load (and whether the load is finished with
/// it), or None while it waits. `waiting`: its own child loads are not done.
fn step_load(
    load: &mut ChildLoad,
    scheduler: &mut Scheduler<'_>,
    waiting: bool,
) -> Result<Option<(Source, bool)>> {
    loop {
        let styles_pending = load.loader.synchronize_styles(scheduler)?;
        if load.parsed {
            if waiting
                || scheduler.realm_pending(load.loader.realm)
                || host::delays_load(load.loader.realm)
            {
                return Ok(None);
            }
            return Ok(Some((load.loader.lifecycle("loaded()"), true)));
        }
        match load.loader.parse_step(scheduler, styles_pending, true)? {
            ParseStep::Ready(source) => return Ok(Some((source, false))),
            ParseStep::Continue => {}
            ParseStep::Blocked => return Ok(None),
            ParseStep::Done => {
                load.parsed = true;
                return Ok(Some((load.loader.lifecycle("parsed()"), false)));
            }
        }
    }
}
