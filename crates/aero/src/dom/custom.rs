//! Custom element reaction records and script-owned stylesheet state.
//!
//! The registry itself lives in script (custom element definitions are
//! JavaScript constructors); the arena only knows which local names are
//! defined, so tree and attribute changes can record what the script must
//! react to: an element becoming connected (connectedCallback, or the upgrade
//! of an element that has no definition applied yet), disconnected, or an
//! attribute change. Nothing is recorded until a name is defined, and only
//! for elements of the arena's own document (`root`): documents made by
//! script have no custom element registry.
//! Reference: https://html.spec.whatwg.org/#custom-element-reactions.
use super::{Document, NodeId, NodeKind};
use std::sync::Arc;

/// One reaction, in the order the arena saw the changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reaction {
    /// Made by the fragment parser (innerHTML and friends) with a defined
    /// name: "create an element" enqueues its upgrade even while disconnected.
    Created(NodeId),
    Connected(NodeId),
    Disconnected(NodeId),
    Attribute {
        node: NodeId,
        local: String,
        namespace: Option<String>,
        old: Option<String>,
        value: Option<String>,
    },
}

impl Reaction {
    /// The element the reaction is for.
    pub(crate) fn node(&self) -> NodeId {
        match self {
            Self::Created(node) | Self::Connected(node) | Self::Disconnected(node) => *node,
            Self::Attribute { node, .. } => *node,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct ScriptState {
    /// Local names with a custom element definition in the arena's realm,
    /// mapped to their observed attribute names (empty when the element has no
    /// `attributeChangedCallback` or observes no attributes).
    pub defined: aero_style::FxHashMap<String, aero_style::FxHashSet<String>>,
    pub reactions: Vec<Reaction>,
    /// CSS text of the sheets adopted by a document or shadow root, in
    /// `adoptedStyleSheets` order (the cascade puts them after the tree's own
    /// sheets).
    pub adopted: aero_style::FxHashMap<NodeId, Vec<Arc<str>>>,
    /// Rules of `<style>` sheets changed through the CSSOM (insertRule,
    /// deleteRule, rule style edits), serialized. A change to the element's
    /// text drops the override: its sheet is created again from the text.
    pub sheet_text: aero_style::FxHashMap<NodeId, String>,
    /// The arena's iframe elements, for the script host's browsing contexts.
    pub frames: FrameRecords,
    /// HTML img elements given a source (`src` or `srcset`) while
    /// disconnected, like `new Image()`: they load as rendered images do
    /// (layout fetches and decodes them) until script sees the load settle.
    pub detached_images: Vec<NodeId>,
}

/// Iframe elements of an arena and whether their browsing contexts must be
/// brought up to date: an iframe was created, a tree change happened while
/// the arena has iframes (one may have been connected or disconnected), or an
/// iframe's `src`/`srcdoc` changed (`navigations`, in change order).
#[derive(Debug, Default)]
pub(crate) struct FrameRecords {
    pub elements: Vec<NodeId>,
    pub dirty: bool,
    pub navigations: Vec<NodeId>,
}

impl Document {
    /// Records a tree change for the browsing context update (cheap when the
    /// arena has no iframe).
    pub(super) fn frames_tree_changed(&mut self) {
        if !self.script_state.frames.elements.is_empty() {
            self.script_state.frames.dirty = true;
        }
    }

    /// Records an HTML img element whose `src` or `srcset` changed while it
    /// is disconnected (see `ScriptState::detached_images`).
    pub(super) fn image_source_changed(&mut self, node: NodeId, name: &str) {
        if !matches!(name, "src" | "srcset") || self.in_document(node) {
            return;
        }
        let NodeKind::Element(element) = &self.node(node).kind else {
            return;
        };
        if &*element.name.local != "img" || element.name.ns != html5ever::ns!(html) {
            return;
        }
        let images = &mut self.script_state.detached_images;
        if !images.contains(&node) {
            images.push(node);
            self.touch_images();
        }
    }

    /// The disconnected img elements whose loads are still watched.
    pub(crate) fn detached_images(&self) -> &[NodeId] {
        &self.script_state.detached_images
    }

    /// Stops loading a disconnected img element (its load settled).
    pub(crate) fn forget_detached_image(&mut self, node: NodeId) {
        let before = self.script_state.detached_images.len();
        self.script_state
            .detached_images
            .retain(|&image| image != node);
        if self.script_state.detached_images.len() != before {
            self.touch_images();
        }
    }

    /// Records a `src` or `srcdoc` change of an iframe element.
    pub(super) fn frame_attribute_changed(&mut self, node: NodeId, name: &str) {
        if matches!(name, "src" | "srcdoc") && self.script_state.frames.elements.contains(&node) {
            self.script_state.frames.navigations.push(node);
            self.script_state.frames.dirty = true;
        }
    }

    /// Whether an iframe was created, connected, disconnected or changed its
    /// `src`/`srcdoc` since the last `take_frame_changes`.
    pub(crate) fn frames_dirty(&self) -> bool {
        self.script_state.frames.dirty
    }

    /// The live iframe elements of the arena and the iframes whose
    /// `src`/`srcdoc` changed; clears the dirty state.
    pub(crate) fn take_frame_changes(&mut self) -> (Vec<NodeId>, Vec<NodeId>) {
        let frames = &mut self.script_state.frames;
        frames.dirty = false;
        let navigations = std::mem::take(&mut frames.navigations);
        let mut elements = std::mem::take(&mut frames.elements);
        elements.retain(|node| self.get(*node).is_some());
        self.script_state.frames.elements = elements.clone();
        (elements, navigations)
    }

    /// The shadow-including inclusive descendants of `node` in shadow-including
    /// tree order (a host's shadow root comes before its children).
    pub(crate) fn shadow_including_preorder(&self, node: NodeId) -> Vec<NodeId> {
        let mut order = Vec::new();
        let mut pending = vec![node];
        while let Some(id) = pending.pop() {
            order.push(id);
            let mut child = self.node(id).last_child;
            while let Some(c) = child {
                pending.push(c);
                child = self.node(c).previous_sibling;
            }
            if let Some(root) = self.shadow_root(id) {
                pending.push(root);
            }
        }
        order
    }

    /// An HTML element whose local name is defined.
    pub(super) fn reaction_candidate(&self, node: NodeId) -> bool {
        matches!(&self.node(node).kind, NodeKind::Element(e)
            if e.name.ns == html5ever::ns!(html) && self.script_state.defined.contains_key(&*e.name.local))
    }

    /// Records connected/disconnected reactions for the candidates of the
    /// subtree that `node` roots (which just got connected or disconnected).
    pub(super) fn record_tree_reactions(&mut self, node: NodeId, connected: bool) {
        let make = |id| {
            if connected {
                Reaction::Connected(id)
            } else {
                Reaction::Disconnected(id)
            }
        };
        if self.node(node).first_child.is_none() && self.shadow_root(node).is_none() {
            if self.reaction_candidate(node) {
                self.script_state.reactions.push(make(node));
            }
            return;
        }
        let mut pending = vec![node];
        while let Some(id) = pending.pop() {
            if self.reaction_candidate(id) {
                self.script_state.reactions.push(make(id));
            }
            let mut child = self.node(id).last_child;
            while let Some(c) = child {
                pending.push(c);
                child = self.node(c).previous_sibling;
            }
            if let Some(root) = self.shadow_root(id) {
                pending.push(root);
            }
        }
    }

    /// Records the defined candidates of a parsed `fragment` about to be
    /// inserted into `parent`, when that parent's node document is the
    /// arena's. Template contents share the arena's document here but stand
    /// for an inert document without a registry, so they are skipped.
    pub(crate) fn record_created_reactions(&mut self, fragment: NodeId, parent: NodeId) {
        if !self.records_reactions() || self.inserted_owner(parent) != self.root {
            return;
        }
        let candidates = self.custom_candidates(fragment, None);
        if candidates.is_empty() || self.in_template_contents(parent) {
            return;
        }
        self.script_state
            .reactions
            .extend(candidates.into_iter().map(Reaction::Created));
    }

    /// Whether `node`'s shadow-including root is some template's contents.
    pub(super) fn in_template_contents(&self, node: NodeId) -> bool {
        let Some(top) = self.shadow_including_root(node) else {
            return false;
        };
        matches!(self.node(top).kind, NodeKind::Fragment) && self.template_contents.contains(&top)
    }

    /// Whether tree changes under the arena's document must be recorded.
    pub(super) fn records_reactions(&self) -> bool {
        !self.script_state.defined.is_empty()
    }

    /// Records an attribute change of a candidate element when its definition
    /// observes `local`. `old` and `value` are None when the attribute was
    /// absent or is removed.
    pub(super) fn record_attribute_reaction(
        &mut self,
        node: NodeId,
        local: &str,
        namespace: Option<&str>,
        old: Option<String>,
        value: Option<&str>,
    ) {
        let observed = matches!(&self.node(node).kind, NodeKind::Element(e)
            if e.name.ns == html5ever::ns!(html)
                && self.script_state.defined.get(&*e.name.local).is_some_and(|obs| obs.contains(local)));
        if observed {
            self.script_state.reactions.push(Reaction::Attribute {
                node,
                local: local.to_owned(),
                namespace: namespace.map(str::to_owned),
                old,
                value: value.map(str::to_owned),
            });
        }
    }

    /// Defines `name` (custom element names are lowercase ASCII-ish, so the
    /// HTML parser's lowercased local names match), with its observed attribute
    /// names (empty if it does not observe attributes).
    pub(crate) fn define_custom_name(
        &mut self,
        name: &str,
        observed: aero_style::FxHashSet<String>,
    ) {
        self.script_state.defined.insert(name.to_owned(), observed);
    }
    pub(crate) fn reactions_pending(&self) -> bool {
        !self.script_state.reactions.is_empty()
    }
    pub(crate) fn take_reactions(&mut self) -> Vec<Reaction> {
        std::mem::take(&mut self.script_state.reactions)
    }

    /// The defined candidates among the shadow-including inclusive
    /// descendants of `root` named `name` (any defined name when None), for
    /// upgrades when a name is defined or a subtree is cloned.
    pub(crate) fn custom_candidates(&self, root: NodeId, name: Option<&str>) -> Vec<NodeId> {
        if self.custom_tag_names.is_empty() {
            return Vec::new();
        }
        if let Some(name) = name {
            if !self
                .custom_tag_names
                .iter()
                .any(|local| &**local == name)
            {
                return Vec::new();
            }
        }
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(node) = self.get(id) else {
                continue;
            };
            if let NodeKind::Element(e) = &node.kind
                && e.name.ns == html5ever::ns!(html)
                && e.name.local.contains('-')
                && name.map_or_else(
                    || self.script_state.defined.contains_key(&*e.name.local),
                    |name| &*e.name.local == name,
                )
            {
                out.push(id);
            }
            let mut child = node.last_child;
            while let Some(c) = child {
                stack.push(c);
                child = self.node(c).previous_sibling;
            }
            if let Some(shadow) = self.shadow_root(id) {
                stack.push(shadow);
            }
        }
        out
    }

    pub(crate) fn set_adopted_sheets(&mut self, root: NodeId, sheets: Vec<Arc<str>>) {
        // A shadow root's sheets apply only to its host and the flat subtree
        // below it: stamping the host (and the root) restyles exactly those.
        // The document's apply everywhere.
        match self.shadow_data(root).map(|data| data.host) {
            Some(host) => {
                self.get_mut(root);
                self.get_mut(host);
                self.touch_sheets();
            }
            None => self.touch_flat_tree(),
        }
        if sheets.is_empty() {
            self.script_state.adopted.remove(&root);
        } else {
            self.script_state.adopted.insert(root, sheets);
        }
    }
    /// The sheets adopted by `root` (the arena's document or a shadow root).
    pub(crate) fn adopted_sheets(&self, root: NodeId) -> &[Arc<str>] {
        self.script_state
            .adopted
            .get(&root)
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn set_sheet_text(&mut self, owner: NodeId, text: Option<String>) {
        match self
            .tree_root(owner)
            .and_then(|root| self.shadow_data(root).map(|data| (root, data.host)))
        {
            Some((root, host)) => {
                self.get_mut(root);
                self.get_mut(host);
                self.touch_sheets();
            }
            None => self.touch_flat_tree(),
        }
        match text {
            Some(text) => {
                self.script_state.sheet_text.insert(owner, text);
            }
            None => {
                self.script_state.sheet_text.remove(&owner);
            }
        }
    }
    pub(crate) fn sheet_text(&self, owner: NodeId) -> Option<&str> {
        self.script_state.sheet_text.get(&owner).map(String::as_str)
    }
    /// A change of a `<style>` element's text recreates its sheet.
    pub(super) fn reset_sheet_text(&mut self, node: NodeId) {
        if self.script_state.sheet_text.is_empty() {
            return;
        }
        let mut current = Some(node);
        while let Some(id) = current {
            if self.script_state.sheet_text.remove(&id).is_some() {
                return;
            }
            current = self.get(id).and_then(|n| n.parent);
        }
    }
}
