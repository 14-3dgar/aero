//! Immutable event paths use actual slot/host edges, never public JS getters.
//! Related/touch targets and activation require their own event interfaces.
use super::{Document, NodeId, shadow::ShadowMode};

#[derive(Debug)]
pub(crate) struct PathEntry {
    /// None represents the associated Window after the Document.
    pub invocation: Option<NodeId>,
    pub target: NodeId,
    pub at_target: bool,
    pub root_closed: bool,
    pub slot_closed: bool,
}
pub(crate) struct EventPath {
    pub entries: Vec<PathEntry>,
    pub clear_target: bool,
}
impl Document {
    pub(crate) fn event_path(&self, origin: NodeId, composed: bool, kind: &str) -> EventPath {
        let origin_root = self.tree_root(origin).expect("owned event target");
        let mut target = origin;
        let mut node = origin;
        let mut at_target = true;
        let mut slot_closed = false;
        let mut entries = Vec::new();
        loop {
            let shadow = self.shadow_data(node);
            entries.push(PathEntry {
                invocation: Some(node),
                target,
                at_target,
                slot_closed,
                root_closed: shadow.is_some_and(|data| data.options.mode == ShadowMode::Closed),
            });
            at_target = false;
            slot_closed = false;
            if let Some(slot) = self.assigned_slot(node) {
                slot_closed = self
                    .tree_root(slot)
                    .and_then(|root| self.shadow_data(root))
                    .is_some_and(|data| data.options.mode == ShadowMode::Closed);
                node = slot;
            } else if let Some(data) = shadow {
                if !composed && origin_root == node {
                    break;
                }
                // Only exiting the adjusted target's own tree changes target.
                // Light DOM targets visiting a slot keep their original target.
                if self.tree_root(target) == Some(node) {
                    target = data.host;
                    at_target = true;
                }
                node = data.host;
            } else if let Some(parent) = self.node(node).parent {
                node = parent;
            } else {
                // Only the arena's root document has a browsing context (a
                // Window); DOMParser-style documents end the path.
                if node == self.root && kind != "load" {
                    entries.push(PathEntry {
                        invocation: None,
                        target,
                        at_target: false,
                        root_closed: false,
                        slot_closed: false,
                    });
                }
                break;
            }
        }
        EventPath {
            clear_target: self
                .tree_root(target)
                .is_some_and(|root| self.shadow_data(root).is_some()),
            entries,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::shadow::ShadowOptions;
    #[test]
    fn nested_paths_retarget_only_at_hosts_and_stay_owned_after_mutation() {
        let mut doc = crate::parser::parse(b"<div id=host></div>").unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let outer = doc.attach_shadow(host, ShadowOptions::default()).unwrap();
        let nested = doc.create_html_element("div").unwrap();
        doc.append(outer, nested).unwrap();
        let inner = doc
            .attach_shadow(
                nested,
                ShadowOptions {
                    mode: ShadowMode::Closed,
                    ..Default::default()
                },
            )
            .unwrap();
        let target = doc.create_html_element("b").unwrap();
        doc.append(inner, target).unwrap();
        let path = doc.event_path(target, true, "probe");
        assert_eq!(
            path.entries[..5]
                .iter()
                .map(|entry| entry.invocation.unwrap())
                .collect::<Vec<_>>(),
            [target, inner, nested, outer, host]
        );
        assert_eq!(
            path.entries[..5]
                .iter()
                .map(|entry| entry.target)
                .collect::<Vec<_>>(),
            [target, target, nested, nested, host]
        );
        assert_eq!(
            path.entries[..5]
                .iter()
                .map(|entry| entry.at_target)
                .collect::<Vec<_>>(),
            [true, false, true, false, true]
        );
        assert!(path.entries[1].root_closed);
        assert!(!path.clear_target);
        let scoped = doc.event_path(target, false, "probe");
        assert_eq!(scoped.entries.len(), 2);
        assert!(scoped.clear_target);
        doc.detach(nested).unwrap();
        assert_eq!(path.entries[4].invocation, Some(host));
        let detached = doc.event_path(target, true, "probe");
        assert_eq!(detached.entries.len(), 3);
        assert_eq!(detached.entries[2].target, nested);
    }
    #[test]
    fn slotted_light_events_cross_closed_roots_even_without_composed() {
        let mut doc = crate::parser::parse(b"<div id=host><b id=light></b></div>").unwrap();
        let host = doc.get_element_by_id("host").unwrap();
        let light = doc.get_element_by_id("light").unwrap();
        let root = doc
            .attach_shadow(
                host,
                ShadowOptions {
                    mode: ShadowMode::Closed,
                    ..Default::default()
                },
            )
            .unwrap();
        let slot = doc.create_html_element("slot").unwrap();
        doc.append(root, slot).unwrap();
        let path = doc.event_path(light, false, "probe");
        assert_eq!(
            path.entries[..4]
                .iter()
                .map(|entry| entry.invocation.unwrap())
                .collect::<Vec<_>>(),
            [light, slot, root, host]
        );
        assert!(path.entries[1].slot_closed && path.entries[2].root_closed);
        assert!(path.entries.iter().all(|entry| entry.target == light));
        assert!(!path.clear_target && !path.entries[3].at_target);
        assert!(
            doc.event_path(doc.root, false, "probe")
                .entries
                .last()
                .unwrap()
                .invocation
                .is_none()
        );
        assert_eq!(doc.event_path(doc.root, false, "load").entries.len(), 1);
    }
}
