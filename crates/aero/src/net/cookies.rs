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
use cookie_store::{Cookie, CookieStore, RawCookie};
use std::{
    collections::HashMap,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Prefix of an encoded [`CookieAccess`] in place of a URL.
const PREFIX: &str = "aero-cookie:";
/// Longest cookie string a script may set (RFC 6265bis recommends 4096 bytes).
const MAX_SCRIPT_COOKIE: usize = 4096;
/// RFC 6265-style per-registrable-domain cookie limit.
const MAX_COOKIES_PER_DOMAIN: usize = 180;
/// RFC 6265-style global cookie limit across all domains.
const MAX_TOTAL_COOKIES: usize = 3000;
/// Coalesce cookie writes to disk after this much idle time.
const FLUSH_DEBOUNCE: Duration = Duration::from_millis(500);
/// Upper bound on how long continuous writes can defer a disk flush.
const MAX_FLUSH_DELAY: Duration = Duration::from_secs(2);

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

type CookieKey = (String, String, String);

/// Approximates the registrable domain (eTLD+1) of `host` for per-site cookie
/// quota accounting so subdomains share one quota.
fn registrable_domain(host: &str) -> String {
    let trimmed = host.trim().trim_matches('.').to_ascii_lowercase();
    if trimmed.parse::<IpAddr>().is_ok() {
        return trimmed;
    }
    let labels: Vec<&str> = trimmed.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return trimmed;
    }
    let last = labels[labels.len() - 1];
    let second_last = labels[labels.len() - 2];
    let multi_part_cctld = last.len() == 2
        && matches!(
            second_last,
            "co" | "com" | "org" | "net" | "gov" | "edu" | "ac" | "ne" | "or" | "go" | "gr" | "lg"
        );
    let take = if multi_part_cctld && labels.len() >= 3 {
        3
    } else {
        2
    };
    labels[labels.len() - take..].join(".")
}

struct JarState {
    store: CookieStore,
    /// Monotonic write sequence per `(domain, path, name)` for oldest-first eviction.
    order: HashMap<CookieKey, u64>,
    clock: u64,
}

impl JarState {
    fn new(store: CookieStore) -> Self {
        let mut state = Self {
            store,
            order: HashMap::new(),
            clock: 0,
        };
        let keys: Vec<CookieKey> = state
            .store
            .iter_unexpired()
            .filter_map(|c| {
                Some((
                    c.domain.as_cow()?.into_owned(),
                    c.path.as_ref().to_owned(),
                    c.name().to_owned(),
                ))
            })
            .collect();
        for key in keys {
            state.clock += 1;
            state.order.insert(key, state.clock);
        }
        state.enforce_limits(None);
        state
    }

    fn insert_cookie(&mut self, cookie: Cookie<'static>, url: &url::Url) -> bool {
        let key = cookie.domain.as_cow().map(|d| {
            (
                d.into_owned(),
                cookie.path.as_ref().to_owned(),
                cookie.name().to_owned(),
            )
        });
        if self.store.insert(cookie, url).is_ok() {
            if let Some(key) = key {
                self.clock += 1;
                self.order.insert(key, self.clock);
            }
            true
        } else {
            false
        }
    }

    fn remove_key(&mut self, key: &CookieKey) {
        self.store.remove(&key.0, &key.1, &key.2);
        self.order.remove(key);
    }

    /// Purges expired cookies and enforces per-registrable-domain and global
    /// cookie caps by evicting the oldest cookies first.
    fn enforce_limits(&mut self, focus_reg_domain: Option<&str>) {
        // 1. Purge all expired cookies first.
        let expired: Vec<CookieKey> = self
            .store
            .iter_any()
            .filter(|c| c.is_expired())
            .filter_map(|c| {
                Some((
                    c.domain.as_cow()?.into_owned(),
                    c.path.as_ref().to_owned(),
                    c.name().to_owned(),
                ))
            })
            .collect();
        for key in &expired {
            self.remove_key(key);
        }

        // 2. Enforce per-registrable-domain cap.
        if let Some(target) = focus_reg_domain {
            let mut domain_keys: Vec<(u64, CookieKey)> = self
                .store
                .iter_unexpired()
                .filter_map(|c| {
                    let domain = c.domain.as_cow()?.into_owned();
                    if registrable_domain(&domain) != target {
                        return None;
                    }
                    let key = (domain, c.path.as_ref().to_owned(), c.name().to_owned());
                    let seq = self.order.get(&key).copied().unwrap_or(0);
                    Some((seq, key))
                })
                .collect();
            if domain_keys.len() > MAX_COOKIES_PER_DOMAIN {
                domain_keys.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let excess = domain_keys.len() - MAX_COOKIES_PER_DOMAIN;
                for (_, key) in domain_keys.into_iter().take(excess) {
                    self.remove_key(&key);
                }
            }
        } else {
            let mut by_domain: HashMap<String, Vec<(u64, CookieKey)>> = HashMap::new();
            for c in self.store.iter_unexpired() {
                let Some(domain) = c.domain.as_cow().map(|d| d.into_owned()) else {
                    continue;
                };
                let reg = registrable_domain(&domain);
                let key = (domain, c.path.as_ref().to_owned(), c.name().to_owned());
                let seq = self.order.get(&key).copied().unwrap_or(0);
                by_domain.entry(reg).or_default().push((seq, key));
            }
            for (_, mut entries) in by_domain {
                if entries.len() > MAX_COOKIES_PER_DOMAIN {
                    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                    let excess = entries.len() - MAX_COOKIES_PER_DOMAIN;
                    for (_, key) in entries.into_iter().take(excess) {
                        self.remove_key(&key);
                    }
                }
            }
        }

        // 3. Enforce global cookie cap.
        let total = self.store.iter_unexpired().count();
        if total > MAX_TOTAL_COOKIES {
            let mut all_keys: Vec<(u64, CookieKey)> = self
                .store
                .iter_unexpired()
                .filter_map(|c| {
                    let key = (
                        c.domain.as_cow()?.into_owned(),
                        c.path.as_ref().to_owned(),
                        c.name().to_owned(),
                    );
                    let seq = self.order.get(&key).copied().unwrap_or(0);
                    Some((seq, key))
                })
                .collect();
            if all_keys.len() > MAX_TOTAL_COOKIES {
                all_keys.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let excess = all_keys.len() - MAX_TOTAL_COOKIES;
                for (_, key) in all_keys.into_iter().take(excess) {
                    self.remove_key(&key);
                }
            }
        }
    }
}

struct FlushControl {
    dirty: bool,
    first_dirty: Instant,
    last_dirty: Instant,
    shutdown: bool,
}

struct Shared {
    state: Mutex<JarState>,
    /// Where persistent cookies are saved.
    file: Option<PathBuf>,
    /// Held while saving, so concurrent saves do not race.
    saving: Mutex<()>,
    control: Mutex<FlushControl>,
    notify: Condvar,
}

impl Shared {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, JarState> {
        // A panic while holding the lock leaves a usable store.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes the persistent cookies to the jar's file (atomically, through
    /// a temporary file); errors leave the old file.
    fn save_now(&self) {
        let Some(file) = &self.file else {
            return;
        };
        let _saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let result = (|| -> Result<()> {
            let mut bytes = Vec::new();
            {
                let state = self.lock_state();
                cookie_store::serde::json::save(&state.store, &mut bytes)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            }
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Other browser processes or threads may save the same jar.
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let temporary = file.with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
            std::fs::write(&temporary, bytes)?;
            if let Err(error) = std::fs::rename(&temporary, file) {
                let _ = std::fs::remove_file(&temporary);
                return Err(error.into());
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("aero: saving cookies to {}: {error:#}", file.display());
        }
    }
}

fn flusher_loop(shared: Arc<Shared>) {
    loop {
        let mut ctrl = shared.control.lock().unwrap_or_else(|e| e.into_inner());
        while !ctrl.dirty && !ctrl.shutdown {
            ctrl = shared.notify.wait(ctrl).unwrap_or_else(|e| e.into_inner());
        }
        if ctrl.shutdown {
            let should_flush = ctrl.dirty;
            ctrl.dirty = false;
            drop(ctrl);
            if should_flush {
                shared.save_now();
            }
            break;
        }
        loop {
            if ctrl.shutdown {
                break;
            }
            let since_last = ctrl.last_dirty.elapsed();
            let since_first = ctrl.first_dirty.elapsed();
            if since_last >= FLUSH_DEBOUNCE || since_first >= MAX_FLUSH_DELAY {
                break;
            }
            let wait_for = (FLUSH_DEBOUNCE - since_last).min(MAX_FLUSH_DELAY - since_first);
            let (next_ctrl, _) = shared
                .notify
                .wait_timeout(ctrl, wait_for)
                .unwrap_or_else(|e| e.into_inner());
            ctrl = next_ctrl;
        }
        let should_flush = ctrl.dirty;
        let shutdown = ctrl.shutdown;
        ctrl.dirty = false;
        drop(ctrl);
        if should_flush {
            shared.save_now();
        }
        if shutdown {
            break;
        }
    }
}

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
    shared: Arc<Shared>,
    flusher: Option<std::thread::JoinHandle<()>>,
}

impl Drop for CookieJar {
    fn drop(&mut self) {
        if let Some(handle) = self.flusher.take() {
            {
                let mut ctrl = self
                    .shared
                    .control
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                ctrl.shutdown = true;
            }
            self.shared.notify.notify_all();
            let _ = handle.join();
        } else if self.shared.file.is_some() {
            // Fallback if spawning the flusher thread failed.
            self.flush();
        }
    }
}

impl Default for CookieJar {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl CookieJar {
    /// A jar that lasts as long as the process.
    pub fn in_memory() -> Self {
        let now = Instant::now();
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(JarState::new(CookieStore::default())),
                file: None,
                saving: Mutex::new(()),
                control: Mutex::new(FlushControl {
                    dirty: false,
                    first_dirty: now,
                    last_dirty: now,
                    shutdown: false,
                }),
                notify: Condvar::new(),
            }),
            flusher: None,
        }
    }

    /// A jar loaded from `file` (missing or unreadable: empty) that saves its
    /// persistent cookies there via a coalesced background flusher.
    pub fn persistent(file: &Path) -> Self {
        let store = std::fs::File::open(file)
            .ok()
            .and_then(|f| cookie_store::serde::json::load(std::io::BufReader::new(f)).ok())
            .unwrap_or_default();
        let now = Instant::now();
        let shared = Arc::new(Shared {
            state: Mutex::new(JarState::new(store)),
            file: Some(file.to_owned()),
            saving: Mutex::new(()),
            control: Mutex::new(FlushControl {
                dirty: false,
                first_dirty: now,
                last_dirty: now,
                shutdown: false,
            }),
            notify: Condvar::new(),
        });
        let bg = Arc::clone(&shared);
        let flusher = std::thread::Builder::new()
            .name("aero-cookies".into())
            .spawn(move || flusher_loop(bg))
            .ok();
        Self { shared, flusher }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, JarState> {
        self.shared.lock_state()
    }

    /// The `Cookie` header for a request to `url`, if any cookie matches.
    pub fn request_header(&self, url: &url::Url) -> Option<String> {
        let state = self.lock();
        let pairs: Vec<String> = state
            .store
            .get_request_values(url)
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    /// Stores the `Set-Cookie` headers of a response from `url`.
    pub fn store_response<'a>(&self, url: &url::Url, headers: impl Iterator<Item = &'a str>) {
        let mut changed = false;
        {
            let mut state = self.lock();
            for header in headers {
                if let Ok(cookie) = Cookie::parse(header, url) {
                    changed |= state.insert_cookie(cookie.into_owned(), url);
                }
            }
            if changed {
                let reg = url.host_str().map(registrable_domain);
                state.enforce_limits(reg.as_deref());
            }
        }
        if changed {
            self.mark_dirty();
        }
    }

    /// `document.cookie` for a document at `url`: the matching cookies
    /// that are not HttpOnly, in request order.
    pub fn document_cookies(&self, url: &url::Url) -> String {
        if !matches!(url.scheme(), "http" | "https") {
            return String::new();
        }
        let state = self.lock();
        let mut cookies = state.store.matches(url);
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
        let Ok(raw) = RawCookie::parse(text.to_owned()) else {
            return;
        };
        if raw.http_only() == Some(true) {
            return;
        }
        let Ok(cookie) = Cookie::try_from_raw_cookie(&raw, url) else {
            return;
        };
        let stored = {
            let mut state = self.lock();
            let ok = state.insert_cookie(cookie.into_owned(), url);
            if ok {
                let reg = url.host_str().map(registrable_domain);
                state.enforce_limits(reg.as_deref());
            }
            ok
        };
        if stored {
            self.mark_dirty();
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

    /// Schedules a debounced background write to `cookies.json`.
    fn mark_dirty(&self) {
        if self.shared.file.is_none() {
            return;
        }
        if self.flusher.is_none() {
            self.shared.save_now();
            return;
        }
        let now = Instant::now();
        {
            let mut ctrl = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !ctrl.dirty {
                ctrl.dirty = true;
                ctrl.first_dirty = now;
            }
            ctrl.last_dirty = now;
        }
        self.shared.notify.notify_one();
    }

    /// Synchronously writes all persistent cookies to disk immediately.
    pub fn flush(&self) {
        if self.shared.file.is_none() {
            return;
        }
        {
            let mut ctrl = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            ctrl.dirty = false;
        }
        self.shared.save_now();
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

    #[test]
    fn explicit_flush_persists_before_drop() {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aero-cookies-flush-{}-{seq}", std::process::id()));
        let file = dir.join("cookies.json");
        let _ = std::fs::remove_dir_all(&dir);
        let page = url("https://flush.test/");
        let jar = CookieJar::persistent(&file);
        jar.set_document_cookie(&page, "token=xyz; Max-Age=3600; Path=/");
        jar.flush();
        // Readable from disk immediately without dropping `jar`.
        let reopened = CookieJar::persistent(&file);
        assert_eq!(reopened.document_cookies(&page), "token=xyz");
        drop(reopened);
        drop(jar);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cookie_caps_evict_oldest_per_domain_and_globally() {
        let jar = CookieJar::in_memory();
        // Per-registrable-domain cap across subdomains.
        let sub_a = url("https://a.cap.test/");
        let sub_b = url("https://b.cap.test/");
        for i in 0..100 {
            jar.set_document_cookie(&sub_a, &format!("ka{i}=v; Max-Age=3600; Path=/"));
        }
        for i in 0..120 {
            jar.set_document_cookie(&sub_b, &format!("kb{i}=v; Max-Age=3600; Path=/"));
        }
        let state = jar.lock();
        let cap_domain_count = state
            .store
            .iter_unexpired()
            .filter(|c| {
                c.domain
                    .as_cow()
                    .is_some_and(|d| registrable_domain(&d) == "cap.test")
            })
            .count();
        assert_eq!(cap_domain_count, MAX_COOKIES_PER_DOMAIN);
        // Oldest cookies (`ka0`..`ka39`) were evicted; newest (`kb119`) remain.
        assert!(state.store.get("a.cap.test", "/", "ka0").is_none());
        assert!(state.store.get("a.cap.test", "/", "ka39").is_none());
        assert!(state.store.get("a.cap.test", "/", "ka40").is_some());
        assert!(state.store.get("b.cap.test", "/", "kb119").is_some());
        drop(state);

        // Global cap across many domains.
        let global_jar = CookieJar::in_memory();
        for site in 0..35 {
            let u = url(&format!("https://site{site}.example/"));
            let headers: Vec<String> = (0..100)
                .map(|i| format!("c{i}=1; Max-Age=3600; Path=/"))
                .collect();
            global_jar.store_response(&u, headers.iter().map(String::as_str));
        }
        let state = global_jar.lock();
        let total = state.store.iter_unexpired().count();
        assert_eq!(total, MAX_TOTAL_COOKIES);
        // Earliest domain's cookies were evicted first; newest domain's remain.
        assert!(state.store.get("site0.example", "/", "c0").is_none());
        assert!(state.store.get("site34.example", "/", "c99").is_some());
    }
}
