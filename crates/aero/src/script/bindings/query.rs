//! Selector queries and the filtered live-collection snapshots.
use super::native;
use crate::dom::{Document, NodeId};
use crate::script::host::Agent;
use crate::style::DomElement;
use aero_style::selector::{MatchContext, Selector, parse_selector_list_str};
use std::rc::Rc;

/// Parsed selector lists kept per realm; pages repeat the same few selectors.
const SELECTOR_CACHE: usize = 256;

impl Agent {
    pub(in crate::script) fn selectors(&mut self, text: &str) -> anyhow::Result<Rc<[Selector]>> {
        if let Some(selectors) = self.selectors.get(text) {
            return Ok(Rc::clone(selectors));
        }
        let selectors: Rc<[Selector]> = parse_selector_list_str(text)
            .ok_or_else(|| anyhow::anyhow!("unsupported or invalid selector"))?
            .into();
        if self.selectors.len() >= SELECTOR_CACHE {
            self.selectors.clear();
        }
        self.selectors
            .insert(text.to_owned(), Rc::clone(&selectors));
        Ok(selectors)
    }
}

/// Matching for a query on `node`, its scoping root (`:scope`; a document
/// or fragment has none, so `:scope` is `:root` there).
fn context(document: &Document, node: NodeId) -> MatchContext {
    MatchContext {
        quirks: matches!(document.quirks, html5ever::interface::QuirksMode::Quirks),
        scope: DomElement::new(document, node).map(|e| aero_style::Element::opaque(&e)),
    }
}

/// Descendants of `node` (exclusive) matching `selectors`, in tree order.
/// The id every match of a one-selector list must have (`#a`, `div#a.b`,
/// `.c #a`): the id index then finds the candidates. Quirks mode matches ids
/// case-insensitively, which the index does not.
fn subject_id<'s>(selectors: &'s [Selector], context: &MatchContext) -> Option<&'s str> {
    let [selector] = selectors else {
        return None;
    };
    if context.quirks || selector.pseudo_element.is_some() || selector.slotted.is_some() {
        return None;
    }
    selector
        .compounds
        .first()?
        .simples
        .iter()
        .find_map(|simple| match simple {
            aero_style::selector::Simple::Id(id) => Some(id.as_str()),
            _ => None,
        })
}

/// Past this many elements with the summary bits, a tree walk is cheaper.
const SUMMARY_CANDIDATES: usize = 128;

/// The attribute summary bits (`Document::elements_with_summary`) every match
/// of a one-selector list has: its subject's classes and attributes.
fn summary_bits(selectors: &[Selector], context: &MatchContext) -> Option<u128> {
    use aero_style::selector::{AttrOp, Simple};
    let [selector] = selectors else {
        return None;
    };
    if selector.pseudo_element.is_some() || selector.slotted.is_some() {
        return None;
    }
    let mut bits = 0;
    for simple in &selector.compounds.first()?.simples {
        match simple {
            Simple::Class(class) if !context.quirks => {
                bits |= crate::dom::summary_bit(2, class, "");
            }
            Simple::Attr {
                name,
                op,
                case_insensitive,
            } => {
                bits |= crate::dom::summary_bit(0, name, "");
                if let AttrOp::Equals(value) = op
                    && !case_insensitive
                {
                    bits |= crate::dom::summary_bit(1, name, value);
                }
            }
            _ => {}
        }
    }
    (bits != 0).then_some(bits)
}

/// Subtrees up to this many nodes are walked before the summary index (a
/// scan of the whole arena) is tried.
const WALK_BUDGET: usize = 1024;

fn select(document: &Document, node: NodeId, selectors: &[Selector], first: bool) -> Vec<NodeId> {
    let context = context(document, node);
    if let Some(id) = subject_id(selectors, &context)
        && let Some(found) = document.indexed_ids_under(node, id)
    {
        return found
            .filter(|&n| {
                DomElement::new(document, n).is_some_and(|e| selectors[0].matches(e, &context))
            })
            .into_iter()
            .collect();
    }
    if let Some(bits) = summary_bits(selectors, &context) {
        // Element and fragment contexts are usually small subtrees.
        if node != document.root
            && let Some(found) = walk(document, node, selectors, &context, first, WALK_BUDGET)
        {
            return found;
        }
        if let Some(candidates) = document.elements_with_summary(bits, SUMMARY_CANDIDATES) {
            let mut found: Vec<NodeId> = candidates
                .into_iter()
                .filter(|&n| {
                    document.is_descendant_of(n, node)
                        && DomElement::new(document, n)
                            .is_some_and(|e| selectors[0].matches(e, &context))
                })
                .collect();
            sort_tree_order(document, &mut found);
            if first {
                found.truncate(1);
            }
            return found;
        }
    }
    walk(document, node, selectors, &context, first, usize::MAX).unwrap_or_default()
}

/// The matches among `node`'s descendants in tree order, or None once more
/// than `budget` nodes were visited.
fn walk(
    document: &Document,
    node: NodeId,
    selectors: &[Selector],
    context: &MatchContext,
    first: bool,
    budget: usize,
) -> Option<Vec<NodeId>> {
    let mut matches = Vec::new();
    let mut visited = 0;
    // Preorder over the tree links, without a work list.
    let mut current = document.node(node).first_child;
    while let Some(id) = current {
        visited += 1;
        if visited > budget {
            return None;
        }
        let entry = document.node(id);
        if let Some(element) = DomElement::new(document, id)
            && selectors.iter().any(|s| s.matches(element, context))
        {
            matches.push(id);
            if first {
                break;
            }
        }
        current = entry.first_child.or_else(|| {
            let mut up = Some((id, entry));
            while let Some((at, at_entry)) = up {
                if at == node {
                    return None;
                }
                if let Some(next) = at_entry.next_sibling {
                    return Some(next);
                }
                up = at_entry
                    .parent
                    .filter(|&parent| parent != node)
                    .map(|parent| (parent, document.node(parent)));
            }
            None
        });
    }
    Some(matches)
}

/// Sorts nodes of one tree into tree order by their sibling-index paths
/// from the root, computed once per node.
fn sort_tree_order(document: &Document, nodes: &mut Vec<NodeId>) {
    if nodes.len() < 2 {
        return;
    }
    let mut keyed: Vec<(Vec<u32>, NodeId)> = nodes
        .iter()
        .map(|&n| {
            let mut path = Vec::new();
            let mut at = n;
            loop {
                let entry = document.node(at);
                let Some(parent) = entry.parent else { break };
                let mut index = 0;
                let mut sibling = entry.previous_sibling;
                while let Some(s) = sibling {
                    index += 1;
                    sibling = document.node(s).previous_sibling;
                }
                path.push(index);
                at = parent;
            }
            path.reverse();
            (path, n)
        })
        .collect();
    keyed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    nodes.clear();
    nodes.extend(keyed.into_iter().map(|(_, n)| n));
}

/// `matches` (only the node itself) or `closest` (inclusive ancestors).
fn closest_match(
    document: &Document,
    node: NodeId,
    selectors: &[Selector],
    only_self: bool,
) -> Option<NodeId> {
    let context = context(document, node);
    let mut candidate = Some(node);
    while let Some(current) = candidate {
        let element = DomElement::new(document, current)?;
        if selectors.iter().any(|s| s.matches(element, &context)) {
            return Some(current);
        }
        if only_self {
            return None;
        }
        candidate = document.node(current).parent;
    }
    None
}

native!(query, false, |ctx| {
    let node = ctx.node(0)?;
    let selectors = ctx.agent.selectors(&ctx.string(1)?)?;
    Ok(select(ctx.document, node, &selectors, true).pop())
});
native!(query_all, false, |ctx| {
    let node = ctx.node(0)?;
    let selectors = ctx.agent.selectors(&ctx.string(1)?)?;
    Ok(select(ctx.document, node, &selectors, false))
});
native!(matches, false, |ctx| {
    let node = ctx.node(0)?;
    let selectors = ctx.agent.selectors(&ctx.string(1)?)?;
    Ok(closest_match(ctx.document, node, &selectors, true).is_some())
});
native!(closest, false, |ctx| {
    let node = ctx.node(0)?;
    let selectors = ctx.agent.selectors(&ctx.string(1)?)?;
    Ok(closest_match(ctx.document, node, &selectors, false))
});
native!(collection, false, |ctx| {
    let node = ctx.node(0)?;
    let mode = ctx.string(1)?;
    let query = ctx.string(2)?;
    crate::script::collections::members(ctx.document, node, &mode, &query)
});
