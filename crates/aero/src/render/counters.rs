//! CSS counters (CSS Lists 3 §4, CSS 2 §12.4): `counter-reset`, `counter-increment`
//! and `counter-set` evaluated in tree order, producing the text of `counter()` and
//! `counters()` in `::before`/`::after` content.
use crate::dom::{Document, NodeId};
use crate::style::{DomElement, StyledDocument};
use aero_style::{ComputedStyle, Content, ContentItem, ListStyleType, PseudoElement};
use std::collections::HashMap;
use std::sync::Arc;

/// Counter texts of each pseudo-element, in the order its `content` uses them.
pub(super) type CounterTexts = HashMap<(NodeId, PseudoElement), Vec<String>>;

/// One counter instance: the element whose children (and so whose resetting child's
/// following siblings) are its scope, and its value.
struct Instance {
    scope: NodeId,
    value: i64,
}

#[derive(Default)]
struct Counters {
    by_name: HashMap<Arc<str>, Vec<Instance>>,
}

impl Counters {
    /// Applies an element's (or pseudo-element's) counter properties; new instances
    /// are scoped to `scope`, the parent of the box that creates them.
    fn apply(&mut self, style: &ComputedStyle, scope: NodeId) {
        for (name, value) in style.counter_reset.iter() {
            let stack = self.by_name.entry(name.clone()).or_default();
            // A sibling's earlier instance is replaced rather than nested.
            if stack.last().is_some_and(|i| i.scope == scope) {
                stack.pop();
            }
            stack.push(Instance {
                scope,
                value: *value as i64,
            });
        }
        for (name, value) in style.counter_increment.iter() {
            self.innermost(name, scope).value += *value as i64;
        }
        for (name, value) in style.counter_set.iter() {
            self.innermost(name, scope).value = *value as i64;
        }
    }

    /// The innermost instance of `name`, instantiating one at 0 if there is none.
    fn innermost(&mut self, name: &Arc<str>, scope: NodeId) -> &mut Instance {
        let stack = self.by_name.entry(name.clone()).or_default();
        if stack.is_empty() {
            stack.push(Instance { scope, value: 0 });
        }
        stack.last_mut().expect("just ensured")
    }

    /// Ends the scopes of instances created by `scope`'s children.
    fn leave(&mut self, scope: NodeId) {
        for stack in self.by_name.values_mut() {
            while stack.last().is_some_and(|i| i.scope == scope) {
                stack.pop();
            }
        }
    }

    fn texts(&mut self, content: &Content, scope: NodeId) -> Vec<String> {
        let Content::Items(items) = content else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in items {
            match item {
                ContentItem::Counter { name, style } => {
                    let name: Arc<str> = name.as_str().into();
                    let value = self.innermost(&name, scope).value;
                    out.push(format_counter(value, *style));
                }
                ContentItem::Counters {
                    name,
                    separator,
                    style,
                } => {
                    let name: Arc<str> = name.as_str().into();
                    self.innermost(&name, scope);
                    let values: Vec<String> = self.by_name[&name]
                        .iter()
                        .map(|i| format_counter(i.value, *style))
                        .collect();
                    out.push(values.join(separator));
                }
                _ => {}
            }
        }
        out
    }
}

fn format_counter(value: i64, style: ListStyleType) -> String {
    match style {
        ListStyleType::None => String::new(),
        ListStyleType::Disc => "\u{2022}".into(),
        ListStyleType::Circle => "\u{25E6}".into(),
        ListStyleType::Square => "\u{25AA}".into(),
        ListStyleType::DisclosureOpen => "\u{25BE}".into(),
        ListStyleType::DisclosureClosed => "\u{25B8}".into(),
        style => super::layout::ordinal_text(style, value),
    }
}

fn uses_counters(style: &ComputedStyle) -> bool {
    !style.counter_reset.is_empty()
        || !style.counter_increment.is_empty()
        || !style.counter_set.is_empty()
}

/// Walks the document in tree order and records the counter texts of every
/// pseudo-element whose `content` uses `counter()` or `counters()`.
pub(super) fn compute(doc: &Document, styled: &StyledDocument<'_>) -> CounterTexts {
    let mut texts = CounterTexts::new();
    let any = styled.tree.styles.values().any(|s| uses_counters(s))
        || styled.tree.pseudo_styles.values().any(|s| {
            uses_counters(s)
                || matches!(&*s.content, Content::Items(items) if items.iter().any(|i| {
                    matches!(i, ContentItem::Counter { .. } | ContentItem::Counters { .. })
                }))
        });
    if !any {
        return texts;
    }
    let mut counters = Counters::default();
    enum Step {
        Enter(NodeId, NodeId),
        Leave(NodeId),
    }
    let mut steps = vec![Step::Enter(doc.root, doc.root)];
    while let Some(step) = steps.pop() {
        let (id, parent) = match step {
            Step::Enter(id, parent) => (id, parent),
            Step::Leave(id) => {
                if let Some(e) = DomElement::new(doc, id)
                    && let Some(after) = styled.tree.pseudo_styles.get(&(e, PseudoElement::After))
                {
                    counters.apply(after, id);
                    let t = counters.texts(&after.content, id);
                    if !t.is_empty() {
                        texts.insert((id, PseudoElement::After), t);
                    }
                }
                counters.leave(id);
                continue;
            }
        };
        let element = DomElement::new(doc, id);
        let style = element.and_then(|e| styled.tree.get(e));
        if element.is_some() && style.is_none() {
            continue; // display: none subtrees and non-rendered elements.
        }
        if let (Some(e), Some(style)) = (element, style) {
            if style.display == aero_style::Display::None {
                continue;
            }
            counters.apply(style, parent);
            if let Some(before) = styled.tree.pseudo_styles.get(&(e, PseudoElement::Before)) {
                counters.apply(before, id);
                let t = counters.texts(&before.content, id);
                if !t.is_empty() {
                    texts.insert((id, PseudoElement::Before), t);
                }
            }
        }
        steps.push(Step::Leave(id));
        // Children in reverse so the first child is entered first; in flat-tree
        // order when shadow trees exist.
        if doc.has_shadow_trees() {
            for c in doc.flat_children(id).into_iter().rev() {
                steps.push(Step::Enter(c, id));
            }
            continue;
        }
        let mut child = doc.node(id).last_child;
        while let Some(c) = child {
            steps.push(Step::Enter(c, id));
            child = doc.node(c).previous_sibling;
        }
    }
    texts
}
