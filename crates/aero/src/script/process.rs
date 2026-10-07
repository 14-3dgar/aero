//! Experimental retained-document renderer protocol. Transport stays length-bounded;
//! the host supplies resource bytes and the renderer performs no resource I/O.
use super::ScriptEngine;
use crate::protocol::{self, Frame, RenderRequest};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    io::{BufRead, Write},
    time::Duration,
};

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    pub request_id: u64,
    pub command: Command,
}

#[derive(Serialize, Deserialize)]
pub enum Command {
    Open {
        html: Vec<u8>,
        budget_ms: u64,
        url: Option<String>,
        resource_loading: bool,
        #[serde(default)]
        view: Option<super::ScriptView>,
    },
    OpenConcurrent {
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
    },
    OpenProgressive {
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
    },
    SupplyCompletion(Option<super::resources::ResourceCompletion>),
    ResourceFailure(String),
    SupplyResource(protocol::Resource),
    Render(RenderRequest),
    RenderRetained(RenderRequest),
    UpdateRenderInputs(RenderRequest),
    Evaluate {
        source: String,
    },
    Advance {
        timestamp_ms: f64,
        #[serde(default)]
        viewport: Option<super::ScriptViewport>,
    },
    Click {
        target: ClickTarget,
        x: f32,
        y: f32,
    },
    Close,
}

#[derive(Serialize, Deserialize)]
pub enum ClickTarget {
    Node(crate::dom::NodeId),
    ElementId(String),
    Body,
}

#[derive(Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    pub request_id: u64,
    pub result: Result<Reply, String>,
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    ResourceNeeded {
        url: String,
    },
    ResourceStarted {
        id: u64,
        url: String,
    },
    RenderResourceStarted {
        id: u64,
        url: String,
    },
    ResourcePoll {
        wait: bool,
    },
    ResourceWait {
        timeout_ms: u64,
    },
    ResourceCancelled {
        id: u64,
    },
    SessionFailed {
        error: String,
    },
    Ready {
        errors: Vec<String>,
        revision: u64,
        #[serde(default)]
        loading: bool,
    },
    Frame(Box<Frame>),
    Rendered {
        frame: Box<Frame>,
        revision: u64,
        loading: bool,
    },
    Clicked {
        errors: Vec<String>,
        revision: u64,
        default_prevented: bool,
        href: Option<String>,
        #[serde(default)]
        loading: bool,
    },
    Closed,
}

pub(super) fn respond(output: &mut impl Write, id: u64, result: Result<Reply>) -> Result<()> {
    protocol::write_message(
        output,
        &Response {
            version: protocol::VERSION,
            request_id: id,
            result: result.map_err(|e| format!("{e:#}")),
        },
    )
}

pub fn serve(input: &mut impl BufRead, output: &mut impl Write) -> Result<()> {
    let engine = ScriptEngine::new()?;
    while !input.fill_buf()?.is_empty() {
        let request: Request = protocol::read_message(input)?;
        if request.version != protocol::VERSION {
            respond(
                output,
                request.request_id,
                Err(anyhow::anyhow!("unsupported protocol version")),
            )?;
            continue;
        }
        let (html, budget_ms, url, resource_loading, view, concurrent, progressive) =
            match request.command {
                Command::Open {
                    html,
                    budget_ms,
                    url,
                    resource_loading,
                    view,
                } => (html, budget_ms, url, resource_loading, view, false, false),
                Command::OpenConcurrent {
                    html,
                    budget_ms,
                    view,
                } => (
                    html,
                    budget_ms,
                    view.url.clone(),
                    true,
                    Some(view),
                    true,
                    false,
                ),
                Command::OpenProgressive {
                    html,
                    budget_ms,
                    view,
                } => (
                    html,
                    budget_ms,
                    view.url.clone(),
                    true,
                    Some(view),
                    true,
                    true,
                ),
                _ => {
                    respond(
                        output,
                        request.request_id,
                        Err(anyhow::anyhow!("open a document first")),
                    )?;
                    continue;
                }
            };
        let view = view.unwrap_or_else(|| super::ScriptView {
            url: url.clone(),
            ..Default::default()
        });
        if view.url != url {
            respond(
                output,
                request.request_id,
                Err(anyhow::anyhow!("open URL differs from the script view URL")),
            )?;
            continue;
        }
        let pending = Cell::new(Some(request.request_id));
        let mut close = None;
        let mut clicked = None;
        // Resources can be requested during parsing or later retained turns. The
        // current request id binds each reply; callbacks release transport/DOM
        // borrows before evaluation or loading resumes.
        let io = RefCell::new((&mut *input, &mut *output));
        let mut loader = |url: &str| {
            anyhow::ensure!(
                resource_loading,
                "external script elements are not implemented without a resource loader"
            );
            let mut io = io.borrow_mut();
            let (input, output) = &mut *io;
            let current_id = pending
                .get()
                .ok_or_else(|| anyhow::anyhow!("resource request outside a host turn"))?;
            respond(
                output,
                current_id,
                Ok(Reply::ResourceNeeded {
                    url: url.to_owned(),
                }),
            )?;
            let supplied: Request = protocol::read_message(input)?;
            anyhow::ensure!(
                supplied.version == protocol::VERSION && supplied.request_id == current_id,
                "invalid script resource response identity"
            );
            let Command::SupplyResource(resource) = supplied.command else {
                anyhow::bail!("expected script resource response");
            };
            anyhow::ensure!(resource.url == url, "script resource response URL mismatch");
            Ok(resource.bytes)
        };
        let mut driver = |document: &crate::dom::Document, errors: &[String]| {
            let mut io = io.borrow_mut();
            let (input, output) = &mut *io;
            if let Some(id) = pending.take() {
                let reply = if let Some(target) = clicked.take() {
                    let allowed = super::host::take_input_result().unwrap_or(false);
                    Reply::Clicked {
                        errors: errors.to_vec(),
                        revision: super::host::revision(),
                        default_prevented: !allowed,
                        href: if allowed {
                            link_target(document, target)
                        } else {
                            None
                        },
                        loading: super::host::is_loading(),
                    }
                } else {
                    Reply::Ready {
                        errors: errors.to_vec(),
                        revision: super::host::revision(),
                        loading: super::host::is_loading(),
                    }
                };
                respond(output, id, Ok(reply))?;
            }
            loop {
                if input.fill_buf()?.is_empty() {
                    return Ok(None);
                }
                let request: Request = protocol::read_message(input)?;
                let id = request.request_id;
                if request.version != protocol::VERSION {
                    respond(
                        output,
                        id,
                        Err(anyhow::anyhow!("unsupported protocol version")),
                    )?;
                    continue;
                }
                match request.command {
                    Command::SupplyResource(_)
                    | Command::SupplyCompletion(_)
                    | Command::ResourceFailure(_) => respond(
                        output,
                        id,
                        Err(anyhow::anyhow!("unsolicited script resource response")),
                    )?,
                    Command::Open { .. }
                    | Command::OpenConcurrent { .. }
                    | Command::OpenProgressive { .. } => respond(
                        output,
                        id,
                        Err(anyhow::anyhow!(
                            "close the current document before opening another"
                        )),
                    )?,
                    Command::Close => {
                        pending.set(Some(id));
                        close = Some(id);
                        return Ok(None);
                    }
                    Command::UpdateRenderInputs(request) => {
                        respond(
                            output,
                            id,
                            super::host::update_render_view(&request).map(|_| Reply::Ready {
                                errors: Vec::new(),
                                revision: super::host::revision(),
                                loading: super::host::is_loading(),
                            }),
                        )?;
                    }
                    command @ (Command::Render(_) | Command::RenderRetained(_)) => {
                        let retained = matches!(&command, Command::RenderRetained(_));
                        let (Command::Render(mut request) | Command::RenderRetained(mut request)) =
                            command
                        else {
                            unreachable!()
                        };
                        respond(
                            output,
                            id,
                            super::host::update_render_view(&request)
                                .and_then(|resources| {
                                    request.resources = resources;
                                    protocol::render_document_frame(document, &request)
                                })
                                .map(|f| {
                                    if retained {
                                        Reply::Rendered {
                                            frame: Box::new(f),
                                            revision: super::host::revision(),
                                            loading: super::host::is_loading(),
                                        }
                                    } else {
                                        Reply::Frame(Box::new(f))
                                    }
                                }),
                        )?;
                    }
                    Command::Click { target, x, y } => {
                        let target = match target {
                            ClickTarget::Node(node) => Some(node),
                            ClickTarget::ElementId(id) => document.get_element_by_id(&id),
                            ClickTarget::Body => document
                                .find_element("body")
                                .or_else(|| document.find_element("html")),
                        };
                        let target = target
                            .filter(|n| connected(document, *n))
                            .and_then(|n| element_target(document, n));
                        if !x.is_finite() || !y.is_finite() || target.is_none() {
                            respond(
                                output,
                                id,
                                Err(anyhow::anyhow!("invalid or stale click target")),
                            )?;
                            continue;
                        }
                        let target = target.unwrap();
                        let handle = super::host::input_handle(target)?;
                        pending.set(Some(id));
                        clicked = Some(target);
                        return Ok(Some(
                            format!(
                                "globalThis[Symbol.for('aero.input')].click({handle}, {x}, {y})"
                            )
                            .into(),
                        ));
                    }
                    Command::Advance {
                        timestamp_ms,
                        viewport,
                    } => {
                        if !timestamp_ms.is_finite() || timestamp_ms < 0. {
                            respond(output, id, Err(anyhow::anyhow!("invalid frame timestamp")))?;
                            continue;
                        }
                        if let Some(viewport) = viewport
                            && let Err(error) = super::host::update_viewport(viewport)
                        {
                            respond(output, id, Err(error))?;
                            continue;
                        }
                        pending.set(Some(id));
                        return Ok(Some(super::SessionAction::Advance(timestamp_ms)));
                    }
                    Command::Evaluate { source } => {
                        if source.len() > crate::parser::MAX_HTML_BYTES {
                            respond(
                                output,
                                id,
                                Err(anyhow::anyhow!("script exceeds input size limit")),
                            )?;
                            continue;
                        }
                        pending.set(Some(id));
                        return Ok(Some(source.into()));
                    }
                }
            }
        };
        let result = if concurrent {
            // The transport loader only exchanges owned metadata/bytes. It is
            // never installed as a JS callback and cannot retain a DOM borrow.
            let mut resources = super::transport_resources::TransportResources::new(&io, &pending);
            if progressive {
                engine.with_progressive_html_session_loader(
                    &html,
                    Duration::from_millis(budget_ms),
                    view,
                    &mut resources,
                    &mut driver,
                )
            } else {
                engine.with_html_session_loader(
                    &html,
                    Duration::from_millis(budget_ms),
                    view,
                    &mut resources,
                    &mut driver,
                )
            }
        } else {
            engine.drive_html(
                &html,
                Duration::from_millis(budget_ms),
                Some(&mut driver),
                view,
                if resource_loading {
                    Some(&mut loader)
                } else {
                    None
                },
            )
        };
        match result {
            Ok(_) => {
                if let Some(id) = close {
                    respond(output, id, Ok(Reply::Closed))?;
                }
            }
            Err(error) => {
                if let Some(id) = pending.get() {
                    if concurrent {
                        respond(
                            output,
                            id,
                            Ok(Reply::SessionFailed {
                                error: format!("{error:#}"),
                            }),
                        )?;
                    } else {
                        respond(output, id, Err(error))?;
                    }
                } else {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

fn connected(document: &crate::dom::Document, mut node: crate::dom::NodeId) -> bool {
    while let Some(current) = document.get(node) {
        if node == document.root {
            return true;
        }
        let Some(parent) = current.parent else {
            return false;
        };
        node = parent;
    }
    false
}
fn element_target(
    document: &crate::dom::Document,
    mut node: crate::dom::NodeId,
) -> Option<crate::dom::NodeId> {
    loop {
        let current = document.get(node)?;
        if matches!(current.kind, crate::dom::NodeKind::Element(_)) {
            return Some(node);
        }
        node = current.parent?;
    }
}
fn link_target(document: &crate::dom::Document, mut node: crate::dom::NodeId) -> Option<String> {
    if !connected(document, node) {
        return None;
    }
    loop {
        let current = document.get(node)?;
        if let crate::dom::NodeKind::Element(element) = &current.kind
            && &*element.name.local == "a"
            && let Some(href) = element.attr("href")
        {
            return Some(href.to_owned());
        }
        node = current.parent?;
    }
}
