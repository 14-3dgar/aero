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
use mozjs::rust::CompileOptionsWrapper;
use mozjs::rust::wrappers2::{CompileGlobalScriptToStencil, InstantiateGlobalStencil};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::NonNull;

/// Sources shorter than this compile directly (event handler strings, small
/// inline scripts): hashing and bookkeeping would cost about as much.
const MIN_SOURCE_BYTES: usize = 2048;
/// Bound on the total size of the sources whose stencils are kept.
const MAX_SOURCE_BYTES: usize = 64 << 20;

#[derive(PartialEq, Eq, Hash)]
struct Key {
    digest: [u8; 32],
    name: String,
    line: u32,
    muted: bool,
    eager: bool,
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

/// Speculatively compiles `code` for `url` (line 1, classic script) into the
/// stencil cache without instantiating or executing it. Used by an idle
/// prespawned renderer while the page's HTML is still streaming in.
pub(super) fn precompile(cx: &mut JSContext, url: &str, code: &str) {
    if code.len() < MIN_SOURCE_BYTES {
        return;
    }
    let Ok(name) = std::ffi::CString::new(url.replace('\0', "%00")) else {
        return;
    };
    let options = CompileOptionsWrapper::new(cx, name, 1);
    let digest = digest(code);
    let key = Key {
        digest,
        name: url.to_owned(),
        line: 1,
        muted: false,
        eager: false,
    };
    let already = CACHE.with(|cache| cache.borrow().entries.contains_key(&key));
    if already {
        return;
    }
    let mut source = mozjs::rust::transform_str_to_source_text(code);
    let compiled = unsafe { CompileGlobalScriptToStencil(cx, options.ptr, &mut source) };
    let Some(stencil) = NonNull::new(compiled.mRawPtr) else {
        unsafe { jsapi::JS_ClearPendingException(cx.raw_cx()) };
        return;
    };
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.clock += 1;
        let used = cache.clock;
        cache.bytes += code.len();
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
}

/// Drops every cached stencil; the script engine calls it before
/// SpiderMonkey shuts down.
pub(super) fn clear() {
    CACHE.with(|cache| *cache.borrow_mut() = Cache::default());
}
