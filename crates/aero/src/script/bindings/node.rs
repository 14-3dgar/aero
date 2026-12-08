//! Node identity, tree navigation, text and child-list mutation.
use super::{NodeInfo, native};
use crate::dom::{Document, NodeId, NodeKind};
use crate::script::host::{Agent, DomError};
use html5ever::QualName;

/// Kind bits: the facts that pick a wrapper prototype or brand-check it.
const TEMPLATE: i32 = 1;
const SLOT: i32 = 2;
const SCRIPT: i32 = 4;
const SHADOW: i32 = 8;

/// What never changes for a node, shared by every node of the same kind. Text
/// and comment nodes, and elements with the same qualified name, share one key.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(in crate::script) enum KindKey {
    Element(QualName, bool),
    /// nodeType, the name for doctypes and processing instructions, and bits.
    Other(i32, Option<String>, i32),
}

fn kind_key(document: &Document, node: NodeId) -> KindKey {
    match &document.node(node).kind {
        NodeKind::Element(e) => KindKey::Element(e.name.clone(), e.template.is_some()),
        NodeKind::Document => KindKey::Other(9, None, 0),
        NodeKind::Fragment => KindKey::Other(
            11,
            None,
            if document.shadow_data(node).is_some() {
                SHADOW
            } else {
                0
            },
        ),
        NodeKind::Text(_) => KindKey::Other(3, None, 0),
        NodeKind::Comment(_) => KindKey::Other(8, None, 0),
        NodeKind::Doctype { name, .. } => KindKey::Other(10, Some(name.clone()), 0),
        NodeKind::ProcessingInstruction { target, .. } => {
            KindKey::Other(7, Some(target.clone()), 0)
        }
    }
}

fn kind_info(key: &KindKey) -> NodeInfo {
    match key {
        KindKey::Element(name, template) => {
            let html = name.ns == html5ever::ns!(html);
            let mut bits = if *template { TEMPLATE } else { 0 };
            if html && &*name.local == "slot" {
                bits |= SLOT;
            }
            if html && &*name.local == "script" {
                bits |= SCRIPT;
            }
            NodeInfo {
                kind: 1,
                name: if html {
                    name.local.to_ascii_uppercase().to_string()
                } else {
                    name.prefix.as_ref().map_or_else(
                        || name.local.to_string(),
                        |prefix| format!("{prefix}:{}", name.local),
                    )
                },
                namespace: (!name.ns.is_empty()).then(|| name.ns.to_string()),
                local: Some(name.local.to_string()),
                prefix: name.prefix.as_ref().map(ToString::to_string),
                bits,
            }
        }
        KindKey::Other(kind, name, bits) => NodeInfo {
            kind: *kind,
            name: name.clone().unwrap_or_else(|| {
                match kind {
                    9 => "#document",
                    11 => "#document-fragment",
                    3 => "#text",
                    _ => "#comment",
                }
                .to_owned()
            }),
            namespace: None,
            local: None,
            prefix: None,
            bits: *bits,
        },
    }
}

/// Kind ids per agent. wrap() asks for a node's kind code (the kind id and
/// the realm of its arena) and fetches the kind's facts only the first time
/// the agent sees that id.
#[derive(Default)]
pub(in crate::script) struct Kinds {
    keys: Vec<KindKey>,
    ids: aero_style::FxHashMap<KindKey, i32>,
    /// Fast path for non-template HTML elements (avoids `QualName` clone).
    html_ids: aero_style::FxHashMap<html5ever::LocalName, i32>,
    text_id: Option<i32>,
    comment_id: Option<i32>,
    document_id: Option<i32>,
    fragment_id: Option<i32>,
    shadow_id: Option<i32>,
}
impl Kinds {
    fn id(&mut self, key: KindKey) -> i32 {
        if let Some(id) = self.ids.get(&key) {
            return *id;
        }
        let id = i32::try_from(self.keys.len()).expect("node kinds fit in int32");
        self.keys.push(key.clone());
        self.ids.insert(key, id);
        id
    }

    fn id_for(&mut self, document: &Document, node: NodeId) -> i32 {
        match &document.node(node).kind {
            NodeKind::Element(e) if e.name.ns == html5ever::ns!(html) && e.template.is_none() => {
                if let Some(&id) = self.html_ids.get(&e.name.local) {
                    return id;
                }
                let id = self.id(KindKey::Element(e.name.clone(), false));
                self.html_ids.insert(e.name.local.clone(), id);
                id
            }
            NodeKind::Text(_) => match self.text_id {
                Some(id) => id,
                None => {
                    let id = self.id(KindKey::Other(3, None, 0));
                    self.text_id = Some(id);
                    id
                }
            },
            NodeKind::Comment(_) => match self.comment_id {
                Some(id) => id,
                None => {
                    let id = self.id(KindKey::Other(8, None, 0));
                    self.comment_id = Some(id);
                    id
                }
            },
            NodeKind::Document => match self.document_id {
                Some(id) => id,
                None => {
                    let id = self.id(KindKey::Other(9, None, 0));
                    self.document_id = Some(id);
                    id
                }
            },
            NodeKind::Fragment => {
                if document.shadow_data(node).is_some() {
                    match self.shadow_id {
                        Some(id) => id,
                        None => {
                            let id = self.id(KindKey::Other(11, None, SHADOW));
                            self.shadow_id = Some(id);
                            id
                        }
                    }
                } else {
                    match self.fragment_id {
                        Some(id) => id,
                        None => {
                            let id = self.id(KindKey::Other(11, None, 0));
                            self.fragment_id = Some(id);
                            id
                        }
                    }
                }
            }
            _ => {
                let key = kind_key(document, node);
                self.id(key)
            }
        }
    }
}

/// textContent / nodeValue / data: null for documents and doctypes.
fn node_text(document: &Document, node: NodeId) -> Option<String> {
    match &document.node(node).kind {
        NodeKind::Document | NodeKind::Doctype { .. } => None,
        NodeKind::Comment(t) | NodeKind::Text(t) => Some(t.clone()),
        NodeKind::ProcessingInstruction { data, .. } => Some(data.clone()),
        _ => Some(document.text_content(node)),
    }
}

fn is_element(document: &Document, node: NodeId) -> bool {
    matches!(document.node(node).kind, NodeKind::Element(_))
}

fn element_sibling(
    document: &Document,
    mut node: Option<NodeId>,
    step: fn(&crate::dom::Node) -> Option<NodeId>,
) -> Option<NodeId> {
    while let Some(id) = node {
        if is_element(document, id) {
            return Some(id);
        }
        node = step(document.node(id));
    }
    None
}

/// The extra pre-insertion validity rules of a Document parent: one element
/// and one doctype child at most, the doctype before the element, no text.
/// `replaced` is the child being replaced (replaceChild) or None.
pub(in crate::script) fn check_document_child(
    document: &Document,
    parent: NodeId,
    before: Option<NodeId>,
    replaced: Option<NodeId>,
    source: &Document,
    child: NodeId,
) -> anyhow::Result<()> {
    let invalid = |message| {
        anyhow::Error::new(DomError {
            name: "HierarchyRequestError",
            message,
        })
    };
    let others = || {
        document
            .children(parent)
            .filter(move |id| Some(*id) != replaced && *id != child)
    };
    let has_element = || others().any(|id| is_element(document, id));
    let is_doctype = |id: NodeId| matches!(document.node(id).kind, NodeKind::Doctype { .. });
    // "child is a doctype or a doctype is following child": the reference
    // child itself only counts for insertion (a replaced doctype goes away).
    let doctype_after = || {
        let mut next = match replaced {
            Some(old) => document.node(old).next_sibling,
            None => before,
        };
        while let Some(id) = next {
            if is_doctype(id) {
                return true;
            }
            next = document.node(id).next_sibling;
        }
        false
    };
    let element = |count: usize| -> anyhow::Result<()> {
        if count > 1 {
            return Err(invalid("a document has at most one element child"));
        }
        if count == 1 && (has_element() || doctype_after()) {
            return Err(invalid("a document has at most one element child"));
        }
        Ok(())
    };
    match &source.node(child).kind {
        NodeKind::Text(_) => Err(invalid("text cannot be a child of a document")),
        NodeKind::Fragment => {
            if source
                .children(child)
                .any(|id| matches!(source.node(id).kind, NodeKind::Text(_)))
            {
                return Err(invalid("text cannot be a child of a document"));
            }
            element(
                source
                    .children(child)
                    .filter(|id| matches!(source.node(*id).kind, NodeKind::Element(_)))
                    .count(),
            )
        }
        NodeKind::Element(_) => element(1),
        NodeKind::Doctype { .. } => {
            if others().any(is_doctype) {
                return Err(invalid("a document has at most one doctype"));
            }
            // An element child before the insertion point.
            let mut previous = match before {
                Some(id) if Some(id) == replaced => document.node(id).previous_sibling,
                Some(id) => document.node(id).previous_sibling,
                None => document.node(parent).last_child,
            };
            while let Some(id) = previous {
                if Some(id) != replaced && is_element(document, id) {
                    return Err(invalid("the doctype must precede the element"));
                }
                previous = document.node(id).previous_sibling;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

impl Agent {
    /// Replaces the children (elements, fragments) or data (character data).
    /// The caller has already charged the text's bytes and bumped the revision.
    pub(in crate::script) fn set_text(
        &mut self,
        document: &mut Document,
        node: NodeId,
        text: &str,
    ) -> anyhow::Result<()> {
        if !text.is_empty()
            && matches!(
                document.node(node).kind,
                NodeKind::Element(_) | NodeKind::Fragment
            )
        {
            self.reserve_node(document)?;
        }
        document
            .set_text_content(node, text)
            .map_err(anyhow::Error::msg)?;
        self.pending_scripts.push(node);
        if matches!(
            document.node(node).kind,
            NodeKind::Text(_) | NodeKind::Comment(_)
        ) && let Some(parent) = document.node(node).parent
        {
            self.pending_scripts.push(parent);
        }
        Ok(())
    }

    /// insertBefore/appendChild (`replace` false) and replaceChild (`replace`
    /// true, `before` is the old child). Returns the node the DOM method returns,
    /// or None when the insertion was deferred behind an old parent's script.
    pub(in crate::script) fn insert_child(
        &mut self,
        document: &mut Document,
        node: NodeId,
        child: NodeId,
        before: Option<NodeId>,
        replace: bool,
    ) -> anyhow::Result<Option<NodeId>> {
        let document_parent = matches!(document.node(node).kind, NodeKind::Document);
        anyhow::ensure!(
            document_parent
                || matches!(
                    document.node(node).kind,
                    NodeKind::Element(_) | NodeKind::Fragment
                ),
            "experimental insertion requires an element or fragment parent"
        );
        anyhow::ensure!(
            !matches!(document.node(child).kind, NodeKind::Document)
                && (document_parent
                    || !matches!(document.node(child).kind, NodeKind::Doctype { .. })),
            DomError {
                name: "HierarchyRequestError",
                message: "invalid child type"
            }
        );
        // Validate the reference and the entire ancestry before any fragment
        // children are moved, so a rejected operation stays atomic.
        if let Some(before) = before {
            anyhow::ensure!(
                document.node(before).parent == Some(node),
                DomError {
                    name: "NotFoundError",
                    message: "reference is not a child"
                }
            );
        }
        let replaced = if replace {
            Some(before.ok_or_else(|| anyhow::anyhow!("replacement requires a child"))?)
        } else {
            None
        };
        if document_parent {
            check_document_child(document, node, before, replaced, document, child)?;
        }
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
            && crate::script::loading::is_script(document, parent)
            && document.is_connected(parent)
            && matches!(&document.node(parent).kind,NodeKind::Element(element) if !element.script.started && !element.script.parser_inserted)
        {
            document.detach(child).map_err(anyhow::Error::msg)?;
            self.pending_scripts.push(parent);
            self.rerun_insertion = true;
            return Ok(None);
        }
        let roots = if matches!(document.node(child).kind, NodeKind::Fragment) {
            document.children(child).collect::<Vec<_>>()
        } else {
            vec![child]
        };
        let inserted = crate::script::loading::inserted_scripts(document, &roots);
        let old_parents = roots
            .iter()
            .filter_map(|child| document.node(*child).parent)
            .collect::<Vec<_>>();
        let result = if let Some(old) = replaced {
            document
                .replace_node(node, child, old)
                .map_err(anyhow::Error::msg)?;
            old
        } else {
            document
                .insert_node(node, child, before)
                .map_err(anyhow::Error::msg)?;
            child
        };
        self.pending_scripts.extend(old_parents);
        self.pending_scripts.push(node);
        self.pending_scripts.extend(inserted);
        Ok(Some(result))
    }

    /// Replaces every child of `node` with the children of `fragment`.
    pub(in crate::script) fn replace_children(
        &mut self,
        document: &mut Document,
        node: NodeId,
        fragment: Option<NodeId>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            matches!(
                document.node(node).kind,
                NodeKind::Element(_) | NodeKind::Fragment | NodeKind::Document
            ),
            "experimental insertion requires an element or fragment parent"
        );
        if let Some(fragment) = fragment
            && matches!(document.node(node).kind, NodeKind::Document)
        {
            // Every current child is replaced: only the fragment's own
            // children count (at most one element, no text).
            let children: Vec<_> = document.children(fragment).collect();
            let elements = children
                .iter()
                .filter(|id| is_element(document, **id))
                .count();
            let text = children
                .iter()
                .any(|id| matches!(document.node(*id).kind, NodeKind::Text(_)));
            anyhow::ensure!(
                elements <= 1 && !text,
                DomError {
                    name: "HierarchyRequestError",
                    message: "invalid document children"
                }
            );
        }
        let roots = match fragment {
            Some(fragment) => {
                anyhow::ensure!(
                    matches!(document.node(fragment).kind, NodeKind::Fragment)
                        && document.shadow_data(fragment).is_none(),
                    "expected a document fragment"
                );
                anyhow::ensure!(fragment != node, "invalid child type");
                document.children(fragment).collect::<Vec<_>>()
            }
            None => Vec::new(),
        };
        for root in &roots {
            // A cycle is impossible through a fragment that is not an
            // ancestor, but check the ancestry like insertion does.
            let mut ancestor = Some(node);
            while let Some(id) = ancestor {
                if id == *root {
                    anyhow::bail!(DomError {
                        name: "HierarchyRequestError",
                        message: "insertion would create a cycle"
                    });
                }
                ancestor = document.shadow_including_parent(id);
            }
        }
        let inserted = crate::script::loading::inserted_scripts(document, &roots);
        document
            .replace_children_with_fragment(node, fragment)
            .map_err(anyhow::Error::msg)?;
        self.pending_scripts.push(node);
        self.pending_scripts.extend(inserted);
        Ok(())
    }

    pub(in crate::script) fn remove_child(
        &mut self,
        document: &mut Document,
        node: NodeId,
        child: NodeId,
    ) -> anyhow::Result<NodeId> {
        anyhow::ensure!(
            document.node(child).parent == Some(node),
            "node is not a child"
        );
        document.detach(child).map_err(anyhow::Error::msg)?;
        self.pending_scripts.push(node);
        Ok(child)
    }
}

macro_rules! fast_node_opt {
    ($name:ident, |$doc:ident, $node:ident| $body:expr) => {
        pub(super) unsafe extern "C" fn $name(
            raw: *mut mozjs::context::RawJSContext,
            argc: u32,
            vp: *mut mozjs::jsapi::Value,
        ) -> bool {
            unsafe {
                super::run_node_read(raw, argc, vp, |agent, $doc, $node| {
                    Ok(match $body {
                        Some(n) => mozjs::jsval::Int32Value(agent.id(n) as i32),
                        None => mozjs::jsval::NullValue(),
                    })
                })
            }
        }
    };
}

// The kind code also names the realm of the node's arena (`Agent::kind_code`).
pub(super) unsafe extern "C" fn node_kind(
    raw: *mut mozjs::context::RawJSContext,
    argc: u32,
    vp: *mut mozjs::jsapi::Value,
) -> bool {
    unsafe {
        super::run_node_read(raw, argc, vp, |agent, document, node| {
            let kind = agent.kinds.id_for(document, node);
            let code = agent.kind_code(kind, node)?;
            Ok(mozjs::jsval::Int32Value(code))
        })
    }
}
native!(kind, false, realm, |ctx| {
    let value = ctx.int(0)?;
    let key = usize::try_from(value)
        .ok()
        .and_then(|index| ctx.agent.kinds.keys.get(index))
        .ok_or_else(|| anyhow::anyhow!("invalid node kind"))?;
    Ok(kind_info(key))
});
// `eventPath(node, composed, isLoad)`: the event path as a flat handle list,
// `[clearTarget, (invocation, target, bits)…]` with invocation 0 for the
// Window and bits 1 at-target, 2 root-closed, 4 slot-closed.
native!(event_path, false, |ctx| {
    let node = ctx.node(0)?;
    let path = ctx.document.event_path(
        node,
        ctx.boolean(1),
        if ctx.boolean(2) { "load" } else { "" },
    );
    let mut out = Vec::with_capacity(1 + path.entries.len() * 3);
    out.push(u32::from(path.clear_target));
    for entry in path.entries {
        out.push(entry.invocation.map_or(0, |n| ctx.agent.id(n)));
        out.push(ctx.agent.id(entry.target));
        out.push(
            u32::from(entry.at_target)
                | u32::from(entry.root_closed) << 1
                | u32::from(entry.slot_closed) << 2,
        );
    }
    Ok(super::HandleList(out))
});
fast_node_opt!(parent, |doc, node| doc.node(node).parent);
fast_node_opt!(first, |doc, node| doc.node(node).first_child);
fast_node_opt!(last, |doc, node| doc.node(node).last_child);
fast_node_opt!(next, |doc, node| doc.node(node).next_sibling);
fast_node_opt!(previous, |doc, node| doc.node(node).previous_sibling);
fast_node_opt!(first_element, |doc, node| {
    let start = doc.node(node).first_child;
    element_sibling(doc, start, |n| n.next_sibling)
});
fast_node_opt!(last_element, |doc, node| {
    let start = doc.node(node).last_child;
    element_sibling(doc, start, |n| n.previous_sibling)
});
fast_node_opt!(next_element, |doc, node| {
    let start = doc.node(node).next_sibling;
    element_sibling(doc, start, |n| n.next_sibling)
});
fast_node_opt!(previous_element, |doc, node| {
    let start = doc.node(node).previous_sibling;
    element_sibling(doc, start, |n| n.previous_sibling)
});
native!(child_element_count, false, |ctx| {
    let node = ctx.node(0)?;
    let count = ctx
        .document
        .children(node)
        .filter(|child| is_element(ctx.document, *child))
        .count();
    Ok(i32::try_from(count).unwrap_or(i32::MAX))
});
pub(super) unsafe extern "C" fn has_child_nodes(
    raw: *mut mozjs::context::RawJSContext,
    argc: u32,
    vp: *mut mozjs::jsapi::Value,
) -> bool {
    unsafe {
        super::run_node_read(raw, argc, vp, |_agent, doc, node| {
            Ok(mozjs::jsval::BooleanValue(
                doc.node(node).first_child.is_some(),
            ))
        })
    }
}
// Live collections cache their member snapshot until this value (of the
// node's arena) changes.
pub(super) unsafe extern "C" fn version(
    raw: *mut mozjs::context::RawJSContext,
    argc: u32,
    vp: *mut mozjs::jsapi::Value,
) -> bool {
    unsafe {
        super::run_node_read(raw, argc, vp, |_agent, doc, _node| {
            Ok(mozjs::jsval::Int32Value(doc.version() as i32))
        })
    }
}
native!(child_nodes, false, |ctx| {
    let node = ctx.node(0)?;
    Ok(ctx.document.children(node).collect::<Vec<_>>())
});
native!(children, false, |ctx| {
    let node = ctx.node(0)?;
    Ok(ctx
        .document
        .children(node)
        .filter(|child| is_element(ctx.document, *child))
        .collect::<Vec<_>>())
});
native!(owner_document, false, |ctx| {
    let node = ctx.node(0)?;
    Ok(ctx.document.owner_document(node))
});
native!(is_connected, false, |ctx| {
    let node = ctx.node(0)?;
    Ok(ctx.document.in_document(node))
});
native!(contains, false, |ctx| {
    let node = ctx.node(0)?;
    if ctx.arg(1).is_null_or_undefined() {
        return Ok(false);
    }
    let other = ctx.any_node(1)?;
    if ctx.document.get(other).is_none() {
        return Ok(false);
    }
    let mut other = Some(other);
    while let Some(id) = other {
        if id == node {
            return Ok(true);
        }
        other = ctx.document.node(id).parent;
    }
    Ok(false)
});
native!(text, false, |ctx| {
    let node = ctx.node(0)?;
    Ok(node_text(ctx.document, node))
});
native!(set_text, true, |ctx| {
    let node = ctx.node(0)?;
    let value = ctx.string(1)?;
    ctx.agent.charge(value.len())?;
    ctx.agent.touch();
    ctx.agent.set_text(ctx.document, node, &value)
});
/// The child argument of an insertion; a node of another realm's arena moves
/// into this one first (implicit adoption). `check` gets this document, the
/// child's document and the child, and runs before the move: an insertion
/// rejected by these checks leaves the child where it was. (A child of
/// another arena can never be an ancestor of the parent, so no cycle check.)
fn inserted_child(
    ctx: &mut super::Ctx<'_>,
    i: u32,
    check: impl FnOnce(&Document, &Document, NodeId) -> anyhow::Result<()>,
) -> anyhow::Result<NodeId> {
    let child = ctx.any_node(i)?;
    if ctx.document.get(child).is_some() {
        return Ok(child);
    }
    {
        let source = std::rc::Rc::clone(&ctx.agent.entry(ctx.agent.doc_index(child)?)?.document);
        let source = source
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        anyhow::ensure!(source.get(child).is_some(), "invalid node handle");
        check(ctx.document, &source, child)?;
    }
    ctx.agent.move_across(ctx.document, child)
}
/// The insertion checks of `insert_child` that hold whatever arena the
/// child is in.
fn check_insertion(
    document: &Document,
    node: NodeId,
    before: Option<NodeId>,
    replace: bool,
    source: &Document,
    child: NodeId,
) -> anyhow::Result<()> {
    let document_parent = matches!(document.node(node).kind, NodeKind::Document);
    anyhow::ensure!(
        document_parent
            || matches!(
                document.node(node).kind,
                NodeKind::Element(_) | NodeKind::Fragment
            ),
        "experimental insertion requires an element or fragment parent"
    );
    anyhow::ensure!(
        !matches!(source.node(child).kind, NodeKind::Document)
            && (document_parent || !matches!(source.node(child).kind, NodeKind::Doctype { .. })),
        DomError {
            name: "HierarchyRequestError",
            message: "invalid child type"
        }
    );
    anyhow::ensure!(!replace || before.is_some(), "replacement requires a child");
    if let Some(before) = before {
        anyhow::ensure!(
            document.node(before).parent == Some(node),
            DomError {
                name: "NotFoundError",
                message: "reference is not a child"
            }
        );
    }
    if document_parent {
        check_document_child(
            document,
            node,
            before,
            replace.then_some(before).flatten(),
            source,
            child,
        )?;
    }
    Ok(())
}
native!(insert, true, |ctx| {
    let node = ctx.node(0)?;
    let before = ctx.optional_node(2)?;
    let child = inserted_child(ctx, 1, |document, source, child| {
        check_insertion(document, node, before, false, source, child)
    })?;
    ctx.agent.touch();
    ctx.agent
        .insert_child(ctx.document, node, child, before, false)
});
native!(replace, true, |ctx| {
    let node = ctx.node(0)?;
    let old = ctx.node(2)?;
    let child = inserted_child(ctx, 1, |document, source, child| {
        check_insertion(document, node, Some(old), true, source, child)
    })?;
    ctx.agent.touch();
    ctx.agent
        .insert_child(ctx.document, node, child, Some(old), true)
});
native!(remove, true, |ctx| {
    let node = ctx.node(0)?;
    let child = ctx.node(1)?;
    ctx.agent.touch();
    ctx.agent.remove_child(ctx.document, node, child)
});
// replaceChildren(fragment or null): one mutation record for the swap.
native!(replace_children, true, |ctx| {
    let node = ctx.node(0)?;
    let fragment = if ctx.arg(1).is_null_or_undefined() {
        None
    } else {
        Some(inserted_child(ctx, 1, |document, source, fragment| {
            anyhow::ensure!(
                matches!(
                    document.node(node).kind,
                    NodeKind::Element(_) | NodeKind::Fragment
                ),
                "experimental insertion requires an element or fragment parent"
            );
            anyhow::ensure!(
                matches!(source.node(fragment).kind, NodeKind::Fragment)
                    && source.shadow_data(fragment).is_none(),
                "expected a document fragment"
            );
            Ok(())
        })?)
    };
    ctx.agent.touch();
    ctx.agent.replace_children(ctx.document, node, fragment)
});

/// nodeType of a node, for whatToShow masks.
fn node_type(document: &Document, node: NodeId) -> u32 {
    match &document.node(node).kind {
        NodeKind::Element(_) => 1,
        NodeKind::Text(_) => 3,
        NodeKind::ProcessingInstruction { .. } => 7,
        NodeKind::Comment(_) => 8,
        NodeKind::Document => 9,
        NodeKind::Doctype { .. } => 10,
        NodeKind::Fragment => 11,
    }
}

// The DOCUMENT_POSITION_* bits.
const DISCONNECTED: i32 = 1;
const PRECEDING: i32 = 2;
const FOLLOWING: i32 = 4;
const CONTAINS: i32 = 8;
const CONTAINED_BY: i32 = 16;
const IMPLEMENTATION_SPECIFIC: i32 = 32;

/// compareDocumentPosition(reference, other) for two nodes of one arena (no
/// Attr nodes: the bootstrap maps those to their elements first); None when
/// they are in different trees.
fn document_position(document: &Document, reference: NodeId, other: NodeId) -> Option<i32> {
    if reference == other {
        return Some(0);
    }
    let chain = |node: NodeId| {
        let mut chain = vec![node];
        let mut current = node;
        while let Some(parent) = document.node(current).parent {
            chain.push(parent);
            current = parent;
        }
        chain.reverse();
        chain
    };
    let (ours, theirs) = (chain(reference), chain(other));
    if ours[0] != theirs[0] {
        return None;
    }
    let common = ours.iter().zip(&theirs).take_while(|(a, b)| a == b).count();
    if common == ours.len() {
        return Some(CONTAINED_BY | FOLLOWING);
    }
    if common == theirs.len() {
        return Some(CONTAINS | PRECEDING);
    }
    // Siblings under the deepest common ancestor: which comes first.
    let (a, b) = (ours[common], theirs[common]);
    let mut next = document.node(a).next_sibling;
    while let Some(id) = next {
        if id == b {
            return Some(FOLLOWING);
        }
        next = document.node(id).next_sibling;
    }
    Some(PRECEDING)
}
// `compareDocumentPosition(reference, other)`; nodes of different arenas are
// disconnected (ordered by handle).
native!(compare_position, false, |ctx| {
    let node = ctx.node(0)?;
    let other = ctx.any_node(1)?;
    if ctx.document.get(other).is_some()
        && let Some(position) = document_position(ctx.document, node, other)
    {
        return Ok(position);
    }
    // Different trees: a consistent order (by handle).
    let order = if ctx.arg(0).to_int32() < ctx.arg(1).to_int32() {
        FOLLOWING
    } else {
        PRECEDING
    };
    Ok(DISCONNECTED | IMPLEMENTATION_SPECIFIC | order)
});
// `traverse(root, node, forward, whatToShow)`: the next (or previous) node
// after `node` in tree order within `root`'s inclusive descendants whose
// type is in the whatToShow mask. Forward never returns root; backward can.
// TreeWalker and NodeIterator use it when they have no filter callback.
native!(traverse, false, |ctx| {
    let root = ctx.node(0)?;
    let mut node = ctx.node(1)?;
    let forward = ctx.boolean(2);
    let show = ctx.int(3)? as u32;
    let document = &*ctx.document;
    let shown = |id: NodeId| show & (1 << (node_type(document, id) - 1)) != 0;
    loop {
        if forward {
            let mut next = document.node(node).first_child;
            if next.is_none() {
                let mut current = node;
                loop {
                    if current == root {
                        break;
                    }
                    if let Some(sibling) = document.node(current).next_sibling {
                        next = Some(sibling);
                        break;
                    }
                    match document.node(current).parent {
                        Some(parent) => current = parent,
                        None => break,
                    }
                }
            }
            let Some(next) = next else {
                return Ok(None);
            };
            node = next;
        } else {
            if node == root {
                return Ok(None);
            }
            node = match document.node(node).previous_sibling {
                Some(mut sibling) => {
                    while let Some(last) = document.node(sibling).last_child {
                        sibling = last;
                    }
                    sibling
                }
                None => match document.node(node).parent {
                    Some(parent) => parent,
                    None => return Ok(None),
                },
            };
        }
        if shown(node) {
            return Ok(Some(node));
        }
    }
});

native!(clone_node, true, |ctx| {
    let node = ctx.node(0)?;
    let deep = ctx.boolean(1);
    if ctx.document.shadow_data(node).is_some() {
        anyhow::bail!(crate::script::host::DomError {
            name: "NotSupportedError",
            message: "cannot clone a shadow root",
        });
    }
    let budget = ctx.agent.node_budget(ctx.document);
    let remaining = ctx
        .agent
        .limits
        .mutation_bytes
        .saturating_sub(ctx.agent.mutation_bytes);
    let (cloned, bytes) =
        crate::script::tree::clone_node(ctx.document, node, deep, remaining, budget)?;
    ctx.agent.mutation_bytes += bytes;
    if let Some(owner) = ctx.document.owner_document(node)
        && owner != ctx.document.root
    {
        ctx.document.adopt_into(cloned, owner);
    }
    Ok(cloned)
});
