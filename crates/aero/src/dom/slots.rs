//! Incremental assignment comparisons signal an ordered, document-owned queue.
//! Roots are refreshed only when their children/names/manual lists can change.
use super::{Document, NodeId, NodeKind, shadow::SlotAssignment};
use std::collections::HashMap;
impl Document {
    pub(crate) fn signal_slot(&mut self, slot: NodeId) {
        if self.shadows.signal_set.insert(slot) {
            self.shadows.signals.push(slot);
        }
    }
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn slots_pending(&self) -> bool {
        !self.shadows.signals.is_empty()
    }
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn take_signal_slots(&mut self) -> Vec<NodeId> {
        self.shadows.signal_set.clear();
        std::mem::take(&mut self.shadows.signals)
    }
    fn update_slot_assignment(&mut self, slot: NodeId, assigned: Vec<NodeId>) {
        let old = self
            .shadows
            .assignment_cache
            .remove(&slot)
            .unwrap_or_default();
        if old != assigned {
            self.signal_slot(slot);
        }
        if !assigned.is_empty() {
            self.shadows.assignment_cache.insert(slot, assigned);
        }
    }
    /// Whether some slot of shadow root `root` has assigned nodes (the
    /// host's light children, which then sit in the slot's flat subtree).
    pub(crate) fn has_assigned_slots(&self, root: NodeId) -> bool {
        self.shadows.root_slots.contains_key(&root)
    }
    pub(crate) fn refresh_slot_root(&mut self, root: NodeId) {
        let Some(data) = self.shadow_data(root).copied() else {
            return;
        };
        if !self.children(data.host).any(|node| {
            matches!(
                self.node(node).kind,
                NodeKind::Element(_) | NodeKind::Text(_)
            )
        }) {
            if let Some(previous) = self.shadows.root_slots.remove(&root) {
                for slot in previous {
                    self.update_slot_assignment(slot, Vec::new());
                }
            }
            return;
        }
        let mut slots = Vec::new();
        let mut pending: Vec<_> = self.children(root).collect();
        pending.reverse();
        while let Some(node) = pending.pop() {
            if self.is_slot(node) {
                slots.push(node);
            }
            let mut child = self.node(node).last_child;
            while let Some(node) = child {
                pending.push(node);
                child = self.node(node).previous_sibling;
            }
        }
        let mut assigned: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        if data.options.slot_assignment == SlotAssignment::Named {
            let mut names = HashMap::new();
            for slot in &slots {
                let NodeKind::Element(element) = &self.node(*slot).kind else {
                    unreachable!()
                };
                names
                    .entry(element.attr("name").unwrap_or(""))
                    .or_insert(*slot);
            }
            for node in self.children(data.host) {
                let name = match &self.node(node).kind {
                    NodeKind::Element(element) => element.attr("slot").unwrap_or(""),
                    NodeKind::Text(_) => "",
                    _ => continue,
                };
                if let Some(slot) = names.get(name) {
                    assigned.entry(*slot).or_default().push(node);
                }
            }
        } else {
            for slot in &slots {
                let nodes = self.assigned_nodes(*slot, false);
                if !nodes.is_empty() {
                    assigned.insert(*slot, nodes);
                }
            }
        }
        if let Some(previous) = self.shadows.root_slots.remove(&root) {
            for slot in previous {
                if !assigned.contains_key(&slot) {
                    self.update_slot_assignment(slot, Vec::new());
                }
            }
        }
        for slot in &slots {
            self.update_slot_assignment(*slot, assigned.remove(slot).unwrap_or_default());
        }
        let assigned_slots: Vec<_> = slots
            .into_iter()
            .filter(|slot| self.shadows.assignment_cache.contains_key(slot))
            .collect();
        if !assigned_slots.is_empty() {
            self.shadows.root_slots.insert(root, assigned_slots);
        }
    }
    pub(crate) fn slot_children_changed(&mut self, parent: NodeId, changed: NodeId) {
        if !self.has_shadow_trees() {
            return;
        }
        if let Some(root) = self.shadow_root(parent) {
            self.refresh_slot_root(root);
        }
        if let Some(root) = self
            .tree_root(parent)
            .filter(|root| self.shadow_data(*root).is_some())
        {
            if self.is_slot(parent) && self.assigned_nodes(parent, false).is_empty() {
                self.signal_slot(parent);
            }
            // Non-slot subtrees cannot change which slots receive host children.
            // Fallback changes still signal directly, even with no assignment.
            let mut pending = vec![changed];
            while let Some(node) = pending.pop() {
                if self.is_slot(node) {
                    self.refresh_slot_root(root);
                    break;
                }
                pending.extend(self.children(node));
            }
        }
    }
    #[cfg(feature = "script")]
    pub(crate) fn slot_children_changed_batch(&mut self, parent: NodeId, changed: &[NodeId]) {
        if !self.has_shadow_trees() || changed.is_empty() {
            return;
        }
        if let Some(root) = self.shadow_root(parent) {
            self.refresh_slot_root(root);
        }
        if let Some(root) = self
            .tree_root(parent)
            .filter(|root| self.shadow_data(*root).is_some())
        {
            if self.is_slot(parent) && self.assigned_nodes(parent, false).is_empty() {
                self.signal_slot(parent);
            }
            let mut pending: Vec<NodeId> = changed.to_vec();
            while let Some(node) = pending.pop() {
                if self.is_slot(node) {
                    self.refresh_slot_root(root);
                    break;
                }
                pending.extend(self.children(node));
            }
        }
    }
    pub(crate) fn slot_attribute_changed(
        &mut self,
        node: NodeId,
        name: &str,
        previous_slot: Option<NodeId>,
    ) {
        if name == "slot" {
            if let Some(slot) = previous_slot {
                self.update_slot_assignment(slot, self.assigned_nodes(slot, false));
            }
            if let Some(root) = self
                .node(node)
                .parent
                .and_then(|parent| self.shadow_root(parent))
            {
                self.refresh_slot_root(root);
            }
        } else if name == "name"
            && self.is_slot(node)
            && let Some(root) = self.tree_root(node)
        {
            self.refresh_slot_root(root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signals_are_ordered_deduplicated_and_include_fallback_and_detached_slots() {
        let mut doc = crate::parser::parse(b"<div id=host><b id=light></b></div>").unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let light = doc.get_element_by_id("light").unwrap();
        let root = doc.attach_shadow(host, Default::default()).unwrap();
        let a = doc.create_html_element("slot").unwrap();
        doc.append(root, a).unwrap();
        let b = doc.create_html_element("slot").unwrap();
        doc.set_attribute(b, "name", "b").unwrap();
        doc.append(root, b).unwrap();
        assert_eq!(doc.take_signal_slots(), [a]);
        doc.set_attribute(light, "slot", "b").unwrap();
        doc.set_attribute(light, "slot", "b").unwrap();
        assert_eq!(doc.take_signal_slots(), [a, b]);
        assert!(!doc.slots_pending());
        let fallback = doc.create_html_element("i").unwrap();
        doc.append(a, fallback).unwrap();
        doc.set_text_content(fallback, "no list change").unwrap();
        assert_eq!(doc.take_signal_slots(), [a]);
        doc.detach(fallback).unwrap();
        assert_eq!(doc.take_signal_slots(), [a]);
        // DOM insert/remove signals an empty slot for any direct child kind.
        // Chrome currently differs for comments; do not narrow the native rule.
        let comment = doc.create(NodeKind::Comment("fallback".into()));
        doc.append(a, comment).unwrap();
        assert_eq!(doc.take_signal_slots(), [a]);
        doc.set_text_content(comment, "character data").unwrap();
        assert!(!doc.slots_pending());
        doc.detach(comment).unwrap();
        assert_eq!(doc.take_signal_slots(), [a]);
        doc.detach(b).unwrap();
        assert_eq!(doc.take_signal_slots(), [b]);
        assert!(doc.assigned_nodes(b, false).is_empty());
        doc.append(root, b).unwrap();
        assert_eq!(doc.take_signal_slots(), [b]);
        let no_shadow = doc.create_html_element("slot").unwrap();
        let text = doc.create(NodeKind::Text("ordinary".into()));
        doc.append(no_shadow, text).unwrap();
        assert!(!doc.slots_pending());
    }
    #[test]
    fn manual_signals_compare_actual_host_membership_and_include_cross_root_transfer() {
        let mut doc = crate::parser::parse(b"<div id=one></div><div id=two></div>").unwrap();
        let host = doc.get_element_by_id("one").unwrap();
        let other = doc.get_element_by_id("two").unwrap();
        let options = super::super::shadow::ShadowOptions {
            slot_assignment: SlotAssignment::Manual,
            ..Default::default()
        };
        let root = doc.attach_shadow(host, options).unwrap();
        let other_root = doc.attach_shadow(other, options).unwrap();
        let slot = doc.create_html_element("slot").unwrap();
        doc.append(root, slot).unwrap();
        let other_slot = doc.create_html_element("slot").unwrap();
        doc.append(other_root, other_slot).unwrap();
        let node = doc.create_html_element("b").unwrap();
        doc.assign_slot(slot, &[node]).unwrap();
        assert!(!doc.slots_pending());
        doc.append(host, node).unwrap();
        assert_eq!(doc.take_signal_slots(), [slot]);
        doc.assign_slot(other_slot, &[node]).unwrap();
        assert_eq!(doc.take_signal_slots(), [slot]);
        doc.append(other, node).unwrap();
        assert_eq!(doc.take_signal_slots(), [other_slot]);
        doc.assign_slot(other_slot, &[node, node]).unwrap();
        assert!(!doc.slots_pending());
        doc.assign_slot(other_slot, &[]).unwrap();
        assert_eq!(doc.take_signal_slots(), [other_slot]);
    }
}
