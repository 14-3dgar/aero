//! Document factories, the direct tree lookups for documentElement, head and
//! body (no selector parsing), and documents made by script: DOMParser and
//! createHTMLDocument documents are further Document nodes of the calling
//! realm's arena, and importNode/adoptNode copy or move nodes between them
//! and between realms. Every operation names its document (argument 0).
use super::native;
use crate::dom::{Document, NodeId, NodeKind};
use crate::script::host::DomError;

fn html_element(document: &Document, node: NodeId, names: &[&str]) -> bool {
    matches!(&document.node(node).kind, NodeKind::Element(e)
        if e.name.ns == html5ever::ns!(html) && names.contains(&&*e.name.local))
}

fn find_document_element(document: &Document, root: NodeId) -> Option<NodeId> {
    document
        .children(root)
        .find(|child| matches!(document.node(*child).kind, NodeKind::Element(_)))
}

/// The first child of the html document element matching `names`.
fn html_child(document: &Document, root: NodeId, names: &[&str]) -> Option<NodeId> {
    let root = find_document_element(document, root)
        .filter(|root| html_element(document, *root, &["html"]))?;
    document
        .children(root)
        .find(|child| html_element(document, *child, names))
}

/// Gives a node created for `owner` that node document.
fn owned(document: &mut Document, owner: NodeId, node: NodeId) -> NodeId {
    if owner != document.root {
        document.adopt_into(node, owner);
    }
    node
}

native!(create_element, false, |ctx| {
    let owner = ctx.document_node(0)?;
    let name = ctx.string(1)?;
    ctx.agent.reserve_node(ctx.document)?;
    ctx.agent.charge(name.len())?;
    let node = ctx
        .document
        .create_html_element(&name)
        .map_err(anyhow::Error::msg)?;
    Ok(owned(ctx.document, owner, node))
});
native!(create_text, false, |ctx| {
    let owner = ctx.document_node(0)?;
    let text = ctx.string(1)?;
    ctx.agent.reserve_node(ctx.document)?;
    ctx.agent.charge(text.len())?;
    let node = ctx.document.create(NodeKind::Text(text));
    Ok(owned(ctx.document, owner, node))
});
native!(create_comment, false, |ctx| {
    let owner = ctx.document_node(0)?;
    let text = ctx.string(1)?;
    ctx.agent.reserve_node(ctx.document)?;
    ctx.agent.charge(text.len())?;
    let node = ctx.document.create(NodeKind::Comment(text));
    Ok(owned(ctx.document, owner, node))
});
native!(create_fragment, false, |ctx| {
    let owner = ctx.document_node(0)?;
    ctx.agent.reserve_node(ctx.document)?;
    let node = ctx.document.create(NodeKind::Fragment);
    Ok(owned(ctx.document, owner, node))
});
native!(get_element_by_id, false, |ctx| {
    let root = ctx.document_node(0)?;
    let value = ctx.string(1)?;
    Ok(ctx.document.element_by_id_in(root, &value))
});
native!(document_element, false, |ctx| {
    let root = ctx.document_node(0)?;
    Ok(find_document_element(ctx.document, root))
});
native!(head, false, |ctx| {
    let root = ctx.document_node(0)?;
    Ok(html_child(ctx.document, root, &["head"]))
});
native!(body, false, |ctx| {
    let root = ctx.document_node(0)?;
    Ok(html_child(ctx.document, root, &["body", "frameset"]))
});

/// Rejects nodes that cannot change documents.
fn adoptable(kind: &NodeKind, shadow: bool) -> anyhow::Result<()> {
    if matches!(kind, NodeKind::Document) {
        anyhow::bail!(DomError {
            name: "NotSupportedError",
            message: "documents cannot be adopted or imported"
        });
    }
    if shadow {
        anyhow::bail!(DomError {
            name: "HierarchyRequestError",
            message: "shadow roots cannot be adopted"
        });
    }
    Ok(())
}

// adoptNode(document, node): removes the node from its parent and makes the
// document its node document. A node of another realm's arena moves into
// this one and its wrapper takes this realm's prototypes.
native!(adopt_node, true, |ctx| {
    let owner = ctx.document_node(0)?;
    let node = ctx.any_node(1)?;
    ctx.agent.touch();
    let node = if ctx.document.get(node).is_some() {
        adoptable(
            &ctx.document.node(node).kind,
            ctx.document.shadow_data(node).is_some(),
        )?;
        if let Some(parent) = ctx.document.node(node).parent {
            ctx.document.detach(node).map_err(anyhow::Error::msg)?;
            ctx.agent.pending_scripts.push(parent);
        }
        node
    } else {
        ctx.agent.move_across(ctx.document, node)?
    };
    ctx.document.adopt_into(node, owner);
    Ok(node)
});
// importNode(document, node, deep): a clone owned by the document.
native!(import_node, false, |ctx| {
    let owner = ctx.document_node(0)?;
    let node = ctx.any_node(1)?;
    let deep = ctx.boolean(2);
    let budget = ctx.agent.remaining_bytes();
    let max_nodes = ctx.agent.node_budget(ctx.document);
    let (clone, bytes) = if ctx.document.get(node).is_some() {
        adoptable(
            &ctx.document.node(node).kind,
            ctx.document.shadow_data(node).is_some(),
        )?;
        crate::script::tree::clone_node(ctx.document, node, deep, budget, max_nodes)?
    } else {
        let source = std::rc::Rc::clone(&ctx.agent.entry(ctx.agent.doc_index(node)?)?.document);
        let source = source
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("document is in use by parser"))?;
        adoptable(&source.node(node).kind, source.shadow_data(node).is_some())?;
        crate::script::tree::clone_into(ctx.document, &source, node, deep, budget, max_nodes)?
    };
    ctx.agent.charge(bytes)?;
    Ok(owned(ctx.document, owner, clone))
});

/// Parses `html` (scripting disabled, so scripts never run and `<noscript>`
/// holds markup; no declarative shadow roots) into a new Document node of
/// the operation's arena.
fn parsed_document(ctx: &mut super::Ctx<'_>, html: &str) -> anyhow::Result<NodeId> {
    anyhow::ensure!(
        html.len() <= ctx.agent.remaining_bytes(),
        "DOM mutation byte budget exceeded"
    );
    let budget = ctx.agent.node_budget(ctx.document);
    let (root, bytes) = crate::script::tree::parse_document_into(
        ctx.document,
        html,
        ctx.agent.remaining_bytes() - html.len(),
        budget,
    )?;
    ctx.agent.charge(bytes + html.len())?;
    Ok(root)
}
// parseDocument(document, html): DOMParser.parseFromString(html, 'text/html').
native!(parse_document, false, |ctx| {
    ctx.document_node(0)?;
    let html = ctx.string(1)?;
    parsed_document(ctx, &html)
});
// createDocument(document, title?): DOMImplementation.createHTMLDocument.
native!(create_document, false, |ctx| {
    ctx.document_node(0)?;
    let title = ctx.optional_string(1)?;
    let mut html = String::from("<!DOCTYPE html><html><head>");
    if let Some(title) = title {
        html.push_str("<title>");
        for ch in title.chars() {
            match ch {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                _ => html.push(ch),
            }
        }
        html.push_str("</title>");
    }
    html.push_str("</head><body></body></html>");
    parsed_document(ctx, &html)
});
// `createElementNS(document, namespace, prefix, local)`: the bootstrap
// validated the qualified name and the namespace rules ('' for null).
native!(create_element_ns, false, |ctx| {
    let owner = ctx.document_node(0)?;
    let namespace = ctx.string(1)?;
    let prefix = ctx.string(2)?;
    let local = ctx.string(3)?;
    ctx.agent.reserve_node(ctx.document)?;
    ctx.agent
        .charge(namespace.len() + prefix.len() + local.len())?;
    let name = html5ever::QualName::new(
        (!prefix.is_empty()).then(|| prefix.into()),
        namespace.into(),
        local.into(),
    );
    let node = ctx.document.create_element(name);
    Ok(owned(ctx.document, owner, node))
});
