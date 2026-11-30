//! Subresources (stylesheets, images) for one render. The renderer only sees
//! what the browser process supplied; anything else is reported as missing so
//! the browser can decide whether to fetch it (see `RendererClient::render_with_resources`).
use crate::protocol::Resource;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use url::Url;

/// Upper bound on a single local subresource.
pub const MAX_RESOURCE_BYTES: u64 = 32 * 1024 * 1024;

pub struct Subresources<'r> {
    base: Option<Url>,
    available: HashMap<&'r str, Option<&'r [u8]>>,
    missing: Vec<String>,
}

impl<'r> Subresources<'r> {
    pub fn new(document_url: Option<&str>, resources: &'r [Resource]) -> Self {
        Self {
            base: document_url.and_then(|u| Url::parse(u).ok()),
            available: resources
                .iter()
                .map(|r| (r.url.as_str(), r.bytes.as_deref()))
                .collect(),
            missing: Vec::new(),
        }
    }

    /// A set with no document URL: relative references cannot be resolved.
    pub fn none() -> Self {
        Self {
            base: None,
            available: HashMap::new(),
            missing: Vec::new(),
        }
    }

    pub fn base(&self) -> Option<&Url> {
        self.base.as_ref()
    }

    /// Applies `<base href>`.
    pub fn set_base(&mut self, href: &str) {
        if let Some(url) = self.resolve(href, None) {
            self.base = Some(url);
        }
    }

    /// Resolves `reference` against `base` (or the document base).
    pub fn resolve(&self, reference: &str, base: Option<&Url>) -> Option<Url> {
        let reference = reference.trim();
        match base.or(self.base.as_ref()) {
            Some(base) => base.join(reference).ok(),
            None => Url::parse(reference).ok(),
        }
    }

    /// The bytes of `url`, if supplied. `data:` URLs are decoded in place; other
    /// unknown URLs are recorded as missing.
    pub fn get(&mut self, url: &Url) -> Option<Cow<'r, [u8]>> {
        if url.scheme() == "data" {
            return decode_data_url(url.as_str()).map(Cow::Owned);
        }
        match self.available.get(url.as_str()) {
            Some(bytes) => bytes.map(Cow::Borrowed),
            None => {
                if !self.missing.iter().any(|m| m == url.as_str()) {
                    self.missing.push(url.to_string());
                }
                None
            }
        }
    }

    pub(crate) fn missing_len(&self) -> usize {
        self.missing.len()
    }

    #[cfg(feature = "script")]
    pub(crate) fn take_missing(&mut self) -> Vec<String> {
        std::mem::take(&mut self.missing)
    }

    pub fn into_missing(self) -> Vec<String> {
        self.missing
    }
}

/// The payload of a `data:` URL (RFC 2397): base64 when the media type ends in
/// `;base64`, otherwise percent-decoded text.
pub fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let rest = url
        .get(..5)?
        .eq_ignore_ascii_case("data:")
        .then(|| &url[5..])?;
    let (header, payload) = rest.split_once(',')?;
    let decoded = percent_decode(payload.as_bytes());
    let is_base64 = header
        .rsplit(';')
        .next()
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("base64"));
    if !is_base64 {
        return Some(decoded);
    }
    use base64::Engine as _;
    let compact: Vec<u8> = decoded
        .into_iter()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&compact))
        .ok()
}

fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Browser-side policy for local documents: only regular files under `root`, size-limited.
/// A directory URL ending in `/` serves the directory's `index.html`, as HTTP
/// servers do; the document keeps the directory URL, so relative references
/// resolve against the directory. Without the `/` (which a server would
/// redirect to add) there is no response: relative references would resolve
/// against the parent.
pub fn fetch_local(root: &Path, url: &str) -> Option<Vec<u8>> {
    let url = Url::parse(url).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let mut path: PathBuf = url.to_file_path().ok()?.canonicalize().ok()?;
    if !path.starts_with(root) {
        return None;
    }
    if path.is_dir() {
        if !url.path().ends_with('/') {
            return None;
        }
        path = path.join("index.html").canonicalize().ok()?;
        if !path.starts_with(root) {
            return None;
        }
    }
    if !path.is_file() {
        return None;
    }
    if std::fs::metadata(&path).ok()?.len() > MAX_RESOURCE_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

/// The `file:` URL of a local document.
pub fn file_url(path: &Path) -> Option<String> {
    Url::from_file_path(path.canonicalize().ok()?)
        .ok()
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_and_missing_tracking() {
        let resources = [
            Resource {
                url: "file:///site/a.css".into(),
                bytes: Some(b"x".to_vec()),
            },
            Resource {
                url: "file:///site/gone.css".into(),
                bytes: None,
            },
        ];
        let mut s = Subresources::new(Some("file:///site/index.html"), &resources);
        let a = s.resolve("a.css", None).unwrap();
        assert_eq!(s.get(&a).as_deref(), Some(&b"x"[..]));
        let gone = s.resolve("./gone.css", None).unwrap();
        assert_eq!(s.get(&gone), None);
        let new = s.resolve("../other/b.css", None).unwrap();
        assert_eq!(new.as_str(), "file:///other/b.css");
        assert_eq!(s.get(&new), None);
        assert_eq!(s.into_missing(), ["file:///other/b.css"]);
    }

    #[test]
    fn data_urls_decode_without_fetching() {
        assert_eq!(
            decode_data_url("data:text/plain;charset=utf-8,a%20b%2Fc").as_deref(),
            Some(&b"a b/c"[..])
        );
        assert_eq!(
            decode_data_url("data:application/font-woff;base64,aGVs bG8=").as_deref(),
            Some(&b"hello"[..])
        );
        assert_eq!(
            decode_data_url("data:;base64,aGVsbG8").as_deref(),
            Some(&b"hello"[..])
        );
        assert!(decode_data_url("data:nocomma").is_none());
        let mut set = Subresources::none();
        let url = Url::parse("data:image/svg+xml,%3Csvg%2F%3E").unwrap();
        assert_eq!(set.get(&url).as_deref(), Some(&b"<svg/>"[..]));
        assert!(set.into_missing().is_empty());
    }

    #[test]
    fn local_fetch_stays_inside_root() {
        let dir = std::env::temp_dir().join(format!("aero-fetch-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        std::fs::write(dir.join("inner/ok.css"), "p{}").unwrap();
        std::fs::write(dir.join("secret.txt"), "no").unwrap();
        let root = dir.join("inner").canonicalize().unwrap();
        let ok = file_url(&root.join("ok.css")).unwrap();
        assert_eq!(fetch_local(&root, &ok).as_deref(), Some(&b"p{}"[..]));
        let escape = format!("{}/../secret.txt", Url::from_file_path(&root).unwrap());
        assert_eq!(fetch_local(&root, &escape), None);
        assert_eq!(fetch_local(&root, "https://example.com/x.css"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_urls_serve_index_html() {
        let dir = std::env::temp_dir().join(format!("aero-dir-index-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("site/v3")).unwrap();
        std::fs::create_dir_all(dir.join("site/empty")).unwrap();
        std::fs::write(dir.join("site/v3/index.html"), "<p>v3").unwrap();
        let root = dir.join("site").canonicalize().unwrap();
        let v3 = Url::from_directory_path(root.join("v3")).unwrap();
        assert_eq!(
            fetch_local(&root, v3.as_str()).as_deref(),
            Some(&b"<p>v3"[..])
        );
        let fragment = format!("{v3}#/charts/?since=1");
        assert_eq!(
            fetch_local(&root, &fragment).as_deref(),
            Some(&b"<p>v3"[..])
        );
        let bare = Url::from_file_path(root.join("v3")).unwrap();
        assert_eq!(fetch_local(&root, bare.as_str()), None);
        let empty = Url::from_directory_path(root.join("empty")).unwrap();
        assert_eq!(fetch_local(&root, empty.as_str()), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
