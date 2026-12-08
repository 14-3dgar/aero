//! Native readiness queues. Only owned ids/URLs/source strings cross fetch waits.
use super::{
    loading::{self, Source},
    resources::{ResourceCompletion, ResourceLoader},
};
use crate::{dom::NodeId, protocol::Resource, resources::ResourceKind};
use anyhow::Result;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Schedule {
    Blocking,
    Deferred,
    Ordered,
    Async,
}
struct Entry {
    /// The realm of the element's document.
    realm: usize,
    node: NodeId,
    url: Option<String>,
    schedule: Schedule,
    source: Option<Source>,
    fetch: loading::Fetch,
}

/// A fetched module script source (`None` when the fetch failed), for the
/// module map of `realm`.
pub(super) struct ModuleResponse {
    pub realm: usize,
    pub url: String,
    pub code: Option<String>,
}
struct ModuleFetch {
    realm: usize,
    url: String,
    integrity: Option<String>,
}

/// A navigation's document fetch for the browsing context of `frame` (an
/// iframe element); `navigation` tells a superseded navigation apart.
pub(super) struct DocumentResponse {
    pub frame: NodeId,
    pub navigation: u64,
    pub url: String,
    pub bytes: Option<Vec<u8>>,
}
struct DocumentFetch {
    frame: NodeId,
    navigation: u64,
    url: String,
}

/// The script lists of one document: classic `async=false` and module
/// scripts in insertion order, and the deferred list (defer scripts and
/// parser-inserted modules).
#[derive(Default)]
struct Lists {
    ordered: VecDeque<u64>,
    deferred: VecDeque<u64>,
}

/// Resource work of every document of the agent over the one loader. Script
/// lists and stylesheets are per document (realm); async scripts run in
/// completion order whatever their document.
pub(super) struct Scheduler<'a> {
    pub loader: Option<&'a mut dyn ResourceLoader>,
    entries: HashMap<u64, Entry>,
    styles: HashMap<u64, (usize, String)>,
    style_urls: HashSet<(usize, String)>,
    style_ready: VecDeque<(usize, Resource)>,
    /// Queued `load`/`error` events of stylesheet links, per realm.
    style_events: VecDeque<(usize, Source)>,
    lists: HashMap<usize, Lists>,
    asynchronous: VecDeque<u64>,
    documents: HashMap<u64, DocumentFetch>,
    document_responses: VecDeque<DocumentResponse>,
    /// Module fetches in flight and their completions, which the session
    /// hands to `modules.rs` (module scripts wait for their whole graph).
    module_fetches: HashMap<u64, ModuleFetch>,
    module_responses: VecDeque<ModuleResponse>,
    /// `fetch()` requests on the loader (loader id -> realm, fetch id) and
    /// responses waiting for their networking task (realm, fetch id, URL,
    /// bytes). They never delay a document's load event.
    fetches: HashMap<u64, (usize, u32, String)>,
    fetch_ready: VecDeque<(usize, u32, String, Option<Vec<u8>>)>,
    /// Set once the top-level document's load event is due: from then on
    /// fetches in flight keep the session waiting (`pending`).
    pub top_loaded: bool,
    total_bytes: usize,
    style_bytes: usize,
    wait_deadline: Option<Instant>,
}
impl<'a> Scheduler<'a> {
    pub fn new(loader: Option<&'a mut dyn ResourceLoader>) -> Self {
        super::bindings::fetch::reset();
        Self {
            loader,
            entries: HashMap::new(),
            styles: HashMap::new(),
            style_urls: HashSet::new(),
            style_ready: VecDeque::new(),
            style_events: VecDeque::new(),
            lists: HashMap::new(),
            asynchronous: VecDeque::new(),
            documents: HashMap::new(),
            document_responses: VecDeque::new(),
            module_fetches: HashMap::new(),
            module_responses: VecDeque::new(),
            fetches: HashMap::new(),
            fetch_ready: VecDeque::new(),
            top_loaded: false,
            total_bytes: 0,
            style_bytes: 0,
            wait_deadline: None,
        }
    }
    pub fn start_styles(&mut self, realm: usize, urls: Vec<String>) -> Result<()> {
        for url in urls {
            let key = (realm, url);
            if self.style_urls.contains(&key) {
                continue;
            }
            let url = key.1;
            // Past the limit, further stylesheets are skipped, not the page.
            if self.style_urls.len() >= super::host::limits().script_resources {
                continue;
            }
            let id = NEXT_REQUEST
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .map_err(|_| anyhow::anyhow!("resource request ids exhausted"))?;
            self.loader
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("stylesheet loader unavailable"))?
                .start_render(id, &url)?;
            self.style_urls.insert((realm, url.clone()));
            self.styles.insert(id, (realm, url));
        }
        Ok(())
    }
    pub fn retain_styles(&mut self, realm: usize, active: &HashSet<String>) {
        let retired: Vec<_> = self
            .styles
            .iter()
            .filter(|(_, (owner, url))| *owner == realm && !active.contains(url))
            .map(|(id, _)| *id)
            .collect();
        for id in retired {
            let key = self.styles.remove(&id).unwrap();
            self.style_urls.remove(&key);
            if let Some(loader) = self.loader.as_deref_mut() {
                loader.cancel(id);
            }
        }
    }

    pub fn take_style(&mut self, realm: usize) -> Option<Resource> {
        let index = self
            .style_ready
            .iter()
            .position(|(owner, _)| *owner == realm)?;
        self.style_ready.remove(index).map(|(_, resource)| resource)
    }
    pub fn styles_pending(&self, realm: usize) -> bool {
        self.styles.values().any(|(owner, _)| *owner == realm)
            || self.style_ready.iter().any(|(owner, _)| *owner == realm)
            || self.style_events.iter().any(|(owner, _)| *owner == realm)
    }
    /// Queues the `load` (or `error`) event of a stylesheet link of `realm`'s
    /// document; it runs as a task and delays that document's load event.
    pub fn queue_style_event(&mut self, realm: usize, node: NodeId, loaded: bool) {
        let mut source = Source::inline(String::new());
        source.event = Some((node, if loaded { "load" } else { "error" }));
        source.realm = Some(realm);
        self.style_events.push_back((realm, source));
    }
    #[cfg(test)]
    pub fn start(&mut self, node: NodeId, url: Option<String>, schedule: Schedule) -> Result<u64> {
        self.start_fetch(0, node, url, schedule, loading::Fetch::default())
    }
    fn lists(&mut self, realm: usize) -> &mut Lists {
        self.lists.entry(realm).or_default()
    }
    fn next_id(&self) -> Result<u64> {
        anyhow::ensure!(
            self.entries.len() + self.module_fetches.len() + self.documents.len()
                < super::host::limits().script_resources,
            "pending script count exceeds limit"
        );
        NEXT_REQUEST
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| anyhow::anyhow!("resource request ids exhausted"))
    }
    /// A module script element: its place in the ordered or deferred list
    /// (or none, for async ones). The source arrives with `module_ready`
    /// once `modules.rs` fetched the whole graph.
    pub fn start_module(&mut self, realm: usize, node: NodeId, schedule: Schedule) -> Result<u64> {
        let id = self.next_id()?;
        self.entries.insert(
            id,
            Entry {
                realm,
                node,
                url: None,
                schedule,
                source: None,
                fetch: Default::default(),
            },
        );
        match schedule {
            Schedule::Ordered => self.lists(realm).ordered.push_back(id),
            Schedule::Deferred => self.lists(realm).deferred.push_back(id),
            _ => {}
        }
        Ok(id)
    }
    pub fn module_ready(&mut self, id: u64, source: Source) {
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        entry.source = Some(source);
        if entry.schedule == Schedule::Async {
            self.asynchronous.push_back(id);
        }
        self.wait_deadline = None;
    }
    /// Starts one module fetch for `realm`'s module map. Without a loader,
    /// or past the pending resource limit, the fetch fails at once: the
    /// module's graphs fail, not the session.
    pub fn start_module_fetch(
        &mut self,
        realm: usize,
        url: String,
        integrity: Option<String>,
    ) -> Result<()> {
        let full = self.entries.len() + self.module_fetches.len()
            >= super::host::limits().script_resources;
        if full || self.loader.is_none() {
            self.module_responses.push_back(ModuleResponse {
                realm,
                url,
                code: None,
            });
            return Ok(());
        }
        let id = self.next_id()?;
        let loader = self.loader.as_deref_mut().expect("loader checked above");
        loader.start(id, &url)?;
        self.module_fetches.insert(
            id,
            ModuleFetch {
                realm,
                url,
                integrity,
            },
        );
        Ok(())
    }
    pub fn take_module_response(&mut self) -> Option<ModuleResponse> {
        self.module_responses.pop_front()
    }
    pub fn start_fetch(
        &mut self,
        realm: usize,
        node: NodeId,
        url: Option<String>,
        schedule: Schedule,
        fetch: loading::Fetch,
    ) -> Result<u64> {
        let id = self.next_id()?;
        self.entries.insert(
            id,
            Entry {
                realm,
                node,
                url: url.clone(),
                schedule,
                source: None,
                fetch,
            },
        );
        match schedule {
            Schedule::Ordered => self.lists(realm).ordered.push_back(id),
            Schedule::Deferred => self.lists(realm).deferred.push_back(id),
            _ => {}
        }
        match (url, self.loader.as_deref_mut()) {
            (Some(url), Some(loader)) => loader.start(id, &url)?,
            (url, _) => {
                let source = if self.loader.is_none() {
                    Source::unavailable(node)
                } else {
                    loading::decoded_external(
                        node,
                        url,
                        None,
                        &Default::default(),
                        &mut self.total_bytes,
                    )?
                };
                self.entries.get_mut(&id).unwrap().source = Some(source);
                if schedule == Schedule::Async {
                    self.asynchronous.push_back(id);
                }
            }
        }
        Ok(id)
    }
    /// Starts the document fetch of a navigation of `frame`'s browsing
    /// context, cancelling the fetch of an earlier navigation of it.
    pub fn start_document(&mut self, frame: NodeId, navigation: u64, url: String) -> Result<()> {
        self.cancel_document(frame);
        let id = self.next_id()?;
        self.loader
            .as_deref_mut()
            .ok_or_else(|| anyhow::anyhow!("document loader unavailable"))?
            .start(id, &url)?;
        self.documents.insert(
            id,
            DocumentFetch {
                frame,
                navigation,
                url,
            },
        );
        Ok(())
    }
    /// A navigation whose document is already known (`srcdoc`), delivered
    /// like a fetched one.
    pub fn supply_document(&mut self, response: DocumentResponse) {
        self.cancel_document(response.frame);
        self.document_responses.push_back(response);
    }
    pub fn cancel_document(&mut self, frame: NodeId) {
        let ids: Vec<_> = self
            .documents
            .iter()
            .filter(|(_, fetch)| fetch.frame == frame)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.documents.remove(&id);
            if let Some(loader) = self.loader.as_deref_mut() {
                loader.cancel(id);
            }
        }
        self.document_responses
            .retain(|response| response.frame != frame);
    }
    pub fn take_document_response(&mut self) -> Option<DocumentResponse> {
        self.document_responses.pop_front()
    }
    /// Drops every request of a discarded document (its browsing context
    /// went away): script, module and stylesheet fetches and its lists.
    pub fn discard(&mut self, realm: usize) {
        let mut cancelled = Vec::new();
        self.entries.retain(|id, entry| {
            let keep = entry.realm != realm;
            if !keep {
                cancelled.push(*id);
            }
            keep
        });
        self.module_fetches.retain(|id, fetch| {
            let keep = fetch.realm != realm;
            if !keep {
                cancelled.push(*id);
            }
            keep
        });
        self.module_responses
            .retain(|response| response.realm != realm);
        self.styles.retain(|id, (owner, _)| {
            let keep = *owner != realm;
            if !keep {
                cancelled.push(*id);
            }
            keep
        });
        self.style_urls.retain(|(owner, _)| *owner != realm);
        self.style_ready.retain(|(owner, _)| *owner != realm);
        self.style_events.retain(|(owner, _)| *owner != realm);
        self.lists.remove(&realm);
        self.asynchronous.retain(|id| !cancelled.contains(id));
        self.fetches.retain(|id, (owner, _, _)| {
            let keep = *owner != realm;
            if !keep {
                cancelled.push(*id);
            }
            keep
        });
        self.fetch_ready.retain(|(owner, ..)| *owner != realm);
        super::bindings::fetch::discard(realm);
        if let Some(loader) = self.loader.as_deref_mut() {
            for id in cancelled {
                loader.cancel(id);
            }
        }
    }
    /// Whether a document still waits for any of its own resources (scripts,
    /// modules, stylesheets): its load event waits for them.
    pub fn realm_pending(&self, realm: usize) -> bool {
        self.entries.values().any(|entry| entry.realm == realm)
            || self
                .module_fetches
                .values()
                .any(|fetch| fetch.realm == realm)
            || self
                .module_responses
                .iter()
                .any(|response| response.realm == realm)
            || self.styles_pending(realm)
    }
    /// Whether a navigation of `frame` is still fetching or undelivered.
    pub fn document_pending(&self, frame: NodeId) -> bool {
        self.documents.values().any(|fetch| fetch.frame == frame)
            || self
                .document_responses
                .iter()
                .any(|response| response.frame == frame)
    }
    fn complete(&mut self, reply: ResourceCompletion) -> Result<()> {
        if let Some((realm, id, url)) = self.fetches.remove(&reply.id) {
            anyhow::ensure!(url == reply.url, "fetch completion URL mismatch");
            // The response's URL is the request's, not its encoding.
            let url = crate::net::HttpRequest::decode(&url).map_or(url, |request| request.url);
            self.fetch_ready.push_back((realm, id, url, reply.bytes));
            self.wait_deadline = None;
            return Ok(());
        }
        if let Some(fetch) = self.documents.remove(&reply.id) {
            anyhow::ensure!(fetch.url == reply.url, "document completion URL mismatch");
            self.document_responses.push_back(DocumentResponse {
                frame: fetch.frame,
                navigation: fetch.navigation,
                url: fetch.url,
                bytes: reply.bytes,
            });
            self.wait_deadline = None;
            return Ok(());
        }
        if let Some((_, url)) = self.styles.get(&reply.id) {
            anyhow::ensure!(url == &reply.url, "stylesheet completion URL mismatch");
            // An oversized sheet, or one past the byte budget, is a failed
            // load (its link fires `error`); the page goes on.
            let mut reply = reply;
            let next_bytes = self
                .style_bytes
                .saturating_add(reply.bytes.as_ref().map_or(0, Vec::len));
            if ResourceKind::Render.validate(&reply.bytes).is_err()
                || next_bytes > super::view::MAX_VIEW_BYTES
            {
                reply.bytes = None;
            } else {
                self.style_bytes = next_bytes;
            }
            let (realm, _) = self.styles.remove(&reply.id).expect("stylesheet request");
            self.style_ready.push_back((
                realm,
                Resource {
                    url: reply.url,
                    bytes: reply.bytes,
                },
            ));
            self.wait_deadline = None;
            return Ok(());
        }
        if let Some(fetch) = self.module_fetches.get(&reply.id) {
            anyhow::ensure!(fetch.url == reply.url, "module completion URL mismatch");
            let fetch = self.module_fetches.remove(&reply.id).expect("module fetch");
            // Oversized, over-budget or tampered modules fail their fetch;
            // the module (and its graph) then fails, not the session.
            let limits = super::host::limits();
            let code = reply.bytes.filter(|bytes| {
                bytes.len() <= limits.script_bytes
                    && self.total_bytes + bytes.len() <= limits.total_script_bytes
                    && fetch
                        .integrity
                        .as_deref()
                        .is_none_or(|metadata| loading::integrity_matches(metadata, bytes))
            });
            let code = code.map(|bytes| {
                self.total_bytes += bytes.len();
                loading::decode_module(&bytes)
            });
            self.module_responses.push_back(ModuleResponse {
                realm: fetch.realm,
                url: fetch.url,
                code,
            });
            self.wait_deadline = None;
            return Ok(());
        }
        let entry = self
            .entries
            .get_mut(&reply.id)
            .ok_or_else(|| anyhow::anyhow!("unknown or stale script completion id"))?;
        anyhow::ensure!(
            entry.url.as_deref() == Some(&reply.url),
            "script completion URL mismatch"
        );
        anyhow::ensure!(entry.source.is_none(), "duplicate script completion");
        let decoded = loading::decoded_external(
            entry.node,
            entry.url.clone(),
            reply.bytes,
            &entry.fetch,
            &mut self.total_bytes,
        )?;
        if decoded.code.len() >= 32 * 1024
            && (entry.schedule != Schedule::Async || !self.asynchronous.is_empty())
            && let Some(url) = &decoded.name
        {
            super::code_cache::precompile_async(url.clone(), decoded.code.clone());
        }
        entry.source = Some(decoded);
        if entry.schedule == Schedule::Async {
            self.asynchronous.push_back(reply.id);
        }
        self.wait_deadline = None;
        Ok(())
    }
    /// Starts the `fetch()` requests script made since the last poll and
    /// cancels aborted ones. Without a loader a request fails at once.
    fn start_fetches(&mut self) -> Result<()> {
        use super::bindings::fetch;
        for cancelled in fetch::take_cancels() {
            self.fetch_ready.retain(|(_, id, ..)| *id != cancelled);
            let ids: Vec<_> = self
                .fetches
                .iter()
                .filter(|(_, (_, id, _))| *id == cancelled)
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                self.fetches.remove(&id);
                if let Some(loader) = self.loader.as_deref_mut() {
                    loader.cancel(id);
                }
            }
        }
        for request in fetch::take_requests() {
            let fetch::Request {
                realm,
                id,
                url,
                wire,
                immediate,
            } = request;
            let Some(loader) = self.loader.as_deref_mut().filter(|_| immediate.is_none()) else {
                self.fetch_ready
                    .push_back((realm, id, url, immediate.flatten()));
                continue;
            };
            let request = NEXT_REQUEST
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .map_err(|_| anyhow::anyhow!("resource request ids exhausted"))?;
            // An encoded request is tracked by what the loader was asked for.
            let asked = wire.unwrap_or(url);
            match loader.start(request, &asked) {
                Ok(()) => {
                    self.fetches.insert(request, (realm, id, asked));
                }
                Err(_) => {
                    let url = crate::net::HttpRequest::decode(&asked)
                        .map_or(asked, |request| request.url);
                    self.fetch_ready.push_back((realm, id, url, None))
                }
            }
        }
        Ok(())
    }
    /// Fetches `url` and waits for it (`importScripts`): the loader's
    /// blocking request, outside the asynchronous queue.
    pub fn blocking(&mut self, url: &str) -> Result<Option<Vec<u8>>> {
        let loader = self
            .loader
            .as_deref_mut()
            .ok_or_else(|| anyhow::anyhow!("no resource loader"))?;
        loader.blocking(url)
    }
    pub fn poll(&mut self) -> Result<()> {
        self.start_fetches()?;
        while let Some(reply) = match self.loader.as_deref_mut() {
            Some(loader) => loader.poll()?,
            None => None,
        } {
            self.complete(reply)?;
        }
        Ok(())
    }
    pub fn wait(&mut self) -> Result<()> {
        if self.wait_deadline.is_some() {
            while !self.wait_for(Duration::from_secs(35))? {}
            Ok(())
        } else {
            let loader = self
                .loader
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("no pending resource loader"))?;
            let reply = loader.wait()?;
            self.complete(reply)
        }
    }
    pub fn wait_for(&mut self, timeout: Duration) -> Result<bool> {
        let remaining = self.wait_remaining()?;
        // None: the deadline had passed and the stuck requests just failed.
        let Some(deadline) = self.wait_deadline else {
            return Ok(true);
        };
        let loader = self
            .loader
            .as_deref_mut()
            .ok_or_else(|| anyhow::anyhow!("no pending resource loader"))?;
        if let Some(reply) = loader.wait_for(timeout.min(remaining))? {
            self.complete(reply)?;
            return Ok(true);
        }
        if Instant::now() >= deadline {
            self.expire_pending()?;
            return Ok(true);
        }
        Ok(false)
    }
    /// Fails every request still in flight (as network errors: scripts and
    /// stylesheets fire `error`, fetches reject, frames get no document) when
    /// the loader delivered nothing for the whole completion deadline, so a
    /// stuck server cannot hold the page forever.
    fn expire_pending(&mut self) -> Result<()> {
        let mut stuck: Vec<(u64, String)> = Vec::new();
        stuck.extend(
            self.fetches
                .iter()
                .map(|(id, (_, _, url))| (*id, url.clone())),
        );
        stuck.extend(
            self.documents
                .iter()
                .map(|(id, fetch)| (*id, fetch.url.clone())),
        );
        stuck.extend(
            self.module_fetches
                .iter()
                .map(|(id, fetch)| (*id, fetch.url.clone())),
        );
        stuck.extend(self.styles.iter().map(|(id, (_, url))| (*id, url.clone())));
        stuck.extend(self.entries.iter().filter_map(|(id, entry)| {
            entry
                .source
                .is_none()
                .then(|| entry.url.clone().map(|url| (*id, url)))
                .flatten()
        }));
        eprintln!("aero: {} resource requests timed out", stuck.len());
        if let Some(loader) = self.loader.as_deref_mut() {
            for (id, _) in &stuck {
                loader.cancel(*id);
            }
        }
        for (id, url) in stuck {
            self.complete(ResourceCompletion {
                id,
                url,
                bytes: None,
            })?;
        }
        self.wait_deadline = None;
        Ok(())
    }
    /// Nonblocking host turns share the same completion deadline as wait slices.
    pub fn wait_remaining(&mut self) -> Result<Duration> {
        let deadline = *self
            .wait_deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(35));
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.expire_pending()?;
            return Ok(Duration::from_secs(35));
        }
        Ok(remaining)
    }
    pub fn take(&mut self, id: u64) -> Option<Source> {
        self.entries.get(&id)?.source.as_ref()?;
        self.entries.remove(&id)?.source
    }
    /// The next runnable async script, else the front of some document's
    /// ordered list once it is available (lowest realm first).
    pub fn ready_task(&mut self) -> Option<Source> {
        if let Some((_, source)) = self.style_events.pop_front() {
            return Some(source);
        }
        while let Some((realm, id, url, bytes)) = self.fetch_ready.pop_front() {
            // The fetch's networking task: fetch.js resolves its promise.
            if super::bindings::fetch::deliver(id, url, bytes) {
                let mut source = Source::inline(format!(
                    "globalThis[Symbol.for('aero.fetch')]?.complete({id})"
                ));
                source.realm = Some(realm);
                return Some(source);
            }
        }
        if let Some(id) = self.asynchronous.pop_front() {
            return self.take(id);
        }
        let mut realms: Vec<_> = self.lists.keys().copied().collect();
        realms.sort_unstable();
        for realm in realms {
            let Some(id) = self.lists[&realm].ordered.front().copied() else {
                continue;
            };
            if let Some(source) = self.take(id) {
                self.lists(realm).ordered.pop_front();
                return Some(source);
            }
        }
        None
    }
    pub fn deferred_front(&self, realm: usize) -> Option<u64> {
        self.lists.get(&realm)?.deferred.front().copied()
    }
    pub fn take_deferred(&mut self, realm: usize) -> Option<Source> {
        let id = self.deferred_front(realm)?;
        let source = self.take(id)?;
        self.lists(realm).deferred.pop_front();
        Some(source)
    }
    pub fn pending(&self) -> bool {
        !self.entries.is_empty()
            || !self.module_fetches.is_empty()
            || !self.module_responses.is_empty()
            || !self.styles.is_empty()
            || !self.style_ready.is_empty()
            || !self.style_events.is_empty()
            || !self.documents.is_empty()
            || !self.document_responses.is_empty()
            || (self.top_loaded
                && (!self.fetches.is_empty()
                    || !self.fetch_ready.is_empty()
                    || super::bindings::fetch::outstanding()))
    }
}
impl Drop for Scheduler<'_> {
    fn drop(&mut self) {
        if let Some(loader) = self.loader.as_deref_mut() {
            for id in self
                .entries
                .keys()
                .chain(self.styles.keys())
                .chain(self.module_fetches.keys())
                .chain(self.documents.keys())
                .chain(self.fetches.keys())
            {
                loader.cancel(*id);
            }
        }
        super::bindings::fetch::reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    #[derive(Default)]
    struct Loader {
        requests: Vec<(u64, String)>,
        replies: VecDeque<ResourceCompletion>,
        cancelled: Vec<u64>,
    }
    impl ResourceLoader for Loader {
        fn start(&mut self, id: u64, url: &str) -> Result<()> {
            self.requests.push((id, url.into()));
            Ok(())
        }
        fn poll(&mut self) -> Result<Option<ResourceCompletion>> {
            Ok(self.replies.pop_front())
        }
        fn wait(&mut self) -> Result<ResourceCompletion> {
            self.replies
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("no test completion"))
        }
        fn wait_for(&mut self, _: Duration) -> Result<Option<ResourceCompletion>> {
            self.poll()
        }
        fn cancel(&mut self, id: u64) {
            self.cancelled.push(id);
        }
        fn blocking(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
    }
    fn reply(id: u64, url: &str) -> ResourceCompletion {
        ResourceCompletion {
            id,
            url: url.into(),
            bytes: Some(url.as_bytes().to_vec()),
        }
    }
    #[test]
    fn retired_stylesheet_requests_cancel_and_reactivation_gets_a_fresh_token() {
        let mut loader = Loader::default();
        let mut scheduler = Scheduler::new(Some(&mut loader));
        scheduler
            .start_styles(0, vec!["shared.css".into(), "removed.css".into()])
            .unwrap();
        let old = *scheduler
            .styles
            .iter()
            .find(|(_, (_, url))| url.as_str() == "removed.css")
            .unwrap()
            .0;
        let shared = *scheduler
            .styles
            .iter()
            .find(|(_, (_, url))| url.as_str() == "shared.css")
            .unwrap()
            .0;
        scheduler.retain_styles(0, &HashSet::from(["shared.css".into()]));
        assert_eq!(scheduler.styles.len(), 1);
        assert!(scheduler.styles.contains_key(&shared));
        assert!(scheduler.complete(reply(old, "removed.css")).is_err());
        scheduler
            .start_styles(0, vec!["removed.css".into()])
            .unwrap();
        let fresh = *scheduler
            .styles
            .iter()
            .find(|(_, (_, url))| url.as_str() == "removed.css")
            .unwrap()
            .0;
        assert_ne!(old, fresh);
        scheduler.complete(reply(fresh, "removed.css")).unwrap();
        assert_eq!(scheduler.take_style(0).unwrap().url, "removed.css");
        drop(scheduler);
        assert_eq!(loader.cancelled, vec![old, shared]);
    }

    #[test]
    fn styles_never_become_sources_and_validate_tokens_before_supply() {
        let mut loader = Loader::default();
        let mut scheduler = Scheduler::new(Some(&mut loader));
        scheduler
            .start_styles(0, vec!["style.css".into(), "style.css".into()])
            .unwrap();
        let id = *scheduler.styles.keys().next().unwrap();
        assert_eq!(scheduler.styles.len(), 1);
        assert!(scheduler.complete(reply(id, "wrong.css")).is_err());
        assert!(scheduler.complete(reply(id + 1, "style.css")).is_err());
        assert!(scheduler.styles_pending(0));
        assert!(scheduler.ready_task().is_none());
        scheduler
            .complete(ResourceCompletion {
                id,
                url: "style.css".into(),
                bytes: Some(vec![b' '; crate::parser::MAX_SCRIPT_BYTES + 1]),
            })
            .unwrap();
        assert!(scheduler.complete(reply(id, "style.css")).is_err());
        assert!(scheduler.ready_task().is_none());
        assert_eq!(
            scheduler.take_style(0).unwrap().bytes.unwrap().len(),
            crate::parser::MAX_SCRIPT_BYTES + 1
        );
        // Past the stylesheet byte budget a sheet is a failed load.
        scheduler.start_styles(0, vec!["over.css".into()]).unwrap();
        let over = *scheduler.styles.keys().next().unwrap();
        scheduler.style_bytes = super::super::view::MAX_VIEW_BYTES;
        scheduler.complete(reply(over, "over.css")).unwrap();
        assert_eq!(scheduler.take_style(0).unwrap().bytes, None);
        scheduler.style_bytes = 0;
        assert!(!scheduler.pending());
        scheduler
            .start_styles(0, vec!["style.css".into(), "import.css".into()])
            .unwrap();
        let import = *scheduler.styles.keys().next().unwrap();
        drop(scheduler);
        assert_eq!(loader.requests.len(), 3);
        assert_eq!(loader.cancelled, vec![import]);
    }
    #[test]
    fn empty_wait_slices_share_one_deadline_and_completion_resets_it() {
        let document = crate::dom::Document::new();
        let mut loader = Loader::default();
        let mut scheduler = Scheduler::new(Some(&mut loader));
        let id = scheduler
            .start(document.root, Some("approved".into()), Schedule::Async)
            .unwrap();
        assert!(!scheduler.wait_for(Duration::ZERO).unwrap());
        let deadline = scheduler.wait_deadline.unwrap();
        assert!(!scheduler.wait_for(Duration::ZERO).unwrap());
        assert_eq!(scheduler.wait_deadline, Some(deadline));
        scheduler.complete(reply(id, "approved")).unwrap();
        assert!(scheduler.wait_deadline.is_none());
        // Past the deadline, requests in flight fail instead of the page.
        let stuck = scheduler
            .start(document.root, Some("stuck".into()), Schedule::Async)
            .unwrap();
        scheduler.wait_deadline = Some(Instant::now() - Duration::from_secs(1));
        assert!(scheduler.wait_for(Duration::ZERO).unwrap());
        assert!(scheduler.wait_deadline.is_none());
        let ready: Vec<_> = std::iter::from_fn(|| scheduler.ready_task()).collect();
        assert_eq!(ready.len(), 2);
        assert!(ready[1].error.is_some(), "the stuck script fails to load");
        assert!(scheduler.take(stuck).is_none());
        drop(scheduler);
        assert!(loader.cancelled.contains(&stuck));
    }
    #[test]
    fn completion_order_and_dependency_order_are_independent() {
        let document = crate::parser::parse(b"<script></script>").unwrap();
        let node = document.find_element("script").unwrap();
        let mut loader = Loader::default();
        let mut scheduler = Scheduler::new(Some(&mut loader));
        let mut ids = Vec::new();
        for (url, schedule) in [
            ("ordered1", Schedule::Ordered),
            ("ordered2", Schedule::Ordered),
            ("async1", Schedule::Async),
            ("async2", Schedule::Async),
            ("deferred1", Schedule::Deferred),
            ("deferred2", Schedule::Deferred),
            ("blocking", Schedule::Blocking),
        ] {
            ids.push((
                scheduler.start(node, Some(url.into()), schedule).unwrap(),
                url,
            ));
        }
        // Async completion runs ahead of an ordered dependency waiting on its
        // first response; deferred and blocking responses remain in their queues.
        for index in [3, 1, 2, 5, 6] {
            scheduler
                .complete(reply(ids[index].0, ids[index].1))
                .unwrap();
        }
        assert_eq!(scheduler.ready_task().unwrap().code, "async2");
        assert_eq!(scheduler.ready_task().unwrap().code, "async1");
        assert!(scheduler.ready_task().is_none());
        assert!(scheduler.take_deferred(0).is_none());
        assert_eq!(scheduler.take(ids[6].0).unwrap().code, "blocking");
        scheduler.complete(reply(ids[0].0, ids[0].1)).unwrap();
        assert_eq!(scheduler.ready_task().unwrap().code, "ordered1");
        assert_eq!(scheduler.ready_task().unwrap().code, "ordered2");
        scheduler.complete(reply(ids[4].0, ids[4].1)).unwrap();
        assert_eq!(scheduler.take_deferred(0).unwrap().code, "deferred1");
        assert_eq!(scheduler.take_deferred(0).unwrap().code, "deferred2");
        assert!(!scheduler.pending());
    }
    #[test]
    fn mismatched_duplicate_and_stale_completions_never_replace_source() {
        let document = crate::dom::Document::new();
        let mut loader = Loader::default();
        let mut scheduler = Scheduler::new(Some(&mut loader));
        let id = scheduler
            .start(document.root, Some("approved".into()), Schedule::Async)
            .unwrap();
        assert!(
            scheduler
                .complete(reply(id, "wrong"))
                .unwrap_err()
                .to_string()
                .contains("URL mismatch")
        );
        assert!(
            scheduler
                .complete(reply(id + 1, "approved"))
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
        assert!(scheduler.ready_task().is_none());
        scheduler.complete(reply(id, "approved")).unwrap();
        assert!(
            scheduler
                .complete(reply(id, "approved"))
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
        assert_eq!(scheduler.ready_task().unwrap().code, "approved");
        assert!(
            scheduler
                .complete(reply(id, "approved"))
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
    }
    #[test]
    fn realm_teardown_cancels_pending_ids_and_new_requests_do_not_reuse_them() {
        let document = crate::dom::Document::new();
        let mut loader = Loader::default();
        let mut first = Scheduler::new(Some(&mut loader));
        let old = first
            .start(document.root, Some("same-url".into()), Schedule::Ordered)
            .unwrap();
        drop(first);
        assert_eq!(loader.cancelled, vec![old]);
        let mut second = Scheduler::new(Some(&mut loader));
        let fresh = second
            .start(document.root, Some("same-url".into()), Schedule::Async)
            .unwrap();
        assert_ne!(old, fresh);
        assert!(
            second
                .complete(reply(old, "same-url"))
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
        assert!(second.ready_task().is_none());
        second.complete(reply(fresh, "same-url")).unwrap();
        assert!(second.ready_task().is_some());
    }
}
