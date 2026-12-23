//! Experimental synchronous DOM bindings. This is a correctness bootstrap, not
//! generated WebIDL or the production JIT binding path. DOM storage is still UTF-8.
mod bindings;
mod blocking;
mod broker;
mod browsing_context;
pub mod client;
mod code_cache;
mod collections;
mod computed_style;
mod console;
pub(crate) mod cssom;
mod event_loop;
mod host;
mod limits;
pub(crate) mod loading;
mod markup;
mod modules;
mod observation;
pub mod process;
mod queue;
mod realm;
pub mod resources;
mod scheduling;
mod transport_resources;
mod tree;
mod view;
mod webgl;
pub use console::ConsoleMessage;
pub use event_loop::ClockMode;
pub use limits::ScriptLimits;
pub use view::{ScriptView, ScriptViewport};

use crate::dom::Document;
use anyhow::Result;
pub use loading::ScriptLoader;
use loading::Source;
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use mozjs::rust::{CompileOptionsWrapper, JSEngine, Runtime, evaluate_script};
use mozjs::{
    conversions::{ConversionResult, FromJSValConvertible},
    jsapi::JSGCParamKey,
    jsval::{DoubleValue, Int32Value, UndefinedValue},
    rooted,
};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

pub struct ScriptEngine {
    /// One runtime for the renderer session, created on first use and reused
    /// by every document. Declared before `engine` so it is dropped first.
    runtime: RefCell<Option<Runtime>>,
    engine: JSEngine,
    limits: ScriptLimits,
    clock: Option<ClockMode>,
}

impl Drop for ScriptEngine {
    fn drop(&mut self) {
        // Cached stencils are released while SpiderMonkey is still
        // initialized (before `runtime` and `engine` drop).
        code_cache::clear();
    }
}

pub struct ScriptResult {
    pub document: Document,
    pub errors: Vec<String>,
    /// Console output not already drained by a session driver.
    pub console: Vec<ConsoleMessage>,
    pub elapsed: Duration,
}

impl ScriptEngine {
    pub fn new() -> Result<Self> {
        Self::with_limits(ScriptLimits::default())
    }

    pub fn with_limits(limits: ScriptLimits) -> Result<Self> {
        Ok(Self {
            runtime: RefCell::new(None),
            engine: JSEngine::init()
                .map_err(|e| anyhow::anyhow!("initialize SpiderMonkey: {e:?}"))?,
            limits,
            clock: None,
        })
    }

    /// The session runtime, configured once: incremental GC slices, the heap
    /// limit and the budget interrupt callback.
    fn runtime(&self) -> Result<std::cell::RefMut<'_, Runtime>> {
        let mut slot = self
            .runtime
            .try_borrow_mut()
            .map_err(|_| anyhow::anyhow!("the script runtime is already running a document"))?;
        if slot.is_none() {
            let mut runtime = Runtime::new(self.engine.handle());
            unsafe {
                // Collections are left to SpiderMonkey's own scheduling, in
                // incremental slices that keep pauses short.
                JS_SetGCParameter(runtime.cx(), JSGCParamKey::JSGC_INCREMENTAL_GC_ENABLED, 1);
                JS_SetGCParameter(runtime.cx(), JSGCParamKey::JSGC_SLICE_TIME_BUDGET_MS, 5);
                JS_SetGCParameter(
                    runtime.cx(),
                    JSGCParamKey::JSGC_MAX_BYTES,
                    self.limits.heap_bytes,
                );
            }
            queue::install_interrupt(&mut runtime)?;
            modules::install_hooks(&runtime);
            event_loop::install_dispatch(unsafe { runtime.cx().raw_cx() });
            code_cache::init_background(self.engine.handle());
            let boot = realm::realm_source(&self.limits);
            if let Some(name) = boot.name {
                code_cache::precompile_async(name, boot.code);
            }
            *slot = Some(runtime);
        }
        Ok(std::cell::RefMut::map(slot, |slot| {
            slot.as_mut().expect("runtime created")
        }))
    }

    /// Speculatively compiles a classic script into the process stencil cache
    /// on a background compiler thread without blocking the main thread.
    pub(crate) fn precompile(&self, url: &str, code: &str) {
        code_cache::init_background(self.engine.handle());
        code_cache::precompile_async(url.to_owned(), code.to_owned());
    }

    pub fn limits(&self) -> ScriptLimits {
        self.limits
    }

    /// The clock of documents opened after this call. By default sessions with
    /// an asynchronous resource loader use `ClockMode::Real` and the others,
    /// whose hosts drive time explicitly, `ClockMode::Virtual`.
    pub fn set_clock_mode(&mut self, clock: Option<ClockMode>) {
        self.clock = clock;
    }

    /// Limits for documents opened after this call. SpiderMonkey initializes
    /// once per process, so one engine is reused across profiles.
    pub fn set_limits(&mut self, limits: ScriptLimits) {
        self.limits = limits;
    }

    /// Executes scripts against a fully parsed document in a fresh agent (its
    /// realms are unreachable afterwards and collected by the session runtime,
    /// which later documents reuse). This explicit mode does not execute
    /// script elements from the input document.
    pub fn execute(
        &self,
        document: Document,
        sources: &[String],
        budget: Duration,
    ) -> Result<ScriptResult> {
        self.execute_in_view(document, sources, budget, ScriptView::default())
    }

    /// Execute against a browser-supplied viewport and approved resource snapshot.
    pub fn execute_in_view(
        &self,
        document: Document,
        sources: &[String],
        budget: Duration,
        view: ScriptView,
    ) -> Result<ScriptResult> {
        let view = Rc::new(RefCell::new(view::ViewState::new(view)?));
        let document = Rc::new(RefCell::new(document));
        let mut sources = sources.iter();
        self.run(
            document,
            |phase| {
                // Without a loader, module fetches fail at once.
                for fetch in modules::take_fetches() {
                    modules::deliver(scheduling::ModuleResponse {
                        realm: fetch.realm,
                        url: fetch.url,
                        code: None,
                    });
                }
                if modules::has_work() {
                    return Ok(SourceStep::Modules);
                }
                Ok(match phase {
                    SourcePhase::Parser => sources.next().cloned().map(Source::inline),
                    SourcePhase::Dynamic => {
                        host::take_external().map(|request| Source::unavailable(request.node))
                    }
                    SourcePhase::TurnStart | SourcePhase::FeedHtml(_, _) => None,
                }
                .into())
            },
            budget,
            None,
            view,
            RunMode {
                allow_async: false,
                progressive: false,
            },
        )
    }

    /// Parse UTF-8 HTML, pausing for inline classic scripts. External scripts need
    /// the browser-controlled resource API below; modules remain unsupported.
    pub fn execute_html(&self, bytes: &[u8], budget: Duration) -> Result<ScriptResult> {
        self.drive_html(bytes, budget, None, ScriptView::default(), None)
    }

    /// Executes parser-inserted blocking and deferred classic scripts with a
    /// browser-controlled loader. Dynamic inline and ordered (`async=false`)
    /// external classic scripts also execute; async and modules remain unsupported.
    /// The cumulative budget covers active VM evaluation and checkpoints; browser
    /// resource waits are excluded and retain the loader's own time limits.
    pub fn execute_html_with_resources(
        &self,
        bytes: &[u8],
        budget: Duration,
        url: Option<&str>,
        loader: &mut ScriptLoader<'_>,
    ) -> Result<ScriptResult> {
        self.execute_html_in_view(
            bytes,
            budget,
            ScriptView {
                url: url.map(str::to_owned),
                ..Default::default()
            },
            Some(loader),
        )
    }

    /// Parse and execute with the viewport available before the first script.
    pub fn execute_html_in_view(
        &self,
        bytes: &[u8],
        budget: Duration,
        view: ScriptView,
        loader: Option<&mut ScriptLoader<'_>>,
    ) -> Result<ScriptResult> {
        self.drive_html(bytes, budget, None, view, loader)
    }

    /// Keeps the realm, wrappers and event listeners alive while the host renders
    /// or waits for input. Each returned source receives a fresh execution budget.
    /// The callback cannot keep a DOM borrow across script execution. Resource
    /// waiting does not spend or reset a turn's cumulative active VM allowance.
    pub fn with_html_session(
        &self,
        bytes: &[u8],
        budget: Duration,
        driver: &mut SessionDriver<'_>,
    ) -> Result<ScriptResult> {
        self.drive_html(bytes, budget, Some(driver), ScriptView::default(), None)
    }

    pub fn with_html_session_resources(
        &self,
        bytes: &[u8],
        budget: Duration,
        url: Option<&str>,
        loader: &mut ScriptLoader<'_>,
        driver: &mut SessionDriver<'_>,
    ) -> Result<ScriptResult> {
        self.drive_html(
            bytes,
            budget,
            Some(driver),
            ScriptView {
                url: url.map(str::to_owned),
                ..Default::default()
            },
            Some(loader),
        )
    }

    fn drive_html(
        &self,
        bytes: &[u8],
        budget: Duration,
        driver: Option<&mut SessionDriver<'_>>,
        view: ScriptView,
        loader: Option<&mut ScriptLoader<'_>>,
    ) -> Result<ScriptResult> {
        let mut serial = loader.map(|loader| resources::SerialResources {
            loader,
            ready: Default::default(),
        });
        self.drive_resources(
            bytes,
            budget,
            driver,
            view,
            serial
                .as_mut()
                .map(|serial| serial as &mut dyn resources::ResourceLoader),
            false,
            false,
        )
    }

    /// Fetch independent classic scripts through owned request/completion tasks.
    /// Async readiness can interleave with parser pauses; ordered/deferred lists
    /// retain their own dependencies. Resource waiting stays outside VM budgets.
    pub fn execute_html_with_loader(
        &self,
        bytes: &[u8],
        budget: Duration,
        view: ScriptView,
        loader: &mut dyn resources::ResourceLoader,
    ) -> Result<ScriptResult> {
        self.drive_resources(bytes, budget, None, view, Some(loader), false, false)
    }
    /// Retain the VM with the same task loader. The host still supplies turns;
    /// waking an idle session for resource/timer readiness remains host-owned.
    pub fn with_html_session_loader(
        &self,
        bytes: &[u8],
        budget: Duration,
        view: ScriptView,
        loader: &mut dyn resources::ResourceLoader,
        driver: &mut SessionDriver<'_>,
    ) -> Result<ScriptResult> {
        self.drive_resources(
            bytes,
            budget,
            Some(driver),
            view,
            Some(loader),
            false,
            false,
        )
    }
    /// Pause parsing/loading at unavailable external work so the host can
    /// paint and dispatch commands. Initial load execution retains its allowance
    /// across pauses; resource progress is polled by later host turns.
    pub fn with_progressive_html_session_loader(
        &self,
        bytes: &[u8],
        budget: Duration,
        view: ScriptView,
        loader: &mut dyn resources::ResourceLoader,
        driver: &mut SessionDriver<'_>,
    ) -> Result<ScriptResult> {
        self.drive_resources(bytes, budget, Some(driver), view, Some(loader), true, false)
    }
    /// Like [`Self::with_progressive_html_session_loader`], but `bytes` is only
    /// the initial HTML prefix; further chunks arrive via [`SessionAction::FeedHtml`].
    pub fn with_streaming_html_session_loader(
        &self,
        bytes: &[u8],
        budget: Duration,
        view: ScriptView,
        loader: &mut dyn resources::ResourceLoader,
        driver: &mut SessionDriver<'_>,
    ) -> Result<ScriptResult> {
        self.drive_resources(bytes, budget, Some(driver), view, Some(loader), true, true)
    }
    #[allow(clippy::too_many_arguments)]
    fn drive_resources(
        &self,
        bytes: &[u8],
        budget: Duration,
        driver: Option<&mut SessionDriver<'_>>,
        view: ScriptView,
        loader: Option<&mut dyn resources::ResourceLoader>,
        progressive: bool,
        streaming: bool,
    ) -> Result<ScriptResult> {
        use scheduling::{Schedule, Scheduler};
        let allow_async = loader
            .as_ref()
            .is_some_and(|loader| loader.supports_async());
        anyhow::ensure!(
            !progressive || (allow_async && driver.is_some()),
            "progressive loading requires an asynchronous loader and host driver"
        );
        let view = Rc::new(RefCell::new(view::ViewState::new(view)?));
        let document = Rc::new(RefCell::new(Document::new()));
        // The top-level document is realm 0; child documents' loaders are
        // stepped by `browsing_context::poll` in the same loop.
        let mut top = if streaming {
            browsing_context::DocumentLoader::new_streaming(
                0,
                Rc::clone(&document),
                Rc::clone(&view),
                bytes,
                self.limits.max_nodes,
            )?
        } else {
            browsing_context::DocumentLoader::new(
                0,
                Rc::clone(&document),
                Rc::clone(&view),
                bytes,
                self.limits.max_nodes,
            )?
        };
        // A progressive (renderer process) host supplies the stylesheets
        // links inserted after the load need, as render inputs.
        top.host_styles = progressive;
        let max_tasks = self.limits.max_tasks;
        // Shared with natives that must wait for a resource (`importScripts`)
        // while script runs, when the source closure does not hold it.
        let scheduler = Rc::new(RefCell::new(Scheduler::new(loader)));
        let _blocking = blocking::BlockingGuard::install(Rc::clone(&scheduler));
        let mut timer_last = false;
        let mut wait_tasks = 0;
        let next_source = move |phase| {
            let mut scheduler = scheduler.borrow_mut();
            if matches!(phase, SourcePhase::TurnStart) {
                wait_tasks = 0;
                timer_last = false;
                return Ok(SourceStep::Done);
            }
            if let SourcePhase::FeedHtml(chunk, eof) = phase {
                top.feed_html(&chunk, eof)?;
                return Ok(SourceStep::Done);
            }
            let tasks = matches!(phase, SourcePhase::Dynamic);
            loop {
                if allow_async || tasks {
                    while let Some(request) = host::take_external() {
                        let realm = host::node_realm(request.node).unwrap_or(0);
                        let schedule = if request.asynchronous {
                            Schedule::Async
                        } else {
                            Schedule::Ordered
                        };
                        if let Some((realm, root)) = request.module {
                            let id = scheduler.start_module(realm, request.node, schedule)?;
                            modules::request_graph(
                                id,
                                request.node,
                                realm,
                                root,
                                request.fetch.integrity,
                            );
                        } else {
                            scheduler.start_fetch(
                                realm,
                                request.node,
                                request.url,
                                schedule,
                                request.fetch,
                            )?;
                        }
                        scheduler.poll()?;
                    }
                }
                // Module graphs: start requested fetches, hand completions to
                // the module loader (which needs the VM) and queue finished
                // graphs as their elements' sources.
                for fetch in modules::take_fetches() {
                    scheduler.start_module_fetch(fetch.realm, fetch.url, fetch.integrity)?;
                }
                scheduler.poll()?;
                while let Some(response) = scheduler.take_module_response() {
                    modules::deliver(response);
                }
                for ready in modules::take_ready() {
                    scheduler.module_ready(ready.id, module_source(ready));
                }
                if modules::has_work() {
                    return Ok(SourceStep::Modules);
                }
                // Navigations, child documents' loads and discarded documents.
                if let Some(step) = browsing_context::poll(&mut scheduler)? {
                    return Ok(step);
                }
                let styles_pending = allow_async && top.synchronize_styles(&mut scheduler)?;
                if allow_async && scheduler.pending() && !timer_last && event_loop::runnable() {
                    anyhow::ensure!(wait_tasks < max_tasks, "resource wait task limit exceeded");
                    wait_tasks += 1;
                    timer_last = true;
                    return Ok(SourceStep::Task);
                }
                timer_last = false;
                if (allow_async || tasks)
                    && let Some(source) = scheduler.ready_task()
                {
                    return Ok(SourceStep::Ready(source));
                }
                if tasks {
                    if !scheduler.pending() {
                        // Child loads and queued iframe load events delay the
                        // load event; their tasks run first.
                        if browsing_context::delays_load() && event_loop::runnable() {
                            return Ok(SourceStep::Task);
                        }
                        // The first Done lets the top-level load event fire;
                        // fetches in flight count as pending after it.
                        scheduler.top_loaded = true;
                        return Ok(SourceStep::Done);
                    }
                    if progressive {
                        scheduler.wait_remaining()?;
                        return Ok(SourceStep::Pending);
                    }
                    wait_resource(&mut scheduler, allow_async)?;
                    continue;
                }
                match top.parse_step(&mut scheduler, styles_pending, allow_async)? {
                    browsing_context::ParseStep::Ready(source) => {
                        return Ok(SourceStep::Ready(source));
                    }
                    browsing_context::ParseStep::Continue => {}
                    browsing_context::ParseStep::Done => return Ok(SourceStep::Done),
                    browsing_context::ParseStep::Blocked => {
                        if progressive {
                            scheduler.wait_remaining()?;
                            return Ok(SourceStep::Pending);
                        }
                        wait_resource(&mut scheduler, allow_async)?;
                    }
                }
            }
        };
        self.run(
            document,
            next_source,
            budget,
            driver,
            view,
            RunMode {
                allow_async,
                progressive,
            },
        )
    }

    fn run(
        &self,
        document: Rc<RefCell<Document>>,
        mut next_source: impl FnMut(SourcePhase) -> Result<SourceStep>,
        budget: Duration,
        mut driver: Option<&mut SessionDriver<'_>>,
        view: Rc<RefCell<view::ViewState>>,
        mode: RunMode,
    ) -> Result<ScriptResult> {
        let RunMode {
            allow_async,
            progressive,
        } = mode;
        let limits = self.limits;
        anyhow::ensure!(
            !budget.is_zero() && budget <= limits.max_budget,
            "script budget must be >0 and <={}s",
            limits.max_budget.as_secs()
        );
        let start = Instant::now();
        let mut runtime = self.runtime()?;
        let runtime = &mut *runtime;
        // Declared after the runtime borrow, so the guards are dropped first.
        let _watchdog = queue::Watchdog::install(runtime);
        let _event_loop = event_loop::LoopGuard::install(self.clock.unwrap_or(if allow_async {
            ClockMode::Real
        } else {
            ClockMode::Virtual
        }));
        let host = host::AgentGuard::install(Rc::clone(&document), view, allow_async, limits)?;
        let _frames = browsing_context::FramesGuard::install();
        let _queue = queue::QueueGuard::install(runtime.cx())?;
        let _console = console::ConsoleGuard::install(runtime.cx(), limits.console_messages);
        let _modules = modules::ModulesGuard::install();
        let mut execution = ScriptBudget::load(budget);
        let result = (|| -> Result<Vec<String>> {
            // The agent's first realm: the top-level document's (realm 0).
            // SAFETY: Context is thread-confined; all live GC values stay rooted.
            rooted!(&in(runtime.cx()) let global = unsafe {
                realm::new_global(runtime.cx(), std::ptr::null_mut())
            });
            anyhow::ensure!(!global.get().is_null(), "create script realm");
            anyhow::ensure!(
                realm::install(runtime.cx(), global.handle(), 0),
                "install native bindings"
            );
            host::with_agent(|agent| agent.set_global(0, global.get()))?;
            rooted!(&in(runtime.cx()) let mut value = UndefinedValue());
            let mut errors = Vec::new();
            let hooks = "globalThis[Symbol.for('aero.lifecycle')]";
            // The kernel (once per agent), then this realm's interfaces. The
            // engine's own bootstrap does not count against the page's budget
            // (on a loaded machine it could otherwise use all of a short one).
            let mut bootstrap = ScriptBudget::new(Duration::from_secs(30));
            if !evaluate_source(
                runtime,
                global.handle(),
                &mut value.handle_mut(),
                realm::kernel_source(),
                &mut errors,
                &mut bootstrap,
            ) || !realm::attach_kernel(runtime.cx(), global.handle(), value.handle())
                || !evaluate_source(
                    runtime,
                    global.handle(),
                    &mut value.handle_mut(),
                    realm::realm_source(&limits),
                    &mut errors,
                    &mut bootstrap,
                )
            {
                anyhow::bail!(
                    "binding bootstrap failed: {}",
                    errors.last().map_or("kernel setup failed", String::as_str)
                );
            }
            let mut stage = LoadStage::Parser;
            let mut closed = false;
            let mut reported = 0;
            while stage != LoadStage::Complete && !execution.expired() {
                anyhow::ensure!(
                    !host::poisoned(),
                    "the page session ended after an internal error"
                );
                let step = match stage {
                    LoadStage::Parser => next_source(SourcePhase::Parser)?,
                    LoadStage::Parsed => {
                        SourceStep::Ready(Source::inline(format!("{hooks}.parsed()")))
                    }
                    LoadStage::AwaitingScripts | LoadStage::AfterLoad => {
                        next_source(SourcePhase::Dynamic)?
                    }
                    LoadStage::Loaded => {
                        SourceStep::Ready(Source::inline(format!("{hooks}.loaded()")))
                    }
                    LoadStage::Complete => unreachable!(),
                };
                let observer_error = document.borrow_mut().observers.take_error();
                if let Some(error) = observer_error {
                    anyhow::bail!(error);
                }
                if document.borrow().observers.pending() || document.borrow().slots_pending() {
                    evaluate_source(
                        runtime,
                        global.handle(),
                        &mut value.handle_mut(),
                        Source::inline("globalThis[Symbol.for('aero.observers')].flush()".into()),
                        &mut errors,
                        &mut execution,
                    );
                }
                if execution.expired() {
                    break;
                }
                match step {
                    SourceStep::Done => stage = stage.finished(),
                    SourceStep::Ready(source) => {
                        evaluate_source(
                            runtime,
                            global.handle(),
                            &mut value.handle_mut(),
                            source,
                            &mut errors,
                            &mut execution,
                        );
                        if stage == LoadStage::Parsed {
                            stage = LoadStage::AwaitingScripts;
                        } else if stage == LoadStage::Loaded {
                            stage = LoadStage::AfterLoad;
                        }
                        gc_stress(runtime);
                    }
                    SourceStep::Task => {
                        if let Some(task) = event_loop::next(event_loop::now()) {
                            run_task(runtime, global.handle(), task, &mut errors, &mut execution);
                        }
                    }
                    SourceStep::Modules => {
                        run_modules(runtime, global.handle(), &mut errors, &mut execution);
                    }
                    SourceStep::Navigate(response) => {
                        browsing_context::commit(runtime.cx(), response);
                    }
                    SourceStep::Pending => {
                        anyhow::ensure!(progressive, "unexpected suspended resource load");
                        errors.extend(host::take_reported_errors());
                        host::set_loading(true);
                        let driver = driver.as_mut().ok_or_else(|| {
                            anyhow::anyhow!("progressive loading requires a host driver")
                        })?;
                        let action = driver(&document.borrow(), &errors[reported..])?;
                        reported = errors.len();
                        let Some(action) = action else {
                            closed = true;
                            break;
                        };
                        next_source(SourcePhase::TurnStart)?;
                        let mut turn = ScriptBudget::new(budget);
                        evaluate_turn(
                            runtime,
                            global.handle(),
                            &mut value.handle_mut(),
                            SessionTurn {
                                action,
                                loading: true,
                            },
                            &mut next_source,
                            &mut errors,
                            &mut turn,
                        )?;
                        if turn.expired() {
                            errors.push("script execution budget exceeded".into());
                        }
                    }
                }
            }
            host::set_loading(false);
            if !closed && !execution.expired() && driver.is_none() {
                // Without a host, tasks run up to a horizon of document time;
                // later timers and frames run at once with the clock moved.
                let task_horizon = event_loop::now() + f64::from(limits.task_horizon_ms);
                for _ in 0..limits.max_tasks {
                    if execution.expired() {
                        break;
                    }
                    let Some(task) = event_loop::next(task_horizon) else {
                        break;
                    };
                    run_task(runtime, global.handle(), task, &mut errors, &mut execution);
                    drain_dynamic(
                        runtime,
                        global.handle(),
                        &mut value.handle_mut(),
                        &mut next_source,
                        &mut errors,
                        &mut execution,
                    )?;
                }
            }
            if execution.expired()
                && !errors
                    .iter()
                    .any(|error| error == "script execution budget exceeded")
            {
                errors.push("script execution budget exceeded".into());
            }
            errors.extend(host::take_reported_errors());
            if !closed && let Some(driver) = driver.as_mut() {
                loop {
                    let source = driver(&document.borrow(), &errors[reported..])?;
                    reported = errors.len();
                    let Some(source) = source else {
                        break;
                    };
                    next_source(SourcePhase::TurnStart)?;
                    let mut turn = ScriptBudget::new(budget);
                    evaluate_turn(
                        runtime,
                        global.handle(),
                        &mut value.handle_mut(),
                        SessionTurn {
                            action: source,
                            loading: false,
                        },
                        &mut next_source,
                        &mut errors,
                        &mut turn,
                    )?;
                    if turn.expired() {
                        errors.push("script execution budget exceeded".into());
                    }
                    errors.extend(host::take_reported_errors());
                    gc_stress(runtime);
                }
            }
            Ok(errors)
        })();
        let errors = result?;
        drop(next_source);
        drop(host);
        let document = Rc::try_unwrap(document)
            .unwrap_or_else(|_| panic!("all document owners released"))
            .into_inner();
        Ok(ScriptResult {
            document,
            errors,
            console: console::take(),
            elapsed: start.elapsed(),
        })
    }
}

/// A full non-incremental GC after every source and host turn when
/// `AERO_GC_STRESS=1`, so tests can check that wrappers and listeners survive
/// collection. Otherwise SpiderMonkey schedules collections itself.
fn gc_stress(runtime: &mut Runtime) {
    static STRESS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *STRESS.get_or_init(|| std::env::var_os("AERO_GC_STRESS").is_some_and(|value| value == "1"))
    {
        unsafe {
            JS_GC(runtime.cx(), mozjs::jsapi::GCReason::API);
        }
    }
}

fn wait_resource(scheduler: &mut scheduling::Scheduler<'_>, allow_async: bool) -> Result<()> {
    if allow_async && let Some(timeout) = event_loop::delay() {
        // Millisecond IPC rounding must not turn a future deadline into a busy
        // poll loop. The next iteration rechecks both resource and timer queues.
        scheduler.wait_for(timeout.max(Duration::from_millis(1)))?;
        Ok(())
    } else {
        scheduler.wait()
    }
}

struct SessionTurn {
    action: SessionAction,
    loading: bool,
}
struct RunMode {
    allow_async: bool,
    progressive: bool,
}
fn evaluate_turn(
    runtime: &mut Runtime,
    global: mozjs::rust::HandleObject,
    value: &mut mozjs::rust::MutableHandleValue,
    turn: SessionTurn,
    next_source: &mut impl FnMut(SourcePhase) -> Result<SourceStep>,
    errors: &mut Vec<String>,
    budget: &mut ScriptBudget,
) -> Result<()> {
    match turn.action {
        SessionAction::Evaluate(source) => {
            evaluate_source(
                runtime,
                global,
                value,
                Source::inline(source),
                errors,
                budget,
            );
            if !turn.loading {
                drain_dynamic(runtime, global, value, next_source, errors, budget)?;
            }
        }
        SessionAction::EvaluateIn(sources) => {
            for (realm, source) in sources {
                let mut source = Source::inline(source);
                source.realm = Some(realm);
                evaluate_source(runtime, global, value, source, errors, budget);
            }
            if !turn.loading {
                drain_dynamic(runtime, global, value, next_source, errors, budget)?;
            }
        }
        SessionAction::CallInput(calls) => {
            for call in calls {
                call_input(runtime, global, call, errors, budget);
            }
            if !turn.loading {
                drain_dynamic(runtime, global, value, next_source, errors, budget)?;
            }
        }
        SessionAction::Query(expression) => {
            anyhow::ensure!(
                expression.len() <= host::limits().script_bytes,
                "query exceeds input size limit"
            );
            let code = format!(
                "(() => {{ try {{ return JSON.stringify({{value: ({expression}\n)}}); }} \
                 catch (error) {{ return JSON.stringify({{error: String(error)}}); }} }})()"
            );
            let ok = evaluate_source(runtime, global, value, Source::inline(code), errors, budget);
            let text = if ok && value.get().is_string() {
                // The completion value is rooted by the caller's handle.
                match String::from_jsval(runtime.cx(), value.handle(), ()) {
                    Ok(ConversionResult::Success(text)) => Some(text),
                    _ => None,
                }
            } else {
                None
            };
            let result = match text
                .as_deref()
                .map(serde_json::from_str::<serde_json::Value>)
            {
                Some(Ok(mut reply)) => match reply.get_mut("error").map(serde_json::Value::take) {
                    Some(serde_json::Value::String(error)) => Err(error),
                    _ => Ok(reply
                        .get_mut("value")
                        .map_or(serde_json::Value::Null, serde_json::Value::take)),
                },
                _ => Err(errors
                    .last()
                    .filter(|_| !ok)
                    .cloned()
                    .unwrap_or_else(|| "query did not complete".into())),
            };
            QUERY_RESULT.with(|slot| *slot.borrow_mut() = Some(result));
            if !turn.loading {
                drain_dynamic(runtime, global, value, next_source, errors, budget)?;
            }
        }
        SessionAction::FeedHtml { chunk, eof } => {
            next_source(SourcePhase::FeedHtml(chunk, eof))?;
        }
        SessionAction::Advance(now) => {
            // The turn runs tasks until none is runnable at `now` (or the real
            // clock, if later), the budget is spent or the task limit is hit.
            // With the real clock it also ends after a rendering step, so the
            // host can paint. A loading turn runs one task between resource polls.
            anyhow::ensure!(now.is_finite() && now >= 0., "invalid frame timestamp");
            // Resize steps of documents whose viewport changed size (HTML
            // "update the rendering"): `resize`, then media query changes.
            for realm in host::take_resized() {
                if host::realm_alive(realm) {
                    let mut source =
                        Source::inline("globalThis[Symbol.for('aero.resize')]?.()".into());
                    source.realm = Some(realm);
                    evaluate_source(runtime, global, value, source, errors, budget);
                }
            }
            let real = event_loop::mode() == ClockMode::Real;
            for _ in 0..if turn.loading {
                1
            } else {
                host::limits().max_tasks
            } {
                if budget.expired() {
                    break;
                }
                let Some(task) = event_loop::next(now) else {
                    // Ready resources (dynamic scripts, stylesheets) are still
                    // polled by an idle turn.
                    if !turn.loading {
                        drain_dynamic(runtime, global, value, next_source, errors, budget)?;
                    }
                    break;
                };
                let frame = matches!(task, event_loop::Task::Frame { .. });
                run_task(runtime, global, task, errors, budget);
                if !turn.loading {
                    drain_dynamic(runtime, global, value, next_source, errors, budget)?;
                }
                if frame && real {
                    if !budget.expired()
                        && let Some(idle_task) = event_loop::next_idle_after_frame()
                    {
                        run_task(runtime, global, idle_task, errors, budget);
                        if !turn.loading {
                            drain_dynamic(runtime, global, value, next_source, errors, budget)?;
                        }
                    }
                    break;
                }
            }
            if !budget.expired() {
                event_loop::advance_clock(now);
            }
        }
    }
    Ok(())
}

enum SourceStep {
    Ready(Source),
    /// Run the next event-loop task (timers while resources are pending).
    Task,
    /// Compile fetched modules and continue loading their graphs.
    Modules,
    /// Commit an iframe navigation's response (a new realm and document).
    Navigate(scheduling::DocumentResponse),
    Pending,
    Done,
}
impl From<Option<Source>> for SourceStep {
    fn from(source: Option<Source>) -> Self {
        match source {
            Some(source) => Self::Ready(source),
            None => Self::Done,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadStage {
    Parser,
    Parsed,
    AwaitingScripts,
    Loaded,
    AfterLoad,
    Complete,
}
impl LoadStage {
    fn finished(self) -> Self {
        match self {
            Self::Parser => Self::Parsed,
            Self::AwaitingScripts => Self::Loaded,
            Self::AfterLoad => Self::Complete,
            _ => unreachable!("lifecycle source must be evaluated"),
        }
    }
}
#[derive(Clone)]
enum SourcePhase {
    Parser,
    Dynamic,
    TurnStart,
    FeedHtml(Vec<u8>, bool),
}

fn evaluate_source(
    runtime: &mut Runtime,
    global: mozjs::rust::HandleObject,
    value: &mut mozjs::rust::MutableHandleValue,
    source: Source,
    errors: &mut Vec<String>,
    budget: &mut ScriptBudget,
) -> bool {
    if budget.expired() {
        return false;
    }
    // Only VM evaluation and its required checkpoints/callbacks are charged.
    // Resource loading and idle transport never leave an armed VM interrupt.
    let watchdog = budget.arm();
    let active_start = Instant::now();
    // Iframes the parser connected get their browsing contexts before the
    // next script runs.
    browsing_context::update(runtime.cx());
    // Element sources run in their document's realm; internal sources name
    // theirs (the top-level realm by default).
    let realm = source
        .realm
        .or_else(|| {
            source
                .node
                .or(source.event.map(|(node, _)| node))
                .and_then(host::node_realm)
        })
        .unwrap_or(0);
    let target = if realm == 0 {
        global.get()
    } else {
        host::with_agent(|agent| Ok(agent.global(realm))).unwrap_or(std::ptr::null_mut())
    };
    if target.is_null() {
        // The document's browsing context was discarded meanwhile.
        budget.consume(active_start.elapsed());
        return false;
    }
    rooted!(&in(runtime.cx()) let target = target);
    let global = target.handle();
    host::set_current_script(source.node);
    let (name, line) = source.origin(|| host::realm_url(realm));
    if let Some(error) = source.error {
        errors.push(error);
    }
    let ok = if let Some(graph) = source.module {
        // A module script: link and evaluate its loaded graph (in the realm
        // of its element's document). The checkpoint below runs its first
        // jobs; under top-level await the rest follow in later checkpoints.
        match modules::evaluate(runtime.cx(), graph) {
            Ok(()) => true,
            Err(error) => {
                errors.push(error);
                false
            }
        }
    } else {
        let name = std::ffi::CString::new(name.replace('\0', "%00")).expect("NUL bytes replaced");
        let options = CompileOptionsWrapper::new(runtime.cx_no_gc(), name, line);
        let ok = modules::evaluate_classic(
            runtime.cx(),
            global,
            &source.code,
            value.reborrow(),
            options,
            source.name.as_deref(),
        )
        .is_ok();
        if !ok {
            let mut realm = AutoRealm::new_from_handle(runtime.cx(), global);
            let (_, cx) = realm.global_and_reborrow();
            errors.extend(host::report_exception(cx));
        }
        ok
    };
    // Classic-script cleanup checkpoints precede currentScript restoration.
    unsafe {
        RunJobs(runtime.cx());
    }
    console::report_rejections(runtime.cx(), global);
    host::set_current_script(None);
    if let Some((node, event)) = source.event
        && !watchdog.expired()
    {
        // External script load/error handlers have no currentScript. They can
        // prepare further ordered resources for the subsequent task drain.
        match host::script_handle(node) {
            Ok(handle) => {
                let code = format!(
                    "globalThis[Symbol.for('aero.lifecycle')].scriptEvent({handle}, '{event}')"
                );
                let options = CompileOptionsWrapper::new(
                    runtime.cx_no_gc(),
                    c"aero-script-event.js".to_owned(),
                    1,
                );
                if evaluate_script(runtime.cx(), global, &code, value.reborrow(), options).is_err()
                {
                    let mut realm = AutoRealm::new_from_handle(runtime.cx(), global);
                    let (_, cx) = realm.global_and_reborrow();
                    errors.push(host::take_exception(cx));
                }
                unsafe {
                    RunJobs(runtime.cx());
                }
                console::report_rejections(runtime.cx(), global);
            }
            Err(error) => errors.push(error.to_string()),
        }
    }
    budget.settle(&watchdog, active_start.elapsed(), errors);
    drop(watchdog);
    ok
}

/// The scheduler source of a module script element whose graph finished:
/// its graph to evaluate (then `load` for external scripts), or an `error`
/// event when a fetch failed.
fn module_source(ready: modules::Ready) -> Source {
    let failed = ready.graph.is_none();
    Source {
        code: String::new(),
        node: None,
        event: if failed {
            Some((ready.node, "error"))
        } else if ready.external {
            Some((ready.node, "load"))
        } else {
            None
        },
        error: failed.then(|| {
            format!(
                "module script graph failed to load: {}",
                ready.url.as_deref().unwrap_or("inline module")
            )
        }),
        name: None,
        line: 1,
        module: ready.graph,
        realm: None,
    }
}

/// Module loading work that needs the VM: compiles fetched modules and
/// finishes the requests waiting on them (dynamic imports then link and
/// evaluate in the checkpoint that follows).
fn run_modules(
    runtime: &mut Runtime,
    global: mozjs::rust::HandleObject,
    errors: &mut Vec<String>,
    budget: &mut ScriptBudget,
) {
    if budget.expired() {
        return;
    }
    let watchdog = budget.arm();
    let active_start = Instant::now();
    errors.extend(modules::process(runtime.cx()));
    unsafe {
        RunJobs(runtime.cx());
    }
    console::report_rejections(runtime.cx(), global);
    budget.settle(&watchdog, active_start.elapsed(), errors);
}

fn drain_dynamic(
    runtime: &mut Runtime,
    global: mozjs::rust::HandleObject,
    value: &mut mozjs::rust::MutableHandleValue,
    next_source: &mut impl FnMut(SourcePhase) -> Result<SourceStep>,
    errors: &mut Vec<String>,
    budget: &mut ScriptBudget,
) -> Result<()> {
    while !budget.expired() {
        match next_source(SourcePhase::Dynamic)? {
            SourceStep::Ready(source) => {
                evaluate_source(runtime, global, value, source, errors, budget);
            }
            SourceStep::Task => {
                if let Some(task) = event_loop::next(event_loop::now()) {
                    run_task(runtime, global, task, errors, budget);
                }
            }
            SourceStep::Modules => run_modules(runtime, global, errors, budget),
            SourceStep::Navigate(response) => {
                browsing_context::commit(runtime.cx(), response);
            }
            SourceStep::Pending | SourceStep::Done => break,
        }
    }
    Ok(())
}

/// Runs one event-loop task through the cached kernel, with a microtask
/// checkpoint after each callback (each animation frame or idle callback of a
/// rendering step or idle period is a separate callback).
fn run_task(
    runtime: &mut Runtime,
    global: mozjs::rust::HandleObject,
    task: event_loop::Task,
    errors: &mut Vec<String>,
    budget: &mut ScriptBudget,
) {
    let interval = match task {
        event_loop::Task::Timer(id) => Some(id),
        _ => None,
    };
    if task == event_loop::Task::Dispatch {
        let watchdog = budget.arm();
        let active_start = Instant::now();
        event_loop::run_dispatched(unsafe { runtime.cx().raw_cx() });
        unsafe {
            RunJobs(runtime.cx());
        }
        console::report_rejections(runtime.cx(), global);
        budget.settle(&watchdog, active_start.elapsed(), errors);
        event_loop::end_task();
        return;
    }
    let perf = std::env::var_os("AERO_PERF").is_some();
    let task_start = perf.then(Instant::now);
    let task_label = if perf {
        format!("{task:?}")
    } else {
        String::new()
    };
    let mut exec_ns = 0u128;
    let mut jobs_ns = 0u128;
    let frame = matches!(task, event_loop::Task::Frame { .. });
    let mut calls = task.calls().into_iter();
    while let Some((kind, id, argument)) = calls.next() {
        if budget.expired() {
            // The rest of a frame or idle period runs in a later turn.
            let ids = std::iter::once(id).chain(calls.map(|(_, id, _)| id));
            event_loop::requeue(kind, ids.collect(), argument);
            break;
        }
        let watchdog = budget.arm();
        let active_start = Instant::now();
        {
            let mut realm = AutoRealm::new_from_handle(runtime.cx(), global);
            let (global, cx) = realm.global_and_reborrow();
            let mut slot = UndefinedValue();
            unsafe {
                mozjs::glue::JS_GetReservedSlot(global.get(), event_loop::TASK_SLOT, &mut slot);
            }
            rooted!(&in(cx) let kernel = slot);
            rooted!(&in(cx) let arguments = mozjs::gc::ValueArray::new([
                Int32Value(kind),
                Int32Value(id as i32),
                DoubleValue(argument),
            ]));
            rooted!(&in(cx) let mut result = UndefinedValue());
            let ok = kernel.get().is_object()
                && unsafe {
                    JS_CallFunctionValue(
                        cx,
                        global,
                        kernel.handle(),
                        &mozjs::jsapi::HandleValueArray::from(&arguments),
                        result.handle_mut(),
                    )
                };
            if !ok {
                errors.push(host::take_exception(cx));
            }
        }
        let t_jobs = perf.then(Instant::now);
        if let Some(t) = t_jobs {
            exec_ns += t.duration_since(active_start).as_nanos();
        }
        unsafe {
            RunJobs(runtime.cx());
        }
        if let Some(t) = t_jobs {
            jobs_ns += t.elapsed().as_nanos();
        }
        console::report_rejections(runtime.cx(), global);
        budget.settle(&watchdog, active_start.elapsed(), errors);
    }
    if let Some(id) = interval {
        event_loop::repeat_timer(id);
    }
    let t_render = perf.then(Instant::now);
    if frame && !budget.expired() && std::env::var_os("AERO_LAZY_RENDERING").is_none() {
        host::update_rendering();
    }
    let render_ms = t_render.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
    event_loop::end_task();
    browsing_context::discard_closed_workers(runtime.cx());
    let t_sweep = perf.then(Instant::now);
    sweep_wrappers(runtime, global);
    if let (Some(t0), Some(ts)) = (task_start, t_sweep) {
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if total_ms >= 5.0 {
            let sweep_ms = ts.elapsed().as_secs_f64() * 1000.0;
            eprintln!(
                "perf task total={total_ms:.1}ms exec={:.1}ms jobs={:.1}ms render={render_ms:.1}ms sweep={sweep_ms:.1}ms {task_label}",
                exec_ns as f64 / 1e6,
                jobs_ns as f64 / 1e6,
            );
        }
    }
}

/// Kind of the kernel call that sweeps node wrappers (kernel.js `sweep`).
const SWEEP_KIND: i32 = -1;

/// Between tasks: resets the per-task DOM write budget and, once enough
/// nodes accumulated, lets the kernel find the wrappers of detached nodes
/// that script no longer reaches, so their nodes can be freed. Runs with no
/// turn deadline, so the sweep is never interrupted halfway.
fn sweep_wrappers(runtime: &mut Runtime, global: mozjs::rust::HandleObject) {
    let due = host::with_agent(|agent| {
        agent.end_task_accounting();
        Ok(agent.sweep_due())
    })
    .unwrap_or(false);
    if !due {
        return;
    }
    let mut realm = AutoRealm::new_from_handle(runtime.cx(), global);
    let (global, cx) = realm.global_and_reborrow();
    let mut slot = UndefinedValue();
    unsafe {
        mozjs::glue::JS_GetReservedSlot(global.get(), event_loop::TASK_SLOT, &mut slot);
    }
    rooted!(&in(cx) let kernel = slot);
    if !kernel.get().is_object() {
        return;
    }
    rooted!(&in(cx) let arguments = mozjs::gc::ValueArray::new([
        Int32Value(SWEEP_KIND),
        Int32Value(0),
        DoubleValue(0.0),
    ]));
    rooted!(&in(cx) let mut result = UndefinedValue());
    let ok = unsafe {
        JS_CallFunctionValue(
            cx,
            global,
            kernel.handle(),
            &mozjs::jsapi::HandleValueArray::from(&arguments),
            result.handle_mut(),
        )
    };
    if !ok {
        let error = host::take_exception(cx);
        eprintln!("aero: wrapper sweep failed: {error}");
    }
    let _ = host::with_agent(|agent| {
        agent.finish_sweep();
        Ok(())
    });
}

/// Returns the next host script, or None to close the session. Errors are from
/// the previous turn (initial parsing on the first call), not repeated history.
pub type SessionDriver<'a> = dyn FnMut(&Document, &[String]) -> Result<Option<SessionAction>> + 'a;

/// `inputInit(dispatch)`: stores the realm's trusted input dispatcher in `INPUT_SLOT`.
pub(super) unsafe extern "C" fn input_init(
    raw: *mut mozjs::context::RawJSContext,
    argc: u32,
    vp: *mut mozjs::jsapi::Value,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let args = mozjs::jsapi::CallArgs::from_vp(vp, argc);
        let dispatch = args.get(0).get();
        let global = mozjs::jsapi::CurrentGlobalOrNull(raw);
        if !dispatch.is_object() || global.is_null() {
            let Some(raw) = std::ptr::NonNull::new(raw) else {
                return false;
            };
            let mut cx = mozjs::context::JSContext::from_ptr(raw);
            mozjs::error::throw_type_error(&mut cx, c"expected an input dispatcher");
            return false;
        }
        mozjs::jsapi::JS_SetReservedSlot(global, realm::INPUT_SLOT, &dispatch);
        args.rval().set(UndefinedValue());
        true
    }))
    .unwrap_or_else(host::native_panicked)
}

fn call_input(
    runtime: &mut Runtime,
    global: mozjs::rust::HandleObject,
    call: InputCall,
    errors: &mut Vec<String>,
    budget: &mut ScriptBudget,
) {
    if budget.expired() {
        return;
    }
    let watchdog = budget.arm();
    let active_start = Instant::now();
    browsing_context::update(runtime.cx());
    let target = if call.realm == 0 {
        global.get()
    } else {
        host::with_agent(|agent| Ok(agent.global(call.realm))).unwrap_or(std::ptr::null_mut())
    };
    if target.is_null() {
        budget.consume(active_start.elapsed());
        return;
    }
    rooted!(&in(runtime.cx()) let target = target);
    let global = target.handle();
    {
        let mut realm = AutoRealm::new_from_handle(runtime.cx(), global);
        let (global, cx) = realm.global_and_reborrow();
        let mut slot = UndefinedValue();
        unsafe {
            mozjs::glue::JS_GetReservedSlot(global.get(), realm::INPUT_SLOT, &mut slot);
        }
        rooted!(&in(cx) let dispatch = slot);
        rooted!(&in(cx) let arguments = mozjs::gc::ValueArray::new([
            Int32Value(call.kind),
            Int32Value(call.target as i32),
            DoubleValue(call.args[0]),
            DoubleValue(call.args[1]),
            DoubleValue(call.args[2]),
            DoubleValue(call.args[3]),
            DoubleValue(call.args[4]),
        ]));
        rooted!(&in(cx) let mut result = UndefinedValue());
        let ok = dispatch.get().is_object()
            && unsafe {
                JS_CallFunctionValue(
                    cx,
                    global,
                    dispatch.handle(),
                    &mozjs::jsapi::HandleValueArray::from(&arguments),
                    result.handle_mut(),
                )
            };
        if !ok {
            errors.extend(host::report_exception(cx));
        }
    }
    unsafe {
        RunJobs(runtime.cx());
    }
    console::report_rejections(runtime.cx(), global);
    budget.settle(&watchdog, active_start.elapsed(), errors);
    drop(watchdog);
}

pub struct InputCall {
    pub realm: usize,
    pub kind: i32,
    pub target: u32,
    pub args: [f64; 5],
}

pub enum SessionAction {
    Evaluate(String),
    /// Evaluate each source in its realm, in order (input routed into the
    /// documents of iframes).
    EvaluateIn(Vec<(usize, String)>),
    /// Call cached `input.js` dispatcher without compiling JS source.
    CallInput(Vec<InputCall>),
    Advance(f64),
    /// Append more HTML bytes to a streaming document parser.
    FeedHtml {
        chunk: Vec<u8>,
        eof: bool,
    },
    /// Evaluate an expression and keep its JSON value (or thrown error) for
    /// `take_query_result` in the next driver call.
    Query(String),
}

thread_local! {
    static QUERY_RESULT: RefCell<Option<Result<serde_json::Value, String>>> =
        const { RefCell::new(None) };
}

/// The result of the latest `SessionAction::Query` on this thread, if not taken.
pub fn take_query_result() -> Option<Result<serde_json::Value, String>> {
    QUERY_RESULT.with(|slot| slot.borrow_mut().take())
}

/// Time until the active session has a runnable task (timer, animation frame,
/// posted task or idle callback), from a session driver; zero when one is
/// runnable now and `None` when nothing is scheduled.
pub fn next_task_delay() -> Option<Duration> {
    event_loop::delay()
}

/// Document time (`performance.now()`) at which the next task of the active
/// session becomes runnable, from a session driver.
pub fn next_task_deadline() -> Option<f64> {
    event_loop::next_deadline()
}
impl From<String> for SessionAction {
    fn from(source: String) -> Self {
        Self::Evaluate(source)
    }
}
impl From<&str> for SessionAction {
    fn from(source: &str) -> Self {
        Self::Evaluate(source.to_owned())
    }
}

/// One cumulative active allowance per initial load or retained host turn.
/// Starting another source after resource I/O does not grant a fresh allowance.
/// Active VM time: `remaining` in total, at most `per_source` for any one
/// script, task or job checkpoint. Scripts that finish in time only charge
/// what they used, so a slow machine does not skip a heavy site's later
/// scripts.
struct ScriptBudget {
    remaining: Duration,
    per_source: Duration,
}
impl ScriptBudget {
    fn new(remaining: Duration) -> Self {
        Self {
            remaining,
            per_source: remaining,
        }
    }
    /// The initial load: each source gets `per_source`, and the load as a
    /// whole `LOAD_BUDGET_FACTOR` times that, so a heavy site on a slow
    /// machine still runs all its scripts.
    fn load(per_source: Duration) -> Self {
        Self {
            remaining: per_source.saturating_mul(LOAD_BUDGET_FACTOR),
            per_source,
        }
    }
    /// Arms the watchdog for one source.
    fn arm(&self) -> TurnBudget {
        TurnBudget::new(self.remaining.min(self.per_source))
    }
    /// Charges a source that ran for `elapsed` under `watchdog`. A source
    /// that had to be stopped ends the budget (a runaway script ends the
    /// load; the page stays interactive).
    fn settle(&mut self, watchdog: &TurnBudget, elapsed: Duration, errors: &mut Vec<String>) {
        if !watchdog.expired() {
            self.consume(elapsed);
            return;
        }
        self.remaining = Duration::ZERO;
        if !errors.iter().any(|error| error == BUDGET_EXCEEDED) {
            errors.push(BUDGET_EXCEEDED.into());
        }
    }
    fn expired(&self) -> bool {
        self.remaining.is_zero()
    }
    fn consume(&mut self, elapsed: Duration) {
        self.remaining = self.remaining.saturating_sub(elapsed);
    }
}

/// Reported once when a script was stopped for running too long.
const BUDGET_EXCEEDED: &str = "script execution budget exceeded";

/// The initial load may run this many per-source budgets in total.
const LOAD_BUDGET_FACTOR: u32 = 12;

/// Arms the session's persistent watchdog for one source or task callback.
struct TurnBudget {
    deadline: Instant,
}
impl TurnBudget {
    fn new(budget: Duration) -> Self {
        let deadline = Instant::now() + budget;
        queue::arm(Some(deadline));
        Self { deadline }
    }
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}
impl Drop for TurnBudget {
    fn drop(&mut self) {
        queue::arm(None);
    }
}
