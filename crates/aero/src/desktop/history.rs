//! Browsing history of the profile: visited pages with their titles, for
//! address bar suggestions. Kept in `history.jsonl` in the profile
//! directory, one record per line (a visit or a title change), compacted
//! when it holds many more lines than pages.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

/// Pages remembered at most; the least recently visited go first.
const MAX_ENTRIES: usize = 10_000;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Entry {
    pub(super) url: String,
    pub(super) title: String,
    pub(super) visits: u32,
    /// Unix seconds of the last visit.
    pub(super) last: u64,
}

/// One line of the history file.
#[derive(Serialize, Deserialize)]
struct Record {
    /// Unix seconds.
    t: u64,
    u: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    n: String,
    /// A visit (else only a new title).
    #[serde(default)]
    v: bool,
    /// Visits a compacted line stands for (instead of `v`).
    #[serde(default, skip_serializing_if = "is_zero")]
    c: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

pub(super) struct History {
    path: Option<PathBuf>,
    entries: HashMap<String, Entry>,
    lines: usize,
    /// Optional single ordered background writer so disk appends/compactions
    /// never block the UI thread.
    writer: Option<std::sync::mpsc::Sender<WriteOp>>,
}

enum WriteOp {
    Append(PathBuf, String),
    Rewrite(PathBuf, String),
}

fn spawn_history_writer() -> std::sync::mpsc::Sender<WriteOp> {
    let (tx, rx) = std::sync::mpsc::channel::<WriteOp>();
    let _ = std::thread::Builder::new()
        .name("aero-history-io".into())
        .spawn(move || {
            while let Ok(op) = rx.recv() {
                match op {
                    WriteOp::Append(path, line) => {
                        if let Some(directory) = path.parent() {
                            let _ = std::fs::create_dir_all(directory);
                        }
                        let appended = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&path)
                            .and_then(|mut file| writeln!(file, "{line}"));
                        if let Err(error) = appended {
                            eprintln!("aero: cannot write history {}: {error}", path.display());
                        }
                    }
                    WriteOp::Rewrite(path, text) => {
                        if let Some(directory) = path.parent() {
                            let _ = std::fs::create_dir_all(directory);
                        }
                        let temporary = path.with_extension("jsonl.tmp");
                        let written = std::fs::write(&temporary, text)
                            .and_then(|()| std::fs::rename(&temporary, &path));
                        if let Err(error) = written {
                            eprintln!("aero: cannot write history {}: {error}", path.display());
                        }
                    }
                }
            }
        });
    tx
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

impl History {
    /// The profile's history (in memory only without a profile directory).
    /// Uses a dedicated ordered background writer so UI frames never block on disk I/O.
    pub(super) fn profile() -> Self {
        let mut history =
            Self::load(aero::profile::directory().map(|directory| directory.join("history.jsonl")));
        if history.path.is_some() {
            history.writer = Some(spawn_history_writer());
        }
        history
    }

    pub(super) fn load(path: Option<PathBuf>) -> Self {
        let mut history = Self {
            path,
            entries: HashMap::new(),
            lines: 0,
            writer: None,
        };
        let Some(text) = history
            .path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
        else {
            return history;
        };
        for line in text.lines() {
            if let Ok(record) = serde_json::from_str::<Record>(line) {
                history.lines += 1;
                history.apply(record);
            }
        }
        history
    }

    fn apply(&mut self, record: Record) {
        let entry = self.entries.entry(record.u.clone()).or_insert(Entry {
            url: record.u,
            title: String::new(),
            visits: 0,
            last: 0,
        });
        if !record.n.is_empty() {
            entry.title = record.n;
        }
        let visits = if record.c > 0 {
            record.c
        } else {
            u32::from(record.v)
        };
        if visits > 0 {
            entry.visits = entry.visits.saturating_add(visits);
            entry.last = entry.last.max(record.t);
        }
    }

    /// Records a visit of `url` (titled `title` when known).
    pub(super) fn visit(&mut self, url: &str, title: &str) {
        self.record(Record {
            t: now(),
            u: url.to_owned(),
            n: title.to_owned(),
            v: true,
            c: 0,
        });
    }

    /// Records the title `url` showed (after its visit).
    pub(super) fn retitle(&mut self, url: &str, title: &str) {
        if title.is_empty()
            || self
                .entries
                .get(url)
                .is_some_and(|entry| entry.title == title)
        {
            return;
        }
        self.record(Record {
            t: now(),
            u: url.to_owned(),
            n: title.to_owned(),
            v: false,
            c: 0,
        });
    }

    fn record(&mut self, record: Record) {
        let line = serde_json::to_string(&record).ok();
        self.apply(record);
        self.lines += 1;
        if self.entries.len() > MAX_ENTRIES || self.lines > 4 * self.entries.len() + 1000 {
            self.compact();
            return;
        }
        if let (Some(path), Some(line)) = (&self.path, line) {
            if let Some(writer) = &self.writer {
                let _ = writer.send(WriteOp::Append(path.clone(), line));
            } else {
                if let Some(directory) = path.parent() {
                    let _ = std::fs::create_dir_all(directory);
                }
                let appended = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .and_then(|mut file| writeln!(file, "{line}"));
                if let Err(error) = appended {
                    eprintln!("aero: cannot write history {}: {error}", path.display());
                }
            }
        }
    }

    /// Rewrites the file with one line per page, dropping the least
    /// recently visited pages beyond `MAX_ENTRIES`.
    fn compact(&mut self) {
        if self.entries.len() > MAX_ENTRIES {
            let mut lasts: Vec<u64> = self.entries.values().map(|entry| entry.last).collect();
            lasts.sort_unstable_by(|a, b| b.cmp(a));
            let cutoff = lasts[MAX_ENTRIES - 1];
            self.entries.retain(|_, entry| entry.last >= cutoff);
        }
        self.lines = self.entries.len();
        let Some(path) = &self.path else {
            return;
        };
        let mut text = String::new();
        for entry in self.entries.values() {
            let record = Record {
                t: entry.last,
                u: entry.url.clone(),
                n: entry.title.clone(),
                v: false,
                c: entry.visits,
            };
            if let Ok(line) = serde_json::to_string(&record) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        if let Some(writer) = &self.writer {
            let _ = writer.send(WriteOp::Rewrite(path.clone(), text));
        } else {
            if let Some(directory) = path.parent() {
                let _ = std::fs::create_dir_all(directory);
            }
            let temporary = path.with_extension("jsonl.tmp");
            let written =
                std::fs::write(&temporary, text).and_then(|()| std::fs::rename(&temporary, path));
            if let Err(error) = written {
                eprintln!("aero: cannot write history {}: {error}", path.display());
            }
        }
    }

    /// Up to `limit` visited pages sorted most-recent-first, optionally
    /// filtered by every whitespace-separated word matching URL or title.
    #[allow(dead_code)]
    pub(super) fn recent(&self, filter: &str, limit: usize) -> Vec<&Entry> {
        let query = filter.trim().to_lowercase();
        let ascii = query.is_ascii();
        let words: Vec<&str> = query.split_whitespace().collect();
        let mut pages: Vec<&Entry> = self
            .entries
            .values()
            .filter(|entry| entry.visits > 0)
            .filter(|entry| {
                if words.is_empty() {
                    return true;
                }
                if ascii {
                    words.iter().all(|word| {
                        contains_ascii_ci(&entry.url, word) || contains_ascii_ci(&entry.title, word)
                    })
                } else {
                    let url = entry.url.to_lowercase();
                    let title = entry.title.to_lowercase();
                    words
                        .iter()
                        .all(|word| url.contains(word) || title.contains(word))
                }
            })
            .collect();
        pages.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.url.cmp(&b.url)));
        pages.truncate(limit);
        pages
    }

    /// Removes a single URL from history and persists the change.
    #[allow(dead_code)]
    pub(super) fn remove(&mut self, url: &str) -> bool {
        if self.entries.remove(url).is_some() {
            self.compact();
            true
        } else {
            false
        }
    }

    /// Clears all browsing history and persists the empty file.
    #[allow(dead_code)]
    pub(super) fn clear(&mut self) {
        if !self.entries.is_empty() || self.lines > 0 {
            self.entries.clear();
            self.compact();
        }
    }

    /// The `limit` most visited pages (recent visits count more).
    pub(super) fn top(&self, limit: usize) -> Vec<&Entry> {
        let now = now();
        let mut pages: Vec<(f64, &Entry)> = self
            .entries
            .values()
            .filter(|entry| entry.visits > 0)
            .map(|entry| {
                let days = now.saturating_sub(entry.last) as f64 / 86_400.;
                (f64::from(entry.visits) / (1. + days / 7.), entry)
            })
            .collect();
        pages.sort_by(|a, b| b.0.total_cmp(&a.0));
        pages
            .into_iter()
            .take(limit)
            .map(|(_, entry)| entry)
            .collect()
    }

    /// Up to `limit` pages matching what was typed (every word in the URL
    /// or title, case-insensitive), most visited and recent first; pages
    /// whose host starts with the text first of all.
    pub(super) fn suggest(&self, text: &str, limit: usize) -> Vec<&Entry> {
        let text = text.trim().to_lowercase();
        if text.is_empty() {
            return Vec::new();
        }
        let ascii = text.is_ascii();
        let words: Vec<&str> = text.split_whitespace().collect();
        let now = now();
        let mut found: Vec<(f64, &Entry)> = self
            .entries
            .values()
            .filter(|entry| entry.visits > 0)
            .filter_map(|entry| {
                let (matched, starts_host) = if ascii {
                    let matched = words.iter().all(|word| {
                        contains_ascii_ci(&entry.url, word) || contains_ascii_ci(&entry.title, word)
                    });
                    if !matched {
                        return None;
                    }
                    let bare = strip_scheme_www(&entry.url);
                    let starts = starts_with_ascii_ci(bare, &text);
                    (true, (starts, bare))
                } else {
                    let url = entry.url.to_lowercase();
                    let title = entry.title.to_lowercase();
                    if !words
                        .iter()
                        .all(|word| url.contains(word) || title.contains(word))
                    {
                        return None;
                    }
                    let bare = strip_scheme_www(&entry.url);
                    let starts = bare.to_lowercase().starts_with(&text);
                    (true, (starts, bare))
                };
                debug_assert!(matched);
                let days = now.saturating_sub(entry.last) as f64 / 86_400.;
                let mut score = f64::from(entry.visits) / (1. + days / 7.);
                if starts_host.0 {
                    score *= 8.;
                    // The site itself before its pages.
                    score /= 1. + starts_host.1.matches('/').count().saturating_sub(1) as f64 * 0.1;
                }
                Some((score, entry))
            })
            .collect();
        found.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.url.len().cmp(&b.1.url.len()))
        });
        found
            .into_iter()
            .take(limit)
            .map(|(_, entry)| entry)
            .collect()
    }
}

fn strip_scheme_www(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("www.") {
        &rest[4..]
    } else {
        rest
    }
}

fn starts_with_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    h.len() >= n.len() && h[..n.len()].eq_ignore_ascii_case(n)
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    let first = n[0];
    let first_upper = first.to_ascii_uppercase();
    let end = h.len() - n.len();
    let mut i = 0;
    while i <= end {
        let b = h[i];
        if (b == first || b == first_upper) && h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return true;
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visits_persist_and_suggest_matching_pages() {
        let directory = std::env::temp_dir().join(format!("aero-history-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("history.jsonl");
        let _ = std::fs::remove_file(&path);
        let mut history = History::load(Some(path.clone()));
        history.visit("https://example.test/", "");
        history.retitle("https://example.test/", "Example Domain");
        history.visit("https://example.test/", "Example Domain");
        history.visit("https://other.test/example", "Other");
        history.visit("https://other.test/x", "Unrelated");
        let history = History::load(Some(path.clone()));
        let urls = |text| {
            history
                .suggest(text, 5)
                .into_iter()
                .map(|entry| entry.url.as_str())
                .collect::<Vec<_>>()
        };
        // Host prefixes first, then other matches; titles match too.
        assert_eq!(
            urls("exa"),
            ["https://example.test/", "https://other.test/example"]
        );
        assert_eq!(urls("domain"), ["https://example.test/"]);
        assert_eq!(urls("other unrelated"), ["https://other.test/x"]);
        assert!(urls("").is_empty());
        let entry = history.suggest("example.test", 1)[0];
        assert_eq!((entry.visits, entry.title.as_str()), (2, "Example Domain"));
        let mut history = history;
        assert_eq!(history.recent("", 10).len(), 3);
        assert_eq!(history.recent("domain", 10).len(), 1);
        assert!(history.remove("https://other.test/x"));
        assert_eq!(History::load(Some(path.clone())).recent("", 10).len(), 2);
        history.clear();
        assert!(History::load(Some(path)).recent("", 10).is_empty());
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
