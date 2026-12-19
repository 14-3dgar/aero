//! The session's HTTP cache: a private, in-memory cache of GET responses
//! (RFC 9111), shared by every document a [`super::Fetcher`] loads for.
//!
//! A 200 response is stored unless it says `no-store` or its request
//! carried credentials (`Authorization`) or cache directives of its own. It
//! is fresh for its `max-age`, else until `Expires`, else for a tenth of the
//! time since `Last-Modified` (the heuristic of §4.2.2, at most a day). A
//! fresh entry answers without a request; a stale one with a validator is
//! revalidated (`If-None-Match` / `If-Modified-Since`), and a 304 answer
//! reuses its body. `Vary` is honoured by comparing the request headers it
//! names. Entries are bounded in size and count, least recently used first
//! out.
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Minimum freshness lifetime for persisting an entry to the disk cache.
const MIN_DISK_LIFETIME: Duration = Duration::from_secs(60);

/// Largest response body kept (16 MiB, enough for large JS bundles).
const MAX_ENTRY_BYTES: usize = 16 << 20;
/// Bound on all kept bodies in RAM.
const MAX_TOTAL_BYTES: usize = 96 << 20;
const MAX_ENTRIES: usize = 4096;
/// Bound on all persisted entries on disk (256 MiB).
const MAX_DISK_BYTES: u64 = 256 << 20;
/// Maximum pending writes queued for the background disk cache writer.
const DISK_WRITE_QUEUE_CAPACITY: usize = 64;
/// Longest heuristic freshness lifetime.
const MAX_HEURISTIC: Duration = Duration::from_secs(24 * 60 * 60);
/// Upper bound on parsed `Age` and `max-age` values (10 years).
const MAX_FRESHNESS_SECS: u64 = 315_360_000;

/// Process-wide sequence number for collision-free atomic temp filenames.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A stored response.
#[derive(Clone)]
pub(super) struct Stored {
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub mime_type: Option<String>,
    pub charset: Option<String>,
    pub body: Arc<Vec<u8>>,
}

struct Entry {
    stored: Stored,
    /// The request header values the response varies on (lowercase names).
    vary: Vec<(String, Option<String>)>,
    /// When the response was received, and its age then (`Age` header and
    /// the time since its `Date`).
    received: Instant,
    initial_age: Duration,
    lifetime: Duration,
    etag: Option<String>,
    last_modified: Option<String>,
    used: u64,
}

impl Entry {
    fn fresh(&self, now: Instant) -> bool {
        self.initial_age
            .saturating_add(now.saturating_duration_since(self.received))
            < self.lifetime
    }
}

/// What the cache has for a request.
pub(super) enum Lookup {
    /// Use this response as it is.
    Fresh(Stored),
    /// Revalidate with these conditional headers; a 304 answer takes
    /// [`HttpCache::revalidated`].
    Stale(Vec<(&'static str, String)>),
    Miss,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    bytes: usize,
    clock: u64,
}

impl State {
    fn insert_and_evict(&mut self, key: String, entry: Entry) {
        self.bytes += entry.stored.body.len();
        if let Some(old) = self.entries.insert(key, entry) {
            self.bytes -= old.stored.body.len();
        }
        self.evict_lru();
    }

    fn evict_lru(&mut self) {
        while self.bytes > MAX_TOTAL_BYTES || self.entries.len() > MAX_ENTRIES {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.bytes -= entry.stored.body.len();
            }
        }
    }
}

struct DiskWrite {
    url_key: String,
    meta: DiskMeta,
    body: Arc<Vec<u8>>,
}

#[derive(Default)]
pub(super) struct HttpCache {
    state: Mutex<State>,
    dir: Option<PathBuf>,
    disk_writer: Option<mpsc::SyncSender<DiskWrite>>,
    writer_thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for HttpCache {
    fn drop(&mut self) {
        // Closing the sender signals the writer thread to drain queued writes and exit.
        self.disk_writer.take();
        if let Some(handle) = self.writer_thread.take() {
            let _ = handle.join();
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct DiskMeta {
    url: String,
    status_text: String,
    headers: Vec<(String, String)>,
    mime_type: Option<String>,
    charset: Option<String>,
    vary: Vec<(String, Option<String>)>,
    etag: Option<String>,
    last_modified: Option<String>,
    stored_unix_secs: u64,
    initial_age_secs: u64,
    lifetime_secs: u64,
}

fn disk_stem(dir: &Path, url_key: &str) -> PathBuf {
    let digest = Sha256::digest(url_key.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    dir.join(hex)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn write_disk_entry(dir: &Path, write: &DiskWrite) -> u64 {
    if std::fs::create_dir_all(dir).is_err() {
        return 0;
    }
    let stem = disk_stem(dir, &write.url_key);
    let body_path = stem.with_extension("body");
    let meta_path = stem.with_extension("json");
    let Ok(meta_bytes) = serde_json::to_vec(&write.meta) else {
        return 0;
    };
    if write_atomic(&body_path, &write.body).is_err() {
        return 0;
    }
    if write_atomic(&meta_path, &meta_bytes).is_err() {
        let _ = std::fs::remove_file(&body_path);
        return 0;
    }
    (write.body.len() + meta_bytes.len()) as u64
}

/// Scans `dir` and removes the oldest cache entries (`.body`/`.json` pairs)
/// until total disk usage is at most `max_bytes`. Returns the remaining bytes.
fn prune_disk_cache(dir: &Path, max_bytes: u64) -> u64 {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return 0;
    };
    struct DiskItem {
        bytes: u64,
        mtime: SystemTime,
        paths: Vec<PathBuf>,
    }
    let mut by_stem: HashMap<String, DiskItem> = HashMap::new();
    let mut total: u64 = 0;
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(ext, "body" | "json") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let len = metadata.len();
        let mtime = metadata.modified().unwrap_or(UNIX_EPOCH);
        let Some(stem) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        total = total.saturating_add(len);
        by_stem
            .entry(stem)
            .and_modify(|item| {
                item.bytes = item.bytes.saturating_add(len);
                if mtime > item.mtime {
                    item.mtime = mtime;
                }
                item.paths.push(path.clone());
            })
            .or_insert_with(|| DiskItem {
                bytes: len,
                mtime,
                paths: vec![path],
            });
    }
    if total <= max_bytes {
        return total;
    }
    let mut items: Vec<(String, DiskItem)> = by_stem.into_iter().collect();
    items.sort_by(|(a_stem, a), (b_stem, b)| a.mtime.cmp(&b.mtime).then_with(|| a_stem.cmp(b_stem)));
    for (_, item) in items {
        if total <= max_bytes {
            break;
        }
        for path in item.paths {
            let _ = std::fs::remove_file(path);
        }
        total = total.saturating_sub(item.bytes);
    }
    total
}

fn disk_writer_loop(dir: PathBuf, rx: mpsc::Receiver<DiskWrite>, max_disk_bytes: u64) {
    let mut estimated_bytes = prune_disk_cache(&dir, max_disk_bytes);
    while let Ok(write) = rx.recv() {
        let written = write_disk_entry(&dir, &write);
        estimated_bytes = estimated_bytes.saturating_add(written);
        if estimated_bytes > max_disk_bytes {
            estimated_bytes = prune_disk_cache(&dir, max_disk_bytes);
        }
    }
}

fn load_from_disk(dir: &Path, url_key: &str, clock: u64) -> Option<Entry> {
    let stem = disk_stem(dir, url_key);
    let meta_bytes = std::fs::read(stem.with_extension("json")).ok()?;
    let meta: DiskMeta = serde_json::from_slice(&meta_bytes).ok()?;
    if meta.url != url_key {
        return None;
    }
    let body = std::fs::read(stem.with_extension("body")).ok()?;
    if body.len() > MAX_ENTRY_BYTES {
        return None;
    }
    let elapsed = now_unix_secs().saturating_sub(meta.stored_unix_secs);
    let initial_age = Duration::from_secs(
        meta.initial_age_secs
            .min(MAX_FRESHNESS_SECS)
            .saturating_add(elapsed)
            .min(MAX_FRESHNESS_SECS),
    );
    Some(Entry {
        stored: Stored {
            status_text: meta.status_text,
            headers: meta.headers,
            mime_type: meta.mime_type,
            charset: meta.charset,
            body: Arc::new(body),
        },
        vary: meta.vary,
        received: Instant::now(),
        initial_age,
        lifetime: Duration::from_secs(meta.lifetime_secs.min(MAX_FRESHNESS_SECS)),
        etag: meta.etag,
        last_modified: meta.last_modified,
        used: clock,
    })
}

/// The cache key of a URL: without its fragment.
fn key(url: &url::Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    url.into()
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The directives of a `Cache-Control` value: lowercase names with their
/// (unquoted) arguments.
fn directives(value: Option<&str>) -> Vec<(String, Option<String>)> {
    value
        .unwrap_or_default()
        .split(',')
        .filter_map(|part| {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            let (name, argument) = match part.split_once('=') {
                Some((name, argument)) => {
                    (name, Some(argument.trim().trim_matches('"').to_owned()))
                }
                None => (part, None),
            };
            Some((name.trim().to_ascii_lowercase(), argument))
        })
        .collect()
}

/// Whether a request bypasses the cache: it sends credentials or cache
/// directives (a page's `Cache-Control`, `Pragma`, conditional headers).
pub(super) fn bypasses(request_headers: &[(String, String)]) -> bool {
    request_headers.iter().any(|(name, _)| {
        let name = name.to_ascii_lowercase();
        matches!(
            name.as_str(),
            "authorization" | "cache-control" | "pragma" | "range"
        ) || name.starts_with("if-")
    })
}

impl HttpCache {
    pub(super) fn persistent(dir: PathBuf) -> Self {
        Self::persistent_with_disk_cap(dir, MAX_DISK_BYTES)
    }

    fn persistent_with_disk_cap(dir: PathBuf, max_disk_bytes: u64) -> Self {
        let (tx, rx) = mpsc::sync_channel(DISK_WRITE_QUEUE_CAPACITY);
        let writer_dir = dir.clone();
        let writer_thread = std::thread::Builder::new()
            .name("aero-http-cache".into())
            .spawn(move || disk_writer_loop(writer_dir, rx, max_disk_bytes))
            .ok();
        let disk_writer = writer_thread.as_ref().map(|_| tx);
        Self {
            state: Mutex::default(),
            dir: Some(dir),
            disk_writer,
            writer_thread,
        }
    }

    /// The cache's answer for a GET of `url` whose sent headers are `sent`.
    pub(super) fn lookup(&self, url: &url::Url, sent: &[(String, String)]) -> Lookup {
        let k = key(url);
        let clock = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.clock += 1;
            let clock = state.clock;
            if let Some(entry) = state.entries.get_mut(&k) {
                return Self::check_entry(entry, sent, clock);
            }
            clock
        };
        let Some(dir) = &self.dir else {
            return Lookup::Miss;
        };
        let Some(mut entry) = load_from_disk(dir, &k, clock) else {
            return Lookup::Miss;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.clock += 1;
        let used = state.clock;
        entry.used = used;
        state.insert_and_evict(k.clone(), entry);
        state
            .entries
            .get_mut(&k)
            .map_or(Lookup::Miss, |entry| Self::check_entry(entry, sent, used))
    }

    fn check_entry(entry: &mut Entry, sent: &[(String, String)], clock: u64) -> Lookup {
        let matches = entry
            .vary
            .iter()
            .all(|(name, value)| header(sent, name).map(str::trim) == value.as_deref());
        if !matches {
            return Lookup::Miss;
        }
        entry.used = clock;
        if entry.fresh(Instant::now()) {
            return Lookup::Fresh(entry.stored.clone());
        }
        let mut conditions = Vec::new();
        if let Some(etag) = &entry.etag {
            conditions.push(("If-None-Match", etag.clone()));
        }
        if let Some(modified) = &entry.last_modified {
            conditions.push(("If-Modified-Since", modified.clone()));
        }
        if conditions.is_empty() {
            Lookup::Miss
        } else {
            Lookup::Stale(conditions)
        }
    }

    /// A 304 answered the revalidation of `url`: the entry takes the new
    /// headers (§4.3.4) and is fresh again; its response is returned.
    pub(super) fn revalidated(
        &self,
        url: &url::Url,
        headers: &[(String, String)],
    ) -> Option<Stored> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let entry = state.entries.get_mut(&key(url))?;
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("content-length") {
                continue;
            }
            match entry
                .stored
                .headers
                .iter_mut()
                .find(|(stored, _)| stored.eq_ignore_ascii_case(name))
            {
                Some(stored) => stored.1 = value.clone(),
                None => entry.stored.headers.push((name.clone(), value.clone())),
            }
        }
        let now = SystemTime::now();
        let (lifetime, initial_age) = freshness(&entry.stored.headers, now);
        entry.lifetime = lifetime;
        entry.initial_age = initial_age;
        entry.received = Instant::now();
        entry.etag = header(&entry.stored.headers, "etag").map(str::to_owned);
        entry.last_modified = header(&entry.stored.headers, "last-modified").map(str::to_owned);
        Some(entry.stored.clone())
    }

    /// Stores a 200 response to a GET of `url` sent with `sent`, when it
    /// may be.
    pub(super) fn store(&self, url: &url::Url, sent: &[(String, String)], stored: Stored) {
        let control = directives(header(&stored.headers, "cache-control"));
        if control.iter().any(|(name, _)| name == "no-store") || stored.body.len() > MAX_ENTRY_BYTES
        {
            return;
        }
        let vary_names: Vec<String> = header(&stored.headers, "vary")
            .unwrap_or_default()
            .split(',')
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        if vary_names.iter().any(|name| name == "*") {
            return;
        }
        let vary: Vec<(String, Option<String>)> = vary_names
            .into_iter()
            .map(|name| {
                let value = header(sent, &name).map(|value| value.trim().to_owned());
                (name, value)
            })
            .collect();
        let (lifetime, initial_age) = freshness(&stored.headers, SystemTime::now());
        let etag = header(&stored.headers, "etag").map(str::to_owned);
        let last_modified = header(&stored.headers, "last-modified").map(str::to_owned);
        if lifetime.is_zero() && etag.is_none() && last_modified.is_none() {
            // Never fresh and cannot be revalidated: of no use.
            return;
        }
        let k = key(url);
        let disk_write = self
            .disk_writer
            .as_ref()
            .filter(|_| lifetime >= MIN_DISK_LIFETIME)
            .map(|writer| {
                let write = DiskWrite {
                    url_key: k.clone(),
                    meta: DiskMeta {
                        url: k.clone(),
                        status_text: stored.status_text.clone(),
                        headers: stored.headers.clone(),
                        mime_type: stored.mime_type.clone(),
                        charset: stored.charset.clone(),
                        vary: vary.clone(),
                        etag: etag.clone(),
                        last_modified: last_modified.clone(),
                        stored_unix_secs: now_unix_secs(),
                        initial_age_secs: initial_age.as_secs(),
                        lifetime_secs: lifetime.as_secs(),
                    },
                    body: Arc::clone(&stored.body),
                };
                (writer, write)
            });
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.clock += 1;
            let used = state.clock;
            let entry = Entry {
                stored,
                vary,
                received: Instant::now(),
                initial_age,
                lifetime,
                etag,
                last_modified,
                used,
            };
            state.insert_and_evict(k, entry);
        }
        if let Some((writer, write)) = disk_write {
            // Bounded non-blocking enqueue: drop excess writes when saturated so
            // disk I/O never stalls fetch workers.
            let _ = writer.try_send(write);
        }
    }
}

/// Parses an RFC 9111 delta-seconds value (`Age` or `max-age`), clamping huge
/// values to [`MAX_FRESHNESS_SECS`] so duration arithmetic never overflows.
fn parse_delta_seconds(value: &str) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs = value
        .parse::<u64>()
        .unwrap_or(MAX_FRESHNESS_SECS)
        .min(MAX_FRESHNESS_SECS);
    Some(Duration::from_secs(secs))
}

/// The freshness lifetime of a response with `headers` received at `now`,
/// and its age then (§4.2.1, §4.2.3).
fn freshness(headers: &[(String, String)], now: SystemTime) -> (Duration, Duration) {
    let control = directives(header(headers, "cache-control"));
    let date = header(headers, "date").and_then(parse_http_date);
    let age = header(headers, "age")
        .and_then(parse_delta_seconds)
        .unwrap_or(Duration::ZERO);
    let apparent = date.map_or(Duration::ZERO, |date| {
        now.duration_since(date).unwrap_or_default()
    });
    let initial_age = age.max(apparent);
    if control.iter().any(|(name, _)| name == "no-cache") {
        return (Duration::ZERO, initial_age);
    }
    if let Some(lifetime) = control
        .iter()
        .find(|(name, _)| name == "max-age")
        .and_then(|(_, argument)| parse_delta_seconds(argument.as_deref()?))
    {
        return (lifetime, initial_age);
    }
    if let Some(expires) = header(headers, "expires") {
        // An invalid date (often "0") means already expired.
        let lifetime = parse_http_date(expires)
            .and_then(|expires| expires.duration_since(date.unwrap_or(now)).ok())
            .unwrap_or_default();
        return (lifetime, initial_age);
    }
    if let Some(modified) = header(headers, "last-modified").and_then(parse_http_date) {
        let since = date
            .unwrap_or(now)
            .duration_since(modified)
            .unwrap_or_default();
        return ((since / 10).min(MAX_HEURISTIC), initial_age);
    }
    (Duration::ZERO, initial_age)
}

/// Parses an IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`), the HTTP date
/// format senders must use (RFC 9110 §5.6.7).
pub(super) fn parse_http_date(text: &str) -> Option<SystemTime> {
    let mut parts = text.trim().split_ascii_whitespace();
    let _weekday = parts.next()?;
    let day: u64 = parts.next()?.parse().ok()?;
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month_name = parts.next()?;
    let month = MONTHS.iter().position(|month| *month == month_name)? as u64 + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts
        .next()?
        .split(':')
        .map(|part| part.parse::<u64>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    if parts.next()? != "GMT"
        || !(1..=31).contains(&day)
        || !(1970..=9999).contains(&year)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm), using checked
    // arithmetic throughout.
    let (y, m) = if month <= 2 {
        (year.checked_sub(1)?, month.checked_add(9)?)
    } else {
        (year, month.checked_sub(3)?)
    };
    let era = y.div_euclid(400);
    let year_of_era = u64::try_from(y.checked_sub(era.checked_mul(400)?)?).ok()?;
    let day_of_year = 153u64
        .checked_mul(m)?
        .checked_add(2)?
        .checked_div(5)?
        .checked_add(day)?
        .checked_sub(1)?;
    let day_of_era = year_of_era
        .checked_mul(365)?
        .checked_add(year_of_era / 4)?
        .checked_sub(year_of_era / 100)?
        .checked_add(day_of_year)?;
    let days = era
        .checked_mul(146_097)?
        .checked_add(i64::try_from(day_of_era).ok()?)?
        .checked_sub(719_468)?;
    let time_of_day = i64::try_from(
        hour.checked_mul(3600)?
            .checked_add(minute.checked_mul(60)?)?
            .checked_add(second)?,
    )
    .ok()?;
    let seconds = days.checked_mul(86_400)?.checked_add(time_of_day)?;
    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heuristic_freshness_of_a_static_file() {
        let headers: Vec<(String, String)> = [
            ("Date", "Fri, 27 Nov 2026 14:28:06 GMT"),
            ("last-modified", "Fri, 27 Nov 2026 08:01:06 GMT"),
            ("etag", "W/\"299b4-6613d764e3480\""),
        ]
        .iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect();
        let now = parse_http_date("Fri, 27 Nov 2026 14:28:07 GMT").unwrap();
        let (lifetime, age) = freshness(&headers, now);
        assert_eq!((lifetime.as_secs(), age.as_secs()), (2322, 1));
    }

    #[test]
    fn http_dates_parse() {
        let date = parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        assert_eq!(
            date.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            784_111_777
        );
        assert!(parse_http_date("0").is_none());
        assert!(parse_http_date("Sun, 06 Nov 1994 08:49:37 PST").is_none());
    }

    #[test]
    fn freshness_follows_max_age_expires_and_the_heuristic() {
        let now = UNIX_EPOCH + Duration::from_secs(784_111_777);
        let h = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        };
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        assert_eq!(
            freshness(
                &h(&[("Cache-Control", "public, max-age=60"), ("Date", date)]),
                now
            )
            .0,
            Duration::from_secs(60)
        );
        assert_eq!(
            freshness(&h(&[("Cache-Control", "no-cache, max-age=60")]), now).0,
            Duration::ZERO
        );
        assert_eq!(
            freshness(
                &h(&[("Date", date), ("Expires", "Sun, 06 Nov 1994 08:59:37 GMT")]),
                now
            )
            .0,
            Duration::from_secs(600)
        );
        assert_eq!(
            freshness(&h(&[("Date", date), ("Expires", "0")]), now).0,
            Duration::ZERO
        );
        // Modified 1000 s before the response: fresh for 100 s.
        assert_eq!(
            freshness(
                &h(&[
                    ("Date", date),
                    ("Last-Modified", "Sun, 06 Nov 1994 08:32:57 GMT")
                ]),
                now
            )
            .0,
            Duration::from_secs(100)
        );
        // An Age header counts towards the age.
        assert_eq!(
            freshness(&h(&[("Date", date), ("Age", "30")]), now).1,
            Duration::from_secs(30)
        );
    }

    #[test]
    fn huge_age_and_extreme_dates_never_panic() {
        let now = SystemTime::now();
        let h = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        };

        // Age: u64::MAX must clamp and never panic in Duration::add.
        let headers = h(&[
            ("Cache-Control", "public, max-age=18446744073709551615"),
            ("Age", "18446744073709551615"),
        ]);
        let (lifetime, age) = freshness(&headers, now);
        assert_eq!(lifetime, Duration::from_secs(MAX_FRESHNESS_SECS));
        assert_eq!(age, Duration::from_secs(MAX_FRESHNESS_SECS));

        // Even an Entry directly constructed with Duration::MAX initial_age must not panic.
        let extreme_entry = Entry {
            stored: Stored {
                status_text: "OK".into(),
                headers: headers.clone(),
                mime_type: None,
                charset: None,
                body: Arc::new(b"hi".to_vec()),
            },
            vary: Vec::new(),
            received: Instant::now() - Duration::from_secs(5),
            initial_age: Duration::MAX,
            lifetime: Duration::from_secs(60),
            etag: None,
            last_modified: None,
            used: 1,
        };
        assert!(!extreme_entry.fresh(Instant::now()));

        // Store and lookup through HttpCache with Age: u64::MAX.
        let cache = HttpCache::default();
        let url = url::Url::parse("https://example.test/huge-age").unwrap();
        cache.store(
            &url,
            &[],
            Stored {
                status_text: "OK".into(),
                headers,
                mime_type: None,
                charset: None,
                body: Arc::new(b"ok".to_vec()),
            },
        );
        assert!(matches!(cache.lookup(&url, &[]), Lookup::Miss));

        // Extreme / out-of-range Date & Expires years must return None without panicking.
        for bad in [
            "Sun, 06 Nov 1969 08:49:37 GMT",
            "Sun, 06 Nov 10000 08:49:37 GMT",
            "Sun, 06 Nov -9223372036854775808 08:49:37 GMT",
            "Sun, 06 Nov 9223372036854775807 08:49:37 GMT",
            "Sun, 06 Nov -1 08:49:37 GMT",
            "Sun, 06 Nov 0 08:49:37 GMT",
            "Sun, 32 Nov 2026 08:49:37 GMT",
            "Sun, 00 Nov 2026 08:49:37 GMT",
        ] {
            assert!(parse_http_date(bad).is_none(), "expected None for {bad}");
            let _ = freshness(&h(&[("Date", bad), ("Expires", bad)]), now);
        }
        assert!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT").is_some());
        assert!(parse_http_date("Fri, 31 Dec 9999 23:59:59 GMT").is_some());
    }

    #[test]
    fn disk_cache_persists_in_background_and_prunes_oldest() {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aero-http-cache-prune-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let make_stored = |size: usize| Stored {
            status_text: "OK".into(),
            headers: vec![("Cache-Control".into(), "public, max-age=3600".into())],
            mime_type: Some("application/javascript".into()),
            charset: None,
            body: Arc::new(vec![b'x'; size]),
        };

        // Disk cap of 3 KiB: storing three 1.5 KiB entries must prune the oldest.
        {
            let cache = HttpCache::persistent_with_disk_cap(dir.clone(), 3072);
            for i in 0..3 {
                let u = url::Url::parse(&format!("https://example.test/asset-{i}.js")).unwrap();
                cache.store(&u, &[], make_stored(1400));
                // Give coarse filesystem mtime a distinct tick between files.
                std::thread::sleep(Duration::from_millis(20));
            }
        } // Drop joins background writer thread so all writes + prunes complete.

        // Verify total bytes on disk do not exceed the cap.
        let disk_bytes: u64 = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();
        assert!(disk_bytes <= 3072, "disk_bytes={disk_bytes} exceeded cap");

        // Reopen cache: newest entry must load fresh from disk.
        let reopened = HttpCache::persistent_with_disk_cap(dir.clone(), 3072);
        let newest = url::Url::parse("https://example.test/asset-2.js").unwrap();
        assert!(matches!(reopened.lookup(&newest, &[]), Lookup::Fresh(_)));

        // Lookup from disk must respect MAX_ENTRIES / MAX_TOTAL_BYTES RAM cap.
        let reloaded = HttpCache::persistent_with_disk_cap(dir.clone(), 3072);
        let mem_only = Stored {
            status_text: "OK".into(),
            headers: vec![("Cache-Control".into(), "public, max-age=30".into())],
            mime_type: None,
            charset: None,
            body: Arc::new(vec![b'm'; 16]),
        };
        for i in 0..MAX_ENTRIES {
            let u = url::Url::parse(&format!("https://example.test/mem-{i}")).unwrap();
            reloaded.store(&u, &[], mem_only.clone());
        }
        assert_eq!(reloaded.state.lock().unwrap().entries.len(), MAX_ENTRIES);
        assert!(matches!(reloaded.lookup(&newest, &[]), Lookup::Fresh(_)));
        let state = reloaded.state.lock().unwrap();
        assert!(state.entries.len() <= MAX_ENTRIES);
        assert!(state.bytes <= MAX_TOTAL_BYTES);
        drop(state);
        drop(reloaded);
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn large_js_bundle_over_8_mib_is_cached() {
        let cache = HttpCache::default();
        let url = url::Url::parse("https://example.test/youtube-base.js").unwrap();
        let size = 9 << 20;
        cache.store(
            &url,
            &[],
            Stored {
                status_text: "OK".into(),
                headers: vec![("Cache-Control".into(), "public, max-age=3600".into())],
                mime_type: Some("application/javascript".into()),
                charset: None,
                body: Arc::new(vec![b'a'; size]),
            },
        );
        match cache.lookup(&url, &[]) {
            Lookup::Fresh(stored) => assert_eq!(stored.body.len(), size),
            _ => panic!("expected 9 MiB bundle to be cached"),
        }
    }
}
