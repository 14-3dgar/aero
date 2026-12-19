//! `fetch()` and `XMLHttpRequest` requests from pages (Fetch Standard, main
//! fetch, simplified): the browser applies the request's credentials mode,
//! redirect mode and the CORS protocol (preflight, `Access-Control-Allow-*`
//! checks, exposed headers) against the page's origin, and answers with a
//! [`FetchedResponse`] envelope carrying status, headers and final URL.
//! The renderer is never trusted with the decision.
//! Reference: https://fetch.spec.whatwg.org/#main-fetch
use super::{CookiePolicy, Fetcher, HttpRequest, Outgoing, Response, forbidden_header};
use anyhow::{Result, bail};

/// How a page's request is made; set on [`HttpRequest::script`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScriptFetch {
    /// `cors`, `no-cors` or `same-origin`.
    pub mode: String,
    /// `omit`, `same-origin` or `include`.
    pub credentials: String,
    /// `follow`, `error` or `manual`.
    pub redirect: String,
    /// The URL of the document whose script made the request (its origin
    /// and referrer), when it is not the top-level page's: a request from
    /// an iframe's document is same-origin with that document, not with
    /// the page around it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
}

impl Default for ScriptFetch {
    fn default() -> Self {
        Self {
            mode: "cors".into(),
            credentials: "same-origin".into(),
            redirect: "follow".into(),
            document: None,
        }
    }
}

/// A response as the page sees it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FetchedResponse {
    /// `basic`, `cors`, `opaque` or `opaqueredirect`.
    pub kind: String,
    pub url: String,
    pub redirected: bool,
    pub status: u16,
    pub status_text: String,
    /// The headers the page may read, names lowercase.
    pub headers: Vec<(String, String)>,
    #[serde(skip)]
    pub body: Vec<u8>,
}

impl FetchedResponse {
    /// The response as bytes a resource loader carries: the length of the
    /// JSON head (4 bytes, big endian), the head, then the body.
    pub fn encode(&self) -> Vec<u8> {
        let head = serde_json::to_vec(self).expect("response head serializes");
        let mut bytes = Vec::with_capacity(4 + head.len() + self.body.len());
        bytes.extend_from_slice(&(head.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&head);
        bytes.extend_from_slice(&self.body);
        bytes
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let length = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let head = bytes.get(4..4 + length)?;
        let mut response: Self = serde_json::from_slice(head).ok()?;
        response.body = bytes[4 + length..].to_vec();
        Some(response)
    }
    fn opaque(kind: &str) -> Self {
        Self {
            kind: kind.into(),
            url: String::new(),
            redirected: false,
            status: 0,
            status_text: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

/// Response headers a cross-origin page may always read.
const SAFELISTED_RESPONSE: [&str; 7] = [
    "cache-control",
    "content-language",
    "content-length",
    "content-type",
    "expires",
    "last-modified",
    "pragma",
];

/// Whether a request header needs no preflight (Fetch §2.2.2, simplified:
/// values are not checked beyond Content-Type's MIME type).
fn safelisted_request_header(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let essence = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            matches!(
                essence.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    }
}

/// The comma-separated tokens of a header, lowercase.
fn tokens(response: &Response, name: &str) -> Vec<String> {
    response
        .headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case(name))
        .flat_map(|(_, value)| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect()
}

fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

/// The CORS check (Fetch §4.9): the response allows `origin` to read it.
fn cors_allows(response: &Response, origin: &str, credentials: bool) -> bool {
    match header(response, "access-control-allow-origin") {
        Some("*") if !credentials => true,
        Some(allowed) if allowed == origin => {
            !credentials || header(response, "access-control-allow-credentials") == Some("true")
        }
        _ => false,
    }
}

impl Fetcher {
    /// Runs a page's request for the document at `page` and returns the
    /// response envelope, or None for a network error (including a failed
    /// CORS check).
    pub(super) fn script_fetch(
        &self,
        request: &HttpRequest,
        page: Option<&str>,
    ) -> Option<Vec<u8>> {
        match self.script_fetch_response(request, page) {
            Ok(response) => Some(response.encode()),
            Err(error) => {
                super::trace(&format!("script fetch {}: {error:#}", request.url));
                None
            }
        }
    }

    fn script_fetch_response(
        &self,
        request: &HttpRequest,
        page: Option<&str>,
    ) -> Result<FetchedResponse> {
        let options = request.script.clone().unwrap_or_default();
        let mut current_url = url::Url::parse(&request.url)?;
        let page = options
            .document
            .as_deref()
            .or(page)
            .and_then(|page| url::Url::parse(page).ok());
        let origin = page.as_ref().map(|page| page.origin());
        let serialized = origin
            .as_ref()
            .map_or_else(|| "null".to_owned(), |origin| origin.ascii_serialization());
        let mut method = request.method.to_ascii_uppercase();
        let mut headers: Vec<(String, String)> = request
            .headers
            .iter()
            .filter(|(name, _)| !forbidden_header(name))
            .cloned()
            .collect();
        let mut body = request.body.clone();
        let no_cors = options.mode == "no-cors";
        if no_cors && !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
            bail!("no-cors requests are GET, HEAD or POST");
        }
        let include = options.credentials == "include";
        let mut tainted = false;

        for hop in 0..=super::MAX_REDIRECTS {
            if !matches!(current_url.scheme(), "http" | "https") {
                bail!("unsupported scheme {}", current_url.scheme());
            }
            let same_origin = origin
                .as_ref()
                .is_none_or(|origin| *origin == current_url.origin());
            if !same_origin && options.mode == "same-origin" {
                bail!("same-origin request to another origin");
            }
            let cross = tainted || !same_origin;
            let cors_origin = if tainted { "null" } else { serialized.as_str() };
            let credentials = match options.credentials.as_str() {
                "include" => CookiePolicy::Always,
                "omit" => CookiePolicy::Never,
                _ => {
                    if tainted {
                        CookiePolicy::Never
                    } else {
                        origin
                            .clone()
                            .map_or(CookiePolicy::Always, CookiePolicy::SameOriginAs)
                    }
                }
            };

            // A preflight for what a simple cross-origin request cannot carry.
            if cross && !no_cors {
                let unsafe_headers: Vec<String> = headers
                    .iter()
                    .filter(|(name, value)| !safelisted_request_header(name, value))
                    .map(|(name, _)| name.to_ascii_lowercase())
                    .collect();
                if !matches!(method.as_str(), "GET" | "HEAD" | "POST") || !unsafe_headers.is_empty()
                {
                    let mut preflight =
                        vec![("Access-Control-Request-Method".to_owned(), method.clone())];
                    if !unsafe_headers.is_empty() {
                        preflight.push((
                            "Access-Control-Request-Headers".to_owned(),
                            unsafe_headers.join(","),
                        ));
                    }
                    let answer = self.execute(Outgoing {
                        method: ureq::http::Method::OPTIONS,
                        url: current_url.as_str(),
                        accept: "*/*",
                        headers: preflight,
                        body: Vec::new(),
                        referrer: page.as_ref().map(url::Url::as_str),
                        origin: Some(cors_origin.to_owned()),
                        cookies: CookiePolicy::Never,
                        follow_redirects: false,
                        streaming: false,
                    })?;
                    if !(200..300).contains(&answer.status)
                        || !cors_allows(&answer, cors_origin, include)
                    {
                        bail!("preflight refused ({})", answer.status);
                    }
                    let methods = tokens(&answer, "access-control-allow-methods");
                    let wildcard = !include && methods.iter().any(|m| m == "*");
                    if !matches!(method.as_str(), "GET" | "HEAD" | "POST")
                        && !wildcard
                        && !methods.iter().any(|m| m.eq_ignore_ascii_case(&method))
                    {
                        bail!("preflight does not allow {method}");
                    }
                    let allowed = tokens(&answer, "access-control-allow-headers");
                    let any = !include && allowed.iter().any(|h| h == "*");
                    if let Some(missing) = unsafe_headers
                        .iter()
                        .find(|name| !any && !allowed.contains(name))
                    {
                        bail!("preflight does not allow header {missing}");
                    }
                }
            }

            let response = self.execute(Outgoing {
                method: ureq::http::Method::from_bytes(method.as_bytes())?,
                url: current_url.as_str(),
                accept: "*/*",
                headers: headers.clone(),
                body: body.clone(),
                referrer: page.as_ref().map(url::Url::as_str),
                origin: (cross || !matches!(method.as_str(), "GET" | "HEAD"))
                    .then(|| cors_origin.to_owned()),
                cookies: credentials,
                follow_redirects: false,
                streaming: false,
            })?;

            if let Some(location) = header(&response, "location")
                && (300..400).contains(&response.status)
            {
                if options.redirect == "error" {
                    bail!("redirect with redirect mode error");
                }
                if options.redirect != "follow" {
                    return Ok(FetchedResponse::opaque("opaqueredirect"));
                }
                if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                    // Check CORS on every cross-origin redirect hop before following.
                    if cross && !no_cors && !cors_allows(&response, cors_origin, include) {
                        bail!("CORS check failed on redirect for {}", response.url);
                    }
                    if hop == super::MAX_REDIRECTS {
                        bail!("too many redirects fetching {}", request.url);
                    }
                    let next_url = current_url.join(location)?;
                    // Fetch §4.4 HTTP-redirect fetch, step 12.
                    if (response.status == 303 && method != "HEAD")
                        || (matches!(response.status, 301 | 302) && method == "POST")
                    {
                        method = "GET".into();
                        body.clear();
                        headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
                    }
                    // Fetch §4.4: strip Authorization on cross-origin redirect and taint
                    // the origin when redirecting across origins from a cross-origin hop.
                    if current_url.origin() != next_url.origin() {
                        headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
                        if !same_origin {
                            tainted = true;
                        }
                    }
                    current_url = next_url;
                    continue;
                }
            }

            if cross && no_cors {
                return Ok(FetchedResponse::opaque("opaque"));
            }
            if cross && !cors_allows(&response, cors_origin, include) {
                bail!("CORS check failed for {}", response.url);
            }
            let exposed = tokens(&response, "access-control-expose-headers");
            let expose_all = !include && exposed.iter().any(|h| h == "*");
            let response_headers = response
                .headers
                .iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
                .filter(|(name, _)| name != "set-cookie" && name != "set-cookie2")
                .filter(|(name, _)| {
                    !cross
                        || expose_all
                        || SAFELISTED_RESPONSE.contains(&name.as_str())
                        || exposed.contains(name)
                })
                .collect();
            return Ok(FetchedResponse {
                kind: if cross { "cors" } else { "basic" }.into(),
                url: response.url,
                redirected: hop > 0,
                status: response.status,
                status_text: response.status_text,
                headers: response_headers,
                body: response.body,
            });
        }
        unreachable!("the last hop returns or fails")
    }
}
