use crate::{
    dom::{
        Document, NodeId, NodeKind,
        mutation::{Mutation, ObserverOptions},
    },
    style::DomElement,
};
use mozjs::rust::wrappers2::*;
use mozjs::{
    context::{JSContext, RawJSContext},
    conversions::{ConversionResult, FromJSValConvertible},
    jsapi::{CallArgs, Value},
    jsval::{StringValue, UndefinedValue},
    rooted,
    rust::{Handle, ToString},
};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    ptr::NonNull,
    rc::Rc,
};

struct Host {
    document: Rc<RefCell<Document>>,
    view: Rc<RefCell<super::view::ViewState>>,
    nodes: Vec<NodeId>,
    ids: HashMap<NodeId, u32>,
    mutation_bytes: usize,
    current_script: Option<NodeId>,
    reported_errors: Vec<String>,
    input_result: Option<bool>,
    revision: u64,
    observations: super::observation::ObservationCache,
    pending_scripts: Vec<NodeId>,
    pending_insertion: Option<Request>,
    dynamic_depth: usize,
    dynamic_bytes: usize,
    external_count: usize,
    allow_async: bool,
    loading: bool,
    task_clock: super::task_clock::TaskClock,
    external_scripts: VecDeque<super::loading::ExternalRequest>,
}

#[derive(Debug)]
struct DomError {
    name: &'static str,
    message: &'static str,
}
impl std::fmt::Display for DomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}
impl std::error::Error for DomError {}

enum MarkupChange {
    Children(NodeId),
    Element {
        parent: NodeId,
        element: NodeId,
    },
    Insert {
        parent: NodeId,
        before: Option<NodeId>,
    },
}
thread_local! { static HOST: RefCell<Option<Host>> = const { RefCell::new(None) }; }

pub(super) struct HostGuard;
impl HostGuard {
    pub fn install(
        document: Rc<RefCell<Document>>,
        view: Rc<RefCell<super::view::ViewState>>,
        allow_async: bool,
    ) -> anyhow::Result<Self> {
        HOST.with(|host| {
            let mut host = host.borrow_mut();
            anyhow::ensure!(host.is_none(), "nested script documents are not supported");
            *host = Some(Host {
                document,
                view,
                nodes: Vec::new(),
                ids: HashMap::new(),
                mutation_bytes: 0,
                current_script: None,
                reported_errors: Vec::new(),
                input_result: None,
                revision: 0,
                observations: Default::default(),
                pending_scripts: Vec::new(),
                pending_insertion: None,
                dynamic_depth: 0,
                dynamic_bytes: 0,
                external_count: 0,
                allow_async,
                loading: true,
                task_clock: super::task_clock::TaskClock::new(allow_async),
                external_scripts: VecDeque::new(),
            });
            Ok(Self)
        })
    }
}
impl Drop for HostGuard {
    fn drop(&mut self) {
        HOST.with(|h| {
            if let Some(host) = h.borrow_mut().take() {
                // Registrations/records belong to this realm, not to the DOM
                // snapshot returned after its callbacks and wrappers are gone.
                host.document.borrow_mut().observers = Default::default();
                host.document.borrow_mut().take_signal_slots();
            }
        });
    }
}
pub(super) fn reserve_external() -> anyhow::Result<()> {
    HOST.with(|slot| {
        let mut slot = slot.borrow_mut();
        let host = slot.as_mut().expect("active script host");
        anyhow::ensure!(
            host.external_count < super::loading::MAX_SCRIPT_RESOURCES,
            "external script count exceeds limit"
        );
        host.external_count += 1;
        Ok(())
    })
}
pub(super) fn take_external() -> Option<super::loading::ExternalRequest> {
    HOST.with(|slot| slot.borrow_mut().as_mut()?.external_scripts.pop_front())
}

pub(super) fn set_current_script(node: Option<NodeId>) {
    HOST.with(|host| {
        if let Some(host) = host.borrow_mut().as_mut() {
            host.current_script = node.filter(|node| {
                let document = host.document.borrow();
                document
                    .tree_root(*node)
                    .is_some_and(|root| document.shadow_data(root).is_none())
            });
        }
    });
}

pub(super) fn take_reported_errors() -> Vec<String> {
    HOST.with(|host| {
        host.borrow_mut()
            .as_mut()
            .map(|h| std::mem::take(&mut h.reported_errors))
            .unwrap_or_default()
    })
}

pub(super) fn update_render_view(
    request: &crate::protocol::RenderRequest,
) -> anyhow::Result<Vec<crate::protocol::Resource>> {
    // Reject malformed frame metadata before changing any retained script state.
    crate::protocol::validate_request(request)?;
    HOST.with(|host| {
        let host = host.borrow();
        let host = host
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no active document"))?;
        let mut view = host.view.borrow_mut();
        view.render_inputs(request)?;
        Ok(view.inputs.resources.clone())
    })
}

pub(super) fn update_viewport(viewport: super::ScriptViewport) -> anyhow::Result<()> {
    HOST.with(|host| {
        let host = host.borrow();
        let host = host
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no active document"))?;
        host.view.borrow_mut().viewport(viewport)
    })
}

pub(super) fn mark_parser_progress() {
    HOST.with(|host| {
        if let Some(host) = host.borrow_mut().as_mut() {
            host.revision = host.revision.saturating_add(1);
        }
    });
}

pub(super) fn revision() -> u64 {
    HOST.with(|host| {
        host.borrow().as_ref().map_or(0, |h| {
            // Approved CSS/viewport inputs can change pixels without a DOM mutation.
            h.revision.saturating_add(h.view.borrow().generation)
        })
    })
}

pub(super) fn input_handle(node: NodeId) -> anyhow::Result<u32> {
    HOST.with(|host| {
        let mut host = host.borrow_mut();
        let host = host
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no active document"))?;
        anyhow::ensure!(
            host.document.borrow().get(node).is_some(),
            "stale input target"
        );
        host.input_result = None;
        Ok(host.id(node))
    })
}
pub(super) fn take_input_result() -> Option<bool> {
    HOST.with(|host| {
        host.borrow_mut()
            .as_mut()
            .and_then(|h| h.input_result.take())
    })
}

#[derive(Deserialize)]
struct Request {
    op: String,
    #[serde(default)]
    id: u32,
    #[serde(default)]
    args: Vec<Json>,
}
impl Request {
    fn text(&self, i: usize) -> anyhow::Result<&str> {
        self.args
            .get(i)
            .and_then(Json::as_str)
            .ok_or_else(|| anyhow::anyhow!("expected string argument"))
    }
    fn number(&self, i: usize) -> anyhow::Result<u32> {
        self.args
            .get(i)
            .and_then(Json::as_u64)
            .and_then(|i| u32::try_from(i).ok())
            .ok_or_else(|| anyhow::anyhow!("expected node argument"))
    }
}

impl Host {
    fn id(&mut self, node: NodeId) -> u32 {
        if let Some(id) = self.ids.get(&node) {
            return *id;
        }
        let id = self.nodes.len() as u32 + 1;
        self.nodes.push(node);
        self.ids.insert(node, id);
        id
    }
    fn optional(&mut self, node: Option<NodeId>) -> Json {
        node.map_or(Json::Null, |n| json!(self.id(n)))
    }
    fn node(&self, id: u32) -> anyhow::Result<NodeId> {
        id.checked_sub(1)
            .and_then(|i| self.nodes.get(i as usize))
            .copied()
            .ok_or_else(|| anyhow::anyhow!("invalid node handle"))
    }
    fn mutation_record(&mut self, record: Mutation) -> Json {
        json!({"type": record.kind, "target": self.id(record.target),
            "attributeName": record.attribute_name, "attributeNamespace": record.attribute_namespace,
            "oldValue": record.old_value,
            "addedNodes": record.added.into_iter().map(|n| self.id(n)).collect::<Vec<_>>(),
            "removedNodes": record.removed.into_iter().map(|n| self.id(n)).collect::<Vec<_>>(),
            "previousSibling": self.optional(record.previous), "nextSibling": self.optional(record.next)})
    }
    fn report_error(&mut self, message: &str) {
        if self.reported_errors.len() < 100 {
            self.reported_errors
                .push(message.chars().take(4096).collect());
        }
    }
    fn call(&mut self, request: Request) -> anyhow::Result<Json> {
        let shared = Rc::clone(&self.document);
        let mut document = shared
            .try_borrow_mut()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        anyhow::ensure!(
            document.len() <= crate::parser::MAX_NODES,
            "DOM node budget exceeded"
        );
        if matches!(
            request.op.as_str(),
            "createElement" | "createText" | "createComment" | "createFragment"
        ) {
            anyhow::ensure!(
                document.len() < crate::parser::MAX_NODES,
                "DOM node budget exceeded"
            );
        }
        if matches!(
            request.op.as_str(),
            "createElement" | "createText" | "createComment" | "setText" | "setAttribute"
        ) {
            let bytes: usize = request
                .args
                .iter()
                .filter_map(Json::as_str)
                .map(str::len)
                .sum();
            anyhow::ensure!(
                bytes <= (16 * 1024 * 1024usize).saturating_sub(self.mutation_bytes),
                "DOM mutation byte budget exceeded"
            );
            // Conservative cumulative budget: detached nodes are retained by this
            // arena, and repeated replacements must not grow it without bound.
            self.mutation_bytes += bytes;
        }
        if matches!(
            request.op.as_str(),
            "setText"
                | "setAttribute"
                | "removeAttribute"
                | "insert"
                | "replace"
                | "remove"
                | "attachShadow"
                | "assignSlot"
        ) {
            // Conservative invalidation: failed/no-op mutations may dirty a frame,
            // but a successful visible mutation must never be missed.
            self.revision = self.revision.saturating_add(1);
        }
        match request.op.as_str() {
            "viewport" => {
                let view = self.view.borrow();
                return Ok(
                    json!({"width":view.inputs.width, "height":view.inputs.height, "scrollY":view.inputs.scroll_y}),
                );
            }
            "observerCheckpoint" => return Ok(Json::Null),
            "cssProperties" => return Ok(json!(super::cssom::properties())),
            "observerBatch" => {
                return Ok(
                    json!({"observers":document.observers.take_batch(),"slots":document.take_signal_slots().into_iter().map(|slot|self.id(slot)).collect::<Vec<_>>()}),
                );
            }
            "observerRecords" | "observerNotify" => {
                let observer = request.number(0)?;
                let records = if request.op == "observerNotify" {
                    document.observers.notify(observer)
                } else {
                    document.observers.take_records(observer)
                };
                return Ok(json!(
                    records
                        .into_iter()
                        .map(|r| self.mutation_record(r))
                        .collect::<Vec<_>>()
                ));
            }
            "observerDisconnect" => {
                document.observers.disconnect(request.number(0)?);
                return Ok(Json::Null);
            }
            "inputResult" => {
                self.input_result = Some(
                    request
                        .args
                        .first()
                        .and_then(Json::as_bool)
                        .ok_or_else(|| anyhow::anyhow!("expected dispatch result"))?,
                );
                return Ok(Json::Null);
            }

            "reportError" => {
                self.report_error(request.text(0)?);
                return Ok(Json::Null);
            }
            "taskClock" => return Ok(json!(self.task_clock.now())),
            "taskState" => {
                let clock = request
                    .args
                    .first()
                    .and_then(Json::as_f64)
                    .ok_or_else(|| anyhow::anyhow!("expected task clock"))?;
                let next = match request.args.get(1) {
                    Some(Json::Null) => None,
                    Some(value) => Some(
                        value
                            .as_f64()
                            .ok_or_else(|| anyhow::anyhow!("expected timer deadline"))?,
                    ),
                    None => anyhow::bail!("expected timer deadline"),
                };
                self.task_clock.update(clock, next)?;
                return Ok(Json::Null);
            }
            "document" => return Ok(json!(self.id(document.root))),
            "currentScript" => {
                return Ok(self.optional(self.current_script));
            }
            "createElement" => {
                let node = document
                    .create_html_element(request.text(0)?)
                    .map_err(anyhow::Error::msg)?;
                return Ok(json!(self.id(node)));
            }
            "createText" => {
                let node = document.create(NodeKind::Text(request.text(0)?.to_owned()));
                return Ok(json!(self.id(node)));
            }
            "createComment" => {
                let node = document.create(NodeKind::Comment(request.text(0)?.to_owned()));
                return Ok(json!(self.id(node)));
            }
            "createFragment" => {
                let node = document.create(NodeKind::Fragment);
                return Ok(json!(self.id(node)));
            }
            "getElementById" => {
                let node = document.get_element_by_id(request.text(0)?);
                return Ok(self.optional(node));
            }
            _ => {}
        }
        let node = self.node(request.id)?;
        match request.op.as_str() {
            "linkHref" => {
                let NodeKind::Element(element) = &document.node(node).kind else {
                    anyhow::bail!("not an HTML link element");
                };
                anyhow::ensure!(
                    element.name.ns == html5ever::ns!(html) && &*element.name.local == "link",
                    "not an HTML link element"
                );
                let Some(href) = element.attr("href") else {
                    return Ok(json!(""));
                };
                return Ok(json!(
                    super::loading::document_base(
                        &document,
                        self.view.borrow().inputs.url.as_deref()
                    )
                    .resolve(href, None)
                    .map_or_else(|| href.to_owned(), |url| url.to_string())
                ));
            }
            "styleDisabled" => {
                let associated = document.is_connected(node);
                let NodeKind::Element(element) = &mut document.get_mut(node).unwrap().kind else {
                    anyhow::bail!("not an HTML style element");
                };
                anyhow::ensure!(
                    element.name.ns == html5ever::ns!(html) && &*element.name.local == "style",
                    "not an HTML style element"
                );
                let associated = associated
                    && element.attr("type").is_none_or(|value| {
                        value.trim().is_empty() || value.eq_ignore_ascii_case("text/css")
                    });
                if let Some(value) = request.args.first() {
                    let value = value
                        .as_bool()
                        .ok_or_else(|| anyhow::anyhow!("expected disabled boolean"))?;
                    if associated && element.stylesheet_disabled != value {
                        element.stylesheet_disabled = value;
                        self.revision = self.revision.saturating_add(1);
                    }
                }
                let disabled = associated && element.stylesheet_disabled;
                document.track_disabled_style(node, disabled);
                Ok(json!(disabled))
            }
            "scriptText" | "scriptSrc" | "scriptAsync" => {
                anyhow::ensure!(
                    super::loading::is_script(&document, node),
                    "not an HTML script element"
                );
                if request.op == "scriptText" {
                    return Ok(json!(super::loading::child_text(&document, node)));
                }
                if request.op == "scriptSrc" {
                    let NodeKind::Element(element) = &document.node(node).kind else {
                        unreachable!()
                    };
                    let Some(src) = element.attr("src") else {
                        return Ok(json!(""));
                    };
                    let view = self.view.borrow();
                    return Ok(json!(
                        super::loading::document_base(&document, view.inputs.url.as_deref())
                            .resolve(src, None)
                            .map_or_else(|| src.to_owned(), |url| url.to_string())
                    ));
                }
                if request.args.is_empty() {
                    let NodeKind::Element(element) = &document.node(node).kind else {
                        unreachable!()
                    };
                    return Ok(json!(
                        element.script.force_async || element.attr("async").is_some()
                    ));
                }
                let value = request.args[0]
                    .as_bool()
                    .ok_or_else(|| anyhow::anyhow!("expected boolean async flag"))?;
                let NodeKind::Element(element) = &mut document.get_mut(node).unwrap().kind else {
                    unreachable!()
                };
                element.script.force_async = false;
                if value {
                    document.set_attribute(node, "async", "")
                } else {
                    document.remove_attribute(node, "async")
                }
                .map_err(anyhow::Error::msg)?;
                self.revision = self.revision.saturating_add(1);
                Ok(Json::Null)
            }
            "eventPath" => {
                let composed = request
                    .args
                    .first()
                    .and_then(Json::as_bool)
                    .ok_or_else(|| anyhow::anyhow!("expected composed flag"))?;
                let path = document.event_path(node, composed, request.text(1)?);
                Ok(
                    json!({"clearTarget":path.clear_target,"entries":path.entries.into_iter().map(|entry|json!({"invocation":self.optional(entry.invocation),"target":self.id(entry.target),"atTarget":entry.at_target,"rootClosed":entry.root_closed,"slotClosed":entry.slot_closed})).collect::<Vec<_>>()}),
                )
            }
            "attachShadow" => {
                let options: crate::dom::shadow::ShadowOptions = serde_json::from_value(
                    request
                        .args
                        .first()
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("expected shadow options"))?,
                )?;
                anyhow::ensure!(
                    document.shadow_root(node).is_some()
                        || document.len() < crate::parser::MAX_NODES,
                    "DOM node budget exceeded"
                );
                let root = document
                    .attach_shadow(node, options)
                    .map_err(|message| DomError {
                        name: "NotSupportedError",
                        message,
                    })?;
                Ok(json!(self.id(root)))
            }
            "shadowRoot" => {
                use crate::dom::shadow::ShadowMode;
                anyhow::ensure!(
                    matches!(document.node(node).kind, NodeKind::Element(_)),
                    "not an element"
                );
                Ok(self.optional(document.shadow_root(node).filter(|root| {
                    document.shadow_data(*root).unwrap().options.mode == ShadowMode::Open
                })))
            }
            "shadowInfo" => {
                let data = document
                    .shadow_data(node)
                    .ok_or_else(|| anyhow::anyhow!("not a shadow root"))?;
                Ok(
                    json!({"host":self.id(data.host),"mode":data.options.mode.as_str(),"slotAssignment":data.options.slot_assignment.as_str(),"delegatesFocus":data.options.delegates_focus,"clonable":data.options.clonable,"serializable":data.options.serializable}),
                )
            }
            "treeRoot" => {
                let composed = request
                    .args
                    .first()
                    .and_then(Json::as_bool)
                    .ok_or_else(|| anyhow::anyhow!("expected composed flag"))?;
                Ok(self.optional(if composed {
                    document.shadow_including_root(node)
                } else {
                    document.tree_root(node)
                }))
            }
            "isConnected" => Ok(json!(document.is_connected(node))),
            "assignedSlot" => {
                use crate::dom::shadow::ShadowMode;
                anyhow::ensure!(
                    matches!(
                        document.node(node).kind,
                        NodeKind::Element(_) | NodeKind::Text(_)
                    ),
                    "not a slottable"
                );
                Ok(self.optional(document.assigned_slot(node).filter(|slot| {
                    document
                        .tree_root(*slot)
                        .and_then(|root| document.shadow_data(root))
                        .is_some_and(|data| data.options.mode == ShadowMode::Open)
                })))
            }
            "assignedNodes" | "assignSlot" => {
                anyhow::ensure!(document.is_slot(node), "not a slot");
                if request.op == "assignSlot" {
                    let handles: Vec<_> = request
                        .args
                        .first()
                        .and_then(Json::as_array)
                        .ok_or_else(|| anyhow::anyhow!("expected slottables"))?
                        .iter()
                        .map(|value| {
                            self.node(
                                value
                                    .as_u64()
                                    .and_then(|n| u32::try_from(n).ok())
                                    .ok_or_else(|| anyhow::anyhow!("invalid slottable handle"))?,
                            )
                        })
                        .collect::<anyhow::Result<_>>()?;
                    document
                        .assign_slot(node, &handles)
                        .map_err(anyhow::Error::msg)?;
                    Ok(Json::Null)
                } else {
                    let flatten = request
                        .args
                        .first()
                        .and_then(Json::as_bool)
                        .ok_or_else(|| anyhow::anyhow!("expected flatten flag"))?;
                    Ok(json!(
                        document
                            .assigned_nodes(node, flatten)
                            .into_iter()
                            .map(|node| self.id(node))
                            .collect::<Vec<_>>()
                    ))
                }
            }
            "rootId" => {
                anyhow::ensure!(
                    matches!(
                        document.node(node).kind,
                        NodeKind::Document | NodeKind::Fragment
                    ),
                    "not a document or fragment"
                );
                let value = request.text(0)?;
                let mut pending: Vec<_> = document.children(node).collect();
                pending.reverse();
                let mut found = None;
                while let Some(node) = pending.pop() {
                    if matches!(&document.node(node).kind,NodeKind::Element(e) if e.attr("id")==Some(value))
                    {
                        found = Some(node);
                        break;
                    }
                    let mut child = document.node(node).last_child;
                    while let Some(node) = child {
                        pending.push(node);
                        child = document.node(node).previous_sibling;
                    }
                }
                Ok(self.optional(found))
            }
            "clientRects" | "computedNames" | "computedResolved" => {
                anyhow::ensure!(
                    matches!(document.node(node).kind, NodeKind::Element(_)),
                    "not an element"
                );
                let view = self.view.borrow();
                let snapshot = self.observations.get(&document, &view, self.revision)?;
                if request.op == "computedNames" {
                    Ok(json!(snapshot.names(node, request.text(0)?)))
                } else if request.op == "computedResolved" {
                    Ok(json!(snapshot.resolved(
                        node,
                        request.text(0)?,
                        request.text(1)?
                    )))
                } else {
                    Ok(json!(
                        snapshot
                            .rects(node, view.inputs.scroll_y, view.inputs.height as f32)
                            .into_iter()
                            .map(super::observation::rect_json)
                            .collect::<Vec<_>>()
                    ))
                }
            }
            "innerHTML" | "outerHTML" | "adjacentHTML" => {
                if request.args.is_empty() && request.op != "adjacentHTML" {
                    return Ok(json!(if request.op == "innerHTML" {
                        super::markup::inner(&document, node)?
                    } else {
                        super::markup::outer(&document, node)?
                    }));
                }
                let children = match &document.node(node).kind {
                    NodeKind::Element(element) => element.template.unwrap_or(node),
                    _ if request.op == "innerHTML" && document.shadow_data(node).is_some() => node,
                    _ => anyhow::bail!("not an element or shadow root"),
                };
                let (change, context, text, body_context) = match request.op.as_str() {
                    "innerHTML" => (
                        MarkupChange::Children(children),
                        node,
                        request.text(0)?,
                        false,
                    ),
                    "outerHTML" => {
                        let Some(parent) = document.node(node).parent else {
                            return Ok(Json::Null);
                        };
                        anyhow::ensure!(
                            !matches!(document.node(parent).kind, NodeKind::Document),
                            "cannot replace the document element"
                        );
                        (
                            MarkupChange::Element {
                                parent,
                                element: node,
                            },
                            parent,
                            request.text(0)?,
                            false,
                        )
                    }
                    _ => {
                        let position = request.text(0)?.to_ascii_lowercase();
                        let (parent, before) = match position.as_str() {
                            "beforebegin" | "afterend" => {
                                let parent = document.node(node).parent.ok_or_else(|| {
                                    anyhow::anyhow!("adjacent insertion requires a parent")
                                })?;
                                anyhow::ensure!(
                                    !matches!(document.node(parent).kind, NodeKind::Document),
                                    "adjacent insertion cannot use a document parent"
                                );
                                (
                                    parent,
                                    if position == "beforebegin" {
                                        Some(node)
                                    } else {
                                        document.node(node).next_sibling
                                    },
                                )
                            }
                            "afterbegin" => (node, document.node(node).first_child),
                            "beforeend" => (node, None),
                            _ => anyhow::bail!("invalid adjacent HTML position"),
                        };
                        let body_context = matches!(&document.node(parent).kind, NodeKind::Element(e) if e.name.ns == html5ever::ns!(html) && &*e.name.local == "html");
                        (
                            MarkupChange::Insert { parent, before },
                            parent,
                            request.text(1)?,
                            body_context,
                        )
                    }
                };
                let remaining = (16 * 1024 * 1024usize).saturating_sub(self.mutation_bytes);
                anyhow::ensure!(text.len() <= remaining, "DOM mutation byte budget exceeded");
                let (parsed, fragment) = if body_context {
                    crate::parser::parse_fragment_context(&document, context, text, true)?
                } else {
                    crate::parser::parse_fragment(&document, context, text)?
                };
                let (fragment, bytes) = if parsed.node(fragment).first_child.is_none() {
                    (None, 0)
                } else {
                    let (fragment, bytes) = super::tree::import_fragment(
                        &mut document,
                        &parsed,
                        fragment,
                        remaining - text.len(),
                    )?;
                    (Some(fragment), bytes)
                };
                self.mutation_bytes += bytes + text.len();
                if matches!(change, MarkupChange::Insert { .. }) && fragment.is_none() {
                    return Ok(Json::Null);
                }
                self.revision = self.revision.saturating_add(1);
                let changed_parent = match &change {
                    MarkupChange::Children(parent)
                    | MarkupChange::Element { parent, .. }
                    | MarkupChange::Insert { parent, .. } => *parent,
                };
                match change {
                    MarkupChange::Children(target) => {
                        document.replace_children_with_fragment(target, fragment)
                    }
                    MarkupChange::Element { parent, element } => match fragment {
                        Some(fragment) => document.replace_node(parent, fragment, element),
                        None => document.detach(element),
                    },
                    MarkupChange::Insert { parent, before } => document
                        .insert_node(parent, fragment.expect("nonempty insertion"), before)
                        .map(|_| ()),
                }
                .map_err(anyhow::Error::msg)?;
                self.pending_scripts.push(changed_parent);
                Ok(Json::Null)
            }
            "cssGet" | "cssSet" | "cssRemove" | "cssText" | "cssNames" | "cssPriority" => {
                let NodeKind::Element(element) = &document.node(node).kind else {
                    anyhow::bail!("not an element");
                };
                let block = element.inline_style.clone().map_or_else(
                    || super::cssom::DeclarationBlock::parse(element.attr("style").unwrap_or("")),
                    Ok,
                )?;
                let mut next = block.clone();
                let mut force_update = false;
                let result = match request.op.as_str() {
                    "cssGet" => json!(block.value(request.text(0)?)),
                    "cssPriority" => json!(block.priority(request.text(0)?)),
                    "cssNames" => json!(block.names),
                    "cssRemove" => json!(next.remove(request.text(0)?)),
                    "cssSet" => {
                        next.set(request.text(0)?, request.text(1)?, request.text(2)?)?;
                        Json::Null
                    }
                    "cssText" if request.args.is_empty() => json!(block.serialize()),
                    "cssText" => {
                        next = super::cssom::DeclarationBlock::parse(request.text(0)?)?;
                        force_update = true;
                        Json::Null
                    }
                    _ => unreachable!(),
                };
                if force_update || next != block {
                    let css = next.serialize();
                    // Pending shorthand values can be retained in the native
                    // block while disappearing from attribute serialization.
                    let bytes = css.len()
                        + request
                            .args
                            .iter()
                            .filter_map(Json::as_str)
                            .map(str::len)
                            .sum::<usize>();
                    anyhow::ensure!(
                        bytes <= (16 * 1024 * 1024usize).saturating_sub(self.mutation_bytes),
                        "DOM mutation byte budget exceeded"
                    );
                    self.mutation_bytes += bytes;
                    document
                        .set_attribute(node, "style", &css)
                        .map_err(anyhow::Error::msg)?;
                    self.revision = self.revision.saturating_add(1);
                    let NodeKind::Element(element) =
                        &mut document.get_mut(node).expect("owned element").kind
                    else {
                        unreachable!();
                    };
                    element.inline_style = Some(next);
                } else {
                    // Cache parser output on first access. It must remain native
                    // after attribute serialization loses pending substitutions.
                    let NodeKind::Element(element) =
                        &mut document.get_mut(node).expect("owned element").kind
                    else {
                        unreachable!();
                    };
                    if element.inline_style.is_none() {
                        element.inline_style = Some(block);
                    }
                }
                Ok(result)
            }
            "observe" => {
                let options: ObserverOptions = serde_json::from_value(
                    request
                        .args
                        .get(1)
                        .ok_or_else(|| anyhow::anyhow!("expected observer options"))?
                        .clone(),
                )?;
                document
                    .observers
                    .observe(request.number(0)?, node, options)
                    .map_err(anyhow::Error::msg)?;
                Ok(Json::Null)
            }
            "ownerDocument" => Ok(if node == document.root {
                Json::Null
            } else {
                json!(self.id(document.root))
            }),
            "templateContent" => {
                let NodeKind::Element(e) = &document.node(node).kind else {
                    anyhow::bail!("not a template");
                };
                Ok(self.optional(e.template))
            }
            "clone" => {
                if document.shadow_data(node).is_some() {
                    anyhow::bail!(DomError {
                        name: "NotSupportedError",
                        message: "cannot clone a shadow root"
                    });
                }
                let deep = request
                    .args
                    .first()
                    .and_then(Json::as_bool)
                    .ok_or_else(|| anyhow::anyhow!("expected clone depth"))?;
                let (cloned, bytes) = super::tree::clone_node(
                    &mut document,
                    node,
                    deep,
                    (16 * 1024 * 1024usize).saturating_sub(self.mutation_bytes),
                )?;
                self.mutation_bytes += bytes;
                Ok(json!(self.id(cloned)))
            }
            "describe" => {
                let n = document.node(node);
                let (kind, name) = match &n.kind {
                    NodeKind::Document => (9, "#document".to_owned()),
                    NodeKind::Fragment => (11, "#document-fragment".to_owned()),
                    NodeKind::Element(e) => (
                        1,
                        if e.name.ns == html5ever::ns!(html) {
                            e.name.local.to_ascii_uppercase().to_string()
                        } else {
                            e.name.prefix.as_ref().map_or_else(
                                || e.name.local.to_string(),
                                |prefix| format!("{prefix}:{}", e.name.local),
                            )
                        },
                    ),
                    NodeKind::Text(_) => (3, "#text".to_owned()),
                    NodeKind::Comment(_) => (8, "#comment".to_owned()),
                    NodeKind::Doctype { name, .. } => (10, name.clone()),
                    NodeKind::ProcessingInstruction { target, .. } => (7, target.clone()),
                };
                let (namespace, local, prefix, template) = match &n.kind {
                    NodeKind::Element(e) => (
                        Some(e.name.ns.to_string()),
                        Some(e.name.local.to_string()),
                        e.name.prefix.as_ref().map(ToString::to_string),
                        e.template.is_some(),
                    ),
                    _ => (None, None, None, false),
                };
                Ok(
                    json!({"type": kind, "name": name, "namespace": namespace, "local": local, "prefix": prefix, "template": template, "shadow":document.shadow_data(node).is_some(),"slot":document.is_slot(node),"script":super::loading::is_script(&document,node)}),
                )
            }
            "parent" => Ok(self.optional(document.node(node).parent)),
            "navigation" => {
                let n = document.node(node);
                let candidate = match request.text(0)? {
                    "first" => n.first_child,
                    "last" => n.last_child,
                    "next" => n.next_sibling,
                    "previous" => n.previous_sibling,
                    _ => anyhow::bail!("unknown navigation direction"),
                };
                Ok(self.optional(candidate))
            }
            "collection" | "collectionNames" => {
                let members = super::collections::members(
                    &document,
                    node,
                    request.text(0)?,
                    request.text(1)?,
                )?;
                if request.op == "collectionNames" {
                    Ok(json!(
                        super::collections::names(&document, &members)
                            .into_iter()
                            .map(|(name, node)| (name, self.id(node)))
                            .collect::<Vec<_>>()
                    ))
                } else {
                    Ok(json!(
                        members
                            .into_iter()
                            .map(|node| self.id(node))
                            .collect::<Vec<_>>()
                    ))
                }
            }
            "children" => {
                let children: Vec<_> = document.children(node).collect();
                Ok(json!(
                    children.into_iter().map(|c| self.id(c)).collect::<Vec<_>>()
                ))
            }
            "text" => match &document.node(node).kind {
                NodeKind::Document | NodeKind::Doctype { .. } => Ok(Json::Null),
                NodeKind::Comment(t) | NodeKind::Text(t) => Ok(json!(t)),
                NodeKind::ProcessingInstruction { data, .. } => Ok(json!(data)),
                _ => Ok(json!(document.text_content(node))),
            },
            "setText" => {
                if !request.text(0)?.is_empty()
                    && matches!(
                        document.node(node).kind,
                        NodeKind::Element(_) | NodeKind::Fragment
                    )
                {
                    anyhow::ensure!(
                        document.len() < crate::parser::MAX_NODES,
                        "DOM node budget exceeded"
                    );
                }
                document
                    .set_text_content(node, request.text(0)?)
                    .map_err(anyhow::Error::msg)?;
                self.pending_scripts.push(node);
                if matches!(
                    document.node(node).kind,
                    NodeKind::Text(_) | NodeKind::Comment(_)
                ) && let Some(parent) = document.node(node).parent
                {
                    self.pending_scripts.push(parent);
                }
                Ok(Json::Null)
            }
            "getAttribute" => {
                let NodeKind::Element(e) = &document.node(node).kind else {
                    anyhow::bail!("not an element")
                };
                let name = request.text(0)?;
                let normalized = if e.name.ns == html5ever::ns!(html) {
                    name.to_ascii_lowercase()
                } else {
                    name.to_owned()
                };
                Ok(json!(e.attr(&normalized)))
            }
            "setAttribute" => {
                document
                    .set_attribute(node, request.text(0)?, request.text(1)?)
                    .map_err(anyhow::Error::msg)?;
                if request.text(0)?.eq_ignore_ascii_case("src") {
                    self.pending_scripts.push(node);
                }
                Ok(Json::Null)
            }
            "removeAttribute" => {
                document
                    .remove_attribute(node, request.text(0)?)
                    .map_err(anyhow::Error::msg)?;
                Ok(Json::Null)
            }
            "insert" | "replace" => {
                anyhow::ensure!(
                    matches!(
                        document.node(node).kind,
                        NodeKind::Element(_) | NodeKind::Fragment
                    ),
                    "experimental insertion requires an element or fragment parent"
                );
                let child = self.node(request.number(0)?)?;
                anyhow::ensure!(
                    !matches!(
                        document.node(child).kind,
                        NodeKind::Document | NodeKind::Doctype { .. }
                    ),
                    "invalid child type"
                );
                let before = if request.args.get(1).is_none_or(Json::is_null) {
                    None
                } else {
                    Some(self.node(request.number(1)?)?)
                };
                // Validate the reference and the entire ancestry before any fragment
                // children are moved, so a rejected operation stays atomic.
                if let Some(before) = before {
                    anyhow::ensure!(
                        document.node(before).parent == Some(node),
                        "reference is not a child"
                    );
                }
                let replaced = if request.op == "replace" {
                    Some(before.ok_or_else(|| anyhow::anyhow!("replacement requires a child"))?)
                } else {
                    None
                };
                let mut ancestor = Some(node);
                while let Some(id) = ancestor {
                    if id == child {
                        anyhow::bail!(DomError {
                            name: "HierarchyRequestError",
                            message: "insertion would create a cycle"
                        });
                    }
                    ancestor = document.shadow_including_parent(id);
                }
                // Removing a child can synchronously prepare its old parent script.
                // Resume insertion only after that script ran, with no native borrow.
                if !matches!(document.node(child).kind, NodeKind::Fragment)
                    && before != Some(child)
                    && let Some(parent) = document.node(child).parent
                    && super::loading::is_script(&document, parent)
                    && document.is_connected(parent)
                    && matches!(&document.node(parent).kind,NodeKind::Element(element) if !element.script.started && !element.script.parser_inserted)
                {
                    document.detach(child).map_err(anyhow::Error::msg)?;
                    self.pending_scripts.push(parent);
                    self.pending_insertion = Some(request);
                    return Ok(Json::Null);
                }
                let roots = if matches!(document.node(child).kind, NodeKind::Fragment) {
                    document.children(child).collect::<Vec<_>>()
                } else {
                    vec![child]
                };
                let inserted = super::loading::inserted_scripts(&document, &roots);
                let old_parents = roots
                    .iter()
                    .filter_map(|child| document.node(*child).parent)
                    .collect::<Vec<_>>();
                if let Some(old) = replaced {
                    document
                        .replace_node(node, child, old)
                        .map_err(anyhow::Error::msg)?;
                    self.pending_scripts.extend(old_parents);
                    self.pending_scripts.push(node);
                    self.pending_scripts.extend(inserted);
                    Ok(json!(self.id(old)))
                } else {
                    document
                        .insert_node(node, child, before)
                        .map_err(anyhow::Error::msg)?;
                    self.pending_scripts.extend(old_parents);
                    self.pending_scripts.push(node);
                    self.pending_scripts.extend(inserted);
                    Ok(json!(self.id(child)))
                }
            }
            "remove" => {
                let child = self.node(request.number(0)?)?;
                anyhow::ensure!(
                    document.node(child).parent == Some(node),
                    "node is not a child"
                );
                document.detach(child).map_err(anyhow::Error::msg)?;
                self.pending_scripts.push(node);
                Ok(json!(self.id(child)))
            }
            "query" => {
                use aero_style::selector::{MatchContext, parse_selector_list_str};
                let selectors = parse_selector_list_str(request.text(0)?)
                    .ok_or_else(|| anyhow::anyhow!("unsupported or invalid selector"))?;
                let context = MatchContext {
                    quirks: matches!(document.quirks, html5ever::interface::QuirksMode::Quirks),
                };
                let mut pending: Vec<_> = document.children(node).collect();
                pending.reverse();
                let mut matches = Vec::new();
                while let Some(id) = pending.pop() {
                    if let Some(element) = DomElement::new(&document, id)
                        && selectors.iter().any(|s| s.matches(element, &context))
                    {
                        matches.push(id);
                    }
                    let mut child = document.node(id).last_child;
                    while let Some(id) = child {
                        pending.push(id);
                        child = document.node(id).previous_sibling;
                    }
                }
                Ok(json!(
                    matches.into_iter().map(|n| self.id(n)).collect::<Vec<_>>()
                ))
            }
            "matches" | "closest" => {
                use aero_style::selector::{MatchContext, parse_selector_list_str};
                let selectors = parse_selector_list_str(request.text(0)?)
                    .ok_or_else(|| anyhow::anyhow!("unsupported or invalid selector"))?;
                let context = MatchContext {
                    quirks: matches!(document.quirks, html5ever::interface::QuirksMode::Quirks),
                };
                let mut candidate = Some(node);
                while let Some(current) = candidate {
                    let Some(element) = DomElement::new(&document, current) else {
                        break;
                    };
                    if selectors.iter().any(|s| s.matches(element, &context)) {
                        return Ok(if request.op == "matches" {
                            json!(true)
                        } else {
                            json!(self.id(current))
                        });
                    }
                    if request.op == "matches" {
                        break;
                    }
                    candidate = document.node(current).parent;
                }
                Ok(if request.op == "matches" {
                    json!(false)
                } else {
                    Json::Null
                })
            }
            _ => anyhow::bail!("unknown DOM operation"),
        }
    }
}

pub(super) unsafe extern "C" fn dispatch(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    // Catch Rust panics inside the callback; unwinding across C is forbidden.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        if argc != 1 {
            mozjs::error::throw_type_error(&mut cx, c"host call needs one request");
            return false;
        }
        let value = Handle::from_raw(args.get(0));
        let Ok(ConversionResult::Success(text)) = String::from_jsval(&mut cx, value, ()) else {
            return false;
        };
        // Conversion may invoke JS; take the DOM borrow only after it completes,
        // and release it before allocating the return string or reporting errors.
        let initial = (|| -> anyhow::Result<Request> {
            anyhow::ensure!(text.len() <= crate::parser::MAX_HTML_BYTES, "DOM operation exceeds size limit");
            Ok(serde_json::from_str(&text)?)
        })();
        let mut next = initial;
        loop {
            let result = next.and_then(|request| HOST.with(|h| {
                let mut binding = h.try_borrow_mut().map_err(|_|anyhow::anyhow!("reentrant DOM borrow"))?;
                let host = binding.as_mut().ok_or_else(||anyhow::anyhow!("no active document"))?;
                let result = host.call(request);
                let mut document = host.document.borrow_mut();
                let observer_error = document.observers.take_error();
                let pending = document.observers.pending() || document.slots_pending();
                let scripts = std::mem::take(&mut host.pending_scripts).into_iter()
                    .filter(|node|super::loading::is_script(&document,*node)).collect::<Vec<_>>();
                let continuation = host.pending_insertion.take();
                if let Some(error) = observer_error {anyhow::bail!(error);}
                Ok((result?, pending, scripts, continuation))
            }));
            let mut scripts = Vec::new();
            let mut continuation = None;
            let mut schedule_before_scripts = false;
            let response = match result {
                Ok((result, pending, candidates, insertion)) => {
                    schedule_before_scripts = pending && !candidates.is_empty();
                    scripts = candidates; continuation = insertion;
                    json!({"value":result,"mutationPending":pending})
                },
                Err(error) => json!({"error":error.to_string(),"exception":error.downcast_ref::<DomError>().map(|error|error.name),
                    "mutationPending":HOST.with(|h|h.borrow().as_ref().is_some_and(|host|{
                        let document=host.document.borrow();document.observers.pending() || document.slots_pending()
                    }))}),
            }.to_string();
            let chars:Vec<u16> = response.encode_utf16().collect();
            rooted!(&in(cx) let string = JS_NewUCStringCopyN(&mut cx,chars.as_ptr(),chars.len()));
            if string.get().is_null() {return false;}
            args.rval().set(StringValue(&*string.get()));
            // Return storage is rooted and every TLS/DOM borrow ended before JS.
            if schedule_before_scripts {
                rooted!(&in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx.raw_cx()));
                rooted!(&in(cx) let mut value = UndefinedValue());
                let options = mozjs::rust::CompileOptionsWrapper::new(&cx,c"aero-script-checkpoint.js".to_owned(),1);
                if mozjs::rust::evaluate_script(&mut cx,global.handle(),
                    "globalThis[Symbol.for('aero.observers')].flush()",value.handle_mut(),options).is_err() {return false;}
            }
            execute_inserted_scripts(&mut cx,scripts);
            let Some(request) = continuation else {break;};
            next = Ok(request);
        }
        true
    }))
    .unwrap_or(false)
}

struct DynamicScriptGuard {
    previous: Option<NodeId>,
}
impl Drop for DynamicScriptGuard {
    fn drop(&mut self) {
        HOST.with(|slot| {
            if let Some(host) = slot.borrow_mut().as_mut() {
                host.current_script = self.previous;
                host.dynamic_depth -= 1;
            }
        });
    }
}

fn execute_inserted_scripts(cx: &mut JSContext, candidates: Vec<NodeId>) {
    use super::loading::{MAX_SCRIPT_BYTES, Prepared};
    use mozjs::rust::{CompileOptionsWrapper, evaluate_script};
    for node in candidates {
        let source = HOST.with(|slot| {
            let mut slot = slot.borrow_mut();
            let host = slot.as_mut()?;
            let prepared = super::loading::prepare(&mut host.document.borrow_mut(), node, false)?;
            let source = match prepared {
                Prepared::Inline(source) => source,
                Prepared::External {
                    src,
                    asynchronous,
                    integrity,
                    ..
                } => {
                    if asynchronous && !host.allow_async {
                        host.report_error(
                            "dynamic async external script loading is not implemented",
                        );
                        return None;
                    }
                    if integrity {
                        host.report_error("script integrity verification is not implemented");
                        return None;
                    }
                    if host.external_count >= super::loading::MAX_SCRIPT_RESOURCES {
                        host.report_error("external script count exceeds limit");
                        return None;
                    }
                    let url = if src.trim().is_empty() {
                        None
                    } else {
                        super::loading::document_base(
                            &host.document.borrow(),
                            host.view.borrow().inputs.url.as_deref(),
                        )
                        .resolve(&src, None)
                        .map(|url| url.to_string())
                    };
                    host.external_count += 1;
                    host.external_scripts
                        .push_back(super::loading::ExternalRequest {
                            node,
                            url,
                            asynchronous,
                        });
                    return None;
                }
                Prepared::Unsupported(error) => {
                    host.report_error(error);
                    return None;
                }
            };
            if host.dynamic_depth >= 64 {
                host.report_error("dynamic script nesting limit exceeded");
                return None;
            }
            if source.code.len() > crate::parser::MAX_HTML_BYTES
                || source.code.len() > MAX_SCRIPT_BYTES.saturating_sub(host.dynamic_bytes)
            {
                host.report_error("dynamic script byte budget exceeded");
                return None;
            }
            host.dynamic_bytes += source.code.len();
            host.dynamic_depth += 1;
            let guard = DynamicScriptGuard {
                previous: host.current_script,
            };
            host.current_script = {
                let document = host.document.borrow();
                document
                    .tree_root(node)
                    .filter(|root| document.shadow_data(*root).is_none())
                    .map(|_| node)
            };
            Some((source, guard))
        });
        let Some((source, guard)) = source else {
            continue;
        };
        // SAFETY: Called by the owning VM thread with an active script realm. All
        // native borrows ended before evaluation, and every VM value is rooted.
        let failed = unsafe {
            rooted!(&in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx.raw_cx()));
            rooted!(&in(cx) let mut value = UndefinedValue());
            let options = CompileOptionsWrapper::new(cx, c"aero-dynamic-script.js".to_owned(), 1);
            evaluate_script(
                cx,
                global.handle(),
                &source.code,
                value.handle_mut(),
                options,
            )
            .is_err()
        };
        drop(guard);
        if failed {
            let error = take_exception(cx);
            HOST.with(|slot| {
                if let Some(host) = slot.borrow_mut().as_mut() {
                    host.report_error(&error)
                }
            });
        }
        // Nested script execution does not introduce a microtask checkpoint while
        // the invoking author script remains on the VM stack.
    }
}

pub(super) fn take_exception(cx: &mut JSContext) -> String {
    unsafe {
        rooted!(&in(cx) let mut exception = UndefinedValue());
        if !JS_GetPendingException(cx, exception.handle_mut()) {
            return "script interrupted or VM failure".into();
        }
        JS_ClearPendingException(cx);
        rooted!(&in(cx) let string = ToString(cx, exception.handle()));
        let Some(string) = NonNull::new(string.get()) else {
            JS_ClearPendingException(cx);
            return "unprintable script exception".into();
        };
        mozjs::conversions::jsstr_to_string(cx, string)
    }
}

pub(super) fn set_loading(loading: bool) {
    HOST.with(|host| {
        host.borrow_mut()
            .as_mut()
            .expect("active script host")
            .loading = loading
    });
}
pub(super) fn is_loading() -> bool {
    HOST.with(|host| host.borrow().as_ref().expect("active script host").loading)
}

// Native wait scheduling reads timing metadata without entering the VM.
pub(super) fn task_timing() -> (f64, bool, Option<std::time::Duration>) {
    HOST.with(|host| {
        let host = host.borrow();
        let host = host.as_ref().expect("active script host");
        (
            host.task_clock.now(),
            host.task_clock.due(),
            host.task_clock.remaining(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_observations_refresh_after_cssom_markup_parser_and_view_changes() {
        let document = Rc::new(RefCell::new(
            crate::parser::parse(
                br#"<!doctype html><style>
        #box{width:10px;height:20px}@media(min-width:500px){#box{width:50px}}
        </style><div id=box></div>"#,
            )
            .unwrap(),
        ));
        let node = document.borrow().get_element_by_id("box").unwrap();
        let view = Rc::new(RefCell::new(
            super::super::view::ViewState::new(super::super::ScriptView {
                width: 320,
                height: 200,
                ..Default::default()
            })
            .unwrap(),
        ));
        let _guard = HostGuard::install(Rc::clone(&document), Rc::clone(&view), false).unwrap();
        let call = |op: &str, args| {
            HOST.with(|slot| {
                let mut slot = slot.borrow_mut();
                let host = slot.as_mut().unwrap();
                let id = host.id(node);
                host.call(Request {
                    op: op.to_owned(),
                    id,
                    args,
                })
            })
        };
        let builds = || HOST.with(|slot| slot.borrow().as_ref().unwrap().observations.builds);
        let rects = call("clientRects", Vec::new()).unwrap();
        assert_eq!(rects[0]["width"], json!(10.));
        call("cssGet", vec![json!("width")]).unwrap();
        assert_eq!(call("clientRects", Vec::new()).unwrap(), rects);
        assert_eq!(builds(), 1);
        call("cssSet", vec![json!("width"), json!("20px"), json!("")]).unwrap();
        call("innerHTML", vec![json!("<span>changed</span>")]).unwrap();
        assert_eq!(builds(), 1, "mutations do not synchronously observe layout");
        assert_eq!(
            call("clientRects", Vec::new()).unwrap()[0]["width"],
            json!(20.)
        );
        assert_eq!(builds(), 2);
        document
            .borrow_mut()
            .set_attribute(node, "style", "width:30px")
            .unwrap();
        mark_parser_progress();
        assert_eq!(
            call("clientRects", Vec::new()).unwrap()[0]["width"],
            json!(30.)
        );
        assert_eq!(builds(), 3);
        call("removeAttribute", vec![json!("style")]).unwrap();
        update_viewport(super::super::ScriptViewport {
            width: 640,
            height: 300,
            scroll_y: 5.,
        })
        .unwrap();
        assert_eq!(
            call("clientRects", Vec::new()).unwrap()[0]["width"],
            json!(50.)
        );
        assert_eq!(
            call("computedResolved", vec![json!(""), json!("width")]).unwrap(),
            json!("50px")
        );
        assert_eq!(builds(), 4);
        assert_eq!(
            rects[0]["width"],
            json!(10.),
            "old response remains a snapshot"
        );
    }

    #[test]
    fn rejected_html_fragments_preserve_live_tree_and_allow_clearing_at_node_capacity() {
        let document = Rc::new(RefCell::new(
            crate::parser::parse(b"<div id=box><b>old</b></div>").unwrap(),
        ));
        let node = document.borrow().get_element_by_id("box").unwrap();
        let mut host = Host {
            document: Rc::clone(&document),
            view: Rc::new(RefCell::new(
                super::super::view::ViewState::new(Default::default()).unwrap(),
            )),
            nodes: vec![node],
            ids: HashMap::from([(node, 1)]),
            mutation_bytes: 0,
            current_script: None,
            reported_errors: Vec::new(),
            input_result: None,
            revision: 0,
            observations: Default::default(),
            pending_scripts: Vec::new(),
            pending_insertion: None,
            dynamic_depth: 0,
            dynamic_bytes: 0,
            external_count: 0,
            allow_async: false,
            loading: false,
            task_clock: crate::script::task_clock::TaskClock::new(false),
            external_scripts: VecDeque::new(),
        };
        let request = |text: String| Request {
            op: "innerHTML".into(),
            id: 1,
            args: vec![json!(text)],
        };
        let before = document.borrow().dump();
        let count = document.borrow().len();
        assert!(
            host.call(request("x".repeat(crate::parser::MAX_HTML_BYTES + 1)))
                .unwrap_err()
                .to_string()
                .contains("fragment exceeds byte limit")
        );
        assert_eq!(document.borrow().len(), count);
        assert_eq!(document.borrow().dump(), before);
        assert_eq!(host.mutation_bytes, 0);
        assert!(
            host.call(request("<div>".repeat(600)))
                .unwrap_err()
                .to_string()
                .contains("depth limit")
        );
        assert_eq!(document.borrow().len(), count);
        assert_eq!(document.borrow().dump(), before);
        let text = "<p>new</p>".to_owned();
        host.mutation_bytes = 16 * 1024 * 1024 - text.len();
        assert!(
            host.call(request(text))
                .unwrap_err()
                .to_string()
                .contains("mutation byte budget")
        );
        assert_eq!(document.borrow().len(), count);
        assert_eq!(document.borrow().dump(), before);
        assert_eq!(host.revision, 0);
        for op in ["outerHTML", "adjacentHTML"] {
            let args = if op == "outerHTML" {
                vec![json!("<p>new</p>")]
            } else {
                vec![json!("beforeend"), json!("<p>new</p>")]
            };
            assert!(
                host.call(Request {
                    op: op.into(),
                    id: 1,
                    args
                })
                .unwrap_err()
                .to_string()
                .contains("mutation byte budget")
            );
            assert_eq!(document.borrow().len(), count);
            assert_eq!(document.borrow().dump(), before);
            assert_eq!(host.revision, 0);
        }
        host.mutation_bytes = 0;
        while document.borrow().len() < crate::parser::MAX_NODES {
            document.borrow_mut().create(NodeKind::Fragment);
        }
        assert!(
            host.call(request("<p>new</p>".into()))
                .unwrap_err()
                .to_string()
                .contains("node budget")
        );
        assert_eq!(document.borrow().dump(), before);
        host.call(request(String::new())).unwrap();
        assert_eq!(document.borrow().len(), crate::parser::MAX_NODES);
        assert!(document.borrow().node(node).first_child.is_none());
        assert_eq!(host.revision, 1);
        host.call(Request {
            op: "adjacentHTML".into(),
            id: 1,
            args: vec![json!("beforeend"), json!("")],
        })
        .unwrap();
        assert_eq!(host.revision, 1);
        host.call(Request {
            op: "outerHTML".into(),
            id: 1,
            args: vec![json!("")],
        })
        .unwrap();
        assert!(document.borrow().node(node).parent.is_none());
        assert_eq!(document.borrow().len(), crate::parser::MAX_NODES);
        assert_eq!(host.revision, 2);
    }

    #[test]
    fn rejected_cssom_mutations_preserve_native_block_attribute_and_revision() {
        let document = Rc::new(RefCell::new(
            crate::parser::parse(b"<div id=box></div>").unwrap(),
        ));
        let node = document.borrow().get_element_by_id("box").unwrap();
        let mut host = Host {
            document: Rc::clone(&document),
            view: Rc::new(RefCell::new(
                super::super::view::ViewState::new(Default::default()).unwrap(),
            )),
            nodes: vec![node],
            ids: HashMap::from([(node, 1)]),
            mutation_bytes: 0,
            current_script: None,
            reported_errors: Vec::new(),
            input_result: None,
            revision: 0,
            observations: Default::default(),
            pending_scripts: Vec::new(),
            pending_insertion: None,
            dynamic_depth: 0,
            dynamic_bytes: 0,
            external_count: 0,
            allow_async: false,
            loading: false,
            task_clock: crate::script::task_clock::TaskClock::new(false),
            external_scripts: VecDeque::new(),
        };
        let request = |op: &str, args: Vec<Json>| Request {
            op: op.to_owned(),
            id: 1,
            args,
        };
        let pending = format!("margin:var(--gap,{}); --gap:3px", "x".repeat(1024));
        host.call(request("cssText", vec![json!(pending)])).unwrap();
        assert!(host.mutation_bytes >= pending.len());
        host.call(request(
            "cssSet",
            vec![json!("margin-left"), json!("20px"), json!("")],
        ))
        .unwrap();
        let before = document.borrow().node(node).kind.clone();
        let revision = host.revision;
        host.mutation_bytes = 16 * 1024 * 1024 - 1;
        assert!(
            host.call(request(
                "cssSet",
                vec![json!("padding"), json!("8px"), json!("")]
            ))
            .unwrap_err()
            .to_string()
            .contains("byte budget")
        );
        let document = document.borrow();
        let (NodeKind::Element(before), NodeKind::Element(after)) =
            (&before, &document.node(node).kind)
        else {
            unreachable!()
        };
        assert_eq!(after.attr("style"), before.attr("style"));
        assert_eq!(after.inline_style, before.inline_style);
        assert_eq!(host.revision, revision);
    }
}
