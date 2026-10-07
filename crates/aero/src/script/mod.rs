//! Experimental synchronous DOM bindings. This is a correctness bootstrap, not
//! generated WebIDL or the production JIT binding path. DOM storage is still UTF-8.
mod broker;
pub mod client;
mod collections;
mod computed_style;
pub(crate) mod cssom;
mod host;
pub(crate) mod loading;
mod markup;
mod observation;
pub mod process;
mod queue;
pub mod resources;
mod scheduling;
mod task_clock;
mod transport_resources;
mod tree;
mod view;
pub use view::{ScriptView, ScriptViewport};

use crate::dom::Document;
use anyhow::Result;
pub use loading::ScriptLoader;
use loading::Source;
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use mozjs::rust::{
    CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS, evaluate_script,
};
use mozjs::{jsapi::OnNewGlobalHookOption, jsval::UndefinedValue, rooted};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

/// Tasks (timers, animation frames) run after load before the document is rendered.
const MAX_TASKS: usize = 10_000;
/// Virtual milliseconds of timer activity simulated after load.
const TASK_HORIZON_MS: u32 = 5_000;

pub struct ScriptEngine {
    engine: JSEngine,
}

pub struct ScriptResult {
    pub document: Document,
    pub errors: Vec<String>,
    pub elapsed: Duration,
}

impl ScriptEngine {
    pub fn new() -> Result<Self> {
        Ok(Self {
            engine: JSEngine::init()
                .map_err(|e| anyhow::anyhow!("initialize SpiderMonkey: {e:?}"))?,
        })
    }

    /// Executes scripts against a fully parsed document in a fresh realm.
    /// Runtime teardown releases all wrappers. This explicit mode does not execute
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
                Ok(match phase {
                    SourcePhase::Parser => sources.next().cloned().map(Source::inline),
                    SourcePhase::Dynamic => {
                        host::take_external().map(|request| Source::unavailable(request.node))
                    }
                    SourcePhase::TurnStart => None,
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
        self.drive_resources(bytes, budget, None, view, Some(loader), false)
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
        self.drive_resources(bytes, budget, Some(driver), view, Some(loader), false)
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
        self.drive_resources(bytes, budget, Some(driver), view, Some(loader), true)
    }
    fn drive_resources(
        &self,
        bytes: &[u8],
        budget: Duration,
        driver: Option<&mut SessionDriver<'_>>,
        view: ScriptView,
        loader: Option<&mut dyn resources::ResourceLoader>,
        progressive: bool,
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
        let script_view = Rc::clone(&view);
        let document = Rc::new(RefCell::new(Document::new()));
        let mut parser = crate::parser::ScriptParser::new(bytes, Rc::clone(&document))?;
        let shared = Rc::clone(&document);
        let mut scheduler = Scheduler::new(loader);
        let mut parsed = false;
        let mut paused_script = None;
        let mut blocking = None;
        let mut inline_blocking = None;
        let mut timer_last = false;
        let mut wait_tasks = 0;
        let next_source = move |phase| {
            if matches!(phase, SourcePhase::TurnStart) {
                wait_tasks = 0;
                timer_last = false;
                return Ok(SourceStep::Done);
            }
            let tasks = matches!(phase, SourcePhase::Dynamic);
            loop {
                if allow_async || tasks {
                    while let Some(request) = host::take_external() {
                        scheduler.start(
                            request.node,
                            request.url,
                            if request.asynchronous {
                                Schedule::Async
                            } else {
                                Schedule::Ordered
                            },
                        )?;
                        scheduler.poll()?;
                    }
                }
                scheduler.poll()?;
                let styles_pending = allow_async
                    && view::synchronize_async_styles(&mut scheduler, &shared, &script_view)?;
                if allow_async && scheduler.pending() && !timer_last && host::task_timing().1 {
                    anyhow::ensure!(wait_tasks < MAX_TASKS, "resource wait task limit exceeded");
                    wait_tasks += 1;
                    timer_last = true;
                    return Ok(SourceStep::Ready(Source::inline(format!(
                        "globalThis[Symbol.for('aero.lifecycle')].runNextTask({})",
                        host::task_timing().0
                    ))));
                }
                timer_last = false;
                if (allow_async || tasks)
                    && let Some(source) = scheduler.ready_task()
                {
                    return Ok(SourceStep::Ready(source));
                }
                if tasks {
                    if !scheduler.pending() {
                        return Ok(SourceStep::Done);
                    }
                    if progressive {
                        scheduler.wait_remaining()?;
                        return Ok(SourceStep::Pending);
                    }
                    wait_resource(&mut scheduler, allow_async)?;
                    continue;
                }
                if inline_blocking.is_some() || blocking.is_some() {
                    if !styles_pending && let Some(source) = inline_blocking.take() {
                        return Ok(SourceStep::Ready(source));
                    }
                    if !styles_pending
                        && let Some(id) = blocking
                        && let Some(source) = scheduler.take(id)
                    {
                        blocking = None;
                        return Ok(SourceStep::Ready(source));
                    }
                    if progressive {
                        scheduler.wait_remaining()?;
                        return Ok(SourceStep::Pending);
                    }
                    wait_resource(&mut scheduler, allow_async)?;
                    continue;
                }
                if parsed {
                    if !allow_async && let Some(loader) = scheduler.loader.as_deref_mut() {
                        view::synchronize_styles(
                            &shared,
                            &script_view,
                            Some(&mut |url| loader.blocking(url)),
                        )?;
                    }
                    if scheduler.deferred_front().is_none() {
                        return Ok(SourceStep::Done);
                    }
                    if !styles_pending && let Some(source) = scheduler.take_deferred() {
                        return Ok(SourceStep::Ready(source));
                    }
                    if progressive {
                        scheduler.wait_remaining()?;
                        return Ok(SourceStep::Pending);
                    }
                    wait_resource(&mut scheduler, allow_async)?;
                    continue;
                }
                let node = if let Some(node) = paused_script.take() {
                    Some(node)
                } else {
                    let node = parser.next_script()?;
                    host::mark_parser_progress();
                    node
                };
                let Some(node) = node else {
                    if !allow_async && let Some(loader) = scheduler.loader.as_deref_mut() {
                        view::synchronize_styles(
                            &shared,
                            &script_view,
                            Some(&mut |url| loader.blocking(url)),
                        )?;
                    }
                    if allow_async {
                        view::synchronize_async_styles(&mut scheduler, &shared, &script_view)?;
                    }
                    parsed = true;
                    return if scheduler.deferred_front().is_some() {
                        Ok(SourceStep::Ready(Source::inline(
                            "globalThis[Symbol.for('aero.lifecycle')].interactive()".into(),
                        )))
                    } else {
                        Ok(SourceStep::Done)
                    };
                };
                if shared.borrow().observers.pending() {
                    paused_script = Some(node);
                    return Ok(SourceStep::Ready(Source::inline(
                        "globalThis[Symbol.for('aero.observers')].flush()".into(),
                    )));
                }
                if !allow_async && let Some(loader) = scheduler.loader.as_deref_mut() {
                    view::synchronize_styles(
                        &shared,
                        &script_view,
                        Some(&mut |url| loader.blocking(url)),
                    )?;
                }
                let prepared = loading::prepare(&mut shared.borrow_mut(), node, true);
                match prepared {
                    None => continue,
                    Some(loading::Prepared::Unsupported(error)) => anyhow::bail!(error),
                    Some(loading::Prepared::Inline(source)) => {
                        if allow_async {
                            inline_blocking = Some(source);
                        } else {
                            return Ok(SourceStep::Ready(source));
                        }
                    }
                    Some(loading::Prepared::External {
                        src,
                        defer,
                        asynchronous,
                        integrity,
                    }) => {
                        anyhow::ensure!(
                            scheduler.loader.is_some(),
                            "external script elements are not implemented without a resource loader"
                        );
                        anyhow::ensure!(
                            !asynchronous || allow_async,
                            "async script elements are not implemented by the serial resource loader"
                        );
                        anyhow::ensure!(
                            !integrity,
                            "script integrity verification is not implemented"
                        );
                        host::reserve_external()?;
                        let url = if src.trim().is_empty() {
                            None
                        } else {
                            loading::document_base(
                                &shared.borrow(),
                                script_view.borrow().inputs.url.as_deref(),
                            )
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
                        let id = scheduler.start(node, url, schedule)?;
                        if schedule == Schedule::Blocking {
                            blocking = Some(id);
                        }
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
        anyhow::ensure!(
            !budget.is_zero() && budget <= Duration::from_secs(30),
            "script budget must be >0 and <=30s"
        );
        let start = Instant::now();
        let mut runtime = Runtime::new(self.engine.handle());
        let host = host::HostGuard::install(Rc::clone(&document), view, allow_async)?;
        let _queue = queue::QueueGuard::install(runtime.cx())?;
        let mut execution = ScriptBudget::new(budget);
        let result = (|| -> Result<Vec<String>> {
            let options = RealmOptions::default();
            // SAFETY: Context is thread-confined; all live GC values stay rooted.
            rooted!(&in(runtime.cx()) let global = unsafe {
                JS_NewGlobalObject(runtime.cx(), &SIMPLE_GLOBAL_CLASS, std::ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*options)
            });
            anyhow::ensure!(!global.get().is_null(), "create script realm");
            unsafe {
                let mut realm = AutoRealm::new_from_handle(runtime.cx(), global.handle());
                let (global, cx) = realm.global_and_reborrow();
                anyhow::ensure!(
                    !JS_DefineFunction(
                        cx,
                        global,
                        c"__aeroHost".as_ptr(),
                        Some(host::dispatch),
                        1,
                        0
                    )
                    .is_null(),
                    "install host callback"
                );
            }
            rooted!(&in(runtime.cx()) let mut value = UndefinedValue());
            let mut errors = Vec::new();
            let hooks = "globalThis[Symbol.for('aero.lifecycle')]";
            let bootstrap = Source::inline(
                include_str!("bootstrap.js")
                    .replace("// AERO_EVENT_BINDINGS", include_str!("events.js"))
                    .replace("// AERO_ABORT_BINDINGS", include_str!("abort.js"))
                    .replace("// AERO_LIFECYCLE", include_str!("lifecycle.js"))
                    .replace("// AERO_TOKEN_BINDINGS", include_str!("tokens.js"))
                    .replace(
                        "// AERO_COLLECTION_BINDINGS",
                        include_str!("collections.js"),
                    )
                    .replace("// AERO_OBSERVER_BINDINGS", include_str!("observers.js"))
                    .replace("// AERO_EXCEPTION_BINDINGS", include_str!("exceptions.js"))
                    .replace("// AERO_STYLE_BINDINGS", include_str!("cssom.js"))
                    .replace("// AERO_MARKUP_BINDINGS", include_str!("markup.js"))
                    .replace("// AERO_GEOMETRY_BINDINGS", include_str!("geometry.js"))
                    .replace("// AERO_SHADOW_BINDINGS", include_str!("shadow.js"))
                    .replace("// AERO_SCRIPT_BINDINGS", include_str!("script_element.js"))
                    .replace(
                        "// AERO_STYLESHEET_BINDINGS",
                        include_str!("stylesheet_element.js"),
                    ),
            );
            if !evaluate_source(
                &mut runtime,
                global.handle(),
                &mut value.handle_mut(),
                bootstrap,
                &mut errors,
                &mut execution,
            ) {
                anyhow::bail!("binding bootstrap failed: {}", errors.last().unwrap());
            }
            let mut stage = LoadStage::Parser;
            let mut closed = false;
            let mut reported = 0;
            while stage != LoadStage::Complete && !execution.expired() {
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
                        &mut runtime,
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
                            &mut runtime,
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
                        unsafe {
                            JS_GC(runtime.cx(), mozjs::jsapi::GCReason::API);
                        }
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
                            &mut runtime,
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
                let task_horizon = if allow_async {
                    host::task_timing().0 + f64::from(TASK_HORIZON_MS)
                } else {
                    f64::from(TASK_HORIZON_MS)
                };
                for _ in 0..MAX_TASKS {
                    if execution.expired() {
                        break;
                    }
                    let ran = evaluate_source(
                        &mut runtime,
                        global.handle(),
                        &mut value.handle_mut(),
                        Source::inline(format!("{hooks}.runNextTask({task_horizon})")),
                        &mut errors,
                        &mut execution,
                    );
                    let had_task = value.get().is_boolean() && value.get().to_boolean();
                    drain_dynamic(
                        &mut runtime,
                        global.handle(),
                        &mut value.handle_mut(),
                        &mut next_source,
                        &mut errors,
                        &mut execution,
                    )?;
                    if !ran || !had_task {
                        break;
                    }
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
                        &mut runtime,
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
                    // Stress tracing across host turns while this path is experimental.
                    unsafe {
                        JS_GC(runtime.cx(), mozjs::jsapi::GCReason::API);
                    }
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
            elapsed: start.elapsed(),
        })
    }
}

fn wait_resource(scheduler: &mut scheduling::Scheduler<'_>, allow_async: bool) -> Result<()> {
    if allow_async && let Some(timeout) = host::task_timing().2 {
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
    let hooks = "globalThis[Symbol.for('aero.lifecycle')]";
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
        SessionAction::Advance(now) => {
            anyhow::ensure!(now.is_finite() && now >= 0., "invalid frame timestamp");
            for _ in 0..if turn.loading { 1 } else { 1000 } {
                if budget.expired() {
                    break;
                }
                let ran = evaluate_source(
                    runtime,
                    global,
                    value,
                    Source::inline(format!("{hooks}.runNextTask({now})")),
                    errors,
                    budget,
                );
                let had_task = value.get().is_boolean() && value.get().to_boolean();
                if !turn.loading {
                    drain_dynamic(runtime, global, value, next_source, errors, budget)?;
                }
                if !ran || !had_task {
                    break;
                }
            }
            if !budget.expired() {
                evaluate_source(
                    runtime,
                    global,
                    value,
                    Source::inline(format!("{hooks}.advanceClock({now})")),
                    errors,
                    budget,
                );
            }
        }
    }
    Ok(())
}

enum SourceStep {
    Ready(Source),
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
#[derive(Clone, Copy)]
enum SourcePhase {
    Parser,
    Dynamic,
    TurnStart,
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
    let watchdog = TurnBudget::new(runtime, budget.remaining);
    let active_start = Instant::now();
    host::set_current_script(source.node);
    if let Some(error) = source.error {
        errors.push(error);
    }
    let options = CompileOptionsWrapper::new(runtime.cx_no_gc(), c"aero-document.js".to_owned(), 1);
    let ok = evaluate_script(
        runtime.cx(),
        global,
        &source.code,
        value.reborrow(),
        options,
    )
    .is_ok();
    if !ok {
        let mut realm = AutoRealm::new_from_handle(runtime.cx(), global);
        let (_, cx) = realm.global_and_reborrow();
        errors.push(host::take_exception(cx));
    }
    // Classic-script cleanup checkpoints precede currentScript restoration.
    unsafe {
        RunJobs(runtime.cx());
    }
    host::set_current_script(None);
    if let Some((node, event)) = source.event
        && !watchdog.expired()
    {
        // External script load/error handlers have no currentScript. They can
        // prepare further ordered resources for the subsequent task drain.
        match host::input_handle(node) {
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
            }
            Err(error) => errors.push(error.to_string()),
        }
    }
    if watchdog.expired() {
        budget.remaining = Duration::ZERO;
    } else {
        budget.consume(active_start.elapsed());
    }
    drop(watchdog);
    ok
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
        let SourceStep::Ready(source) = next_source(SourcePhase::Dynamic)? else {
            break;
        };
        evaluate_source(runtime, global, value, source, errors, budget);
    }
    Ok(())
}

/// Returns the next host script, or None to close the session. Errors are from
/// the previous turn (initial parsing on the first call), not repeated history.
pub type SessionDriver<'a> = dyn FnMut(&Document, &[String]) -> Result<Option<SessionAction>> + 'a;

pub enum SessionAction {
    Evaluate(String),
    Advance(f64),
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
struct ScriptBudget {
    remaining: Duration,
}
impl ScriptBudget {
    fn new(remaining: Duration) -> Self {
        Self { remaining }
    }
    fn expired(&self) -> bool {
        self.remaining.is_zero()
    }
    fn consume(&mut self, elapsed: Duration) {
        self.remaining = self.remaining.saturating_sub(elapsed);
    }
}

struct TurnBudget {
    deadline: Instant,
    cancel: mpsc::Sender<()>,
    watchdog: Option<std::thread::JoinHandle<()>>,
}
impl TurnBudget {
    fn new(runtime: &Runtime, budget: Duration) -> Self {
        let deadline = Instant::now() + budget;
        queue::set_deadline(Some(deadline));
        let handle = runtime.thread_safe_js_context();
        let (cancel, wait) = mpsc::channel();
        let watchdog = std::thread::spawn(move || {
            if wait.recv_timeout(budget).is_err() {
                handle.request_interrupt_callback();
            }
        });
        Self {
            deadline,
            cancel,
            watchdog: Some(watchdog),
        }
    }
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}
impl Drop for TurnBudget {
    fn drop(&mut self) {
        let _ = self.cancel.send(());
        if let Some(watchdog) = self.watchdog.take() {
            let _ = watchdog.join();
        }
        queue::set_deadline(None);
    }
}
