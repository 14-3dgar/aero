//! The open tabs, saved in the profile (`session.json`) whenever they
//! change, so a browser started without an address gets them back.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Session {
    /// The address of each web tab, in order.
    pub(super) tabs: Vec<String>,
    /// The shown tab.
    pub(super) active: usize,
}

fn path() -> Option<PathBuf> {
    aero::profile::directory().map(|directory| directory.join("session.json"))
}

impl Session {
    /// The last saved session (empty when there is none).
    pub(super) fn load() -> Self {
        path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(&self) {
        let Some(path) = path() else {
            return;
        };
        if let Some(directory) = path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        let temporary = path.with_extension("json.tmp");
        let written = serde_json::to_vec(self)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&temporary, bytes))
            .and_then(|()| std::fs::rename(&temporary, &path));
        if let Err(error) = written {
            eprintln!("aero: cannot save the session {}: {error}", path.display());
        }
    }
}
