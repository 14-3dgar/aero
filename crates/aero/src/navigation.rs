//! Browser-owned whole-document loading with wakeable navigation retirement.
//! No DOM, VM, or window references enter fetch workers. Cancellation retires
//! delivery/waiters; the supplied fetch policy still bounds already-running I/O.
use anyhow::{Result, bail, ensure};
use std::{
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

const WORKERS: usize = 2;
type Fetch = dyn Fn(&str) -> Result<LoadedDocument> + Send + Sync;

#[derive(Debug)]
pub struct LoadedDocument {
    pub html: Vec<u8>,
    pub url: String,
}

impl LoadedDocument {
    pub fn from_response(response: crate::net::Response) -> Result<Self> {
        ensure!(
            response.body.len() <= crate::parser::MAX_HTML_BYTES,
            "HTML exceeds input size limit"
        );
        if let Some(mime) = response.mime_type.as_deref() {
            ensure!(
                matches!(mime, "text/html" | "application/xhtml+xml" | "text/plain"),
                "cannot display {mime} documents"
            );
        }
        let document = Self {
            html: crate::net::decode_html(&response.body, response.charset.as_deref()),
            url: response.url,
        };
        document.validate()?;
        Ok(document)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.html.len() <= crate::parser::MAX_HTML_BYTES,
            "HTML exceeds input size limit"
        );
        ensure!(
            crate::net::is_network_url(&self.url),
            "invalid document response URL"
        );
        Ok(())
    }
}

enum Delivery {
    Pending,
    Ready(std::result::Result<Arc<LoadedDocument>, Arc<str>>),
    Cancelled,
}
struct LoadState {
    delivery: Mutex<Delivery>,
    wake: Condvar,
}

/// Clones share one navigation result, including failures, without refetching.
/// Retired requests wake all waiters and can never publish a later response.
#[derive(Clone)]
pub struct DocumentLoad {
    epoch: u64,
    state: Arc<LoadState>,
}
impl DocumentLoad {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn poll(&self) -> Result<Option<Arc<LoadedDocument>>> {
        Self::result(
            &self
                .state
                .delivery
                .lock()
                .expect("document result poisoned"),
        )
    }
    pub fn wait(&self) -> Result<Arc<LoadedDocument>> {
        let mut delivery = self
            .state
            .delivery
            .lock()
            .expect("document result poisoned");
        while matches!(*delivery, Delivery::Pending) {
            delivery = self
                .state
                .wake
                .wait(delivery)
                .expect("document result poisoned");
        }
        Ok(Self::result(&delivery)?.expect("terminal document result"))
    }
    fn result(delivery: &Delivery) -> Result<Option<Arc<LoadedDocument>>> {
        match delivery {
            Delivery::Pending => Ok(None),
            Delivery::Ready(Ok(document)) => Ok(Some(Arc::clone(document))),
            Delivery::Ready(Err(error)) => bail!("{error}"),
            Delivery::Cancelled => bail!("navigation cancelled"),
        }
    }
    fn cancel(&self) {
        *self
            .state
            .delivery
            .lock()
            .expect("document result poisoned") = Delivery::Cancelled;
        self.state.wake.notify_all();
    }
    fn publish(&self, result: Result<LoadedDocument>) {
        let mut delivery = self
            .state
            .delivery
            .lock()
            .expect("document result poisoned");
        if matches!(*delivery, Delivery::Pending) {
            *delivery = Delivery::Ready(
                result
                    .map(Arc::new)
                    .map_err(|e| Arc::from(format!("{e:#}"))),
            );
            self.state.wake.notify_all();
        }
    }
}
struct Job {
    url: String,
    load: DocumentLoad,
}
struct QueueState {
    epoch: u64,
    current: Option<DocumentLoad>,
    queued: Option<Job>,
    stopped: bool,
}
struct Queue {
    state: Mutex<QueueState>,
    wake: Condvar,
}
struct Inner {
    queue: Arc<Queue>,
    workers: Vec<JoinHandle<()>>,
}
impl Drop for Inner {
    fn drop(&mut self) {
        {
            let mut state = self.queue.state.lock().expect("document queue poisoned");
            state.stopped = true;
            if let Some(load) = state.current.take() {
                load.cancel();
            }
            state.queued.take();
            self.queue.wake.notify_all();
        }
        for worker in self.workers.drain(..) {
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

/// Two fixed fetch workers and one replaceable queued navigation. Running old
/// requests never hold cache/queue locks across I/O. A new epoch wakes retired
/// waiters immediately, including when both workers are occupied. Final loader
/// ownership joins workers under the callback's timeout policy.
#[derive(Clone)]
pub struct NavigationLoader(Arc<Inner>);
impl NavigationLoader {
    pub fn http(fetcher: Arc<crate::net::Fetcher>) -> Self {
        Self::new(move |url| {
            LoadedDocument::from_response(match crate::net::HttpRequest::decode(url) {
                Some(request) => fetcher.send(&request)?,
                None => fetcher.fetch(url)?,
            })
        })
    }
    pub fn new(fetch: impl Fn(&str) -> Result<LoadedDocument> + Send + Sync + 'static) -> Self {
        let fetch: Arc<Fetch> = Arc::new(fetch);
        let queue = Arc::new(Queue {
            state: Mutex::new(QueueState {
                epoch: 0,
                current: None,
                queued: None,
                stopped: false,
            }),
            wake: Condvar::new(),
        });
        let mut workers = Vec::new();
        for _ in 0..WORKERS {
            let queue = Arc::clone(&queue);
            let fetch = Arc::clone(&fetch);
            workers.push(thread::spawn(move || {
                loop {
                    let job = {
                        let mut state = queue.state.lock().expect("document queue poisoned");
                        while state.queued.is_none() && !state.stopped {
                            state = queue.wake.wait(state).expect("document queue poisoned");
                        }
                        if state.stopped {
                            break;
                        }
                        state.queued.take().expect("queued document")
                    };
                    if job.load.poll().is_err() {
                        continue;
                    }
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetch(&job.url)))
                            .unwrap_or_else(|_| {
                                Err(anyhow::anyhow!("document fetch worker panicked"))
                            })
                            .and_then(|document| {
                                document.validate()?;
                                Ok(document)
                            });
                    job.load.publish(result);
                }
            }));
        }
        Self(Arc::new(Inner { queue, workers }))
    }
    /// Must be called by the browser before dispatching frame work. None retires
    /// web delivery for a local-file navigation; epochs cannot move backwards.
    pub fn navigate(&self, epoch: u64, url: Option<&str>) -> Result<Option<DocumentLoad>> {
        if let Some(url) = url {
            ensure!(
                crate::net::is_network_url(url),
                "document URL must be HTTP(S)"
            );
        }
        let mut state = self.0.queue.state.lock().expect("document queue poisoned");
        ensure!(epoch > state.epoch, "stale navigation epoch");
        if let Some(old) = state.current.take() {
            old.cancel();
        }
        state.queued.take();
        state.epoch = epoch;
        let Some(url) = url else {
            return Ok(None);
        };
        let load = DocumentLoad {
            epoch,
            state: Arc::new(LoadState {
                delivery: Mutex::new(Delivery::Pending),
                wake: Condvar::new(),
            }),
        };
        state.current = Some(load.clone());
        state.queued = Some(Job {
            url: url.into(),
            load: load.clone(),
        });
        self.0.queue.wake.notify_one();
        Ok(Some(load))
    }
    pub fn is_current(&self, epoch: u64) -> bool {
        self.0
            .queue
            .state
            .lock()
            .expect("document queue poisoned")
            .epoch
            == epoch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::Duration,
    };

    #[test]
    fn navigation_wakes_retired_waiters_and_keeps_only_latest_bounded_work() {
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let (started, entered) = mpsc::channel();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let ended = Arc::new(AtomicUsize::new(0));
        let running = Arc::clone(&active);
        let maximum = Arc::clone(&peak);
        let finished = Arc::clone(&ended);
        let loader = NavigationLoader::new(move |url| {
            maximum.fetch_max(running.fetch_add(1, Ordering::AcqRel) + 1, Ordering::AcqRel);
            started.send(url.to_owned()).unwrap();
            if url.contains("slow") {
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                finished.fetch_add(1, Ordering::AcqRel);
            }
            running.fetch_sub(1, Ordering::AcqRel);
            Ok(LoadedDocument {
                html: url.as_bytes().to_vec(),
                url: url.into(),
            })
        });
        let first = loader
            .navigate(1, Some("http://fixture/slow-first"))
            .unwrap()
            .unwrap();
        assert_eq!(
            entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "http://fixture/slow-first"
        );
        let waiter = first.clone();
        let (woke, waiting) = mpsc::channel();
        let wait = thread::spawn(move || {
            woke.send(waiter.wait().unwrap_err().to_string()).unwrap();
        });
        let second = loader
            .navigate(2, Some("http://fixture/slow-second"))
            .unwrap()
            .unwrap();
        assert_eq!(
            waiting.recv_timeout(Duration::from_secs(1)).unwrap(),
            "navigation cancelled"
        );
        wait.join().unwrap();
        assert_eq!(
            entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "http://fixture/slow-second"
        );
        assert_eq!(ended.load(Ordering::Acquire), 0);
        for epoch in 3..=100 {
            let load = loader
                .navigate(epoch, Some("http://fixture/replaced-queue"))
                .unwrap()
                .unwrap();
            assert!(load.poll().unwrap().is_none());
            if epoch < 100 {
                assert!(loader.is_current(epoch));
            }
        }
        assert!(second.poll().unwrap_err().to_string().contains("cancelled"));
        assert_eq!(
            loader
                .0
                .queue
                .state
                .lock()
                .unwrap()
                .queued
                .as_ref()
                .unwrap()
                .load
                .epoch(),
            100
        );
        assert!(loader.navigate(99, Some("http://fixture/stale")).is_err());
        assert!(loader.navigate(101, Some("file:///outside")).is_err());
        assert!(loader.is_current(100));
        assert!(loader.navigate(101, None).unwrap().is_none());
        assert!(loader.0.queue.state.lock().unwrap().queued.is_none());
        let latest = loader
            .navigate(102, Some("http://fixture/fresh"))
            .unwrap()
            .unwrap();
        release.send(()).unwrap();
        let response = latest.wait().unwrap();
        assert_eq!(response.url, "http://fixture/fresh");
        assert!(Arc::ptr_eq(&response, &latest.wait().unwrap()));
        assert!(Arc::ptr_eq(&response, &latest.poll().unwrap().unwrap()));
        assert_eq!(
            entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "http://fixture/fresh"
        );
        assert_eq!(ended.load(Ordering::Acquire), 1);
        let reload = loader
            .navigate(103, Some("http://fixture/fresh"))
            .unwrap()
            .unwrap();
        assert_eq!(reload.wait().unwrap().url, "http://fixture/fresh");
        assert!(latest.poll().is_err());
        assert_eq!(
            entered.recv_timeout(Duration::from_secs(1)).unwrap(),
            "http://fixture/fresh"
        );
        assert!(peak.load(Ordering::Acquire) <= WORKERS);
        release.send(()).unwrap();
        drop(loader);
        assert_eq!(ended.load(Ordering::Acquire), 2);
        assert_eq!(active.load(Ordering::Acquire), 0);
        assert!(
            entered.try_recv().is_err(),
            "superseded queued URLs were fetched"
        );
        assert!(
            reload.poll().is_err(),
            "final owner did not retire result handles"
        );
    }

    #[test]
    fn failures_are_cached_and_workers_recover_with_validated_documents() {
        let count = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::clone(&count);
        let loader = NavigationLoader::new(move |url| {
            attempts.fetch_add(1, Ordering::AcqRel);
            match url {
                "http://fixture/panic" => panic!("fixture failure"),
                "http://fixture/large" => Ok(LoadedDocument {
                    html: vec![0; crate::parser::MAX_HTML_BYTES + 1],
                    url: url.into(),
                }),
                "http://fixture/invalid" => Ok(LoadedDocument {
                    html: Vec::new(),
                    url: "file:///privileged".into(),
                }),
                _ => Ok(LoadedDocument {
                    html: b"<body>recovered".to_vec(),
                    url: url.into(),
                }),
            }
        });
        for (epoch, url, message) in [
            (1, "panic", "worker panicked"),
            (2, "large", "size limit"),
            (3, "invalid", "response URL"),
        ] {
            let load = loader
                .navigate(epoch, Some(&format!("http://fixture/{url}")))
                .unwrap()
                .unwrap();
            assert!(load.wait().unwrap_err().to_string().contains(message));
            assert!(load.wait().unwrap_err().to_string().contains(message));
            assert_eq!(count.load(Ordering::Acquire), epoch as usize);
        }
        let load = loader
            .navigate(4, Some("http://fixture/good"))
            .unwrap()
            .unwrap();
        assert_eq!(load.wait().unwrap().html, b"<body>recovered");
        assert_eq!(count.load(Ordering::Acquire), 4);
    }

    #[test]
    fn response_validation_preserves_charset_and_supported_error_documents() {
        let response = |mime: &str| crate::net::Response {
            url: "http://fixture/final".into(),
            status: 404,
            mime_type: Some(mime.into()),
            charset: Some("windows-1252".into()),
            body: b"<body>caf\xe9".to_vec(),
            status_text: String::new(),
            headers: Vec::new(),
            redirected: false,
        };
        assert_eq!(
            LoadedDocument::from_response(response("text/html"))
                .unwrap()
                .html,
            "<body>café".as_bytes()
        );
        assert!(
            LoadedDocument::from_response(response("image/png"))
                .unwrap_err()
                .to_string()
                .contains("cannot display")
        );
    }
}
