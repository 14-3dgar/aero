//! Browser-owned, navigation-scoped rendering inputs. Discovery starts bounded
//! work; painting consumes available inputs without waiting for fetches.
use crate::{
    protocol::Resource,
    resources::{ResourceCompletion, ResourceLoader, ThreadedResources},
};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};

/// Per navigation; past either limit, further images, fonts and stylesheets
/// are skipped (the page renders without them), never the page.
const MAX_RESOURCES: usize = 4096;
const MAX_BYTES: usize = 192 * 1024 * 1024;

pub struct RenderResources {
    loader: ThreadedResources,
    pending: HashMap<u64, String>,
    seen: HashSet<String>,
    inputs: Vec<Resource>,
    /// Inputs already handed out by `take_new_inputs`.
    sent: usize,
    bytes: usize,
    next_id: u64,
    generation: u64,
}
impl RenderResources {
    /// Use ThreadedResourcePool::render_loader so CSS/images/fonts use their
    /// existing resource cap; script providers keep their smaller source cap.
    pub fn new(loader: ThreadedResources) -> Self {
        Self {
            loader,
            pending: HashMap::new(),
            seen: HashSet::new(),
            inputs: Vec::new(),
            sent: 0,
            bytes: 0,
            next_id: 1,
            generation: 0,
        }
    }
    pub fn inputs(&self) -> &[Resource] {
        &self.inputs
    }
    /// The inputs that arrived since the last call (the renderer keeps the
    /// earlier ones, so only these are sent).
    pub fn take_new_inputs(&mut self) -> &[Resource] {
        let start = std::mem::replace(&mut self.sent, self.inputs.len());
        &self.inputs[start..]
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn is_loading(&self) -> bool {
        !self.pending.is_empty()
    }
    /// Returns promptly; each URL, including unavailable resources, is requested
    /// once per navigation. New imports/images/fonts may be discovered next frame.
    pub fn discover(&mut self, urls: &[String]) -> Result<()> {
        for url in urls {
            if self.seen.contains(url) {
                continue;
            }
            if self.seen.len() >= MAX_RESOURCES {
                return Ok(());
            }
            let id = self.next_id;
            self.next_id = self
                .next_id
                .checked_add(1)
                .context("render request ids exhausted")?;
            // A full loader queue leaves the URL for a later discovery.
            if self.loader.start(id, url).is_err() {
                break;
            }
            self.pending.insert(id, url.clone());
            self.seen.insert(url.clone());
        }
        Ok(())
    }
    /// Accept only owned matching completions and bound the cache before updating
    /// its generation. No VM/DOM/window references cross the worker boundary.
    pub fn poll(&mut self) -> Result<bool> {
        let previous = self.generation;
        while let Some(reply) = self.loader.poll()? {
            self.accept(reply)?;
        }
        Ok(previous != self.generation)
    }
    fn accept(&mut self, reply: ResourceCompletion) -> Result<()> {
        // Completions of requests this cache did not make are dropped.
        let Some(url) = self.pending.get(&reply.id) else {
            return Ok(());
        };
        if *url != reply.url {
            return Ok(());
        }
        self.pending.remove(&reply.id);
        let size = reply.bytes.as_ref().map_or(0, Vec::len);
        let bytes = self.bytes.saturating_add(size);
        // Oversized resources, and any past the byte budget, count as
        // unavailable.
        let reply = if size > crate::subresource::MAX_RESOURCE_BYTES as usize || bytes > MAX_BYTES {
            ResourceCompletion {
                bytes: None,
                ..reply
            }
        } else {
            reply
        };
        let bytes = self.bytes + reply.bytes.as_ref().map_or(0, Vec::len);
        self.inputs.push(Resource {
            url: reply.url,
            bytes: reply.bytes,
        });
        self.bytes = bytes;
        self.generation = self.generation.saturating_add(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::ThreadedResourcePool;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn duplicate_discovery_and_missing_inputs_are_bounded_and_do_not_refetch() {
        let pool = ThreadedResourcePool::new();
        let count = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&count);
        let mut cache = RenderResources::new(pool.render_loader(move |_| {
            calls.fetch_add(1, Ordering::AcqRel);
            None
        }));
        let urls = (0..MAX_RESOURCES)
            .map(|id| format!("file:///fixture/{id}.png"))
            .collect::<Vec<_>>();
        // The loader queues a bounded number of requests: discovery picks the
        // rest up on later calls (as each paint reports them missing again).
        let deadline = Instant::now() + Duration::from_secs(10);
        while cache.seen.len() < MAX_RESOURCES && Instant::now() < deadline {
            cache.discover(&urls).unwrap();
            cache.poll().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        cache.discover(&urls).unwrap();
        // Past the count limit, resources are skipped, never the page.
        cache
            .discover(&["file:///fixture/extra.png".into()])
            .unwrap();
        assert!(!cache.seen.contains("file:///fixture/extra.png"));
        let deadline = Instant::now() + Duration::from_secs(2);
        while cache.is_loading() && Instant::now() < deadline {
            cache.poll().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!cache.is_loading());
        assert_eq!(count.load(Ordering::Acquire), MAX_RESOURCES);
        assert_eq!(cache.inputs().len(), MAX_RESOURCES);
        assert!(
            cache
                .inputs()
                .iter()
                .all(|resource| resource.bytes.is_none())
        );
        let generation = cache.generation();
        cache.discover(&urls).unwrap();
        assert!(!cache.poll().unwrap());
        assert_eq!(cache.generation(), generation);
        assert_eq!(count.load(Ordering::Acquire), MAX_RESOURCES);
    }

    #[test]
    fn foreign_and_over_budget_completions_never_fail_the_page() {
        let pool = ThreadedResourcePool::new();
        let mut cache = RenderResources::new(pool.render_loader(|_| panic!("unexpected I/O")));
        let url = "file:///fixture/style.css".to_owned();
        cache.pending.insert(1, url.clone());
        cache.seen.insert(url.clone());
        let reply = |id, url: String, bytes| ResourceCompletion { id, url, bytes };
        // Completions this cache did not request are dropped.
        cache.accept(reply(2, url.clone(), None)).unwrap();
        cache
            .accept(reply(1, "file:///other.css".into(), None))
            .unwrap();
        assert_eq!(cache.pending.len(), 1);
        assert!(cache.inputs().is_empty());
        assert_eq!(cache.generation(), 0);
        // Past the byte budget the resource counts as unavailable.
        cache.bytes = MAX_BYTES - 1;
        cache
            .accept(reply(1, url.clone(), Some(vec![0; 2])))
            .unwrap();
        assert!(cache.pending.is_empty());
        assert_eq!(cache.inputs().len(), 1);
        assert!(cache.inputs()[0].bytes.is_none());
        assert_eq!(cache.bytes, MAX_BYTES - 1);
        assert_eq!(cache.generation(), 1);
        assert_eq!(cache.take_new_inputs().len(), 1);
        assert!(cache.take_new_inputs().is_empty());
    }

    #[test]
    fn render_provider_accepts_larger_inputs_without_relaxing_script_source_cap() {
        let pool = ThreadedResourcePool::new();
        let size = crate::parser::MAX_SCRIPT_BYTES + 1;
        let mut cache = RenderResources::new(pool.render_loader(move |_| Some(vec![b' '; size])));
        cache
            .discover(&["file:///fixture/large.css".into()])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while cache.is_loading() && Instant::now() < deadline {
            cache.poll().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!cache.is_loading());
        assert_eq!(cache.inputs()[0].bytes.as_ref().unwrap().len(), size);
        let mut script = pool.loader(move |_| Some(vec![b' '; size]));
        script.start(1, "file:///fixture/large.js").unwrap();
        assert_eq!(script.wait().unwrap().bytes, None);
    }
}
