//! Typed native bridge. `__aeroNative` is a table of JSNatives that read node
//! handles, strings, booleans and numbers straight from the argument vector and
//! return VM values without JSON. The bootstrap captures and deletes it, as it
//! does `__aeroAgent`; operations that are not migrated keep the JSON path.
//!
//! Rust holds no VM objects here: only integer handles, plus the realm's kernel
//! functions in reserved global slots that the global itself traces.
//!
//! Every realm gets its own table (natives run in the realm that created
//! them). Handles are agent-wide; a native operates on the arena of its first
//! node argument (`Scope::Node`) or on the calling realm's document
//! (`Scope::Realm`, from the global's realm slot).
use super::host::{Agent, Settled, with_agent};
use crate::dom::{Document, NodeId};
use mozjs::rust::wrappers2::*;
use mozjs::{
    context::{JSContext, RawJSContext},
    gc::ValueArray,
    glue,
    jsapi::{
        self, CallArgs, ExceptionStackBehavior, HandleValueArray, JSNative, JSObject, JSString,
        Value,
    },
    jsval::{BooleanValue, DoubleValue, Int32Value, NullValue, ObjectValue, StringValue},
    jsval::{JSVal, UndefinedValue},
    rooted,
    rust::HandleObject,
};
use std::{cell::Cell, ptr::NonNull, rc::Rc};

mod agent;
mod canvas;
mod document;
mod element;
pub(super) mod fetch;
mod forms;
mod media;
mod node;
mod observers;
mod query;
mod url;
pub(super) use element::{CssOp, attribute};
pub(super) use node::Kinds;

/// Global reserved slot holding `kernel(name, message, pending)`, the bootstrap
/// function that builds exceptions and schedules observer delivery on errors.
const KERNEL_SLOT: u32 = 0;

/// Shared flags read by the bootstrap after mutating native calls. Index 0 is
/// "mutation observer or slot-change work pending". The storage is leaked once
/// per thread, so the external ArrayBuffer can never outlive it.
#[repr(C, align(8))]
struct Flags([Cell<i32>; 4]);
thread_local! {
    static FLAGS: &'static Flags = Box::leak(Box::new(Flags(Default::default())));
}
/// Bitmap bytes held by live canvas contexts.
pub(super) fn canvas_bitmap_bytes() -> usize {
    canvas::bitmap_bytes_live()
}
/// Stops media players and forgets source buffers (a new document starts).
pub(super) fn reset_media() {
    media::reset();
}
/// Forgets decoded canvas images (a new document starts).
pub(super) fn reset_canvas_images() {
    canvas::reset_images();
}
pub(super) fn set_mutation_pending(pending: bool) {
    FLAGS.with(|flags| flags.0[0].set(i32::from(pending)));
}
/// Index 1: nodes moved to another realm's arena wait for `takeAdopted`.
pub(super) fn set_adopted_pending(pending: bool) {
    FLAGS.with(|flags| flags.0[1].set(i32::from(pending)));
}

/// Index 2: custom element reactions wait for `takeReactions`.
pub(super) fn set_reactions_pending(pending: bool) {
    FLAGS.with(|flags| flags.0[2].set(i32::from(pending)));
}

/// Which document a native operates on.
#[derive(Clone, Copy)]
pub(super) enum Scope {
    /// The arena of the node handle in argument 0.
    Node,
    /// The calling realm's document.
    Realm,
}

/// The arguments and borrowed state of one native operation.
pub(super) struct Ctx<'a> {
    cx: &'a JSContext,
    args: &'a CallArgs,
    pub agent: &'a mut Agent,
    pub document: &'a mut Document,
    /// The calling realm for `Scope::Realm` natives; the realm of the node's
    /// document for `Scope::Node` ones (which never need the caller).
    pub realm: usize,
    /// Argument 0 as resolved by `Scope::Node` (a node of `document`).
    first: Option<NodeId>,
}
impl Ctx<'_> {
    fn arg(&self, i: u32) -> JSVal {
        self.args.get(i).get()
    }
    /// A node handle (int32) of the operation's document.
    pub fn node(&self, i: u32) -> anyhow::Result<NodeId> {
        if i == 0
            && let Some(node) = self.first
        {
            return Ok(node);
        }
        let node = self.any_node(i)?;
        anyhow::ensure!(
            self.document.get(node).is_some(),
            "node belongs to another document"
        );
        Ok(node)
    }
    /// A node handle of any realm's document.
    pub fn any_node(&self, i: u32) -> anyhow::Result<NodeId> {
        let value = self.arg(i);
        anyhow::ensure!(value.is_int32(), "expected node argument");
        u32::try_from(value.to_int32())
            .map_err(|_| anyhow::anyhow!("invalid node handle"))
            .and_then(|handle| self.agent.node(handle))
    }
    /// A Document node handle of the operation's arena.
    pub fn document_node(&self, i: u32) -> anyhow::Result<NodeId> {
        let node = self.node(i)?;
        anyhow::ensure!(
            matches!(
                self.document.node(node).kind,
                crate::dom::NodeKind::Document
            ),
            "not a document"
        );
        Ok(node)
    }
    pub fn boolean(&self, i: u32) -> bool {
        let value = self.arg(i);
        value.is_boolean() && value.to_boolean()
    }
    /// An optional string: None for null/undefined.
    pub fn optional_string(&self, i: u32) -> anyhow::Result<Option<String>> {
        if self.arg(i).is_null_or_undefined() {
            return Ok(None);
        }
        self.string(i).map(Some)
    }
    /// A number argument (int32 or double).
    pub fn number(&self, i: u32) -> anyhow::Result<f64> {
        let value = self.arg(i);
        if value.is_int32() {
            return Ok(f64::from(value.to_int32()));
        }
        anyhow::ensure!(value.is_double(), "expected number argument");
        Ok(value.to_double())
    }
    /// The number of arguments passed.
    pub fn argc(&self) -> u32 {
        self.args.argc_
    }
    pub fn int(&self, i: u32) -> anyhow::Result<i32> {
        let value = self.arg(i);
        anyhow::ensure!(value.is_int32(), "expected integer argument");
        Ok(value.to_int32())
    }
    /// A node handle, or None for null/undefined.
    pub fn optional_node(&self, i: u32) -> anyhow::Result<Option<NodeId>> {
        if self.arg(i).is_null_or_undefined() {
            return Ok(None);
        }
        self.node(i).map(Some)
    }
    /// The bytes of a Uint8Array argument, borrowed in place: the caller
    /// must not run script or collect garbage while it holds them.
    pub fn bytes(&self, i: u32) -> anyhow::Result<&[u8]> {
        let value = self.arg(i);
        anyhow::ensure!(value.is_object(), "expected a Uint8Array");
        let (mut length, mut shared, mut data) = (0usize, false, std::ptr::null_mut());
        // SAFETY: The array is rooted by the call frame and the slice ends
        // with the borrow of `self`, inside the native call.
        unsafe {
            let object = jsapi::JS_GetObjectAsUint8Array(
                value.to_object(),
                &mut length,
                &mut shared,
                &mut data,
            );
            anyhow::ensure!(!object.is_null(), "expected a Uint8Array");
            if length == 0 || data.is_null() {
                return Ok(&[]);
            }
            Ok(std::slice::from_raw_parts(data, length))
        }
    }
    /// A string argument. The bootstrap performs WebIDL conversion first. The
    /// JSON bridge's per-request size limit applies to each string here too.
    pub fn string(&self, i: u32) -> anyhow::Result<String> {
        let value = self.arg(i);
        anyhow::ensure!(value.is_string(), "expected string argument");
        let limit = self.agent.limits.script_bytes;
        // SAFETY: The value is a live string argument rooted by the call frame.
        let text = unsafe {
            let string = value.to_string();
            // Every UTF-16 unit takes at least one UTF-8 byte.
            anyhow::ensure!(
                jsapi::JS_GetStringLength(string) <= limit,
                "DOM operation exceeds size limit"
            );
            read_string(self.cx, string)?
        };
        anyhow::ensure!(text.len() <= limit, "DOM operation exceeds size limit");
        Ok(text)
    }
}

/// Handles returned as they are (no NodeId lookup).
pub(super) struct HandleList(pub Vec<u32>);
/// A list of strings, returned as an array.
pub(super) struct Strings(pub Vec<String>);
/// A mixed list, returned as an array.
pub(super) struct Items(pub Vec<Item>);
impl IntoRet for Items {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Items(self.0)
    }
}
/// One element of a mixed list (`Ret::Items`).
pub(super) enum Item {
    Int(i32),
    Num(f64),
    Str(String),
    Bytes(Vec<u8>),
    Null,
}

/// A return value converted while the host is borrowed (handles need the
/// handle table) and turned into a VM value after every borrow ended.
pub(super) enum Ret {
    Undefined,
    Null,
    Bool(bool),
    Int(i32),
    Num(f64),
    Str(String),
    Handles(Vec<u32>),
    Strings(Vec<String>),
    Items(Vec<Item>),
    Info(NodeInfo),
}
pub(super) struct NodeInfo {
    pub kind: i32,
    pub name: String,
    pub namespace: Option<String>,
    pub local: Option<String>,
    pub prefix: Option<String>,
    pub bits: i32,
}
pub(super) trait IntoRet {
    fn into_ret(self, host: &mut Agent) -> Ret;
}
impl IntoRet for () {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Undefined
    }
}
impl IntoRet for bool {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Bool(self)
    }
}
impl IntoRet for i32 {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Int(self)
    }
}
impl IntoRet for f64 {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Num(self)
    }
}
impl IntoRet for String {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Str(self)
    }
}
impl IntoRet for NodeId {
    fn into_ret(self, host: &mut Agent) -> Ret {
        Ret::Int(host.id(self) as i32)
    }
}
impl<T: IntoRet> IntoRet for Option<T> {
    fn into_ret(self, host: &mut Agent) -> Ret {
        self.map_or(Ret::Null, |value| value.into_ret(host))
    }
}
impl IntoRet for Vec<NodeId> {
    fn into_ret(self, host: &mut Agent) -> Ret {
        Ret::Handles(self.into_iter().map(|node| host.id(node)).collect())
    }
}
impl IntoRet for HandleList {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Handles(self.0)
    }
}
impl IntoRet for Strings {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Strings(self.0)
    }
}
impl IntoRet for NodeInfo {
    fn into_ret(self, _: &mut Agent) -> Ret {
        Ret::Info(self)
    }
}

impl Ret {
    /// Stores the value in `rval`; false (with an exception pending) on OOM.
    unsafe fn store(self, cx: &mut JSContext, rval: jsapi::MutableHandleValue) -> bool {
        unsafe {
            match self {
                Ret::Undefined => rval.set(UndefinedValue()),
                Ret::Null => rval.set(NullValue()),
                Ret::Bool(value) => rval.set(BooleanValue(value)),
                Ret::Int(value) => rval.set(Int32Value(value)),
                Ret::Num(value) => rval.set(DoubleValue(value)),
                Ret::Str(text) => {
                    let string = new_string(cx, &text);
                    if string.is_null() {
                        return false;
                    }
                    rval.set(StringValue(&*string));
                }
                Ret::Handles(handles) => {
                    // Int32 values are not GC things, so the vector needs no root.
                    let values: Vec<Value> =
                        handles.iter().map(|h| Int32Value(*h as i32)).collect();
                    let contents = HandleValueArray {
                        length_: values.len(),
                        elements_: values.as_ptr(),
                    };
                    let array = NewArrayObject(cx, &contents);
                    if array.is_null() {
                        return false;
                    }
                    rval.set(ObjectValue(array));
                }
                Ret::Strings(strings) => {
                    // Elements are defined, not assigned, so setters on
                    // Array.prototype never run; each string is rooted by the
                    // array as soon as it exists.
                    rooted!(&in(cx) let array = NewArrayObject1(cx, strings.len()));
                    if array.get().is_null() {
                        return false;
                    }
                    for (index, text) in strings.iter().enumerate() {
                        rooted!(&in(cx) let string = new_string(cx, text));
                        if string.get().is_null()
                            || !JS_DefineElement3(
                                cx,
                                array.handle(),
                                index as u32,
                                string.handle(),
                                jsapi::JSPROP_ENUMERATE as u32,
                            )
                        {
                            return false;
                        }
                    }
                    rval.set(ObjectValue(array.get()));
                }
                Ret::Items(items) => {
                    // Defined, not assigned (no Array.prototype setters); each
                    // string is rooted by the array once defined.
                    rooted!(&in(cx) let array = NewArrayObject1(cx, items.len()));
                    if array.get().is_null() {
                        return false;
                    }
                    for (index, item) in items.into_iter().enumerate() {
                        rooted!(&in(cx) let mut value = UndefinedValue());
                        match item {
                            Item::Int(n) => value.set(Int32Value(n)),
                            Item::Num(n) => value.set(DoubleValue(n)),
                            Item::Null => value.set(NullValue()),
                            Item::Str(text) => {
                                let string = new_string(cx, &text);
                                if string.is_null() {
                                    return false;
                                }
                                value.set(StringValue(&*string));
                            }
                            Item::Bytes(bytes) => {
                                rooted!(&in(cx) let mut obj = std::ptr::null_mut::<jsapi::JSObject>());
                                if mozjs::typedarray::Uint8Array::create(
                                    cx,
                                    mozjs::typedarray::CreateWith::Slice(&bytes),
                                    obj.handle_mut(),
                                )
                                .is_err()
                                    || obj.get().is_null()
                                {
                                    return false;
                                }
                                value.set(ObjectValue(obj.get()));
                            }
                        }
                        if !JS_DefineElement(
                            cx,
                            array.handle(),
                            index as u32,
                            value.handle(),
                            jsapi::JSPROP_ENUMERATE as u32,
                        ) {
                            return false;
                        }
                    }
                    rval.set(ObjectValue(array.get()));
                }
                Ret::Info(info) => {
                    // The elements are rooted while the strings are created, and
                    // the array is built in one step: element assignment would run
                    // setters page code defined on Array.prototype.
                    let mut values = [NullValue(); 6];
                    values[0] = Int32Value(info.kind);
                    values[5] = Int32Value(info.bits);
                    rooted!(&in(cx) let elements = ValueArray::new(values));
                    let strings = [Some(info.name), info.namespace, info.local, info.prefix];
                    for (index, text) in strings.into_iter().enumerate() {
                        if let Some(text) = text {
                            let string = new_string(cx, &text);
                            if string.is_null() {
                                return false;
                            }
                            *elements.get_mut_ptr().add(index + 1) = StringValue(&*string);
                        }
                    }
                    let array = NewArrayObject(cx, &HandleValueArray::from(&elements));
                    if array.is_null() {
                        return false;
                    }
                    rval.set(ObjectValue(array));
                }
            }
            true
        }
    }
}

/// DOM strings are Rust strings. A lone UTF-16 surrogate has no scalar value, so
/// it is stored as two characters: the noncharacter U+FDD0, then the matching
/// code point of U+10F800..U+10FFFF (the top of the last private-use plane). On
/// the way out only that pair turns back into the surrogate, so text from the
/// parser or JSON that contains either character alone still round-trips; only
/// the literal sequence U+FDD0 followed by such a code point is ambiguous.
const SURROGATE_MARK: char = '\u{FDD0}';
const SURROGATE_BASE: u32 = 0x10_F800;

pub(super) fn encode_utf16(text: &str) -> Vec<u16> {
    let mut units = Vec::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == SURROGATE_MARK
            && let Some(code) = chars
                .clone()
                .next()
                .map(u32::from)
                .filter(|code| *code >= SURROGATE_BASE)
        {
            chars.next();
            units.push((0xD800 + code - SURROGATE_BASE) as u16);
            continue;
        }
        let mut buffer = [0; 2];
        units.extend_from_slice(ch.encode_utf16(&mut buffer));
    }
    units
}

fn decode_utf16(units: &[u16]) -> String {
    // ASCII prefix unit by unit (vectorizes), then general decoding.
    let ascii = units.iter().position(|&u| u >= 0x80).unwrap_or(units.len());
    let mut bytes = Vec::with_capacity(units.len() + (units.len() - ascii) * 2);
    bytes.extend(units[..ascii].iter().map(|&u| u as u8));
    // SAFETY: only ASCII bytes so far.
    let mut text = unsafe { String::from_utf8_unchecked(bytes) };
    for unit in char::decode_utf16(units[ascii..].iter().copied()) {
        match unit {
            Ok(ch) => text.push(ch),
            Err(error) => {
                let offset = u32::from(error.unpaired_surrogate()) - 0xD800;
                text.push(SURROGATE_MARK);
                text.push(char::from_u32(SURROGATE_BASE + offset).expect("private-use scalar"));
            }
        }
    }
    text
}

/// Copies a VM string with the Latin-1 and two-byte fast paths.
pub(super) unsafe fn read_string(cx: &JSContext, string: *mut JSString) -> anyhow::Result<String> {
    unsafe {
        let mut length = 0;
        if jsapi::JS_DeprecatedStringHasLatin1Chars(string) {
            let chars = JS_GetLatin1StringCharsAndLength(cx, string, &mut length);
            anyhow::ensure!(!chars.is_null(), "string conversion failed");
            let bytes = std::slice::from_raw_parts(chars, length);
            if bytes.is_ascii() {
                return Ok(String::from_utf8_unchecked(bytes.to_vec()));
            }
            let ascii = bytes.iter().position(|&b| b >= 0x80).unwrap_or(bytes.len());
            let mut text = String::with_capacity(bytes.len() + (bytes.len() - ascii));
            text.push_str(std::str::from_utf8_unchecked(&bytes[..ascii]));
            text.extend(bytes[ascii..].iter().map(|&byte| char::from(byte)));
            return Ok(text);
        }
        let chars = JS_GetTwoByteStringCharsAndLength(cx, string, &mut length);
        anyhow::ensure!(!chars.is_null(), "string conversion failed");
        Ok(decode_utf16(std::slice::from_raw_parts(chars, length)))
    }
}

pub(super) unsafe fn new_string(cx: &mut JSContext, text: &str) -> *mut JSString {
    unsafe {
        if text.is_ascii() {
            return JS_NewStringCopyN(cx, text.as_ptr().cast(), text.len());
        }
        let units = encode_utf16(text);
        JS_NewUCStringCopyN(cx, units.as_ptr(), units.len())
    }
}

/// Throws through the realm kernel: a DOMException for DOM errors, otherwise
/// a TypeError. `pending` also schedules observer delivery, as the JSON path's
/// error responses do.
unsafe fn throw(cx: &mut JSContext, error: &anyhow::Error, pending: bool) -> bool {
    // A failed string read (out of memory) already left its exception pending;
    // calling the kernel now would run JS with an exception set.
    if unsafe { jsapi::JS_IsExceptionPending(cx.raw_cx()) } {
        return false;
    }
    let name = error
        .downcast_ref::<super::host::DomError>()
        .map(|error| error.name);
    let message = error.to_string();
    unsafe {
        rooted!(&in(cx) let global = jsapi::CurrentGlobalOrNull(cx.raw_cx()));
        let mut slot = UndefinedValue();
        if !global.get().is_null() {
            glue::JS_GetReservedSlot(global.get(), KERNEL_SLOT, &mut slot);
        }
        rooted!(&in(cx) let kernel = slot);
        if !kernel.get().is_object() {
            let message = std::ffi::CString::new(message.replace('\0', " ")).unwrap_or_default();
            mozjs::error::throw_type_error(cx, &message);
            return false;
        }
        rooted!(&in(cx) let mut name_value = NullValue());
        if let Some(name) = name {
            let string = new_string(cx, name);
            if string.is_null() {
                return false;
            }
            name_value.set(StringValue(&*string));
        }
        let string = new_string(cx, &message);
        if string.is_null() {
            return false;
        }
        rooted!(&in(cx) let message_value = StringValue(&*string));
        rooted!(&in(cx) let argv = ValueArray::new([name_value.get(), message_value.get(), BooleanValue(pending)]));
        rooted!(&in(cx) let mut exception = UndefinedValue());
        rooted!(&in(cx) let this = UndefinedValue());
        if !Call(
            cx,
            this.handle(),
            kernel.handle(),
            &HandleValueArray::from(&argv),
            exception.handle_mut(),
        ) {
            return false;
        }
        JS_SetPendingException(cx, exception.handle(), ExceptionStackBehavior::Capture);
        false
    }
}

/// Fast path for read-only node-scoped natives that return a primitive `Value`
/// (Int32, Bool, Null): avoids `try_borrow_mut`, `live_len`, and `Ret` boxing.
pub(super) unsafe fn run_node_read(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
    op: impl FnOnce(&mut Agent, &Document, NodeId) -> anyhow::Result<Value>,
) -> bool {
    let t0 = native_profile_on().then(std::time::Instant::now);
    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let args = CallArgs::from_vp(vp, argc);
        let outcome = with_agent(|agent| {
            let value = args.get(0).get();
            anyhow::ensure!(value.is_int32(), "expected node argument");
            let handle = u32::try_from(value.to_int32())
                .map_err(|_| anyhow::anyhow!("invalid node handle"))?;
            let node = agent.node(handle)?;
            let doc_idx = agent.doc_index(node)?;
            let shared = Rc::clone(&agent.entry(doc_idx)?.document);
            let document = shared
                .try_borrow()
                .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
            op(agent, &document, node)
        });
        match outcome {
            Ok(val) => {
                args.rval().set(val);
                true
            }
            Err(error) => {
                let mut cx = JSContext::from_ptr(raw);
                throw(&mut cx, &error, false)
            }
        }
    }))
    .unwrap_or_else(crate::script::host::native_panicked);
    if let Some(t0) = t0 {
        record_native("run_node_read", t0.elapsed().as_nanos() as u64);
    }
    ok
}

/// Runs one native operation: borrow the host and document, convert the
/// result, release every borrow, store the return value and, for mutating
/// operations, run the shared post-mutation bookkeeping (observer flush,
/// inserted scripts, a deferred insertion) exactly as the JSON path does.
unsafe fn run<R: IntoRet>(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
    mutating: bool,
    scope: Scope,
    mut op: impl FnMut(&mut Ctx<'_>) -> anyhow::Result<R>,
) -> bool {
    // Catch Rust panics inside the callback; unwinding across C is forbidden.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        loop {
            let outcome = with_agent(|agent| {
                let (doc, first) = match scope {
                    Scope::Realm => (super::host::current_realm(raw.as_ptr()), None),
                    Scope::Node => {
                        let value = args.get(0).get();
                        anyhow::ensure!(value.is_int32(), "expected node argument");
                        let handle = u32::try_from(value.to_int32())
                            .map_err(|_| anyhow::anyhow!("invalid node handle"))?;
                        let node = agent.node(handle)?;
                        (agent.doc_index(node)?, Some(node))
                    }
                };
                let shared = Rc::clone(&agent.entry(doc)?.document);
                let result = {
                    let mut document = shared
                        .try_borrow_mut()
                        .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
                    if mutating {
                        anyhow::ensure!(
                            document.live_len() <= agent.limits.max_nodes,
                            "DOM node budget exceeded"
                        );
                    }
                    let mut ctx = Ctx {
                        cx: &cx,
                        args: &args,
                        agent: &mut *agent,
                        document: &mut document,
                        realm: doc,
                        first,
                    };
                    op(&mut ctx).map(|value| value.into_ret(ctx.agent))
                };
                Ok(if mutating {
                    let settled = agent.settle();
                    (settled.check(result), Some(settled))
                } else {
                    (result, None)
                })
            });
            let (result, settled) = match outcome {
                Ok(outcome) => outcome,
                Err(error) => return throw(&mut cx, &error, false),
            };
            let value = match result {
                Ok(value) => value,
                Err(error) => {
                    let pending = settled.as_ref().is_some_and(|settled| settled.pending);
                    return throw(&mut cx, &error, pending);
                }
            };
            if !value.store(&mut cx, args.rval()) {
                return false;
            }
            let Some(Settled {
                pending,
                scripts,
                rerun,
                frames,
                ..
            }) = settled
            else {
                return true;
            };
            // Return storage is rooted and every TLS/DOM borrow ended before JS.
            if !super::host::after_mutation(&mut cx, pending, scripts, frames) {
                return false;
            }
            set_mutation_pending(pending);
            if !rerun {
                return true;
            }
        }
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

pub(super) fn native_profile_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("AERO_NATIVE_PROFILE").is_some())
}

pub(super) fn record_native(name: &'static str, ns: u64) {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::time::Instant;
    thread_local! {
        static STATS: RefCell<(HashMap<&'static str, (u64, u64)>, Instant)> =
            RefCell::new((HashMap::new(), Instant::now()));
    }
    STATS.with(|s| {
        let mut s = s.borrow_mut();
        let entry = s.0.entry(name).or_default();
        entry.0 += 1;
        entry.1 += ns;
        if s.1.elapsed().as_secs() >= 2 {
            let mut rows: Vec<_> = s.0.iter().map(|(&k, &(c, t))| (t, c, k)).collect();
            rows.sort_unstable_by(|a, b| b.0.cmp(&a.0));
            let total_ms: f64 = rows.iter().map(|(t, _, _)| *t as f64).sum::<f64>() / 1e6;
            let total_calls: u64 = rows.iter().map(|(_, c, _)| *c).sum();
            eprintln!("native-prof total={total_ms:.1}ms calls={total_calls}");
            for (t, c, k) in rows.into_iter().take(20) {
                eprintln!("  {:7.1}ms  {:7}  {}", t as f64 / 1e6, c, k);
            }
            s.1 = Instant::now();
        }
    });
}

/// Declares a JSNative over `run`. `mutating` natives get the post-mutation
/// path; the scope defaults to the first argument's node.
macro_rules! native {
    ($name:ident, $mutating:expr, |$ctx:ident| $body:expr) => {
        pub(super) unsafe extern "C" fn $name(
            raw: *mut mozjs::context::RawJSContext,
            argc: u32,
            vp: *mut mozjs::jsapi::Value,
        ) -> bool {
            let t0 = super::native_profile_on().then(std::time::Instant::now);
            let ok =
                unsafe { super::run(raw, argc, vp, $mutating, super::Scope::Node, |$ctx| $body) };
            if let Some(t0) = t0 {
                super::record_native(stringify!($name), t0.elapsed().as_nanos() as u64);
            }
            ok
        }
    };
    ($name:ident, $mutating:expr, realm, |$ctx:ident| $body:expr) => {
        pub(super) unsafe extern "C" fn $name(
            raw: *mut mozjs::context::RawJSContext,
            argc: u32,
            vp: *mut mozjs::jsapi::Value,
        ) -> bool {
            let t0 = super::native_profile_on().then(std::time::Instant::now);
            let ok =
                unsafe { super::run(raw, argc, vp, $mutating, super::Scope::Realm, |$ctx| $body) };
            if let Some(t0) = t0 {
                super::record_native(stringify!($name), t0.elapsed().as_nanos() as u64);
            }
            ok
        }
    };
}
use native;

/// `realm()`: the calling realm's index.
unsafe extern "C" fn realm(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        args.rval()
            .set(Int32Value(super::host::current_realm(raw) as i32));
        true
    }
}
/// The class of `document.all`: an object that is falsy, has typeof
/// "undefined" and loosely equals null and undefined ([[IsHTMLDDA]]).
static HTML_DDA: jsapi::JSClass = jsapi::JSClass {
    name: c"HTMLAllCollection".as_ptr(),
    flags: jsapi::JSCLASS_EMULATES_UNDEFINED,
    cOps: std::ptr::null(),
    spec: std::ptr::null(),
    ext: std::ptr::null(),
    oOps: std::ptr::null(),
};
/// `htmlDDA()`: a new [[IsHTMLDDA]] object; script gives it its prototype.
unsafe extern "C" fn html_dda(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let object = jsapi::JS_NewObject(raw, &HTML_DDA);
        if object.is_null() {
            return false;
        }
        args.rval().set(ObjectValue(object));
        true
    }
}
/// `takeReactions()`: the custom element reactions recorded in every realm
/// document, flat: `kind, handle` (0 created, 1 connected, 2 disconnected)
/// or `3, handle, local, namespace, old, value` for an attribute change.
unsafe extern "C" fn take_reactions(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        match with_agent(|agent| agent.take_reaction_items()) {
            Ok(items) => Ret::Items(items).store(&mut cx, args.rval()),
            Err(error) => throw(&mut cx, &error, false),
        }
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// `objectRealm(value)`: the realm index of an object's global (a
/// function's associated realm), or -1 for a primitive. Every realm of the
/// agent shares one compartment, so the object is never a cross-compartment
/// wrapper.
unsafe extern "C" fn object_realm(_raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let value = args.get(0).get();
        let mut index = -1;
        if value.is_object() {
            let realm = jsapi::JS::GetObjectRealmOrNull(value.to_object());
            let global = if realm.is_null() {
                std::ptr::null_mut()
            } else {
                jsapi::JS::GetRealmGlobalOrNull(realm)
            };
            if !global.is_null() {
                let mut slot = UndefinedValue();
                glue::JS_GetReservedSlot(global, super::realm::REALM_SLOT, &mut slot);
                if slot.is_int32() {
                    index = slot.to_int32();
                }
            }
        }
        args.rval().set(Int32Value(index));
        true
    }
}
/// `gc()` (test hook, ScriptLimits::test_hooks): a full collection, so tests
/// can check that discarded realms are not kept alive.
unsafe extern "C" fn gc(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        if super::host::limits().test_hooks() {
            // The first collection may only finish an incremental one in
            // progress, which keeps everything allocated during its marking.
            // The second is a shrinking one: it also discards JIT code, whose
            // inline caches can hold shapes (and so the prototypes and global)
            // of a realm nothing else reaches.
            jsapi::JS_GC(raw, jsapi::GCReason::API);
            jsapi::JS::PrepareForFullGC(raw);
            jsapi::JS::NonIncrementalGC(raw, jsapi::JS::GCOptions::Shrink, jsapi::GCReason::API);
        }
        args.rval().set(UndefinedValue());
        true
    }
}
/// `testPanic()` (test hook): a Rust panic inside a native.
unsafe extern "C" fn test_panic(_raw: *mut RawJSContext, _argc: u32, _vp: *mut Value) -> bool {
    std::panic::catch_unwind(|| {
        if super::host::limits().test_hooks() {
            panic!("test panic in a native");
        }
        true
    })
    .unwrap_or_else(crate::script::host::native_panicked)
}
thread_local! {
    /// A realm was discarded since the last wrapper sweep collection.
    static REALM_DISCARDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Notes that a realm was discarded: the next sweep collection also drops
/// JIT code, whose inline caches hold shapes (and through them the
/// prototypes and global) of the realms whose code ran.
pub(crate) fn realm_discarded() {
    REALM_DISCARDED.with(|flag| flag.set(true));
}
/// `sweepCollect()`: a full, non-incremental collection for the wrapper
/// sweep (kernel.js). WeakRef targets kept for the current job are released
/// first: the sweep runs between tasks, after the microtask checkpoint.
/// After a realm was discarded the collection is a shrinking one: a normal
/// one keeps JIT code, and with it every removed frame's realm whose code
/// was compiled (in a Speedometer run, most suites' whole documents).
unsafe extern "C" fn sweep_collect(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        jsapi::ClearKeptObjects(raw);
        // An incremental collection in progress keeps what was allocated
        // during its marking (the sweep's groups); finish it first. (A full
        // collection here would mark the whole heap twice.)
        if jsapi::JS::IsIncrementalGCInProgress(raw) {
            jsapi::JS::FinishIncrementalGC(raw, jsapi::GCReason::API);
        }
        let options = if REALM_DISCARDED.with(|flag| flag.replace(false)) {
            jsapi::JS::GCOptions::Shrink
        } else {
            jsapi::JS::GCOptions::Normal
        };
        jsapi::JS::PrepareForFullGC(raw);
        jsapi::JS::NonIncrementalGC(raw, options, jsapi::GCReason::API);
        args.rval().set(UndefinedValue());
        true
    }
}
/// `hardwareConcurrency()`: the logical processors available to the process.
unsafe extern "C" fn hardware_concurrency(
    _raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let count = std::thread::available_parallelism().map_or(1, |count| count.get());
        args.rval()
            .set(Int32Value(i32::try_from(count).unwrap_or(i32::MAX)));
        true
    }
}
/// `jsHeapBytes()`: the bytes the JS heap holds (`performance.memory`).
unsafe extern "C" fn js_heap_bytes(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let bytes = jsapi::JS_GetGCParameter(raw, jsapi::JSGCParamKey::JSGC_BYTES);
        args.rval().set(DoubleValue(f64::from(bytes)));
        true
    }
}
/// `init(kernel)`: stores the realm kernel used on error paths.
unsafe extern "C" fn init(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let kernel = args.get(0).get();
        let global = jsapi::CurrentGlobalOrNull(raw);
        if !kernel.is_object() || global.is_null() {
            let Some(raw) = NonNull::new(raw) else {
                return false;
            };
            let mut cx = JSContext::from_ptr(raw);
            mozjs::error::throw_type_error(&mut cx, c"expected a kernel function");
            return false;
        }
        jsapi::JS_SetReservedSlot(global, KERNEL_SLOT, &kernel);
        args.rval().set(UndefinedValue());
        true
    }
}

const TABLE: &[(&std::ffi::CStr, JSNative, u32)] = &[
    (c"init", Some(init), 1),
    // Realms of the agent (script/realm.rs).
    (c"realm", Some(realm), 0),
    (c"htmlDDA", Some(html_dda), 0),
    (c"takeReactions", Some(take_reactions), 0),
    (c"parentRealm", Some(agent::parent_realm), 0),
    (c"frameRealm", Some(agent::frame_realm), 1),
    (c"frameElement", Some(agent::frame_element), 0),
    (c"frameList", Some(agent::frame_list), 0),
    (c"takeAdopted", Some(agent::take_adopted), 0),
    (c"takeDiscarded", Some(agent::take_discarded), 0),
    (c"workerClosed", Some(agent::worker_closed), 0),
    (c"sweepGroups", Some(agent::sweep_groups), 0),
    (c"releaseHandle", Some(agent::release_handle), 1),
    (c"releaseHandles", Some(agent::release_handles), 1),
    (c"sweepCollect", Some(sweep_collect), 0),
    (c"frameLoadQueued", Some(agent::frame_load_queued), 1),
    (c"createRealm", Some(super::realm::create_realm), 1),
    (
        c"createWorkerRealm",
        Some(super::realm::create_worker_realm),
        1,
    ),
    (c"isWorker", Some(agent::is_worker), 0),
    (c"matchMedia", Some(agent::match_media), 1),
    (c"objectRealm", Some(object_realm), 1),
    (c"hardwareConcurrency", Some(hardware_concurrency), 0),
    (c"jsHeapBytes", Some(js_heap_bytes), 0),
    (c"gc", Some(gc), 0),
    (c"testPanic", Some(test_panic), 0),
    (c"nodeKind", Some(node::node_kind), 1),
    (c"kind", Some(node::kind), 1),
    (c"parent", Some(node::parent), 1),
    (c"eventPath", Some(node::event_path), 3),
    (c"first", Some(node::first), 1),
    (c"last", Some(node::last), 1),
    (c"next", Some(node::next), 1),
    (c"previous", Some(node::previous), 1),
    (c"firstElement", Some(node::first_element), 1),
    (c"lastElement", Some(node::last_element), 1),
    (c"nextElement", Some(node::next_element), 1),
    (c"previousElement", Some(node::previous_element), 1),
    (c"childElementCount", Some(node::child_element_count), 1),
    (c"hasChildNodes", Some(node::has_child_nodes), 1),
    (c"version", Some(node::version), 1),
    (c"childNodes", Some(node::child_nodes), 1),
    (c"replaceChildren", Some(node::replace_children), 2),
    (c"children", Some(node::children), 1),
    (c"ownerDocument", Some(node::owner_document), 1),
    (c"isConnected", Some(node::is_connected), 1),
    (c"contains", Some(node::contains), 2),
    (c"text", Some(node::text), 1),
    (c"setText", Some(node::set_text), 2),
    (c"setInnerHTML", Some(element::set_inner_html), 2),
    (c"shadowRoot", Some(element::shadow_root), 1),
    (c"treeRoot", Some(element::tree_root), 2),
    (c"rootId", Some(element::root_id), 2),
    (c"offsetParent", Some(element::offset_parent), 1),
    (c"scrollMetrics", Some(element::scroll_metrics), 1),
    (c"scrollOffset", Some(element::scroll_offset), 1),
    (c"imageState", Some(element::image_state), 1),
    (c"detachedImages", Some(element::detached_images), 1),
    (
        c"forgetDetachedImage",
        Some(element::forget_detached_image),
        1,
    ),
    (c"hasImages", Some(element::has_images), 1),
    (c"hasMedia", Some(element::has_media), 1),
    (c"setScrollOffset", Some(element::set_scroll_offset), 4),
    (c"clientRects", Some(element::client_rects), 1),
    (c"elementFromPoint", Some(element::element_from_point), 3),
    (c"computedResolved", Some(element::computed_resolved), 3),
    (c"defineCustom", Some(element::define_custom), 2),
    (c"cloneNode", Some(node::clone_node), 2),
    (c"offsetMetric", Some(element::offset_metric), 2),
    (c"templateContent", Some(element::template_content), 1),
    (c"shadowInfo", Some(element::shadow_info), 1),
    (c"attachShadow", Some(element::attach_shadow), 4),
    (c"customCandidates", Some(element::custom_candidates), 2),
    (c"setAdoptedSheets", Some(element::set_adopted_sheets), 1),
    (c"insert", Some(node::insert), 3),
    (c"replace", Some(node::replace), 3),
    (c"remove", Some(node::remove), 2),
    (c"getAttribute", Some(element::get_attribute), 2),
    (c"hasAttribute", Some(element::has_attribute), 2),
    (c"setAttribute", Some(element::set_attribute), 3),
    (c"removeAttribute", Some(element::remove_attribute), 2),
    (c"handlerAttributes", Some(element::handler_attributes), 1),
    (c"attributeNames", Some(element::attribute_names), 1),
    (c"attributes", Some(element::attributes), 1),
    (c"getAttributeNS", Some(element::get_attribute_ns), 3),
    (c"setAttributeNS", Some(element::set_attribute_ns), 5),
    (c"removeAttributeNS", Some(element::remove_attribute_ns), 3),
    (c"comparePosition", Some(node::compare_position), 2),
    (c"traverse", Some(node::traverse), 4),
    (c"errorInit", Some(super::host::error_init), 1),
    (c"cssGet", Some(element::css_get), 2),
    (c"cssSet", Some(element::css_set), 4),
    (c"createElement", Some(document::create_element), 2),
    (c"createElementNS", Some(document::create_element_ns), 4),
    (c"createText", Some(document::create_text), 2),
    (c"createComment", Some(document::create_comment), 2),
    (c"createFragment", Some(document::create_fragment), 1),
    (c"getElementById", Some(document::get_element_by_id), 2),
    (c"documentElement", Some(document::document_element), 1),
    (c"body", Some(document::body), 1),
    (c"head", Some(document::head), 1),
    (c"adoptNode", Some(document::adopt_node), 2),
    (c"importNode", Some(document::import_node), 3),
    (c"parseDocument", Some(document::parse_document), 2),
    (c"createDocument", Some(document::create_document), 2),
    (c"query", Some(query::query), 2),
    (c"queryAll", Some(query::query_all), 2),
    (c"matches", Some(query::matches), 2),
    (c"closest", Some(query::closest), 2),
    (c"collection", Some(query::collection), 3),
    // Event loop (script/event_loop.rs): ids only, callbacks stay in the realm.
    (c"loopInit", Some(super::event_loop::init), 1),
    (c"inputInit", Some(super::input_init), 1),
    (c"timerSet", Some(super::event_loop::timer_set), 2),
    (c"timerClear", Some(super::event_loop::timer_clear), 1),
    (c"frameRequest", Some(super::event_loop::frame_request), 0),
    (c"frameCancel", Some(super::event_loop::frame_cancel), 1),
    (c"idleRequest", Some(super::event_loop::idle_request), 1),
    (c"idleCancel", Some(super::event_loop::idle_cancel), 1),
    (c"postTask", Some(super::event_loop::post_task), 1),
    (c"now", Some(super::event_loop::now_native), 0),
    (c"clone", Some(super::event_loop::structured_clone), 1),
    (c"origin", Some(super::event_loop::origin), 1),
    (c"withIncumbent", Some(super::event_loop::with_incumbent), 3),
    // Rendering-step layout observers (script/layout_observers.js).
    (c"renderAdd", Some(super::event_loop::render_add), 0),
    (c"renderRemove", Some(super::event_loop::render_remove), 1),
    (c"renderForce", Some(super::event_loop::render_force), 0),
    (c"renderDone", Some(super::event_loop::render_done), 0),
    (c"layoutBoxes", Some(observers::layout_boxes), 1),
    (c"layoutIntersect", Some(observers::layout_intersect), 2),
    // URL, Location, History and Document state (script/bindings/url.rs).
    (c"urlParse", Some(url::url_parse), 2),
    (c"urlSet", Some(url::url_set), 3),
    (c"queryParse", Some(url::query_parse), 1),
    (c"documentUrl", Some(url::document_url), 0),
    (c"setDocumentUrl", Some(url::set_document_url), 1),
    (c"baseUrl", Some(url::base_url), 0),
    (c"nodeBaseUrl", Some(url::node_base_url), 2),
    (c"quirks", Some(url::quirks), 1),
    (c"randomBytes", Some(url::random_bytes), 1),
    (c"btoa", Some(url::btoa), 1),
    (c"atob", Some(url::atob), 1),
    // fetch() (script/bindings/fetch.rs).
    (c"fetchStart", Some(fetch::fetch_start), 1),
    (c"fetchBlocking", Some(fetch::fetch_blocking), 1),
    (c"modalDialog", Some(fetch::modal_dialog), 4),
    (c"socketRequest", Some(fetch::socket_request), 1),
    (c"fetchCancel", Some(fetch::fetch_cancel), 1),
    (c"documentCookies", Some(fetch::document_cookies), 0),
    (c"cookieStore", Some(fetch::cookie_store), 1),
    (c"documentStorage", Some(fetch::document_storage), 1),
    (c"storageWrite", Some(fetch::storage_write), 3),
    (c"fetchTake", Some(fetch::fetch_take), 1),
    // Media elements and Media Source Extensions (script/bindings/media.rs).
    (c"mediaCanPlay", Some(media::media_can_play), 2),
    (c"mediaPlayerUrl", Some(media::media_player_url), 2),
    (c"mediaPlayerSource", Some(media::media_player_source), 2),
    (c"mediaPlayerFree", Some(media::media_player_free), 1),
    (c"mediaPlayerPlay", Some(media::media_player_play), 2),
    (c"mediaPlayerSeek", Some(media::media_player_seek), 2),
    (c"mediaPlayerVolume", Some(media::media_player_volume), 3),
    (c"mediaPlayerRate", Some(media::media_player_rate), 2),
    (c"mediaPlayerState", Some(media::media_player_state), 1),
    (c"mediaResized", Some(media::media_resized), 1),
    (c"mediaSourceNew", Some(media::media_source_new), 1),
    (c"mediaSourceAppend", Some(media::media_source_append), 2),
    (c"mediaSourceEvict", Some(media::media_source_evict), 3),
    (
        c"mediaSourceBuffered",
        Some(media::media_source_buffered),
        2,
    ),
    (c"mediaSourceRemove", Some(media::media_source_remove), 3),
    (c"mediaSourceAbort", Some(media::media_source_abort), 1),
    (c"mediaSourceSet", Some(media::media_source_set), 3),
    (c"mediaSourceOffset", Some(media::media_source_offset), 1),
    (c"mediaSourceEnded", Some(media::media_source_ended), 2),
    (c"mediaSourceFree", Some(media::media_source_free), 1),
    // Form controls and focus (script/bindings/forms.rs).
    (c"inputType", Some(forms::input_type), 1),
    (c"controlValue", Some(forms::control_value), 1),
    (c"setControlValue", Some(forms::set_control_value), 2),
    (c"checked", Some(forms::checked), 1),
    (c"setChecked", Some(forms::set_checked), 2),
    (c"selected", Some(forms::selected), 1),
    (c"setSelected", Some(forms::set_selected), 2),
    (c"selectedIndex", Some(forms::selected_index), 1),
    (c"setSelectedIndex", Some(forms::set_selected_index), 2),
    (c"options", Some(forms::options), 1),
    (c"optionSelect", Some(forms::option_select), 1),
    (c"radioGroup", Some(forms::radio_group), 1),
    (c"formOwner", Some(forms::form_owner), 1),
    (c"formElements", Some(forms::form_elements), 1),
    (c"formListedElements", Some(forms::form_listed_elements), 1),
    (c"resetForm", Some(forms::reset_form), 1),
    (c"selection", Some(forms::selection), 1),
    (c"setSelection", Some(forms::set_selection), 4),
    (c"focused", Some(forms::focused), 1),
    (c"setFocus", Some(forms::set_focus), 2),
    (c"setFocusVisible", Some(forms::set_focus_visible), 2),
    (c"setModal", Some(forms::set_modal), 2),
    (c"modal", Some(forms::modal), 1),
    (c"setPointerState", Some(forms::set_pointer_state), 3),
    // Canvas 2D contexts, Path2D, gradients and patterns (script/bindings/canvas.rs).
    // WebGL contexts (script/bindings/canvas/webgl.rs).
    (c"webglOps", Some(canvas::webgl::webgl_ops), 0),
    (c"webglCreate", Some(canvas::webgl::webgl_create), 8),
    (c"webglCall", Some(canvas::webgl::webgl_call), 2),
    (c"webglResize", Some(canvas::webgl::webgl_resize), 3),
    (c"webglSize", Some(canvas::webgl::webgl_size), 1),
    (c"webglGen", Some(canvas::webgl::webgl_gen), 2),
    (c"webglDelete", Some(canvas::webgl::webgl_delete), 3),
    (
        c"webglShaderSource",
        Some(canvas::webgl::webgl_shader_source),
        3,
    ),
    (c"webglInfoLog", Some(canvas::webgl::webgl_info_log), 3),
    (c"webglLocation", Some(canvas::webgl::webgl_location), 4),
    (
        c"webglBindAttribLocation",
        Some(canvas::webgl::webgl_bind_attrib_location),
        4,
    ),
    (
        c"webglActiveInfo",
        Some(canvas::webgl::webgl_active_info),
        4,
    ),
    (c"webglGet", Some(canvas::webgl::webgl_get), 6),
    (c"webglString", Some(canvas::webgl::webgl_string), 3),
    (
        c"webglBufferData",
        Some(canvas::webgl::webgl_buffer_data),
        4,
    ),
    (
        c"webglBufferSubData",
        Some(canvas::webgl::webgl_buffer_sub_data),
        4,
    ),
    (c"webglTexImage", Some(canvas::webgl::webgl_tex_image), 3),
    (
        c"webglTexImageSource",
        Some(canvas::webgl::webgl_tex_image_source),
        11,
    ),
    (c"webglUniform", Some(canvas::webgl::webgl_uniform), 5),
    (
        c"webglReadPixels",
        Some(canvas::webgl::webgl_read_pixels),
        8,
    ),
    (
        c"webglDrawBuffers",
        Some(canvas::webgl::webgl_draw_buffers),
        2,
    ),
    (
        c"webglClearBuffer",
        Some(canvas::webgl::webgl_clear_buffer),
        5,
    ),
    (
        c"webglPixelStore",
        Some(canvas::webgl::webgl_pixel_store),
        3,
    ),
    (c"canvasNew", Some(canvas::canvas_new), 3),
    (c"canvasReset", Some(canvas::canvas_reset), 3),
    (c"canvasSave", Some(canvas::canvas_save), 1),
    (c"canvasRestore", Some(canvas::canvas_restore), 1),
    (c"canvasSetTransform", Some(canvas::canvas_set_transform), 7),
    (c"canvasSetNumber", Some(canvas::canvas_set_number), 3),
    (c"canvasSetDash", Some(canvas::canvas_set_dash), 1),
    (c"canvasSetFont", Some(canvas::canvas_set_font), 2),
    (c"canvasSetComposite", Some(canvas::canvas_set_composite), 2),
    (c"canvasParseColor", Some(canvas::canvas_parse_color), 1),
    (c"canvasSetStyle", Some(canvas::canvas_set_style), 3),
    (c"canvasBeginPath", Some(canvas::canvas_begin_path), 1),
    (c"canvasMoveTo", Some(canvas::canvas_move_to), 3),
    (c"canvasLineTo", Some(canvas::canvas_line_to), 3),
    (c"canvasQuadTo", Some(canvas::canvas_quad_to), 5),
    (c"canvasCubicTo", Some(canvas::canvas_cubic_to), 7),
    (c"canvasEllipse", Some(canvas::canvas_ellipse), 9),
    (c"canvasArcTo", Some(canvas::canvas_arc_to), 6),
    (c"canvasRect", Some(canvas::canvas_rect), 5),
    (c"canvasRoundRect", Some(canvas::canvas_round_rect), 13),
    (c"canvasClosePath", Some(canvas::canvas_close_path), 1),
    (c"canvasPath2D", Some(canvas::canvas_path2d), 1),
    (c"canvasAddPath", Some(canvas::canvas_add_path), 8),
    (c"canvasFill", Some(canvas::canvas_fill), 3),
    (c"canvasStroke", Some(canvas::canvas_stroke), 2),
    (c"canvasClip", Some(canvas::canvas_clip), 3),
    (c"canvasRectOp", Some(canvas::canvas_rect_op), 6),
    (c"canvasText", Some(canvas::canvas_text), 6),
    (c"canvasMeasure", Some(canvas::canvas_measure), 2),
    (c"canvasHit", Some(canvas::canvas_hit), 6),
    (c"canvasImageSize", Some(canvas::canvas_image_size), 1),
    (c"canvasDrawImage", Some(canvas::canvas_draw_image), 10),
    (c"canvasPattern", Some(canvas::canvas_pattern), 2),
    (
        c"canvasPatternTransform",
        Some(canvas::canvas_pattern_transform),
        7,
    ),
    (c"canvasGradient", Some(canvas::canvas_gradient), 7),
    (c"canvasAddStop", Some(canvas::canvas_add_stop), 3),
    (
        c"canvasGetImageData",
        Some(canvas::canvas_get_image_data),
        6,
    ),
    (
        c"canvasPutImageData",
        Some(canvas::canvas_put_image_data),
        10,
    ),
    (c"canvasEncode", Some(canvas::canvas_encode), 3),
];

/// Defines `__aeroNative` (the table plus the shared `flags` Int32Array).
pub(super) fn install(cx: &mut JSContext, global: HandleObject) -> bool {
    unsafe {
        rooted!(&in(cx) let table = JS_NewPlainObject(cx));
        if table.get().is_null() {
            return false;
        }
        for (name, call, nargs) in TABLE {
            if JS_DefineFunction(cx, table.handle(), name.as_ptr(), *call, *nargs, 0).is_null() {
                return false;
            }
        }
        let contents = FLAGS.with(|flags| flags.0.as_ptr() as *mut std::ffi::c_void);
        set_mutation_pending(false);
        // The storage is 'static and never freed, so the user-owned buffer
        // stays valid for the whole VM lifetime without detaching it.
        rooted!(&in(cx) let buffer = NewArrayBufferWithUserOwnedContents(cx, 16, contents));
        if buffer.get().is_null() {
            return false;
        }
        rooted!(&in(cx) let flags: *mut JSObject = JS_NewInt32ArrayWithBuffer(cx, buffer.handle(), 0, 4));
        if flags.get().is_null() {
            return false;
        }
        rooted!(&in(cx) let flags_value = ObjectValue(flags.get()));
        rooted!(&in(cx) let table_value = ObjectValue(table.get()));
        JS_DefineProperty(
            cx,
            table.handle(),
            c"flags".as_ptr(),
            flags_value.handle(),
            0,
        ) && JS_DefineProperty(
            cx,
            global,
            c"__aeroNative".as_ptr(),
            table_value.handle(),
            0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_surrogates_round_trip_through_dom_strings() {
        let units = [0x61, 0xD800, 0x62, 0xDFFF, 0xD83D, 0xDE00, 0xDC00];
        let text = decode_utf16(&units);
        assert_eq!(text.chars().count(), 9);
        assert_eq!(encode_utf16(&text), units);
        // Real private-use and noncharacter text (e.g. from the parser) is kept.
        for text in [
            "a\u{10FFFD}b",
            "\u{10F800}",
            "\u{FDD0}",
            "\u{FDD0}x\u{10F800}",
        ] {
            assert_eq!(encode_utf16(text), text.encode_utf16().collect::<Vec<_>>());
            assert_eq!(decode_utf16(&encode_utf16(text)), text);
        }
        assert_eq!(
            encode_utf16("plain é"),
            "plain é".encode_utf16().collect::<Vec<_>>()
        );
    }
}
