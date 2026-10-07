//! An index-based DOM arena. Detaching a node preserves its identity and storage.
use html5ever::{Attribute, QualName};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DOCUMENT: AtomicU64 = AtomicU64::new(1);
#[cfg(any(feature = "script", test))]
pub(crate) mod events;
pub(crate) mod mutation;
pub mod shadow;
mod slots;
use mutation::{Mutation, MutationObservers};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeId {
    document: u64,
    index: u32,
    generation: u32,
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    Document,
    Fragment,
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },
    Element(Element),
    Text(String),
    Comment(String),
    ProcessingInstruction {
        target: String,
        data: String,
    },
}

#[derive(Clone, Debug)]
pub struct Element {
    #[cfg(feature = "script")]
    pub(crate) inline_style: Option<crate::script::cssom::DeclarationBlock>,
    #[cfg(feature = "script")]
    pub(crate) script: crate::script::loading::ScriptFlags,
    #[cfg(feature = "script")]
    /// Eligibility captured by the document parser, cleared for clones/imports.
    pub(crate) parser_stylesheet: bool,
    #[cfg(feature = "script")]
    pub(crate) stylesheet_disabled: bool,
    pub name: QualName,
    pub attrs: Vec<Attribute>,
    pub template: Option<NodeId>,
    pub mathml_integration: bool,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name.ns.is_empty() && &*a.name.local == name)
            .map(|a| a.value.as_ref())
    }
}

#[derive(Debug)]
pub struct Node {
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub previous_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
}

#[derive(Debug)]
struct Slot {
    generation: u32,
    node: Option<Node>,
}

#[derive(Debug)]
pub struct Document {
    id: u64,
    slots: Vec<Slot>,
    pub root: NodeId,
    pub quirks: html5ever::interface::QuirksMode,
    pub parse_errors: Vec<String>,
    /// User interaction state matched by `:hover`, `:active`, `:focus` and `:target`.
    pub interaction: Interaction,
    pub(crate) observers: MutationObservers,
    pub(crate) shadows: shadow::ShadowTrees,
    #[cfg(feature = "script")]
    disabled_styles: std::collections::HashSet<NodeId>,
}

/// Nodes in user interaction states. `hover` and `active` may be text nodes (as
/// `DisplayList::node_at` reports them); their element ancestors match too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interaction {
    pub hover: Option<NodeId>,
    pub active: Option<NodeId>,
    pub focus: Option<NodeId>,
    /// The focus should be indicated (`:focus-visible`), e.g. after keyboard focus.
    pub focus_visible: bool,
    /// The element the URL fragment names.
    pub target: Option<NodeId>,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub fn create_html_element(&mut self, tag: &str) -> Result<NodeId, &'static str> {
        if tag.is_empty()
            || !tag
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
            || !tag.starts_with(|c: char| c.is_ascii_alphabetic())
        {
            return Err("invalid element name");
        }
        let name = QualName::new(None, html5ever::ns!(html), tag.to_ascii_lowercase().into());
        let template =
            (tag.eq_ignore_ascii_case("template")).then(|| self.create(NodeKind::Fragment));
        Ok(self.create(NodeKind::Element(Element {
            #[cfg(feature = "script")]
            inline_style: None,
            #[cfg(feature = "script")]
            script: Default::default(),
            #[cfg(feature = "script")]
            parser_stylesheet: false,
            #[cfg(feature = "script")]
            stylesheet_disabled: false,
            name,
            attrs: Vec::new(),
            template,
            mathml_integration: false,
        })))
    }

    pub fn set_attribute(
        &mut self,
        id: NodeId,
        name: &str,
        value: &str,
    ) -> Result<(), &'static str> {
        if name.is_empty()
            || name.chars().any(|c| {
                c.is_ascii_whitespace() || matches!(c, '\0' | '"' | '\'' | '>' | '/' | '=')
            })
        {
            return Err("invalid attribute name");
        }
        let active = self.observers.active();
        let name = self.attribute_name(id, name)?;
        let previous_slot = (name == "slot").then(|| self.assigned_slot(id)).flatten();
        let old_needed = active
            && self
                .observers
                .wants_old_value("attributes", &self.ancestors(id), Some(&name));
        let NodeKind::Element(element) = &mut self.get_mut(id).ok_or("invalid node")?.kind else {
            return Err("not an element");
        };
        #[cfg(feature = "script")]
        if name == "style" {
            element.inline_style = None;
        }
        #[cfg(feature = "script")]
        if name == "async" {
            element.script.force_async = false;
        }
        #[cfg(feature = "script")]
        if name == "type" {
            element.stylesheet_disabled = false;
        }
        let old = if old_needed {
            element.attr(&name).map(str::to_owned)
        } else {
            None
        };
        if let Some(attribute) = element
            .attrs
            .iter_mut()
            .find(|a| a.name.ns.is_empty() && &*a.name.local == name.as_str())
        {
            attribute.value = value.into();
        } else {
            element.attrs.push(Attribute {
                name: QualName::new(None, html5ever::ns!(), name.clone().into()),
                value: value.into(),
            });
        }
        #[cfg(feature = "script")]
        if name == "type" {
            self.disabled_styles.remove(&id);
        }
        self.slot_attribute_changed(id, &name, previous_slot);
        if active {
            self.queue_mutation(Mutation::value("attributes", id, Some(name), None, old));
        }
        Ok(())
    }

    pub fn remove_attribute(&mut self, id: NodeId, name: &str) -> Result<(), &'static str> {
        let active = self.observers.active();
        let name = self.attribute_name(id, name)?;
        let previous_slot = (name == "slot").then(|| self.assigned_slot(id)).flatten();
        let old_needed = active
            && self
                .observers
                .wants_old_value("attributes", &self.ancestors(id), Some(&name));
        let NodeKind::Element(element) = &mut self.get_mut(id).ok_or("invalid node")?.kind else {
            return Err("not an element");
        };
        #[cfg(feature = "script")]
        if name == "style" {
            element.inline_style = None;
        }
        let existed = element.attr(&name).is_some();
        let old = if old_needed {
            element.attr(&name).map(str::to_owned)
        } else {
            None
        };
        element
            .attrs
            .retain(|a| !a.name.ns.is_empty() || *a.name.local != name);
        #[cfg(feature = "script")]
        if existed && name == "type" {
            element.stylesheet_disabled = false;
        }
        #[cfg(feature = "script")]
        if existed && name == "type" {
            self.disabled_styles.remove(&id);
        }
        if existed {
            self.slot_attribute_changed(id, &name, previous_slot);
        }
        if active && existed {
            self.queue_mutation(Mutation::value("attributes", id, Some(name), None, old));
        }
        Ok(())
    }

    fn attribute_name(&self, id: NodeId, name: &str) -> Result<String, &'static str> {
        let NodeKind::Element(element) = &self.get(id).ok_or("invalid node")?.kind else {
            return Err("not an element");
        };
        Ok(if element.name.ns == html5ever::ns!(html) {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        })
    }

    pub fn set_text_content(&mut self, id: NodeId, text: &str) -> Result<(), &'static str> {
        let active = self.observers.active();
        let old = if active
            && self
                .observers
                .wants_old_value("characterData", &self.ancestors(id), None)
        {
            match &self.get(id).ok_or("invalid node")?.kind {
                NodeKind::Text(value) | NodeKind::Comment(value) => Some(value.clone()),
                NodeKind::ProcessingInstruction { data, .. } => Some(data.clone()),
                _ => None,
            }
        } else {
            None
        };
        #[cfg(feature = "script")]
        self.reset_style_owner(id);
        match &mut self.get_mut(id).ok_or("invalid node")?.kind {
            NodeKind::Text(value) | NodeKind::Comment(value) => {
                *value = text.to_owned();
                if active {
                    self.queue_mutation(Mutation::value("characterData", id, None, None, old));
                }
                return Ok(());
            }
            NodeKind::ProcessingInstruction { data, .. } => {
                *data = text.to_owned();
                if active {
                    self.queue_mutation(Mutation::value("characterData", id, None, None, old));
                }
                return Ok(());
            }
            NodeKind::Document | NodeKind::Doctype { .. } => return Ok(()),
            _ => {}
        }
        let removed = if active {
            self.children(id).collect()
        } else {
            Vec::new()
        };
        while let Some(child) = self.node(id).first_child {
            self.detach_with_observers(child, false)?;
        }
        let mut added = Vec::new();
        if !text.is_empty() {
            let child = self.create(NodeKind::Text(text.to_owned()));
            self.insert_with_observers(id, child, None, false)?;
            if active {
                added.push(child);
            }
        }
        if active && (!removed.is_empty() || !added.is_empty()) {
            self.queue_mutation(Mutation::tree(id, added, removed, None, None));
        }
        Ok(())
    }

    pub(crate) fn add_attributes_if_missing(&mut self, id: NodeId, attrs: Vec<Attribute>) {
        for attr in attrs {
            let NodeKind::Element(element) = &mut self.get_mut(id).unwrap().kind else {
                return;
            };
            if element.attrs.iter().any(|a| a.name == attr.name) {
                continue;
            }
            let name = attr.name.local.to_string();
            let namespace = (!attr.name.ns.is_empty()).then(|| attr.name.ns.to_string());
            #[cfg(feature = "script")]
            if name == "style" && namespace.is_none() {
                element.inline_style = None;
            }
            element.attrs.push(attr);
            if namespace.is_none() {
                self.slot_attribute_changed(id, &name, None);
            }
            if self.observers.active() {
                self.queue_mutation(Mutation::value(
                    "attributes",
                    id,
                    Some(name),
                    namespace,
                    None,
                ));
            }
        }
    }

    pub(crate) fn append_text(&mut self, id: NodeId, text: &str) -> Result<(), &'static str> {
        let active = self.observers.active();
        let old_needed = active
            && self
                .observers
                .wants_old_value("characterData", &self.ancestors(id), None);
        let NodeKind::Text(value) = &mut self.get_mut(id).ok_or("invalid node")?.kind else {
            return Err("not a text node");
        };
        let old = old_needed.then(|| value.clone());
        value.push_str(text);
        if active {
            self.queue_mutation(Mutation::value("characterData", id, None, None, old));
        }
        #[cfg(feature = "script")]
        self.reset_style_owner(id);
        Ok(())
    }

    /// Connected-tree order, including duplicate IDs; detached nodes and template
    /// contents do not participate in document.getElementById.
    pub fn get_element_by_id(&self, value: &str) -> Option<NodeId> {
        if value.is_empty() {
            return None;
        }
        let mut pending = vec![self.root];
        while let Some(id) = pending.pop() {
            if let NodeKind::Element(e) = &self.node(id).kind
                && e.attr("id") == Some(value)
            {
                return Some(id);
            }
            let mut child = self.node(id).last_child;
            while let Some(id) = child {
                pending.push(id);
                child = self.node(id).previous_sibling;
            }
        }
        None
    }
    pub fn new() -> Self {
        let id = NEXT_DOCUMENT.fetch_add(1, Ordering::Relaxed);
        let mut doc = Self {
            id,
            slots: Vec::new(),
            root: NodeId {
                document: id,
                index: 0,
                generation: 0,
            },
            quirks: html5ever::interface::QuirksMode::NoQuirks,
            parse_errors: Vec::new(),
            interaction: Interaction::default(),
            observers: MutationObservers::default(),
            shadows: shadow::ShadowTrees::default(),
            #[cfg(feature = "script")]
            disabled_styles: Default::default(),
        };
        doc.root = doc.create(NodeKind::Document);
        doc
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn create(&mut self, kind: NodeKind) -> NodeId {
        let index = u32::try_from(self.slots.len()).expect("DOM arena exhausted");
        self.slots.push(Slot {
            generation: 0,
            node: Some(Node {
                kind,
                parent: None,
                first_child: None,
                last_child: None,
                previous_sibling: None,
                next_sibling: None,
            }),
        });
        NodeId {
            document: self.id,
            index,
            generation: 0,
        }
    }

    pub fn get(&self, id: NodeId) -> Option<&Node> {
        if id.document != self.id {
            return None;
        }
        self.slots
            .get(id.index as usize)
            .filter(|s| s.generation == id.generation)?
            .node
            .as_ref()
    }

    pub(crate) fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        if id.document != self.id {
            return None;
        }
        self.slots
            .get_mut(id.index as usize)
            .filter(|s| s.generation == id.generation)?
            .node
            .as_mut()
    }

    pub fn node(&self, id: NodeId) -> &Node {
        self.get(id).expect("valid owned node")
    }
    fn node_mut(&mut self, id: NodeId) -> &mut Node {
        self.get_mut(id).expect("valid owned node")
    }

    fn ancestors(&self, node: NodeId) -> Vec<NodeId> {
        let mut ancestors = Vec::new();
        let mut current = Some(node);
        while let Some(node) = current {
            ancestors.push(node);
            current = self.get(node).and_then(|n| n.parent);
        }
        ancestors
    }
    fn queue_mutation(&mut self, mutation: Mutation) {
        if self.observers.active() {
            let ancestors = self.ancestors(mutation.target);
            self.observers.queue(mutation, &ancestors);
        }
    }

    #[cfg(feature = "script")]
    fn reset_style_owner(&mut self, mut node: NodeId) {
        if self.disabled_styles.is_empty() {
            return;
        }
        loop {
            let Some(current) = self.get_mut(node) else {
                return;
            };
            if let NodeKind::Element(element) = &mut current.kind
                && element.name.ns == html5ever::ns!(html)
                && &*element.name.local == "style"
            {
                element.stylesheet_disabled = false;
                self.disabled_styles.remove(&node);
                return;
            }
            let Some(parent) = current.parent else {
                return;
            };
            node = parent;
        }
    }

    #[cfg(feature = "script")]
    pub(crate) fn track_disabled_style(&mut self, node: NodeId, disabled: bool) {
        if disabled {
            self.disabled_styles.insert(node);
        } else {
            self.disabled_styles.remove(&node);
        }
    }

    #[cfg(feature = "script")]
    fn reset_removed_stylesheets(&mut self, root: NodeId) {
        // The common parser/mutation path has no disabled sheets. Only inspect
        // indexed disabled owners, rather than walking every removed subtree.
        let disabled: Vec<_> = self.disabled_styles.iter().copied().collect();
        for node in disabled {
            let mut ancestor = Some(node);
            while let Some(current) = ancestor {
                if current == root {
                    if let NodeKind::Element(element) = &mut self.node_mut(node).kind {
                        element.stylesheet_disabled = false;
                    }
                    self.disabled_styles.remove(&node);
                    break;
                }
                ancestor = self.node(current).parent;
            }
        }
    }

    pub fn detach(&mut self, id: NodeId) -> Result<(), &'static str> {
        self.detach_with_observers(id, true)
    }
    fn detach_with_observers(&mut self, id: NodeId, notify: bool) -> Result<(), &'static str> {
        let node = self.get(id).ok_or("invalid node")?;
        let (parent, prev, next) = (node.parent, node.previous_sibling, node.next_sibling);
        if let Some(parent) = parent
            && self.observers.active()
        {
            let ancestors = self.ancestors(parent);
            self.observers.removing(id, &ancestors);
            if notify {
                self.queue_mutation(Mutation::tree(parent, Vec::new(), vec![id], prev, next));
            }
        }
        #[cfg(feature = "script")]
        if let Some(parent) = parent {
            self.reset_removed_stylesheets(id);
            self.reset_style_owner(parent);
        }
        if let Some(prev) = prev {
            self.node_mut(prev).next_sibling = next;
        } else if let Some(parent) = parent {
            self.node_mut(parent).first_child = next;
        }
        if let Some(next) = next {
            self.node_mut(next).previous_sibling = prev;
        } else if let Some(parent) = parent {
            self.node_mut(parent).last_child = prev;
        }
        let node = self.node_mut(id);
        node.parent = None;
        node.previous_sibling = None;
        node.next_sibling = None;
        if let Some(parent) = parent {
            self.slot_children_changed(parent, id);
        }
        Ok(())
    }

    /// Internal tree insertion, not the complete WebIDL pre-insert algorithm.
    pub fn insert_before(
        &mut self,
        parent: NodeId,
        child: NodeId,
        before: Option<NodeId>,
    ) -> Result<(), &'static str> {
        self.insert_with_observers(parent, child, before, true)
    }
    fn insert_with_observers(
        &mut self,
        parent: NodeId,
        child: NodeId,
        before: Option<NodeId>,
        notify: bool,
    ) -> Result<(), &'static str> {
        if self.get(parent).is_none() || self.get(child).is_none() {
            return Err("invalid node");
        }
        if self.shadow_data(child).is_some() {
            return Err("cannot insert a shadow root");
        }
        if before.is_some_and(|id| self.get(id).is_none_or(|n| n.parent != Some(parent))) {
            return Err("reference is not a child");
        }
        let mut ancestor = Some(parent);
        while let Some(id) = ancestor {
            if id == child {
                return Err("insertion would create a cycle");
            }
            ancestor = self.shadow_including_parent(id);
        }
        if before == Some(child) {
            return Ok(());
        }
        self.detach(child)?;
        let prev = before.map_or(self.node(parent).last_child, |id| {
            self.node(id).previous_sibling
        });
        let node = self.node_mut(child);
        node.parent = Some(parent);
        node.previous_sibling = prev;
        node.next_sibling = before;
        if let Some(prev) = prev {
            self.node_mut(prev).next_sibling = Some(child);
        } else {
            self.node_mut(parent).first_child = Some(child);
        }
        if let Some(next) = before {
            self.node_mut(next).previous_sibling = Some(child);
        } else {
            self.node_mut(parent).last_child = Some(child);
        }
        self.slot_children_changed(parent, child);
        #[cfg(feature = "script")]
        self.reset_style_owner(parent);
        if notify && self.observers.active() {
            self.queue_mutation(Mutation::tree(
                parent,
                vec![child],
                Vec::new(),
                prev,
                before,
            ));
        }
        Ok(())
    }

    pub fn append(&mut self, parent: NodeId, child: NodeId) -> Result<(), &'static str> {
        self.insert_before(parent, child, None)
    }

    #[cfg(feature = "script")]
    pub(crate) fn insert_node(
        &mut self,
        parent: NodeId,
        child: NodeId,
        mut before: Option<NodeId>,
    ) -> Result<(), &'static str> {
        if before == Some(child) {
            before = self.node(child).next_sibling;
        }
        if matches!(self.node(child).kind, NodeKind::Fragment) {
            self.insert_fragment(parent, child, before, true)
        } else {
            self.insert_before(parent, child, before)
        }
    }
    #[cfg(feature = "script")]
    fn insert_fragment(
        &mut self,
        parent: NodeId,
        fragment: NodeId,
        before: Option<NodeId>,
        notify: bool,
    ) -> Result<(), &'static str> {
        let children: Vec<_> = self.children(fragment).collect();
        let previous = before.map_or(self.node(parent).last_child, |n| {
            self.node(n).previous_sibling
        });
        for child in &children {
            self.detach_with_observers(*child, false)?;
            self.insert_with_observers(parent, *child, before, false)?;
        }
        if !children.is_empty() && self.observers.active() {
            self.queue_mutation(Mutation::tree(
                fragment,
                Vec::new(),
                children.clone(),
                None,
                None,
            ));
            if notify {
                self.queue_mutation(Mutation::tree(
                    parent,
                    children,
                    Vec::new(),
                    previous,
                    before,
                ));
            }
        }
        Ok(())
    }
    #[cfg(feature = "script")]
    pub(crate) fn replace_children_with_fragment(
        &mut self,
        parent: NodeId,
        fragment: Option<NodeId>,
    ) -> Result<(), &'static str> {
        let removed: Vec<_> = self.children(parent).collect();
        let added: Vec<_> = fragment
            .map(|fragment| self.children(fragment).collect())
            .unwrap_or_default();
        for child in &removed {
            self.detach_with_observers(*child, false)?;
        }
        if let Some(fragment) = fragment {
            self.insert_fragment(parent, fragment, None, false)?;
        }
        if self.observers.active() && (!removed.is_empty() || !added.is_empty()) {
            self.queue_mutation(Mutation::tree(parent, added, removed, None, None));
        }
        Ok(())
    }

    #[cfg(feature = "script")]
    pub(crate) fn replace_node(
        &mut self,
        parent: NodeId,
        child: NodeId,
        old: NodeId,
    ) -> Result<(), &'static str> {
        let mut reference = self.node(old).next_sibling;
        if reference == Some(child) {
            reference = self.node(child).next_sibling;
        }
        let previous = self.node(old).previous_sibling;
        self.detach(child)?;
        let removed = if self.node(old).parent.is_some() {
            self.detach_with_observers(old, false)?;
            vec![old]
        } else {
            Vec::new()
        };
        let added = if matches!(self.node(child).kind, NodeKind::Fragment) {
            let added: Vec<_> = self.children(child).collect();
            self.insert_fragment(parent, child, reference, false)?;
            added
        } else {
            self.insert_with_observers(parent, child, reference, false)?;
            vec![child]
        };
        if self.observers.active() {
            self.queue_mutation(Mutation::tree(parent, added, removed, previous, reference));
        }
        Ok(())
    }

    pub fn children(&self, parent: NodeId) -> Children<'_> {
        Children {
            doc: self,
            next: self.node(parent).first_child,
        }
    }

    pub fn text_content(&self, id: NodeId) -> String {
        let mut output = String::new();
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            if let NodeKind::Text(text) = &self.node(id).kind {
                output.push_str(text);
            }
            let mut child = self.node(id).last_child;
            while let Some(id) = child {
                pending.push(id);
                child = self.node(id).previous_sibling;
            }
        }
        output
    }

    pub fn find_element(&self, tag: &str) -> Option<NodeId> {
        self.slots
            .iter()
            .enumerate()
            .find_map(|(index, slot)| match &slot.node.as_ref()?.kind {
                NodeKind::Element(e) if &*e.name.local == tag => Some(NodeId {
                    document: self.id,
                    index: index as u32,
                    generation: slot.generation,
                }),
                _ => None,
            })
    }

    /// Stable tree output deliberately omits process-local arena identities.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        let mut pending = vec![(self.root, 0)];
        while let Some((id, depth)) = pending.pop() {
            out.push_str(&"  ".repeat(depth.min(128)));
            match &self.node(id).kind {
                NodeKind::Document => out.push_str("#document"),
                NodeKind::Fragment => {
                    if let Some(data) = self.shadow_data(id) {
                        out.push_str(&format!("#shadow-root ({})", data.options.mode.as_str()));
                    } else {
                        out.push_str("#fragment");
                    }
                }
                NodeKind::Element(e) => {
                    out.push_str(&format!("<{}", e.name.local));
                    for a in &e.attrs {
                        out.push_str(&format!(" {}={:?}", a.name.local, a.value.as_ref()));
                    }
                    out.push('>');
                }
                NodeKind::Text(text) => out.push_str(&format!("{text:?}")),
                NodeKind::Comment(text) => out.push_str(&format!("<!--{text}-->")),
                NodeKind::Doctype { name, .. } => out.push_str(&format!("<!DOCTYPE {name}>")),
                NodeKind::ProcessingInstruction { target, data } => {
                    out.push_str(&format!("<?{target} {data}>"))
                }
            }
            out.push('\n');
            let mut child = self.node(id).last_child;
            while let Some(id) = child {
                pending.push((id, depth + 1));
                child = self.node(id).previous_sibling;
            }
            if let NodeKind::Element(e) = &self.node(id).kind
                && let Some(template) = e.template
            {
                pending.push((template, depth + 1));
            }
            if let Some(root) = self.shadow_root(id) {
                pending.push((root, depth + 1));
            }
        }
        out
    }
}

pub struct Children<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}
impl Iterator for Children<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let id = self.next?;
        self.next = self.doc.node(id).next_sibling;
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reparent_preserves_identity_and_links() {
        let mut d = Document::new();
        let a = d.create(NodeKind::Fragment);
        let b = d.create(NodeKind::Fragment);
        let x = d.create(NodeKind::Text("x".into()));
        let y = d.create(NodeKind::Text("y".into()));
        d.append(d.root, a).unwrap();
        d.append(d.root, b).unwrap();
        d.append(a, x).unwrap();
        d.append(a, y).unwrap();
        d.append(b, x).unwrap();
        assert_eq!(d.children(a).collect::<Vec<_>>(), [y]);
        assert_eq!(d.children(b).collect::<Vec<_>>(), [x]);
        assert_eq!(d.node(y).previous_sibling, None);
        assert!(d.append(x, d.root).is_err());
        d.detach(x).unwrap();
        assert_eq!(d.text_content(x), "x");
        assert_eq!(d.node(b).last_child, None);
    }
    #[test]
    fn cross_document_handles_are_rejected_before_mutation() {
        let mut a = Document::new();
        let b = Document::new();
        assert!(a.get(b.root).is_none());
        assert!(a.append(a.root, b.root).is_err());
        assert_eq!(a.children(a.root).count(), 0);
    }
}
