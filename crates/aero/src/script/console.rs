//! Console sink and unhandled promise rejection reporting. Messages are echoed
//! to stderr and kept in a bounded per-document buffer that host replies drain.
use mozjs::gc::RootedTraceableBox;
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use mozjs::{
    context::{JSContext, RawJSContext},
    conversions::{ConversionResult, FromJSValConvertible},
    jsapi::{self, CallArgs, Heap, JSObject, PromiseRejectionHandlingState, Value},
    jsval::UndefinedValue,
    rooted,
    rust::Handle,
};
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, collections::BTreeMap, ptr::NonNull};

/// Longest stored message; stderr receives the same truncated text.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Most unhandled rejections rooted between two checkpoints.
const MAX_REJECTIONS: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleMessage {
    /// One of log, info, warn, error or debug.
    pub level: String,
    pub text: String,
}

#[derive(Default)]
struct Console {
    messages: Vec<ConsoleMessage>,
    limit: usize,
    dropped: usize,
    /// Rejected promises without a handler, rooted until the next checkpoint.
    /// Keyed by promise id (assigned when first asked for, normally at the
    /// rejection, so reports keep rejection order) and bounded.
    rejections: BTreeMap<u64, RootedTraceableBox<Heap<*mut JSObject>>>,
    /// Unhandled rejections not tracked because the map was full.
    untracked: usize,
}
thread_local! { static CONSOLE: RefCell<Console> = RefCell::default(); }

pub(super) struct ConsoleGuard {
    cx: *mut RawJSContext,
}
impl ConsoleGuard {
    /// Caller must drop the guard before the runtime, which traces the roots.
    pub(super) fn install(cx: &mut JSContext, limit: usize) -> Self {
        CONSOLE.with(|console| {
            *console.borrow_mut() = Console {
                limit,
                ..Default::default()
            }
        });
        unsafe {
            SetPromiseRejectionTrackerCallback(cx, Some(track_rejection), std::ptr::null_mut())
        };
        Self {
            cx: unsafe { cx.raw_cx() },
        }
    }
}
impl Drop for ConsoleGuard {
    fn drop(&mut self) {
        // SAFETY: The runtime outlives this guard (private module contract).
        unsafe {
            jsapi::SetPromiseRejectionTrackerCallback(self.cx, None, std::ptr::null_mut());
        }
        CONSOLE.with(|console| *console.borrow_mut() = Console::default());
    }
}

pub(super) fn push(level: &str, text: &str) {
    let mut end = text.len().min(MAX_MESSAGE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let text = &text[..end];
    eprintln!("[console.{level}] {text}");
    CONSOLE.with(|console| {
        let mut console = console.borrow_mut();
        if console.messages.len() < console.limit {
            console.messages.push(ConsoleMessage {
                level: level.to_owned(),
                text: text.to_owned(),
            });
        } else {
            console.dropped += 1;
        }
    });
}

/// Messages since the previous drain, with a note when the buffer overflowed.
pub(super) fn take() -> Vec<ConsoleMessage> {
    CONSOLE.with(|console| {
        let mut console = console.borrow_mut();
        let mut messages = std::mem::take(&mut console.messages);
        let dropped = std::mem::take(&mut console.dropped);
        if dropped > 0 {
            messages.push(ConsoleMessage {
                level: "warn".into(),
                text: format!("{dropped} console messages dropped"),
            });
        }
        messages
    })
}

/// `__aeroLog(level, text)`, captured and deleted by the console bindings.
pub(super) unsafe extern "C" fn log(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        if argc != 2 {
            mozjs::error::throw_type_error(&mut cx, c"console sink needs a level and text");
            return false;
        }
        let mut text = Vec::new();
        for i in 0..2 {
            match String::from_jsval(&mut cx, Handle::from_raw(args.get(i)), ()) {
                Ok(ConversionResult::Success(value)) => text.push(value),
                _ => return false,
            }
        }
        push(&text[0], &text[1]);
        args.rval().set(UndefinedValue());
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

unsafe extern "C" fn track_rejection(
    _: *mut RawJSContext,
    _muted: bool,
    promise: jsapi::HandleObject,
    state: PromiseRejectionHandlingState,
    _: *mut std::ffi::c_void,
) {
    // Only bookkeeping happens here; no script runs inside the VM callback.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let id = jsapi::GetPromiseID(promise);
        CONSOLE.with(|console| {
            let Ok(mut console) = console.try_borrow_mut() else {
                return;
            };
            match state {
                PromiseRejectionHandlingState::Unhandled => {
                    if console.rejections.len() >= MAX_REJECTIONS {
                        console.untracked += 1;
                        return;
                    }
                    let root = RootedTraceableBox::new(Heap::default());
                    root.set(promise.get());
                    console.rejections.insert(id, root);
                }
                PromiseRejectionHandlingState::Handled => {
                    console.rejections.remove(&id);
                }
            }
        });
    }));
}

/// Rounds of `unhandledrejection` dispatch per checkpoint: listeners may
/// reject further promises, whose jobs run before the next round.
const MAX_REJECTION_ROUNDS: usize = 8;

/// HTML "notify about rejected promises": each rejection still unhandled at
/// a microtask checkpoint fires `unhandledrejection` at its promise's global
/// and, unless a listener canceled it, is reported as a console error.
pub(super) fn report_rejections(cx: &mut JSContext, global: mozjs::rust::HandleObject) {
    for _ in 0..MAX_REJECTION_ROUNDS {
        if !report_rejections_once(cx, global) {
            return;
        }
        // Jobs queued by the listeners (and the rejections they leave) are
        // part of this checkpoint.
        unsafe { RunJobs(cx) };
    }
}

/// One round of `report_rejections`; false when nothing was pending.
fn report_rejections_once(cx: &mut JSContext, global: mozjs::rust::HandleObject) -> bool {
    let (pending, untracked) = CONSOLE.with(|console| {
        let mut console = console.borrow_mut();
        (
            std::mem::take(&mut console.rejections),
            std::mem::take(&mut console.untracked),
        )
    });
    if untracked > 0 {
        // Some of these may have been handled later; their fate is unknown.
        push(
            "warn",
            &format!("{untracked} promise rejections were not tracked"),
        );
    }
    if pending.is_empty() {
        return false;
    }
    for promise in pending.into_values() {
        // SAFETY: The promise stays rooted by its box and the reason on the
        // stack while listeners run and while it is rethrown into the shared
        // exception formatter. Every realm shares one compartment, so the
        // promise is never a cross-compartment wrapper.
        unsafe {
            let owner = jsapi::GetNonCCWObjectGlobal(promise.get());
            rooted!(&in(cx) let owner = if owner.is_null() { global.get() } else { owner });
            let mut realm = AutoRealm::new_from_handle(cx, owner.handle());
            let (_, cx) = realm.global_and_reborrow();
            rooted!(&in(cx) let mut reason = UndefinedValue());
            mozjs::glue::JS_GetPromiseResult(promise.handle().into(), reason.handle_mut().into());
            if super::host::report_rejection(cx, promise.get(), reason.get()) {
                continue;
            }
            JS_SetPendingException(
                cx,
                reason.handle(),
                jsapi::ExceptionStackBehavior::DoNotCapture,
            );
            let text = super::host::take_exception(cx);
            push("error", &format!("Uncaught (in promise) {text}"));
        }
    }
    true
}
