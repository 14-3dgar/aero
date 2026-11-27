//! Ordinary-tree mutation queues. JS callbacks are only invoked at VM checkpoints.
use super::NodeId;
use serde::Deserialize;
use std::collections::HashMap;

const MAX_REGISTRATIONS: usize = 16_384;
const MAX_QUEUE_BYTES: usize = 4 * 1024 * 1024;
const MAX_REGISTRATION_BYTES: usize = 4 * 1024 * 1024;

thread_local! {
    static NEXT_ORDER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObserverOptions {
    pub child_list: bool,
    pub attributes: bool,
    pub character_data: bool,
    pub subtree: bool,
    pub attribute_old_value: bool,
    pub character_data_old_value: bool,
    pub attribute_filter: Option<Vec<String>>,
}

impl ObserverOptions {
    fn cost(&self) -> usize {
        128 + self.attribute_filter.as_ref().map_or(0, |names| {
            names
                .iter()
                .map(|name| name.len() + std::mem::size_of::<String>())
                .sum::<usize>()
        })
    }
}

#[derive(Clone, Debug)]
struct Registration {
    id: u64,
    observer: u32,
    options: ObserverOptions,
    source: Option<u64>,
}

#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "script"), allow(dead_code))]
pub(crate) struct Mutation {
    pub kind: &'static str,
    pub target: NodeId,
    pub attribute_name: Option<String>,
    pub attribute_namespace: Option<String>,
    pub old_value: Option<String>,
    pub added: Vec<NodeId>,
    pub removed: Vec<NodeId>,
    pub previous: Option<NodeId>,
    pub next: Option<NodeId>,
    /// Queue order across every document of the thread (an agent runs on
    /// one), so records of several documents delivered to one observer keep
    /// the order they happened in. Set when the record is queued.
    pub order: u64,
}
impl Mutation {
    pub fn tree(
        target: NodeId,
        added: Vec<NodeId>,
        removed: Vec<NodeId>,
        previous: Option<NodeId>,
        next: Option<NodeId>,
    ) -> Self {
        Self {
            kind: "childList",
            target,
            attribute_name: None,
            attribute_namespace: None,
            old_value: None,
            added,
            removed,
            previous,
            next,
            order: 0,
        }
    }
    pub fn value(
        kind: &'static str,
        target: NodeId,
        name: Option<String>,
        namespace: Option<String>,
        old: Option<String>,
    ) -> Self {
        Self {
            kind,
            target,
            attribute_name: name,
            attribute_namespace: namespace,
            old_value: old,
            added: Vec::new(),
            removed: Vec::new(),
            previous: None,
            next: None,
            order: 0,
        }
    }
    fn cost(&self) -> usize {
        128 + self.attribute_name.as_ref().map_or(0, String::len)
            + self.attribute_namespace.as_ref().map_or(0, String::len)
            + self.old_value.as_ref().map_or(0, String::len)
            + (self.added.len() + self.removed.len()) * std::mem::size_of::<NodeId>()
    }
}

#[derive(Debug, Default)]
pub(crate) struct MutationObservers {
    /// Registrations by target node, each list in registration (id) order, so
    /// queueing looks only at the mutated node's ancestors.
    registrations: aero_style::FxHashMap<NodeId, Vec<Registration>>,
    count: usize,
    records: HashMap<u32, Vec<Mutation>>,
    pending: Vec<u32>,
    bytes: usize,
    registration_bytes: usize,
    error: Option<&'static str>,
    next_registration: u64,
}
#[cfg_attr(not(feature = "script"), allow(dead_code))]
impl MutationObservers {
    pub fn active(&self) -> bool {
        self.count > 0
    }
    pub fn pending(&self) -> bool {
        !self.pending.is_empty()
    }
    /// Every node named by a queued record.
    pub fn named_nodes(&self) -> aero_style::FxHashSet<NodeId> {
        let mut named = aero_style::FxHashSet::default();
        for record in self.records.values().flatten() {
            named.insert(record.target);
            named.extend(record.added.iter().copied());
            named.extend(record.removed.iter().copied());
            named.extend(record.previous);
            named.extend(record.next);
        }
        named
    }
    /// Every observer with a registration (transient ones included) or
    /// queued records in this document.
    pub fn observers(&self) -> impl Iterator<Item = u32> + '_ {
        self.registrations
            .values()
            .flatten()
            .map(|registration| registration.observer)
            .chain(self.records.keys().copied())
    }
    /// Whether some registration (transient ones included) targets `node`.
    pub fn observes(&self, node: NodeId) -> bool {
        self.count > 0 && self.registrations.contains_key(&node)
    }
    pub fn take_error(&mut self) -> Option<&'static str> {
        self.error.take()
    }
    pub fn wants_old_value(&self, kind: &str, ancestors: &[NodeId], name: Option<&str>) -> bool {
        ancestors.iter().enumerate().any(|(index, ancestor)| {
            self.registrations
                .get(ancestor)
                .into_iter()
                .flatten()
                .any(|r| {
                    if index > 0 && !r.options.subtree {
                        return false;
                    }
                    match kind {
                        "characterData" => {
                            r.options.character_data && r.options.character_data_old_value
                        }
                        "attributes" => {
                            r.options.attributes
                                && r.options.attribute_old_value
                                && r.options.attribute_filter.as_ref().is_none_or(|filter| {
                                    filter.iter().any(|n| Some(n.as_str()) == name)
                                })
                        }
                        _ => false,
                    }
                })
        })
    }
    pub fn observe(
        &mut self,
        observer: u32,
        target: NodeId,
        options: ObserverOptions,
    ) -> Result<(), &'static str> {
        if !options.child_list && !options.attributes && !options.character_data {
            return Err("at least one mutation type must be observed");
        }
        if !options.attributes
            && (options.attribute_old_value || options.attribute_filter.is_some())
            || !options.character_data && options.character_data_old_value
        {
            return Err("inconsistent mutation observer options");
        }
        let existing = self
            .registrations
            .get(&target)
            .into_iter()
            .flatten()
            .find(|r| r.observer == observer && r.source.is_none());
        let cost = options.cost();
        let previous_cost = existing.map_or(0, |r| r.options.cost());
        if cost > MAX_REGISTRATION_BYTES.saturating_sub(self.registration_bytes - previous_cost) {
            return Err("mutation observer registration byte limit exceeded");
        }
        if let Some(id) = existing.map(|r| r.id) {
            self.remove_registrations(|r| r.source == Some(id));
        }
        if let Some(existing) = self
            .registrations
            .get_mut(&target)
            .into_iter()
            .flatten()
            .find(|r| r.observer == observer && r.source.is_none())
        {
            existing.options = options;
        } else {
            if self.count >= MAX_REGISTRATIONS {
                return Err("mutation observer registration limit exceeded");
            }
            self.next_registration += 1;
            self.count += 1;
            self.registrations
                .entry(target)
                .or_default()
                .push(Registration {
                    id: self.next_registration,
                    observer,
                    options,
                    source: None,
                });
        }
        self.registration_bytes = self.registration_bytes - previous_cost + cost;
        Ok(())
    }
    fn remove_registrations(&mut self, mut remove: impl FnMut(&Registration) -> bool) {
        let bytes = &mut self.registration_bytes;
        let count = &mut self.count;
        self.registrations.retain(|_, list| {
            list.retain(|r| {
                if remove(r) {
                    *bytes -= r.options.cost();
                    *count -= 1;
                    false
                } else {
                    true
                }
            });
            !list.is_empty()
        });
    }
    pub fn disconnect(&mut self, observer: u32) {
        self.remove_registrations(|r| r.observer == observer);
        self.take_records(observer);
    }
    pub fn take_batch(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.pending)
    }
    pub fn take_records(&mut self, observer: u32) -> Vec<Mutation> {
        let records = self.records.remove(&observer).unwrap_or_default();
        self.bytes = self
            .bytes
            .saturating_sub(records.iter().map(Mutation::cost).sum());
        records
    }
    pub fn notify(&mut self, observer: u32) -> Vec<Mutation> {
        self.remove_registrations(|r| r.observer == observer && r.source.is_some());
        self.take_records(observer)
    }
    pub fn removing(&mut self, removed: NodeId, ancestors: &[NodeId]) {
        let mut added = Vec::new();
        let mut added_bytes = 0;
        // Registration (id) order across all ancestors, as one flat list had.
        let mut sources: Vec<&Registration> = ancestors
            .iter()
            .filter_map(|ancestor| self.registrations.get(ancestor))
            .flatten()
            .filter(|r| r.options.subtree)
            .collect();
        sources.sort_by_key(|r| r.id);
        let existing = self.registrations.get(&removed);
        for registration in sources {
            let source = registration.id;
            if existing
                .into_iter()
                .flatten()
                .chain(added.iter())
                .any(|r: &Registration| {
                    r.observer == registration.observer && r.source == Some(source)
                })
            {
                continue;
            }
            if self.count + added.len() >= MAX_REGISTRATIONS {
                self.error = Some("mutation observer transient registration limit exceeded");
                break;
            }
            let cost = registration.options.cost();
            if cost > MAX_REGISTRATION_BYTES.saturating_sub(self.registration_bytes + added_bytes) {
                self.error = Some("mutation observer transient registration byte limit exceeded");
                break;
            }
            added_bytes += cost;
            self.next_registration += 1;
            added.push(Registration {
                id: self.next_registration,
                observer: registration.observer,
                options: registration.options.clone(),
                source: Some(source),
            });
        }
        self.count += added.len();
        self.registrations.entry(removed).or_default().extend(added);
        self.registration_bytes += added_bytes;
    }
    pub fn queue(&mut self, mutation: Mutation, ancestors: &[NodeId]) {
        let mut interested: Vec<(u32, bool)> = Vec::new();
        // Ancestor order followed by registration order determines the pending set.
        for ancestor in ancestors {
            for r in self.registrations.get(ancestor).into_iter().flatten() {
                if *ancestor != mutation.target && !r.options.subtree {
                    continue;
                }
                let old = match mutation.kind {
                    "childList" if r.options.child_list => false,
                    "characterData" if r.options.character_data => {
                        r.options.character_data_old_value
                    }
                    "attributes" if r.options.attributes => {
                        if let Some(filter) = &r.options.attribute_filter
                            && (mutation.attribute_namespace.is_some()
                                || !filter
                                    .iter()
                                    .any(|name| Some(name) == mutation.attribute_name.as_ref()))
                        {
                            continue;
                        }
                        r.options.attribute_old_value
                    }
                    _ => continue,
                };
                if let Some((_, previous)) = interested.iter_mut().find(|(id, _)| *id == r.observer)
                {
                    *previous |= old;
                } else {
                    interested.push((r.observer, old));
                }
            }
        }
        // Check the complete fan-out before copying records: exhaustion cannot
        // deliver this mutation to only a subset of the interested observers.
        let old_cost = mutation.old_value.as_ref().map_or(0, String::len);
        let total_cost: usize = interested
            .iter()
            .map(|(_, old)| mutation.cost() - if *old { 0 } else { old_cost })
            .sum();
        if total_cost > MAX_QUEUE_BYTES.saturating_sub(self.bytes) {
            self.error = Some("mutation observer queue byte limit exceeded");
            return;
        }
        let order = NEXT_ORDER.with(|next| next.replace(next.get() + 1));
        for (observer, old) in interested {
            let mut record = mutation.clone();
            record.order = order;
            if !old {
                record.old_value = None;
            }
            let cost = record.cost();
            self.bytes += cost;
            self.records.entry(observer).or_default().push(record);
            if !self.pending.contains(&observer) {
                self.pending.push(observer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Document, NodeKind};

    #[test]
    fn native_parser_mutations_filter_namespace_and_character_data() {
        let mut doc = Document::new();
        let element = doc.create_html_element("div").unwrap();
        doc.append(doc.root, element).unwrap();
        doc.observers
            .observe(
                1,
                element,
                ObserverOptions {
                    attributes: true,
                    attribute_old_value: true,
                    attribute_filter: Some(vec!["class".into()]),
                    child_list: true,
                    character_data: true,
                    character_data_old_value: true,
                    subtree: true,
                },
            )
            .unwrap();
        doc.set_attribute(element, "class", "one").unwrap();
        doc.set_attribute(element, "class", "two").unwrap();
        let text = doc.create(NodeKind::Text("a".into()));
        doc.append(element, text).unwrap();
        doc.append_text(text, "b").unwrap();
        doc.add_attributes_if_missing(
            element,
            vec![html5ever::Attribute {
                name: html5ever::QualName::new(None, "urn:test".into(), "class".into()),
                value: "namespaced".into(),
            }],
        );
        let records = doc.observers.take_records(1);
        assert_eq!(records.len(), 4);
        assert_eq!(records[0].old_value, None);
        assert_eq!(records[1].old_value.as_deref(), Some("one"));
        assert_eq!(records[2].added, vec![text]);
        assert_eq!(records[3].old_value.as_deref(), Some("a"));
        assert_eq!(doc.observers.bytes, 0);
    }

    #[test]
    fn transient_sources_follow_nested_removals_until_their_notification() {
        let mut doc = Document::new();
        let parent = doc.create_html_element("div").unwrap();
        let child = doc.create_html_element("span").unwrap();
        let nested = doc.create_html_element("i").unwrap();
        doc.append(doc.root, parent).unwrap();
        doc.append(parent, child).unwrap();
        doc.append(child, nested).unwrap();
        let options = ObserverOptions {
            attributes: true,
            subtree: true,
            ..ObserverOptions::default()
        };
        doc.observers.observe(1, parent, options.clone()).unwrap();
        doc.detach(child).unwrap();
        doc.detach(nested).unwrap();
        // Updating the original registration removes directly sourced transients;
        // the nested transient has its own source and survives until notification.
        doc.observers.observe(1, parent, options).unwrap();
        doc.set_attribute(child, "id", "ignored").unwrap();
        doc.set_attribute(nested, "id", "observed").unwrap();
        let records = doc.observers.notify(1);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].target, nested);
        assert_eq!(doc.observers.count, 1);
        assert_eq!(doc.observers.registration_bytes, 128);
        doc.set_attribute(nested, "id", "after").unwrap();
        assert!(doc.observers.take_records(1).is_empty());
        doc.observers.disconnect(1);
        assert_eq!(doc.observers.registration_bytes, 0);
    }

    #[test]
    fn queue_fanout_and_registration_limits_reject_without_partial_records() {
        let doc = Document::new();
        let target = doc.root;
        let mut observers = MutationObservers::default();
        let options = ObserverOptions {
            attributes: true,
            attribute_old_value: true,
            ..ObserverOptions::default()
        };
        observers.observe(1, target, options.clone()).unwrap();
        observers.observe(2, target, options.clone()).unwrap();
        observers.queue(
            Mutation::value(
                "attributes",
                target,
                Some("id".into()),
                None,
                Some("x".repeat(MAX_QUEUE_BYTES / 2)),
            ),
            &[target],
        );
        assert!(observers.take_error().unwrap().contains("queue byte"));
        assert!(observers.records.is_empty());
        assert_eq!(observers.bytes, 0);
        assert!(
            observers
                .observe(
                    1,
                    target,
                    ObserverOptions {
                        attribute_filter: Some(vec!["x".repeat(MAX_REGISTRATION_BYTES)]),
                        ..options
                    }
                )
                .unwrap_err()
                .contains("registration byte")
        );
        observers.queue(
            Mutation::value(
                "attributes",
                target,
                Some("id".into()),
                None,
                Some("old".into()),
            ),
            &[target],
        );
        assert_eq!(observers.take_batch(), vec![1, 2]);
        assert_eq!(observers.notify(1)[0].old_value.as_deref(), Some("old"));
        assert_eq!(observers.notify(2)[0].old_value.as_deref(), Some("old"));
        assert_eq!(observers.bytes, 0);
    }
}
