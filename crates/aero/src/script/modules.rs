//! Module scripts (HTML "fetch a module script graph" over the SpiderMonkey
//! module loader). The session fetches module sources through its scheduler;
//! this module keeps one module map per realm (URL → compiled module record),
//! answers SpiderMonkey's HostLoadImportedModule hook from it and records
//! which module script elements have their whole graph loaded.
//!
//! Loading a graph: the root is compiled (inline modules at once, external
//! ones when their fetch completes) and `JS::LoadRequestedModules` walks its
//! requests. The hook resolves each specifier against the referrer's URL (and
//! the realm's import map), then finishes the request at once from the map or
//! parks it until the fetch for that URL completes. SpiderMonkey visits every
//! module once per graph, so cycles need no extra work, and a URL is fetched
//! once per realm however many graphs import it. Dynamic `import()` uses the
//! same hook with a promise payload: its module's graph is loaded first, then
//! `FinishLoadingImportedModule` links and evaluates it.
//!
//! Rust holds VM values only in `RootedTraceableBox` roots (module records,
//! parked requests, errors to rethrow). No borrow of the module state is held
//! while SpiderMonkey runs, since every JSAPI call here can re-enter the hook.
//! References: https://html.spec.whatwg.org/#fetching-scripts,
//! https://html.spec.whatwg.org/#hostloadimportedmodule,
//! https://html.spec.whatwg.org/#import-maps.
use super::loading::ModuleRoot;
use crate::dom::NodeId;
use mozjs::gc::RootedTraceableBox;
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use mozjs::{
    context::{JSContext, RawJSContext},
    jsapi::{self, CallArgs, ExceptionStackBehavior, Heap, JSObject, JSScript, Value},
    jsval::{Int32Value, ObjectValue, StringValue, UndefinedValue},
    rooted,
    rust::{CompileOptionsWrapper, Handle, Runtime},
};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    ptr::NonNull,
};
use url::Url;

type Root<T> = RootedTraceableBox<Heap<T>>;
fn root<T>(value: T) -> Root<T>
where
    Heap<T>: Default + mozjs::gc::Traceable + 'static,
    T: mozjs::gc::GCMethods + Copy,
{
    let root = RootedTraceableBox::new(Heap::default());
    root.set(value);
    root
}

/// A compiled module; its index is the module's private value.
struct Record {
    module: Root<*mut JSObject>,
    url: String,
    realm: usize,
}

/// A module map entry.
enum Entry {
    Fetching,
    Module(usize),
    /// The fetch failed (`None`: a fresh TypeError per request) or the source
    /// did not compile (the SyntaxError, rethrown by every importer).
    Failed(Option<Root<Value>>),
}

/// A request parked until its URL's fetch completes.
enum Waiter {
    /// A static import (`graph` is the loading graph) or a dynamic import
    /// (`graph` None, `payload` its promise).
    Import {
        /// The realm of the request (its referrer's), entered to finish it.
        realm: usize,
        graph: Option<usize>,
        referrer: Root<*mut JSScript>,
        request: Root<*mut JSObject>,
        payload: Root<Value>,
    },
    /// The root module of a graph.
    Root(usize),
}

enum GraphKind {
    /// A module script element's graph; `source` is taken when it starts.
    Element {
        id: u64,
        node: NodeId,
        external: bool,
        url: Option<String>,
        source: Option<ModuleRoot>,
        integrity: Option<String>,
    },
    /// The graph of a dynamic import's module, finished into its promise.
    Dynamic {
        referrer: Root<*mut JSScript>,
        request: Root<*mut JSObject>,
        payload: Root<Value>,
    },
}

struct Graph {
    realm: usize,
    kind: GraphKind,
    root: Option<usize>,
    /// HTML's "error to rethrow": a parse or resolution error in the graph,
    /// reported when the script runs (it still fires `load`).
    error: Option<Root<Value>>,
    /// Some fetch failed: the script element's result is null (`error`).
    failed: bool,
}

/// A module script element whose graph finished loading.
pub(super) struct Ready {
    pub id: u64,
    pub node: NodeId,
    /// The graph to evaluate; None when a fetch failed (fire `error`).
    pub graph: Option<usize>,
    pub external: bool,
    pub url: Option<String>,
}

/// A module fetch for the session to start.
pub(super) struct Fetch {
    pub realm: usize,
    pub url: String,
    pub integrity: Option<String>,
}

#[derive(Default)]
struct Modules {
    records: Vec<Record>,
    maps: HashMap<(usize, String), Entry>,
    waiters: HashMap<(usize, String), Vec<Waiter>>,
    /// Loading graphs by id. Ids are never reused, so a request parked for
    /// a graph that already finished cannot touch a later one.
    graphs: HashMap<usize, Graph>,
    next_graph: usize,
    /// Element graphs not started yet (their roots need the VM).
    starting: VecDeque<usize>,
    fetches: VecDeque<Fetch>,
    responses: VecDeque<super::scheduling::ModuleResponse>,
    ready: VecDeque<Ready>,
    import_maps: HashMap<usize, ImportMap>,
    /// External classic scripts' (realm, URL): `import()` in one resolves
    /// against its URL. Script private `-1 - index` (modules use `index`).
    classic: Vec<(usize, String)>,
    classic_ids: HashMap<(usize, String), usize>,
}
thread_local! { static MODULES: RefCell<Option<Modules>> = const { RefCell::new(None) }; }

fn with<T>(f: impl FnOnce(&mut Modules) -> T) -> Option<T> {
    MODULES.with(|slot| slot.try_borrow_mut().ok()?.as_mut().map(f))
}

/// The module state of one session. Dropped before the runtime, which traces
/// its roots.
pub(super) struct ModulesGuard;
impl ModulesGuard {
    pub fn install() -> Self {
        MODULES.with(|slot| *slot.borrow_mut() = Some(Modules::default()));
        Self
    }
}
impl Drop for ModulesGuard {
    fn drop(&mut self) {
        let modules = MODULES.with(|slot| slot.borrow_mut().take());
        drop(modules);
    }
}

/// Installs the runtime's module hooks (once per runtime).
pub(super) fn install_hooks(runtime: &Runtime) {
    unsafe {
        jsapi::JS::SetModuleLoadHook(runtime.rt(), Some(load_hook));
        jsapi::JS::SetModuleMetadataHook(runtime.rt(), Some(metadata_hook));
    }
}

/// Starts the graph of a module script element (scheduler entry `id`).
pub(super) fn request_graph(
    id: u64,
    node: NodeId,
    realm: usize,
    source: ModuleRoot,
    integrity: Option<String>,
) {
    let (external, url) = match &source {
        ModuleRoot::Url(url) => (true, url.clone()),
        ModuleRoot::Inline { .. } => (false, None),
    };
    with(|modules| {
        let graph = modules.add_graph(Graph {
            realm,
            kind: GraphKind::Element {
                id,
                node,
                external,
                url,
                source: Some(source),
                integrity,
            },
            root: None,
            error: None,
            failed: false,
        });
        modules.starting.push_back(graph);
    });
}

/// Module fetches requested since the last call.
pub(super) fn take_fetches() -> Vec<Fetch> {
    with(|modules| modules.fetches.drain(..).collect()).unwrap_or_default()
}

pub(super) fn deliver(response: super::scheduling::ModuleResponse) {
    with(|modules| modules.responses.push_back(response));
}

/// True when `process` has graphs to start or responses to compile.
pub(super) fn has_work() -> bool {
    with(|modules| !modules.starting.is_empty() || !modules.responses.is_empty()).unwrap_or(false)
}

/// Forgets a discarded realm (its browsing context went away): its module
/// map, import map, graphs and pending fetches. Its records release their
/// modules, so the realm's global can be collected, and a later realm that
/// reuses the index starts with an empty map.
pub(super) fn discard_realm(realm: usize) {
    with(|modules| {
        modules.maps.retain(|(owner, _), _| *owner != realm);
        modules.waiters.retain(|(owner, _), _| *owner != realm);
        modules.import_maps.remove(&realm);
        modules.classic_ids.retain(|(owner, _), _| *owner != realm);
        modules.graphs.retain(|_, graph| graph.realm != realm);
        let graphs = &modules.graphs;
        modules.starting.retain(|graph| graphs.contains_key(graph));
        modules.fetches.retain(|fetch| fetch.realm != realm);
        modules.responses.retain(|response| response.realm != realm);
        for record in modules
            .records
            .iter_mut()
            .filter(|record| record.realm == realm)
        {
            record.module.set(std::ptr::null_mut());
        }
    });
}

/// Module script elements whose graph finished loading since the last call.
pub(super) fn take_ready() -> Vec<Ready> {
    with(|modules| modules.ready.drain(..).collect()).unwrap_or_default()
}

impl Modules {
    fn add_graph(&mut self, graph: Graph) -> usize {
        // The id is the host-defined Int32 value of the graph's loads; it
        // wraps only after 2^31 graphs in one session.
        let index = self.next_graph;
        self.next_graph = (self.next_graph + 1) % (i32::MAX as usize + 1);
        self.graphs.insert(index, graph);
        index
    }
    fn graph(&mut self, index: usize) -> Option<&mut Graph> {
        self.graphs.get_mut(&index)
    }
    /// The script private of an external classic script from `url`.
    fn classic_private(&mut self, realm: usize, url: &str) -> Option<i32> {
        let key = (realm, url.to_owned());
        let index = match self.classic_ids.get(&key) {
            Some(index) => *index,
            None => {
                let index = self.classic.len();
                self.classic.push(key.clone());
                self.classic_ids.insert(key, index);
                index
            }
        };
        i32::try_from(index).ok().map(|index| -1 - index)
    }
    /// The map entry state for `url`, starting its fetch when unknown.
    /// Returns the module or failure, or None after parking `waiter`.
    fn lookup(
        &mut self,
        realm: usize,
        url: &str,
        waiter: Waiter,
        integrity: Option<String>,
    ) -> Option<(Lookup, Waiter)> {
        let key = (realm, url.to_owned());
        match self.maps.get(&key) {
            Some(Entry::Module(record)) => Some((Lookup::Module(*record), waiter)),
            Some(Entry::Failed(error)) => Some((
                Lookup::Failed(error.as_ref().map(|error| root(error.get()))),
                waiter,
            )),
            Some(Entry::Fetching) => {
                self.waiters.entry(key).or_default().push(waiter);
                None
            }
            None => {
                self.maps.insert(key.clone(), Entry::Fetching);
                self.fetches.push_back(Fetch {
                    realm,
                    url: url.to_owned(),
                    integrity,
                });
                self.waiters.entry(key).or_default().push(waiter);
                None
            }
        }
    }
    /// Element graphs end here: queued for the scheduler.
    fn finish_element(&mut self, index: usize) {
        let Some(graph) = self.graph(index) else {
            return;
        };
        let failed = graph.failed && graph.error.is_none();
        let GraphKind::Element {
            id,
            node,
            external,
            ref url,
            ..
        } = graph.kind
        else {
            return;
        };
        let url = url.clone();
        if failed {
            self.graphs.remove(&index);
        }
        self.ready.push_back(Ready {
            id,
            node,
            graph: (!failed).then_some(index),
            external,
            url,
        });
    }
}

enum Lookup {
    Module(usize),
    Failed(Option<Root<Value>>),
}

/// Compiles fetched modules, finishes the requests parked on them and starts
/// new element graphs. Returns errors that cannot be reported to a script.
pub(super) fn process(cx: &mut JSContext) -> Vec<String> {
    let mut errors = Vec::new();
    loop {
        if let Some(graph) = with(|modules| modules.starting.pop_front()).flatten() {
            unsafe { start_element(cx, graph, &mut errors) };
            continue;
        }
        let Some(response) = with(|modules| modules.responses.pop_front()).flatten() else {
            break;
        };
        unsafe { complete_fetch(cx, response, &mut errors) };
    }
    errors
}

unsafe fn start_element(cx: &mut JSContext, index: usize, errors: &mut Vec<String>) {
    let Some((realm, source, integrity)) = with(|modules| {
        let graph = modules.graph(index)?;
        let GraphKind::Element {
            source, integrity, ..
        } = &mut graph.kind
        else {
            return None;
        };
        Some((graph.realm, source.take()?, integrity.take()))
    })
    .flatten() else {
        return;
    };
    match source {
        ModuleRoot::Inline { code, line, base } => {
            match unsafe { compile(cx, realm, &base, &code, line, true) } {
                Ok(record) => {
                    with(|modules| {
                        if let Some(graph) = modules.graph(index) {
                            graph.root = Some(record);
                        }
                    });
                    unsafe { load_graph(cx, index, record, errors) };
                }
                Err(error) => {
                    with(|modules| {
                        if let Some(graph) = modules.graph(index) {
                            graph.error = Some(error);
                        }
                        modules.finish_element(index);
                    });
                }
            }
        }
        ModuleRoot::Url(None) => {
            with(|modules| {
                if let Some(graph) = modules.graph(index) {
                    graph.failed = true;
                }
                modules.finish_element(index);
            });
        }
        ModuleRoot::Url(Some(url)) => {
            let found = with(|modules| modules.lookup(realm, &url, Waiter::Root(index), integrity))
                .flatten();
            if let Some((found, waiter)) = found {
                unsafe { resolve_waiter(cx, waiter, found, errors) };
            }
        }
    }
}

unsafe fn complete_fetch(
    cx: &mut JSContext,
    response: super::scheduling::ModuleResponse,
    errors: &mut Vec<String>,
) {
    let key = (response.realm, response.url.clone());
    let entry = match response.code {
        Some(code) => {
            match unsafe { compile(cx, response.realm, &response.url, &code, 1, false) } {
                Ok(record) => Entry::Module(record),
                Err(error) => Entry::Failed(Some(error)),
            }
        }
        None => Entry::Failed(None),
    };
    let found = match &entry {
        Entry::Module(record) => Lookup::Module(*record),
        Entry::Failed(error) => Lookup::Failed(error.as_ref().map(|error| root(error.get()))),
        Entry::Fetching => unreachable!(),
    };
    let waiters = with(|modules| {
        modules.maps.insert(key.clone(), entry);
        modules.waiters.remove(&key).unwrap_or_default()
    })
    .unwrap_or_default();
    for waiter in waiters {
        let found = match &found {
            Lookup::Module(record) => Lookup::Module(*record),
            Lookup::Failed(error) => Lookup::Failed(error.as_ref().map(|error| root(error.get()))),
        };
        unsafe { resolve_waiter(cx, waiter, found, errors) };
    }
}

/// Runs `f` in `realm` (None when the realm has no global).
fn in_realm<T>(cx: &mut JSContext, realm: usize, f: impl FnOnce(&mut JSContext) -> T) -> Option<T> {
    rooted!(&in(cx) let global = realm_global(realm));
    if global.get().is_null() {
        return None;
    }
    let mut ac = AutoRealm::new_from_handle(cx, global.handle());
    let (_, cx) = ac.global_and_reborrow();
    Some(f(cx))
}

/// Finishes one request with its module or failure. Requests finish in
/// their own realm (a completed fetch is processed outside any realm).
unsafe fn resolve_waiter(
    cx: &mut JSContext,
    waiter: Waiter,
    found: Lookup,
    errors: &mut Vec<String>,
) {
    if let Waiter::Import { realm, .. } = waiter {
        in_realm(cx, realm, |cx| unsafe {
            resolve_import(cx, waiter, found, errors)
        });
        return;
    }
    unsafe { resolve_import(cx, waiter, found, errors) }
}

unsafe fn resolve_import(
    cx: &mut JSContext,
    waiter: Waiter,
    found: Lookup,
    errors: &mut Vec<String>,
) {
    match (waiter, found) {
        (Waiter::Root(index), Lookup::Module(record)) => {
            with(|modules| {
                if let Some(graph) = modules.graph(index) {
                    graph.root = Some(record);
                }
            });
            unsafe { load_graph(cx, index, record, errors) };
        }
        (Waiter::Root(index), Lookup::Failed(error)) => {
            with(|modules| {
                if let Some(graph) = modules.graph(index) {
                    graph.failed = error.is_none();
                    graph.error = error;
                }
                modules.finish_element(index);
            });
        }
        (
            Waiter::Import {
                graph: None,
                referrer,
                request,
                payload,
                ..
            },
            Lookup::Module(record),
        ) => {
            // A dynamic import: load the module's graph, then finish.
            let Some(realm) = with(|modules| modules.records[record].realm) else {
                return;
            };
            let index = with(|modules| {
                modules.add_graph(Graph {
                    realm,
                    kind: GraphKind::Dynamic {
                        referrer,
                        request,
                        payload,
                    },
                    root: Some(record),
                    error: None,
                    failed: false,
                })
            });
            if let Some(index) = index {
                unsafe { load_graph(cx, index, record, errors) };
            }
        }
        (
            Waiter::Import {
                referrer,
                request,
                payload,
                ..
            },
            Lookup::Module(record),
        ) => unsafe {
            let Some(module) = with(|modules| modules.records[record].module.get()) else {
                return;
            };
            rooted!(&in(cx) let module = module);
            if !FinishLoadingImportedModule(
                cx,
                referrer.handle(),
                request.handle(),
                payload.handle(),
                module.handle(),
                false,
            ) {
                errors.push(super::host::take_exception(cx));
            }
        },
        (Waiter::Import { graph, payload, .. }, Lookup::Failed(error)) => unsafe {
            fail_request(cx, graph, &payload, error, errors);
        },
    }
}

/// Fails a parked request: a parse error becomes its graph's error to
/// rethrow; a fetch failure rejects with a fresh TypeError.
unsafe fn fail_request(
    cx: &mut JSContext,
    graph: Option<usize>,
    payload: &Root<Value>,
    error: Option<Root<Value>>,
    errors: &mut Vec<String>,
) {
    unsafe {
        rooted!(&in(cx) let mut value = UndefinedValue());
        match &error {
            Some(error) => value.set(error.get()),
            None => {
                mozjs::error::throw_type_error(cx, c"module script fetch failed");
                JS_GetPendingException(cx, value.handle_mut());
                JS_ClearPendingException(cx);
            }
        }
        if let (Some(graph), Some(error)) = (graph, error) {
            with(|modules| {
                if let Some(graph) = modules.graph(graph)
                    && graph.error.is_none()
                {
                    graph.error = Some(error);
                }
            });
        }
        if !FinishLoadingImportedModuleFailed(cx, payload.handle(), value.handle()) {
            errors.push(super::host::take_exception(cx));
        }
    }
}

/// Loads the requested modules of `record` for graph `index` (passed to the
/// hook and the callbacks as the host-defined value).
unsafe fn load_graph(cx: &mut JSContext, index: usize, record: usize, errors: &mut Vec<String>) {
    let Some((realm, module)) = with(|modules| {
        let record = &modules.records[record];
        (record.realm, record.module.get())
    }) else {
        return;
    };
    unsafe {
        rooted!(&in(cx) let global = realm_global(realm));
        if global.get().is_null() {
            return;
        }
        rooted!(&in(cx) let module = module);
        let mut realm = AutoRealm::new_from_handle(cx, global.handle());
        let (_, cx) = realm.global_and_reborrow();
        rooted!(&in(cx) let host = Int32Value(index as i32));
        if !LoadRequestedModules(
            cx,
            module.handle(),
            host.handle(),
            Some(graph_loaded),
            Some(graph_failed),
        ) {
            errors.push(super::host::take_exception(cx));
        }
    }
}

fn graph_index(host: jsapi::Handle<Value>) -> Option<usize> {
    let value = unsafe { *host.ptr };
    value
        .is_int32()
        .then(|| usize::try_from(value.to_int32()).ok())
        .flatten()
}

unsafe extern "C" fn graph_loaded(raw: *mut RawJSContext, host: jsapi::Handle<Value>) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(index) = graph_index(host) else {
            return true;
        };
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        // Element graphs wait for the scheduler; a dynamic import's module is
        // linked and evaluated by FinishLoadingImportedModule.
        let dynamic = with(|modules| {
            let graph = modules.graph(index)?;
            if matches!(graph.kind, GraphKind::Element { .. }) {
                modules.finish_element(index);
                return None;
            }
            let graph = modules.graphs.remove(&index)?;
            let module = modules.records[graph.root?].module.get();
            match graph.kind {
                GraphKind::Dynamic {
                    referrer,
                    request,
                    payload,
                } => Some((referrer, request, payload, module)),
                GraphKind::Element { .. } => None,
            }
        })
        .flatten();
        let Some((referrer, request, payload, module)) = dynamic else {
            return true;
        };
        rooted!(&in(cx) let module = module);
        FinishLoadingImportedModule(
            &mut cx,
            referrer.handle(),
            request.handle(),
            payload.handle(),
            module.handle(),
            true,
        )
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

unsafe extern "C" fn graph_failed(
    raw: *mut RawJSContext,
    host: jsapi::Handle<Value>,
    error: jsapi::Handle<Value>,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(index) = graph_index(host) else {
            return true;
        };
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let payload = with(|modules| {
            let graph = modules.graph(index)?;
            if matches!(graph.kind, GraphKind::Element { .. }) {
                // No error to rethrow means a fetch failed somewhere.
                if graph.error.is_none() {
                    graph.failed = true;
                }
                modules.finish_element(index);
                return None;
            }
            match modules.graphs.remove(&index)?.kind {
                GraphKind::Dynamic { payload, .. } => Some(payload),
                GraphKind::Element { .. } => None,
            }
        })
        .flatten();
        let Some(payload) = payload else {
            return true;
        };
        FinishLoadingImportedModuleFailed(&mut cx, payload.handle(), Handle::from_raw(error))
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

fn realm_global(realm: usize) -> *mut JSObject {
    super::host::with_agent(|agent| Ok(agent.global(realm))).unwrap_or(std::ptr::null_mut())
}

/// Compiles a module in `realm`; the record (with its private index) or the
/// compile error.
unsafe fn compile(
    cx: &mut JSContext,
    realm: usize,
    url: &str,
    code: &str,
    line: u32,
    inline: bool,
) -> Result<usize, Root<Value>> {
    unsafe {
        rooted!(&in(cx) let global = realm_global(realm));
        let mut ac = AutoRealm::new_from_handle(cx, global.handle());
        let (_, cx) = ac.global_and_reborrow();
        let name = if inline {
            format!("inline:{url}:{line}")
        } else {
            url.to_owned()
        };
        let name = std::ffi::CString::new(name.replace('\0', "%00")).expect("NUL bytes replaced");
        let options = CompileOptionsWrapper::new(cx, name, line.max(1));
        let mut source = mozjs::rust::transform_str_to_source_text(code);
        rooted!(&in(cx) let module = CompileModule1(cx, options.ptr, &mut source));
        if module.get().is_null() {
            rooted!(&in(cx) let mut error = UndefinedValue());
            if !JS_GetPendingException(cx, error.handle_mut()) {
                mozjs::error::throw_type_error(cx, c"module compilation failed");
                JS_GetPendingException(cx, error.handle_mut());
            }
            JS_ClearPendingException(cx);
            return Err(root(error.get()));
        }
        let index = with(|modules| {
            modules.records.push(Record {
                module: root(module.get()),
                url: url.to_owned(),
                realm,
            });
            modules.records.len() - 1
        })
        .unwrap_or(0);
        jsapi::JS::SetModulePrivate(module.get(), &Int32Value(index as i32));
        Ok(index)
    }
}

/// Compiles and runs a classic script in `global` (`evaluate_script` with a
/// script private): an external script's `url` is the base URL `import()`
/// resolves against in it and in the functions it defines.
/// https://html.spec.whatwg.org/#fetch-a-classic-script (base URL)
pub(super) fn evaluate_classic(
    cx: &mut JSContext,
    global: mozjs::rust::HandleObject,
    code: &str,
    rval: mozjs::rust::MutableHandleValue,
    options: CompileOptionsWrapper,
    url: Option<&str>,
) -> Result<(), ()> {
    let mut ac = AutoRealm::new_from_handle(cx, global);
    let (_, cx) = ac.global_and_reborrow();
    unsafe {
        let mut source = mozjs::rust::transform_str_to_source_text(code);
        rooted!(&in(cx) let script = Compile1(cx, options.ptr, &mut source));
        if script.get().is_null() {
            mozjs::panic::maybe_resume_unwind();
            return Err(());
        }
        if let Some(url) = url {
            let realm = super::host::current_realm(cx.raw_cx_no_gc());
            if let Some(private) = with(|modules| modules.classic_private(realm, url)).flatten() {
                jsapi::JS::SetScriptPrivate(script.get(), &Int32Value(private));
            }
        }
        if !JS_ExecuteScript(cx, script.handle(), rval) {
            mozjs::panic::maybe_resume_unwind();
            return Err(());
        }
    }
    Ok(())
}

/// Runs a module script whose graph loaded: rethrows its graph's error, or
/// links and evaluates the root. The evaluation promise (pending under
/// top-level await) reports a rejection when it settles. Err is the report.
pub(super) fn evaluate(cx: &mut JSContext, index: usize) -> Result<(), String> {
    let Some(graph) = with(|modules| modules.graphs.remove(&index)).flatten() else {
        return Err("module script graph is missing".into());
    };
    let module = graph
        .root
        .and_then(|record| with(|modules| modules.records[record].module.get()));
    unsafe {
        rooted!(&in(cx) let global = realm_global(graph.realm));
        if global.get().is_null() {
            return Err("module script realm is gone".into());
        }
        let mut ac = AutoRealm::new_from_handle(cx, global.handle());
        let (_, cx) = ac.global_and_reborrow();
        // Errors to rethrow and evaluation errors are reported as `error`
        // events at the global; a canceled one is no script error.
        let reported = |cx: &mut JSContext| super::host::report_exception(cx).map_or(Ok(()), Err);
        if let Some(error) = &graph.error {
            JS_SetPendingException(cx, error.handle(), ExceptionStackBehavior::DoNotCapture);
            return reported(cx);
        }
        let Some(module) = module else {
            return Err("module script has no module record".into());
        };
        rooted!(&in(cx) let module = module);
        if !ModuleLink(cx, module.handle()) {
            return reported(cx);
        }
        rooted!(&in(cx) let mut promise = UndefinedValue());
        if !ModuleEvaluate(cx, module.handle(), promise.handle_mut()) {
            return reported(cx);
        }
        if promise.get().is_object() {
            rooted!(&in(cx) let promise = promise.get().to_object());
            let function = JS_NewFunction(cx, Some(evaluation_rejected), 1, 0, c"".as_ptr());
            if function.is_null() {
                return Err(super::host::take_exception(cx));
            }
            rooted!(&in(cx) let rejected = jsapi::JS_GetFunctionObject(function));
            rooted!(&in(cx) let fulfilled = std::ptr::null_mut::<JSObject>());
            if !AddPromiseReactions(cx, promise.handle(), fulfilled.handle(), rejected.handle()) {
                return Err(super::host::take_exception(cx));
            }
        }
    }
    Ok(())
}

/// Reports a module evaluation's rejection (HTML "report the exception").
unsafe extern "C" fn evaluation_rejected(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        rooted!(&in(cx) let error = args.get(0).get());
        JS_SetPendingException(
            &mut cx,
            error.handle(),
            ExceptionStackBehavior::DoNotCapture,
        );
        if let Some(text) = super::host::report_exception(&mut cx) {
            super::host::report_error(&text);
        }
        args.rval().set(UndefinedValue());
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// The URL a request resolves against and its module map: the referrer
/// module's or external classic script's, else (inline scripts, event
/// handlers) the current realm's document base URL.
unsafe fn referrer_base(
    cx: &JSContext,
    referrer: jsapi::Handle<*mut JSScript>,
) -> (usize, Option<String>) {
    unsafe {
        let script = *referrer.ptr;
        if !script.is_null() {
            let mut private = UndefinedValue();
            mozjs::glue::JS_GetScriptPrivate(
                script,
                jsapi::MutableHandleValue::from_marked_location(&mut private),
            );
            if private.is_int32()
                && let Some(found) = with(|modules| {
                    let private = private.to_int32();
                    if private < 0 {
                        // An external classic script (`classic_private`).
                        let index = usize::try_from(-1 - private).ok()?;
                        return modules.classic.get(index).cloned();
                    }
                    let record = modules.records.get(private as usize)?;
                    Some((record.realm, record.url.clone()))
                })
                .flatten()
            {
                return (found.0, Some(found.1));
            }
        }
        let realm = super::host::current_realm(cx.raw_cx_no_gc());
        (realm, super::host::base_url(realm))
    }
}

/// HostLoadImportedModule: resolve, then finish from the module map or park
/// the request until its fetch completes. Returning false (with an exception
/// pending) fails the request.
unsafe extern "C" fn load_hook(
    raw: *mut RawJSContext,
    referrer: jsapi::Handle<*mut JSScript>,
    request: jsapi::Handle<*mut JSObject>,
    host: jsapi::Handle<Value>,
    payload: jsapi::Handle<Value>,
    _line: u32,
    _column: jsapi::JS::ColumnNumberOneOrigin,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let cx = &mut cx;
        let request_handle = Handle::from_raw(request);
        rooted!(&in(cx) let specifier = GetModuleRequestSpecifier(cx, request_handle));
        if specifier.get().is_null() {
            return false;
        }
        let specifier = match super::bindings::read_string(cx, specifier.get()) {
            Ok(specifier) => specifier,
            Err(_) => return false,
        };
        let graph = graph_index(host);
        let (realm, base) = referrer_base(cx, referrer);
        let resolved = base
            .as_deref()
            .and_then(|base| Url::parse(base).ok())
            .ok_or_else(|| {
                format!("cannot resolve module specifier '{specifier}' without a base URL")
            })
            .and_then(|base| {
                let map = with(|modules| modules.import_maps.get(&realm).cloned()).flatten();
                resolve(&specifier, &base, map.as_ref())
            });
        let url = match resolved {
            Ok(url) => url,
            Err(message) => {
                let message =
                    std::ffi::CString::new(message.replace('\0', " ")).unwrap_or_default();
                mozjs::error::throw_type_error(cx, &message);
                // A resolution failure is the graph's error to rethrow.
                if let Some(graph) = graph {
                    rooted!(&in(cx) let mut error = UndefinedValue());
                    JS_GetPendingException(cx, error.handle_mut());
                    with(|modules| {
                        if let Some(graph) = modules.graph(graph)
                            && graph.error.is_none()
                        {
                            graph.error = Some(root(error.get()));
                        }
                    });
                }
                return false;
            }
        };
        let waiter = Waiter::Import {
            realm,
            graph,
            referrer: root(*referrer.ptr),
            request: root(*request.ptr),
            payload: root(*payload.ptr),
        };
        let found = with(|modules| modules.lookup(realm, url.as_str(), waiter, None)).flatten();
        let mut errors = Vec::new();
        if let Some((found, waiter)) = found {
            resolve_waiter(cx, waiter, found, &mut errors);
        }
        for error in errors {
            super::host::report_error(&error);
        }
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// `import.meta`: `url`, plus `resolve(specifier)` against it.
unsafe extern "C" fn metadata_hook(
    raw: *mut RawJSContext,
    module: jsapi::Handle<*mut JSObject>,
    meta: jsapi::Handle<*mut JSObject>,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let cx = &mut cx;
        let mut private = UndefinedValue();
        mozjs::glue::JS_GetModulePrivate(*module.ptr, jsapi::MutableHandleValue::from_marked_location(&mut private));
        let url = private
            .is_int32()
            .then(|| with(|modules| modules.records.get(private.to_int32() as usize).map(|record| record.url.clone())))
            .flatten()
            .flatten()
            .unwrap_or_default();
        let string = super::bindings::new_string(cx, &url);
        if string.is_null() {
            return false;
        }
        rooted!(&in(cx) let value = StringValue(&*string));
        let meta = Handle::from_raw(meta);
        if !JS_DefineProperty(cx, meta, c"url".as_ptr(), value.handle(), jsapi::JSPROP_ENUMERATE as u32) {
            return false;
        }
        let function = NewFunctionWithReserved(cx, Some(meta_resolve), 1, 0, c"resolve".as_ptr());
        if function.is_null() {
            return false;
        }
        rooted!(&in(cx) let object = jsapi::JS_GetFunctionObject(function));
        jsapi::js::SetFunctionNativeReserved(object.get(), 0, &value.get());
        rooted!(&in(cx) let realm_value = Int32Value(super::host::current_realm(cx.raw_cx_no_gc()) as i32));
        jsapi::js::SetFunctionNativeReserved(object.get(), 1, &realm_value.get());
        rooted!(&in(cx) let function = ObjectValue(object.get()));
        JS_DefineProperty(cx, meta, c"resolve".as_ptr(), function.handle(), jsapi::JSPROP_ENUMERATE as u32)
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// `import.meta.resolve(specifier)`: the URL string, or a TypeError.
unsafe extern "C" fn meta_resolve(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let cx = &mut cx;
        let args = CallArgs::from_vp(vp, argc);
        rooted!(&in(cx) let specifier = args.get(0).get());
        rooted!(&in(cx) let specifier = mozjs::rust::ToString(cx, specifier.handle()));
        if specifier.get().is_null() {
            return false;
        }
        let Ok(specifier) = super::bindings::read_string(cx, specifier.get()) else {
            return false;
        };
        // The reserved slots are read only after ToString, which can run
        // script (and a moving GC); the callee itself is rooted by `vp`.
        let callee = args.callee();
        let base = *jsapi::js::GetFunctionNativeReserved(callee, 0);
        let realm = *jsapi::js::GetFunctionNativeReserved(callee, 1);
        if !base.is_string() {
            return false;
        }
        let Ok(base) = super::bindings::read_string(cx, base.to_string()) else {
            return false;
        };
        let realm = if realm.is_int32() {
            realm.to_int32() as usize
        } else {
            0
        };
        let map = with(|modules| modules.import_maps.get(&realm).cloned()).flatten();
        let resolved = Url::parse(&base)
            .map_err(|_| format!("cannot resolve '{specifier}'"))
            .and_then(|base| resolve(&specifier, &base, map.as_ref()));
        match resolved {
            Ok(url) => {
                let string = super::bindings::new_string(cx, url.as_str());
                if string.is_null() {
                    return false;
                }
                args.rval().set(StringValue(&*string));
                true
            }
            Err(message) => {
                let message =
                    std::ffi::CString::new(message.replace('\0', " ")).unwrap_or_default();
                mozjs::error::throw_type_error(cx, &message);
                false
            }
        }
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// One realm's import map: specifier maps sorted by descending key length,
/// so the first match is the longest one. A `None` address blocks the key.
type SpecifierMap = Vec<(String, Option<Url>)>;

#[derive(Clone, Default)]
pub(super) struct ImportMap {
    imports: SpecifierMap,
    scopes: Vec<(String, SpecifierMap)>,
}

/// Parses an inline `<script type=importmap>` and merges it into `realm`'s
/// import map (entries already present win).
pub(super) fn register_import_map(
    realm: usize,
    base: Option<&str>,
    text: &str,
) -> Result<(), String> {
    let base = base
        .and_then(|base| Url::parse(base).ok())
        .ok_or_else(|| "import map has no base URL".to_owned())?;
    let parsed = parse_import_map(text, &base)?;
    with(|modules| {
        let map = modules.import_maps.entry(realm).or_default();
        merge(&mut map.imports, parsed.imports);
        for (scope, imports) in parsed.scopes {
            match map.scopes.iter_mut().find(|(key, _)| *key == scope) {
                Some((_, existing)) => merge(existing, imports),
                None => map.scopes.push((scope, imports)),
            }
        }
        map.scopes
            .sort_by_key(|entry| std::cmp::Reverse(entry.0.len()));
    });
    Ok(())
}

fn merge(existing: &mut SpecifierMap, new: SpecifierMap) {
    for (key, value) in new {
        if !existing.iter().any(|(old, _)| *old == key) {
            existing.push((key, value));
        }
    }
    existing.sort_by_key(|entry| std::cmp::Reverse(entry.0.len()));
}

fn parse_import_map(text: &str, base: &Url) -> Result<ImportMap, String> {
    let json: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("invalid import map JSON: {error}"))?;
    let object = json
        .as_object()
        .ok_or_else(|| "import map must be a JSON object".to_owned())?;
    let specifier_map = |value: &serde_json::Value| -> Result<SpecifierMap, String> {
        let map = value
            .as_object()
            .ok_or_else(|| "import map \"imports\" must be an object".to_owned())?;
        let mut entries: Vec<_> = map
            .iter()
            .filter(|(key, _)| !key.is_empty())
            .map(|(key, value)| {
                let key = url_like(key, base).map_or_else(|| key.clone(), String::from);
                let address = value
                    .as_str()
                    .and_then(|address| url_like(address, base))
                    .filter(|address| !key.ends_with('/') || address.as_str().ends_with('/'));
                (key, address)
            })
            .collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.0.len()));
        Ok(entries)
    };
    let mut map = ImportMap::default();
    if let Some(imports) = object.get("imports") {
        map.imports = specifier_map(imports)?;
    }
    if let Some(scopes) = object.get("scopes") {
        let scopes = scopes
            .as_object()
            .ok_or_else(|| "import map \"scopes\" must be an object".to_owned())?;
        for (prefix, imports) in scopes {
            let Ok(prefix) = base.join(prefix) else {
                continue;
            };
            map.scopes.push((prefix.into(), specifier_map(imports)?));
        }
        map.scopes
            .sort_by_key(|entry| std::cmp::Reverse(entry.0.len()));
    }
    Ok(map)
}

/// A URL-like specifier: absolute, or relative starting with `/`, `./` or
/// `../` (resolved against `base`). Bare specifiers return None.
fn url_like(specifier: &str, base: &Url) -> Option<Url> {
    if specifier.starts_with('/') || specifier.starts_with("./") || specifier.starts_with("../") {
        return base.join(specifier).ok();
    }
    Url::parse(specifier).ok()
}

/// HTML "resolve a module specifier": scopes (longest prefix of `base`
/// first), then top-level imports, then the URL-like specifier itself.
pub(super) fn resolve(specifier: &str, base: &Url, map: Option<&ImportMap>) -> Result<Url, String> {
    let as_url = url_like(specifier, base);
    let normalized = as_url
        .as_ref()
        .map_or_else(|| specifier.to_owned(), |url| url.as_str().to_owned());
    if let Some(map) = map {
        for (prefix, imports) in &map.scopes {
            let applies = prefix == base.as_str()
                || (prefix.ends_with('/') && base.as_str().starts_with(prefix.as_str()));
            if applies && let Some(result) = resolve_imports(&normalized, as_url.as_ref(), imports)
            {
                return result;
            }
        }
        if let Some(result) = resolve_imports(&normalized, as_url.as_ref(), &map.imports) {
            return result;
        }
    }
    as_url.ok_or_else(|| {
        format!(
            "Failed to resolve module specifier \"{specifier}\": relative references must start with \"/\", \"./\" or \"../\""
        )
    })
}

fn resolve_imports(
    normalized: &str,
    as_url: Option<&Url>,
    imports: &[(String, Option<Url>)],
) -> Option<Result<Url, String>> {
    let blocked = || {
        Err(format!(
            "module specifier \"{normalized}\" is blocked by the import map"
        ))
    };
    for (key, address) in imports {
        if key == normalized {
            return Some(address.clone().ok_or(()).or_else(|()| blocked()));
        }
        // Prefix keys (ending in `/`) apply to bare specifiers and to URLs
        // with hierarchical (special) schemes.
        if key.ends_with('/')
            && normalized.starts_with(key.as_str())
            && as_url.is_none_or(|url| url.is_special())
        {
            let Some(address) = address else {
                return Some(blocked());
            };
            let rest = &normalized[key.len()..];
            return Some(match address.join(rest) {
                Ok(url) if url.as_str().starts_with(address.as_str()) => Ok(url),
                _ => blocked(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specifiers_resolve_against_the_referrer_and_the_import_map() {
        let base = Url::parse("https://example.com/app/main.js").unwrap();
        assert_eq!(
            resolve("./a.js", &base, None).unwrap().as_str(),
            "https://example.com/app/a.js"
        );
        assert_eq!(
            resolve("../b.js", &base, None).unwrap().as_str(),
            "https://example.com/b.js"
        );
        assert_eq!(
            resolve("/c.js", &base, None).unwrap().as_str(),
            "https://example.com/c.js"
        );
        assert_eq!(
            resolve("https://cdn.test/x.js", &base, None)
                .unwrap()
                .as_str(),
            "https://cdn.test/x.js"
        );
        assert!(
            resolve("lodash", &base, None)
                .unwrap_err()
                .contains("lodash")
        );
        let map = parse_import_map(
            r#"{"imports": {"lodash": "/vendor/lodash.js", "lib/": "./lib/", "./a.js": "./mapped-a.js", "blocked": null},
                "scopes": {"/app/": {"lodash": "/scoped/lodash.js"}}}"#,
            &Url::parse("https://example.com/index.html").unwrap(),
        )
        .unwrap();
        assert_eq!(
            resolve("lodash", &base, Some(&map)).unwrap().as_str(),
            "https://example.com/scoped/lodash.js"
        );
        let other = Url::parse("https://example.com/other/x.js").unwrap();
        assert_eq!(
            resolve("lodash", &other, Some(&map)).unwrap().as_str(),
            "https://example.com/vendor/lodash.js"
        );
        assert_eq!(
            resolve("lib/util.js", &other, Some(&map)).unwrap().as_str(),
            "https://example.com/lib/util.js"
        );
        assert_eq!(
            resolve(
                "/a.js",
                &Url::parse("https://example.com/index.html").unwrap(),
                Some(&map)
            )
            .unwrap()
            .as_str(),
            "https://example.com/mapped-a.js"
        );
        assert!(resolve("blocked", &other, Some(&map)).is_err());
        assert!(resolve("lib/../../escape.js", &other, Some(&map)).is_err());
        assert!(parse_import_map("[]", &base).is_err());
    }
}
