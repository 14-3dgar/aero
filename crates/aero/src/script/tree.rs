//! Bounded cloning plans are validated before any new arena nodes are allocated.
//! The same plans copy nodes between arenas: imports clone, and adoption into
//! another realm's document moves a subtree (a copy that keeps every node's
//! state, after which the caller retargets the old nodes' handles).
use crate::dom::{Document, NodeId, NodeKind};
use anyhow::Result;

/// How a plan copies nodes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// cloneNode/importNode: script and stylesheet state resets, and only
    /// clonable shadow roots are copied.
    Clone,
    /// A move to another arena: every node keeps its state and shadow root.
    Move,
}

struct Entry {
    source: NodeId,
    kind: NodeKind,
    parent: Option<usize>,
    template_owner: Option<usize>,
    shadow_owner: Option<(usize, crate::dom::shadow::ShadowData)>,
}
struct Pending {
    source: NodeId,
    parent: Option<usize>,
    template_owner: Option<usize>,
    shadow_owner: Option<(usize, crate::dom::shadow::ShadowData)>,
    deep: bool,
}

pub(super) fn clone_node(
    document: &mut Document,
    source: NodeId,
    deep: bool,
    byte_budget: usize,
    max_nodes: usize,
) -> Result<(NodeId, usize)> {
    anyhow::ensure!(
        document.shadow_data(source).is_none(),
        "cannot clone a shadow root"
    );
    let (plan, bytes) = prepare(
        document,
        source,
        deep,
        max_nodes.saturating_sub(document.len()),
        byte_budget,
        Mode::Clone,
    )?;
    Ok((commit(document, plan)?.0, bytes))
}

/// importNode from another arena: a clone of `source` in `document`.
pub(super) fn clone_into(
    document: &mut Document,
    source_document: &Document,
    source: NodeId,
    deep: bool,
    byte_budget: usize,
    max_nodes: usize,
) -> Result<(NodeId, usize)> {
    anyhow::ensure!(
        source_document.shadow_data(source).is_none(),
        "cannot clone a shadow root"
    );
    let (plan, bytes) = prepare(
        source_document,
        source,
        deep,
        max_nodes.saturating_sub(document.len()),
        byte_budget,
        Mode::Clone,
    )?;
    Ok((commit(document, plan)?.0, bytes))
}

/// (source, copy) node pairs of a committed plan.
pub(super) type Pairs = Vec<(NodeId, NodeId)>;

/// Copies `source`'s subtree into `document` keeping all node state, for a
/// move between arenas. Returns the copy, the (old, new) pairs of every
/// copied node and the bytes copied. The source subtree is left untouched.
pub(super) fn transplant(
    document: &mut Document,
    source_document: &Document,
    source: NodeId,
    byte_budget: usize,
    max_nodes: usize,
) -> Result<(NodeId, Pairs, usize)> {
    anyhow::ensure!(
        source_document.shadow_data(source).is_none(),
        "cannot move a shadow root"
    );
    let (plan, bytes) = prepare(
        source_document,
        source,
        true,
        max_nodes.saturating_sub(document.len()),
        byte_budget,
        Mode::Move,
    )?;
    let (copy, pairs) = commit(document, plan)?;
    Ok((copy, pairs, bytes))
}

/// Copies a parsed document's children under a new Document node of
/// `document` (DOMParser, createHTMLDocument). Scripts are marked already
/// started: a document parsed for script never runs them, even if its nodes
/// are later moved into a document with a browsing context.
pub(super) fn import_document(
    document: &mut Document,
    parsed: &Document,
    byte_budget: usize,
    max_nodes: usize,
) -> Result<(NodeId, usize)> {
    let mut plans = Vec::new();
    let mut nodes = 1usize;
    let mut bytes = 0usize;
    for child in parsed.children(parsed.root) {
        let (plan, size) = prepare(
            parsed,
            child,
            true,
            max_nodes
                .saturating_sub(document.len())
                .saturating_sub(nodes),
            byte_budget.saturating_sub(bytes),
            Mode::Clone,
        )?;
        nodes += plan.len();
        bytes += size;
        plans.push(plan);
    }
    anyhow::ensure!(
        document.len() + nodes <= max_nodes,
        "DOM node budget exceeded"
    );
    let root = document.create(NodeKind::Document);
    for plan in plans {
        let (child, pairs) = commit(document, plan)?;
        for (_, node) in pairs {
            if let NodeKind::Element(element) = &mut document.get_mut(node).unwrap().kind {
                element.script.started = true;
            }
        }
        document.append(root, child).map_err(anyhow::Error::msg)?;
    }
    Ok((root, bytes))
}

pub(super) fn import_fragment(
    document: &mut Document,
    source_document: &Document,
    source: NodeId,
    byte_budget: usize,
    max_nodes: usize,
) -> Result<(NodeId, usize)> {
    anyhow::ensure!(
        matches!(source_document.node(source).kind, NodeKind::Fragment),
        "import source is not a fragment"
    );
    let (plan, bytes) = prepare(
        source_document,
        source,
        true,
        max_nodes.saturating_sub(document.len()),
        byte_budget,
        Mode::Clone,
    )?;
    Ok((commit(document, plan)?.0, bytes))
}

fn prepare(
    document: &Document,
    source: NodeId,
    deep: bool,
    node_budget: usize,
    byte_budget: usize,
    mode: Mode,
) -> Result<(Vec<Entry>, usize)> {
    let mut plan = Vec::new();
    let mut pending = vec![Pending {
        source,
        parent: None,
        template_owner: None,
        shadow_owner: None,
        deep,
    }];
    let mut bytes = 0usize;
    while let Some(Pending {
        source,
        parent,
        template_owner,
        shadow_owner,
        deep,
    }) = pending.pop()
    {
        let original = &document
            .get(source)
            .ok_or_else(|| anyhow::anyhow!("invalid clone source"))?
            .kind;
        anyhow::ensure!(
            !matches!(original, NodeKind::Document),
            "document cloning is not implemented"
        );
        anyhow::ensure!(plan.len() < node_budget, "DOM node budget exceeded");
        let size = node_size(original);
        bytes = bytes
            .checked_add(size)
            .ok_or_else(|| anyhow::anyhow!("clone byte budget exceeded"))?;
        anyhow::ensure!(bytes <= byte_budget, "DOM mutation byte budget exceeded");
        let index = plan.len();
        let mut kind = original.clone();
        if mode == Mode::Clone
            && let NodeKind::Element(element) = &mut kind
        {
            element.script = element.script.cloned();
            element.parser_stylesheet = false;
            element.stylesheet_disabled = false;
        }
        if let NodeKind::Element(element) = &mut kind
            && let Some(fragment) = element.template.take()
        {
            // Shallow template clones still receive an independent empty content
            // fragment. Deep clones also copy that fragment's descendants.
            pending.push(Pending {
                source: fragment,
                parent: None,
                template_owner: Some(index),
                shadow_owner: None,
                deep,
            });
        }
        if let Some(root) = document.shadow_root(source)
            && let Some(data) = document.shadow_data(root)
            && (data.options.clonable || mode == Mode::Move)
        {
            // A clonable root's subtree is copied even for a shallow host clone.
            pending.push(Pending {
                source: root,
                parent: None,
                template_owner: None,
                shadow_owner: Some((index, *data)),
                deep: true,
            });
        }
        plan.push(Entry {
            source,
            kind,
            parent,
            template_owner,
            shadow_owner,
        });
        if deep {
            pending.extend(
                document
                    .children(source)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .map(|child| Pending {
                        source: child,
                        parent: Some(index),
                        template_owner: None,
                        shadow_owner: None,
                        deep: true,
                    }),
            );
        }
    }
    Ok((plan, bytes))
}

/// What a node costs against the mutation byte budget.
fn node_size(kind: &NodeKind) -> usize {
    match kind {
        NodeKind::Element(e) => {
            e.name.local.len()
                + e.name.ns.len()
                + e.attrs
                    .iter()
                    .map(|a| a.name.local.len() + a.name.ns.len() + a.value.len())
                    .sum::<usize>()
        }
        NodeKind::Text(text) | NodeKind::Comment(text) => text.len(),
        NodeKind::ProcessingInstruction { target, data } => target.len() + data.len(),
        NodeKind::Doctype {
            name,
            public_id,
            system_id,
        } => name.len() + public_id.len() + system_id.len(),
        _ => 0,
    }
}

/// `prepare`'s budget checks for nodes in tree order: their count against
/// `node_budget`, their total size (returned) against `byte_budget`.
fn check_budget<'k>(
    kinds: impl IntoIterator<Item = &'k NodeKind>,
    node_budget: usize,
    byte_budget: usize,
) -> Result<usize> {
    let mut bytes = 0usize;
    for (count, kind) in kinds.into_iter().enumerate() {
        anyhow::ensure!(count < node_budget, "DOM node budget exceeded");
        bytes = bytes
            .checked_add(node_size(kind))
            .ok_or_else(|| anyhow::anyhow!("clone byte budget exceeded"))?;
        anyhow::ensure!(bytes <= byte_budget, "DOM mutation byte budget exceeded");
    }
    Ok(bytes)
}

/// `Mode::Clone`'s element state reset, plus `started` for nodes of a document
/// parsed for script.
fn cloned_kind(mut kind: NodeKind, started: bool) -> NodeKind {
    if let NodeKind::Element(element) = &mut kind {
        element.script = element.script.cloned();
        element.script.started |= started;
        element.parser_stylesheet = false;
        element.stylesheet_disabled = false;
    }
    kind
}

/// Fast-path fragment parse for `MarkupChange::Children` (innerHTML): returns
/// `Ok(Some((plan, bytes)))` ready for `Document::replace_children_with_plan`
/// (with no temporary `DocumentFragment`), or `Ok(None)` when html5ever is
/// required.
pub(super) fn try_fast_fragment_plan(
    document: &Document,
    context: NodeId,
    text: &str,
    body_context: bool,
    byte_budget: usize,
    max_nodes: usize,
) -> Result<Option<(Vec<(NodeKind, u32)>, usize)>> {
    let Some(mut plan) = crate::parser::fast_fragment_plan(document, context, text, body_context)
    else {
        return Ok(None);
    };
    if plan.is_empty() {
        return Ok(Some((plan, 0)));
    }
    let bytes = check_budget(
        plan.iter().map(|(kind, _)| kind),
        max_nodes.saturating_sub(document.len()),
        byte_budget,
    )?;
    for (kind, _) in &mut plan {
        if let NodeKind::Element(element) = kind {
            element.script = element.script.cloned();
            element.parser_stylesheet = false;
            element.stylesheet_disabled = false;
        }
    }
    Ok(Some((plan, bytes)))
}

/// Parses `text` in `context` (innerHTML, outerHTML, insertAdjacentHTML) into a
/// new fragment of `document`, or `None` if it holds no nodes; also returns the
/// bytes charged. The same result and budget checks as `parse_fragment_context`
/// then `import_fragment`, which run when the fast path declines; its nodes are
/// created in `document` directly.
pub(super) fn parse_fragment_into(
    document: &mut Document,
    context: NodeId,
    text: &str,
    body_context: bool,
    byte_budget: usize,
    max_nodes: usize,
) -> Result<(Option<NodeId>, usize)> {
    if let Some(plan) = crate::parser::fast_fragment_plan(document, context, text, body_context) {
        if plan.is_empty() {
            return Ok((None, 0));
        }
        let fragment_kind = NodeKind::Fragment;
        let bytes = check_budget(
            std::iter::once(&fragment_kind).chain(plan.iter().map(|(kind, _)| kind)),
            max_nodes.saturating_sub(document.len()),
            byte_budget,
        )?;
        let fragment = document.create(NodeKind::Fragment);
        let plan = plan
            .into_iter()
            .map(|(kind, parent)| (cloned_kind(kind, false), parent))
            .collect();
        crate::parser::fast_build(document, fragment, plan).map_err(anyhow::Error::msg)?;
        return Ok((Some(fragment), bytes));
    }
    let (parsed, fragment) =
        crate::parser::parse_fragment_context(document, context, text, body_context)?;
    if parsed.node(fragment).first_child.is_none() {
        return Ok((None, 0));
    }
    let (fragment, bytes) = import_fragment(document, &parsed, fragment, byte_budget, max_nodes)?;
    Ok((Some(fragment), bytes))
}

/// `parse_inert` then `import_document`, building the fast path's nodes in
/// `document` directly.
pub(super) fn parse_document_into(
    document: &mut Document,
    text: &str,
    byte_budget: usize,
    max_nodes: usize,
) -> Result<(NodeId, usize)> {
    let Some(plan) = crate::parser::fast_document_plan(text) else {
        let parsed = crate::parser::parse_inert(text.as_bytes())?;
        return import_document(document, &parsed, byte_budget, max_nodes);
    };
    let (shell, body) = crate::parser::fast_document_shell();
    let html = shell.children(shell.root).next().expect("shell html");
    let head = shell.children(html).next().expect("shell head");
    let shell_kinds = [html, head, body].map(|id| shell.node(id).kind.clone());
    // The document node, then the `html` subtree (`import_document`).
    let bytes = check_budget(
        shell_kinds.iter().chain(plan.iter().map(|(kind, _)| kind)),
        max_nodes.saturating_sub(document.len()).saturating_sub(1),
        byte_budget,
    )?;
    anyhow::ensure!(
        document.len() + 1 + shell_kinds.len() + plan.len() <= max_nodes,
        "DOM node budget exceeded"
    );
    let root = document.create(NodeKind::Document);
    let [html, head, body] = shell_kinds.map(|kind| document.create(cloned_kind(kind, true)));
    for (parent, child) in [(root, html), (html, head), (html, body)] {
        document.append(parent, child).map_err(anyhow::Error::msg)?;
    }
    let plan = plan
        .into_iter()
        .map(|(kind, parent)| (cloned_kind(kind, true), parent))
        .collect();
    // The document was created above: nothing observes or connects it.
    crate::parser::fast_build_into(document, body, plan, true).map_err(anyhow::Error::msg)?;
    Ok((root, bytes))
}

/// Allocates the plan's nodes; returns the root and the (source, copy) pairs.
fn commit(document: &mut Document, plan: Vec<Entry>) -> Result<(NodeId, Pairs)> {
    let mut nodes = Vec::with_capacity(plan.len());
    let mut pairs = Vec::with_capacity(plan.len());
    for entry in plan {
        let cloned = document.create(entry.kind);
        if let Some(parent) = entry.parent {
            document
                .append(nodes[parent], cloned)
                .map_err(anyhow::Error::msg)?;
        }
        if let Some(owner) = entry.template_owner {
            let NodeKind::Element(element) = &mut document.get_mut(nodes[owner]).unwrap().kind
            else {
                unreachable!("template owner is an element");
            };
            element.template = Some(cloned);
            document.mark_template_content(cloned);
        }
        if let Some((owner, data)) = entry.shadow_owner {
            document
                .attach_shadow_fragment(nodes[owner], cloned, data.options, data.declarative)
                .map_err(anyhow::Error::msg)?;
        }
        pairs.push((entry.source, cloned));
        nodes.push(cloned);
    }
    Ok((nodes[0], pairs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheet_parser_eligibility_is_snapshot_not_inherited_by_clones_or_fragments() {
        let mut document=crate::parser::parse(b"<body><link id=on rel=stylesheet href=a.css><link id=off rel=stylesheet href=b.css disabled><link id=other rel=icon href=c.css><style id=style>@import 'd.css';</style>").unwrap();
        let flag = |doc: &Document, node: NodeId| match &doc.node(node).kind {
            NodeKind::Element(e) => e.parser_stylesheet,
            _ => false,
        };
        let on = document.get_element_by_id("on").unwrap();
        let off = document.get_element_by_id("off").unwrap();
        let other = document.get_element_by_id("other").unwrap();
        assert!(flag(&document, on));
        assert!(flag(
            &document,
            document.get_element_by_id("style").unwrap()
        ));
        assert!(!flag(&document, off));
        assert!(!flag(&document, other));
        document.remove_attribute(off, "disabled").unwrap();
        document.set_attribute(other, "rel", "stylesheet").unwrap();
        assert!(!flag(&document, off));
        assert!(!flag(&document, other));
        let (copy, _) = clone_node(
            &mut document,
            on,
            true,
            usize::MAX,
            crate::parser::MAX_NODES,
        )
        .unwrap();
        assert!(!flag(&document, copy));
        let body = document.find_element("body").unwrap();
        let (fragment_doc, root) = crate::parser::parse_fragment(
            &document,
            body,
            "<link rel=stylesheet href=fragment.css><style>@import 'inline.css';</style>",
        )
        .unwrap();
        for node in fragment_doc.children(root) {
            assert!(!flag(&fragment_doc, node));
        }
        let (imported, _) = import_fragment(
            &mut document,
            &fragment_doc,
            root,
            usize::MAX,
            crate::parser::MAX_NODES,
        )
        .unwrap();
        for node in document.children(imported) {
            assert!(!flag(&document, node));
        }
    }

    #[test]
    fn rejected_fragment_import_allocates_nothing_in_live_arena() {
        let mut document = crate::parser::parse(b"<div id=context><b>original</b></div>").unwrap();
        let context = document.get_element_by_id("context").unwrap();
        let (source, fragment) = crate::parser::parse_fragment(
            &document,
            context,
            "<p>new</p><template><b>inert</b></template>",
        )
        .unwrap();
        let count = document.len();
        let before = document.dump();
        assert!(
            import_fragment(
                &mut document,
                &source,
                fragment,
                1,
                crate::parser::MAX_NODES
            )
            .is_err()
        );
        assert_eq!(document.len(), count);
        assert_eq!(document.dump(), before);
        while document.len() < crate::parser::MAX_NODES - 1 {
            document.create(NodeKind::Fragment);
        }
        let count = document.len();
        assert!(
            import_fragment(
                &mut document,
                &source,
                fragment,
                usize::MAX,
                crate::parser::MAX_NODES
            )
            .is_err()
        );
        assert_eq!(document.len(), count);
        assert_eq!(document.dump(), before);
    }

    #[test]
    fn clonable_shadow_plans_are_bounded_independent_and_copy_closed_roots() {
        let mut document = crate::parser::parse(br#"<div id=host><template shadowrootmode=closed shadowrootclonable><span>shadow payload</span><template><b>inert payload</b></template></template><i>light</i></div>"#).unwrap();
        let source = document.get_element_by_id("host").unwrap();
        let root = document.shadow_root(source).unwrap();
        let count = document.len();
        assert!(
            clone_node(
                &mut document,
                root,
                true,
                usize::MAX,
                crate::parser::MAX_NODES
            )
            .is_err()
        );
        assert!(clone_node(&mut document, source, false, 1, crate::parser::MAX_NODES).is_err());
        assert_eq!(document.len(), count);
        let (clone, _) = clone_node(
            &mut document,
            source,
            false,
            usize::MAX,
            crate::parser::MAX_NODES,
        )
        .unwrap();
        let cloned_root = document.shadow_root(clone).unwrap();
        assert_ne!(root, cloned_root);
        assert_eq!(document.children(clone).count(), 0);
        assert_eq!(document.text_content(cloned_root), "shadow payload");
        assert_eq!(document.shadow_data(cloned_root).unwrap().host, clone);
        assert!(document.shadow_data(cloned_root).unwrap().declarative);
        assert_eq!(
            document.shadow_data(cloned_root).unwrap().options,
            document.shadow_data(root).unwrap().options
        );
        document.set_text_content(cloned_root, "changed").unwrap();
        assert_eq!(document.text_content(root), "shadow payload");
        while document.len() < crate::parser::MAX_NODES - 1 {
            document.create(NodeKind::Fragment);
        }
        let count = document.len();
        assert!(
            clone_node(
                &mut document,
                source,
                false,
                usize::MAX,
                crate::parser::MAX_NODES
            )
            .is_err()
        );
        assert_eq!(document.len(), count);
        assert_eq!(document.text_content(root), "shadow payload");
    }

    #[test]
    fn rejected_clone_plan_preserves_arena_and_source() {
        let mut document = crate::parser::parse(b"<div id='source'><b>text</b></div>").unwrap();
        let source = document.get_element_by_id("source").unwrap();
        let before = document.dump();
        let count = document.len();
        assert!(clone_node(&mut document, source, true, 1, crate::parser::MAX_NODES).is_err());
        assert_eq!(document.len(), count);
        assert_eq!(document.dump(), before);
        while document.len() < crate::parser::MAX_NODES - 1 {
            document.create(NodeKind::Fragment);
        }
        let count = document.len();
        assert!(
            clone_node(
                &mut document,
                source,
                true,
                usize::MAX,
                crate::parser::MAX_NODES
            )
            .is_err()
        );
        assert_eq!(document.len(), count);
        assert_eq!(document.text_content(source), "text");
    }

    /// The direct fast path equals parsing into a separate arena and importing,
    /// in nodes, charged bytes and budget errors.
    #[test]
    fn direct_parses_match_parse_then_import() {
        let page = || {
            let document =
                crate::parser::parse(b"<body><div id=c></div><form><p id=f></p></form>").unwrap();
            let context = document.get_element_by_id("c").unwrap();
            let in_form = document.get_element_by_id("f").unwrap();
            (document, context, in_form)
        };
        let markup = [
            "",
            "<li class=a><input type=checkbox checked><label>x &amp; y</label></li>",
            "text<!--c--><b>bold</b>",
            "<li>a<li>b",
            "<table><td>x</table>",
        ];
        for text in markup {
            for form in [false, true] {
                for (bytes, nodes) in [
                    (usize::MAX, crate::parser::MAX_NODES),
                    (20, 1000),
                    (usize::MAX, 4),
                ] {
                    let pick = |(document, context, in_form): (Document, NodeId, NodeId)| {
                        (document, if form { in_form } else { context })
                    };
                    let (mut a, context_a) = pick(page());
                    let (mut b, context) = pick(page());
                    let direct = parse_fragment_into(&mut a, context_a, text, false, bytes, nodes)
                        .map(|(f, n)| (f.map(|f| a.dump_from(f)), n))
                        .map_err(|e| e.to_string());
                    let (parsed, fragment) =
                        crate::parser::parse_fragment(&b, context, text).unwrap();
                    let imported = if parsed.node(fragment).first_child.is_none() {
                        Ok((None, 0))
                    } else {
                        import_fragment(&mut b, &parsed, fragment, bytes, nodes)
                            .map(|(f, n)| (Some(b.dump_from(f)), n))
                            .map_err(|e| e.to_string())
                    };
                    assert_eq!(direct, imported, "{text:?} form={form} {bytes} {nodes}");
                }
            }
            for (bytes, nodes) in [
                (usize::MAX, crate::parser::MAX_NODES),
                (20, 1000),
                (usize::MAX, 6),
            ] {
                let (mut a, _, _) = page();
                let (mut b, _, _) = page();
                let base = a.len();
                let direct = parse_document_into(&mut a, text, bytes, base + nodes)
                    .map(|(root, n)| (a.dump_from(root), n))
                    .map_err(|e| e.to_string());
                let parsed = crate::parser::parse_inert(text.as_bytes()).unwrap();
                let imported = import_document(&mut b, &parsed, bytes, base + nodes)
                    .map(|(root, n)| (b.dump_from(root), n))
                    .map_err(|e| e.to_string());
                assert_eq!(direct, imported, "{text:?} {bytes} {nodes}");
            }
        }
    }
}
