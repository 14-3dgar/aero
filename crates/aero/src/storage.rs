//! Web Storage in the browser process: `localStorage` per origin, saved in
//! the profile so it survives a restart, and `sessionStorage` per origin
//! for the life of the browser (the window is the one tab).
//!
//! Like `document.cookie` (net/cookies.rs), the renderer reaches the store
//! through its resource loader with an encoded [`StorageAccess`]: it reads
//! both areas of its origin when a document opens and sends every change
//! back; reads after that are answered from the renderer's own copy.
use base64::Engine as _;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

/// Prefix of an encoded [`StorageAccess`] in place of a URL.
const PREFIX: &str = "aero-storage:";
/// Bytes (UTF-16 code units of keys and values) an origin may keep per area,
/// as the renderer enforces too.
const QUOTA: usize = 5 * 1024 * 1024;
/// How long changes collect before they are written.
const SAVE_DELAY: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Area {
    Local,
    Session,
}

/// A renderer's access to the storage of the document at `url`'s origin.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum StorageAccess {
    /// Both areas, as JSON [`StorageSnapshot`].
    Read {
        url: String,
    },
    Set {
        url: String,
        area: Area,
        key: String,
        value: String,
    },
    Remove {
        url: String,
        area: Area,
        key: String,
    },
    Clear {
        url: String,
        area: Area,
    },
}

/// The items of both areas of an origin.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StorageSnapshot {
    pub local: Vec<(String, String)>,
    pub session: Vec<(String, String)>,
}

impl StorageAccess {
    pub fn url(&self) -> &str {
        match self {
            Self::Read { url }
            | Self::Set { url, .. }
            | Self::Remove { url, .. }
            | Self::Clear { url, .. } => url,
        }
    }
    /// The access as a string a resource loader carries in place of a URL.
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("storage access serializes");
        format!(
            "{PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        )
    }
    /// The access `text` encodes, or None when it is something else.
    pub fn decode(text: &str) -> Option<Self> {
        let encoded = text.strip_prefix(PREFIX)?;
        let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .ok()?;
        serde_json::from_slice(&json).ok()
    }
}

/// The storage key of a URL: its origin, with every `file:` URL sharing
/// one. Opaque origins have none (their storage is not kept).
pub fn origin_key(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    if url.scheme() == "file" {
        return Some("file://".into());
    }
    let origin = url.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

type Items = BTreeMap<String, String>;

#[derive(Default)]
struct Areas {
    local: HashMap<String, Items>,
    session: HashMap<String, Items>,
    /// Origins whose local items changed since the last save.
    dirty: HashSet<String>,
}

pub struct WebStorage {
    areas: Mutex<Areas>,
    /// Directory of the saved `localStorage`, one JSON file per origin.
    directory: Option<PathBuf>,
    /// Wakes the saver thread.
    changed: Condvar,
}

impl WebStorage {
    /// Storage that lasts as long as the process.
    pub fn in_memory() -> Arc<Self> {
        Arc::new(Self {
            areas: Mutex::default(),
            directory: None,
            changed: Condvar::new(),
        })
    }

    /// Storage whose `localStorage` is loaded from and saved to `directory`
    /// (by a background thread, shortly after each change).
    pub fn persistent(directory: &Path) -> Arc<Self> {
        let mut areas = Areas::default();
        if let Ok(entries) = std::fs::read_dir(directory) {
            for entry in entries.flatten() {
                let Ok(bytes) = std::fs::read(entry.path()) else {
                    continue;
                };
                if let Ok((origin, items)) = serde_json::from_slice::<(String, Items)>(&bytes) {
                    areas.local.insert(origin, items);
                }
            }
        }
        let storage = Arc::new(Self {
            areas: Mutex::new(areas),
            directory: Some(directory.to_owned()),
            changed: Condvar::new(),
        });
        let weak = Arc::downgrade(&storage);
        std::thread::Builder::new()
            .name("aero-storage-saver".into())
            .spawn(move || {
                while let Some(storage) = weak.upgrade() {
                    if !storage.save_when_changed() {
                        break;
                    }
                }
            })
            .expect("start the storage saver");
        storage
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Areas> {
        self.areas.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Both areas of `url`'s origin.
    pub fn snapshot(&self, url: &str) -> StorageSnapshot {
        let Some(origin) = origin_key(url) else {
            return StorageSnapshot::default();
        };
        let areas = self.lock();
        let items = |area: &HashMap<String, Items>| {
            area.get(&origin)
                .map(|items| items.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default()
        };
        StorageSnapshot {
            local: items(&areas.local),
            session: items(&areas.session),
        }
    }

    /// Applies a renderer's access. `document` is the URL of the page the
    /// renderer shows; an access for another origin is refused.
    pub fn access(&self, access: &StorageAccess, document: Option<&str>) -> Option<Vec<u8>> {
        let origin = origin_key(access.url())?;
        if let Some(document) = document
            && origin_key(document).as_deref() != Some(origin.as_str())
        {
            return None;
        }
        if let StorageAccess::Read { url } = access {
            return Some(serde_json::to_vec(&self.snapshot(url)).expect("snapshot serializes"));
        }
        let mut areas = self.lock();
        let areas = &mut *areas;
        let area = match access {
            StorageAccess::Set { area, .. }
            | StorageAccess::Remove { area, .. }
            | StorageAccess::Clear { area, .. } => *area,
            StorageAccess::Read { .. } => unreachable!("answered above"),
        };
        let items = match area {
            Area::Local => areas.local.entry(origin.clone()).or_default(),
            Area::Session => areas.session.entry(origin.clone()).or_default(),
        };
        match access {
            StorageAccess::Set { key, value, .. } => {
                let used: usize = items
                    .iter()
                    .filter(|(k, _)| *k != key)
                    .map(|(k, v)| k.encode_utf16().count() + v.encode_utf16().count())
                    .sum();
                if used + key.encode_utf16().count() + value.encode_utf16().count() > QUOTA {
                    return None;
                }
                items.insert(key.clone(), value.clone());
            }
            StorageAccess::Remove { key, .. } => {
                items.remove(key);
            }
            StorageAccess::Clear { .. } => items.clear(),
            StorageAccess::Read { .. } => unreachable!("answered above"),
        }
        if area == Area::Local && self.directory.is_some() {
            areas.dirty.insert(origin);
            self.changed.notify_one();
        }
        Some(Vec::new())
    }

    /// Waits for changes, then writes the changed origins. False when the
    /// storage has no directory.
    fn save_when_changed(&self) -> bool {
        if self.directory.is_none() {
            return false;
        }
        let mut areas = self.lock();
        if areas.dirty.is_empty() {
            // Wake up now and then to notice the storage was dropped.
            areas = self
                .changed
                .wait_timeout(areas, Duration::from_secs(2))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if areas.dirty.is_empty() {
                return true;
            }
        }
        drop(areas);
        std::thread::sleep(SAVE_DELAY);
        self.flush();
        true
    }

    /// Writes every pending change now (the saver thread, tests).
    pub fn flush(&self) {
        let Some(directory) = &self.directory else {
            return;
        };
        let writes: Vec<(String, Option<Vec<u8>>)> = {
            let mut areas = self.lock();
            let origins = std::mem::take(&mut areas.dirty);
            origins
                .into_iter()
                .map(|origin| {
                    let bytes = areas
                        .local
                        .get(&origin)
                        .filter(|items| !items.is_empty())
                        .map(|items| {
                            serde_json::to_vec(&(&origin, items)).expect("items serialize")
                        });
                    (origin, bytes)
                })
                .collect()
        };
        for (origin, bytes) in writes {
            if let Err(error) = write_origin(directory, &origin, bytes) {
                eprintln!("aero: saving localStorage of {origin}: {error:#}");
            }
        }
    }
}

/// The file of an origin's `localStorage`: the origin with every character
/// other than ASCII letters, digits, `.` and `-` as `_`, plus a hash of the
/// full origin so distinct origins never share a file.
fn origin_file(directory: &Path, origin: &str) -> PathBuf {
    use sha2::Digest as _;
    let readable: String = origin
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let hash = sha2::Sha256::digest(origin.as_bytes());
    let suffix: String = hash[..6].iter().map(|b| format!("{b:02x}")).collect();
    directory.join(format!("{readable}-{suffix}.json"))
}

/// Writes (or, for an emptied origin, removes) an origin's file atomically.
fn write_origin(directory: &Path, origin: &str, bytes: Option<Vec<u8>>) -> std::io::Result<()> {
    let file = origin_file(directory, origin);
    let Some(bytes) = bytes else {
        return match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    };
    std::fs::create_dir_all(directory)?;
    let temporary = file.with_extension("json.tmp");
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, &file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://example.test/app/";

    fn set(storage: &WebStorage, area: Area, key: &str, value: &str) {
        let access = StorageAccess::Set {
            url: PAGE.into(),
            area,
            key: key.into(),
            value: value.into(),
        };
        assert_eq!(
            StorageAccess::decode(&access.encode()).as_ref(),
            Some(&access)
        );
        assert!(storage.access(&access, Some(PAGE)).is_some());
    }

    #[test]
    fn local_storage_survives_a_restart_and_session_storage_does_not() {
        let directory =
            std::env::temp_dir().join(format!("aero-storage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        {
            let storage = WebStorage::persistent(&directory);
            set(&storage, Area::Local, "theme", "dark");
            set(&storage, Area::Local, "gone", "1");
            set(&storage, Area::Session, "tab", "1");
            storage
                .access(
                    &StorageAccess::Remove {
                        url: PAGE.into(),
                        area: Area::Local,
                        key: "gone".into(),
                    },
                    Some(PAGE),
                )
                .unwrap();
            assert_eq!(storage.snapshot(PAGE).session, [("tab".into(), "1".into())]);
            storage.flush();
        }
        let storage = WebStorage::persistent(&directory);
        let snapshot = storage.snapshot("https://example.test/other");
        assert_eq!(snapshot.local, [("theme".into(), "dark".into())]);
        assert!(snapshot.session.is_empty());
        // Other origins see nothing and cannot write here.
        assert!(storage.snapshot("https://other.test/").local.is_empty());
        let write = StorageAccess::Clear {
            url: PAGE.into(),
            area: Area::Local,
        };
        assert!(
            storage
                .access(&write, Some("https://other.test/"))
                .is_none()
        );
        assert_eq!(origin_key("file:///a/b.html").as_deref(), Some("file://"));
        assert_eq!(origin_key("data:text/html,x"), None);
        let _ = std::fs::remove_dir_all(&directory);
    }
}
