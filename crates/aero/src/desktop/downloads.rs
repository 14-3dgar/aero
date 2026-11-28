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
fn byte_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} kB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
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
}
