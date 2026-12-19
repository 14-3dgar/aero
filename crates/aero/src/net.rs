//! HTTP(S) fetching in the browser process (roadmap M5, first slice).
//!
//! The renderer never does I/O: the browser process fetches documents and the
//! subresources a render reports missing, then hands the bytes over. This module is
//! the network side of that: HTTP/1.1 over TLS with certificate verification (rustls,
//! webpki roots), redirects, gzip/brotli, a session cookie jar, and limits on time
//! and size, and an in-memory HTTP cache (`http_cache`). There is no HTTP/2 or
//! cache partitioning yet.
use crate::subresource::MAX_RESOURCE_BYTES;
use anyhow::{Context, Result, bail};
use std::{sync::Arc, time::Duration};

pub mod cookies;
mod http_cache;
mod script_fetch;
mod sockets;
pub use cookies::{CookieAccess, CookieJar};
pub use script_fetch::{FetchedResponse, ScriptFetch};
pub use sockets::SocketAccess;

/// Sent as `User-Agent`. Sites gate markup on known engines; the `Chrome/` and
/// `Safari/` tokens get the same pages other Blink-compatible browsers receive.
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
     Aero/0.1 Chrome/140.0.0.0 Safari/537.36";

const MAX_REDIRECTS: u32 = 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A server that does not start answering in this time fails the request
/// sooner than the overall limit, freeing its worker for other loads.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest request body a page may send.
pub const MAX_REQUEST_BODY: usize = 16 << 20;
/// Prefix of a request that is not a plain GET, as the renderer passes it
/// to the browser in place of a URL.
const REQUEST_PREFIX: &str = "aero-request:";

/// A request with a method, headers and a body (`fetch()` with a method
/// other than GET, or a form submission).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    #[serde(with = "crate::protocol::base64_vec")]
    pub body: Vec<u8>,
    /// A page's `fetch()` or `XMLHttpRequest`: the browser applies CORS and
    /// answers with a [`FetchedResponse`] envelope (script_fetch.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<ScriptFetch>,
}

impl HttpRequest {
    /// The request as a string a resource loader carries in place of a URL.
    pub fn encode(&self) -> String {
        use base64::Engine as _;
        let json = serde_json::to_vec(self).expect("request serializes");
        format!(
            "{REQUEST_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        )
    }
    /// The request `text` encodes, or None when it is a plain URL.
    pub fn decode(text: &str) -> Option<Self> {
        use base64::Engine as _;
        let encoded = text.strip_prefix(REQUEST_PREFIX)?;
        let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .ok()?;
        serde_json::from_slice(&json).ok()
    }
}

/// Request headers a page may not set; the browser sets or omits them.
fn forbidden_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("sec-")
        || name.starts_with("proxy-")
        || matches!(
            name.as_str(),
            "accept-charset"
                | "accept-encoding"
                | "access-control-request-headers"
                | "access-control-request-method"
                | "connection"
                | "content-length"
                | "cookie"
                | "cookie2"
                | "date"
                | "dnt"
                | "expect"
                | "host"
                | "keep-alive"
                | "origin"
                | "referer"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "via"
        )
}

/// Which requests carry cookies (a page's fetch credentials mode).
#[derive(Clone)]
enum CookiePolicy {
    Always,
    /// Only to URLs of this origin.
    SameOriginAs(url::Origin),
    Never,
}

impl CookiePolicy {
    fn allows(&self, url: &url::Url) -> bool {
        match self {
            Self::Always => true,
            Self::SameOriginAs(origin) => url.origin() == *origin,
            Self::Never => false,
        }
    }
}

/// A request on its way through redirects.
struct Outgoing<'a> {
    method: ureq::http::Method,
    url: &'a str,
    accept: &'static str,
    /// Page-set headers (forbidden ones already removed).
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// The document a subresource load is for, for `Referer`.
    referrer: Option<&'a str>,
    /// The `Origin` header to send, if any.
    origin: Option<String>,
    /// Which hops send and store cookies.
    cookies: CookiePolicy,
    /// False: a redirect response is returned as it is.
    follow_redirects: bool,
    /// The body is left unread (`Response::pending`) and not limited in
    /// size or time: a navigation, which may turn out to be a download.
    streaming: bool,
}

/// A completed fetch.
#[derive(Debug)]
pub struct Response {
    /// The URL after redirects; documents resolve relative URLs against it.
    pub url: String,
    pub status: u16,
    /// The `Content-Type` MIME type, lowercase, without parameters.
    pub mime_type: Option<String>,
    /// The `charset` parameter of `Content-Type`, if any.
    pub charset: Option<String>,
    pub body: Vec<u8>,
    /// The reason phrase (HTTP/1.1; empty for HTTP/2).
    pub status_text: String,
    /// All response headers in order.
    pub headers: Vec<(String, String)>,
    /// Whether a redirect was followed.
    pub redirected: bool,
    /// The body still to read, for streaming requests (then `body` is empty).
    pub pending: Option<PendingBody>,
}

/// A response body not read yet.
pub struct PendingBody {
    body: ureq::Body,
    url: String,
}

impl std::fmt::Debug for PendingBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingBody")
            .field("url", &self.url)
            .finish()
    }
}

impl PendingBody {
    /// The size the server announced.
    pub fn content_length(&self) -> Option<u64> {
        self.body.content_length()
    }

    /// Reads the body whole, as other fetches do (at most
    /// `MAX_RESOURCE_BYTES`, giving up after the request timeout). The read
    /// runs on a thread of its own: the request has no time limit, and a
    /// server that stalls holds only that thread.
    pub fn read(self) -> Result<Vec<u8>> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let url = self.url.clone();
        std::thread::Builder::new()
            .name("aero-body".into())
            .spawn(move || {
                let body = self
                    .body
                    .into_with_config()
                    .limit(MAX_RESOURCE_BYTES)
                    .read_to_vec();
                let _ = sender.send(body);
            })
            .context("starting a body reader")?;
        match receiver.recv_timeout(REQUEST_TIMEOUT) {
            Ok(body) => body.with_context(|| format!("reading {url}")),
            Err(_) => bail!("reading {url}: timed out"),
        }
    }

    /// Reads the body with the same size and timeout limits as [`Self::read`],
    /// calling `on_chunk` with the accumulated prefix as chunks arrive so
    /// callers can speculatively preload `<head>` subresources during download.
    pub fn read_streaming(
        self,
        mut on_chunk: impl FnMut(&[u8]) + Send + 'static,
    ) -> Result<Vec<u8>> {
        let url = self.url;
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("aero-body".into())
            .spawn(move || {
                use std::io::Read as _;
                let mut reader = self.body.into_reader().take(MAX_RESOURCE_BYTES + 1);
                let mut body = Vec::new();
                let mut buf = [0u8; 32 * 1024];
                let res = loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break Ok(body),
                        Ok(n) => {
                            body.extend_from_slice(&buf[..n]);
                            if body.len() as u64 > MAX_RESOURCE_BYTES {
                                break Err(anyhow::anyhow!(
                                    "response body exceeds {MAX_RESOURCE_BYTES} byte limit"
                                ));
                            }
                            on_chunk(&body);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(err) => break Err(err.into()),
                    }
                };
                let _ = sender.send(res);
            })
            .context("starting a streaming body reader")?;
        match receiver.recv_timeout(REQUEST_TIMEOUT) {
            Ok(body) => body.with_context(|| format!("reading {url}")),
            Err(_) => bail!("reading {url}: timed out"),
        }
    }

    /// The body as a reader with no size or time limit (a download).
    pub fn into_reader(self) -> impl std::io::Read + Send + 'static {
        self.body.into_reader()
    }
}

impl Response {
    /// A cached 200 response for `url`.
    fn from_cache(url: String, stored: http_cache::Stored, redirected: bool) -> Self {
        Self {
            url,
            status: 200,
            mime_type: stored.mime_type,
            charset: stored.charset,
            body: stored.body.as_ref().clone(),
            status_text: stored.status_text,
            headers: stored.headers,
            redirected,
            pending: None,
        }
    }
}

/// An HTTP client for one browsing session. Its cookie jar is shared by every
/// request and by `document.cookie` (see [`cookies`]).
pub struct Fetcher {
    agent: ureq::Agent,
    /// Keeps no idle connections, so each request opens a new one: retries
    /// of requests whose pooled connection was dropped.
    fresh: ureq::Agent,
    cookies: Arc<CookieJar>,
    /// GET responses kept for later loads of this session.
    cache: http_cache::HttpCache,
}

impl Default for Fetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Fetcher {
    /// A fetcher with an in-memory cookie jar.
    pub fn new() -> Self {
        Self::with_cookies(Arc::new(CookieJar::in_memory()))
    }

    pub fn with_cookies(cookies: Arc<CookieJar>) -> Self {
        Self::with_profile(cookies, None)
    }

    pub fn with_profile(cookies: Arc<CookieJar>, cache_dir: Option<std::path::PathBuf>) -> Self {
        Self {
            agent: Self::config().build().into(),
            fresh: Self::config()
                .max_idle_connections(0)
                .max_idle_connections_per_host(0)
                .build()
                .into(),
            cookies,
            cache: match cache_dir {
                Some(dir) => http_cache::HttpCache::persistent(dir),
                None => http_cache::HttpCache::default(),
            },
        }
    }

    fn config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
        ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            // Redirects are followed in `execute`, so each hop's cookies
            // are stored and sent.
            .max_redirects(0)
            // Keep warm TLS/TCP connections per host (like Chrome/Firefox's
            // 6+ per-origin pool) so concurrent fetches/XHRs avoid repeated handshakes.
            .max_idle_connections(64)
            .max_idle_connections_per_host(8)
            // Error pages are documents too: report the status instead of failing.
            .http_status_as_error(false)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RESPONSE_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
    }

    pub fn cookies(&self) -> &CookieJar {
        &self.cookies
    }

    /// Fetches an `http:` or `https:` URL with a GET request.
    pub fn fetch(&self, url: &str) -> Result<Response> {
        self.get(url, None)
    }

    /// A navigation to `url` (a GET), or a form submission (`request`):
    /// the response's body is left to read (`Response::pending`), with no
    /// size or time limit, since it may be a download.
    pub fn navigate(&self, url: &str, request: Option<&HttpRequest>) -> Result<Response> {
        let mut outgoing = match request {
            Some(request) => self.outgoing(request)?,
            None => Self::outgoing_get(url, None),
        };
        outgoing.streaming = true;
        self.execute(outgoing)
    }

    /// A GET request with the `Referer` a browser sends for a load from `referrer`'s document.
    fn get(&self, url: &str, referrer: Option<&str>) -> Result<Response> {
        self.execute(Self::outgoing_get(url, referrer))
    }

    fn outgoing_get<'a>(url: &'a str, referrer: Option<&'a str>) -> Outgoing<'a> {
        Outgoing {
            method: ureq::http::Method::GET,
            url,
            accept: "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
            headers: Vec::new(),
            body: Vec::new(),
            referrer,
            origin: None,
            cookies: CookiePolicy::Always,
            follow_redirects: true,
            streaming: false,
        }
    }

    /// Sends `request` (any method but CONNECT, TRACE and TRACK) to an
    /// `http:` or `https:` URL.
    pub fn send(&self, request: &HttpRequest) -> Result<Response> {
        self.execute(self.outgoing(request)?)
    }

    fn outgoing<'a>(&self, request: &'a HttpRequest) -> Result<Outgoing<'a>> {
        let method = ureq::http::Method::from_bytes(request.method.as_bytes())
            .with_context(|| format!("invalid method {}", request.method))?;
        if matches!(method.as_str(), "CONNECT" | "TRACE" | "TRACK") {
            bail!("method {method} is not allowed");
        }
        Ok(Outgoing {
            method,
            url: &request.url,
            accept: "*/*",
            headers: request
                .headers
                .iter()
                .filter(|(name, _)| !forbidden_header(name))
                .cloned()
                .collect(),
            body: request.body.clone(),
            referrer: None,
            origin: url::Url::parse(&request.url)
                .ok()
                .map(|url| url.origin().ascii_serialization()),
            cookies: CookiePolicy::Always,
            follow_redirects: true,
            streaming: false,
        })
    }

    /// Runs a request, following redirects (at most [`MAX_REDIRECTS`]) and
    /// storing every response's cookies.
    fn execute(&self, mut request: Outgoing<'_>) -> Result<Response> {
        let mut current =
            url::Url::parse(request.url).with_context(|| format!("invalid URL {}", request.url))?;
        for hop in 0..=MAX_REDIRECTS {
            if !matches!(current.scheme(), "http" | "https") {
                bail!("unsupported scheme {}", current.scheme());
            }
            // The headers this hop sends. Defaults only where the page set
            // none (a second `Accept` makes some servers answer 400).
            let has = |header: &str| {
                request
                    .headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(header))
            };
            let mut outgoing: Vec<(String, String)> = Vec::new();
            if !has("accept") {
                outgoing.push(("Accept".into(), request.accept.into()));
            }
            if !has("accept-language") {
                outgoing.push(("Accept-Language".into(), "en-US,en;q=0.9".into()));
            }
            outgoing.extend(request.headers.iter().cloned());
            if let Some(origin) = &request.origin {
                outgoing.push(("Origin".into(), origin.clone()));
            }
            if let Some(referer) = request.referrer.and_then(|r| referer_header(r, &current)) {
                outgoing.push(("Referer".into(), referer));
            }
            let cookies = request.cookies.allows(&current);
            if cookies && let Some(cookie) = self.cookies.request_header(&current) {
                outgoing.push(("Cookie".into(), cookie));
            }
            let cacheable = request.method == ureq::http::Method::GET
                && request.body.is_empty()
                && !http_cache::bypasses(&request.headers);
            let mut conditions = Vec::new();
            if cacheable {
                match self.cache.lookup(&current, &outgoing) {
                    http_cache::Lookup::Fresh(stored) => {
                        trace(&format!("cache hit {current}"));
                        return Ok(Response::from_cache(current.to_string(), stored, hop > 0));
                    }
                    http_cache::Lookup::Stale(found) => conditions = found,
                    http_cache::Lookup::Miss => {}
                }
            }
            let mut builder = ureq::http::Request::builder()
                .method(request.method.clone())
                .uri(current.as_str());
            for (name, value) in &outgoing {
                builder = builder.header(name.as_str(), value.as_str());
            }
            for (name, value) in &conditions {
                builder = builder.header(*name, value.as_str());
            }
            let mut http = builder
                .body(())
                .with_context(|| format!("building request to {current}"))?;
            if request.streaming {
                // Bounded by connect, response-header, and body receive timeouts
                // so stalled servers cannot leak `aero-body` threads indefinitely.
                http = self
                    .agent
                    .configure_request(http)
                    .timeout_global(None)
                    .timeout_recv_body(Some(REQUEST_TIMEOUT))
                    .build();
            }
            let send = |agent: &ureq::Agent, http: ureq::http::Request<()>| {
                if request.body.is_empty() {
                    agent.run(http)
                } else {
                    agent.run(http.map(|()| request.body.clone()))
                }
            };
            let mut sent = send(&self.agent, http.clone());
            // A pooled keep-alive connection the server closed meanwhile
            // fails before any response: idempotent requests are retried
            // once on a new connection (not another pooled one, which may
            // have closed too), as browsers do (RFC 9110 §9.2.2).
            let idempotent = matches!(
                request.method.as_str(),
                "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE"
            );
            if idempotent && sent.as_ref().err().is_some_and(connection_dropped) {
                trace(&format!("retrying {current} on a new connection"));
                sent = send(&self.fresh, http);
            }
            let mut response =
                sent.with_context(|| format!("{} {}", request.method, request.url))?;
            if cookies {
                self.cookies.store_response(
                    &current,
                    response
                        .headers()
                        .get_all("set-cookie")
                        .iter()
                        .filter_map(|value| value.to_str().ok()),
                );
            }
            let status = response.status().as_u16();
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .and_then(|location| current.join(location).ok());
            if let (301 | 302 | 303 | 307 | 308, Some(next), true) =
                (status, location, request.follow_redirects)
            {
                if hop == MAX_REDIRECTS {
                    bail!("too many redirects fetching {}", request.url);
                }
                // Fetch §4.4 HTTP-redirect fetch, step 12.
                let method = &request.method;
                if (status == 303 && method != ureq::http::Method::HEAD)
                    || (matches!(status, 301 | 302) && method == ureq::http::Method::POST)
                {
                    request.method = ureq::http::Method::GET;
                    request.body.clear();
                    request
                        .headers
                        .retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
                }
                if current.origin() != next.origin() {
                    request
                        .headers
                        .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
                    if request.origin.is_some() {
                        request.origin = Some("null".to_owned());
                    }
                }
                current = next;
                continue;
            }
            let status_text = response
                .status()
                .canonical_reason()
                .unwrap_or_default()
                .to_owned();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                })
                .collect::<Vec<(String, String)>>();
            if status == 304
                && !conditions.is_empty()
                && let Some(stored) = self.cache.revalidated(&current, &headers)
            {
                trace(&format!("cache revalidated {current}"));
                return Ok(Response::from_cache(current.to_string(), stored, hop > 0));
            }
            let body = response.body_mut();
            let mime_type = body.mime_type().map(str::to_ascii_lowercase);
            let charset = body.charset().map(str::to_ascii_lowercase);
            if request.streaming {
                return Ok(Response {
                    url: current.to_string(),
                    status,
                    mime_type,
                    charset,
                    body: Vec::new(),
                    status_text,
                    headers,
                    redirected: hop > 0,
                    pending: Some(PendingBody {
                        body: response.into_body(),
                        url: current.to_string(),
                    }),
                });
            }
            let body = body
                .with_config()
                .limit(MAX_RESOURCE_BYTES)
                .read_to_vec()
                .with_context(|| format!("reading {}", request.url))?;
            if cacheable && status == 200 {
                self.cache.store(
                    &current,
                    &outgoing,
                    http_cache::Stored {
                        status_text: status_text.clone(),
                        headers: headers.clone(),
                        mime_type: mime_type.clone(),
                        charset: charset.clone(),
                        body: Arc::new(body.clone()),
                    },
                );
            }
            return Ok(Response {
                url: current.to_string(),
                status,
                mime_type,
                charset,
                body,
                status_text,
                headers,
                redirected: hop > 0,
                pending: None,
            });
        }
        unreachable!("the last hop returns or fails")
    }

    /// Subresource fetch for `client::render_with_resources`: the body of a
    /// successful response, or `None` (failed requests and error statuses render as
    /// missing resources, as browsers treat failed loads).
    pub fn fetch_resource(&self, url: &str) -> Option<Vec<u8>> {
        self.fetch_resource_from(url, None)
    }

    /// `fetch_resource` for a subresource of the document at `referrer`: sends the
    /// `Referer` header browsers send by default (some servers refuse loads
    /// without one, such as some web font hosts).
    pub fn fetch_resource_from(&self, url: &str, referrer: Option<&str>) -> Option<Vec<u8>> {
        if std::env::var_os("AERO_TRACE").is_some() {
            let shown = HttpRequest::decode(url).map_or_else(
                || url.chars().take(200).collect(),
                |request| format!("{} {}", request.method, request.url),
            );
            trace(&format!("request {shown}"));
        }
        if let Some(access) = CookieAccess::decode(url) {
            return self.cookies.access(&access, referrer);
        }
        if let Some(access) = SocketAccess::decode(url) {
            return sockets::access(&access, referrer, &self.cookies);
        }
        let result = match HttpRequest::decode(url) {
            Some(request) if request.script.is_some() => {
                return self.script_fetch(&request, referrer);
            }
            Some(request) => self.send(&request),
            None => self.get(url, referrer),
        };
        match result {
            Ok(response) if (200..300).contains(&response.status) => Some(response.body),
            Ok(response) => {
                trace(&format!("{} {url}", response.status));
                None
            }
            Err(error) => {
                trace(&format!("failed {url}: {error:#}"));
                None
            }
        }
    }
}

/// Decodes an HTML document to UTF-8 (the parser's input encoding), choosing the
/// encoding like the HTML encoding sniffing algorithm, simplified: byte order mark,
/// then the `Content-Type` charset, then a `<meta>` charset in the first 1024 bytes,
/// then UTF-8 if the bytes are valid, else windows-1252.
pub fn decode_html(body: &[u8], charset: Option<&str>) -> Vec<u8> {
    let encoding = encoding_rs::Encoding::for_bom(body)
        .map(|(e, _)| e)
        .or_else(|| charset.and_then(|c| encoding_rs::Encoding::for_label(c.as_bytes())))
        .or_else(|| meta_charset(&body[..body.len().min(1024)]))
        .unwrap_or_else(|| {
            if std::str::from_utf8(body).is_ok() {
                encoding_rs::UTF_8
            } else {
                encoding_rs::WINDOWS_1252
            }
        });
    // UTF-16 labels in <meta> mean UTF-8 (HTML §13.2.3.2).
    let encoding = if encoding == encoding_rs::UTF_16LE || encoding == encoding_rs::UTF_16BE {
        if encoding_rs::Encoding::for_bom(body).is_some() {
            encoding
        } else {
            encoding_rs::UTF_8
        }
    } else {
        encoding
    };
    let (text, _, _) = encoding.decode(body);
    text.into_owned().into_bytes()
}

/// `<meta charset=x>` or `<meta http-equiv content="...; charset=x">` in a prefix.
fn meta_charset(prefix: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let text = String::from_utf8_lossy(prefix).to_ascii_lowercase();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("<meta") {
        let tag = &rest[start..];
        let end = tag.find('>').unwrap_or(tag.len());
        let mut attr_rest = &tag[..end];
        while let Some(i) = attr_rest.find("charset") {
            let after = &attr_rest[i + "charset".len()..];
            if let Some(after_eq) = after.trim_start().strip_prefix('=')
                && let Some(value) = after_eq
                    .trim_start()
                    .trim_start_matches(['"', '\''])
                    .split(|c: char| {
                        c == '"' || c == '\'' || c == ';' || c.is_whitespace() || c == '/'
                    })
                    .next()
                && let Some(encoding) = encoding_rs::Encoding::for_label(value.as_bytes())
            {
                return Some(encoding);
            }
            attr_rest = after;
        }
        rest = &rest[start + end.max(1)..];
    }
    None
}

/// Closes and removes all WebSocket connections owned by `page` (e.g. when a
/// document navigates away or closes).
pub fn close_sockets_for_page(page: &str) {
    sockets::close_for_page(page);
}

/// Reaps any closed, unpolled WebSocket entries past their TTL.
pub fn cleanup_sockets() {
    sockets::cleanup();
}

/// Whether a request failed because its connection closed under it.
fn connection_dropped(error: &ureq::Error) -> bool {
    use std::io::ErrorKind;
    matches!(error, ureq::Error::Io(error) if matches!(
        error.kind(),
        ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
    ))
}

fn trace(message: &str) {
    if std::env::var_os("AERO_TRACE").is_some() {
        eprintln!("net: {message}");
    }
}

/// Whether `url` is fetched over the network (as opposed to `file:` or
/// `data:`); an encoded request counts by the URL it is for.
/// The `Referer` for a request to `target` from a document at `referrer` under the
/// default `strict-origin-when-cross-origin` policy: the full URL (without
/// fragment or credentials) same-origin, only the origin cross-origin, nothing
/// from https to http.
pub fn referer_header(referrer: &str, target: &url::Url) -> Option<String> {
    let referrer = HttpRequest::decode(referrer).map_or_else(|| referrer.to_owned(), |r| r.url);
    let mut from = url::Url::parse(&referrer).ok()?;
    if !matches!(from.scheme(), "http" | "https") {
        return None;
    }
    if from.scheme() == "https" && target.scheme() != "https" {
        return None;
    }
    from.set_fragment(None);
    let _ = from.set_username("");
    let _ = from.set_password(None);
    if from.origin() == target.origin() {
        Some(from.to_string())
    } else {
        Some(format!("{}/", from.origin().ascii_serialization()))
    }
}

pub fn is_network_url(url: &str) -> bool {
    if let Some(request) = HttpRequest::decode(url) {
        return is_network_url(&request.url);
    }
    if let Some(access) = CookieAccess::decode(url) {
        return is_network_url(access.url());
    }
    if SocketAccess::decode(url).is_some() {
        return true;
    }
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serves canned HTTP/1.1 responses on localhost, one per connection.
    fn serve(responses: Vec<String>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 4096];
                let _ = stream.read(&mut request);
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        format!("http://{address}")
    }

    #[test]
    fn requests_on_connections_the_server_closed_are_retried() {
        // The first connection closes without an answer (a keep-alive
        // connection the server dropped as the request went out): the GET
        // is sent again on a new one.
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_string();
        let base = serve(vec![String::new(), ok]);
        let fetcher = Fetcher::new();
        assert_eq!(fetcher.fetch(&format!("{base}/a")).unwrap().body, b"ok");
    }

    #[test]
    fn requests_retry_on_a_new_connection_when_every_pooled_one_closed() {
        // Three keep-alive connections fill the pool and the server then
        // drops them all: the retry must not take another stale one.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (closed, close) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
            // Answer only once all three are connected, so no request can
            // finish early and let another reuse its connection.
            let mut kept: Vec<_> = (0..3).map(|_| listener.accept().unwrap().0).collect();
            for stream in &mut kept {
                let _ = stream.read(&mut [0u8; 4096]);
                stream.write_all(ok).unwrap();
            }
            drop(kept);
            closed.send(()).unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0u8; 4096]);
            stream.write_all(ok).unwrap();
        });
        let fetcher = Arc::new(Fetcher::new());
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let requests: Vec<_> = (0..3)
            .map(|i| {
                let (fetcher, barrier, url) =
                    (fetcher.clone(), barrier.clone(), format!("{base}/{i}"));
                std::thread::spawn(move || {
                    barrier.wait();
                    fetcher.fetch(&url).unwrap().body
                })
            })
            .collect();
        for request in requests {
            assert_eq!(request.join().unwrap(), b"ok");
        }
        close.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(fetcher.fetch(&format!("{base}/next")).unwrap().body, b"ok");
    }

    #[test]
    fn fetches_follow_redirects_and_report_status() {
        let base = serve(vec![
            "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=ISO-8859-1\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
                .into(),
            "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\ngone".into(),
        ]);
        let fetcher = Fetcher::new();
        let response = fetcher.fetch(&format!("{base}/start")).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.url, format!("{base}/final"));
        assert_eq!(response.mime_type.as_deref(), Some("text/html"));
        assert_eq!(response.charset.as_deref(), Some("iso-8859-1"));
        assert_eq!(response.body, b"hello");
        assert_eq!(fetcher.fetch_resource(&format!("{base}/missing")), None);
        assert!(fetcher.fetch("ftp://example.com/").is_err());
        assert!(is_network_url("https://example.com/") && !is_network_url("file:///x"));
    }

    #[test]
    fn referer_follows_strict_origin_when_cross_origin() {
        let target = |u: &str| url::Url::parse(u).unwrap();
        let page = "https://user:pw@www.site.test/shop/?q=1#top";
        assert_eq!(
            referer_header(page, &target("https://www.site.test/a.css")).as_deref(),
            Some("https://www.site.test/shop/?q=1")
        );
        assert_eq!(
            referer_header(page, &target("https://cdn.test/f.woff")).as_deref(),
            Some("https://www.site.test/")
        );
        assert_eq!(
            referer_header(page, &target("http://www.site.test/x")),
            None
        );
        assert_eq!(
            referer_header("file:///x.html", &target("https://a.test/")),
            None
        );
        // The header reaches the server.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let n = stream.read(&mut request).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            String::from_utf8_lossy(&request[..n]).to_ascii_lowercase()
        });
        let base = format!("http://{address}");
        let body = Fetcher::new()
            .fetch_resource_from(&format!("{base}/font"), Some(&format!("{base}/page")));
        assert_eq!(body.as_deref(), Some(&b"ok"[..]));
        assert!(
            server
                .join()
                .unwrap()
                .contains(&format!("referer: {base}/page"))
        );
    }

    #[test]
    fn requests_with_bodies_round_trip_and_reach_the_server() {
        let request = HttpRequest {
            method: "POST".into(),
            url: "https://x.test/a?b=1".into(),
            headers: vec![("content-type".into(), "text/plain".into())],
            body: vec![0, 255, b'x'],
            script: None,
        };
        assert_eq!(HttpRequest::decode(&request.encode()), Some(request));
        assert_eq!(HttpRequest::decode("https://x.test/"), None);
        assert!(is_network_url(
            &HttpRequest {
                method: "POST".into(),
                url: "http://x.test/".into(),
                headers: Vec::new(),
                body: Vec::new(),
                script: None,
            }
            .encode()
        ));
        // The server sees the method, the page's headers (not forbidden
        // ones) and the body.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut received = Vec::new();
            let mut buffer = [0u8; 4096];
            while !String::from_utf8_lossy(&received).contains("name=value") {
                let n = stream.read(&mut buffer).unwrap();
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buffer[..n]);
            }
            stream
                .write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                )
                .unwrap();
            String::from_utf8_lossy(&received).into_owned()
        });
        let response = Fetcher::new()
            .send(&HttpRequest {
                method: "POST".into(),
                url: format!("http://{address}/form"),
                headers: vec![
                    (
                        "Content-Type".into(),
                        "application/x-www-form-urlencoded".into(),
                    ),
                    ("Cookie".into(), "stolen=1".into()),
                    ("Accept".into(), "application/json".into()),
                ],
                body: b"name=value".to_vec(),
                script: None,
            })
            .unwrap();
        assert_eq!(
            (response.status, response.body.as_slice()),
            (201, &b"ok"[..])
        );
        let received = server.join().unwrap().to_ascii_lowercase();
        assert!(received.starts_with("post /form http/1.1"), "{received}");
        assert!(received.contains("content-type: application/x-www-form-urlencoded"));
        assert!(!received.contains("stolen"), "{received}");
        assert!(received.ends_with("name=value"));
        // The page's Accept replaces the default one.
        let accepts: Vec<&str> = received
            .lines()
            .filter(|line| line.starts_with("accept:"))
            .collect();
        assert_eq!(accepts, ["accept: application/json"], "{received}");
    }

    #[test]
    fn html_is_decoded_to_utf8() {
        let latin1 = b"<p>caf\xe9</p>";
        assert_eq!(
            decode_html(latin1, Some("iso-8859-1")),
            "<p>café</p>".as_bytes()
        );
        let meta = b"<meta charset=\"windows-1252\"><p>\x93q\x94</p>";
        assert!(
            String::from_utf8(decode_html(meta, None))
                .unwrap()
                .contains("“q”")
        );
        assert_eq!(decode_html("é".as_bytes(), None), "é".as_bytes());
        assert_eq!(decode_html(b"\xe9", None), "é".as_bytes());
    }

    /// Serves one canned response per connection and records each request head.
    #[test]
    fn get_responses_are_cached_and_revalidated() {
        let reply = |headers: &str, body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        let (base, requests) = serve_recording(vec![
            reply("Cache-Control: max-age=60\r\n", "fresh"),
            reply("Cache-Control: no-cache\r\nETag: \"v1\"\r\n", "stale"),
            "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n".into(),
            reply("Cache-Control: no-store, max-age=60\r\n", "first"),
            reply("Cache-Control: no-store, max-age=60\r\n", "second"),
        ]);
        let fetcher = Fetcher::new();
        let body = |path: &str| {
            fetcher
                .fetch_resource(&format!("{base}{path}"))
                .map(String::from_utf8)
        };
        // Fresh: the second load sends no request.
        assert_eq!(body("/fresh"), Some(Ok("fresh".into())));
        assert_eq!(body("/fresh#part"), Some(Ok("fresh".into())));
        // no-cache: revalidated, and the 304 keeps the stored body.
        assert_eq!(body("/stale"), Some(Ok("stale".into())));
        assert_eq!(body("/stale"), Some(Ok("stale".into())));
        // no-store: never kept.
        assert_eq!(body("/nostore"), Some(Ok("first".into())));
        assert_eq!(body("/nostore"), Some(Ok("second".into())));
        let sent: Vec<String> = requests.try_iter().collect();
        assert_eq!(sent.len(), 5, "{sent:?}");
        assert!(sent[0].starts_with("GET /fresh "));
        assert!(
            sent[2].starts_with("GET /stale ")
                && sent[2]
                    .to_ascii_lowercase()
                    .contains("if-none-match: \"v1\""),
            "{}",
            sent[2]
        );
    }

    fn serve_recording(responses: Vec<String>) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let _ = sent.send(String::from_utf8_lossy(&request[..read]).into_owned());
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        (format!("http://{address}"), received)
    }

    fn page_request(
        url: String,
        method: &str,
        headers: &[(&str, &str)],
        mode: &str,
        credentials: &str,
    ) -> String {
        HttpRequest {
            method: method.into(),
            url,
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            body: Vec::new(),
            script: Some(ScriptFetch {
                mode: mode.into(),
                credentials: credentials.into(),
                redirect: "follow".into(),
                document: None,
            }),
        }
        .encode()
    }

    #[test]
    fn requests_from_a_frame_document_use_its_origin() {
        // The top-level page is another origin; the iframe document that
        // asks is the server's own, so no CORS headers are needed and the
        // response is a basic one.
        let (base, requests) = serve_recording(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into(),
        ]);
        let mut request = HttpRequest::decode(&page_request(
            format!("{base}/api"),
            "POST",
            &[],
            "cors",
            "same-origin",
        ))
        .unwrap();
        request.script.as_mut().unwrap().document = Some(format!("{base}/frame.html"));
        let response = Fetcher::new()
            .fetch_resource_from(&request.encode(), Some("http://page.test/index.html"))
            .and_then(|bytes| FetchedResponse::decode(&bytes))
            .unwrap();
        assert_eq!((response.kind.as_str(), response.status), ("basic", 200));
        let sent = requests.recv().unwrap();
        assert!(
            sent.contains(&format!("referer: {base}/frame.html")),
            "{sent}"
        );
    }

    #[test]
    fn page_requests_follow_the_cors_protocol() {
        let page = "http://page.test/index.html";
        let reply = |extra: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Custom: c\r\nX-Hidden: h\r\n{extra}Content-Length: 2\r\nConnection: close\r\n\r\nok"
            )
        };
        let (base, requests) = serve_recording(vec![
            // Allowed, with one exposed header.
            reply("Access-Control-Allow-Origin: http://page.test\r\nAccess-Control-Expose-Headers: X-Custom\r\n"),
            // No Access-Control-Allow-Origin.
            reply(""),
            // no-cors: opaque.
            reply(""),
            // Preflight refusing the header, then nothing else is sent.
            "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: http://page.test\r\nAccess-Control-Allow-Methods: PUT\r\nConnection: close\r\n\r\n".into(),
        ]);
        let fetcher = Fetcher::new();
        let allowed = fetcher
            .fetch_resource_from(
                &page_request(format!("{base}/a"), "GET", &[], "cors", "same-origin"),
                Some(page),
            )
            .and_then(|bytes| FetchedResponse::decode(&bytes))
            .unwrap();
        assert_eq!(
            (
                allowed.kind.as_str(),
                allowed.status,
                allowed.body.as_slice()
            ),
            ("cors", 200, &b"ok"[..])
        );
        let names: Vec<&str> = allowed.headers.iter().map(|(n, _)| n.as_str()).collect();
        assert!(
            names.contains(&"x-custom")
                && names.contains(&"content-type")
                && !names.contains(&"x-hidden"),
            "{names:?}"
        );
        assert!(
            requests
                .recv()
                .unwrap()
                .contains("origin: http://page.test")
        );
        assert!(
            fetcher
                .fetch_resource_from(
                    &page_request(format!("{base}/b"), "GET", &[], "cors", "same-origin"),
                    Some(page)
                )
                .is_none()
        );
        requests.recv().unwrap();
        let opaque = fetcher
            .fetch_resource_from(
                &page_request(format!("{base}/c"), "GET", &[], "no-cors", "same-origin"),
                Some(page),
            )
            .and_then(|bytes| FetchedResponse::decode(&bytes))
            .unwrap();
        assert_eq!(
            (opaque.kind.as_str(), opaque.status, opaque.body.len()),
            ("opaque", 0, 0)
        );
        requests.recv().unwrap();
        assert!(
            fetcher
                .fetch_resource_from(
                    &page_request(
                        format!("{base}/d"),
                        "PUT",
                        &[("X-Secret", "1")],
                        "cors",
                        "same-origin"
                    ),
                    Some(page)
                )
                .is_none()
        );
        let preflight = requests.recv().unwrap();
        assert!(preflight.starts_with("OPTIONS /d"), "{preflight}");
        assert!(
            preflight
                .to_ascii_lowercase()
                .contains("access-control-request-headers: x-secret")
        );
        assert!(requests.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn meta_charset_skips_unrelated_charset_occurrences() {
        let html = b"<meta name=\"charset-info\"><meta charset=\"iso-8859-1\"><p>caf\xe9</p>";
        assert_eq!(meta_charset(html), Some(encoding_rs::WINDOWS_1252));
        assert_eq!(
            String::from_utf8(decode_html(html, None)).unwrap(),
            "<meta name=\"charset-info\"><meta charset=\"iso-8859-1\"><p>café</p>"
        );

        let same_tag = b"<meta name=\"charset-info\" charset=\"iso-8859-1\"><p>caf\xe9</p>";
        assert_eq!(meta_charset(same_tag), Some(encoding_rs::WINDOWS_1252));
    }

    #[test]
    fn cross_origin_redirect_strips_authorization_and_nulls_origin() {
        // Two distinct ports on 127.0.0.1 are distinct origins.
        let (target_base, target_requests) = serve_recording(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into(),
        ]);
        let (origin_base, origin_requests) = serve_recording(vec![
            format!(
                "HTTP/1.1 302 Found\r\nLocation: {target_base}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
            // Same-origin redirect keeps Authorization.
            "HTTP/1.1 302 Found\r\nLocation: /same-final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nsame".into(),
        ]);

        let fetcher = Fetcher::new();
        let response = fetcher
            .send(&HttpRequest {
                method: "GET".into(),
                url: format!("{origin_base}/start"),
                headers: vec![("Authorization".into(), "Bearer top-secret".into())],
                body: Vec::new(),
                script: None,
            })
            .unwrap();
        assert_eq!((response.status, response.body.as_slice()), (200, &b"ok"[..]));
        let first_hop = origin_requests.recv().unwrap().to_ascii_lowercase();
        assert!(
            first_hop.contains("authorization: bearer top-secret"),
            "{first_hop}"
        );
        let second_hop = target_requests.recv().unwrap().to_ascii_lowercase();
        assert!(
            !second_hop.contains("authorization:") && !second_hop.contains("top-secret"),
            "cross-origin redirect leaked Authorization: {second_hop}"
        );
        assert!(
            second_hop.contains("origin: null"),
            "cross-origin redirect must set Origin: null: {second_hop}"
        );

        // Same-origin redirect preserves Authorization.
        let same = fetcher
            .send(&HttpRequest {
                method: "GET".into(),
                url: format!("{origin_base}/same-start"),
                headers: vec![("Authorization".into(), "Bearer same-secret".into())],
                body: Vec::new(),
                script: None,
            })
            .unwrap();
        assert_eq!((same.status, same.body.as_slice()), (200, &b"same"[..]));
        let _ = origin_requests.recv().unwrap();
        let same_hop = origin_requests.recv().unwrap().to_ascii_lowercase();
        assert!(
            same_hop.contains("authorization: bearer same-secret"),
            "same-origin redirect should keep Authorization: {same_hop}"
        );
    }

    #[test]
    fn script_fetch_checks_cors_on_every_redirect_hop() {
        let page = "http://page.test/index.html";
        let (final_base, final_requests) = serve_recording(vec![
            "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                .into(),
        ]);
        let (mid_base, mid_requests) = serve_recording(vec![
            // Hop 1 lacks Access-Control-Allow-Origin: must fail before contacting final_base.
            format!(
                "HTTP/1.1 302 Found\r\nLocation: {final_base}/allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
            // Hop 2 includes Access-Control-Allow-Origin for page.test: allowed to follow,
            // tainting origin to "null" for final_base.
            format!(
                "HTTP/1.1 302 Found\r\nAccess-Control-Allow-Origin: http://page.test\r\nLocation: {final_base}/allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        ]);

        let fetcher = Fetcher::new();
        // Missing ACAO on redirect hop must fail without hitting final_base.
        assert!(
            fetcher
                .fetch_resource_from(
                    &page_request(
                        format!("{mid_base}/blocked"),
                        "GET",
                        &[],
                        "cors",
                        "same-origin"
                    ),
                    Some(page)
                )
                .is_none()
        );
        let _ = mid_requests.recv().unwrap();
        assert!(
            final_requests
                .recv_timeout(Duration::from_millis(150))
                .is_err(),
            "redirect hop without ACAO should not be followed"
        );

        // Redirect hop with valid ACAO follows to final_base with tainted Origin: null.
        let ok = fetcher
            .fetch_resource_from(
                &page_request(
                    format!("{mid_base}/ok"),
                    "GET",
                    &[],
                    "cors",
                    "same-origin",
                ),
                Some(page),
            )
            .and_then(|bytes| FetchedResponse::decode(&bytes))
            .unwrap();
        assert_eq!((ok.kind.as_str(), ok.status, ok.redirected), ("cors", 200, true));
        assert_eq!(ok.body, b"ok");
        let _ = mid_requests.recv().unwrap();
        let final_req = final_requests.recv().unwrap().to_ascii_lowercase();
        assert!(
            final_req.contains("origin: null"),
            "cross-origin redirect chain must send Origin: null: {final_req}"
        );
    }
}
