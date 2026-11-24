//! HTTP(S) fetching in the browser process (roadmap M5, first slice).
//!
//! The renderer never does I/O: the browser process fetches documents and the
//! subresources a render reports missing, then hands the bytes over. This module is
//! the network side of that: HTTP/1.1 over TLS with certificate verification (rustls,
//! webpki roots), redirects, gzip/brotli, a session cookie jar, and limits on time
//! and size. There is no cache, HTTP/2, CORS or partitioning yet.
use crate::subresource::MAX_RESOURCE_BYTES;
use anyhow::{Context, Result, bail};
use std::{sync::Arc, time::Duration};

pub mod cookies;
pub use cookies::{CookieAccess, CookieJar};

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
    /// Whether to send `Origin` (requests other than navigations and plain loads).
    origin: bool,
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
}

/// An HTTP client for one browsing session. Its cookie jar is shared by every
/// request and by `document.cookie` (see [`cookies`]).
pub struct Fetcher {
    agent: ureq::Agent,
    cookies: Arc<CookieJar>,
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
        let config = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            // Redirects are followed in `execute`, so each hop's cookies
            // are stored and sent.
            .max_redirects(0)
            // Error pages are documents too: report the status instead of failing.
            .http_status_as_error(false)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RESPONSE_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build();
        Self {
            agent: config.into(),
            cookies,
        }
    }

    pub fn cookies(&self) -> &CookieJar {
        &self.cookies
    }

    /// Fetches an `http:` or `https:` URL with a GET request.
    pub fn fetch(&self, url: &str) -> Result<Response> {
        self.get(url, None)
    }

    /// A GET request with the `Referer` a browser sends for a load from `referrer`'s document.
    fn get(&self, url: &str, referrer: Option<&str>) -> Result<Response> {
        self.execute(Outgoing {
            method: ureq::http::Method::GET,
            url,
            accept: "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
            headers: Vec::new(),
            body: Vec::new(),
            referrer,
            origin: false,
        })
    }

    /// Sends `request` (any method but CONNECT, TRACE and TRACK) to an
    /// `http:` or `https:` URL.
    pub fn send(&self, request: &HttpRequest) -> Result<Response> {
        let method = ureq::http::Method::from_bytes(request.method.as_bytes())
            .with_context(|| format!("invalid method {}", request.method))?;
        if matches!(method.as_str(), "CONNECT" | "TRACE" | "TRACK") {
            bail!("method {method} is not allowed");
        }
        self.execute(Outgoing {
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
            origin: true,
        })
    }

    /// Runs a request, following redirects (at most [`MAX_REDIRECTS`]) and
    /// storing every response's cookies.
    fn execute(&self, mut request: Outgoing<'_>) -> Result<Response> {
        let first =
            url::Url::parse(request.url).with_context(|| format!("invalid URL {}", request.url))?;
        let origin = first.origin().ascii_serialization();
        let mut current = first;
        for hop in 0..=MAX_REDIRECTS {
            if !matches!(current.scheme(), "http" | "https") {
                bail!("unsupported scheme {}", current.scheme());
            }
            let mut builder = ureq::http::Request::builder()
                .method(request.method.clone())
                .uri(current.as_str())
                .header("Accept", request.accept)
                .header("Accept-Language", "en-US,en;q=0.9");
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            if request.origin {
                builder = builder.header("Origin", origin.as_str());
            }
            if let Some(referer) = request.referrer.and_then(|r| referer_header(r, &current)) {
                builder = builder.header("Referer", referer);
            }
            if let Some(cookie) = self.cookies.request_header(&current) {
                builder = builder.header("Cookie", cookie);
            }
            let http = builder
                .body(())
                .with_context(|| format!("building request to {current}"))?;
            let sent = if request.body.is_empty() {
                self.agent.run(http)
            } else {
                self.agent.run(http.map(|()| request.body.clone()))
            };
            let mut response =
                sent.with_context(|| format!("{} {}", request.method, request.url))?;
            self.cookies.store_response(
                &current,
                response
                    .headers()
                    .get_all("set-cookie")
                    .iter()
                    .filter_map(|value| value.to_str().ok()),
            );
            let status = response.status().as_u16();
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .and_then(|location| current.join(location).ok());
            if let (301 | 302 | 303 | 307 | 308, Some(next)) = (status, location) {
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
                current = next;
                continue;
            }
            let body = response.body_mut();
            let mime_type = body.mime_type().map(str::to_ascii_lowercase);
            let charset = body.charset().map(str::to_ascii_lowercase);
            let body = body
                .with_config()
                .limit(MAX_RESOURCE_BYTES)
                .read_to_vec()
                .with_context(|| format!("reading {}", request.url))?;
            return Ok(Response {
                url: current.to_string(),
                status,
                mime_type,
                charset,
                body,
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
        if let Some(access) = CookieAccess::decode(url) {
            return self.cookies.access(&access, referrer);
        }
        let result = match HttpRequest::decode(url) {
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
        let tag = &tag[..end];
        if let Some(i) = tag.find("charset") {
            let value = tag[i + "charset".len()..]
                .trim_start()
                .strip_prefix('=')?
                .trim_start()
                .trim_start_matches(['"', '\''])
                .split(|c: char| c == '"' || c == '\'' || c == ';' || c.is_whitespace() || c == '/')
                .next()?;
            if let Some(encoding) = encoding_rs::Encoding::for_label(value.as_bytes()) {
                return Some(encoding);
            }
        }
        rest = &rest[start + end.max(1)..];
    }
    None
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
        };
        assert_eq!(HttpRequest::decode(&request.encode()), Some(request));
        assert_eq!(HttpRequest::decode("https://x.test/"), None);
        assert!(is_network_url(
            &HttpRequest {
                method: "POST".into(),
                url: "http://x.test/".into(),
                headers: Vec::new(),
                body: Vec::new(),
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
                ],
                body: b"name=value".to_vec(),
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
}
