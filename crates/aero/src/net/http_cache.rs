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
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Minimum freshness lifetime for persisting an entry to the disk cache.
const MIN_DISK_LIFETIME: Duration = Duration::from_secs(60);

/// Largest response body kept.
const MAX_ENTRY_BYTES: usize = 8 << 20;
/// Bound on all kept bodies.
const MAX_TOTAL_BYTES: usize = 96 << 20;
const MAX_ENTRIES: usize = 4096;
/// Longest heuristic freshness lifetime.
const MAX_HEURISTIC: Duration = Duration::from_secs(24 * 60 * 60);

/// A stored response.
#[derive(Clone)]
pub(super) struct Stored {
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub mime_type: Option<String>,
    pub charset: Option<String>,
    pub body: std::sync::Arc<Vec<u8>>,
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
        self.initial_age + now.saturating_duration_since(self.received) < self.lifetime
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

#[derive(Default)]
pub(super) struct HttpCache {
    state: Mutex<State>,
    dir: Option<PathBuf>,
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

fn write_atomic(path: &Path, bytes: &[u8]) {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn save_to_disk(dir: &Path, url_key: &str, entry: &Entry) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let stem = disk_stem(dir, url_key);
    let body_path = stem.with_extension("body");
    let meta_path = stem.with_extension("json");
    let meta = DiskMeta {
        url: url_key.to_owned(),
        status_text: entry.stored.status_text.clone(),
        headers: entry.stored.headers.clone(),
        mime_type: entry.stored.mime_type.clone(),
        charset: entry.stored.charset.clone(),
        vary: entry.vary.clone(),
        etag: entry.etag.clone(),
        last_modified: entry.last_modified.clone(),
        stored_unix_secs: now_unix_secs(),
        initial_age_secs: entry.initial_age.as_secs(),
        lifetime_secs: entry.lifetime.as_secs(),
    };
    let Ok(meta_bytes) = serde_json::to_vec(&meta) else {
        return;
    };
    write_atomic(&body_path, &entry.stored.body);
    write_atomic(&meta_path, &meta_bytes);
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
    let initial_age = Duration::from_secs(meta.initial_age_secs.saturating_add(elapsed));
    Some(Entry {
        stored: Stored {
            status_text: meta.status_text,
            headers: meta.headers,
            mime_type: meta.mime_type,
            charset: meta.charset,
            body: std::sync::Arc::new(body),
        },
        vary: meta.vary,
        received: Instant::now(),
        initial_age,
        lifetime: Duration::from_secs(meta.lifetime_secs),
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
        Self {
            state: Mutex::default(),
            dir: Some(dir),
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
        let Some(entry) = load_from_disk(dir, &k, clock) else {
            return Lookup::Miss;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.bytes += entry.stored.body.len();
        if let Some(old) = state.entries.insert(k.clone(), entry) {
            state.bytes -= old.stored.body.len();
        }
        let entry = state.entries.get_mut(&k).expect("just inserted");
        Self::check_entry(entry, sent, clock)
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
        let vary = vary_names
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
        let bytes = stored.body.len();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.clock += 1;
        let used = state.clock;
        let k = key(url);
        let persist = self.dir.as_ref().filter(|_| lifetime >= MIN_DISK_LIFETIME);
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
        if let Some(dir) = persist {
            save_to_disk(dir, &k, &entry);
        }
        state.bytes += bytes;
        if let Some(old) = state.entries.insert(k, entry) {
            state.bytes -= old.stored.body.len();
        }
        while state.bytes > MAX_TOTAL_BYTES || state.entries.len() > MAX_ENTRIES {
            let Some(oldest) = state
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(entry) = state.entries.remove(&oldest) {
                state.bytes -= entry.stored.body.len();
            }
        }
    }
}

/// The freshness lifetime of a response with `headers` received at `now`,
/// and its age then (§4.2.1, §4.2.3).
fn freshness(headers: &[(String, String)], now: SystemTime) -> (Duration, Duration) {
    let control = directives(header(headers, "cache-control"));
    let date = header(headers, "date").and_then(parse_http_date);
    let age = header(headers, "age")
        .and_then(|age| age.trim().parse::<u64>().ok())
        .map_or(Duration::ZERO, Duration::from_secs);
    let apparent = date.map_or(Duration::ZERO, |date| {
        now.duration_since(date).unwrap_or_default()
    });
    let initial_age = age.max(apparent);
    if control.iter().any(|(name, _)| name == "no-cache") {
        return (Duration::ZERO, initial_age);
    }
    if let Some(seconds) = control
        .iter()
        .find(|(name, _)| name == "max-age")
        .and_then(|(_, argument)| argument.as_deref()?.parse::<u64>().ok())
    {
        return (Duration::from_secs(seconds), initial_age);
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
    if parts.next()? != "GMT" || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60
    {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * m + 2) / 5 + day - 1;
    let day_of_era =
        year_of_era as u64 * 365 + year_of_era as u64 / 4 - year_of_era as u64 / 100 + day_of_year;
    let days = era * 146_097 + day_of_era as i64 - 719_468;
    let seconds = days.checked_mul(86_400)? + (hour * 3600 + minute * 60 + second) as i64;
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
}
