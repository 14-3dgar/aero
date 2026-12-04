//! Realms of the agent. Every realm's global is created in the compartment of
//! the agent's first global, so same-origin realms pass objects to each other
//! directly, with no cross-compartment wrappers. `kernel.js` runs once, in the
//! first realm, and owns the state every realm shares (wrapper cache, slot
//! tables, event-loop callbacks, observer delivery); `realm.js` runs in each
//! realm, defines its interfaces and registers them with the kernel.
use super::loading::Source;
use mozjs::realm::AutoRealm;
use mozjs::rust::wrappers2::*;
use mozjs::{
    context::{JSContext, RawJSContext},
    jsapi::{self, CallArgs, JSObject, OnNewGlobalHookOption, Value},
    jsval::{Int32Value, ObjectValue, UndefinedValue},
    rooted,
    rust::{CompileOptionsWrapper, HandleObject, RealmOptions, SIMPLE_GLOBAL_CLASS},
};
use std::ptr::NonNull;

/// Global reserved slot holding the realm's index in the agent (int32).
pub(super) const REALM_SLOT: u32 = 2;
/// Reserved slot of the agent's first global holding the kernel object.
pub(super) const AGENT_KERNEL_SLOT: u32 = 3;
/// Global reserved slot holding the realm's `input.js` dispatcher function
/// (after `JSCLASS_GLOBAL_SLOT_COUNT`, reserved via `AERO_GLOBAL_CLASS`).
pub(super) const INPUT_SLOT: u32 = jsapi::JSCLASS_GLOBAL_SLOT_COUNT;

static AERO_GLOBAL_CLASS: jsapi::JSClass = jsapi::JSClass {
    name: c"Global".as_ptr(),
    flags: jsapi::JSCLASS_IS_GLOBAL
        | (((jsapi::JSCLASS_GLOBAL_SLOT_COUNT + 1) & jsapi::JSCLASS_RESERVED_SLOTS_MASK)
            << jsapi::JSCLASS_RESERVED_SLOTS_SHIFT),
    cOps: SIMPLE_GLOBAL_CLASS.cOps,
    spec: std::ptr::null(),
    ext: std::ptr::null(),
    oOps: std::ptr::null(),
};

pub(super) fn kernel_source() -> Source {
    let mut source = Source::inline(include_str!("kernel.js").into());
    source.name = Some("aero-kernel.js".into());
    source
}

const BOOTSTRAP_NAME: &std::ffi::CStr = c"aero-bootstrap.js";

/// A bootstrap source with its code cache digest.
type Bootstrap = (std::rc::Rc<str>, [u8; 32]);

/// The realm bootstrap (realm.js with its parts spliced in) for `limits`,
/// with its code cache digest. Built once per thread and setting: every
/// realm runs the same text, so the code cache compiles it once too.
fn bootstrap(limits: &super::ScriptLimits) -> Bootstrap {
    thread_local! {
        static BUILT: std::cell::RefCell<Option<(bool, Bootstrap)>> =
            const { std::cell::RefCell::new(None) };
    }
    let hooks = limits.test_hooks();
    BUILT.with(|built| {
        let mut built = built.borrow_mut();
        match &*built {
            Some((key, (code, digest))) if *key == hooks => (std::rc::Rc::clone(code), *digest),
            _ => {
                let code: std::rc::Rc<str> = build_realm_source(limits).into();
                let digest = super::code_cache::digest(&code);
                *built = Some((hooks, (std::rc::Rc::clone(&code), digest)));
                (code, digest)
            }
        }
    })
}

/// The realm bootstrap as a source (the agent's first realm).
pub(super) fn realm_source(limits: &super::ScriptLimits) -> Source {
    let mut source = Source::inline(bootstrap(limits).0.to_string());
    source.name = Some(BOOTSTRAP_NAME.to_str().expect("ASCII name").into());
    source
}

fn build_realm_source(limits: &super::ScriptLimits) -> String {
    let source = Source::inline(
        include_str!("realm.js")
            .replace("// AERO_CONSOLE_BINDINGS", include_str!("console.js"))
            .replace("// AERO_EVENT_BINDINGS", include_str!("events.js"))
            .replace("// AERO_ABORT_BINDINGS", include_str!("abort.js"))
            .replace("// AERO_LIFECYCLE", include_str!("lifecycle.js"))
            .replace("// AERO_MESSAGING", include_str!("messaging.js"))
            .replace("// AERO_PERFORMANCE", include_str!("performance.js"))
            .replace(
                "// AERO_WINDOW",
                &include_str!("window.js")
                    .replace(
                        "AERO_USER_AGENT",
                        &serde_json::to_string(crate::net::USER_AGENT).expect("string"),
                    )
                    .replace("AERO_TEST_HOOKS", &limits.test_hooks().to_string()),
            )
            .replace("// AERO_URL", include_str!("url.js"))
            .replace("// AERO_STREAMS", include_str!("streams.js"))
            .replace("// AERO_FETCH", include_str!("fetch.js"))
            .replace("// AERO_NAVIGATION", include_str!("navigation.js"))
            .replace("// AERO_UI_EVENTS", include_str!("ui_events.js"))
            .replace(
                "// AERO_LAYOUT_OBSERVERS",
                include_str!("layout_observers.js"),
            )
            .replace("// AERO_ELEMENTS", include_str!("elements.js"))
            .replace("// AERO_FORMS", include_str!("forms.js"))
            .replace(
                "// AERO_CANVAS",
                &include_str!("canvas.js").replace("// AERO_WEBGL", include_str!("webgl.js")),
            )
            .replace("// AERO_MEDIA", include_str!("media.js"))
            .replace("// AERO_IFRAME", include_str!("iframe.js"))
            .replace("// AERO_STORAGE", include_str!("storage.js"))
            .replace("// AERO_ENCODING", include_str!("encoding.js"))
            .replace("// AERO_XHR", include_str!("xhr.js"))
            .replace("// AERO_WEBSOCKET", include_str!("websocket.js"))
            .replace("// AERO_PLATFORM", include_str!("platform.js"))
            .replace("// AERO_WORKERS", include_str!("workers.js"))
            .replace("// AERO_NODES", include_str!("nodes.js"))
            .replace("// AERO_TRAVERSAL", include_str!("traversal.js"))
            .replace("// AERO_STYLESHEETS", include_str!("stylesheets.js"))
            .replace("// AERO_INPUT", include_str!("input.js"))
            .replace(
                "// AERO_CUSTOM_ELEMENTS",
                include_str!("custom_elements.js"),
            )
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
    source.code
}

/// The compartment of a live object. `JS::GetCompartmentForRealm` is inline:
/// the compartment is the first field of every realm (`JS::shadow::Realm`).
unsafe fn compartment(object: *mut JSObject) -> *mut jsapi::JS::Compartment {
    unsafe {
        let realm = jsapi::JS::GetObjectRealmOrNull(object);
        if realm.is_null() {
            return std::ptr::null_mut();
        }
        (*realm.cast::<jsapi::JS::shadow::Realm>()).compartment_
    }
}

/// Creates a global object. With a non-null `agent` global the new realm
/// joins that global's compartment (RealmCreationOptions with
/// `CompartmentSpecifier::ExistingCompartment`).
///
/// # Safety
/// Called on the VM thread; `agent` is null or a live global.
pub(super) unsafe fn new_global(cx: &mut JSContext, agent: *mut JSObject) -> *mut JSObject {
    unsafe {
        let mut options = RealmOptions::default();
        let shared = if agent.is_null() {
            std::ptr::null_mut()
        } else {
            compartment(agent)
        };
        if !shared.is_null() {
            let creation = &mut options.creationOptions_;
            creation.compSpec_ = jsapi::JS::CompartmentSpecifier::ExistingCompartment;
            creation.__bindgen_anon_1.comp_ = shared;
        } else if !agent.is_null() {
            return std::ptr::null_mut();
        }
        let global = JS_NewGlobalObject(
            cx,
            &AERO_GLOBAL_CLASS,
            std::ptr::null_mut(),
            OnNewGlobalHookOption::FireOnNewGlobalHook,
            &*options,
        );
        debug_assert!(
            global.is_null() || shared.is_null() || compartment(global) == shared,
            "same-origin realms share the agent's compartment"
        );
        global
    }
}

/// Installs a realm's native entry points (`__aeroHost`, `__aeroLog`,
/// `__aeroNative`) and its realm index. The bootstrap captures and deletes
/// the properties.
pub(super) fn install(cx: &mut JSContext, global: HandleObject, index: usize) -> bool {
    unsafe {
        let mut realm = AutoRealm::new_from_handle(cx, global);
        let (global, cx) = realm.global_and_reborrow();
        let slot = Int32Value(index as i32);
        jsapi::JS_SetReservedSlot(global.get(), REALM_SLOT, &slot);
        !JS_DefineFunction(
            cx,
            global,
            c"__aeroHost".as_ptr(),
            Some(super::host::dispatch),
            1,
            0,
        )
        .is_null()
            && !JS_DefineFunction(
                cx,
                global,
                c"__aeroLog".as_ptr(),
                Some(super::console::log),
                2,
                0,
            )
            .is_null()
            && super::bindings::install(cx, global)
    }
}

/// Defines `__aeroKernel` (captured and deleted by realm.js) on `global`.
fn define_kernel(cx: &mut JSContext, global: HandleObject, kernel: HandleObject) -> bool {
    unsafe {
        let mut realm = AutoRealm::new_from_handle(cx, global);
        let (global, cx) = realm.global_and_reborrow();
        rooted!(&in(cx) let value = ObjectValue(kernel.get()));
        JS_DefineProperty(cx, global, c"__aeroKernel".as_ptr(), value.handle(), 0)
    }
}

/// Runs the realm bootstrap in `global` (compiled through the code cache);
/// false with the exception pending on failure.
fn run_bootstrap(cx: &mut JSContext, global: HandleObject, limits: &super::ScriptLimits) -> bool {
    let (code, digest) = bootstrap(limits);
    let mut realm = AutoRealm::new_from_handle(cx, global);
    let (_, cx) = realm.global_and_reborrow();
    let options = CompileOptionsWrapper::new(cx, BOOTSTRAP_NAME.to_owned(), 1);
    rooted!(&in(cx) let script = super::code_cache::compile_digested(cx, &options, &code, digest));
    rooted!(&in(cx) let mut value = UndefinedValue());
    let ok = !script.get().is_null()
        && unsafe { JS_ExecuteScript(cx, script.handle(), value.handle_mut()) };
    if !ok {
        mozjs::panic::maybe_resume_unwind();
    }
    ok
}

/// Keeps the kernel object (the completion value of kernel.js in the
/// agent's first realm) in `AGENT_KERNEL_SLOT` and hands it to that realm's
/// bootstrap.
pub(super) fn attach_kernel(
    cx: &mut JSContext,
    global: HandleObject,
    kernel: mozjs::rust::HandleValue,
) -> bool {
    if !kernel.get().is_object() {
        return false;
    }
    unsafe {
        jsapi::JS_SetReservedSlot(global.get(), AGENT_KERNEL_SLOT, &kernel.get());
    }
    rooted!(&in(cx) let object = kernel.get().to_object());
    define_kernel(cx, global, object.handle())
}

/// Creates the realm of `document` (shown with `view`) as a child of realm
/// `parent`, in the agent's compartment, for the iframe `frame` if any: adds
/// the document to the agent, creates and installs the global and runs the
/// realm bootstrap. Returns the realm index. On failure the document is
/// dropped again; the error is None when an exception or a termination is
/// pending (the bootstrap failed), else it says why.
pub(super) fn create_child(
    cx: &mut JSContext,
    parent: usize,
    document: crate::dom::Document,
    view: super::view::ViewState,
    frame: Option<crate::dom::NodeId>,
    worker: bool,
) -> Result<usize, Option<String>> {
    let (index, agent_global) = super::host::with_agent(|agent| {
        let index = agent.add_document(document, view, parent)?;
        let entry = agent.entry_mut(index)?;
        entry.frame = frame;
        entry.worker = worker;
        Ok((index, agent.global(0)))
    })
    .map_err(|error| Some(error.to_string()))?;
    // From here a failure drops the new document again, so its index is
    // reused.
    let fail = |message: Option<&str>| {
        let _ = super::host::with_agent(|agent| {
            agent.remove_document(index);
            Ok(())
        });
        Err(message.map(str::to_owned))
    };
    rooted!(&in(cx) let agent_global = agent_global);
    rooted!(&in(cx) let global = unsafe { new_global(cx, agent_global.get()) });
    if global.get().is_null() || !install(cx, global.handle(), index) {
        return fail(Some("realm global could not be created"));
    }
    if super::host::with_agent(|agent| agent.set_global(index, global.get())).is_err() {
        return fail(Some("realm global could not be attached"));
    }
    let mut kernel = UndefinedValue();
    unsafe {
        mozjs::glue::JS_GetReservedSlot(agent_global.get(), AGENT_KERNEL_SLOT, &mut kernel);
    }
    if !kernel.is_object() {
        return fail(Some("agent kernel is missing"));
    }
    rooted!(&in(cx) let kernel = kernel.to_object());
    if !define_kernel(cx, global.handle(), kernel.handle()) {
        return fail(Some("realm kernel could not be defined"));
    }
    if !run_bootstrap(cx, global.handle(), &super::host::limits()) {
        // A termination (no pending exception) stays uncatchable.
        return fail(None);
    }
    Ok(index)
}

/// Evaluates internal `code` in a realm's global. An exception is reported
/// like an uncaught script error; false only when the VM was terminated (the
/// budget expired) or the realm is gone.
pub(super) fn run_in_realm(cx: &mut JSContext, realm: usize, code: &str) -> bool {
    let global =
        super::host::with_agent(|agent| Ok(agent.global(realm))).unwrap_or(std::ptr::null_mut());
    if global.is_null() {
        return false;
    }
    rooted!(&in(cx) let global = global);
    rooted!(&in(cx) let mut value = UndefinedValue());
    let options = CompileOptionsWrapper::new(cx, c"aero-frames.js".to_owned(), 1);
    if mozjs::rust::evaluate_script(cx, global.handle(), code, value.handle_mut(), options).is_ok()
    {
        return true;
    }
    if !unsafe { jsapi::JS_IsExceptionPending(cx.raw_cx()) } {
        return false;
    }
    let mut realm = AutoRealm::new_from_handle(cx, global.handle());
    let (_, cx) = realm.global_and_reborrow();
    if let Some(error) = super::host::report_exception(cx) {
        super::host::report_error(&error);
    }
    true
}

/// A child realm of `parent` with an empty HTML document at `url`
/// (about:blank by default), in its own arena and the agent's compartment.
fn create_blank(
    cx: &mut JSContext,
    parent: usize,
    url: Option<String>,
    worker: bool,
) -> Result<usize, Option<String>> {
    let created = (|| -> anyhow::Result<_> {
        let document = crate::parser::parse(b"<html><head></head><body></body></html>")?;
        let view = super::view::ViewState::new(super::ScriptView {
            width: 300,
            height: 150,
            url: url.or_else(|| Some("about:blank".into())),
            ..Default::default()
        })?;
        Ok((document, view))
    })();
    match created {
        Ok((document, view)) => create_child(cx, parent, document, view, None, worker),
        Err(error) => Err(Some(error.to_string())),
    }
}

/// Shared body of the realm-creating natives: the optional string URL
/// argument, then the new realm (`answer` turns its index into the return
/// value) or a TypeError.
unsafe fn blank_realm_native(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
    worker: bool,
    answer: fn(usize) -> Value,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        if !worker && !super::host::limits().test_hooks() {
            mozjs::error::throw_type_error(&mut cx, c"createRealm is a test hook");
            return false;
        }
        let parent = super::host::current_realm(raw.as_ptr());
        let argument = args.get(0).get();
        let url = if argument.is_string() {
            match super::bindings::read_string(&cx, argument.to_string()) {
                Ok(url) => Some(url),
                Err(_) => return false,
            }
        } else {
            None
        };
        match create_blank(&mut cx, parent, url, worker) {
            Ok(index) => {
                args.rval().set(answer(index));
                true
            }
            Err(None) => false,
            Err(Some(message)) => {
                if !jsapi::JS_IsExceptionPending(cx.raw_cx()) {
                    let message =
                        std::ffi::CString::new(message.replace('\0', " ")).unwrap_or_default();
                    mozjs::error::throw_type_error(&mut cx, &message);
                }
                false
            }
        }
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// `createRealm(url?)` (test hook, `ScriptLimits::test_hooks`): a child
/// realm of the calling realm, with an empty HTML document (about:blank
/// unless a URL is given). Returns the new global; the caller completes its
/// document.
pub(super) unsafe extern "C" fn create_realm(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    unsafe {
        blank_realm_native(raw, argc, vp, false, |index| {
            ObjectValue(
                super::host::with_agent(|agent| Ok(agent.global(index)))
                    .unwrap_or(std::ptr::null_mut()),
            )
        })
    }
}

/// `createWorkerRealm(url)`: the realm of a dedicated worker created by the
/// calling realm (workers.js), whose document only gives it a URL and a
/// script environment; its bootstrap sees `isWorker()`. Returns its index.
pub(super) unsafe extern "C" fn create_worker_realm(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    unsafe { blank_realm_native(raw, argc, vp, true, |index| Int32Value(index as i32)) }
}
