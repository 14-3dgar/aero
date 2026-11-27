//! The browser's cookie jar (RFC 6265 via `cookie_store`), shared by every
//! request of a session and, for `aero open`, saved in the profile so logins
//! survive a restart. Only persistent (Expires/Max-Age) cookies are saved;
//! session cookies last until the browser closes.
//!
//! Script reads and writes (`document.cookie`) reach the jar through the
//! resource loader as an encoded [`CookieAccess`] in place of a URL: the
//! renderer gets the document's cookies when it opens and sends each write
//! back, so HTTP and script cookies are one store.
use anyhow::Result;
use base64::Engine as _;
use cookie_store::{CookieStore, RawCookie};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

/// Prefix of an encoded [`CookieAccess`] in place of a URL.
const PREFIX: &str = "aero-cookie:";
/// Longest cookie string a script may set (RFC 6265bis recommends 4096 bytes).
const MAX_SCRIPT_COOKIE: usize = 4096;

/// A script's access to the cookies of the document at `url`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum CookieAccess {
    /// The `document.cookie` string (cookies that are not HttpOnly).
    Read { url: String },
    /// A `document.cookie = cookie` assignment.
    Write { url: String, cookie: String },
}

impl CookieAccess {
    pub fn url(&self) -> &str {
        match self {
            Self::Read { url } | Self::Write { url, .. } => url,
        }
    }
    /// The access as a string a resource loader carries in place of a URL.
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("cookie access serializes");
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

pub struct CookieJar {
    store: Mutex<CookieStore>,
    /// Where persistent cookies are saved after each change.
    file: Option<PathBuf>,
    /// Held while saving, so concurrent saves do not share the temporary
    /// file (one's rename would find it gone).
    saving: Mutex<()>,
}

impl Default for CookieJar {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl CookieJar {
    /// A jar that lasts as long as the process.
    pub fn in_memory() -> Self {
        Self {
            store: Mutex::new(CookieStore::default()),
            file: None,
            saving: Mutex::new(()),
        }
    }

    /// A jar loaded from `file` (missing or unreadable: empty) that saves its
    /// persistent cookies there.
    pub fn persistent(file: &Path) -> Self {
        let store = std::fs::File::open(file)
            .ok()
            .and_then(|f| cookie_store::serde::json::load(std::io::BufReader::new(f)).ok())
            .unwrap_or_default();
        Self {
            store: Mutex::new(store),
            file: Some(file.to_owned()),
            saving: Mutex::new(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CookieStore> {
        // A panic while holding the lock leaves a usable store.
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The `Cookie` header for a request to `url`, if any cookie matches.
    pub fn request_header(&self, url: &url::Url) -> Option<String> {
        let store = self.lock();
        let pairs: Vec<String> = store
            .get_request_values(url)
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    /// Stores the `Set-Cookie` headers of a response from `url`.
    pub fn store_response<'a>(&self, url: &url::Url, headers: impl Iterator<Item = &'a str>) {
        let mut changed = false;
        {
            let mut store = self.lock();
            for header in headers {
                changed |= store.parse(header, url).is_ok();
            }
        }
        if changed {
            self.save();
        }
    }

    /// `document.cookie` for a document at `url`: the matching cookies
    /// that are not HttpOnly, in request order.
    pub fn document_cookies(&self, url: &url::Url) -> String {
        if !matches!(url.scheme(), "http" | "https") {
            return String::new();
        }
        let store = self.lock();
        let mut cookies = store.matches(url);
        cookies.retain(|cookie| cookie.http_only() != Some(true));
        // Longer paths first (RFC 6265 §5.4; the store does not keep creation order).
        cookies.sort_by(|a, b| {
            let length = |c: &&cookie_store::Cookie| c.path().map_or(0, str::len);
            length(b).cmp(&length(a))
        });
        cookies
            .iter()
            .map(|cookie| {
                if cookie.name().is_empty() {
                    cookie.value().to_owned()
                } else {
                    format!("{}={}", cookie.name(), cookie.value())
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// A `document.cookie = text` assignment from a document at `url`.
    /// Scripts cannot set HttpOnly cookies.
    pub fn set_document_cookie(&self, url: &url::Url, text: &str) {
        if !matches!(url.scheme(), "http" | "https") || text.len() > MAX_SCRIPT_COOKIE {
            return;
        }
        let Ok(cookie) = RawCookie::parse(text.to_owned()) else {
            return;
        };
        if cookie.http_only() == Some(true) {
            return;
        }
        let stored = self.lock().insert_raw(&cookie, url).is_ok();
        if stored {
            self.save();
        }
    }

    /// Answers a script's access: the cookie string for a read, nothing for
    /// a write. `document` is the URL of the page the renderer shows; an
    /// access for another origin is refused.
    pub fn access(&self, access: &CookieAccess, document: Option<&str>) -> Option<Vec<u8>> {
        let url = url::Url::parse(access.url()).ok()?;
        if let Some(document) = document {
            let document = url::Url::parse(document).ok()?;
            if document.origin() != url.origin() {
                return None;
            }
        }
        match access {
            CookieAccess::Read { .. } => Some(self.document_cookies(&url).into_bytes()),
            CookieAccess::Write { cookie, .. } => {
                self.set_document_cookie(&url, cookie);
                Some(Vec::new())
            }
        }
    }

    /// Writes the persistent cookies to the jar's file (atomically, through
    /// a temporary file); errors leave the old file.
    fn save(&self) {
        let Some(file) = &self.file else {
            return;
        };
        let _saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let result = (|| -> Result<()> {
            let mut bytes = Vec::new();
            cookie_store::serde::json::save(&self.lock(), &mut bytes)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Other browser processes may save the same jar.
            let temporary = file.with_extension(format!("json.{}.tmp", std::process::id()));
            std::fs::write(&temporary, bytes)?;
            std::fs::rename(&temporary, file)?;
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("aero: saving cookies to {}: {error:#}", file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> url::Url {
        url::Url::parse(text).unwrap()
    }

    #[test]
    fn script_and_http_cookies_share_the_jar() {
        let jar = CookieJar::in_memory();
        let page = url("https://example.test/a/page");
        jar.store_response(
            &page,
            ["sid=1; HttpOnly; Path=/", "theme=dark; Path=/"].into_iter(),
        );
        jar.set_document_cookie(&page, "consent=yes; Max-Age=3600; Path=/");
        jar.set_document_cookie(&page, "evil=1; HttpOnly");
        let mut visible: Vec<String> = jar
            .document_cookies(&page)
            .split("; ")
            .map(String::from)
            .collect();
        visible.sort();
        assert_eq!(visible, ["consent=yes", "theme=dark"]);
        let header = jar.request_header(&page).unwrap();
        for pair in ["sid=1", "theme=dark", "consent=yes"] {
            assert!(header.contains(pair), "{header}");
        }
        assert!(!header.contains("evil"));
        // Deleting through script.
        jar.set_document_cookie(&page, "theme=; Max-Age=0; Path=/");
        assert_eq!(jar.document_cookies(&page), "consent=yes");
        // Other sites see nothing.
        assert_eq!(jar.document_cookies(&url("https://other.test/")), "");
        assert!(
            jar.access(
                &CookieAccess::Read {
                    url: page.to_string()
                },
                Some("https://other.test/")
            )
            .is_none()
        );
    }

    #[test]
    fn persistent_cookies_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("aero-cookies-{}", std::process::id()));
        let file = dir.join("cookies.json");
        let _ = std::fs::remove_file(&file);
        let page = url("https://example.test/");
        {
            let jar = CookieJar::persistent(&file);
            jar.store_response(
                &page,
                ["login=abc; Max-Age=86400", "session=temporary"].into_iter(),
            );
        }
        let jar = CookieJar::persistent(&file);
        assert_eq!(jar.document_cookies(&page), "login=abc");
        let access = CookieAccess::Write {
            url: page.to_string(),
            cookie: "a=b".into(),
        };
        assert_eq!(CookieAccess::decode(&access.encode()), Some(access));
        let _ = std::fs::remove_dir_all(dir);
    }
}
