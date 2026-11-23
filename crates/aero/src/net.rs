//! HTTP(S) fetching in the browser process (roadmap M5, first slice).
//!
//! The renderer never does I/O: the browser process fetches documents and the
//! subresources a render reports missing, then hands the bytes over. This module is
//! the network side of that: HTTP/1.1 over TLS with certificate verification (rustls,
//! webpki roots), redirects, gzip/brotli, a session cookie jar, and limits on time
//! and size. There is no cache, HTTP/2, CORS or partitioning yet.
use crate::subresource::MAX_RESOURCE_BYTES;
use anyhow::{Context, Result, bail};
use std::time::Duration;
use ureq::ResponseExt;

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

/// An HTTP client for one browsing session (cookies persist across its requests).
pub struct Fetcher {
    agent: ureq::Agent,
}

impl Default for Fetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Fetcher {
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .max_redirects(MAX_REDIRECTS)
            .save_redirect_history(true)
            // Error pages are documents too: report the status instead of failing.
            .http_status_as_error(false)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RESPONSE_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build();
        Self {
            agent: config.into(),
        }
    }

    /// Fetches an `http:` or `https:` URL with a GET request.
    pub fn fetch(&self, url: &str) -> Result<Response> {
        let parsed = url::Url::parse(url).with_context(|| format!("invalid URL {url}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("unsupported scheme {}", parsed.scheme());
        }
        let mut response = self
            .agent
            .get(parsed.as_str())
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
            )
            .header("Accept-Language", "en-US,en;q=0.9")
            .call()
            .with_context(|| format!("fetching {url}"))?;
        let status = response.status().as_u16();
        let final_url = response.get_uri().to_string();
        let body = response.body_mut();
        let mime_type = body.mime_type().map(str::to_ascii_lowercase);
        let charset = body.charset().map(str::to_ascii_lowercase);
        let body = body
            .with_config()
            .limit(MAX_RESOURCE_BYTES)
            .read_to_vec()
            .with_context(|| format!("reading {url}"))?;
        Ok(Response {
            url: final_url,
            status,
            mime_type,
            charset,
            body,
        })
    }

    /// Subresource fetch for `client::render_with_resources`: the body of a
    /// successful response, or `None` (failed requests and error statuses render as
    /// missing resources, as browsers treat failed loads).
    pub fn fetch_resource(&self, url: &str) -> Option<Vec<u8>> {
        match self.fetch(url) {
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

/// Whether `url` is fetched over the network (as opposed to `file:` or `data:`).
pub fn is_network_url(url: &str) -> bool {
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
