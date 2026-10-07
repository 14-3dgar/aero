//! Bounded cloning plans are validated before any new arena nodes are allocated.
use crate::dom::{Document, NodeId, NodeKind};
use anyhow::Result;

struct Entry {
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
) -> Result<(NodeId, usize)> {
    anyhow::ensure!(
        document.shadow_data(source).is_none(),
        "cannot clone a shadow root"
    );
    let (plan, bytes) = prepare(
        document,
        source,
        deep,
        crate::parser::MAX_NODES.saturating_sub(document.len()),
        byte_budget,
    )?;
    Ok((commit(document, plan)?, bytes))
}

pub(super) fn import_fragment(
    document: &mut Document,
    source_document: &Document,
    source: NodeId,
    byte_budget: usize,
) -> Result<(NodeId, usize)> {
    anyhow::ensure!(
        matches!(source_document.node(source).kind, NodeKind::Fragment),
        "import source is not a fragment"
    );
    let (plan, bytes) = prepare(
        source_document,
        source,
        true,
        crate::parser::MAX_NODES.saturating_sub(document.len()),
        byte_budget,
    )?;
    Ok((commit(document, plan)?, bytes))
}

fn prepare(
    document: &Document,
    source: NodeId,
    deep: bool,
    node_budget: usize,
    byte_budget: usize,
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
        let size = match original {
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
        };
        bytes = bytes
            .checked_add(size)
            .ok_or_else(|| anyhow::anyhow!("clone byte budget exceeded"))?;
        anyhow::ensure!(bytes <= byte_budget, "DOM mutation byte budget exceeded");
        let index = plan.len();
        let mut kind = original.clone();
        if let NodeKind::Element(element) = &mut kind {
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
            && data.options.clonable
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

fn commit(document: &mut Document, plan: Vec<Entry>) -> Result<NodeId> {
    let mut nodes = Vec::with_capacity(plan.len());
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
        }
        if let Some((owner, data)) = entry.shadow_owner {
            document
                .attach_shadow_fragment(nodes[owner], cloned, data.options, data.declarative)
                .map_err(anyhow::Error::msg)?;
        }
        nodes.push(cloned);
    }
    Ok(nodes[0])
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
        let (copy, _) = clone_node(&mut document, on, true, usize::MAX).unwrap();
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
        let (imported, _) =
            import_fragment(&mut document, &fragment_doc, root, usize::MAX).unwrap();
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
        assert!(import_fragment(&mut document, &source, fragment, 1).is_err());
        assert_eq!(document.len(), count);
        assert_eq!(document.dump(), before);
        while document.len() < crate::parser::MAX_NODES - 1 {
            document.create(NodeKind::Fragment);
        }
        let count = document.len();
        assert!(import_fragment(&mut document, &source, fragment, usize::MAX).is_err());
        assert_eq!(document.len(), count);
        assert_eq!(document.dump(), before);
    }

    #[test]
    fn clonable_shadow_plans_are_bounded_independent_and_copy_closed_roots() {
        let mut document = crate::parser::parse(br#"<div id=host><template shadowrootmode=closed shadowrootclonable><span>shadow payload</span><template><b>inert payload</b></template></template><i>light</i></div>"#).unwrap();
        let source = document.get_element_by_id("host").unwrap();
        let root = document.shadow_root(source).unwrap();
        let count = document.len();
        assert!(clone_node(&mut document, root, true, usize::MAX).is_err());
        assert!(clone_node(&mut document, source, false, 1).is_err());
        assert_eq!(document.len(), count);
        let (clone, _) = clone_node(&mut document, source, false, usize::MAX).unwrap();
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
        assert!(clone_node(&mut document, source, false, usize::MAX).is_err());
        assert_eq!(document.len(), count);
        assert_eq!(document.text_content(root), "shadow payload");
    }

    #[test]
    fn rejected_clone_plan_preserves_arena_and_source() {
        let mut document = crate::parser::parse(b"<div id='source'><b>text</b></div>").unwrap();
        let source = document.get_element_by_id("source").unwrap();
        let before = document.dump();
        let count = document.len();
        assert!(clone_node(&mut document, source, true, 1).is_err());
        assert_eq!(document.len(), count);
        assert_eq!(document.dump(), before);
        while document.len() < crate::parser::MAX_NODES - 1 {
            document.create(NodeKind::Fragment);
        }
        let count = document.len();
        assert!(clone_node(&mut document, source, true, usize::MAX).is_err());
        assert_eq!(document.len(), count);
        assert_eq!(document.text_content(source), "text");
    }
}
