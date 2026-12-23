//! Downloads: navigation responses saved as files. Each streams to the
//! downloads directory on a thread of its own (no size or time limit),
//! with progress the window shows until a while after it ends.
use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// How long a download stays listed after it ended.
pub(super) const SHOWN_AFTER: Duration = Duration::from_secs(8);
/// How often a running download repaints the window.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq)]
pub(super) enum State {
    Running,
    Done(PathBuf),
    Failed(String),
    Canceled,
}

pub(super) struct Progress {
    pub name: String,
    pub size: Option<u64>,
    received: AtomicU64,
    cancel: AtomicBool,
    /// The state, and when it ended.
    state: Mutex<(State, Option<Instant>)>,
}

impl Progress {
    pub fn state(&self) -> State {
        self.state
            .lock()
            .map(|s| s.0.clone())
            .unwrap_or(State::Canceled)
    }

    #[allow(dead_code)]
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub fn path(&self) -> Option<PathBuf> {
        match self.state() {
            State::Done(path) => Some(path),
            _ => None,
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// Still worth listing: running, or ended a short while ago.
    pub fn shown(&self) -> bool {
        self.state
            .lock()
            .map(|s| s.1.is_none_or(|ended| ended.elapsed() < SHOWN_AFTER))
            .unwrap_or(false)
    }

    /// What the list says about it.
    pub fn summary(&self) -> String {
        match self.state() {
            State::Running => {
                let received = self.received.load(Ordering::Acquire);
                match self.size {
                    Some(size) if size > 0 => format!(
                        "{}: {} of {}",
                        self.name,
                        byte_size(received),
                        byte_size(size)
                    ),
                    _ => format!("{}: {}", self.name, byte_size(received)),
                }
            }
            State::Done(path) => format!(
                "Downloaded {}",
                path.file_name()
                    .map_or(path.as_os_str(), |name| name)
                    .display()
            ),
            State::Failed(error) => format!("Download of {} failed: {error}", self.name),
            State::Canceled => format!("Download of {} canceled", self.name),
        }
    }

    /// The share received, when the size is known.
    pub fn fraction(&self) -> Option<f32> {
        let size = self.size.filter(|size| *size > 0)?;
        Some((self.received.load(Ordering::Acquire) as f64 / size as f64).min(1.) as f32)
    }

    fn end(&self, state: State) {
        if let Ok(mut s) = self.state.lock() {
            *s = (state, Some(Instant::now()));
        }
    }
}

/// "12.3 MB"
pub(super) fn byte_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} kB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

/// Persisted completed download record in `<profile>/downloads.json`.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Record {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub finished_at: u64,
}

#[allow(dead_code)]
const MAX_RECORDS: usize = 200;

/// Persistent list of finished downloads (newest last on disk).
#[allow(dead_code)]
pub(super) struct DownloadHistory {
    path: Option<PathBuf>,
    pub(super) list: Vec<Record>,
}

#[allow(dead_code)]
impl DownloadHistory {
    pub(super) fn profile() -> Self {
        Self::load(aero::profile::directory().map(|dir| dir.join("downloads.json")))
    }

    pub(super) fn load(path: Option<PathBuf>) -> Self {
        let list = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, list }
    }

    pub(super) fn record(&mut self, name: String, path: PathBuf, size: u64) {
        let finished_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.list.push(Record {
            name,
            path,
            size,
            finished_at,
        });
        if self.list.len() > MAX_RECORDS {
            let excess = self.list.len() - MAX_RECORDS;
            self.list.drain(..excess);
        }
        self.save();
    }

    pub(super) fn remove(&mut self, path: &std::path::Path) -> bool {
        let before = self.list.len();
        self.list.retain(|entry| entry.path != path);
        if self.list.len() != before {
            self.save();
            true
        } else {
            false
        }
    }

    pub(super) fn clear(&mut self) {
        if !self.list.is_empty() {
            self.list.clear();
            self.save();
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        let written = serde_json::to_vec_pretty(&self.list)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&tmp, bytes))
            .and_then(|()| std::fs::rename(&tmp, path));
        if let Err(error) = written {
            eprintln!("aero: cannot save downloads {}: {error}", path.display());
        }
    }
}

/// Opens a file or folder with the desktop environment (`xdg-open`).
#[allow(dead_code)]
pub(super) fn open_with_system(path: &std::path::Path) {
    let _ = std::process::Command::new("xdg-open")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Downloads an `http:`/`https:` (or `data:`) URL in the background, streaming
/// straight to the downloads directory using `fetcher`.
#[cfg(feature = "script")]
pub(super) fn start_url(
    url: String,
    suggested_name: String,
    fetcher: Arc<aero::net::Fetcher>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Arc<Progress> {
    let fallback_name = if !suggested_name.trim().is_empty() {
        aero::navigation::safe_file_name(&suggested_name)
    } else {
        aero::navigation::safe_file_name(
            url::Url::parse(&url)
                .ok()
                .and_then(|parsed| {
                    parsed
                        .path_segments()?
                        .rev()
                        .find(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .as_deref()
                .unwrap_or("download"),
        )
    };
    let progress = Arc::new(Progress {
        name: fallback_name,
        size: None,
        received: AtomicU64::new(0),
        cancel: AtomicBool::new(false),
        state: Mutex::new((State::Running, None)),
    });
    let shared = Arc::clone(&progress);
    let spawned = std::thread::Builder::new()
        .name("aero-download-url".into())
        .spawn(move || {
            let state = match url.strip_prefix("data:") {
                Some(_) => match aero::subresource::decode_data_url(&url) {
                    Some(bytes) => save(&shared, Box::new(std::io::Cursor::new(bytes)), &*wake),
                    None => State::Failed("invalid data URL".into()),
                },
                None => match url::Url::parse(&url) {
                    Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => {
                        match fetcher.navigate(&url, None) {
                            Ok(response) if response.status < 400 => {
                                let body: Box<dyn Read + Send> = match response.pending {
                                    Some(pending) => Box::new(pending.into_reader()),
                                    None => Box::new(std::io::Cursor::new(response.body)),
                                };
                                save(&shared, body, &*wake)
                            }
                            Ok(response) => State::Failed(format!("HTTP {}", response.status)),
                            Err(error) => State::Failed(format!("{error:#}")),
                        }
                    }
                    _ => State::Failed("unsupported download URL".into()),
                },
            };
            shared.end(state);
            wake();
        });
    if let Err(error) = spawned {
        progress.end(State::Failed(error.to_string()));
    }
    progress
}

/// Saves `body` as `name` in the downloads directory, on a new thread.
/// `wake` repaints the window as it progresses and when it ends.
pub(super) fn start(
    name: String,
    size: Option<u64>,
    body: Box<dyn Read + Send>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Arc<Progress> {
    let progress = Arc::new(Progress {
        name,
        size,
        received: AtomicU64::new(0),
        cancel: AtomicBool::new(false),
        state: Mutex::new((State::Running, None)),
    });
    let shared = Arc::clone(&progress);
    let spawned = std::thread::Builder::new()
        .name("aero-download".into())
        .spawn(move || {
            let state = save(&shared, body, &*wake);
            shared.end(state);
            wake();
        });
    if let Err(error) = spawned {
        progress.end(State::Failed(error.to_string()));
    }
    progress
}

fn save(progress: &Progress, mut body: Box<dyn Read + Send>, wake: &dyn Fn()) -> State {
    let (mut file, path) = match create(&progress.name) {
        Ok(created) => created,
        Err(error) => return State::Failed(format!("{error:#}")),
    };
    let mut buffer = vec![0; 64 * 1024];
    let mut woken = Instant::now();
    let outcome = loop {
        if progress.cancel.load(Ordering::Acquire) {
            break Err(None);
        }
        let read = match body.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => break Err(Some(error.to_string())),
        };
        if let Err(error) = file.write_all(&buffer[..read]) {
            break Err(Some(error.to_string()));
        }
        progress.received.fetch_add(read as u64, Ordering::AcqRel);
        if woken.elapsed() >= PROGRESS_INTERVAL {
            woken = Instant::now();
            wake();
        }
    };
    let outcome = outcome.and_then(|()| file.sync_all().map_err(|e| Some(e.to_string())));
    match outcome {
        Ok(()) => State::Done(path),
        Err(error) => {
            // A partial file is not the download.
            drop(file);
            let _ = std::fs::remove_file(&path);
            error.map_or(State::Canceled, State::Failed)
        }
    }
}

/// The directory downloads go to: the XDG download directory, else
/// ~/Downloads.
fn directory() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    std::fs::read_to_string(config.join("user-dirs.dirs"))
        .ok()
        .and_then(|dirs| {
            dirs.lines().find_map(|line| {
                let value = line
                    .trim()
                    .strip_prefix("XDG_DOWNLOAD_DIR=")?
                    .trim_matches('"');
                Some(match value.strip_prefix("$HOME") {
                    Some(rest) => home.join(rest.trim_start_matches('/')),
                    None => PathBuf::from(value),
                })
            })
        })
        .unwrap_or_else(|| home.join("Downloads"))
}

/// Creates a file for a download under a name not taken yet ("name (1).ext").
fn create(name: &str) -> anyhow::Result<(std::fs::File, PathBuf)> {
    let directory = directory();
    std::fs::create_dir_all(&directory)?;
    let path = std::path::Path::new(name);
    let stem = path
        .file_stem()
        .map_or_else(|| name.to_owned(), |s| s.to_string_lossy().into());
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()));
    for n in 0..1000 {
        let candidate = if n == 0 {
            directory.join(name)
        } else {
            directory.join(format!(
                "{stem} ({n}){}",
                extension.as_deref().unwrap_or("")
            ))
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((file, candidate)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("too many files named {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_stream_to_a_new_file_and_cancel_cleanly() {
        let directory = std::env::temp_dir().join(format!("aero-downloads-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        // SAFETY: tests in this module run serially on their own variable.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &directory) };
        std::fs::write(
            directory.join("user-dirs.dirs"),
            format!("XDG_DOWNLOAD_DIR=\"{}\"\n", directory.join("out").display()),
        )
        .unwrap();
        std::fs::create_dir_all(directory.join("out")).unwrap();
        let wait = |progress: &Progress| {
            while progress.state() == State::Running {
                std::thread::sleep(Duration::from_millis(5));
            }
            progress.state()
        };
        let bytes = vec![7u8; 300_000];
        let done = start(
            "a.bin".into(),
            Some(bytes.len() as u64),
            Box::new(std::io::Cursor::new(bytes.clone())),
            Arc::new(|| {}),
        );
        let State::Done(path) = wait(&done) else {
            panic!("{:?}", done.state())
        };
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(done.fraction(), Some(1.));
        // A second one with the same name gets its own file.
        let again = start(
            "a.bin".into(),
            None,
            Box::new(std::io::Cursor::new(b"x".to_vec())),
            Arc::new(|| {}),
        );
        assert_eq!(wait(&again), State::Done(directory.join("out/a (1).bin")));
        // Canceled: the endless body stops and leaves no file.
        let canceled = start(
            "b.bin".into(),
            None,
            Box::new(std::io::repeat(1)),
            Arc::new(|| {}),
        );
        std::thread::sleep(Duration::from_millis(20));
        canceled.cancel();
        assert_eq!(wait(&canceled), State::Canceled);
        assert!(!directory.join("out/b.bin").exists());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn download_history_persists_removes_and_clears() {
        let directory = std::env::temp_dir().join(format!("aero-dl-hist-{}", std::process::id()));
        let path = directory.join("downloads.json");
        let _ = std::fs::remove_dir_all(&directory);
        let mut hist = DownloadHistory::load(Some(path.clone()));
        hist.record("report.pdf".into(), PathBuf::from("/tmp/report.pdf"), 4096);
        hist.record(
            "archive.zip".into(),
            PathBuf::from("/tmp/archive.zip"),
            8192,
        );
        let mut loaded = DownloadHistory::load(Some(path.clone()));
        assert_eq!(loaded.list.len(), 2);
        assert_eq!(loaded.list[0].name, "report.pdf");
        assert!(loaded.remove(std::path::Path::new("/tmp/report.pdf")));
        assert_eq!(DownloadHistory::load(Some(path.clone())).list.len(), 1);
        loaded.clear();
        assert!(DownloadHistory::load(Some(path)).list.is_empty());
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
