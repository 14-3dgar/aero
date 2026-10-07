//! Isolated integration experiment, not the page scripting implementation.
use mozjs::context::{JSContext, RawJSContext};
use mozjs::jsapi::{CallArgs, Value};
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use std::{
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

static INTERRUPT: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn interrupt_callback(_: *mut RawJSContext) -> bool {
    !INTERRUPT.load(Ordering::Acquire)
}

unsafe extern "C" fn native_answer(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    let Some(raw) = NonNull::new(raw) else {
        return false;
    };
    // SAFETY: SpiderMonkey calls this on the owning thread with a live call frame.
    // No context borrow or unrooted GC pointer escapes the callback.
    unsafe {
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        rooted!(&in(cx) let global = CurrentGlobalOrNull(&cx));
        rooted!(&in(cx) let mut value = UndefinedValue());
        let options = CompileOptionsWrapper::new(&cx, c"native-reentry.js".to_owned(), 1);
        if evaluate_script(
            &mut cx,
            global.handle(),
            "6 * 7",
            value.handle_mut(),
            options,
        )
        .is_err()
        {
            return false;
        }
        JS_GC(&mut cx, mozjs::jsapi::GCReason::API);
        args.rval().set(value.get());
        true
    }
}
use mozjs::rust::{
    CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS, evaluate_script,
};
use mozjs::{jsapi::OnNewGlobalHookOption, jsval::UndefinedValue, rooted};

// Spike host queue: only VM-owned JS microtasks are enqueued. Browser host
// microtasks, debugger queues and rejected-promise reporting are separate work.
unsafe extern "C" fn host_data(
    raw: *mut RawJSContext,
    incumbent: mozjs::jsapi::MutableHandle<*mut mozjs::jsapi::JSObject>,
    data: mozjs::jsapi::MutableHandle<*mut mozjs::jsapi::JSObject>,
) -> bool {
    unsafe {
        incumbent.set(mozjs::jsapi::CurrentGlobalOrNull(raw));
        data.set(std::ptr::null_mut());
    }
    true
}
unsafe extern "C" fn host_global(
    _: *mut RawJSContext,
    _: mozjs::jsapi::MutableHandle<*mut mozjs::jsapi::JSObject>,
) -> bool {
    true
}
unsafe extern "C" fn trace_host_task(_: *mut mozjs::jsapi::JSTracer, _: *mut Value) {}
unsafe extern "C" fn drain_jobs(raw: *mut RawJSContext) {
    let Some(raw) = NonNull::new(raw) else {
        return;
    };
    unsafe {
        let mut cx = JSContext::from_ptr(raw);
        while HasRegularMicroTasks(&cx) {
            rooted!(&in(cx) let generic = DequeueNextRegularMicroTask(&cx));
            rooted!(&in(cx) let job = mozjs::jsapi::ToMaybeWrappedJSMicroTask(&generic.get()));
            if job.get().is_null() {
                continue;
            }
            rooted!(&in(cx) let global = mozjs::jsapi::GetExecutionGlobalFromJSMicroTask(job.get()));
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

struct QueueGuard {
    cx: *mut RawJSContext,
    queue: *mut mozjs::glue::RustJobQueue,
}
impl Drop for QueueGuard {
    fn drop(&mut self) {
        // SAFETY: Constructed after Runtime and dropped before it; context remains
        // live, and clearing its non-owning queue pointer precedes deletion.
        unsafe {
            mozjs::jsapi::SetJobQueue(self.cx, std::ptr::null_mut());
            mozjs::glue::DeleteJobQueue(self.queue);
        }
    }
}

fn main() -> anyhow::Result<()> {
    let engine =
        JSEngine::init().map_err(|_| anyhow::anyhow!("SpiderMonkey initialization failed"))?;
    let mut runtime = Runtime::new(engine.handle());
    let interrupt_handle = runtime.thread_safe_js_context();
    let traps = mozjs::glue::JobQueueTraps {
        getHostDefinedData: Some(host_data),
        getHostDefinedGlobal: Some(host_global),
        runJobs: Some(drain_jobs),
        traceNonGCThingMicroTask: Some(trace_host_task),
    };
    // SAFETY: The glue copies these function pointers; the guard owns the queue
    // and is declared after runtime, so runtime outlives it on every return path.
    let _queue = unsafe {
        let queue = mozjs::glue::CreateJobQueue(&traps);
        anyhow::ensure!(!queue.is_null(), "create host job queue");
        SetJobQueue(runtime.cx_no_gc(), queue.cast());
        QueueGuard {
            cx: runtime.cx().raw_cx(),
            queue,
        }
    };
    // SAFETY: Interrupt registration uses the owned context.
    unsafe {
        anyhow::ensure!(
            JS_AddInterruptCallback(runtime.cx_no_gc(), Some(interrupt_callback)),
            "register interrupt callback"
        );
    }
    let options = RealmOptions::default();
    // SAFETY: The context is owned by this thread; the rooted global outlives all
    // evaluations and GC calls, and no JS pointer escapes this runtime.
    rooted!(&in(runtime.cx()) let global = unsafe {
        JS_NewGlobalObject(runtime.cx(), &SIMPLE_GLOBAL_CLASS, std::ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*options)
    });
    anyhow::ensure!(!global.get().is_null(), "could not create realm");
    // SAFETY: Enter the live rooted global while installing its native function.
    unsafe {
        let mut realm = AutoRealm::new_from_handle(runtime.cx(), global.handle());
        let (global, cx) = realm.global_and_reborrow();
        anyhow::ensure!(
            !JS_DefineFunction(
                cx,
                global,
                c"nativeAnswer".as_ptr(),
                Some(native_answer),
                0,
                0
            )
            .is_null(),
            "install native callback"
        );
    }
    rooted!(&in(runtime.cx()) let mut result = UndefinedValue());
    for source in [
        "nativeAnswer()",
        "globalThis.saved = { value: 42 }; saved.value",
        "Array.from({length: 10000}, (_, i) => ({i})); saved.value",
        "if (typeof process !== 'undefined' || typeof Bun !== 'undefined') throw Error('host privilege leak'); saved.value",
    ] {
        let options =
            CompileOptionsWrapper::new(runtime.cx_no_gc(), c"aero-spike.js".to_owned(), 1);
        evaluate_script(
            runtime.cx(),
            global.handle(),
            source,
            result.handle_mut(),
            options,
        )
        .map_err(|_| anyhow::anyhow!("script evaluation failed"))?;
        anyhow::ensure!(
            result.get().is_int32() && result.get().to_int32() == 42,
            "wrong evaluation result"
        );
        // SAFETY: All live JS values are rooted above; this thread owns the runtime.
        unsafe {
            JS_GC(runtime.cx(), mozjs::jsapi::GCReason::API);
        }
    }
    let options = CompileOptionsWrapper::new(runtime.cx_no_gc(), c"promise.js".to_owned(), 1);
    evaluate_script(runtime.cx(), global.handle(), "globalThis.microtask = 0; Promise.resolve().then(() => { microtask = nativeAnswer(); }); microtask", result.handle_mut(), options).map_err(|_| anyhow::anyhow!("promise setup failed"))?;
    anyhow::ensure!(
        result.get().to_int32() == 0,
        "promise ran before checkpoint"
    );
    // This minimal host queue is spike-only. The browser will own HTML microtask checkpoints.
    unsafe {
        RunJobs(runtime.cx());
    }
    let options = CompileOptionsWrapper::new(runtime.cx_no_gc(), c"promise-check.js".to_owned(), 1);
    evaluate_script(
        runtime.cx(),
        global.handle(),
        "microtask",
        result.handle_mut(),
        options,
    )
    .map_err(|_| anyhow::anyhow!("promise check failed"))?;
    anyhow::ensure!(
        result.get().to_int32() == 42,
        "promise checkpoint did not run"
    );

    // SAFETY: Source bytes stay alive through compilation; the module record and
    // evaluation result are rooted, and all operations run inside its realm.
    unsafe {
        let mut realm = AutoRealm::new_from_handle(runtime.cx(), global.handle());
        let (global, cx) = realm.global_and_reborrow();
        let options = CompileOptionsWrapper::new(cx, c"module.js".to_owned(), 1);
        let mut source = mozjs::rust::transform_str_to_source_text(
            "export const answer = 42; globalThis.moduleAnswer = answer;",
        );
        rooted!(&in(cx) let module = CompileModule1(cx, options.ptr, &mut source));
        anyhow::ensure!(!module.get().is_null(), "module compilation failed");
        rooted!(&in(cx) let host_data = UndefinedValue());
        rooted!(&in(cx) let mut loading_promise = std::ptr::null_mut::<mozjs::jsapi::JSObject>());
        anyhow::ensure!(
            LoadRequestedModules1(
                cx,
                module.handle(),
                host_data.handle(),
                loading_promise.handle_mut()
            ),
            "module dependency loading failed"
        );
        RunJobs(cx);
        if !ModuleLink(cx, module.handle()) {
            rooted!(&in(cx) let mut exception = UndefinedValue());
            if JS_GetPendingException(cx, exception.handle_mut()) {
                JS_ClearPendingException(cx);
                rooted!(&in(cx) let message = mozjs::rust::ToString(cx, exception.handle()));
                if !message.get().is_null() {
                    unsafe extern "C" fn report(text: *const std::ffi::c_char) {
                        unsafe {
                            eprintln!(
                                "Module exception: {}",
                                std::ffi::CStr::from_ptr(text).to_string_lossy()
                            );
                        }
                    }
                    EncodeStringToUTF8(cx, message.handle(), report);
                }
            }
            anyhow::bail!("module link failed");
        }
        anyhow::ensure!(
            ModuleEvaluate(cx, module.handle(), result.handle_mut()),
            "module evaluation failed"
        );
        RunJobs(cx);
        let options = CompileOptionsWrapper::new(cx, c"module-check.js".to_owned(), 1);
        evaluate_script(cx, global, "moduleAnswer", result.handle_mut(), options)
            .map_err(|_| anyhow::anyhow!("module check failed"))?;
        anyhow::ensure!(result.get().to_int32() == 42, "module did not run");
    }

    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        INTERRUPT.store(true, Ordering::Release);
        interrupt_handle.request_interrupt_callback();
    });
    let options = CompileOptionsWrapper::new(runtime.cx_no_gc(), c"runaway.js".to_owned(), 1);
    let interrupted = evaluate_script(
        runtime.cx(),
        global.handle(),
        "while (true) {}",
        result.handle_mut(),
        options,
    )
    .is_err();
    watchdog
        .join()
        .map_err(|_| anyhow::anyhow!("watchdog panicked"))?;
    anyhow::ensure!(interrupted, "runaway script was not interrupted");
    println!(
        "AERO_JS_SPIKE_PASS: evaluation, native reentry, full GC, promises, standalone module, runaway interruption, no server globals"
    );
    Ok(())
}
