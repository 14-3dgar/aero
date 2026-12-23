//! Bookmarked pages of the profile, kept in `bookmarks.json` in the
//! profile directory, newest last.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Bookmark {
    pub(super) url: String,
    pub(super) title: String,
}

pub(super) struct Bookmarks {
    path: Option<PathBuf>,
    pub(super) list: Vec<Bookmark>,
}

impl Bookmarks {
    /// The profile's bookmarks (in memory only without a profile directory).
    pub(super) fn profile() -> Self {
        Self::load(aero::profile::directory().map(|directory| directory.join("bookmarks.json")))
    }

    pub(super) fn load(path: Option<PathBuf>) -> Self {
        let list = path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, list }
    }

    pub(super) fn contains(&self, url: &str) -> bool {
        self.list.iter().any(|bookmark| bookmark.url == url)
    }

    /// Removes a bookmark by URL; whether one was removed.
    #[allow(dead_code)]
    pub(super) fn remove(&mut self, url: &str) -> bool {
        let before = self.list.len();
        self.list.retain(|bookmark| bookmark.url != url);
        if self.list.len() != before {
            self.save();
            true
        } else {
            false
        }
    }

    /// Bookmarks `url`, or removes its bookmark; whether it is bookmarked now.
    pub(super) fn toggle(&mut self, url: &str, title: &str) -> bool {
        let added = if self.contains(url) {
            self.list.retain(|bookmark| bookmark.url != url);
            false
        } else {
            self.list.push(Bookmark {
                url: url.to_owned(),
                title: title.to_owned(),
            });
            true
        };
        self.save();
        added
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(directory) = path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        let temporary = path.with_extension("json.tmp");
        let written = serde_json::to_vec_pretty(&self.list)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&temporary, bytes))
            .and_then(|()| std::fs::rename(&temporary, path));
        if let Err(error) = written {
            eprintln!("aero: cannot save bookmarks {}: {error}", path.display());
        }
    }

    /// Bookmarks matching every word of `text` in their URL or title.
    pub(super) fn matching(&self, text: &str) -> Vec<&Bookmark> {
        let text = text.trim().to_lowercase();
        if text.is_empty() {
            return Vec::new();
        }
        let words: Vec<&str> = text.split_whitespace().collect();
        self.list
            .iter()
            .rev()
            .filter(|bookmark| {
                let (url, title) = (bookmark.url.to_lowercase(), bookmark.title.to_lowercase());
                words
                    .iter()
                    .all(|word| url.contains(word) || title.contains(word))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_toggle_persist_and_match() {
        let directory = std::env::temp_dir().join(format!("aero-bookmarks-{}", std::process::id()));
        let path = directory.join("bookmarks.json");
        let _ = std::fs::remove_dir_all(&directory);
        let mut bookmarks = Bookmarks::load(Some(path.clone()));
        assert!(bookmarks.toggle("https://example.test/", "Example"));
        assert!(bookmarks.toggle("https://other.test/a", "Other page"));
        let mut bookmarks = Bookmarks::load(Some(path.clone()));
        assert!(bookmarks.contains("https://example.test/"));
        let urls = |b: &Bookmarks, text| {
            b.matching(text)
                .into_iter()
                .map(|bookmark| bookmark.url.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(urls(&bookmarks, "page"), ["https://other.test/a"]);
        assert_eq!(urls(&bookmarks, "test").len(), 2);
        assert!(!bookmarks.toggle("https://example.test/", ""));
        assert!(!Bookmarks::load(Some(path)).contains("https://example.test/"));
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
