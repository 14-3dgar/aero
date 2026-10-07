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
    node: NodeId,
    url: Option<String>,
    schedule: Schedule,
    source: Option<Source>,
}

pub(super) struct Scheduler<'a> {
    pub loader: Option<&'a mut dyn ResourceLoader>,
    entries: HashMap<u64, Entry>,
    styles: HashMap<u64, String>,
    style_urls: HashSet<String>,
    style_ready: VecDeque<Resource>,
    ordered: VecDeque<u64>,
    deferred: VecDeque<u64>,
    asynchronous: VecDeque<u64>,
    total_bytes: usize,
    style_bytes: usize,
    wait_deadline: Option<Instant>,
}
impl<'a> Scheduler<'a> {
    pub fn new(loader: Option<&'a mut dyn ResourceLoader>) -> Self {
        Self {
            loader,
            entries: HashMap::new(),
            styles: HashMap::new(),
            style_urls: HashSet::new(),
            style_ready: VecDeque::new(),
            ordered: VecDeque::new(),
            deferred: VecDeque::new(),
            asynchronous: VecDeque::new(),
            total_bytes: 0,
            style_bytes: 0,
            wait_deadline: None,
        }
    }
    pub fn start_styles(&mut self, urls: Vec<String>) -> Result<()> {
        for url in urls {
            if self.style_urls.contains(&url) {
                continue;
            }
            anyhow::ensure!(
                self.style_urls.len() < loading::MAX_SCRIPT_RESOURCES,
                "stylesheet resource count exceeds limit"
            );
            let id = NEXT_REQUEST
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .map_err(|_| anyhow::anyhow!("resource request ids exhausted"))?;
            self.loader
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("stylesheet loader unavailable"))?
                .start_render(id, &url)?;
            self.style_urls.insert(url.clone());
            self.styles.insert(id, url);
        }
        Ok(())
    }
    pub fn retain_styles(&mut self, active: &HashSet<String>) {
        let retired: Vec<_> = self
            .styles
            .iter()
            .filter(|(_, url)| !active.contains(*url))
            .map(|(id, _)| *id)
            .collect();
        for id in retired {
            let url = self.styles.remove(&id).unwrap();
            self.style_urls.remove(&url);
            if let Some(loader) = self.loader.as_deref_mut() {
                loader.cancel(id);
            }
        }
    }

    pub fn take_style(&mut self) -> Option<Resource> {
        self.style_ready.pop_front()
    }
    pub fn styles_pending(&self) -> bool {
        !self.styles.is_empty() || !self.style_ready.is_empty()
    }
    pub fn start(&mut self, node: NodeId, url: Option<String>, schedule: Schedule) -> Result<u64> {
        let id = NEXT_REQUEST
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| anyhow::anyhow!("resource request ids exhausted"))?;
        anyhow::ensure!(
            self.entries.len() < loading::MAX_SCRIPT_RESOURCES,
            "pending script count exceeds limit"
        );
        self.entries.insert(
            id,
            Entry {
                node,
                url: url.clone(),
                schedule,
                source: None,
            },
        );
        match schedule {
            Schedule::Ordered => self.ordered.push_back(id),
            Schedule::Deferred => self.deferred.push_back(id),
            _ => {}
        }
        match (url, self.loader.as_deref_mut()) {
            (Some(url), Some(loader)) => loader.start(id, &url)?,
            (url, _) => {
                let source = if self.loader.is_none() {
                    Source::unavailable(node)
                } else {
                    loading::decoded_external(node, url, None, &mut self.total_bytes)?
                };
                self.entries.get_mut(&id).unwrap().source = Some(source);
                if schedule == Schedule::Async {
                    self.asynchronous.push_back(id);
                }
            }
        }
        Ok(id)
    }
    fn complete(&mut self, reply: ResourceCompletion) -> Result<()> {
        if let Some(url) = self.styles.get(&reply.id) {
            anyhow::ensure!(url == &reply.url, "stylesheet completion URL mismatch");
            ResourceKind::Render.validate(&reply.bytes)?;
            let next_bytes = self
                .style_bytes
                .checked_add(reply.bytes.as_ref().map_or(0, Vec::len))
                .ok_or_else(|| anyhow::anyhow!("stylesheet byte budget exhausted"))?;
            anyhow::ensure!(
                next_bytes <= super::view::MAX_VIEW_BYTES,
                "stylesheets exceed cumulative byte limit"
            );
            self.style_bytes = next_bytes;
            self.styles.remove(&reply.id);
            self.style_ready.push_back(Resource {
                url: reply.url,
                bytes: reply.bytes,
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
        entry.source = Some(loading::decoded_external(
            entry.node,
            entry.url.clone(),
            reply.bytes,
            &mut self.total_bytes,
        )?);
        if entry.schedule == Schedule::Async {
            self.asynchronous.push_back(reply.id);
        }
        self.wait_deadline = None;
        Ok(())
    }
    pub fn poll(&mut self) -> Result<()> {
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
        let deadline = self.wait_deadline.unwrap();
        let loader = self
            .loader
            .as_deref_mut()
            .ok_or_else(|| anyhow::anyhow!("no pending resource loader"))?;
        if let Some(reply) = loader.wait_for(timeout.min(remaining))? {
            self.complete(reply)?;
            return Ok(true);
        }
        anyhow::ensure!(Instant::now() < deadline, "resource completion timeout");
        Ok(false)
    }
    /// Nonblocking host turns share the same completion deadline as wait slices.
    pub fn wait_remaining(&mut self) -> Result<Duration> {
        let deadline = *self
            .wait_deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(35));
        let remaining = deadline.saturating_duration_since(Instant::now());
        anyhow::ensure!(!remaining.is_zero(), "resource completion timeout");
        Ok(remaining)
    }
    pub fn take(&mut self, id: u64) -> Option<Source> {
        self.entries.get(&id)?.source.as_ref()?;
        self.entries.remove(&id)?.source
    }
    pub fn ready_task(&mut self) -> Option<Source> {
        if let Some(id) = self.asynchronous.pop_front() {
            return self.take(id);
        }
        let id = *self.ordered.front()?;
        let source = self.take(id)?;
        self.ordered.pop_front();
        Some(source)
    }
    pub fn deferred_front(&self) -> Option<u64> {
        self.deferred.front().copied()
    }
    pub fn take_deferred(&mut self) -> Option<Source> {
        let id = self.deferred_front()?;
        let source = self.take(id)?;
        self.deferred.pop_front();
        Some(source)
    }
    pub fn pending(&self) -> bool {
        !self.entries.is_empty() || self.styles_pending()
    }
}
impl Drop for Scheduler<'_> {
    fn drop(&mut self) {
        if let Some(loader) = self.loader.as_deref_mut() {
            for id in self.entries.keys().chain(self.styles.keys()) {
                loader.cancel(*id);
            }
        }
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
            .start_styles(vec!["shared.css".into(), "removed.css".into()])
            .unwrap();
        let old = *scheduler
            .styles
            .iter()
            .find(|(_, url)| url.as_str() == "removed.css")
            .unwrap()
            .0;
        let shared = *scheduler
            .styles
            .iter()
            .find(|(_, url)| url.as_str() == "shared.css")
            .unwrap()
            .0;
        scheduler.retain_styles(&HashSet::from(["shared.css".into()]));
        assert_eq!(scheduler.styles.len(), 1);
        assert!(scheduler.styles.contains_key(&shared));
        assert!(scheduler.complete(reply(old, "removed.css")).is_err());
        scheduler.start_styles(vec!["removed.css".into()]).unwrap();
        let fresh = *scheduler
            .styles
            .iter()
            .find(|(_, url)| url.as_str() == "removed.css")
            .unwrap()
            .0;
        assert_ne!(old, fresh);
        scheduler.complete(reply(fresh, "removed.css")).unwrap();
        assert_eq!(scheduler.take_style().unwrap().url, "removed.css");
        drop(scheduler);
        assert_eq!(loader.cancelled, vec![old, shared]);
    }

    #[test]
    fn styles_never_become_sources_and_validate_tokens_before_supply() {
        let mut loader = Loader::default();
        let mut scheduler = Scheduler::new(Some(&mut loader));
        scheduler
            .start_styles(vec!["style.css".into(), "style.css".into()])
            .unwrap();
        let id = *scheduler.styles.keys().next().unwrap();
        assert_eq!(scheduler.styles.len(), 1);
        assert!(scheduler.complete(reply(id, "wrong.css")).is_err());
        assert!(scheduler.complete(reply(id + 1, "style.css")).is_err());
        assert!(scheduler.styles_pending());
        assert!(scheduler.ready_task().is_none());
        scheduler.style_bytes = super::super::view::MAX_VIEW_BYTES;
        assert!(scheduler.complete(reply(id, "style.css")).is_err());
        assert!(scheduler.styles.contains_key(&id));
        assert!(scheduler.style_ready.is_empty());
        scheduler.style_bytes = 0;
        scheduler
            .complete(ResourceCompletion {
                id,
                url: "style.css".into(),
                bytes: Some(vec![b' '; crate::parser::MAX_HTML_BYTES + 1]),
            })
            .unwrap();
        assert!(scheduler.complete(reply(id, "style.css")).is_err());
        assert!(scheduler.ready_task().is_none());
        assert_eq!(
            scheduler.take_style().unwrap().bytes.unwrap().len(),
            crate::parser::MAX_HTML_BYTES + 1
        );
        assert!(!scheduler.pending());
        scheduler
            .start_styles(vec!["style.css".into(), "import.css".into()])
            .unwrap();
        let import = *scheduler.styles.keys().next().unwrap();
        drop(scheduler);
        assert_eq!(loader.requests.len(), 2);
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
        scheduler.wait_deadline = Some(Instant::now() - Duration::from_secs(1));
        assert!(
            scheduler
                .wait_for(Duration::ZERO)
                .unwrap_err()
                .to_string()
                .contains("timeout")
        );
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
        assert!(scheduler.take_deferred().is_none());
        assert_eq!(scheduler.take(ids[6].0).unwrap().code, "blocking");
        scheduler.complete(reply(ids[0].0, ids[0].1)).unwrap();
        assert_eq!(scheduler.ready_task().unwrap().code, "ordered1");
        assert_eq!(scheduler.ready_task().unwrap().code, "ordered2");
        scheduler.complete(reply(ids[4].0, ids[4].1)).unwrap();
        assert_eq!(scheduler.take_deferred().unwrap().code, "deferred1");
        assert_eq!(scheduler.take_deferred().unwrap().code, "deferred2");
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
