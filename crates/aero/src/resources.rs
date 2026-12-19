//! Browser-owned fetch work. No DOM or VM references cross the worker boundary.
use anyhow::Result;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// The scheduler validates both fields before accepting any executable bytes.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct ResourceCompletion {
    pub id: u64,
    pub url: String,
    #[serde(with = "crate::protocol::base64_bytes")]
    pub bytes: Option<Vec<u8>>,
}

/// A loader starts independent requests without waiting for their results.
/// poll returns one completion without blocking; wait uses the loader's bounded
/// waiting policy. Cancelled ids must never be returned by a later poll/wait.
pub trait ResourceLoader {
    fn start(&mut self, id: u64, url: &str) -> Result<()>;
    /// Starts non-executable CSS/render input with the browser render byte cap.
    /// Providers with a per-request source cap override this entry point.
    fn start_render(&mut self, id: u64, url: &str) -> Result<()> {
        self.start(id, url)
    }
    fn poll(&mut self) -> Result<Option<ResourceCompletion>>;
    fn wait(&mut self) -> Result<ResourceCompletion>;
    /// Responsive providers override this with a bounded wait. The default
    /// preserves existing blocking providers; they cannot service timers while
    /// waiting. None means no completion arrived within the requested slice.
    fn wait_for(&mut self, _timeout: Duration) -> Result<Option<ResourceCompletion>> {
        self.wait().map(Some)
    }
    fn cancel(&mut self, id: u64);
    /// Compatibility path for borrowed, serial resource loading.
    fn blocking(&mut self, url: &str) -> Result<Option<Vec<u8>>>;
    fn supports_async(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourceKind {
    Script,
    Render,
}
impl ResourceKind {
    pub fn byte_limit(self) -> usize {
        match self {
            Self::Script => crate::parser::MAX_SCRIPT_BYTES,
            Self::Render => crate::subresource::MAX_RESOURCE_BYTES as usize,
        }
    }
    pub fn validate(self, bytes: &Option<Vec<u8>>) -> Result<()> {
        anyhow::ensure!(
            bytes
                .as_ref()
                .is_none_or(|bytes| bytes.len() <= self.byte_limit()),
            "{} exceeds byte limit",
            match self {
                Self::Script => "external script",
                Self::Render => "render resource",
            }
        );
        Ok(())
    }
}

/// Fetch threads shared by all pages. A request cancelled while running
/// (its page closed) keeps its worker until it ends, so a few slow servers
/// must not starve the next page.
const WORKERS: usize = 12;
const MAX_REQUESTS: usize = 512;
type Fetch = dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync;
type Completed = (u64, std::result::Result<ResourceCompletion, String>);
struct WorkQueue {
    state: Mutex<QueueState>,
    wake: Condvar,
}
struct QueueState {
    jobs: VecDeque<Job>,
    stopped: bool,
}
struct Job {
    id: u64,
    url: String,
    fetch: Arc<Fetch>,
    completed: mpsc::SyncSender<Completed>,
    on_complete: Option<Arc<dyn Fn() + Send + Sync>>,
    request: Arc<PendingRequest>,
    byte_limit: usize,
}
struct PendingRequest {
    cancelled: AtomicBool,
    count: Arc<AtomicUsize>,
}
impl Drop for PendingRequest {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::AcqRel);
    }
}
struct PoolInner {
    queue: Arc<WorkQueue>,
    count: Arc<AtomicUsize>,
    workers: Vec<JoinHandle<()>>,
}
impl Drop for PoolInner {
    fn drop(&mut self) {
        {
            // Change the predicate under the wait mutex; no worker can miss it.
            let mut state = self
                .queue
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.stopped = true;
            state.jobs.clear();
            self.queue.wake.notify_all();
        }
        for worker in self.workers.drain(..) {
            // A callback can retain the final pool owner. If it releases that
            // owner on a worker, this worker will exit at the stopped predicate
            // immediately after dropping its current job; it cannot join itself.
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

/// Browser-owned workers (`WORKERS`) shared across navigation-scoped loaders. Closing
/// one loader cancels its queue/results without joining running fetches. The last
/// pool/loader owner joins workers under the supplied fetch timeout policy.
/// At most 512 requests are retained across queued, running and pending results,
/// including cancelled fetches that have not returned yet.
#[derive(Clone)]
pub struct ThreadedResourcePool(Arc<PoolInner>);
impl Default for ThreadedResourcePool {
    fn default() -> Self {
        Self::new()
    }
}
impl ThreadedResourcePool {
    pub fn new() -> Self {
        let queue = Arc::new(WorkQueue {
            state: Mutex::new(QueueState {
                jobs: VecDeque::new(),
                stopped: false,
            }),
            wake: Condvar::new(),
        });
        let mut workers = Vec::new();
        for _ in 0..WORKERS {
            let queue = Arc::clone(&queue);
            workers.push(thread::spawn(move || {
                loop {
                    let job = {
                        let mut state = queue
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        while state.jobs.is_empty() && !state.stopped {
                            state = queue
                                .wake
                                .wait(state)
                                .unwrap_or_else(|e| e.into_inner());
                        }
                        if state.stopped {
                            break;
                        }
                        state.jobs.pop_front().expect("nonempty resource queue")
                    };
                    if job.request.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (job.fetch)(&job.url)
                    }));
                    let reply = match result {
                        Ok(bytes) => {
                            let kind = if job.byte_limit == ResourceKind::Script.byte_limit() {
                                ResourceKind::Script
                            } else {
                                ResourceKind::Render
                            };
                            // An oversized response is a failed load (the
                            // element fires `error`), not a failed page.
                            let bytes = match kind.validate(&bytes) {
                                Ok(()) => bytes,
                                Err(error) => {
                                    eprintln!("aero: {}: {error}", job.url);
                                    None
                                }
                            };
                            Ok(ResourceCompletion {
                                id: job.id,
                                url: job.url,
                                bytes,
                            })
                        }
                        Err(_) => Err("resource fetch worker panicked".into()),
                    };
                    // A closed document must not terminate a reusable worker. Drop
                    // disconnects its result receiver, also unblocking a full send.
                    if !job.request.cancelled.load(Ordering::Acquire)
                        && job.completed.send((job.id, reply)).is_ok()
                        && let Some(wake) = &job.on_complete
                    {
                        wake();
                    }
                }
            }));
        }
        Self(Arc::new(PoolInner {
            queue,
            count: Arc::new(AtomicUsize::new(0)),
            workers,
        }))
    }
    pub fn loader(
        &self,
        fetch: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> ThreadedResources {
        self.provider(fetch, ResourceKind::Script.byte_limit())
    }
    /// Render resources retain the browser's larger CSS/image/font byte cap.
    pub fn render_loader(
        &self,
        fetch: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> ThreadedResources {
        self.provider(fetch, crate::subresource::MAX_RESOURCE_BYTES as usize)
    }
    fn provider(
        &self,
        fetch: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static,
        byte_limit: usize,
    ) -> ThreadedResources {
        let (completed, completions) = mpsc::sync_channel(WORKERS);
        ThreadedResources {
            pool: self.clone(),
            fetch: Arc::new(fetch),
            completed,
            completions: Some(completions),
            on_complete: None,
            pending: HashMap::new(),
            byte_limit,
        }
    }
}

/// Browser/harness-side fetch provider with its own URL policy and result
/// channel. `new` owns a private pool and still joins on Drop; `pool.loader`
/// retains a shared pool so document retirement can return before running I/O.
pub struct ThreadedResources {
    pool: ThreadedResourcePool,
    fetch: Arc<Fetch>,
    completed: mpsc::SyncSender<Completed>,
    completions: Option<mpsc::Receiver<Completed>>,
    on_complete: Option<Arc<dyn Fn() + Send + Sync>>,
    pending: HashMap<u64, Arc<PendingRequest>>,
    byte_limit: usize,
}
impl ThreadedResources {
    pub fn new(fetch: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static) -> Self {
        ThreadedResourcePool::new().loader(fetch)
    }
    /// Registers a wakeup callback invoked whenever a non-cancelled resource
    /// completion is pushed to this loader's queue.
    pub fn with_wake(mut self, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.on_complete = Some(wake);
        self
    }
    fn accepted(&mut self, completion: Completed) -> Result<Option<ResourceCompletion>> {
        let (id, completion) = completion;
        if self.pending.remove(&id).is_none() {
            return Ok(None);
        }
        completion.map(Some).map_err(anyhow::Error::msg)
    }
}
impl ThreadedResources {
    fn start_bounded(&mut self, id: u64, url: &str, byte_limit: usize) -> Result<()> {
        anyhow::ensure!(
            self.pending.len() < MAX_REQUESTS,
            "pending resource count exceeds limit"
        );
        anyhow::ensure!(
            !self.pending.contains_key(&id),
            "duplicate resource request id"
        );
        let inner = &self.pool.0;
        inner
            .count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_REQUESTS).then_some(count + 1)
            })
            .map_err(|_| anyhow::anyhow!("shared resource request limit exceeded"))?;
        let request = Arc::new(PendingRequest {
            cancelled: AtomicBool::new(false),
            count: Arc::clone(&inner.count),
        });
        let mut state = inner
            .queue
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.pending.insert(id, Arc::clone(&request));
        state.jobs.push_back(Job {
            id,
            url: url.into(),
            fetch: Arc::clone(&self.fetch),
            completed: self.completed.clone(),
            on_complete: self.on_complete.clone(),
            request,
            byte_limit,
        });
        inner.queue.wake.notify_one();
        Ok(())
    }
}
impl ResourceLoader for ThreadedResources {
    fn start(&mut self, id: u64, url: &str) -> Result<()> {
        self.start_bounded(id, url, self.byte_limit)
    }
    fn start_render(&mut self, id: u64, url: &str) -> Result<()> {
        self.start_bounded(id, url, ResourceKind::Render.byte_limit())
    }
    fn poll(&mut self) -> Result<Option<ResourceCompletion>> {
        loop {
            match self
                .completions
                .as_ref()
                .expect("live resource loader")
                .try_recv()
            {
                Ok(reply) => {
                    if let Some(reply) = self.accepted(reply)? {
                        return Ok(Some(reply));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(mpsc::TryRecvError::Disconnected) => anyhow::bail!("resource workers closed"),
            }
        }
    }
    fn wait(&mut self) -> Result<ResourceCompletion> {
        self.wait_for(Duration::from_secs(35))?
            .ok_or_else(|| anyhow::anyhow!("resource completion timeout or closed channel"))
    }
    fn wait_for(&mut self, timeout: Duration) -> Result<Option<ResourceCompletion>> {
        let deadline = Instant::now() + timeout;
        loop {
            let reply = match self
                .completions
                .as_ref()
                .expect("live resource loader")
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(reply) => reply,
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    anyhow::bail!("resource workers closed")
                }
            };
            if let Some(reply) = self.accepted(reply)? {
                return Ok(Some(reply));
            }
        }
    }
    fn cancel(&mut self, id: u64) {
        if let Some(request) = self.pending.remove(&id) {
            request.cancelled.store(true, Ordering::Release);
            self.pool
                .0
                .queue
                .state
                .lock()
                .expect("resource queue poisoned")
                .jobs
                .retain(|job| !Arc::ptr_eq(&job.request, &request));
        }
    }
    fn blocking(&mut self, url: &str) -> Result<Option<Vec<u8>>> {
        Ok((self.fetch)(url))
    }
}
impl Drop for ThreadedResources {
    fn drop(&mut self) {
        for (_, request) in self.pending.drain() {
            request.cancelled.store(true, Ordering::Release);
        }
        self.pool
            .0
            .queue
            .state
            .lock()
            .expect("resource queue poisoned")
            .jobs
            .retain(|job| !job.request.cancelled.load(Ordering::Acquire));
        self.completions.take(); // Unblock bounded sends from retired documents.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_source_and_render_jobs_keep_distinct_caps_and_base64_transport() {
        let pool = ThreadedResourcePool::new();
        let mut loader = pool.loader(|_| Some(vec![255; crate::parser::MAX_SCRIPT_BYTES + 1]));
        loader.start_render(1, "style.css").unwrap();
        let completion = loader.wait().unwrap();
        assert_eq!(
            completion.bytes.as_ref().unwrap().len(),
            crate::parser::MAX_SCRIPT_BYTES + 1
        );
        let mut wire = Vec::new();
        crate::protocol::write_message(&mut wire, &completion).unwrap();
        assert!(
            wire.len() < (crate::parser::MAX_SCRIPT_BYTES + 1) / 3 * 4 + 4096,
            "source byte arrays should use bounded base64"
        );
        let decoded: ResourceCompletion =
            crate::protocol::read_message(&mut wire.as_slice()).unwrap();
        assert_eq!(decoded.bytes, completion.bytes);
        // An oversized script is unavailable, like a network error.
        loader.start(2, "script.js").unwrap();
        assert_eq!(loader.wait().unwrap().bytes, None);
    }
    #[test]
    fn shared_pool_retires_documents_without_exceeding_global_capacity_or_workers() {
        let pool = ThreadedResourcePool::new();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let (started, entered) = mpsc::channel();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let running = Arc::clone(&active);
        let maximum = Arc::clone(&peak);
        let mut old = pool.loader(move |url| {
            assert!(url.starts_with("old"), "document policy crossed: {url}");
            maximum.fetch_max(running.fetch_add(1, Ordering::AcqRel) + 1, Ordering::AcqRel);
            started.send(url.to_owned()).unwrap();
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            running.fetch_sub(1, Ordering::AcqRel);
            Some(vec![b' '; crate::parser::MAX_SCRIPT_BYTES + 1])
        });
        for id in 1..=WORKERS as u64 {
            old.start(id, "old-running").unwrap();
        }
        for _ in 0..WORKERS {
            entered.recv_timeout(Duration::from_secs(1)).unwrap();
        }
        for id in WORKERS as u64 + 1..=MAX_REQUESTS as u64 {
            old.start(id, "old-queued").unwrap();
        }
        let running = Arc::clone(&active);
        let maximum = Arc::clone(&peak);
        let mut fresh = pool.loader(move |url| {
            assert_eq!(url, "new-policy");
            maximum.fetch_max(running.fetch_add(1, Ordering::AcqRel) + 1, Ordering::AcqRel);
            running.fetch_sub(1, Ordering::AcqRel);
            Some(b"fresh".to_vec())
        });
        assert!(
            fresh
                .start(1, "new-policy")
                .unwrap_err()
                .to_string()
                .contains("shared resource request limit")
        );
        assert!(old.start(1, "old-running").is_err());
        let before = Instant::now();
        drop(old);
        assert!(
            before.elapsed() < Duration::from_millis(500),
            "document retirement joined live fetches"
        );
        assert_eq!(active.load(Ordering::Acquire), WORKERS);
        assert_eq!(pool.0.count.load(Ordering::Acquire), WORKERS);
        assert!(pool.0.queue.state.lock().unwrap().jobs.is_empty());
        fresh.start(1, "new-policy").unwrap();
        assert!(
            fresh.wait_for(Duration::from_millis(20)).unwrap().is_none(),
            "pool oversubscribed running fetches"
        );
        release.send(()).unwrap();
        let reply = fresh.wait_for(Duration::from_secs(1)).unwrap().unwrap();
        assert_eq!(reply.id, 1); // Same token in a new loader has a distinct channel.
        assert_eq!(reply.url, "new-policy");
        assert_eq!(reply.bytes.unwrap(), b"fresh");
        assert!(peak.load(Ordering::Acquire) <= WORKERS);
        for _ in 1..WORKERS {
            release.send(()).unwrap();
        }
        drop(fresh);
        drop(pool); // Last ownership still joins every worker.
        assert_eq!(active.load(Ordering::Acquire), 0);
        assert!(
            entered.try_recv().is_err(),
            "retired queued URLs were fetched"
        );
    }

    #[test]
    fn retired_full_result_channel_does_not_block_or_destroy_shared_workers() {
        let pool = ThreadedResourcePool::new();
        let (started, entered) = mpsc::channel();
        let mut old = pool.loader(move |_| {
            let _ = started.send(());
            Some(b"old".to_vec())
        });
        for id in 1..=WORKERS as u64 * 2 {
            old.start(id, "old").unwrap();
        }
        // A channel full of buffered results and every worker waiting to send.
        for _ in 0..WORKERS * 2 {
            entered.recv_timeout(Duration::from_secs(1)).unwrap();
        }
        drop(old);
        let (new_started, new_entered) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let mut fresh = pool.loader(move |_| {
            new_started.send(()).unwrap();
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Some(b"new".to_vec())
        });
        for id in 1..=WORKERS as u64 {
            fresh.start(id, "new").unwrap();
        }
        // Every worker must survive the retired sends, not just one.
        for _ in 0..WORKERS {
            new_entered.recv_timeout(Duration::from_secs(1)).unwrap();
        }
        for _ in 0..WORKERS {
            release.send(()).unwrap();
        }
        let mut ids = Vec::new();
        for _ in 0..WORKERS {
            let reply = fresh.wait_for(Duration::from_secs(1)).unwrap().unwrap();
            assert_eq!(reply.bytes.unwrap(), b"new");
            ids.push(reply.id);
        }
        ids.sort_unstable();
        assert_eq!(ids, (1..=WORKERS as u64).collect::<Vec<_>>());
    }

    #[test]
    fn final_pool_owner_released_by_callback_stops_without_joining_itself() {
        struct RetainedPool {
            pool: Option<ThreadedResourcePool>,
            dropped: mpsc::Sender<()>,
        }
        impl Drop for RetainedPool {
            fn drop(&mut self) {
                self.pool.take();
                self.dropped.send(()).unwrap();
            }
        }
        let pool = ThreadedResourcePool::new();
        let (dropped, observed) = mpsc::channel();
        let retained = RetainedPool {
            pool: Some(pool.clone()),
            dropped,
        };
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let (started, entered) = mpsc::channel();
        let mut loader = pool.loader(move |_| {
            let _keep = &retained;
            started.send(()).unwrap();
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            Some(b"done".to_vec())
        });
        loader.start(1, "owned-pool").unwrap();
        entered.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(loader);
        drop(pool);
        release.send(()).unwrap();
        observed.recv_timeout(Duration::from_secs(1)).unwrap();
    }

    #[test]
    fn timed_waits_wake_without_completion_and_ignore_cancelled_late_errors() {
        let (old_release, old_wait) = mpsc::channel();
        let (new_release, new_wait) = mpsc::channel();
        let old_wait = Mutex::new(old_wait);
        let new_wait = Mutex::new(new_wait);
        let (started, ready) = mpsc::channel();
        let mut resources = ThreadedResources::new(move |url| {
            started.send(url.to_owned()).unwrap();
            let gate = if url == "old" { &old_wait } else { &new_wait };
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            Some(if url == "old" {
                vec![b' '; crate::parser::MAX_SCRIPT_BYTES + 1]
            } else {
                b"fresh".to_vec()
            })
        });
        resources.start(1, "old").unwrap();
        assert_eq!(ready.recv_timeout(Duration::from_secs(2)).unwrap(), "old");
        assert!(
            resources
                .wait_for(Duration::from_millis(20))
                .unwrap()
                .is_none()
        );
        resources.cancel(1);
        resources.start(2, "new").unwrap();
        assert_eq!(ready.recv_timeout(Duration::from_secs(2)).unwrap(), "new");
        old_release.send(()).unwrap();
        let before = Instant::now();
        assert!(
            resources
                .wait_for(Duration::from_millis(50))
                .unwrap()
                .is_none()
        );
        assert!(
            before.elapsed() < Duration::from_millis(500),
            "short resource wait blocked behind fetch"
        );
        new_release.send(()).unwrap();
        let reply = resources.wait_for(Duration::from_secs(1)).unwrap().unwrap();
        assert_eq!(reply.id, 2);
        assert_eq!(reply.bytes.unwrap(), b"fresh");
    }
    #[test]
    fn independent_fetches_complete_without_waiting_for_the_first_request() {
        let (ready, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let mut resources = ThreadedResources::new(move |url| {
            if url == "slow" {
                wait.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap();
                thread::sleep(Duration::from_millis(100));
            } else {
                ready.send(()).unwrap();
            }
            Some(url.as_bytes().to_vec())
        });
        resources.start(1, "slow").unwrap();
        resources.start(2, "fast").unwrap();
        let first = resources.wait().unwrap();
        assert_eq!(first.id, 2);
        assert_eq!(first.bytes.unwrap(), b"fast");
        let second = resources.wait().unwrap();
        assert_eq!(second.id, 1);
        assert_eq!(second.bytes.unwrap(), b"slow");
    }
}
