//! WebSocket connections for pages (RFC 6455, via tungstenite).
//!
//! The browser owns every socket; a page reaches its sockets through the
//! resource loader with an encoded [`SocketAccess`] in place of a URL, like
//! cookie access. Each socket runs on its own thread, which queues incoming
//! messages until the page polls for them (`script/websocket.js` polls on a
//! timer), so no fetch worker ever waits on a socket. A socket the page
//! stops polling (it navigated away or closed) is dropped after
//! [`ABANDONED`].
use super::CookieJar;
use base64::Engine as _;
use std::{
    collections::{HashMap, VecDeque},
    net::{TcpStream, ToSocketAddrs},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tungstenite::{Message, client::IntoClientRequest, protocol::CloseFrame};

/// Prefix of an encoded [`SocketAccess`] in place of a URL.
const PREFIX: &str = "aero-socket:";
/// How long a socket lives without being polled.
const ABANDONED: Duration = Duration::from_secs(60);
/// How long a socket thread waits for incoming data before it looks at the
/// page's outgoing messages again.
const READ_SLICE: Duration = Duration::from_millis(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Most sockets the browser keeps open at once.
const MAX_SOCKETS: usize = 64;
/// Largest incoming message (tungstenite's limit) and most bytes queued for
/// a page that does not poll them.
const MAX_MESSAGE: usize = 16 << 20;
const MAX_QUEUED: usize = 64 << 20;

/// A page's operation on its sockets.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum SocketAccess {
    /// Connects to a ws(s) URL, offering `protocols`. Answers
    /// `{"id", "protocol", "extensions"}`; a failed connection is a network
    /// error.
    Open { url: String, protocols: Vec<String> },
    /// The events since the last poll: `{"events": [...]}`, each
    /// `{"kind": "text"|"binary", "data"}` (binary data in base64) or
    /// `{"kind": "closed", "code", "reason", "clean"}`, the last one.
    Poll { id: u64 },
    /// Sends `frames` in order. The page keeps one send in flight per
    /// socket (fetch workers run concurrently), so its messages keep their
    /// order.
    Send { id: u64, frames: Vec<Frame> },
}

impl SocketAccess {
    /// The access as a string a resource loader carries in place of a URL.
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("socket access serializes");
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

/// An outgoing message, or the start of the closing handshake.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Frame {
    Text {
        data: String,
    },
    /// `data` in base64.
    Binary {
        data: String,
    },
    Close {
        code: Option<u16>,
        reason: String,
    },
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Event {
    Text {
        data: String,
    },
    Binary {
        data: String,
    },
    Closed {
        code: u16,
        reason: String,
        clean: bool,
    },
}

enum Outgoing {
    Message(Message),
    Close(Option<CloseFrame>),
}

struct Socket {
    /// Incoming events and their size in bytes.
    events: Mutex<(VecDeque<Event>, usize)>,
    outgoing: Mutex<mpsc::Sender<Outgoing>>,
    polled: Mutex<Instant>,
}

static SOCKETS: LazyLock<Mutex<HashMap<u64, Arc<Socket>>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Answers a page's socket access; `page` is the URL of the document
/// asking, whose origin the handshake sends.
pub(super) fn access(
    access: &SocketAccess,
    page: Option<&str>,
    cookies: &CookieJar,
) -> Option<Vec<u8>> {
    let json = match access {
        SocketAccess::Open { url, protocols } => match open(url, protocols, page, cookies) {
            Ok(json) => json,
            Err(error) => {
                super::trace(&format!("websocket {url}: {error:#}"));
                return None;
            }
        },
        SocketAccess::Poll { id } => {
            let socket = SOCKETS.lock().expect("sockets poisoned").get(id).cloned();
            let Some(socket) = socket else {
                let closed = Event::Closed {
                    code: 1006,
                    reason: String::new(),
                    clean: false,
                };
                return serde_json::to_vec(&serde_json::json!({ "events": [closed] })).ok();
            };
            *socket.polled.lock().expect("socket poisoned") = Instant::now();
            let events: Vec<Event> = {
                let mut queue = socket.events.lock().expect("socket poisoned");
                queue.1 = 0;
                queue.0.drain(..).collect()
            };
            if events
                .iter()
                .any(|event| matches!(event, Event::Closed { .. }))
            {
                SOCKETS.lock().expect("sockets poisoned").remove(id);
            }
            serde_json::json!({ "events": events })
        }
        SocketAccess::Send { id, frames } => {
            let socket = SOCKETS.lock().expect("sockets poisoned").get(id).cloned();
            if let Some(socket) = socket {
                let outgoing = socket.outgoing.lock().expect("socket poisoned");
                for frame in frames {
                    let message = match frame {
                        Frame::Text { data } => {
                            Outgoing::Message(Message::Text(data.as_str().into()))
                        }
                        Frame::Binary { data } => Outgoing::Message(Message::Binary(
                            base64::engine::general_purpose::STANDARD
                                .decode(data)
                                .ok()?
                                .into(),
                        )),
                        Frame::Close { code, reason } => {
                            Outgoing::Close(code.map(|code| CloseFrame {
                                code: code.into(),
                                reason: reason.as_str().into(),
                            }))
                        }
                    };
                    let _ = outgoing.send(message);
                }
            }
            serde_json::json!({})
        }
    };
    serde_json::to_vec(&json).ok()
}

fn open(
    url: &str,
    protocols: &[String],
    page: Option<&str>,
    cookies: &CookieJar,
) -> anyhow::Result<serde_json::Value> {
    let target = url::Url::parse(url)?;
    let secure = match target.scheme() {
        "ws" => false,
        "wss" => true,
        scheme => anyhow::bail!("unsupported scheme {scheme}:"),
    };
    anyhow::ensure!(
        SOCKETS.lock().expect("sockets poisoned").len() < MAX_SOCKETS,
        "too many open sockets"
    );
    let host = target
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("no host"))?;
    let port = target
        .port_or_known_default()
        .unwrap_or(if secure { 443 } else { 80 });
    let mut request = url.into_client_request()?;
    let headers = request.headers_mut();
    headers.insert("User-Agent", super::USER_AGENT.parse()?);
    if let Some(origin) = page
        .and_then(|page| url::Url::parse(page).ok())
        .map(|page| page.origin().ascii_serialization())
        .filter(|origin| origin != "null")
    {
        headers.insert("Origin", origin.parse()?);
    }
    if !protocols.is_empty() {
        headers.insert("Sec-WebSocket-Protocol", protocols.join(", ").parse()?);
    }
    // Cookies go with the handshake as with an http(s) request to the URL.
    let mut http = target.clone();
    let _ = http.set_scheme(if secure { "https" } else { "http" });
    if let Some(cookie) = cookies.request_header(&http) {
        headers.insert("Cookie", cookie.parse()?);
    }
    let address = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| anyhow::anyhow!("{host} has no address"))?;
    let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    stream.set_nodelay(true)?;
    let tcp = stream.try_clone()?;
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (socket, response) =
        tungstenite::client_tls_with_config(request, stream, Some(config), None)
            .map_err(|error| anyhow::anyhow!("handshake failed: {error}"))?;
    let set_cookies = response.headers().get_all("set-cookie");
    cookies.store_response(
        &http,
        set_cookies.iter().filter_map(|value| value.to_str().ok()),
    );
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let protocol = header("sec-websocket-protocol");
    anyhow::ensure!(
        protocol.is_empty() || protocols.contains(&protocol),
        "the server chose a protocol that was not offered"
    );
    let extensions = header("sec-websocket-extensions");
    // From now on reads give up after a slice, so the thread also sends.
    tcp.set_read_timeout(Some(READ_SLICE))?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (sender, receiver) = mpsc::channel();
    let entry = Arc::new(Socket {
        events: Mutex::default(),
        outgoing: Mutex::new(sender),
        polled: Mutex::new(Instant::now()),
    });
    SOCKETS
        .lock()
        .expect("sockets poisoned")
        .insert(id, Arc::clone(&entry));
    std::thread::Builder::new()
        .name("aero-websocket".into())
        .spawn(move || run(socket, &entry, &receiver, id))?;
    Ok(serde_json::json!({ "id": id, "protocol": protocol, "extensions": extensions }))
}

/// Whether an I/O error only means that the read slice ended.
fn timed_out(error: &tungstenite::Error) -> bool {
    matches!(error, tungstenite::Error::Io(error)
        if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut))
}

fn run<S: std::io::Read + std::io::Write>(
    mut socket: tungstenite::WebSocket<S>,
    entry: &Socket,
    outgoing: &mpsc::Receiver<Outgoing>,
    id: u64,
) {
    let push = |event: Event, size: usize| {
        let mut queue = entry.events.lock().expect("socket poisoned");
        queue.1 += size;
        queue.0.push_back(event);
        queue.1 <= MAX_QUEUED
    };
    let mut closing: Option<(u16, String)> = None;
    let closed = loop {
        if entry.polled.lock().expect("socket poisoned").elapsed() > ABANDONED {
            let _ = socket.close(None);
            let _ = socket.flush();
            SOCKETS.lock().expect("sockets poisoned").remove(&id);
            return;
        }
        let mut failed = false;
        while let Ok(message) = outgoing.try_recv() {
            let result = match message {
                Outgoing::Message(message) => socket.send(message),
                Outgoing::Close(frame) => socket.close(frame),
            };
            if let Err(error) = result
                && !timed_out(&error)
                && !matches!(error, tungstenite::Error::AlreadyClosed)
            {
                failed = true;
            }
        }
        if failed {
            break None;
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                let size = text.len();
                if !push(
                    Event::Text {
                        data: text.as_str().into(),
                    },
                    size,
                ) {
                    break None;
                }
            }
            Ok(Message::Binary(bytes)) => {
                let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
                if !push(Event::Binary { data }, bytes.len()) {
                    break None;
                }
            }
            Ok(Message::Close(frame)) => {
                closing = Some(frame.map_or((1005, String::new()), |frame| {
                    (frame.code.into(), frame.reason.as_str().into())
                }));
            }
            Ok(_) => {}
            Err(error) if timed_out(&error) => {
                // Pongs and close replies tungstenite queued.
                let _ = socket.flush();
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                break Some(closing.take().unwrap_or((1005, String::new())));
            }
            // Once the peer's close frame came, the connection ending in any
            // way completes the closing handshake.
            Err(_) => break closing.take(),
        }
    };
    let (code, reason, clean) = match closed {
        Some((code, reason)) => (code, reason, true),
        None => (1006, String::new(), false),
    };
    push(
        Event::Closed {
            code,
            reason,
            clean,
        },
        0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(access: SocketAccess, cookies: &CookieJar) -> serde_json::Value {
        let bytes = super::access(&access, Some("http://page.test/"), cookies).expect("answered");
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    // tungstenite's handshake callback returns its (large) error response.
    #[allow(clippy::result_large_err)]
    fn sockets_exchange_messages_in_order_and_close_cleanly() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut origin = String::new();
            let callback =
                |request: &tungstenite::handshake::server::Request,
                 mut response: tungstenite::handshake::server::Response| {
                    origin = request.headers()["origin"].to_str().unwrap().into();
                    response
                        .headers_mut()
                        .insert("sec-websocket-protocol", "chat".parse().unwrap());
                    Ok(response)
                };
            let mut socket = tungstenite::accept_hdr(stream, callback).unwrap();
            loop {
                match socket.read() {
                    Ok(message @ (Message::Text(_) | Message::Binary(_))) => {
                        socket.send(message).unwrap()
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            origin
        });
        let cookies = CookieJar::in_memory();
        let opened = answer(
            SocketAccess::Open {
                url: format!("ws://{address}/"),
                protocols: vec!["chat".into(), "other".into()],
            },
            &cookies,
        );
        assert_eq!(opened["protocol"], "chat");
        let id = opened["id"].as_u64().unwrap();
        let frames = vec![
            Frame::Text { data: "one".into() },
            Frame::Binary {
                data: "AQID".into(),
            },
            Frame::Text { data: "two".into() },
            Frame::Close {
                code: Some(3000),
                reason: "done".into(),
            },
        ];
        answer(SocketAccess::Send { id, frames }, &cookies);
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let polled = answer(SocketAccess::Poll { id }, &cookies);
            events.extend(polled["events"].as_array().unwrap().iter().cloned());
            if events.iter().any(|event| event["kind"] == "closed") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let events = serde_json::Value::Array(events).to_string();
        assert_eq!(
            events,
            r#"[{"kind":"text","data":"one"},{"kind":"binary","data":"AQID"},{"kind":"text","data":"two"},{"kind":"closed","code":3000,"reason":"done","clean":true}]"#
        );
        assert_eq!(server.join().unwrap(), "http://page.test");
        // A closed socket is forgotten; polling it reports an abnormal close.
        let polled = answer(SocketAccess::Poll { id }, &cookies).to_string();
        assert!(polled.contains("1006"), "{polled}");
    }

    #[test]
    fn failed_connections_are_network_errors() {
        let cookies = CookieJar::in_memory();
        let access = SocketAccess::Open {
            url: "ws://127.0.0.1:1/".into(),
            protocols: Vec::new(),
        };
        assert_eq!(super::access(&access, None, &cookies), None);
        assert_eq!(SocketAccess::decode(&access.encode()), Some(access));
    }
}
