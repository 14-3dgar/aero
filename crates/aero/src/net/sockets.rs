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
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tungstenite::{Message, client::IntoClientRequest, protocol::CloseFrame};

/// Prefix of an encoded [`SocketAccess`] in place of a URL.
const PREFIX: &str = "aero-socket:";
/// How long a socket lives without being polled.
const ABANDONED: Duration = Duration::from_secs(60);
/// How long a closed, unpolled socket entry stays in [`SOCKETS`] before being reaped.
const CLOSED_TTL: Duration = Duration::from_secs(30);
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
/// Bounds on queued outgoing frames per socket so stalled peers cannot OOM.
const MAX_OUTGOING_MESSAGES: usize = 256;
const MAX_OUTGOING_BYTES: usize = 16 << 20;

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
    outgoing: Mutex<mpsc::SyncSender<(Outgoing, usize)>>,
    outgoing_bytes: AtomicUsize,
    polled: Mutex<Instant>,
    /// When `run()` exited; unpolled closed sockets are reaped after [`CLOSED_TTL`].
    closed_at: Mutex<Option<Instant>>,
    /// Set to request immediate thread exit (e.g. page navigated/closed).
    shutdown: AtomicBool,
    /// Document URL that opened this socket, if known.
    page: Option<String>,
}

static SOCKETS: LazyLock<Mutex<HashMap<u64, Arc<Socket>>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn reap_closed(sockets: &mut HashMap<u64, Arc<Socket>>, ttl: Duration) {
    sockets.retain(|_, socket| {
        lock_unpoison(&socket.closed_at).is_none_or(|closed_at| closed_at.elapsed() < ttl)
    });
}

/// Reaps any closed sockets that have gone unpolled for at least [`CLOSED_TTL`].
pub(super) fn cleanup() {
    let mut sockets = lock_unpoison(&SOCKETS);
    reap_closed(&mut sockets, CLOSED_TTL);
}

/// Closes and removes all sockets owned by `page` (e.g. when a document
/// navigates away or closes).
pub(super) fn close_for_page(page: &str) {
    let mut removed = Vec::new();
    {
        let mut sockets = lock_unpoison(&SOCKETS);
        sockets.retain(|_, socket| {
            if socket.page.as_deref() == Some(page) {
                removed.push(Arc::clone(socket));
                false
            } else {
                true
            }
        });
    }
    for socket in removed {
        socket.shutdown.store(true, Ordering::Release);
        let _ = lock_unpoison(&socket.outgoing).try_send((Outgoing::Close(None), 0));
    }
}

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
            let socket = {
                let mut sockets = lock_unpoison(&SOCKETS);
                reap_closed(&mut sockets, CLOSED_TTL);
                sockets.get(id).cloned()
            };
            let Some(socket) = socket else {
                let closed = Event::Closed {
                    code: 1006,
                    reason: String::new(),
                    clean: false,
                };
                return serde_json::to_vec(&serde_json::json!({ "events": [closed] })).ok();
            };
            *lock_unpoison(&socket.polled) = Instant::now();
            let events: Vec<Event> = {
                let mut queue = lock_unpoison(&socket.events);
                queue.1 = 0;
                queue.0.drain(..).collect()
            };
            if events
                .iter()
                .any(|event| matches!(event, Event::Closed { .. }))
            {
                lock_unpoison(&SOCKETS).remove(id);
            }
            serde_json::json!({ "events": events })
        }
        SocketAccess::Send { id, frames } => {
            let socket = lock_unpoison(&SOCKETS).get(id).cloned();
            if let Some(socket) = socket {
                let outgoing = lock_unpoison(&socket.outgoing);
                for frame in frames {
                    let (message, size) = match frame {
                        Frame::Text { data } => (
                            Outgoing::Message(Message::Text(data.as_str().into())),
                            data.len(),
                        ),
                        Frame::Binary { data } => {
                            let bytes = base64::engine::general_purpose::STANDARD
                                .decode(data)
                                .ok()?;
                            let len = bytes.len();
                            (Outgoing::Message(Message::Binary(bytes.into())), len)
                        }
                        Frame::Close { code, reason } => (
                            Outgoing::Close(code.map(|code| CloseFrame {
                                code: code.into(),
                                reason: reason.as_str().into(),
                            })),
                            reason.len(),
                        ),
                    };
                    if socket
                        .outgoing_bytes
                        .load(Ordering::Relaxed)
                        .saturating_add(size)
                        > MAX_OUTGOING_BYTES
                    {
                        break;
                    }
                    match outgoing.try_send((message, size)) {
                        Ok(()) => {
                            socket.outgoing_bytes.fetch_add(size, Ordering::Relaxed);
                        }
                        Err(mpsc::TrySendError::Full(_) | mpsc::TrySendError::Disconnected(_)) => {
                            break;
                        }
                    }
                }
            }
            serde_json::json!({})
        }
    };
    serde_json::to_vec(&json).ok()
}

/// Connects to the first reachable address in `addrs` within `timeout`,
/// splitting the remaining budget across addresses so an unreachable IPv6
/// record does not starve IPv4 fallback.
fn connect_addrs(addrs: &[SocketAddr], timeout: Duration) -> anyhow::Result<TcpStream> {
    anyhow::ensure!(!addrs.is_empty(), "host has no address");
    let deadline = Instant::now() + timeout;
    let mut last_error = None;
    for (idx, addr) in addrs.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let left = (addrs.len() - idx) as u32;
        let attempt_timeout = (remaining / left).max(Duration::from_secs(1).min(remaining));
        match TcpStream::connect_timeout(addr, attempt_timeout) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .map(anyhow::Error::from)
        .unwrap_or_else(|| anyhow::anyhow!("connection timed out")))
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
    {
        let mut sockets = lock_unpoison(&SOCKETS);
        reap_closed(&mut sockets, CLOSED_TTL);
        anyhow::ensure!(sockets.len() < MAX_SOCKETS, "too many open sockets");
    }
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
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
    let stream = connect_addrs(&addrs, CONNECT_TIMEOUT)?;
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
    let (sender, receiver) = mpsc::sync_channel(MAX_OUTGOING_MESSAGES);
    let entry = Arc::new(Socket {
        events: Mutex::default(),
        outgoing: Mutex::new(sender),
        outgoing_bytes: AtomicUsize::new(0),
        polled: Mutex::new(Instant::now()),
        closed_at: Mutex::new(None),
        shutdown: AtomicBool::new(false),
        page: page.map(str::to_owned),
    });
    {
        let mut sockets = lock_unpoison(&SOCKETS);
        reap_closed(&mut sockets, CLOSED_TTL);
        anyhow::ensure!(sockets.len() < MAX_SOCKETS, "too many open sockets");
        sockets.insert(id, Arc::clone(&entry));
    }
    if let Err(error) = std::thread::Builder::new()
        .name("aero-websocket".into())
        .spawn(move || run(socket, &entry, &receiver, id))
    {
        lock_unpoison(&SOCKETS).remove(&id);
        return Err(error.into());
    }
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
    outgoing: &mpsc::Receiver<(Outgoing, usize)>,
    id: u64,
) {
    let push = |event: Event, size: usize| {
        let mut queue = lock_unpoison(&entry.events);
        queue.1 += size;
        queue.0.push_back(event);
        queue.1 <= MAX_QUEUED
    };
    let mut closing: Option<(u16, String)> = None;
    let closed = loop {
        if entry.shutdown.load(Ordering::Acquire)
            || lock_unpoison(&entry.polled).elapsed() > ABANDONED
        {
            let _ = socket.close(None);
            let _ = socket.flush();
            lock_unpoison(&SOCKETS).remove(&id);
            return;
        }
        let mut failed = false;
        while let Ok((message, size)) = outgoing.try_recv() {
            entry.outgoing_bytes.fetch_sub(size, Ordering::Relaxed);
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
    *lock_unpoison(&entry.closed_at) = Some(Instant::now());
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

    #[test]
    fn closed_unpolled_sockets_are_reaped_after_ttl() {
        let (tx_open, _rx_open) = mpsc::sync_channel(MAX_OUTGOING_MESSAGES);
        let (tx_fresh, _rx_fresh) = mpsc::sync_channel(MAX_OUTGOING_MESSAGES);
        let (tx_stale, _rx_stale) = mpsc::sync_channel(MAX_OUTGOING_MESSAGES);

        let now = Instant::now();
        let make = |tx, closed_at| {
            Arc::new(Socket {
                events: Mutex::default(),
                outgoing: Mutex::new(tx),
                outgoing_bytes: AtomicUsize::new(0),
                polled: Mutex::new(now),
                closed_at: Mutex::new(closed_at),
                shutdown: AtomicBool::new(false),
                page: Some("http://reap.test/".into()),
            })
        };

        let mut map = HashMap::new();
        map.insert(1, make(tx_open, None));
        map.insert(2, make(tx_fresh, Some(now)));
        map.insert(
            3,
            make(tx_stale, Some(now - CLOSED_TTL - Duration::from_secs(1))),
        );

        reap_closed(&mut map, CLOSED_TTL);
        assert!(map.contains_key(&1), "open socket must stay");
        assert!(map.contains_key(&2), "recently closed socket must stay");
        assert!(
            !map.contains_key(&3),
            "expired closed socket must be reaped"
        );

        // Real socket closed by peer records `closed_at` and is reaped on cleanup().
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            let _ = ws.close(None);
            let _ = ws.flush();
        });
        let cookies = CookieJar::in_memory();
        let opened = answer(
            SocketAccess::Open {
                url: format!("ws://{address}/"),
                protocols: Vec::new(),
            },
            &cookies,
        );
        let id = opened["id"].as_u64().unwrap();
        server.join().unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let closed_at = lock_unpoison(&SOCKETS)
                .get(&id)
                .and_then(|s| *lock_unpoison(&s.closed_at));
            if closed_at.is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "socket never recorded closed_at");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Simulate TTL expiry and verify cleanup() removes the unpolled closed entry.
        if let Some(entry) = lock_unpoison(&SOCKETS).get(&id).cloned() {
            *lock_unpoison(&entry.closed_at) =
                Some(Instant::now() - CLOSED_TTL - Duration::from_secs(1));
        }
        cleanup();
        assert!(!lock_unpoison(&SOCKETS).contains_key(&id));
    }

    #[test]
    fn outgoing_queue_is_bounded_and_nonblocking() {
        let (tx, rx) = mpsc::sync_channel(MAX_OUTGOING_MESSAGES);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let entry = Arc::new(Socket {
            events: Mutex::default(),
            outgoing: Mutex::new(tx),
            outgoing_bytes: AtomicUsize::new(0),
            polled: Mutex::new(Instant::now()),
            closed_at: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            page: Some("http://bounded.test/".into()),
        });
        lock_unpoison(&SOCKETS).insert(id, Arc::clone(&entry));

        let frames: Vec<Frame> = (0..(MAX_OUTGOING_MESSAGES + 50))
            .map(|i| Frame::Text {
                data: format!("msg-{i}"),
            })
            .collect();
        let cookies = CookieJar::in_memory();
        let _ = super::access(&SocketAccess::Send { id, frames }, None, &cookies);

        let mut drained = 0;
        while rx.try_recv().is_ok() {
            drained += 1;
        }
        assert_eq!(drained, MAX_OUTGOING_MESSAGES);

        // Verify close_for_page removes and marks shutdown.
        close_for_page("http://bounded.test/");
        assert!(!lock_unpoison(&SOCKETS).contains_key(&id));
        assert!(entry.shutdown.load(Ordering::Acquire));
    }

    #[test]
    fn connect_addrs_falls_back_to_later_address() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live = listener.local_addr().unwrap();
        // Bind and immediately drop a listener to get a refused local port.
        let dead = {
            let tmp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            tmp.local_addr().unwrap()
        };
        let accept = std::thread::spawn(move || listener.accept().is_ok());
        let stream = connect_addrs(&[dead, live], Duration::from_secs(5)).unwrap();
        assert_eq!(stream.peer_addr().unwrap(), live);
        assert!(accept.join().unwrap());
    }
}
