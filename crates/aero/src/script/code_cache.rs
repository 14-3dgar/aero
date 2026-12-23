//! In-memory cache of compiled classic scripts. A script compiles once to a
//! SpiderMonkey stencil (realm-independent compiled code); running the same
//! source again, in any realm of the agent, instantiates the stencil instead
//! of parsing and compiling it again. Every realm's bootstrap (realm.js) and
//! pages that reload the same scripts (frames, navigations within a session)
//! hit it. Browsers keep compiled code the same way (Chrome's compilation
//! cache, Firefox's in-memory stencil cache).
//!
//! Entries are keyed by the SHA-256 of the source with the options that
//! change the compiled code (name, line, muted errors, eager delazification);
//! small sources are not cached. The least recently used entries go once the
//! cached sources exceed [`MAX_SOURCE_BYTES`].
use mozjs::context::JSContext;
use mozjs::jsapi::{self, JSScript};
use mozjs::rooted;
use mozjs::rust::wrappers2::{CompileGlobalScriptToStencil, InstantiateGlobalStencil};
use mozjs::rust::{CompileOptionsWrapper, JSEngineHandle, Runtime};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;

/// Sources shorter than this compile directly (event handler strings, small
/// inline scripts): hashing and bookkeeping would cost about as much.
const MIN_SOURCE_BYTES: usize = 2048;
/// Bound on the total size of the sources whose stencils are kept.
const MAX_SOURCE_BYTES: usize = 64 << 20;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    digest: [u8; 32],
    name: String,
    line: u32,
    muted: bool,
    eager: bool,
}

/// Thread-safe wrapper around a refcounted SpiderMonkey `JS::Stencil`.
/// SpiderMonkey stencils hold no GC or Runtime pointers and use atomic refcounts.
struct SendStencil(NonNull<jsapi::JS::Stencil>);

// SAFETY: `JS::Stencil` (`InitialStencilAndDelazifications`) is immutable once
// compiled and uses thread-safe atomic refcounting (`StencilAddRef`/`StencilRelease`).
unsafe impl Send for SendStencil {}

impl Drop for SendStencil {
    fn drop(&mut self) {
        // SAFETY: owns one reference to the stencil.
        unsafe { jsapi::JS::StencilRelease(self.0.as_ptr()) }
    }
}

#[derive(Default)]
struct SharedState {
    ready: HashMap<Key, (SendStencil, usize, u64)>,
    ready_bytes: usize,
    ready_clock: u64,
    in_flight: HashSet<Key>,
}

impl SharedState {
    fn insert_ready(&mut self, key: Key, stencil: SendStencil, bytes: usize) {
        self.ready_clock = self.ready_clock.wrapping_add(1);
        let clock = self.ready_clock;
        self.ready_bytes = self.ready_bytes.saturating_add(bytes);
        if let Some((_, old_bytes, _)) = self.ready.insert(key, (stencil, bytes, clock)) {
            self.ready_bytes = self.ready_bytes.saturating_sub(old_bytes);
        }
        while self.ready_bytes > MAX_SOURCE_BYTES || self.ready.len() > 256 {
            let Some(oldest) = self
                .ready
                .iter()
                .min_by_key(|(_, (_, _, seq))| *seq)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((_, old_bytes, _)) = self.ready.remove(&oldest) {
                self.ready_bytes = self.ready_bytes.saturating_sub(old_bytes);
            }
        }
    }

    fn take_ready(&mut self, key: &Key) -> Option<(SendStencil, usize)> {
        let (stencil, bytes, _) = self.ready.remove(key)?;
        self.ready_bytes = self.ready_bytes.saturating_sub(bytes);
        Some((stencil, bytes))
    }
}

struct SharedStencils {
    mu: Mutex<SharedState>,
    cv: Condvar,
}

struct Job {
    key: Key,
    url: String,
    code: String,
}

struct BackgroundPool {
    tx: Option<mpsc::Sender<Job>>,
    shared: Arc<SharedStencils>,
    workers: Vec<JoinHandle<()>>,
}

impl BackgroundPool {
    fn new(handle: JSEngineHandle) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let shared = Arc::new(SharedStencils {
            mu: Mutex::new(SharedState::default()),
            cv: Condvar::new(),
        });
        let mut workers = Vec::with_capacity(2);
        for i in 0..2 {
            let rx = Arc::clone(&rx);
            let shared = Arc::clone(&shared);
            let handle = handle.clone();
            if let Ok(worker) = std::thread::Builder::new()
                .name(format!("aero-stencil-{i}"))
                .spawn(move || {
                    let mut runtime = Runtime::new(handle);
                    let cx = runtime.cx();
                    let realm_options = mozjs::rust::RealmOptions::default();
                    rooted!(&in(cx) let global = unsafe {
                        mozjs::rust::wrappers2::JS_NewGlobalObject(
                            cx,
                            &mozjs::rust::SIMPLE_GLOBAL_CLASS,
                            std::ptr::null_mut(),
                            jsapi::OnNewGlobalHookOption::FireOnNewGlobalHook,
                            &*realm_options,
                        )
                    });
                    if global.get().is_null() {
                        return;
                    }
                    let mut realm = mozjs::realm::AutoRealm::new_from_handle(cx, global.handle());
                    let (_, cx) = realm.global_and_reborrow();
                    loop {
                        let job = {
                            let Ok(guard) = rx.lock() else { break };
                            guard.recv().ok()
                        };
                        let Some(job) = job else { break };
                        let compiled = std::ffi::CString::new(job.url.replace('\0', "%00"))
                            .ok()
                            .and_then(|name| {
                                let options = CompileOptionsWrapper::new(cx, name, 1);
                                let mut source =
                                    mozjs::rust::transform_str_to_source_text(&job.code);
                                let raw = unsafe {
                                    CompileGlobalScriptToStencil(cx, options.ptr, &mut source)
                                };
                                match NonNull::new(raw.mRawPtr) {
                                    Some(ptr) => Some(SendStencil(ptr)),
                                    None => {
                                        unsafe { jsapi::JS_ClearPendingException(cx.raw_cx()) };
                                        None
                                    }
                                }
                            });
                        if let Ok(mut state) = shared.mu.lock() {
                            state.in_flight.remove(&job.key);
                            if let Some(stencil) = compiled {
                                state.insert_ready(job.key, stencil, job.code.len());
                            }
                            shared.cv.notify_all();
                        }
                    }
                })
            {
                workers.push(worker);
            }
        }
        Self {
            tx: Some(tx),
            shared,
            workers,
        }
    }

    fn shutdown(&mut self) {
        self.tx.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        if let Ok(mut state) = self.shared.mu.lock() {
            state.ready.clear();
            state.in_flight.clear();
        }
    }
}

struct Entry {
    stencil: NonNull<jsapi::JS::Stencil>,
    bytes: usize,
    used: u64,
}

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: the entry owns one reference to the stencil.
        unsafe { jsapi::JS::StencilRelease(self.stencil.as_ptr()) }
    }
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
}

impl Cache {
    fn evict(&mut self) {
        while self.bytes > MAX_SOURCE_BYTES {
            let Some(oldest) =
                self.entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.used)
                    .map(|(key, _)| Key {
                        name: key.name.clone(),
                        ..*key
                    })
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.bytes -= entry.bytes;
            }
        }
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
    static POOL: RefCell<Option<BackgroundPool>> = const { RefCell::new(None) };
}

/// Discards unconsumed background-precompiled stencils between documents so
/// speculative scripts from a closed navigation do not accumulate in memory.
pub(super) fn clear_pending() {
    POOL.with(|pool| {
        if let Some(pool) = pool.borrow().as_ref()
            && let Ok(mut state) = pool.shared.mu.lock()
        {
            state.ready.clear();
            state.ready_bytes = 0;
        }
    });
}
/// Starts the per-thread off-thread stencil compiler workers.
pub(super) fn init_background(handle: JSEngineHandle) {
    POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.is_none() {
            *pool = Some(BackgroundPool::new(handle));
        }
    });
}

/// Enqueues a large classic script for off-thread compilation into a stencil.
/// Returns immediately without blocking the main thread.
pub(super) fn precompile_async(url: String, code: String) {
    if code.len() < 32 * 1024 || code.len() > MAX_SOURCE_BYTES / 2 {
        return;
    }
    let key = Key {
        digest: digest(&code),
        name: url.clone(),
        line: 1,
        muted: false,
        eager: false,
    };
    let already_cached = CACHE.with(|cache| cache.borrow().entries.contains_key(&key));
    if already_cached {
        return;
    }
    POOL.with(|pool| {
        let pool = pool.borrow();
        let Some(pool) = pool.as_ref() else { return };
        let Some(tx) = pool.tx.as_ref() else { return };
        let Ok(mut state) = pool.shared.mu.lock() else {
            return;
        };
        if state.ready.contains_key(&key) || !state.in_flight.insert(key.clone()) {
            return;
        }
        drop(state);
        if tx
            .send(Job {
                key: key.clone(),
                url,
                code,
            })
            .is_err()
            && let Ok(mut state) = pool.shared.mu.lock()
        {
            state.in_flight.remove(&key);
            pool.shared.cv.notify_all();
        }
    });
}

/// Compiles `code` with `options` in the current realm of `cx`, from the
/// cache when the same source compiled before. Null with an exception
/// pending when compilation fails.
pub(super) fn compile(
    cx: &mut JSContext,
    options: &CompileOptionsWrapper,
    code: &str,
) -> *mut JSScript {
    if code.len() < MIN_SOURCE_BYTES {
        let mut source = mozjs::rust::transform_str_to_source_text(code);
        return unsafe { mozjs::rust::wrappers2::Compile1(cx, options.ptr, &mut source) };
    }
    compile_digested(cx, options, code, digest(code))
}

/// The cache key digest of a source.
pub(super) fn digest(code: &str) -> [u8; 32] {
    Sha256::digest(code.as_bytes()).into()
}

/// [`compile`] for a source whose [`digest`] the caller already knows (a
/// source run many times, like the realm bootstrap).
pub(super) fn compile_digested(
    cx: &mut JSContext,
    options: &CompileOptionsWrapper,
    code: &str,
    digest: [u8; 32],
) -> *mut JSScript {
    // SAFETY: `options.ptr` is a live CompileOptions; the packed fields are
    // read by value.
    let (base, line) = unsafe { ((*options.ptr)._base, (*options.ptr).lineno) };
    let key = Key {
        digest,
        name: options.filename().to_owned(),
        line,
        muted: base.mutedErrors_,
        eager: base.eagerDelazificationStrategy_
            == jsapi::JS::DelazificationOption::ParseEverythingEagerly,
    };
    let cached = CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.clock += 1;
        let clock = cache.clock;
        cache.entries.get_mut(&key).map(|entry| {
            entry.used = clock;
            entry.stencil
        })
    });
    let cached = cached.or_else(|| {
        // Check if an off-thread background worker compiled (or is currently
        // compiling) this exact script.
        let taken = POOL.with(|pool| {
            let pool = pool.borrow();
            let pool = pool.as_ref()?;
            let mut state = pool.shared.mu.lock().ok()?;
            while state.in_flight.contains(&key) {
                state = pool.shared.cv.wait(state).ok()?;
            }
            state.take_ready(&key)
        });
        let (send_stencil, bytes) = taken?;
        let ptr = send_stencil.0;
        // Transfer ownership of the refcount from `SendStencil` to `Entry`.
        std::mem::forget(send_stencil);
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let used = cache.clock;
            cache.bytes += bytes;
            if let Some(old) = cache.entries.insert(
                key.clone(),
                Entry {
                    stencil: ptr,
                    bytes,
                    used,
                },
            ) {
                cache.bytes -= old.bytes;
            }
            cache.evict();
        });
        Some(ptr)
    });
    let stencil = match cached {
        Some(stencil) => stencil,
        None => {
            let mut source = mozjs::rust::transform_str_to_source_text(code);
            let compiled = unsafe { CompileGlobalScriptToStencil(cx, options.ptr, &mut source) };
            let Some(stencil) = NonNull::new(compiled.mRawPtr) else {
                return std::ptr::null_mut();
            };
            CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                let used = cache.clock;
                cache.bytes += code.len();
                // The cache keeps the reference the compilation returned.
                if let Some(old) = cache.entries.insert(
                    key,
                    Entry {
                        stencil,
                        bytes: code.len(),
                        used,
                    },
                ) {
                    cache.bytes -= old.bytes;
                }
                cache.evict();
            });
            stencil
        }
    };
    // The cache may drop its entry while the instantiated script runs (a
    // nested compilation evicts it): hold a reference for the instantiation.
    unsafe { jsapi::JS::StencilAddRef(stencil.as_ptr()) };
    let instantiate = jsapi::JS::InstantiateOptions {
        skipFilenameValidation: base.skipFilenameValidation_,
        hideScriptFromDebugger: base.hideScriptFromDebugger_,
        deferDebugMetadata: base.deferDebugMetadata_,
        eagerDelazificationStrategy_: base.eagerDelazificationStrategy_,
        eagerBaselineStrategy_: base.eagerBaselineStrategy_,
    };
    let script = unsafe {
        InstantiateGlobalStencil(cx, &instantiate, stencil.as_ptr(), std::ptr::null_mut())
    };
    unsafe { jsapi::JS::StencilRelease(stencil.as_ptr()) };
    script
}

/// Drops every cached stencil and joins background compiler threads; the script
/// engine calls it before SpiderMonkey shuts down.
pub(super) fn clear() {
    POOL.with(|pool| {
        if let Some(mut p) = pool.borrow_mut().take() {
            p.shutdown();
        }
    });
    CACHE.with(|cache| *cache.borrow_mut() = Cache::default());
}
