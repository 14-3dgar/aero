//! Ordinary VM microtasks only. Host tasks/debugger queues are not exposed yet.
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use mozjs::{
    context::{JSContext, RawJSContext},
    glue, jsapi, rooted,
};
use std::{cell::Cell, ptr::NonNull, time::Instant};

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static DRAINING: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn interrupt(_: *mut RawJSContext) -> bool {
    DEADLINE.with(|d| d.get().is_none_or(|d| Instant::now() < d))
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
        while HasRegularMicroTasks(&cx) && interrupt(cx.raw_cx()) {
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
            let guard = Self {
                cx: cx.raw_cx(),
                queue,
            };
            anyhow::ensure!(
                JS_AddInterruptCallback(cx, Some(interrupt)),
                "install interrupt callback"
            );
            Ok(guard)
        }
    }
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
