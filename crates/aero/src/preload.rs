//! The preload scanner (HTML §13.2.6.5 speculative HTML parsing): as soon as
//! a document's markup arrives, its render-blocking subresources (classic
//! and module scripts, style sheets, `<link rel=preload>` and
//! `modulepreload` targets), then its plain images, start downloading in
//! parallel, before the parser reaches them. Without it each parser-blocking script is only requested
//! once the one before it ran, so a head with four scripts costs four round
//! trips. The renderer's own request for a URL takes the speculative
//! response (waiting for it if it is still in flight).
use crate::page::PageFetch;
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
    states::RawKind,
};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    sync::{Arc, Condvar, Mutex},
};

/// At most this many speculative fetches per document.
const MAX_PRELOADS: usize = 32;
/// Parallel speculative fetches (a browser's connections per host).
const WORKERS: usize = 6;

/// The absolute network URLs of `html`'s subresources, without duplicates,
/// in the order a browser asks for them: style sheets and fonts, then
/// parser-blocking scripts, then other scripts, then images (document
/// order within each).
pub fn scan(html: &[u8], document_url: &str) -> Vec<String> {
    scan_classified(html, document_url)
        .into_iter()
        .map(|(_, url)| url)
        .collect()
}

/// Incremental preload scanner fed HTML chunks as they arrive over the network.
pub struct StreamingScanner {
    tokenizer: Tokenizer<Scanner>,
    seen: std::collections::HashSet<String>,
    emitted: usize,
}

impl StreamingScanner {
    pub fn new(document_url: &str) -> Option<Self> {
        let base = url::Url::parse(document_url).ok()?;
        let sink = Scanner {
            base: RefCell::new(base),
            base_set: RefCell::new(false),
            template_depth: RefCell::new(0),
            picture_depth: RefCell::new(0),
            found: RefCell::new(Vec::new()),
        };
        Some(Self {
            tokenizer: Tokenizer::new(sink, TokenizerOpts::default()),
            seen: std::collections::HashSet::new(),
            emitted: 0,
        })
    }

    /// Feeds one HTML chunk and returns any newly discovered `(is_script, url)`
    /// pairs in priority order, up to [`MAX_PRELOADS`] total per document.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<(bool, String)> {
        if self.emitted >= MAX_PRELOADS || chunk.is_empty() {
            return Vec::new();
        }
        let input = BufferQueue::default();
        input.push_back(String::from_utf8_lossy(chunk).as_ref().into());
        let _ = self.tokenizer.feed(&input);
        let mut found = self.tokenizer.sink.found.borrow_mut();
        if found.is_empty() {
            return Vec::new();
        }
        let mut batch = std::mem::take(&mut *found);
        drop(found);
        batch.sort_by_key(|(priority, _)| *priority);
        let mut out = Vec::new();
        for (priority, url) in batch {
            if self.emitted >= MAX_PRELOADS {
                break;
            }
            if self.seen.insert(url.clone()) {
                self.emitted += 1;
                out.push((
                    matches!(priority, Priority::BlockingScript | Priority::Script),
                    url,
                ));
            }
        }
        out
    }
}

/// Like [`scan`], returning `(is_script, url)` for each discovered subresource.
pub fn scan_classified(html: &[u8], document_url: &str) -> Vec<(bool, String)> {
    let Ok(base) = url::Url::parse(document_url) else {
        return Vec::new();
    };
    let sink = Scanner {
        base: RefCell::new(base),
        base_set: RefCell::new(false),
        template_depth: RefCell::new(0),
        picture_depth: RefCell::new(0),
        found: RefCell::new(Vec::new()),
    };
    let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
    let input = BufferQueue::default();
    input.push_back(String::from_utf8_lossy(html).as_ref().into());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    let mut found = tokenizer.sink.found.into_inner();
    found.sort_by_key(|(priority, _)| *priority);
    found
        .into_iter()
        .take(MAX_PRELOADS)
        .map(|(priority, url)| {
            (
                matches!(priority, Priority::BlockingScript | Priority::Script),
                url,
            )
        })
        .collect()
}

/// Fetch order (lower first).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Style,
    BlockingScript,
    Script,
    Image,
}

struct Scanner {
    base: RefCell<url::Url>,
    base_set: RefCell<bool>,
    template_depth: RefCell<usize>,
    picture_depth: RefCell<usize>,
    found: RefCell<Vec<(Priority, String)>>,
}

impl Scanner {
    fn add(&self, priority: Priority, reference: &str) {
        let Ok(mut url) = self.base.borrow().join(reference.trim()) else {
            return;
        };
        url.set_fragment(None);
        let url = String::from(url);
        if !crate::net::is_network_url(&url) {
            return;
        }
        let mut found = self.found.borrow_mut();
        if let Some(entry) = found.iter_mut().find(|(_, known)| *known == url) {
            entry.0 = entry.0.min(priority);
        } else if found.len() < 4 * MAX_PRELOADS {
            // Bounded: markup with thousands of references costs no more.
            found.push((priority, url));
        }
    }
}

fn attr<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|a| a.name.ns.is_empty() && &*a.name.local == name)
        .map(|a| &*a.value)
}

/// Whether a script's `type` makes it a classic or module script.
fn runs_as_script(kind: Option<&str>) -> bool {
    let Some(kind) = kind.map(str::trim) else {
        return true;
    };
    let kind = kind.to_ascii_lowercase();
    kind.is_empty()
        || kind == "module"
        || matches!(
            kind.as_str(),
            "text/javascript"
                | "application/javascript"
                | "application/ecmascript"
                | "application/x-javascript"
                | "text/ecmascript"
                | "text/x-javascript"
                | "text/jscript"
                | "text/livescript"
                | "application/x-ecmascript"
                | "text/javascript1.0"
                | "text/javascript1.1"
                | "text/javascript1.2"
                | "text/javascript1.3"
                | "text/javascript1.4"
                | "text/javascript1.5"
        )
}

impl TokenSink for Scanner {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let Token::TagToken(tag) = token else {
            return TokenSinkResult::Continue;
        };
        let name = &*tag.name;
        if name == "template" || name == "picture" {
            let mut depth = if name == "template" {
                self.template_depth.borrow_mut()
            } else {
                self.picture_depth.borrow_mut()
            };
            match tag.kind {
                TagKind::StartTag => *depth += 1,
                TagKind::EndTag => *depth = depth.saturating_sub(1),
            }
            return TokenSinkResult::Continue;
        }
        if tag.kind == TagKind::EndTag {
            return TokenSinkResult::Continue;
        }
        let inert = *self.template_depth.borrow() > 0;
        match name {
            "script" => {
                if !inert
                    && let Some(src) = attr(&tag, "src")
                    && attr(&tag, "nomodule").is_none()
                    && runs_as_script(attr(&tag, "type"))
                {
                    let blocking = attr(&tag, "async").is_none()
                        && attr(&tag, "defer").is_none()
                        && !attr(&tag, "type")
                            .is_some_and(|t| t.trim().eq_ignore_ascii_case("module"));
                    let priority = if blocking {
                        Priority::BlockingScript
                    } else {
                        Priority::Script
                    };
                    self.add(priority, src);
                }
                TokenSinkResult::RawData(RawKind::ScriptData)
            }
            "link" if !inert => {
                let rel = attr(&tag, "rel").unwrap_or_default().to_ascii_lowercase();
                let rels: Vec<&str> = rel.split_ascii_whitespace().collect();
                let preload = rels.contains(&"preload");
                let destination = attr(&tag, "as").map(str::to_ascii_lowercase);
                let priority = if (rels.contains(&"stylesheet") && !rels.contains(&"alternate"))
                    || (preload && matches!(destination.as_deref(), Some("style" | "font")))
                {
                    Some(Priority::Style)
                } else if rels.contains(&"modulepreload")
                    || (preload && destination.as_deref() == Some("script"))
                {
                    Some(Priority::Script)
                } else {
                    None
                };
                if let (Some(priority), Some(href)) = (priority, attr(&tag, "href")) {
                    self.add(priority, href);
                }
                TokenSinkResult::Continue
            }
            // Images whose source does not depend on the viewport, unless
            // they load lazily.
            "img"
                if !inert
                    && *self.picture_depth.borrow() == 0
                    && attr(&tag, "srcset").is_none()
                    && !attr(&tag, "loading").is_some_and(|l| l.eq_ignore_ascii_case("lazy")) =>
            {
                if let Some(src) = attr(&tag, "src") {
                    self.add(Priority::Image, src);
                }
                TokenSinkResult::Continue
            }
            "base" if !inert && !*self.base_set.borrow() => {
                if let Some(href) = attr(&tag, "href") {
                    let joined = self.base.borrow().join(href.trim());
                    if let Ok(url) = joined {
                        *self.base.borrow_mut() = url;
                        *self.base_set.borrow_mut() = true;
                    }
                }
                TokenSinkResult::Continue
            }
            "style" | "noscript" | "iframe" | "noembed" | "noframes" | "xmp" => {
                TokenSinkResult::RawData(RawKind::Rawtext)
            }
            "title" | "textarea" => TokenSinkResult::RawData(RawKind::Rcdata),
            "plaintext" => TokenSinkResult::Plaintext,
            _ => TokenSinkResult::Continue,
        }
    }
}

#[derive(Default)]
enum State {
    #[default]
    Queued,
    Running,
    Done(Option<Vec<u8>>),
    /// The page asked for it first and fetched it itself.
    Taken,
}

#[derive(Default)]
struct Slot {
    state: Mutex<State>,
    ready: Condvar,
}

/// A document's speculative fetches, in front of its page fetch.
pub struct Preloads {
    inner: PageFetch,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

impl Preloads {
    pub fn new(inner: PageFetch) -> Arc<Self> {
        Arc::new(Self {
            inner,
            slots: Mutex::default(),
        })
    }

    /// The page fetch that takes speculative responses when there are any.
    pub fn fetch(self: &Arc<Self>) -> PageFetch {
        let preloads = Arc::clone(self);
        Arc::new(move |url: &str| preloads.get(url))
    }

    fn get(&self, url: &str) -> Option<Vec<u8>> {
        let slot = self
            .slots
            .lock()
            .ok()
            .and_then(|mut slots| slots.remove(url));
        let Some(slot) = slot else {
            return (self.inner)(url);
        };
        let Ok(mut state) = slot.state.lock() else {
            return (self.inner)(url);
        };
        loop {
            match std::mem::take(&mut *state) {
                State::Queued => {
                    *state = State::Taken;
                    drop(state);
                    return (self.inner)(url);
                }
                State::Running => {
                    *state = State::Running;
                    state = match slot.ready.wait(state) {
                        Ok(state) => state,
                        Err(_) => return (self.inner)(url),
                    };
                }
                State::Done(bytes) => return bytes,
                State::Taken => return (self.inner)(url),
            }
        }
    }

    /// Starts fetching `urls` (from [`scan`]) on a few threads.
    pub fn start(self: &Arc<Self>, urls: Vec<String>) {
        self.start_with_precompile(urls.into_iter().map(|u| (false, u)).collect(), None);
    }

    /// Like [`Self::start`], but also forwards fetched classic scripts (`>= 32 KiB`)
    /// to `precompile_tx` as soon as their bytes arrive without consuming the
    /// preload slot.
    pub fn start_with_precompile(
        self: &Arc<Self>,
        items: Vec<(bool, String)>,
        precompile_tx: Option<std::sync::mpsc::Sender<(String, String)>>,
    ) {
        if items.is_empty() {
            return;
        }
        let mut queue = VecDeque::new();
        if let Ok(mut slots) = self.slots.lock() {
            for (is_script, url) in items {
                if slots.contains_key(&url) {
                    continue;
                }
                let slot = Arc::new(Slot::default());
                slots.insert(url.clone(), Arc::clone(&slot));
                queue.push_back((is_script, url, slot));
            }
        }
        if queue.is_empty() {
            return;
        }
        let workers = queue.len().min(WORKERS);
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..workers {
            let queue = Arc::clone(&queue);
            let inner = Arc::clone(&self.inner);
            let precompile_tx = precompile_tx.clone();
            let spawned = std::thread::Builder::new()
                .name("aero-preload".into())
                .spawn(move || {
                    while let Some((is_script, url, slot)) =
                        queue.lock().ok().and_then(|mut q| q.pop_front())
                    {
                        let Ok(mut state) = slot.state.lock() else {
                            continue;
                        };
                        if !matches!(*state, State::Queued) {
                            continue;
                        }
                        *state = State::Running;
                        drop(state);
                        let bytes = inner(&url);
                        if is_script
                            && let Some(tx) = &precompile_tx
                            && let Some(raw) = &bytes
                            && raw.len() >= 32 * 1024
                            && let Ok(source) = String::from_utf8(raw.clone())
                        {
                            let _ = tx.send((url.clone(), source));
                        }
                        if let Ok(mut state) = slot.state.lock() {
                            *state = State::Done(bytes);
                        }
                        slot.ready.notify_all();
                    }
                });
            if spawned.is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scanner_finds_render_blocking_subresources() {
        let html = br#"<!doctype html><head>
            <base href="https://cdn.test/assets/">
            <link rel=stylesheet href="a.css"><link rel="alternate stylesheet" href="alt.css">
            <link rel=preload as=font href="f.woff2"><link rel=preload as=image href="i.png">
            <link rel=modulepreload href="m.js"><link rel=icon href="favicon.ico">
            <script src="one.js"></script><script src="one.js#again"></script>
            <script type=module src="mod.js"></script><script nomodule src="legacy.js"></script>
            <script type="text/template" src="tpl.js"></script>
            <script>document.write('<script src="written.js"></script>')</script>
            <noscript><link rel=stylesheet href="noscript.css"></noscript>
            <template><script src="inert.js"></script></template>
            <textarea><script src="text.js"></script></textarea>
            <script src="data:text/javascript,1"></script>
            </head><body><img src="photo.jpg"><img src="lazy.jpg" loading=lazy>
            <img src="small.jpg" srcset="big.jpg 2x"><picture><img src="pic.jpg"></picture>
            <script src="//other.test/late.js"></script>"#;
        assert_eq!(
            scan(html, "https://site.test/page.html"),
            [
                "https://cdn.test/assets/a.css",
                "https://cdn.test/assets/f.woff2",
                "https://cdn.test/assets/one.js",
                "https://other.test/late.js",
                "https://cdn.test/assets/m.js",
                "https://cdn.test/assets/mod.js",
                "https://cdn.test/assets/photo.jpg",
            ]
        );
    }

    #[test]
    fn pages_take_speculative_responses_once() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&calls);
        let preloads = Preloads::new(Arc::new(move |url: &str| {
            log.lock().unwrap().push(url.to_owned());
            std::thread::sleep(std::time::Duration::from_millis(20));
            Some(url.as_bytes().to_vec())
        }));
        let fetch = preloads.fetch();
        preloads.start(vec!["https://a.test/1".into(), "https://a.test/2".into()]);
        assert_eq!(fetch("https://a.test/2").unwrap(), b"https://a.test/2");
        assert_eq!(fetch("https://a.test/1").unwrap(), b"https://a.test/1");
        // Taken: a second request fetches again; other URLs pass through.
        assert_eq!(fetch("https://a.test/1").unwrap(), b"https://a.test/1");
        assert_eq!(fetch("https://a.test/3").unwrap(), b"https://a.test/3");
        let mut calls = calls.lock().unwrap().clone();
        calls.sort();
        assert_eq!(
            calls,
            [
                "https://a.test/1",
                "https://a.test/1",
                "https://a.test/2",
                "https://a.test/3"
            ]
        );
    }
}
