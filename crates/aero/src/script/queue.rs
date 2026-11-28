//! Ordinary VM microtasks only. Host tasks/debugger queues are not exposed yet.
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use mozjs::{
    context::{JSContext, RawJSContext},
    glue, jsapi, rooted,
};
use std::{
    cell::Cell,
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static DRAINING: Cell<bool> = const { Cell::new(false) };
    /// The deadline whose expiry `interrupt` last reported.
    static REPORTED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Whether the current turn's deadline (if any) is still ahead.
fn within_deadline() -> bool {
    DEADLINE.with(Cell::get).is_none_or(|d| Instant::now() < d)
}
unsafe extern "C" fn interrupt(raw: *mut RawJSContext) -> bool {
    let deadline = DEADLINE.with(Cell::get);
    let go_on = within_deadline();
    // Capturing a stack needs an entered realm (SpiderMonkey aborts the
    // process otherwise); outside one no script is running anyway.
    let in_realm = !raw.is_null() && unsafe { !jsapi::CurrentGlobalOrNull(raw).is_null() };
    if !go_on && in_realm && REPORTED.with(|r| r.replace(deadline)) != deadline {
        // Say where a script was stopped, once per deadline: otherwise a
        // page that loops or crawls leaves no clue which code did it.
        let stack = NonNull::new(raw).and_then(|raw| unsafe {
            let mut cx = JSContext::from_ptr(raw);
            mozjs::capture_stack!(&in(&mut cx) let stack = with max depth(12));
            stack?.as_string(None, jsapi::StackFormat::Default)
        });
        if let Some(stack) = stack.filter(|s| !s.trim().is_empty()) {
            eprintln!(
                "script stopped at its time budget in:\n{}",
                stack.trim_end()
            );
        }
    }
    go_on
}
unsafe extern "C" fn host_data(
    raw: *mut RawJSContext,
    incumbent: jsapi::MutableHandle<*mut jsapi::JSObject>,
    data: jsapi::MutableHandle<*mut jsapi::JSObject>,
) -> bool {
    unsafe {
        incumbent.set(jsapi::CurrentGlobalOrNull(raw));
        data.set(std::ptr::null_mut());
    }
    true
}
unsafe extern "C" fn host_global(
    _: *mut RawJSContext,
    _: jsapi::MutableHandle<*mut jsapi::JSObject>,
) -> bool {
    true
}
unsafe extern "C" fn trace_host(_: *mut jsapi::JSTracer, _: *mut jsapi::Value) {
    // No non-GC host microtasks are ever enqueued by this module.
}
unsafe extern "C" fn drain(raw: *mut RawJSContext) {
    if DRAINING.with(|flag| flag.replace(true)) {
        return;
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            DRAINING.with(|f| f.set(false));
        }
    }
    let _reset = Reset;
    let Some(raw) = NonNull::new(raw) else {
        return;
    };
    // SAFETY: VM invokes callbacks on its owning thread. All dequeued jobs and
    // execution globals are rooted across GC; no Rust DOM borrow is held here.
    unsafe {
        let mut cx = JSContext::from_ptr(raw);
        while HasRegularMicroTasks(&cx) && within_deadline() {
            rooted!(&in(cx) let generic = DequeueNextRegularMicroTask(&cx));
            rooted!(&in(cx) let job = jsapi::ToMaybeWrappedJSMicroTask(&generic.get()));
            if job.get().is_null() {
                continue;
            }
            rooted!(&in(cx) let global = jsapi::GetExecutionGlobalFromJSMicroTask(job.get()));
            if global.get().is_null() {
                continue;
            }
            let mut realm = AutoRealm::new_from_handle(&mut cx, global.handle());
            if !RunJSMicroTask(&mut realm, job.handle()) {
                return;
            }
        }
        // The end of a microtask checkpoint clears the targets WeakRefs kept
        // alive during the job (https://html.spec.whatwg.org/#perform-a-microtask-checkpoint).
        if !HasRegularMicroTasks(&cx) {
            ClearKeptObjects(&cx);
        }
    }
}

pub(super) struct QueueGuard {
    cx: *mut RawJSContext,
    queue: *mut glue::RustJobQueue,
}
impl QueueGuard {
    /// Caller must drop the guard before the runtime (private module contract).
    pub(super) fn install(cx: &mut JSContext) -> anyhow::Result<Self> {
        DEADLINE.with(|d| d.set(None));
        let traps = glue::JobQueueTraps {
            getHostDefinedData: Some(host_data),
            getHostDefinedGlobal: Some(host_global),
            runJobs: Some(drain),
            traceNonGCThingMicroTask: Some(trace_host),
        };
        unsafe {
            let queue = glue::CreateJobQueue(&traps);
            anyhow::ensure!(!queue.is_null(), "create host microtask queue");
            SetJobQueue(cx, queue.cast());
            Ok(Self {
                cx: cx.raw_cx(),
                queue,
            })
        }
    }
}

/// Adds the budget interrupt callback, once per runtime (the callback list
/// grows with every call).
pub(super) fn install_interrupt(runtime: &mut mozjs::rust::Runtime) -> anyhow::Result<()> {
    unsafe {
        anyhow::ensure!(
            JS_AddInterruptCallback(runtime.cx(), Some(interrupt)),
            "install interrupt callback"
        );
    }
    Ok(())
}
impl Drop for QueueGuard {
    fn drop(&mut self) {
        // SAFETY: The caller declares this guard after Runtime; it drops first.
        unsafe {
            jsapi::SetJobQueue(self.cx, std::ptr::null_mut());
            glue::DeleteJobQueue(self.queue);
        }
        DEADLINE.with(|d| d.set(None));
    }
}

/// A deadline covers script execution only; idle renderer IPC carries no deadline.
pub(super) fn set_deadline(deadline: Option<Instant>) {
    DEADLINE.with(|d| d.set(deadline));
}

/// Moves the running script's deadline `by` later: time spent waiting for
/// the user (a modal dialog) is not script time.
pub(super) fn postpone_deadline(by: Duration) {
    let deadline = DEADLINE.with(|d| {
        let later = d.get().map(|deadline| deadline + by);
        d.set(later);
        later
    });
    if deadline.is_some() {
        arm(deadline);
    }
}

/// One watchdog thread per runtime. Arming stores an absolute deadline in an
/// atomic; the thread sleeps until the stored deadline and then requests the
/// VM interrupt callback, which compares the thread-local `DEADLINE`, so a late
/// or spurious request never stops script that is still within its budget.
/// Re-arming with a later deadline (the usual case: each task arms "now plus
/// the remaining budget") needs no wake-up; the thread re-reads on waking.
pub(super) struct Watchdog {
    shared: Arc<WatchdogState>,
    thread: Option<JoinHandle<()>>,
}
struct WatchdogState {
    epoch: Instant,
    /// Nanoseconds after `epoch`.
    deadline: AtomicU64,
    armed: AtomicBool,
    /// When the thread will next wake on its own (u64::MAX: parked).
    wake: AtomicU64,
    stop: AtomicBool,
}
thread_local! {
    static WATCHDOG: std::cell::RefCell<Option<(Arc<WatchdogState>, std::thread::Thread)>> =
        const { std::cell::RefCell::new(None) };
}
impl Watchdog {
    /// Caller must drop the watchdog before the runtime it interrupts.
    pub(super) fn install(runtime: &mozjs::rust::Runtime) -> Self {
        let shared = Arc::new(WatchdogState {
            epoch: Instant::now(),
            deadline: AtomicU64::new(0),
            armed: AtomicBool::new(false),
            wake: AtomicU64::new(u64::MAX),
            stop: AtomicBool::new(false),
        });
        let state = Arc::clone(&shared);
        let context = runtime.thread_safe_js_context();
        let thread = std::thread::Builder::new()
            .name("aero-script-watchdog".into())
            .spawn(move || {
                while !state.stop.load(Ordering::SeqCst) {
                    let deadline = state.deadline.load(Ordering::SeqCst);
                    let now = state.epoch.elapsed().as_nanos() as u64;
                    if now < deadline {
                        state.wake.store(deadline, Ordering::SeqCst);
                        std::thread::park_timeout(Duration::from_nanos(deadline - now));
                        continue;
                    }
                    // Fires once per stored deadline; re-arming stores a new one.
                    if state.armed.load(Ordering::SeqCst) {
                        context.request_interrupt_callback();
                    }
                    state.wake.store(u64::MAX, Ordering::SeqCst);
                    // A deadline stored after the load above unparks this thread.
                    if state.deadline.load(Ordering::SeqCst) == deadline {
                        std::thread::park();
                    }
                }
            })
            .expect("spawn script watchdog");
        WATCHDOG
            .with(|slot| *slot.borrow_mut() = Some((Arc::clone(&shared), thread.thread().clone())));
        Self {
            shared,
            thread: Some(thread),
        }
    }
}
impl Drop for Watchdog {
    fn drop(&mut self) {
        WATCHDOG.with(|slot| slot.borrow_mut().take());
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// Arms the interrupt for `deadline` (and the thread-local check), or disarms.
pub(super) fn arm(deadline: Option<Instant>) {
    set_deadline(deadline);
    WATCHDOG.with(|slot| {
        let slot = slot.borrow();
        let Some((state, thread)) = slot.as_ref() else {
            return;
        };
        let Some(deadline) = deadline else {
            state.armed.store(false, Ordering::SeqCst);
            return;
        };
        let nanos = deadline
            .saturating_duration_since(state.epoch)
            .as_nanos()
            .max(1) as u64;
        state.deadline.store(nanos, Ordering::SeqCst);
        state.armed.store(true, Ordering::SeqCst);
        if nanos < state.wake.load(Ordering::SeqCst) {
            thread.unpark();
        }
    });
}
