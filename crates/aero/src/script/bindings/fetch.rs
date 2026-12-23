//! `fetch()` natives (fetch.js). A request is queued here with a fetch id the
//! realm keeps; the scheduler (`scheduling.rs`) starts it on the agent's
//! resource loader, and its completion runs as a networking task in the
//! requesting realm, which takes the body with `fetchTake`.
//! Reference: https://fetch.spec.whatwg.org/#fetch-method
use super::{Strings, native};
use crate::script::process::DocumentState;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
};

/// Most loader requests a session keeps in flight; further ones wait in a
/// queue until one completes.
pub(in crate::script) const MAX_IN_FLIGHT: usize = 256;

/// A request for the scheduler. `immediate` is the outcome of a request
/// answered without the loader (a `data:` URL).
pub(in crate::script) struct Request {
    pub realm: usize,
    pub id: u32,
    pub url: String,
    /// What the loader is asked for when it is not a plain GET of `url`: an
    /// encoded `net::HttpRequest`.
    pub wire: Option<String>,
    pub immediate: Option<Option<Vec<u8>>>,
}

#[derive(Default)]
struct State {
    next: u32,
    /// Requests for the scheduler to start.
    requests: Vec<Request>,
    /// Loader requests waiting for a free slot, oldest first.
    waiting: VecDeque<Request>,
    /// Loader requests handed to the scheduler and not yet delivered.
    started: HashSet<u32>,
    cancels: Vec<u32>,
    /// Ids queued or started and not yet delivered or cancelled.
    live: HashMap<u32, usize>,
    /// Requests answered with a `net::FetchedResponse` envelope.
    envelopes: HashSet<u32>,
    /// Delivered bodies (realm, URL, bytes or None for a network error)
    /// until the completion task takes them.
    bodies: HashMap<u32, (usize, String, Option<Vec<u8>>)>,
}
thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    /// What the browser gave the open document: (its URL, its cookies and
    /// storage when it opened).
    static OPENED: RefCell<Option<(String, DocumentState)>> = const { RefCell::new(None) };
}

/// Sets the browser state of the document opening at `url`.
pub(in crate::script) fn seed_state(url: Option<String>, state: DocumentState) {
    OPENED.with(|slot| *slot.borrow_mut() = url.map(|url| (url, state)));
}

/// `f` of the opened document's state when `url` has its storage origin.
fn opened_state<T: Default>(url: &str, f: impl FnOnce(&DocumentState) -> T) -> T {
    let origin = crate::storage::origin_key(url);
    OPENED.with(|slot| match &*slot.borrow() {
        Some((opened, state))
            if origin.is_some() && crate::storage::origin_key(opened) == origin =>
        {
            f(state)
        }
        _ => T::default(),
    })
}

/// Queues a loader request whose response nobody takes (a cookie or storage
/// write for the browser).
fn queue_write(realm: usize, url: String, wire: String) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.next = state
            .next
            .checked_add(1)
            .filter(|id| *id <= i32::MAX as u32)
            .unwrap_or(1);
        let id = state.next;
        // Not live: the (empty) response is dropped on delivery.
        state.waiting.push_back(Request {
            realm,
            id,
            url,
            wire: Some(wire),
            immediate: None,
        });
    });
}

/// Forgets every request (a new session or the end of one).
pub(in crate::script) fn reset() {
    STATE.with(|state| *state.borrow_mut() = State::default());
}
/// The requests to start now: every immediate one, and waiting loader
/// requests while fewer than [`MAX_IN_FLIGHT`] are in flight.
pub(in crate::script) fn take_requests() -> Vec<Request> {
    STATE.with(|state| {
        let state = &mut *state.borrow_mut();
        while state.started.len() < MAX_IN_FLIGHT
            && let Some(request) = state.waiting.pop_front()
        {
            state.started.insert(request.id);
            state.requests.push(request);
        }
        std::mem::take(&mut state.requests)
    })
}
/// Whether requests wait to be started (they keep a loaded session alive).
pub(in crate::script) fn outstanding() -> bool {
    STATE.with(|state| {
        let state = state.borrow();
        !state.requests.is_empty() || !state.waiting.is_empty()
    })
}
pub(in crate::script) fn take_cancels() -> Vec<u32> {
    STATE.with(|state| std::mem::take(&mut state.borrow_mut().cancels))
}
/// The response of request `id` (None: a network error), for `fetchTake`.
/// A request cancelled meanwhile is dropped.
pub(in crate::script) fn deliver(id: u32, url: String, bytes: Option<Vec<u8>>) -> bool {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.started.remove(&id);
        let Some(realm) = state.live.remove(&id) else {
            return false;
        };
        state.bodies.insert(id, (realm, url, bytes));
        true
    })
}
/// Drops the requests of a discarded realm: their promises never settle.
pub(in crate::script) fn discard(realm: usize) {
    STATE.with(|state| {
        let state = &mut *state.borrow_mut();
        let live = &state.live;
        state
            .started
            .retain(|id| live.get(id).is_some_and(|owner| *owner != realm));
        state.live.retain(|_, owner| *owner != realm);
        state.requests.retain(|request| request.realm != realm);
        state.waiting.retain(|request| request.realm != realm);
        state.bodies.retain(|_, (owner, ..)| *owner != realm);
    });
}

/// Whether `a` and `b` have the same (tuple) origin. File URLs share one.
fn same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// The MIME type a local response is labelled with, from its file extension;
/// a directory URL serves its `index.html`.
fn content_type(url: &str) -> &'static str {
    let path = url::Url::parse(url)
        .map(|url| url.path().to_ascii_lowercase())
        .unwrap_or_default();
    if path.ends_with('/') {
        return "text/html";
    }
    let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension {
        "json" | "map" => "application/json",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "wasm" => "application/wasm",
        "txt" => "text/plain",
        _ => "",
    }
}

// `fetchBlocking(url)`: the text at the http(s) URL `url` (UTF-8, lossy),
// or null for a network error, waiting for it: for `importScripts`, which
// must run the script before it returns.
native!(fetch_blocking, false, realm, |ctx| {
    let text = ctx.string(0)?;
    let url = url::Url::parse(&text).map_err(|_| anyhow::anyhow!("invalid URL {text}"))?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https"),
        "unsupported URL scheme {}:",
        url.scheme()
    );
    let bytes = crate::script::blocking::fetch(url.as_str())?;
    Ok(bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
});

// `modalDialog(kind, message, default, url)`: shows an alert, confirm or
// prompt dialog in the browser and waits for the user: null when they
// cancelled it (or no browser can show it), else the prompt's value ("" for
// the others). The wait does not count against the script's time budget.
native!(modal_dialog, false, realm, |ctx| {
    let kind = match ctx.string(0)?.as_str() {
        "alert" => crate::dialog::Kind::Alert,
        "confirm" => crate::dialog::Kind::Confirm,
        "prompt" => crate::dialog::Kind::Prompt,
        other => anyhow::bail!("unknown dialog {other}"),
    };
    let dialog = crate::dialog::Dialog {
        kind,
        message: ctx.string(1)?,
        default: ctx.string(2)?,
        url: ctx.string(3)?,
    };
    let started = std::time::Instant::now();
    let answer = crate::script::blocking::fetch(&dialog.encode());
    crate::script::queue::postpone_deadline(started.elapsed());
    let answer: Option<crate::dialog::Answer> = answer
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    Ok(answer
        .filter(|answer| answer.accepted)
        .map(|answer| answer.value))
});

// `socketRequest(json)`: queues a WebSocket operation for the browser (a
// `net::SocketAccess` as JSON; websocket.js) and returns its fetch id. Its
// completion carries the browser's JSON answer, or null when it failed.
native!(socket_request, false, realm, |ctx| {
    let access: crate::net::SocketAccess = serde_json::from_str(&ctx.string(0)?)
        .map_err(|error| anyhow::anyhow!("invalid socket request: {error}"))?;
    if let crate::net::SocketAccess::Open { url, .. } = &access {
        let url = url::Url::parse(url).map_err(|_| anyhow::anyhow!("invalid URL {url}"))?;
        anyhow::ensure!(
            matches!(url.scheme(), "ws" | "wss"),
            "unsupported URL scheme {}:",
            url.scheme()
        );
    }
    let wire = access.encode();
    let realm = ctx.realm;
    Ok(STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.next = state
            .next
            .checked_add(1)
            .filter(|id| *id <= i32::MAX as u32)
            .unwrap_or(1);
        let id = state.next;
        state.live.insert(id, realm);
        state.waiting.push_back(Request {
            realm,
            id,
            url: wire.clone(),
            wire: Some(wire),
            immediate: None,
        });
        id as i32
    }))
});

// `fetchStart(url, method, headers, body, mode, credentials, redirect)`:
// queues a request for the absolute URL `url` and returns its fetch id. An
// http(s) request goes to the browser as a page request (`net::ScriptFetch`:
// the browser applies CORS and answers with a `net::FetchedResponse`), with
// the header list as JSON and the body as code units 0..=255. `data:` URLs
// answer at once and `file:` URLs only the realm's own origin (a plain
// load). Throws a TypeError for other schemes.
native!(fetch_start, false, realm, |ctx| {
    let text = ctx.string(0)?;
    let url =
        url::Url::parse(&text).map_err(|_| anyhow::anyhow!("Failed to fetch: invalid URL"))?;
    let wire = if matches!(url.scheme(), "http" | "https") {
        let headers: Vec<(String, String)> = serde_json::from_str(&ctx.string(2)?)
            .map_err(|_| anyhow::anyhow!("Failed to fetch: invalid headers"))?;
        let body: Vec<u8> = ctx
            .string(3)?
            .chars()
            .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
            .collect();
        anyhow::ensure!(
            body.len() <= crate::net::MAX_REQUEST_BODY,
            "Failed to fetch: request body too large"
        );
        Some(crate::net::HttpRequest {
            method: ctx.string(1)?,
            url: text.clone(),
            headers,
            body,
            script: Some(crate::net::ScriptFetch {
                mode: ctx.string(4)?,
                credentials: ctx.string(5)?,
                redirect: ctx.string(6)?,
                document: None,
            }),
        })
    } else {
        None
    };
    let realm = ctx.realm;
    // The origin of the realm: its document's, or an about:blank or
    // about:srcdoc document's creator's.
    let mut owner = realm;
    let origin = loop {
        let entry = ctx.agent.entry(owner)?;
        match (entry.url(), entry.parent) {
            (Some(url), Some(parent)) if super::super::host::is_local_document_url(&url) => {
                owner = parent
            }
            (url, _) => break url.and_then(|url| url::Url::parse(&url).ok()),
        }
    };
    // A child document's requests carry its own origin (the browser
    // otherwise uses the top-level page's).
    let mut wire = wire;
    if owner != 0
        && let Some(script) = wire.as_mut().and_then(|wire| wire.script.as_mut())
    {
        script.document = origin.as_ref().map(url::Url::to_string);
    }
    let immediate = match url.scheme() {
        "data" => Some(crate::subresource::decode_data_url(url.as_str())),
        "http" | "https" => None,
        "file" => {
            anyhow::ensure!(
                origin
                    .as_ref()
                    .is_some_and(|origin| same_origin(origin, &url)),
                "Failed to fetch: cross-origin requests are not supported ({url})"
            );
            None
        }
        scheme => anyhow::bail!("Failed to fetch: unsupported URL scheme {scheme}:"),
    };
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.next = state
            .next
            .checked_add(1)
            .filter(|id| *id <= i32::MAX as u32)
            .unwrap_or(1);
        let id = state.next;
        state.live.insert(id, realm);
        if wire.is_some() {
            state.envelopes.insert(id);
        }
        let mut url = url;
        url.set_fragment(None);
        let request = Request {
            realm,
            id,
            wire: wire.map(|mut wire| {
                wire.url = url.to_string();
                wire.encode()
            }),
            url: url.into(),
            immediate,
        };
        if request.immediate.is_some() {
            state.requests.push(request);
        } else {
            state.waiting.push_back(request);
        }
        Ok(id as i32)
    })
});
/// A document URL if it is http(s).
fn web_url(url: Option<String>) -> Option<url::Url> {
    let url = url::Url::parse(&url?).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}
// `documentCookies()`: the browser's cookies for the calling realm's
// document when the top-level document opened (the same origin only), as a
// `document.cookie` string. Script writes since then live in the realm's
// jar (navigation.js).
native!(document_cookies, false, realm, |ctx| {
    let Some(url) = web_url(ctx.agent.entry(ctx.realm)?.url()) else {
        return Ok(String::new());
    };
    Ok(opened_state(url.as_str(), |state| state.cookies.clone()))
});
// `cookieStore(text)`: sends a `document.cookie = text` assignment to the
// browser's cookie jar (no reply; documents without an http(s) URL keep
// their cookies to themselves).
native!(cookie_store, false, realm, |ctx| {
    let text = ctx.string(0)?;
    let realm = ctx.realm;
    let Some(url) = web_url(ctx.agent.entry(realm)?.url()) else {
        return Ok(());
    };
    let wire = crate::net::CookieAccess::Write {
        url: url.to_string(),
        cookie: text,
    }
    .encode();
    queue_write(realm, url.into(), wire);
    Ok(())
});
/// The storage area a native argument names: 'local' or 'session'.
fn area(name: &str) -> anyhow::Result<crate::storage::Area> {
    match name {
        "local" => Ok(crate::storage::Area::Local),
        "session" => Ok(crate::storage::Area::Session),
        _ => anyhow::bail!("unknown storage area {name}"),
    }
}
// `documentStorage(area)`: the items the browser kept for the calling
// realm's origin in `area` when the document opened, flat: key, value, ….
native!(document_storage, false, realm, |ctx| {
    let area = area(&ctx.string(0)?)?;
    let Some(url) = ctx.agent.entry(ctx.realm)?.url() else {
        return Ok(Strings(Vec::new()));
    };
    Ok(Strings(opened_state(&url, |state| {
        let items = match area {
            crate::storage::Area::Local => &state.storage.local,
            crate::storage::Area::Session => &state.storage.session,
        };
        items
            .iter()
            .flat_map(|(key, value)| [key.clone(), value.clone()])
            .collect()
    })))
});
// `storageWrite(area, key?, value?)`: sends a change of the calling realm's
// storage to the browser: set with a key and value, remove with a key,
// clear with neither. Origins the browser does not keep (opaque ones) stay
// in the renderer.
native!(storage_write, false, realm, |ctx| {
    let area = area(&ctx.string(0)?)?;
    let key = if ctx.argc() > 1 {
        Some(ctx.string(1)?)
    } else {
        None
    };
    let value = if ctx.argc() > 2 {
        Some(ctx.string(2)?)
    } else {
        None
    };
    let realm = ctx.realm;
    let Some(url) = ctx.agent.entry(realm)?.url() else {
        return Ok(());
    };
    if crate::storage::origin_key(&url).is_none() {
        return Ok(());
    }
    use crate::storage::StorageAccess;
    let access = match (key, value) {
        (Some(key), Some(value)) => StorageAccess::Set {
            url: url.clone(),
            area,
            key,
            value,
        },
        (Some(key), None) => StorageAccess::Remove {
            url: url.clone(),
            area,
            key,
        },
        _ => StorageAccess::Clear {
            url: url.clone(),
            area,
        },
    };
    queue_write(realm, url, access.encode());
    Ok(())
});
// `fetchCancel(id)`: an aborted request; its response is never delivered.
native!(fetch_cancel, false, realm, |ctx| {
    let id = ctx.int(0)? as u32;
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.bodies.remove(&id);
        state.started.remove(&id);
        if state.live.remove(&id).is_some() {
            state.requests.retain(|request| request.id != id);
            state.waiting.retain(|request| request.id != id);
            state.cancels.push(id);
        }
    });
    Ok(())
});
// `fetchTake(id)`: the delivered response of request `id`: null for a network
// error, else [url, type, status, statusText, redirected ('1' or ''), headers
// as JSON pairs, text] when the body is UTF-8 (the text is then exactly its
// bytes), plus the bytes as code units 0..=255 when it is not. Local and
// data: responses are type basic, status 200, with a guessed content type.
native!(fetch_take, false, realm, |ctx| {
    let id = ctx.int(0)? as u32;
    let Some((_, url, bytes, envelope)) = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let envelope = state.envelopes.remove(&id);
        let (realm, url, bytes) = state.bodies.remove(&id)?;
        Some((realm, url, bytes, envelope))
    }) else {
        return Ok(None);
    };
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let response = if envelope {
        let Some(response) = crate::net::FetchedResponse::decode(&bytes) else {
            return Ok(None);
        };
        response
    } else {
        let kind = content_type(&url);
        crate::net::FetchedResponse {
            kind: "basic".into(),
            url,
            redirected: false,
            status: 200,
            status_text: "OK".into(),
            headers: if kind.is_empty() {
                Vec::new()
            } else {
                vec![("content-type".into(), kind.into())]
            },
            body: bytes,
        }
    };
    use super::{Item, Items};
    let mut record = vec![
        Item::Str(response.url),
        Item::Str(response.kind),
        Item::Str(response.status.to_string()),
        Item::Str(response.status_text),
        Item::Str(if response.redirected { "1" } else { "" }.into()),
        Item::Str(serde_json::to_string(&response.headers)?),
    ];
    match String::from_utf8(response.body) {
        Ok(text) => record.push(Item::Str(text)),
        Err(error) => {
            let bytes = error.into_bytes();
            record.push(Item::Null);
            record.push(Item::Bytes(bytes));
        }
    }
    Ok(Some(Items(record)))
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types_and_origins() {
        assert_eq!(
            content_type("file:///a/data/manifest.json"),
            "application/json"
        );
        assert_eq!(content_type("https://x.test/a.JS?x=1"), "text/javascript");
        assert_eq!(content_type("https://x.test/dir/"), "text/html");
        assert_eq!(content_type("https://x.test/dir"), "");
        let parse = |url| url::Url::parse(url).unwrap();
        assert!(same_origin(&parse("file:///a/b"), &parse("file:///c")));
        assert!(same_origin(
            &parse("https://x.test/a"),
            &parse("https://x.test:443/b")
        ));
        assert!(!same_origin(
            &parse("https://x.test/"),
            &parse("http://x.test/")
        ));
        assert!(!same_origin(
            &parse("https://x.test/"),
            &parse("https://y.test/")
        ));
    }
}
