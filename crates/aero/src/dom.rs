//! An index-based DOM arena. Detaching a node preserves its identity and storage.
use html5ever::{Attribute, QualName};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DOCUMENT: AtomicU64 = AtomicU64::new(1);
#[cfg(feature = "script")]
pub(crate) mod custom;
#[cfg(any(feature = "script", test))]
pub(crate) mod events;
mod forms;
pub(crate) mod mutation;
pub mod shadow;
mod slots;
pub use forms::{ControlState, InputType};
use mutation::{Mutation, MutationObservers};

/// Slots are never reused yet; a nonzero generation gives `Option<NodeId>` a
/// niche (16 bytes, not 24), which keeps nodes' tree links small.
const FIRST_GENERATION: std::num::NonZeroU32 = std::num::NonZeroU32::MIN;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeId {
    document: u64,
    index: u32,
    generation: std::num::NonZeroU32,
}
impl NodeId {
    #[cfg(feature = "script")]
    /// The id of the arena (`Document`) that owns this node.
    pub(crate) fn arena(self) -> u64 {
        self.document
    }

    /// The slot generation the id was made for.
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn generation(self) -> u32 {
        self.generation.get()
    }

    /// The node's slot in its arena: dense, so per-node tables can be vectors
    /// (compare the whole id to tell reused slots apart).
    pub(crate) fn arena_index(self) -> usize {
        self.index as usize
    }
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
    pub(crate) inline_style: Option<Box<crate::script::cssom::DeclarationBlock>>,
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
    /// Live state of a form control (value and its dirty flag, checkedness,
    /// selectedness, text selection), created on first change. Cloning an
    /// element copies it, as the HTML cloning steps of input, textarea and
    /// option do. Read it through the `Document` form methods (dom/forms.rs).
    pub control: Option<Box<ControlState>>,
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
    generation: std::num::NonZeroU32,
    node: Option<Node>,
    /// `Document::version` right after the node was last mutably accessed.
    touched: u64,
    /// The render generation (`Document::begin_render`) of the latest
    /// mutable access to the node or a descendant (shadow trees count for
    /// their host): a subtree whose stamp is no newer than a render's is
    /// unchanged since it.
    desc_gen: u32,
}

/// Slots per `Document::summary_blocks` entry.
const SUMMARY_BLOCK: usize = 64;

#[derive(Debug)]
pub struct Document {
    id: u64,
    slots: Vec<Slot>,
    /// Parallel to `slots`: `Document::version` right after the slot's own
    /// attributes/text/`:empty` state changed (not bumped on child-list
    /// appends/removals that preserve `:empty`). Kept out of `Slot` so `Slot`
    /// stays ≤ 192 bytes.
    self_touched: Vec<u64>,
    /// Bumped on every mutable node access (tree links, attributes, data), so
    /// an unchanged value proves cached tree reads are still current.
    version: u64,
    /// Document version of the latest mutation reaching `self.root` (or a
    /// flat-tree / sheet / detached-image change). Detached-only mutations do
    /// not bump this, so layout observations of the connected tree stay valid.
    connected_version: u64,
    /// The version of the last change to the flat tree or style inputs that
    /// does not go through a node (shadow attachment, manual slot assignment,
    /// sheet edits): layout results kept across versions are all stale then.
    flat_epoch: u64,
    /// Document version of the latest node detachment (`detach` /
    /// `detach_all_children_batch`), so pure appends can keep forward
    /// `:nth-child` / `:first-child` invariants without re-cascading earlier siblings.
    child_removed_epoch: u64,
    /// Document version of the latest stylesheet, `<base>` or shadow-root
    /// change that can alter the document's `Stylist`.
    sheet_epoch: u64,
    /// Document version of the latest `<img>`, `<video>`, `<picture>`, `<source>`,
    /// `<base>`, or detached-image change.
    image_epoch: u64,
    /// Document version of the latest `<svg>` tree or shadow-root change.
    svg_epoch: u64,
    /// Monotonic counter bumped whenever any element's `id` or an `id`-bearing
    /// subtree's connectivity changes.
    id_epoch: u64,
    pub root: NodeId,
    pub quirks: html5ever::interface::QuirksMode,
    pub parse_errors: Vec<String>,
    /// User interaction state matched by `:hover`, `:active`, `:focus` and `:target`.
    pub interaction: Interaction,
    /// Scroll positions of scroll containers other than the viewport. They
    /// move painted content only, so changing one needs no new layout.
    pub scroll_offsets: ScrollOffsets,
    pub(crate) observers: MutationObservers,
    pub(crate) shadows: shadow::ShadowTrees,
    #[cfg(feature = "script")]
    disabled_styles: aero_style::FxHashSet<NodeId>,
    /// Custom element reactions, adopted and CSSOM-edited sheets (dom/custom.rs).
    #[cfg(feature = "script")]
    pub(crate) script_state: custom::ScriptState,
    /// Node documents other than `root`. Scripts can create further Document
    /// nodes in this arena (DOMParser, createHTMLDocument); their nodes, and
    /// nodes created by or adopted into them, are listed here. Empty for
    /// ordinary pages, so insertion only checks it when it has entries or the
    /// new parent is itself a Document.
    owners: aero_style::FxHashMap<NodeId, NodeId>,
    /// Some HTML input or option element was created in this arena, so tree
    /// changes run the form insertion steps (dom/forms.rs).
    form_controls: bool,
    /// Some HTML `base` element was created in this arena (see `base_href`).
    base_elements: bool,
    /// Some HTML `img` element was created in this arena (script then
    /// watches image loads).
    img_elements: bool,
    /// An HTML video or audio element was created (script watches them).
    media_elements: bool,
    /// Some `canvas` element was created in this arena (drawing changes how
    /// it paints without touching it).
    canvas_elements: bool,
    /// Every element of the arena (connected or not) by its `id` attribute.
    /// All HTML `<img>` and `<video>` elements created in this arena (tracked
    /// so image discovery never walks unrelated DOM nodes).
    media_image_nodes: Vec<NodeId>,
    /// All SVG `<svg>` elements created in this arena (tracked so inline SVG
    /// discovery never walks unrelated DOM nodes).
    svg_root_nodes: Vec<NodeId>,
    /// Local names of HTML elements containing `-` ever created in this arena,
    /// so `custom_candidates(root, Some(name))` returns empty in O(1) when
    /// `name` has never appeared in the document.
    custom_tag_names: aero_style::FxHashSet<html5ever::LocalName>,
    ids: aero_style::FxHashMap<Box<str>, Vec<NodeId>>,
    /// Per slot, a 128-bit Bloom summary of the element's attribute names,
    /// attribute name/value pairs and class tokens (`attribute_summary`), so
    /// queries can skip elements without scanning their attributes.
    summaries: Vec<u128>,
    /// Per block of `SUMMARY_BLOCK` slots, the union of their summaries, so a
    /// scan skips blocks without a candidate. Kept exact by `set_summary`.
    summary_blocks: Vec<u128>,
    /// Roots of subtrees removed from a parent since the last
    /// `reclaim_detached` (they may have been inserted again since).
    detached: Vec<NodeId>,
    /// Recently detached subtree roots with the document version at detach time,
    /// used by incremental `StyleTable` to clear styles of detached elements.
    recent_detached: Vec<(u64, NodeId)>,
    recent_detached_overflow: u64,
    /// Detached roots `reclaim_detached` could not free because something
    /// named a node in them (see `kept_roots`).
    kept_detached: Vec<NodeId>,
    /// Contents fragments of template elements (never reclaimed on their own).
    template_contents: aero_style::FxHashSet<NodeId>,
    /// Slots freed by `reclaim_detached`, reused by `create`.
    free: Vec<u32>,
    /// Streaming parsers building into this document (they hold open
    /// elements by id, so nothing is reclaimed meanwhile).
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) parsers: u32,
    /// The current render generation (see `Slot::desc_gen`); renders run with
    /// a shared borrow, so it is atomic.
    render_gen: std::sync::atomic::AtomicU32,
}

/// The summary bit of one attribute fact (`kind` 0: name, 1: name and value,
/// 2: class token).
pub(crate) fn summary_bit(kind: u8, name: &str, value: &str) -> u128 {
    use std::hash::{BuildHasher, Hash, Hasher};
    let mut hasher = aero_style::FxBuildHasher.build_hasher();
    kind.hash(&mut hasher);
    for b in name.bytes() {
        hasher.write_u8(b.to_ascii_lowercase());
    }
    value.hash(&mut hasher);
    let h = hasher.finish();
    1u128 << ((h ^ (h >> 29)) % 128)
}

fn attribute_summary(element: &Element) -> u128 {
    let mut bits = 0;
    for attr in &element.attrs {
        if !attr.name.ns.is_empty() {
            continue;
        }
        let name = &*attr.name.local;
        bits |= summary_bit(0, name, "") | summary_bit(1, name, &attr.value);
        if attr.name.local == html5ever::local_name!("class") {
            for token in attr.value.split_ascii_whitespace() {
                bits |= summary_bit(2, token, "");
            }
        }
    }
    bits
}

/// The scroll position (`scrollLeft`, `scrollTop`) of each scrolled scroll
/// container, by element; elements at (0, 0) have no entry.
pub type ScrollOffsets = aero_style::FxHashMap<NodeId, (f32, f32)>;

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
    /// The dialog shown last with `showModal()` and still open (`:modal`).
    pub modal: Option<NodeId>,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

/// Elements other machinery names by id (loads, frames, form association,
/// templates…): never freed by `reclaim_detached`.
#[cfg_attr(not(feature = "script"), allow(dead_code))]
fn is_tracked(element: &Element) -> bool {
    element.template.is_some()
        || matches!(
            &*element.name.local,
            "script"
                | "style"
                | "link"
                | "iframe"
                | "frame"
                | "object"
                | "embed"
                | "img"
                | "video"
                | "audio"
                | "source"
                | "template"
                | "base"
                | "meta"
                | "svg"
                | "canvas"
                | "form"
        )
}

impl Document {
    pub fn create_html_element(&mut self, tag: &str) -> Result<NodeId, &'static str> {
        let mut chars = tag.chars();
        let Some(first) = chars.next() else {
            return Err("invalid element name");
        };
        let valid_start =
            first.is_ascii_alphabetic() || matches!(first, '_' | ':') || !first.is_ascii();
        let valid_rest = chars.all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.') || !c.is_ascii()
        });
        if !valid_start || !valid_rest {
            return Err("invalid element name");
        }
        let name = QualName::new(None, html5ever::ns!(html), tag.to_ascii_lowercase().into());
        Ok(self.create_element(name))
    }

    /// A new element with the qualified name `name` (createElementNS; the
    /// caller validated it). An HTML `template` gets its contents fragment.
    pub fn create_element(&mut self, name: QualName) -> NodeId {
        let template = (name.ns == html5ever::ns!(html) && &*name.local == "template")
            .then(|| self.create(NodeKind::Fragment));
        self.create(NodeKind::Element(Element {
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
            control: None,
        }))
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
        let form_before = self.form_attribute_changing(id, &name);
        let old_needed = active
            && self
                .observers
                .wants_old_value("attributes", &self.ancestors(id), Some(&name));
        #[cfg(feature = "script")]
        let reaction_old = (self.records_reactions() && self.reaction_candidate(id)).then(|| {
            match &self.node(id).kind {
                NodeKind::Element(element) => element.attr(&name).map(str::to_owned),
                _ => None,
            }
        });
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
        let old_id = (name == "id").then(|| element.attr("id").map(Box::<str>::from));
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
        if let Some(old_id) = old_id {
            self.index_id(id, old_id.as_deref(), Some(value));
        }
        self.refresh_summary(id);
        self.slot_attribute_changed(id, &name, previous_slot);
        if active {
            self.queue_mutation(Mutation::value(
                "attributes",
                id,
                Some(name.clone()),
                None,
                old,
            ));
        }
        self.form_attribute_changed(id, &name, form_before);
        #[cfg(feature = "script")]
        self.frame_attribute_changed(id, &name);
        #[cfg(feature = "script")]
        self.image_source_changed(id, &name);
        #[cfg(feature = "script")]
        if let Some(old) = reaction_old {
            self.record_attribute_reaction(id, &name, None, old, Some(value));
        }
        Ok(())
    }

    pub fn remove_attribute(&mut self, id: NodeId, name: &str) -> Result<(), &'static str> {
        let active = self.observers.active();
        #[cfg(feature = "script")]
        let recording = self.records_reactions();
        let name = self.attribute_name(id, name)?;
        let previous_slot = (name == "slot").then(|| self.assigned_slot(id)).flatten();
        let form_before = self.form_attribute_changing(id, &name);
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
        let old_id = (name == "id")
            .then(|| element.attr("id").map(Box::<str>::from))
            .flatten();
        #[cfg(feature = "script")]
        let reaction_old = recording.then(|| element.attr(&name).map(str::to_owned));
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
        if let Some(old_id) = old_id {
            self.index_id(id, Some(&old_id), None);
        }
        #[cfg(feature = "script")]
        if existed && name == "type" {
            self.disabled_styles.remove(&id);
        }
        if existed {
            self.slot_attribute_changed(id, &name, previous_slot);
        }
        if active && existed {
            self.queue_mutation(Mutation::value(
                "attributes",
                id,
                Some(name.clone()),
                None,
                old,
            ));
        }
        if existed {
            self.form_attribute_changed(id, &name, form_before);
            #[cfg(feature = "script")]
            self.frame_attribute_changed(id, &name);
        }
        #[cfg(feature = "script")]
        if existed && let Some(old) = reaction_old {
            self.record_attribute_reaction(id, &name, None, old, None);
        }
        Ok(())
    }

    /// setAttributeNS: sets the attribute with `namespace` (empty for none)
    /// and local name `local`, keeping an existing attribute's prefix (a new
    /// one gets `prefix`). The caller validated the qualified name. No-
    /// namespace attributes with lowercase names take the `set_attribute`
    /// path (slot, form and stylesheet hooks).
    pub fn set_attribute_ns(
        &mut self,
        id: NodeId,
        namespace: &str,
        prefix: Option<&str>,
        local: &str,
        value: &str,
    ) -> Result<(), &'static str> {
        if namespace.is_empty() && !local.bytes().any(|b| b.is_ascii_uppercase()) {
            return self.set_attribute(id, local, value);
        }
        let active = self.observers.active();
        let old_needed = active
            && self
                .observers
                .wants_old_value("attributes", &self.ancestors(id), Some(local));
        let NodeKind::Element(element) = &mut self.get_mut(id).ok_or("invalid node")?.kind else {
            return Err("not an element");
        };
        let existing = element
            .attrs
            .iter_mut()
            .find(|a| &*a.name.ns == namespace && &*a.name.local == local);
        let old = match existing {
            Some(attribute) => {
                let old = attribute.value.to_string();
                attribute.value = value.into();
                Some(old)
            }
            None => {
                element.attrs.push(Attribute {
                    name: QualName::new(
                        prefix.map(Into::into),
                        namespace.to_owned().into(),
                        local.to_owned().into(),
                    ),
                    value: value.into(),
                });
                None
            }
        };
        let namespace = (!namespace.is_empty()).then(|| namespace.to_owned());
        if active {
            self.queue_mutation(Mutation::value(
                "attributes",
                id,
                Some(local.to_owned()),
                namespace.clone(),
                old.clone().filter(|_| old_needed),
            ));
        }
        self.refresh_summary(id);
        #[cfg(feature = "script")]
        if self.records_reactions() {
            self.record_attribute_reaction(id, local, namespace.as_deref(), old, Some(value));
        }
        Ok(())
    }

    /// removeAttributeNS: removes the attribute with `namespace` (empty for
    /// none) and local name `local`.
    pub fn remove_attribute_ns(
        &mut self,
        id: NodeId,
        namespace: &str,
        local: &str,
    ) -> Result<(), &'static str> {
        if namespace.is_empty() && !local.bytes().any(|b| b.is_ascii_uppercase()) {
            return self.remove_attribute(id, local);
        }
        let active = self.observers.active();
        let old_needed = active
            && self
                .observers
                .wants_old_value("attributes", &self.ancestors(id), Some(local));
        let NodeKind::Element(element) = &mut self.get_mut(id).ok_or("invalid node")?.kind else {
            return Err("not an element");
        };
        let Some(index) = element
            .attrs
            .iter()
            .position(|a| &*a.name.ns == namespace && &*a.name.local == local)
        else {
            return Ok(());
        };
        let old = element.attrs.remove(index).value.to_string();
        if namespace.is_empty() && local == "id" {
            self.index_id(id, Some(&old), None);
        }
        self.refresh_summary(id);
        let namespace = (!namespace.is_empty()).then(|| namespace.to_owned());
        if active {
            self.queue_mutation(Mutation::value(
                "attributes",
                id,
                Some(local.to_owned()),
                namespace.clone(),
                old_needed.then(|| old.clone()),
            ));
        }
        #[cfg(feature = "script")]
        if self.records_reactions() {
            self.record_attribute_reaction(id, local, namespace.as_deref(), Some(old), None);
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
            let added_id = (namespace.is_none() && name == "id").then(|| attr.value.to_string());
            element.attrs.push(attr);
            if let Some(value) = added_id {
                self.index_id(id, None, Some(&value));
            }
            self.refresh_summary(id);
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
        self.element_by_id_in(self.root, value)
    }
    /// getElementById on `document`, which may be a Document node other than
    /// `root` (see `owners`).
    /// Frees the subtrees removed from their parents since the last call that
    /// are still parentless and that nothing outside the arena can name:
    /// `referenced` is true for nodes script holds (handles) or the host
    /// tracks. Subtrees holding a node named elsewhere (interaction targets,
    /// pending mutation records or custom element reactions, observer
    /// registrations, pending slotchange signals) are kept whole in
    /// `kept_detached`, where `sweep_roots` finds them again once script let
    /// go of them. Elements other machinery tracks by id (scripts, style and
    /// link elements, frames, media, templates, forms…) are not freed: they
    /// are cut out of the freed subtree and stay as parentless roots. Shadow
    /// trees of freed hosts are freed with them. Freed slots get a new
    /// generation, so stale ids stop resolving, and `create` reuses them.
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn reclaim_detached(&mut self, referenced: impl Fn(NodeId) -> bool) -> usize {
        if self.detached.is_empty() {
            return 0;
        }
        let roots = std::mem::take(&mut self.detached);
        // Streaming parsers hold open elements by id.
        if self.parsers > 0 {
            let parentless = roots
                .into_iter()
                .filter(|&id| self.get(id).is_some_and(|node| node.parent.is_none()))
                .collect::<Vec<_>>();
            self.kept_detached.extend(parentless);
            return 0;
        }
        let named = self.named_elsewhere();
        let ui = self.interaction;
        let targets = [ui.hover, ui.active, ui.focus, ui.target];
        let mut freed = 0;
        let mut nodes = Vec::new();
        let mut orphans = Vec::new();
        'roots: for root in roots {
            let Some(node) = self.get(root) else {
                continue;
            };
            // A shadow root is parentless but part of its host's subtree:
            // freed with the host, kept with it, never a root of its own.
            if node.parent.is_some() || root == self.root || self.shadow_data(root).is_some() {
                continue;
            }
            nodes.clear();
            orphans.clear();
            let mut pending = vec![(root, false)];
            while let Some((id, via_host)) = pending.pop() {
                let Some(node) = self.get(id) else {
                    continue 'roots;
                };
                if referenced(id)
                    || targets.contains(&Some(id))
                    || named.contains(&id)
                    || self.observers.observes(id)
                    || self.shadows.signal_set.contains(&id)
                {
                    self.kept_detached.push(root);
                    continue 'roots;
                }
                match &node.kind {
                    NodeKind::Element(element) => {
                        if is_tracked(element) {
                            if id == root {
                                continue 'roots;
                            }
                            orphans.push(id);
                            continue;
                        }
                        if let Some(shadow) = self.shadow_root(id).as_ref() {
                            pending.push((*shadow, true));
                        }
                    }
                    NodeKind::Text(_) | NodeKind::Comment(_) => {}
                    NodeKind::Fragment if via_host => {}
                    // A plain fragment left behind (innerHTML parses into
                    // one); template contents and shadow roots stay.
                    NodeKind::Fragment
                        if id == root
                            && !self.template_contents.contains(&id)
                            && self.shadow_data(id).is_none() => {}
                    _ => {
                        if id == root {
                            continue 'roots;
                        }
                        orphans.push(id);
                        continue;
                    }
                }
                nodes.push(id);
                let mut child = node.first_child;
                while let Some(c) = child {
                    pending.push((c, false));
                    child = self.get(c).and_then(|n| n.next_sibling);
                }
            }
            // Tracked nodes leave the freed subtree as roots of their own.
            for &orphan in &orphans {
                if self.get(orphan).and_then(|n| n.parent).is_some() {
                    let _ = self.detach_with_observers(orphan, false);
                }
            }
            let mut dirty_blocks: Vec<usize> = Vec::new();
            for &id in &nodes {
                if let Some(block) = self.free_node_deferred_summary(id)
                    && dirty_blocks.last() != Some(&block)
                {
                    dirty_blocks.push(block);
                }
                freed += 1;
            }
            if !dirty_blocks.is_empty() {
                dirty_blocks.sort_unstable();
                dirty_blocks.dedup();
                for block in dirty_blocks {
                    self.recompute_summary_block(block);
                }
            }
        }
        freed
    }

    /// Nodes named by pending mutation records or custom element reactions.
    #[cfg_attr(not(feature = "script"), allow(dead_code, unused_mut))]
    fn named_elsewhere(&self) -> aero_style::FxHashSet<NodeId> {
        let mut named = self.observers.named_nodes();
        #[cfg(feature = "script")]
        for reaction in &self.script_state.reactions {
            named.insert(reaction.node());
        }
        named
    }

    /// Detached roots kept by `reclaim_detached` (some node in them was
    /// referenced), still parentless, without duplicates. They stay kept;
    /// `requeue_kept` gives them to the next `reclaim_detached`.
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn kept_roots(&mut self) -> Vec<NodeId> {
        let mut seen = aero_style::FxHashSet::default();
        let root = self.root;
        let kept = std::mem::take(&mut self.kept_detached);
        let kept: Vec<NodeId> = kept
            .into_iter()
            .filter(|&id| {
                id != root
                    && self.get(id).is_some_and(|node| node.parent.is_none())
                    && self.shadow_data(id).is_none()
                    && seen.insert(id)
            })
            .collect();
        self.kept_detached = kept.clone();
        kept
    }

    /// Moves the kept roots back to the reclaim queue (after script released
    /// handles in them).
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn requeue_kept(&mut self) {
        let kept = std::mem::take(&mut self.kept_detached);
        self.detached.extend(kept);
    }

    /// Shadow-including inclusive descendants of a detached root, the subtree
    /// `reclaim_detached` would free together.
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn detached_subtree(&self, root: NodeId, mut f: impl FnMut(NodeId)) {
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            let Some(node) = self.get(id) else {
                continue;
            };
            f(id);
            if let Some(shadow) = self.shadow_root(id).as_ref() {
                pending.push(*shadow);
            }
            let mut child = node.first_child;
            while let Some(c) = child {
                pending.push(c);
                child = self.get(c).and_then(|n| n.next_sibling);
            }
        }
    }

    /// Records `fragment` as a template's contents (set after creation).
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn mark_template_content(&mut self, fragment: NodeId) {
        self.template_contents.insert(fragment);
    }

    /// Live nodes of the arena (slots minus freed ones), what node budgets
    /// count.
    pub fn live_len(&self) -> usize {
        self.slots.len() - self.free.len()
    }

    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    fn free_node_deferred_summary(&mut self, id: NodeId) -> Option<usize> {
        let index = id.index as usize;
        let id_value = match self.get(id).map(|n| &n.kind) {
            Some(NodeKind::Element(element)) => element.attr("id").map(str::to_owned),
            _ => None,
        };
        if let Some(value) = id_value {
            self.index_id(id, Some(&value), None);
        }
        if !self.owners.is_empty() {
            self.owners.remove(&id);
        }
        if !self.scroll_offsets.is_empty() {
            self.scroll_offsets.remove(&id);
        }
        if !self.template_contents.is_empty() {
            self.template_contents.remove(&id);
        }
        self.forget_shadow_state(id);
        #[cfg(feature = "script")]
        if !self.disabled_styles.is_empty() {
            self.disabled_styles.remove(&id);
        }
        let dirty_block = if index < self.summaries.len() {
            let old = std::mem::replace(&mut self.summaries[index], 0);
            (old != 0).then_some(index / SUMMARY_BLOCK)
        } else {
            None
        };
        let slot = &mut self.slots[index];
        slot.node = None;
        // A slot whose generations ran out stays empty.
        if let Some(next) = slot.generation.checked_add(1) {
            slot.generation = next;
            self.free.push(id.index);
        }
        dirty_block
    }

    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    fn recompute_summary_block(&mut self, block: usize) {
        if block < self.summary_blocks.len() {
            let start = block * SUMMARY_BLOCK;
            let end = (start + SUMMARY_BLOCK).min(self.summaries.len());
            self.summary_blocks[block] = self.summaries[start..end].iter().fold(0, |a, &b| a | b);
        }
    }

    /// Recomputes `node`'s attribute summary after an attribute change.
    fn refresh_summary(&mut self, node: NodeId) {
        let bits = match self.get(node).map(|n| &n.kind) {
            Some(NodeKind::Element(element)) => attribute_summary(element),
            _ => return,
        };
        if (node.index as usize) < self.summaries.len() {
            self.set_summary(node.index as usize, bits);
        }
    }

    /// Stores slot `index`'s summary and keeps its block union exact.
    fn set_summary(&mut self, index: usize, bits: u128) {
        let old = std::mem::replace(&mut self.summaries[index], bits);
        let block = index / SUMMARY_BLOCK;
        if self.summary_blocks.len() <= block {
            self.summary_blocks.resize(block + 1, 0);
        }
        if old & !bits == 0 {
            self.summary_blocks[block] |= bits;
        } else {
            let start = block * SUMMARY_BLOCK;
            let end = (start + SUMMARY_BLOCK).min(self.summaries.len());
            self.summary_blocks[block] = self.summaries[start..end].iter().fold(0, |a, &b| a | b);
        }
    }

    /// Elements of the arena whose summary has all of `bits` (a superset of
    /// those with the facts the bits stand for), in arena order, or `None`
    /// past `limit` of them.
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn elements_with_summary(&self, bits: u128, limit: usize) -> Option<Vec<NodeId>> {
        let mut out = Vec::new();
        for (block, &union) in self.summary_blocks.iter().enumerate() {
            if union & bits != bits {
                continue;
            }
            let start = block * SUMMARY_BLOCK;
            let end = (start + SUMMARY_BLOCK).min(self.summaries.len());
            for (index, &summary) in self.summaries[start..end].iter().enumerate() {
                if summary & bits == bits {
                    if out.len() == limit {
                        return None;
                    }
                    let index = start + index;
                    out.push(NodeId {
                        document: self.id,
                        index: index as u32,
                        generation: self.slots[index].generation,
                    });
                }
            }
        }
        Some(out)
    }

    /// Whether `node` is a tree descendant of `root` (not `root` itself).
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    pub(crate) fn is_descendant_of(&self, node: NodeId, root: NodeId) -> bool {
        let mut up = self.get(node).and_then(|n| n.parent);
        while let Some(at) = up {
            if at == root {
                return true;
            }
            up = self.get(at).and_then(|n| n.parent);
        }
        false
    }

    /// Moves `node` from the `old` id's list to the `new` one's.
    fn index_id(&mut self, node: NodeId, old: Option<&str>, new: Option<&str>) {
        if old != new {
            self.id_epoch = self.id_epoch.wrapping_add(1);
        }
        if let Some(old) = old
            && let Some(list) = self.ids.get_mut(old)
        {
            list.retain(|&n| n != node);
            if list.is_empty() {
                self.ids.remove(old);
            }
        }
        if let Some(new) = new {
            self.ids.entry(new.into()).or_default().push(node);
        }
    }

    /// The elements with id `value` under `root` (tree descendants only) if
    /// the index answers alone: `None` when several elements of the arena
    /// share the value and more than one is under `root` (tree order decides).
    pub(crate) fn indexed_ids_under(&self, root: NodeId, value: &str) -> Option<Option<NodeId>> {
        let Some(list) = self.ids.get(value) else {
            return Some(None);
        };
        if list.len() > 16 {
            return None;
        }
        let mut found = None;
        for &node in list {
            let mut up = self.get(node).and_then(|n| n.parent);
            while let Some(at) = up {
                if at == root {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(node);
                    break;
                }
                up = self.get(at).and_then(|n| n.parent);
            }
        }
        Some(found)
    }

    pub(crate) fn element_by_id_in(&self, document: NodeId, value: &str) -> Option<NodeId> {
        if value.is_empty() {
            return None;
        }
        if let Some(found) = self.indexed_ids_under(document, value) {
            return found;
        }
        let mut pending = vec![document];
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
            self_touched: Vec::new(),
            version: 0,
            connected_version: 0,
            flat_epoch: 0,
            child_removed_epoch: 0,
            sheet_epoch: 0,
            image_epoch: 0,
            svg_epoch: 0,
            id_epoch: 0,
            root: NodeId {
                document: id,
                index: 0,
                generation: FIRST_GENERATION,
            },
            quirks: html5ever::interface::QuirksMode::NoQuirks,
            parse_errors: Vec::new(),
            interaction: Interaction::default(),
            scroll_offsets: ScrollOffsets::default(),
            observers: MutationObservers::default(),
            shadows: shadow::ShadowTrees::default(),
            #[cfg(feature = "script")]
            disabled_styles: Default::default(),
            #[cfg(feature = "script")]
            script_state: Default::default(),
            owners: Default::default(),
            form_controls: false,
            base_elements: false,
            img_elements: false,
            media_elements: false,
            canvas_elements: false,
            media_image_nodes: Vec::new(),
            svg_root_nodes: Vec::new(),
            custom_tag_names: Default::default(),
            ids: Default::default(),
            summaries: Vec::new(),
            summary_blocks: Vec::new(),
            detached: Vec::new(),
            recent_detached: Vec::new(),
            recent_detached_overflow: 0,
            kept_detached: Vec::new(),
            template_contents: Default::default(),
            free: Vec::new(),
            parsers: 0,
            render_gen: std::sync::atomic::AtomicU32::new(1),
        };
        doc.root = doc.create(NodeKind::Document);
        doc
    }

    #[cfg(feature = "script")]
    /// The id shared by every `NodeId` of this arena.
    pub(crate) fn arena_id(&self) -> u64 {
        self.id
    }
    /// The node document: None for Document nodes, `root` unless the node was
    /// created by or adopted into another Document node of this arena.
    pub(crate) fn owner_document(&self, node: NodeId) -> Option<NodeId> {
        if matches!(self.get(node)?.kind, NodeKind::Document) {
            return None;
        }
        Some(self.owners.get(&node).copied().unwrap_or(self.root))
    }
    /// The document that children inserted into `parent` belong to.
    fn inserted_owner(&self, parent: NodeId) -> NodeId {
        if matches!(self.node(parent).kind, NodeKind::Document) {
            parent
        } else {
            self.owners.get(&parent).copied().unwrap_or(self.root)
        }
    }
    /// Sets the node document of `node`'s subtree (with shadow roots and
    /// template contents) to `document`, a Document node of this arena.
    pub(crate) fn adopt_into(&mut self, node: NodeId, document: NodeId) {
        let mut pending = vec![node];
        while let Some(id) = pending.pop() {
            if id == self.root || matches!(self.node(id).kind, NodeKind::Document) {
                continue;
            }
            if document == self.root {
                self.owners.remove(&id);
            } else {
                self.owners.insert(id, document);
            }
            pending.extend(self.children(id));
            if let NodeKind::Element(element) = &self.node(id).kind
                && let Some(content) = element.template
            {
                pending.push(content);
            }
            if let Some(root) = self.shadow_root(id) {
                pending.push(root);
            }
        }
    }
    /// Keeps a node inserted under `parent` in the parent's node document.
    fn adopt_inserted(&mut self, parent: NodeId, child: NodeId) {
        if self.owners.is_empty() && !matches!(self.node(parent).kind, NodeKind::Document) {
            return;
        }
        let owner = self.inserted_owner(parent);
        if self.owners.get(&child).copied().unwrap_or(self.root) != owner {
            self.adopt_into(child, owner);
        }
    }
    /// Whether the node's shadow-including root is any Document node of this
    /// arena (`isConnected`). Only `root` has a browsing context: script
    /// execution and stylesheet loading use `is_connected`.
    pub(crate) fn in_document(&self, node: NodeId) -> bool {
        self.shadow_including_root(node)
            .is_some_and(|root| matches!(self.node(root).kind, NodeKind::Document))
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }
    /// Changes whenever any node may have changed (see `version`).
    pub fn version(&self) -> u64 {
        self.version
    }
    /// Changes whenever a mutation reaches the connected document tree (or
    /// flat-tree / sheet / detached-image state).
    pub fn connected_version(&self) -> u64 {
        self.connected_version
    }
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn create(&mut self, kind: NodeKind) -> NodeId {
        #[cfg(feature = "script")]
        let mut frame = false;
        let mut template_content = None;
        let mut id_value = None;
        let mut summary = 0u128;
        let mut is_media_image = false;
        let mut is_svg_root = false;
        if let NodeKind::Element(element) = &kind {
            if element.name.ns == html5ever::ns!(html) {
                match &*element.name.local {
                    "input" | "option" => self.form_controls = true,
                    "base" => self.base_elements = true,
                    "img" => {
                        self.img_elements = true;
                        is_media_image = true;
                    }
                    "video" => {
                        self.media_elements = true;
                        is_media_image = true;
                    }
                    "audio" => self.media_elements = true,
                    "canvas" => self.canvas_elements = true,
                    #[cfg(feature = "script")]
                    "iframe" => frame = true,
                    local
                        if local.contains('-')
                            && !self.custom_tag_names.contains(&element.name.local) =>
                    {
                        self.custom_tag_names.insert(element.name.local.clone());
                    }
                    _ => {}
                }
            } else {
                if &*element.name.local == "canvas" {
                    self.canvas_elements = true;
                } else if &*element.name.local == "svg"
                    && &*element.name.ns == "http://www.w3.org/2000/svg"
                {
                    is_svg_root = true;
                }
            }
            template_content = element.template;
            id_value = element.attr("id").map(Box::<str>::from);
            summary = attribute_summary(element);
        }
        let reused = self.free.pop();
        let index =
            reused.unwrap_or_else(|| u32::try_from(self.slots.len()).expect("DOM arena exhausted"));
        if self.summaries.len() < self.slots.len() {
            self.summaries.resize(self.slots.len(), 0);
        }
        let node = Node {
            kind,
            parent: None,
            first_child: None,
            last_child: None,
            previous_sibling: None,
            next_sibling: None,
        };
        let generation = match reused {
            Some(index) => {
                // A fresh stamp: nothing kept for the slot's old node holds.
                self.version = self.version.wrapping_add(1);
                let render_gen = *self.render_gen.get_mut();
                let slot = &mut self.slots[index as usize];
                slot.touched = self.version;
                slot.desc_gen = render_gen;
                slot.node = Some(node);
                let generation = slot.generation;
                self.self_touched[index as usize] = self.version;
                self.set_summary(index as usize, summary);
                generation
            }
            None => {
                self.slots.push(Slot {
                    generation: FIRST_GENERATION,
                    touched: self.version,
                    desc_gen: *self.render_gen.get_mut(),
                    node: Some(node),
                });
                self.self_touched.push(self.version);
                self.summaries.push(0);
                self.set_summary(self.summaries.len() - 1, summary);
                FIRST_GENERATION
            }
        };
        let id = NodeId {
            document: self.id,
            index,
            generation,
        };
        if is_media_image {
            self.media_image_nodes.push(id);
        }
        if is_svg_root {
            self.svg_root_nodes.push(id);
        }
        if let Some(value) = id_value {
            self.id_epoch = self.id_epoch.wrapping_add(1);
            self.ids.entry(value).or_default().push(id);
        }
        #[cfg(feature = "script")]
        if frame {
            self.script_state.frames.elements.push(id);
            self.script_state.frames.dirty = true;
        }
        if let Some(content) = template_content {
            self.template_contents.insert(content);
        }
        // A node never inserted anywhere is a detached root too.
        #[cfg(any(feature = "script", test))]
        self.detached.push(id);
        id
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
        self.version = self.version.wrapping_add(1);
        let version = self.version;
        let index = id.index as usize;
        let slot = self
            .slots
            .get_mut(index)
            .filter(|s| s.generation == id.generation)?;
        slot.touched = version;
        self.self_touched[index] = version;
        // Character data belongs to its parent's state (`:empty`, text runs):
        // stamp the parent too, so readers need not fold over children.
        let (is_sheet, is_image, parent) = match &slot.node {
            Some(node) => match &node.kind {
                NodeKind::Element(e) => (
                    matches!(&*e.name.local, "style" | "link" | "base"),
                    matches!(
                        &*e.name.local,
                        "img" | "video" | "picture" | "source" | "base"
                    ),
                    None,
                ),
                _ => (false, false, node.parent),
            },
            None => (false, false, None),
        };
        let mut sheet_changed = is_sheet || self.shadow_data(id).is_some();
        if let Some(parent) = parent
            && let Some(slot) = self.slots.get_mut(parent.index as usize)
            && slot.generation == parent.generation
        {
            slot.touched = version;
            self.self_touched[parent.index as usize] = version;
            if let Some(Node {
                kind: NodeKind::Element(e),
                ..
            }) = &slot.node
                && &*e.name.local == "style"
            {
                sheet_changed = true;
            }
        }
        if sheet_changed {
            self.sheet_epoch = version;
        }
        if is_image {
            self.image_epoch = version;
        }
        self.mark_descendant_change(id);
        self.slots[index].node.as_mut()
    }

    /// Stamps `id` and its shadow-including ancestors with the current render
    /// generation, up to the first one already stamped: a stamped node's
    /// ancestors are stamped too, because linking a node under a new parent
    /// ends with a mutable access of that parent (`insert_with_observers`,
    /// `append_built`, `detach_with_observers`).
    fn mark_descendant_change(&mut self, mut id: NodeId) {
        let generation = *self.render_gen.get_mut();
        loop {
            if id == self.root {
                self.connected_version = self.version;
            }
            let Some(slot) = self
                .slots
                .get_mut(id.index as usize)
                .filter(|s| s.generation == id.generation)
            else {
                return;
            };
            if slot.desc_gen == generation {
                return;
            }
            slot.desc_gen = generation;
            match slot.node.as_ref().and_then(|n| n.parent) {
                Some(parent) => id = parent,
                None => match self.shadow_data(id) {
                    Some(data) => id = data.host,
                    None => return,
                },
            }
        }
    }

    /// Whether a `canvas` element was ever created in this arena.
    pub fn has_canvas_elements(&self) -> bool {
        self.canvas_elements
    }

    pub(crate) fn media_image_nodes(&self) -> &[NodeId] {
        &self.media_image_nodes
    }

    pub(crate) fn svg_root_nodes(&self) -> &[NodeId] {
        &self.svg_root_nodes
    }

    /// Starts a render (a cascade and layout that keeps results for the next
    /// one): returns its generation; later changes get a newer one.
    pub fn begin_render(&self) -> u32 {
        self.render_gen
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// The render generation of the latest change to `id` or its
    /// descendants (`u32::MAX` for a node not in this document).
    pub fn subtree_generation(&self, id: NodeId) -> u32 {
        if id.document != self.id {
            return u32::MAX;
        }
        self.slots
            .get(id.index as usize)
            .filter(|s| s.generation == id.generation)
            .map_or(u32::MAX, |s| s.desc_gen)
    }

    /// The document version right after `id` was last mutably accessed
    /// (`u64::MAX`, always newer, for a node not in this document).
    pub fn touched(&self, id: NodeId) -> u64 {
        if id.document != self.id {
            return u64::MAX;
        }
        self.slots
            .get(id.index as usize)
            .filter(|s| s.generation == id.generation)
            .map_or(u64::MAX, |s| s.touched)
    }

    /// Document version of the latest mutation to `id`'s own attributes, text,
    /// or `:empty` state (not bumped when children are added/removed without
    /// changing `:empty`).
    pub fn self_touched(&self, id: NodeId) -> u64 {
        if id.document != self.id {
            return u64::MAX;
        }
        let index = id.index as usize;
        self.slots
            .get(index)
            .filter(|s| s.generation == id.generation)
            .map_or(u64::MAX, |_| self.self_touched[index])
    }

    /// See `flat_epoch`.
    pub fn flat_epoch(&self) -> u64 {
        self.flat_epoch
    }

    /// See `child_removed_epoch`.
    pub fn child_removed_epoch(&self) -> u64 {
        self.child_removed_epoch
    }

    /// See `sheet_epoch`.
    pub fn sheet_epoch(&self) -> u64 {
        self.sheet_epoch
    }

    /// See `image_epoch`.
    pub fn image_epoch(&self) -> u64 {
        self.image_epoch
    }

    /// See `svg_epoch`.
    pub fn svg_epoch(&self) -> u64 {
        self.svg_epoch
    }

    /// See `id_epoch`.
    pub fn id_epoch(&self) -> u64 {
        self.id_epoch
    }

    #[cfg(feature = "script")]
    pub(crate) fn touch_sheets(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.sheet_epoch = self.version;
        self.connected_version = self.version;
    }

    #[cfg(feature = "script")]
    pub(crate) fn touch_images(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.image_epoch = self.version;
        self.connected_version = self.version;
    }

    /// Classifies `id` as (sheet-affecting, image-affecting, svg-affecting, has-id).
    fn node_epoch_flags(&self, id: NodeId) -> (bool, bool, bool, bool) {
        let shadow = self.shadow_root(id).is_some() || self.shadow_data(id).is_some();
        match self.get(id).map(|n| &n.kind) {
            Some(NodeKind::Element(e)) => {
                let local = &*e.name.local;
                let sheet = shadow || matches!(local, "style" | "link" | "base");
                let image =
                    shadow || matches!(local, "img" | "video" | "picture" | "source" | "base");
                let svg = shadow || local == "svg";
                let has_id = shadow || e.attr("id").is_some();
                (sheet, image, svg, has_id)
            }
            _ => (shadow, shadow, shadow, shadow),
        }
    }

    /// Accumulates `(sheet, image, svg, has_id)` flags over `root`'s subtree.
    fn collect_subtree_epochs(
        &self,
        root: NodeId,
        sheet: &mut bool,
        image: &mut bool,
        svg: &mut bool,
        has_id: &mut bool,
    ) {
        if *sheet && *image && *svg && *has_id {
            return;
        }
        let (s, i, v, h) = self.node_epoch_flags(root);
        *sheet |= s;
        *image |= i;
        *svg |= v;
        *has_id |= h;
        if !(*sheet && *image && *svg && *has_id)
            && let Some(first) = self.get(root).and_then(|n| n.first_child)
        {
            let mut stack = vec![first];
            while let Some(id) = stack.pop() {
                let (s, i, v, h) = self.node_epoch_flags(id);
                *sheet |= s;
                *image |= i;
                *svg |= v;
                *has_id |= h;
                if *sheet && *image && *svg && *has_id {
                    break;
                }
                if let Some(node) = self.get(id) {
                    if let Some(next) = node.next_sibling {
                        stack.push(next);
                    }
                    if let Some(child) = node.first_child {
                        stack.push(child);
                    }
                }
            }
        }
    }

    fn apply_epoch_flags(&mut self, sheet: bool, image: bool, svg: bool, has_id: bool) {
        let version = self.version;
        if sheet {
            self.sheet_epoch = version;
        }
        if image {
            self.image_epoch = version;
        }
        if svg {
            self.svg_epoch = version;
        }
        if has_id {
            self.id_epoch = self.id_epoch.wrapping_add(1);
        }
    }

    /// Stamps `sheet_epoch`, `image_epoch`, `svg_epoch`, and `id_epoch` if
    /// `root`'s subtree contains any matching elements or shadow roots.
    fn bump_subtree_epochs(&mut self, root: NodeId) {
        let (mut sheet, mut image, mut svg, mut has_id) = (false, false, false, false);
        self.collect_subtree_epochs(root, &mut sheet, &mut image, &mut svg, &mut has_id);
        self.apply_epoch_flags(sheet, image, svg, has_id);
    }

    /// Records a flat-tree or style change that no node access shows.
    pub(crate) fn touch_flat_tree(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.flat_epoch = self.version;
        self.sheet_epoch = self.version;
        self.image_epoch = self.version;
        self.svg_epoch = self.version;
        self.id_epoch = self.id_epoch.wrapping_add(1);
        self.connected_version = self.version;
    }

    pub fn node(&self, id: NodeId) -> &Node {
        self.get(id).expect("valid owned node")
    }
    fn node_mut(&mut self, id: NodeId) -> &mut Node {
        self.get_mut(id).expect("valid owned node")
    }
    /// Mutates tree-link pointers on a sibling node without stamping its own
    /// `touched` or `desc_gen` (the parent and inserted node are already stamped).
    fn node_link_mut(&mut self, id: NodeId) -> &mut Node {
        self.slots
            .get_mut(id.index as usize)
            .filter(|s| s.generation == id.generation)
            .and_then(|s| s.node.as_mut())
            .expect("valid owned node")
    }

    /// Stamps a parent's child-list mutation (`touched` + `desc_gen` +
    /// `connected_version`), bumping `self_touched` only when `bump_self` is
    /// true (`:empty` transitioned or `parent` is a shadow root).
    fn stamp_child_list(&mut self, id: NodeId, bump_self: bool) {
        self.version = self.version.wrapping_add(1);
        let version = self.version;
        if let Some(slot) = self
            .slots
            .get_mut(id.index as usize)
            .filter(|s| s.generation == id.generation)
        {
            slot.touched = version;
            if bump_self {
                self.self_touched[id.index as usize] = version;
            }
            if self.shadow_data(id).is_some() {
                self.sheet_epoch = version;
            }
        }
        self.mark_descendant_change(id);
    }

    fn has_non_comment_child(&self, parent: NodeId) -> bool {
        let mut c = self.node(parent).first_child;
        while let Some(n) = c {
            if matches!(self.node(n).kind, NodeKind::Element(_) | NodeKind::Text(_)) {
                return true;
            }
            c = self.node(n).next_sibling;
        }
        false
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
        self.reset_sheet_text(node);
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
        #[cfg(feature = "script")]
        let disconnecting = parent.is_some() && self.records_reactions() && self.is_connected(id);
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
        let was_non_empty = parent.map(|p| self.has_non_comment_child(p));
        if let Some(prev) = prev {
            self.node_link_mut(prev).next_sibling = next;
        } else if let Some(parent) = parent {
            self.node_link_mut(parent).first_child = next;
        }
        if let Some(next) = next {
            self.node_link_mut(next).previous_sibling = prev;
        } else if let Some(parent) = parent {
            self.node_link_mut(parent).last_child = prev;
        }
        let node = self.node_mut(id);
        node.parent = None;
        node.previous_sibling = None;
        node.next_sibling = None;
        if parent.is_some() {
            self.child_removed_epoch = self.version;
            self.detached.push(id);
            if self.recent_detached.len() < 1024 {
                self.recent_detached.push((self.version, id));
            } else {
                self.recent_detached.clear();
                self.recent_detached_overflow = self.version;
            }
        }
        if let Some(parent) = parent {
            self.bump_subtree_epochs(id);
            let is_non_empty = self.has_non_comment_child(parent);
            let bump_self =
                was_non_empty != Some(is_non_empty) || self.shadow_data(parent).is_some();
            self.stamp_child_list(parent, bump_self);
            self.slot_children_changed(parent, id);
            self.form_tree_changed(parent, id, false);
            #[cfg(feature = "script")]
            self.frames_tree_changed();
        }
        #[cfg(feature = "script")]
        if disconnecting {
            self.record_tree_reactions(id, false);
        }
        Ok(())
    }

    /// Detached subtree roots recorded after `since_version`, or `None` if the
    /// buffer overflowed since then (caller should compact against live nodes).
    pub(crate) fn detached_since(
        &self,
        since_version: u64,
    ) -> Option<impl Iterator<Item = NodeId> + '_> {
        if self.recent_detached_overflow > since_version {
            return None;
        }
        Some(
            self.recent_detached
                .iter()
                .filter(move |(v, _)| *v > since_version)
                .map(|(_, id)| *id),
        )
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
        let was_non_empty = self.has_non_comment_child(parent);
        let prev = before.map_or(self.node(parent).last_child, |id| {
            self.node(id).previous_sibling
        });
        let node = self.node_mut(child);
        node.parent = Some(parent);
        node.previous_sibling = prev;
        node.next_sibling = before;
        if let Some(prev) = prev {
            self.node_link_mut(prev).next_sibling = Some(child);
        } else {
            self.node_link_mut(parent).first_child = Some(child);
        }
        if let Some(next) = before {
            self.node_link_mut(next).previous_sibling = Some(child);
        } else {
            self.node_link_mut(parent).last_child = Some(child);
        }
        let is_non_empty = self.has_non_comment_child(parent);
        let bump_self = was_non_empty != is_non_empty || self.shadow_data(parent).is_some();
        self.stamp_child_list(parent, bump_self);
        self.bump_subtree_epochs(child);
        self.slot_children_changed(parent, child);
        self.adopt_inserted(parent, child);
        self.form_tree_changed(parent, child, true);
        #[cfg(feature = "script")]
        self.reset_style_owner(parent);
        #[cfg(feature = "script")]
        self.frames_tree_changed();
        #[cfg(feature = "script")]
        if self.records_reactions() && self.is_connected(child) {
            self.record_tree_reactions(child, true);
        }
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

    /// `append` for a parser build where `parent` and `child` were both just
    /// created by the same build and `parent` sits under a node the build
    /// appended with `append`: neither is connected, in a shadow tree, a sheet
    /// owner, observed or a custom element candidate yet, so only the tree
    /// links, the node document and the form insertion steps apply.
    #[cfg(feature = "script")]
    pub(crate) fn append_built(&mut self, parent: NodeId, child: NodeId) {
        debug_assert!(self.node(child).parent.is_none());
        let prev = self.node(parent).last_child;
        let node = self.node_mut(child);
        node.parent = Some(parent);
        node.previous_sibling = prev;
        node.next_sibling = None;
        if let Some(prev) = prev {
            self.node_link_mut(prev).next_sibling = Some(child);
        } else {
            self.node_mut(parent).first_child = Some(child);
        }
        self.node_mut(parent).last_child = Some(child);
        let (sheet, image, svg, has_id) = self.node_epoch_flags(child);
        if sheet {
            self.sheet_epoch = self.version;
        }
        if image {
            self.image_epoch = self.version;
        }
        if svg {
            self.svg_epoch = self.version;
        }
        if has_id {
            self.id_epoch = self.id_epoch.wrapping_add(1);
        }
        if !self.owners.is_empty()
            && let Some(owner) = self.owners.get(&parent).copied()
        {
            self.owners.insert(child, owner);
        }
        self.form_tree_changed(parent, child, true);
        #[cfg(feature = "script")]
        self.frames_tree_changed();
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
    /// Detaches all direct children of `parent` in a single batch without
    /// stamping `parent` (caller stamps `parent` once after any replacement).
    #[cfg(feature = "script")]
    fn detach_all_children_batch(&mut self, parent: NodeId) -> Vec<NodeId> {
        let removed: Vec<NodeId> = self.children(parent).collect();
        if removed.is_empty() {
            return removed;
        }
        let disconnecting = self.records_reactions() && self.is_connected(parent);
        if self.observers.active() {
            let ancestors = self.ancestors(parent);
            for &child in &removed {
                self.observers.removing(child, &ancestors);
            }
        }
        if !self.disabled_styles.is_empty() {
            for &child in &removed {
                self.reset_removed_stylesheets(child);
            }
        }
        self.reset_style_owner(parent);
        {
            let p = self.node_link_mut(parent);
            p.first_child = None;
            p.last_child = None;
        }
        self.child_removed_epoch = self.version;
        let (mut sheet, mut image, mut svg, mut has_id) = (false, false, false, false);
        for &child in &removed {
            let node = self.node_mut(child);
            node.parent = None;
            node.previous_sibling = None;
            node.next_sibling = None;
            self.detached.push(child);
            if self.recent_detached.len() < 1024 {
                self.recent_detached.push((self.version, child));
            } else {
                self.recent_detached.clear();
                self.recent_detached_overflow = self.version;
            }
            self.collect_subtree_epochs(child, &mut sheet, &mut image, &mut svg, &mut has_id);
        }
        self.apply_epoch_flags(sheet, image, svg, has_id);
        self.slot_children_changed_batch(parent, &removed);
        self.clear_select_unselected(parent);
        self.frames_tree_changed();
        if disconnecting {
            for &child in &removed {
                self.record_tree_reactions(child, false);
            }
        }
        removed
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
        if children.is_empty() {
            return Ok(());
        }
        if before.is_some_and(|id| self.get(id).is_none_or(|n| n.parent != Some(parent))) {
            return Err("reference is not a child");
        }
        let previous = before.map_or(self.node(parent).last_child, |n| {
            self.node(n).previous_sibling
        });
        let was_non_empty = self.has_non_comment_child(parent);
        let frag_was_non_empty = self.has_non_comment_child(fragment);

        // Detach all children from `fragment` in one batch.
        if self.observers.active() {
            let ancestors = self.ancestors(fragment);
            for &child in &children {
                self.observers.removing(child, &ancestors);
            }
        }
        {
            let f = self.node_link_mut(fragment);
            f.first_child = None;
            f.last_child = None;
        }
        self.stamp_child_list(fragment, frag_was_non_empty);

        // Splice the doubly-linked child chain directly into `parent`.
        let first = children[0];
        let last = children[children.len() - 1];
        for &child in &children {
            self.node_mut(child).parent = Some(parent);
        }
        self.node_link_mut(first).previous_sibling = previous;
        self.node_link_mut(last).next_sibling = before;
        if let Some(prev) = previous {
            self.node_link_mut(prev).next_sibling = Some(first);
        } else {
            self.node_link_mut(parent).first_child = Some(first);
        }
        if let Some(next) = before {
            self.node_link_mut(next).previous_sibling = Some(last);
        } else {
            self.node_link_mut(parent).last_child = Some(last);
        }

        let is_non_empty = self.has_non_comment_child(parent);
        let bump_self = was_non_empty != is_non_empty || self.shadow_data(parent).is_some();
        self.stamp_child_list(parent, bump_self);

        let (mut sheet, mut image, mut svg, mut has_id) = (false, false, false, false);
        for &child in &children {
            self.collect_subtree_epochs(child, &mut sheet, &mut image, &mut svg, &mut has_id);
        }
        self.apply_epoch_flags(sheet, image, svg, has_id);
        self.slot_children_changed_batch(parent, &children);
        if !self.owners.is_empty() || matches!(self.node(parent).kind, NodeKind::Document) {
            for &child in &children {
                self.adopt_inserted(parent, child);
            }
        }
        if self.form_controls {
            self.clear_select_unselected(parent);
            for &child in &children {
                self.form_tree_changed(parent, child, true);
            }
        }
        self.reset_style_owner(parent);
        self.frames_tree_changed();
        if self.records_reactions() && self.is_connected(parent) {
            for &child in &children {
                self.record_tree_reactions(child, true);
            }
        }
        if self.observers.active() {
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

    /// Replaces all children of `parent` by building a fast-parser `plan`
    /// directly under `parent` (no temporary fragment, single batch detach &
    /// single epoch/observer/form pass).
    #[cfg(feature = "script")]
    pub(crate) fn replace_children_with_plan(
        &mut self,
        parent: NodeId,
        plan: Vec<(NodeKind, u32)>,
    ) -> Result<(), &'static str> {
        let was_non_empty = self.has_non_comment_child(parent);
        let records = self.records_reactions();
        let owner =
            if !self.owners.is_empty() || matches!(self.node(parent).kind, NodeKind::Document) {
                let o = self.inserted_owner(parent);
                (o != self.root).then_some(o)
            } else {
                None
            };
        let record_created = records && owner.is_none() && !self.in_template_contents(parent);
        let record_connected = records && self.is_connected(parent);
        let reactions_before_detach = if record_created {
            self.script_state.reactions.len()
        } else {
            0
        };

        let removed = self.detach_all_children_batch(parent);
        let observers_active = self.observers.active();
        let has_shadows = self.has_shadow_trees();
        let mut top_level = Vec::new();
        let mut added_non_comment = false;

        if !plan.is_empty() {
            let mut nodes = Vec::with_capacity(plan.len());
            let (mut sheet, mut image, mut svg, mut has_id) = (false, false, false, false);
            let mut form_nodes: Vec<(NodeId, bool)> = Vec::new();
            let mut created_candidates: Vec<NodeId> = Vec::new();

            for (kind, parent_idx) in plan {
                let form_check = match &kind {
                    NodeKind::Element(el) if el.name.ns == html5ever::ns!(html) => {
                        if el.name.local == html5ever::local_name!("input") {
                            el.attr("checked").is_some().then_some(true)
                        } else if el.name.local == html5ever::local_name!("option") {
                            el.attr("selected").is_some().then_some(false)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                let is_custom = if record_created || record_connected {
                    matches!(&kind, NodeKind::Element(el)
                        if el.name.ns == html5ever::ns!(html)
                            && self.script_state.defined.contains_key(&*el.name.local))
                } else {
                    false
                };
                let is_non_comment = matches!(kind, NodeKind::Element(_) | NodeKind::Text(_));

                let id = self.create(kind);
                let target_parent = if parent_idx == u32::MAX {
                    if observers_active || has_shadows {
                        top_level.push(id);
                    }
                    added_non_comment |= is_non_comment;
                    parent
                } else {
                    nodes[parent_idx as usize]
                };

                let prev = self.node(target_parent).last_child;
                {
                    let n = self.node_link_mut(id);
                    n.parent = Some(target_parent);
                    n.previous_sibling = prev;
                    n.next_sibling = None;
                }
                if let Some(prev) = prev {
                    self.node_link_mut(prev).next_sibling = Some(id);
                } else {
                    self.node_link_mut(target_parent).first_child = Some(id);
                }
                self.node_link_mut(target_parent).last_child = Some(id);

                if !(sheet && image && svg && has_id) {
                    let (s, i, v, h) = self.node_epoch_flags(id);
                    sheet |= s;
                    image |= i;
                    svg |= v;
                    has_id |= h;
                }
                if let Some(o) = owner {
                    self.owners.insert(id, o);
                }
                if let Some(is_input) = form_check {
                    form_nodes.push((id, is_input));
                }
                if is_custom {
                    created_candidates.push(id);
                }
                nodes.push(id);
            }

            let bump_self =
                was_non_empty != added_non_comment || self.shadow_data(parent).is_some();
            self.stamp_child_list(parent, bump_self);
            self.apply_epoch_flags(sheet, image, svg, has_id);
            if has_shadows {
                self.slot_children_changed_batch(parent, &top_level);
            }
            if self.form_controls {
                self.clear_select_unselected(parent);
                for (node, is_input) in form_nodes {
                    self.form_control_inserted(node, is_input);
                }
            }
            self.reset_style_owner(parent);
            self.frames_tree_changed();

            if !created_candidates.is_empty() {
                if record_created {
                    // Preserve spec order: Created (from parsing) before Disconnected.
                    let created_iter = created_candidates
                        .iter()
                        .copied()
                        .map(crate::dom::custom::Reaction::Created);
                    self.script_state.reactions.splice(
                        reactions_before_detach..reactions_before_detach,
                        created_iter,
                    );
                }
                if record_connected {
                    self.script_state.reactions.extend(
                        created_candidates
                            .into_iter()
                            .map(crate::dom::custom::Reaction::Connected),
                    );
                }
            }
        } else if !removed.is_empty() {
            let bump_self = was_non_empty || self.shadow_data(parent).is_some();
            self.stamp_child_list(parent, bump_self);
        }

        if observers_active && (!removed.is_empty() || !top_level.is_empty()) {
            self.queue_mutation(Mutation::tree(parent, top_level, removed, None, None));
        }
        Ok(())
    }

    #[cfg(feature = "script")]
    pub(crate) fn replace_children_with_fragment(
        &mut self,
        parent: NodeId,
        fragment: Option<NodeId>,
    ) -> Result<(), &'static str> {
        let was_non_empty = self.has_non_comment_child(parent);
        let removed = self.detach_all_children_batch(parent);
        let added: Vec<_> = fragment
            .map(|fragment| self.children(fragment).collect())
            .unwrap_or_default();
        if let Some(fragment) = fragment {
            if !added.is_empty() {
                self.insert_fragment(parent, fragment, None, false)?;
                // `insert_fragment` compared `was_non_empty` against empty `parent`;
                // ensure `self_touched` reflects the overall empty transition too.
                let is_non_empty = self.has_non_comment_child(parent);
                if was_non_empty != is_non_empty {
                    self.stamp_child_list(parent, true);
                }
            } else if !removed.is_empty() {
                self.stamp_child_list(parent, was_non_empty || self.shadow_data(parent).is_some());
            }
        } else if !removed.is_empty() {
            self.stamp_child_list(parent, was_non_empty || self.shadow_data(parent).is_some());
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

    /// Whether an HTML `img` element was ever created in this arena.
    pub fn has_img_elements(&self) -> bool {
        self.img_elements
    }

    /// Whether an HTML `video` or `audio` element was ever created in this arena.
    pub fn has_media_elements(&self) -> bool {
        self.media_elements
    }

    /// The first HTML element named `local` under `root`, in tree order.
    pub fn first_html_element(&self, root: NodeId, local: &str) -> Option<NodeId> {
        let mut nodes = vec![root];
        while let Some(node) = nodes.pop() {
            if let NodeKind::Element(element) = &self.node(node).kind
                && &*element.name.local == local
                && element.name.ns == html5ever::ns!(html)
            {
                return Some(node);
            }
            let start = nodes.len();
            nodes.extend(self.children(node));
            nodes[start..].reverse();
        }
        None
    }

    /// The `href` of the first `base` element with one in tree order under `root`
    /// (HTML's frozen base URL source). Arenas that never created a `base` element
    /// answer without walking.
    pub fn base_href(&self, root: NodeId) -> Option<&str> {
        if !self.base_elements {
            return None;
        }
        let mut nodes = vec![root];
        while let Some(node) = nodes.pop() {
            if let NodeKind::Element(element) = &self.node(node).kind
                && &*element.name.local == "base"
                && element.name.ns == html5ever::ns!(html)
                && let Some(href) = element.attr("href")
            {
                return Some(href);
            }
            let start = nodes.len();
            nodes.extend(self.children(node));
            nodes[start..].reverse();
        }
        None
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
        self.dump_from(self.root)
    }

    /// `dump` of the subtree at `root`.
    pub fn dump_from(&self, root: NodeId) -> String {
        let mut out = String::new();
        let mut pending = vec![(root, 0)];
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
    fn detached_subtrees_without_references_are_reclaimed() {
        let mut d = crate::parser::parse(
            b"<div id=list><p id=a class=x>one<b>two</b></p><p id=b>three</p><script></script></div>",
        )
        .unwrap();
        let list = d.get_element_by_id("list").unwrap();
        let (a, b) = (
            d.get_element_by_id("a").unwrap(),
            d.get_element_by_id("b").unwrap(),
        );
        let script = d.children(list).last().unwrap();
        let len = d.len();
        d.detach(a).unwrap();
        d.detach(b).unwrap();
        d.detach(script).unwrap();
        // `b` is held (a script handle): kept, as is the script element.
        assert_eq!(d.reclaim_detached(|n| n == b), 4);
        assert!(d.get(a).is_none(), "stale ids stop resolving");
        assert!(d.get(b).is_some() && d.get(script).is_some());
        assert_eq!(d.get_element_by_id("a"), None);
        assert_eq!(d.element_by_id_in(d.root, "a"), None);
        // Freed slots are reused with a new generation.
        let fresh = d.create(NodeKind::Text("new".into()));
        assert_eq!(d.len(), len);
        assert_ne!(fresh, a);
        assert!(d.get(a).is_none());
        // Re-inserted subtrees are left alone; the never-inserted `fresh`
        // is a detached root too.
        d.append(list, b).unwrap();
        assert_eq!(d.reclaim_detached(|_| false), 1);
        assert!(d.get(fresh).is_none());
        assert!(d.get(b).is_some());
    }

    #[test]
    fn summary_blocks_track_attribute_changes_and_freed_slots() {
        use html5ever::{QualName, ns};
        let mut d = crate::parser::parse(b"<div id=list></div>").unwrap();
        let list = d.get_element_by_id("list").unwrap();
        let name = || QualName::new(None, ns!(html), "p".into());
        let nodes: Vec<_> = (0..300)
            .map(|i| {
                let n = d.create_element(name());
                d.set_attribute(n, "class", if i % 7 == 0 { "hit" } else { "miss" })
                    .unwrap();
                d.append(list, n).unwrap();
                n
            })
            .collect();
        let bits = summary_bit(2, "hit", "");
        let brute = |d: &Document| {
            (0..d.summaries.len())
                .filter(|&i| d.summaries[i] & bits == bits)
                .count()
        };
        let found = |d: &Document| d.elements_with_summary(bits, usize::MAX).unwrap().len();
        assert_eq!(found(&d), 43);
        // Removing bits recomputes the block union; nothing is lost.
        d.set_attribute(nodes[0], "class", "miss").unwrap();
        d.set_attribute(nodes[1], "class", "hit").unwrap();
        assert_eq!((found(&d), brute(&d)), (43, 43));
        for &n in &nodes[..150] {
            d.detach(n).unwrap();
        }
        d.reclaim_detached(|_| false);
        assert_eq!(found(&d), brute(&d));
        let fresh = d.create_element(name());
        d.set_attribute(fresh, "class", "hit").unwrap();
        assert_eq!(found(&d), brute(&d));
        for (block, &union) in d.summary_blocks.iter().enumerate() {
            let start = block * SUMMARY_BLOCK;
            let end = (start + SUMMARY_BLOCK).min(d.summaries.len());
            assert_eq!(union, d.summaries[start..end].iter().fold(0, |a, &b| a | b));
        }
    }

    #[test]
    fn nodes_stay_small() {
        // Traversals (styling, layout, queries) touch every slot: keep them
        // compact (tree links are 16-byte `Option<NodeId>`s).
        assert_eq!(std::mem::size_of::<Option<NodeId>>(), 16);
        assert!(std::mem::size_of::<super::Slot>() <= 192);
    }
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
