//! Shadow trees share arena identities but never become ordinary host children.
//! Assignment is evaluated from the current native tree; no stale flat-tree
//! copies or implicit network/script work are retained by this layer.
use super::{Document, NodeId, NodeKind};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShadowMode {
    Open,
    Closed,
}
impl ShadowMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlotAssignment {
    Named,
    Manual,
}
impl SlotAssignment {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Named => "named",
            Self::Manual => "manual",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowOptions {
    pub mode: ShadowMode,
    pub delegates_focus: bool,
    pub serializable: bool,
    pub clonable: bool,
    pub slot_assignment: SlotAssignment,
}
impl Default for ShadowOptions {
    fn default() -> Self {
        Self {
            mode: ShadowMode::Open,
            delegates_focus: false,
            serializable: false,
            clonable: false,
            slot_assignment: SlotAssignment::Named,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowData {
    pub host: NodeId,
    pub options: ShadowOptions,
    pub declarative: bool,
}
#[derive(Default, Debug)]
pub(crate) struct ShadowTrees {
    hosts: aero_style::FxHashMap<NodeId, NodeId>,
    roots: aero_style::FxHashMap<NodeId, ShadowData>,
    manual_slots: aero_style::FxHashMap<NodeId, Vec<NodeId>>,
    manual_nodes: aero_style::FxHashMap<NodeId, NodeId>,
    pub(super) assignment_cache: aero_style::FxHashMap<NodeId, Vec<NodeId>>,
    pub(super) root_slots: aero_style::FxHashMap<NodeId, Vec<NodeId>>,
    pub(super) signals: Vec<NodeId>,
    pub(super) signal_set: aero_style::FxHashSet<NodeId>,
}

fn custom_name(name: &str) -> bool {
    !matches!(name,"annotation-xml"|"color-profile"|"font-face"|"font-face-src"|"font-face-uri"|"font-face-format"|"font-face-name"|"missing-glyph")
    && name.starts_with(|c:char|c.is_ascii_lowercase()) && name.contains('-')
    && name.chars().all(|c|matches!(c,'-'|'.'|'_'|'0'..='9'|'a'..='z'|'\u{B7}'|'\u{C0}'..='\u{D6}'|'\u{D8}'..='\u{F6}'|'\u{F8}'..='\u{37D}'|'\u{37F}'..='\u{1FFF}'|'\u{200C}'..='\u{200D}'|'\u{203F}'..='\u{2040}'|'\u{2070}'..='\u{218F}'|'\u{2C00}'..='\u{2FEF}'|'\u{3001}'..='\u{D7FF}'|'\u{F900}'..='\u{FDCF}'|'\u{FDF0}'..='\u{FFFD}'|'\u{10000}'..='\u{EFFFF}'))
}

impl Document {
    /// Renderer/internal access includes closed roots. Script exposure separately
    /// checks mode; an ordinary selector/tree walk never follows this relation.
    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.shadows.hosts.get(&host).copied()
    }
    pub fn shadow_data(&self, root: NodeId) -> Option<&ShadowData> {
        self.shadows.roots.get(&root)
    }
    pub fn tree_root(&self, mut node: NodeId) -> Option<NodeId> {
        while let Some(parent) = self.get(node)?.parent {
            node = parent;
        }
        Some(node)
    }
    pub fn shadow_including_parent(&self, node: NodeId) -> Option<NodeId> {
        self.get(node)?
            .parent
            .or_else(|| self.shadow_data(node).map(|data| data.host))
    }
    pub fn shadow_including_root(&self, mut node: NodeId) -> Option<NodeId> {
        self.get(node)?;
        while let Some(parent) = self.shadow_including_parent(node) {
            node = parent;
        }
        Some(node)
    }
    pub fn is_connected(&self, node: NodeId) -> bool {
        self.shadow_including_root(node) == Some(self.root)
    }

    fn valid_shadow_host(&self, host: NodeId) -> bool {
        let Some(NodeKind::Element(element)) = self.get(host).map(|node| &node.kind) else {
            return false;
        };
        element.name.ns == html5ever::ns!(html)
            && (custom_name(&element.name.local)
                || matches!(
                    &*element.name.local,
                    "article"
                        | "aside"
                        | "blockquote"
                        | "body"
                        | "div"
                        | "footer"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "header"
                        | "main"
                        | "nav"
                        | "p"
                        | "section"
                        | "span"
                ))
    }

    /// Validate before allocating. Reattaching to a same-mode declarative root
    /// clears its children but preserves the root identity and original options.
    pub fn attach_shadow(
        &mut self,
        host: NodeId,
        options: ShadowOptions,
    ) -> Result<NodeId, &'static str> {
        if !self.valid_shadow_host(host) {
            return Err("unsupported shadow host");
        }
        if let Some(root) = self.shadow_root(host) {
            let data = self.shadow_data(root).unwrap();
            if !data.declarative || data.options.mode != options.mode {
                return Err("shadow root already attached");
            }
            #[cfg(feature = "script")]
            self.replace_children_with_fragment(root, None)?;
            #[cfg(not(feature = "script"))]
            {
                let children: Vec<_> = self.children(root).collect();
                for child in children {
                    self.detach(child)?;
                }
            }
            self.shadows.roots.get_mut(&root).unwrap().declarative = false;
            return Ok(root);
        }
        let root = self.create(NodeKind::Fragment);
        self.attach_shadow_fragment(host, root, options, false)?;
        Ok(root)
    }

    /// The parser's uninserted template already owns this fragment. Reuse it so
    /// parser insertion continues into the actual root without copying a tree.
    pub(crate) fn attach_shadow_fragment(
        &mut self,
        host: NodeId,
        root: NodeId,
        options: ShadowOptions,
        declarative: bool,
    ) -> Result<(), &'static str> {
        if !self.valid_shadow_host(host) {
            return Err("unsupported shadow host");
        }
        if self.shadow_root(host).is_some() {
            return Err("shadow root already attached");
        }
        if self.shadow_data(root).is_some()
            || self.get(root).is_none_or(|node| {
                !matches!(node.kind, NodeKind::Fragment) || node.parent.is_some()
            })
        {
            return Err("invalid shadow fragment");
        }
        // This low-level reuse also guards a host that is already in the fragment.
        let mut ancestor = Some(host);
        while let Some(node) = ancestor {
            if node == root {
                return Err("shadow attachment would create a cycle");
            }
            ancestor = self.shadow_including_parent(node);
        }
        self.shadows.hosts.insert(host, root);
        // The host's flat subtree changes: stamping it makes kept styles and
        // layouts of the host and everything below it stale (the root and its
        // contents are new to the flat tree, so nothing of theirs is kept).
        self.get_mut(host);
        if !self.owners.is_empty() {
            let owner = self.owner_document(host).unwrap_or(self.root);
            self.adopt_into(root, owner);
        }
        self.shadows.roots.insert(
            root,
            ShadowData {
                host,
                options,
                declarative,
            },
        );
        self.refresh_slot_root(root);
        Ok(())
    }

    pub fn is_slot(&self, node: NodeId) -> bool {
        self.get(node).is_some_and(|node|matches!(&node.kind,NodeKind::Element(e) if e.name.ns==html5ever::ns!(html)&&&*e.name.local=="slot"))
    }
    fn slottable(&self, node: NodeId) -> bool {
        self.get(node)
            .is_some_and(|node| matches!(node.kind, NodeKind::Element(_) | NodeKind::Text(_)))
    }
    fn slot_name(&self, node: NodeId, attribute: &str) -> &str {
        match &self.node(node).kind {
            NodeKind::Element(e) => e.attr(attribute).unwrap_or(""),
            _ => "",
        }
    }
    fn first_named_slot(&self, root: NodeId, name: &str) -> Option<NodeId> {
        let mut pending: Vec<_> = self.children(root).collect();
        pending.reverse();
        while let Some(node) = pending.pop() {
            if self.is_slot(node) && self.slot_name(node, "name") == name {
                return Some(node);
            }
            let mut child = self.node(node).last_child;
            while let Some(node) = child {
                pending.push(node);
                child = self.node(node).previous_sibling;
            }
        }
        None
    }
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        if !self.slottable(node) {
            return None;
        }
        let host = self.node(node).parent?;
        let root = self.shadow_root(host)?;
        if self.shadow_data(root)?.options.slot_assignment == SlotAssignment::Manual {
            let slot = *self.shadows.manual_nodes.get(&node)?;
            return (self.tree_root(slot) == Some(root)).then_some(slot);
        }
        self.first_named_slot(root, self.slot_name(node, "slot"))
    }
    pub fn assigned_nodes(&self, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        if !self.is_slot(slot) {
            return Vec::new();
        }
        let Some(root) = self.tree_root(slot) else {
            return Vec::new();
        };
        let Some(data) = self.shadow_data(root) else {
            return Vec::new();
        };
        if flatten {
            return self.flattened_nodes(slot);
        }
        if data.options.slot_assignment == SlotAssignment::Manual {
            return self
                .shadows
                .manual_slots
                .get(&slot)
                .into_iter()
                .flatten()
                .copied()
                .filter(|node| self.node(*node).parent == Some(data.host))
                .collect();
        }
        let name = self.slot_name(slot, "name");
        if self.first_named_slot(root, name) != Some(slot) {
            return Vec::new();
        }
        self.children(data.host)
            .filter(|node| self.slottable(*node) && self.slot_name(*node, "slot") == name)
            .collect()
    }
    fn flattened_nodes(&self, slot: NodeId) -> Vec<NodeId> {
        let mut result = Vec::new();
        let mut pending = vec![slot];
        let mut visited = HashSet::new();
        while let Some(node) = pending.pop() {
            if self.is_slot(node)
                && self
                    .tree_root(node)
                    .is_some_and(|root| self.shadow_data(root).is_some())
            {
                if !visited.insert(node) {
                    continue;
                }
                let mut nodes = self.assigned_nodes(node, false);
                if nodes.is_empty() {
                    nodes = self
                        .children(node)
                        .filter(|node| self.slottable(*node))
                        .collect();
                }
                pending.extend(nodes.into_iter().rev());
            } else {
                result.push(node);
            }
        }
        result
    }
    /// Manual lists are ordered sets and a node belongs to at most one manual
    /// slot, even if it is temporarily detached or the slot changes roots.
    pub fn assign_slot(&mut self, slot: NodeId, nodes: &[NodeId]) -> Result<(), &'static str> {
        if !self.is_slot(slot) {
            return Err("not a slot");
        }
        if nodes.iter().any(|node| !self.slottable(*node)) {
            return Err("not a slottable");
        }
        // The flat tree changes: styles and layout are stale.
        self.touch_flat_tree();
        let mut seen = HashSet::new();
        let nodes: Vec<_> = nodes
            .iter()
            .copied()
            .filter(|node| seen.insert(*node))
            .collect();
        let mut roots = Vec::new();
        for previous in nodes
            .iter()
            .filter_map(|node| self.shadows.manual_nodes.get(node))
            .copied()
            .chain(std::iter::once(slot))
        {
            if let Some(root) = self
                .tree_root(previous)
                .filter(|root| self.shadow_data(*root).is_some())
                && !roots.contains(&root)
            {
                roots.push(root);
            }
        }
        if let Some(old) = self.shadows.manual_slots.remove(&slot) {
            for node in old {
                self.shadows.manual_nodes.remove(&node);
            }
        }
        for node in &nodes {
            if let Some(old) = self.shadows.manual_nodes.insert(*node, slot)
                && let Some(list) = self.shadows.manual_slots.get_mut(&old)
            {
                list.retain(|old_node| old_node != node);
            }
        }
        if !nodes.is_empty() {
            self.shadows.manual_slots.insert(slot, nodes);
        }
        for root in roots {
            self.refresh_slot_root(root);
        }
        Ok(())
    }
    /// Whether any element has a shadow root (style and layout skip their
    /// flat-tree work otherwise).
    /// Drops the shadow bookkeeping of a node being freed (a host, a shadow
    /// root, a slot or a manually assigned node).
    pub(super) fn forget_shadow_state(&mut self, id: NodeId) {
        let s = &mut self.shadows;
        if s.hosts.is_empty() && s.manual_nodes.is_empty() && s.assignment_cache.is_empty() {
            return;
        }
        s.hosts.remove(&id);
        s.roots.remove(&id);
        s.root_slots.remove(&id);
        s.assignment_cache.remove(&id);
        if let Some(nodes) = s.manual_slots.remove(&id) {
            for node in nodes {
                if s.manual_nodes.get(&node) == Some(&id) {
                    s.manual_nodes.remove(&node);
                }
            }
        }
        if let Some(slot) = s.manual_nodes.remove(&id)
            && let Some(list) = s.manual_slots.get_mut(&slot)
        {
            list.retain(|node| *node != id);
        }
    }
    pub fn has_shadow_trees(&self) -> bool {
        !self.shadows.hosts.is_empty()
    }
    /// Every slot of shadow root `root` in tree order with the nodes assigned to
    /// it, computed in one pass (`assigned_nodes` per slot walks the whole tree).
    pub fn slot_assignments(&self, root: NodeId) -> Vec<(NodeId, Vec<NodeId>)> {
        let Some(data) = self.shadow_data(root).copied() else {
            return Vec::new();
        };
        let mut slots: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        let mut pending: Vec<_> = self.children(root).collect();
        pending.reverse();
        while let Some(node) = pending.pop() {
            if self.is_slot(node) {
                slots.push((node, Vec::new()));
            }
            let mut child = self.node(node).last_child;
            while let Some(node) = child {
                pending.push(node);
                child = self.node(node).previous_sibling;
            }
        }
        if data.options.slot_assignment == SlotAssignment::Manual {
            for (slot, nodes) in &mut slots {
                *nodes = self.assigned_nodes(*slot, false);
            }
            return slots;
        }
        let mut first: HashMap<&str, usize> = HashMap::new();
        for (i, (slot, _)) in slots.iter().enumerate() {
            first.entry(self.slot_name(*slot, "name")).or_insert(i);
        }
        for node in self.children(data.host) {
            if self.slottable(node)
                && let Some(&i) = first.get(self.slot_name(node, "slot"))
            {
                slots[i].1.push(node);
            }
        }
        slots
    }
    /// The parent of `node` in the flat tree: the assigned slot of a slotted node,
    /// the host of a shadow root's child, else the tree parent. `None` for nodes
    /// outside the flat tree (host children assigned to no slot) and roots.
    pub fn flat_parent(&self, node: NodeId) -> Option<NodeId> {
        let parent = self.get(node)?.parent?;
        if self.shadow_root(parent).is_some() {
            return self.assigned_slot(node);
        }
        if let Some(data) = self.shadow_data(parent) {
            return Some(data.host);
        }
        Some(parent)
    }
    /// Flat child input for style/layout integration. Slot fallback is ordinary
    /// children (including non-slottable nodes); assignment replaces fallback.
    pub fn flat_children(&self, node: NodeId) -> Vec<NodeId> {
        if let Some(root) = self.shadow_root(node) {
            return self.children(root).collect();
        }
        if self.is_slot(node)
            && self
                .tree_root(node)
                .is_some_and(|root| self.shadow_data(root).is_some())
        {
            let assigned = self.assigned_nodes(node, false);
            if !assigned.is_empty() {
                return assigned;
            }
        }
        self.children(node).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn element(doc: &mut Document, parent: NodeId, tag: &str) -> NodeId {
        let node = doc.create_html_element(tag).unwrap();
        doc.append(parent, node).unwrap();
        node
    }

    #[test]
    fn roots_preserve_ordinary_tree_boundaries_connectivity_and_cycle_safety() {
        let mut doc =
            crate::parser::parse(b"<!doctype html><div id=host><b id=light>light</b></div>")
                .unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let light = doc.get_element_by_id("light").unwrap();
        let root = doc.attach_shadow(host, ShadowOptions::default()).unwrap();
        let inner = element(&mut doc, root, "div");
        doc.set_attribute(inner, "id", "hidden").unwrap();
        let nested = doc
            .attach_shadow(
                inner,
                ShadowOptions {
                    mode: ShadowMode::Closed,
                    ..Default::default()
                },
            )
            .unwrap();
        let deep = element(&mut doc, nested, "b");
        assert_eq!(doc.node(root).parent, None);
        assert_eq!(doc.children(host).collect::<Vec<_>>(), [light]);
        assert_eq!(doc.tree_root(deep), Some(nested));
        assert_eq!(doc.shadow_including_root(deep), Some(doc.root));
        assert!(doc.is_connected(root) && doc.is_connected(deep));
        assert_eq!(doc.get_element_by_id("hidden"), None);
        let before = doc.dump();
        let count = doc.len();
        assert!(doc.attach_shadow(host, Default::default()).is_err());
        assert_eq!(doc.len(), count);
        assert!(doc.append(nested, host).is_err());
        assert!(doc.append(deep, root).is_err());
        assert_eq!(doc.dump(), before);
        doc.detach(host).unwrap();
        assert!(!doc.is_connected(root) && !doc.is_connected(deep));
        assert_eq!(doc.shadow_including_root(deep), Some(host));
        assert_eq!(doc.shadow_root(host), Some(root));
        doc.append(doc.root, host).unwrap();
        assert!(doc.is_connected(deep));
        assert_eq!(doc.flat_children(host), [inner]);
    }

    #[test]
    fn named_assignment_is_ordered_live_case_sensitive_and_uses_first_slot() {
        let mut doc=crate::parser::parse(b"<div id=host>text<b slot=a>A</b><!--not slottable--><i slot=a>B</i><em slot=A>upper</em></div>").unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let light: Vec<_> = doc.children(host).collect();
        let root = doc.attach_shadow(host, Default::default()).unwrap();
        let default = element(&mut doc, root, "slot");
        let wrapper = element(&mut doc, root, "div");
        let first = element(&mut doc, wrapper, "slot");
        doc.set_attribute(first, "name", "a").unwrap();
        let duplicate = element(&mut doc, root, "slot");
        doc.set_attribute(duplicate, "name", "a").unwrap();
        let fallback = element(&mut doc, duplicate, "b");
        assert_eq!(doc.assigned_nodes(default, false), [light[0]]);
        assert_eq!(doc.assigned_nodes(first, false), [light[1], light[3]]);
        assert_eq!(doc.assigned_nodes(duplicate, false), []);
        assert_eq!(doc.assigned_nodes(duplicate, true), [fallback]);
        assert_eq!(doc.assigned_slot(light[2]), None);
        assert_eq!(doc.assigned_slot(light[4]), None);
        assert_eq!(doc.assigned_slot(light[1]), Some(first));
        doc.set_attribute(first, "name", "other").unwrap();
        assert_eq!(doc.assigned_slot(light[1]), Some(duplicate));
        doc.set_attribute(light[4], "slot", "a").unwrap();
        assert_eq!(
            doc.assigned_nodes(duplicate, false),
            [light[1], light[3], light[4]]
        );
        doc.insert_before(root, first, Some(duplicate)).unwrap();
        doc.set_attribute(first, "name", "a").unwrap();
        doc.detach(light[1]).unwrap();
        assert_eq!(doc.assigned_nodes(first, false), [light[3], light[4]]);
        assert_eq!(doc.assigned_slot(light[1]), None);
        doc.insert_before(host, light[1], Some(light[3])).unwrap();
        assert_eq!(
            doc.assigned_nodes(first, false),
            [light[1], light[3], light[4]]
        );
        let ordinary = element(&mut doc, host, "slot");
        element(&mut doc, ordinary, "b");
        assert!(doc.assigned_nodes(ordinary, true).is_empty());
    }

    #[test]
    fn manual_assignment_keeps_ordered_sets_reassigns_and_waits_for_host_membership() {
        let mut doc = Document::new();
        let host = doc.create_html_element("div").unwrap();
        let a = element(&mut doc, host, "b");
        let b = element(&mut doc, host, "i");
        let c = doc.create(NodeKind::Text("later".into()));
        let root = doc
            .attach_shadow(
                host,
                ShadowOptions {
                    slot_assignment: SlotAssignment::Manual,
                    ..Default::default()
                },
            )
            .unwrap();
        let one = element(&mut doc, root, "slot");
        let two = element(&mut doc, root, "slot");
        assert_eq!(doc.assigned_slot(a), None);
        doc.assign_slot(one, &[b, a, b, c]).unwrap();
        assert_eq!(doc.assigned_nodes(one, false), [b, a]);
        assert_eq!(doc.assigned_slot(a), Some(one));
        doc.assign_slot(two, &[a]).unwrap();
        assert_eq!(doc.assigned_nodes(one, false), [b]);
        assert_eq!(doc.assigned_slot(a), Some(two));
        doc.append(host, c).unwrap();
        assert_eq!(doc.assigned_nodes(one, false), [b, c]);
        doc.detach(one).unwrap();
        assert_eq!(doc.assigned_slot(b), None);
        doc.append(root, one).unwrap();
        assert_eq!(doc.assigned_slot(b), Some(one));
        let bad = doc.create(NodeKind::Comment("bad".into()));
        assert!(doc.assign_slot(one, &[a, bad]).is_err());
        assert_eq!(doc.assigned_nodes(one, false), [b, c]);
        doc.assign_slot(one, &[]).unwrap();
        assert_eq!(doc.assigned_slot(b), None);
    }

    #[test]
    fn fallback_flattening_expands_nested_slots_without_recursion() {
        let mut doc = Document::new();
        let host = doc.create_html_element("div").unwrap();
        let root = doc.attach_shadow(host, Default::default()).unwrap();
        let first = element(&mut doc, root, "slot");
        let mut parent = first;
        for _ in 0..2000 {
            parent = element(&mut doc, parent, "slot");
        }
        let text = doc.create(NodeKind::Text("deep".into()));
        doc.append(parent, text).unwrap();
        assert_eq!(doc.assigned_nodes(first, true), [text]);
        assert_eq!(
            doc.flat_children(first),
            doc.children(first).collect::<Vec<_>>()
        );
    }

    #[test]
    fn observers_do_not_cross_roots_and_declarative_reuse_preserves_identity_and_options() {
        use crate::dom::mutation::ObserverOptions;
        let mut doc=crate::parser::parse(b"<div id=host><template shadowrootmode=open shadowrootdelegatesfocus shadowrootclonable><b>old</b></template><p>light</p></div>").unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let root = doc.shadow_root(host).unwrap();
        let old = doc.node(root).first_child.unwrap();
        doc.observers
            .observe(
                1,
                host,
                ObserverOptions {
                    child_list: true,
                    attributes: true,
                    subtree: true,
                    ..Default::default()
                },
            )
            .unwrap();
        doc.observers
            .observe(
                2,
                root,
                ObserverOptions {
                    child_list: true,
                    attributes: true,
                    subtree: true,
                    ..Default::default()
                },
            )
            .unwrap();
        doc.set_attribute(old, "class", "changed").unwrap();
        assert!(doc.observers.take_records(1).is_empty());
        assert_eq!(doc.observers.take_records(2).len(), 1);
        let count = doc.len();
        assert!(
            doc.attach_shadow(
                host,
                ShadowOptions {
                    mode: ShadowMode::Closed,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert_eq!(doc.node(root).first_child, Some(old));
        assert!(doc.shadow_data(root).unwrap().declarative);
        let reused = doc.attach_shadow(host, Default::default()).unwrap();
        assert_eq!(root, reused);
        assert_eq!(doc.len(), count);
        assert!(doc.children(root).next().is_none());
        assert_eq!(doc.node(old).parent, None);
        let data = doc.shadow_data(root).unwrap();
        assert!(!data.declarative && data.options.delegates_focus && data.options.clonable);
        assert!(doc.observers.take_records(1).is_empty());
        assert_eq!(doc.observers.take_records(2).len(), 1);
        assert!(doc.attach_shadow(host, Default::default()).is_err());
    }
}
