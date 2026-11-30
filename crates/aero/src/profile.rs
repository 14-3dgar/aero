//! The browser profile: the directory where `aero open` keeps state that
//! outlives a session (cookies, localStorage). `AERO_PROFILE` names it; otherwise it is
//! `$XDG_DATA_HOME/aero` or `~/.local/share/aero`.
use std::path::PathBuf;

/// The profile directory, or None when no home directory is known.
pub fn directory() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    if let Some(path) = var("AERO_PROFILE") {
        return Some(PathBuf::from(path));
    }
    let data = var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".local/share")))?;
    Some(data.join("aero"))
}

/// The cookie jar of the profile.
pub fn cookie_jar() -> crate::net::CookieJar {
    match directory() {
        Some(directory) => crate::net::CookieJar::persistent(&directory.join("cookies.json")),
        None => crate::net::CookieJar::in_memory(),
    }
}

/// The disk HTTP cache directory of the profile.
pub fn http_cache_dir() -> Option<PathBuf> {
    directory().map(|dir| dir.join("http-cache"))
}

/// The Web Storage of the profile.
pub fn web_storage() -> std::sync::Arc<crate::storage::WebStorage> {
    match directory() {
        Some(directory) => crate::storage::WebStorage::persistent(&directory.join("local-storage")),
        None => crate::storage::WebStorage::in_memory(),
    }
}
