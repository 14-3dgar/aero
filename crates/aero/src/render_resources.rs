//! Browser-owned, navigation-scoped rendering inputs. Discovery starts bounded
//! work; painting consumes available inputs without waiting for fetches.
use crate::{
    protocol::Resource,
    resources::{ResourceCompletion, ResourceLoader, ThreadedResources},
};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};

const MAX_RESOURCES: usize = 512;
const MAX_BYTES: usize = 64 * 1024 * 1024;

pub struct RenderResources {
    loader: ThreadedResources,
    pending: HashMap<u64, String>,
    seen: HashSet<String>,
    inputs: Vec<Resource>,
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
            bytes: 0,
            next_id: 1,
            generation: 0,
        }
    }
    pub fn inputs(&self) -> &[Resource] {
        &self.inputs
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
            ensure!(
                self.seen.len() < MAX_RESOURCES,
                "render resource count exceeds limit"
            );
            let id = self.next_id;
            self.next_id = self
                .next_id
                .checked_add(1)
                .context("render request ids exhausted")?;
            self.loader.start(id, url)?;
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
        let url = self
            .pending
            .get(&reply.id)
            .context("unknown render resource completion")?;
        ensure!(*url == reply.url, "render completion URL mismatch");
        let size = reply.bytes.as_ref().map_or(0, Vec::len);
        ensure!(
            size <= crate::subresource::MAX_RESOURCE_BYTES as usize,
            "render resource exceeds byte limit"
        );
        let bytes = self
            .bytes
            .checked_add(size)
            .context("render bytes overflow")?;
        ensure!(
            bytes <= MAX_BYTES,
            "render resources exceed cumulative byte limit"
        );
        self.pending.remove(&reply.id);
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
        cache.discover(&urls).unwrap();
        cache.discover(&urls).unwrap();
        assert!(
            cache
                .discover(&["file:///fixture/extra.png".into()])
                .unwrap_err()
                .to_string()
                .contains("count exceeds limit")
        );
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
    fn rejected_completions_do_not_change_cache_or_consume_tokens() {
        let pool = ThreadedResourcePool::new();
        let mut cache = RenderResources::new(pool.render_loader(|_| panic!("unexpected I/O")));
        let url = "file:///fixture/style.css".to_owned();
        cache.pending.insert(1, url.clone());
        cache.seen.insert(url.clone());
        let reply = |id, url: String, bytes| ResourceCompletion { id, url, bytes };
        assert!(cache.accept(reply(2, url.clone(), None)).is_err());
        assert!(
            cache
                .accept(reply(1, "file:///other.css".into(), None))
                .is_err()
        );
        cache.bytes = MAX_BYTES - 1;
        assert!(
            cache
                .accept(reply(1, url.clone(), Some(vec![0; 2])))
                .unwrap_err()
                .to_string()
                .contains("cumulative")
        );
        assert_eq!(cache.pending.len(), 1);
        assert!(cache.inputs().is_empty());
        assert_eq!(cache.generation(), 0);
        assert_eq!(cache.bytes, MAX_BYTES - 1);
        cache.bytes = 0;
        cache
            .accept(reply(1, url.clone(), Some(b"body{}".to_vec())))
            .unwrap();
        assert!(cache.accept(reply(1, url, None)).is_err());
        assert_eq!(cache.inputs().len(), 1);
        assert_eq!(cache.generation(), 1);
        assert_eq!(cache.bytes, 6);
    }

    #[test]
    fn render_provider_accepts_larger_inputs_without_relaxing_script_source_cap() {
        let pool = ThreadedResourcePool::new();
        let size = crate::parser::MAX_HTML_BYTES + 1;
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
        assert!(
            script
                .wait()
                .err()
                .unwrap()
                .to_string()
                .contains("external script exceeds byte limit")
        );
    }
}
