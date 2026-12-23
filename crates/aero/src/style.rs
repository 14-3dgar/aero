//! Bridges Aero's DOM to `aero-style`: the `Element` adapter, author style
//! collection, and presentational hints for legacy HTML attributes.
use crate::dom::{Document, NodeId, NodeKind};
use crate::subresource::Subresources;
use aero_style::selector::{HasAnchor, HasReach};
use aero_style::{
    DOCUMENT_SCOPE, Declaration, Device, Element, ElementState, Origin, PresentationalHints,
    StyleTree, Stylesheet, Stylist, parse_declaration_str,
};
use std::fmt::Write as _;
use std::sync::Arc;

/// A copyable element handle for style computation.
#[derive(Clone, Copy)]
pub struct DomElement<'a> {
    pub doc: &'a Document,
    pub id: NodeId,
    /// The node, looked up once (matching reads it for every test).
    node: &'a crate::dom::Node,
}

impl PartialEq for DomElement<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for DomElement<'_> {}
impl std::hash::Hash for DomElement<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state)
    }
}

impl<'a> DomElement<'a> {
    /// Returns a handle if `id` is an element.
    pub fn new(doc: &'a Document, id: NodeId) -> Option<Self> {
        let node = doc.get(id)?;
        matches!(node.kind, NodeKind::Element(_)).then_some(Self { doc, id, node })
    }

    fn element(&self) -> &'a crate::dom::Element {
        match &self.node.kind {
            NodeKind::Element(e) => e,
            _ => unreachable!("DomElement always wraps an element"),
        }
    }

    pub fn is_html(&self) -> bool {
        self.element().name.ns == html5ever::ns!(html)
    }

    /// `node` is this element or one of its descendants.
    /// Whether `node` is an inclusive flat-tree descendant (what `:hover`,
    /// `:active` and `:focus-within` follow), like [`Snapshot::new`]'s sets.
    fn contains(&self, node: Option<NodeId>) -> bool {
        let flat = self.doc.has_shadow_trees();
        let mut next = node;
        while let Some(id) = next {
            if id == self.id {
                return true;
            }
            next = if flat {
                self.doc
                    .flat_parent(id)
                    .or_else(|| self.doc.shadow_including_parent(id))
            } else {
                self.doc.get(id).and_then(|n| n.parent)
            };
        }
        false
    }

    /// HTML §4.16.3 "actually disabled" for form controls, options and fieldsets.
    fn actually_disabled(&self) -> bool {
        if self.attr("disabled").is_some() {
            return true;
        }
        let parent = self.parent_element();
        if self.local_name() == "option" {
            return parent
                .is_some_and(|p| p.local_name() == "optgroup" && p.attr("disabled").is_some());
        }
        if self.local_name() == "optgroup" {
            return false;
        }
        // Inside a disabled fieldset, except within its first `<legend>` child.
        let mut child = *self;
        let mut ancestor = parent;
        while let Some(a) = ancestor {
            if a.local_name() == "fieldset" && a.attr("disabled").is_some() {
                let first_legend =
                    std::iter::successors(a.first_child_element(), |e| e.next_sibling_element())
                        .find(|e| e.local_name() == "legend");
                if first_legend != Some(child) {
                    return true;
                }
            }
            child = a;
            ancestor = a.parent_element();
        }
        false
    }

    fn element_from(&self, mut next: Option<NodeId>, forward: bool) -> Option<Self> {
        while let Some(id) = next {
            if let Some(e) = Self::new(self.doc, id) {
                return Some(e);
            }
            let node = self.doc.node(id);
            next = if forward {
                node.next_sibling
            } else {
                node.previous_sibling
            };
        }
        None
    }
}

impl Element for DomElement<'_> {
    fn opaque(&self) -> u64 {
        self.id.arena_index() as u64
    }
    #[cfg(feature = "script")]
    fn inline_declarations(&self) -> Option<&[Declaration]> {
        self.element()
            .inline_style
            .as_ref()
            .map(|block| block.declarations.as_slice())
    }
    fn parent_element(&self) -> Option<Self> {
        Self::new(self.doc, self.node.parent?)
    }
    fn shadow_host(&self) -> Option<Self> {
        let parent = self.node.parent?;
        Self::new(self.doc, self.doc.shadow_data(parent)?.host)
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.element_from(self.node.previous_sibling, false)
    }
    fn next_sibling_element(&self) -> Option<Self> {
        self.element_from(self.node.next_sibling, true)
    }
    fn first_child_element(&self) -> Option<Self> {
        self.element_from(self.node.first_child, true)
    }
    fn is_document_element(&self) -> bool {
        self.doc
            .node(self.id)
            .parent
            .is_some_and(|p| matches!(self.doc.node(p).kind, NodeKind::Document))
    }
    fn local_name(&self) -> &str {
        &self.element().name.local
    }
    fn id(&self) -> Option<&str> {
        self.element().attr("id")
    }
    fn attr(&self, name: &str) -> Option<&str> {
        self.element().attr(name)
    }
    fn for_each_attr_name(&self, f: &mut dyn FnMut(&str)) {
        for attr in &self.element().attrs {
            if attr.name.ns.is_empty() {
                f(&attr.name.local);
            }
        }
    }
    fn state(&self) -> ElementState {
        let ui = &self.doc.interaction;
        self.state_given(
            self.contains(ui.hover),
            self.contains(ui.active),
            self.contains(ui.focus),
        )
    }
    fn is_empty(&self) -> bool {
        self.doc
            .children(self.id)
            .all(|c| match &self.doc.node(c).kind {
                NodeKind::Element(_) => false,
                NodeKind::Text(t) => t.is_empty(),
                _ => true,
            })
    }
}

impl DomElement<'_> {
    /// A text field or textarea (an element that takes typed text).
    fn takes_text(&self) -> bool {
        self.is_html()
            && match self.local_name() {
                "textarea" => true,
                "input" => self.doc.input_type(self.id).is_text_field(),
                _ => false,
            }
    }

    /// The element's state, given whether it contains the hovered, active and
    /// focused nodes.
    fn state_given(&self, hovered: bool, active: bool, focus_within: bool) -> ElementState {
        let ui = &self.doc.interaction;
        let mut state = ElementState::default();
        let mut set = |flag: ElementState, on: bool| {
            if on {
                state = state | flag;
            }
        };
        set(ElementState::HOVER, hovered);
        set(ElementState::ACTIVE, active);
        set(ElementState::FOCUS, ui.focus == Some(self.id));
        // Browsers indicate focus on text fields however they got it (they
        // take keyboard input); other elements after keyboard focus only.
        set(
            ElementState::FOCUS_VISIBLE,
            ui.focus == Some(self.id) && (ui.focus_visible || self.takes_text()),
        );
        set(ElementState::FOCUS_WITHIN, focus_within);
        set(ElementState::TARGET, ui.target == Some(self.id));
        set(ElementState::MODAL, ui.modal == Some(self.id));
        if self.is_html() {
            let name = self.local_name();
            set(
                ElementState::CHECKED,
                match name {
                    // Live checkedness and selectedness (dom/forms.rs).
                    "input" => {
                        matches!(
                            self.doc.input_type(self.id),
                            crate::dom::InputType::Checkbox | crate::dom::InputType::Radio
                        ) && self.doc.checkedness(self.id)
                    }
                    "option" => self.doc.option_selected(self.id),
                    _ => false,
                },
            );
            if matches!(
                name,
                "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
            ) {
                let disabled = self.actually_disabled();
                set(ElementState::DISABLED, disabled);
                set(ElementState::ENABLED, !disabled);
            }
        }
        state
    }
}

/// The document element (`<html>`), if any.
pub fn document_element(doc: &Document) -> Option<DomElement<'_>> {
    doc.children(doc.root)
        .find_map(|id| DomElement::new(doc, id))
}

/// An author stylesheet source in document order.
pub enum SheetSource {
    /// `<style>` text.
    Inline(String),
    /// `<link rel=stylesheet>` href (unresolved).
    Link(String),
}

/// `<style>` and `<link rel=stylesheet>` elements in tree order (excluding inert
/// template contents), with their `media` attribute.
pub fn collect_stylesheets(doc: &Document) -> Vec<(SheetSource, Option<String>)> {
    stylesheet_owners(doc)
        .into_iter()
        .map(|(_, source, media)| (source, media))
        .collect()
}

fn stylesheet_owners(doc: &Document) -> Vec<(NodeId, SheetSource, Option<String>)> {
    stylesheet_owners_in(doc, doc.root)
}

/// The sheet owners of the tree rooted at `root` (a document or a shadow root;
/// nested shadow trees are not children, so they are not entered).
fn stylesheet_owners_in(
    doc: &Document,
    root: NodeId,
) -> Vec<(NodeId, SheetSource, Option<String>)> {
    let mut sheets = Vec::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if let Some(e) = DomElement::new(doc, id)
            && e.is_html()
        {
            let media = || e.attr("media").map(str::to_owned);
            match e.local_name() {
                "style" => {
                    #[cfg(feature = "script")]
                    if e.element().stylesheet_disabled {
                        continue;
                    }
                    if e.attr("type").is_none_or(|value| {
                        value.trim().is_empty() || value.eq_ignore_ascii_case("text/css")
                    }) {
                        // A sheet whose rules were changed through the CSSOM.
                        #[cfg(feature = "script")]
                        if let Some(text) = doc.sheet_text(id) {
                            sheets.push((id, SheetSource::Inline(text.to_owned()), media()));
                            continue;
                        }
                        sheets.push((id, SheetSource::Inline(doc.text_content(id)), media()));
                    }
                    continue;
                }
                "link" => {
                    let rel = e.attr("rel").unwrap_or_default().to_ascii_lowercase();
                    let tokens: Vec<&str> = rel.split_ascii_whitespace().collect();
                    if tokens.contains(&"stylesheet")
                        && !tokens.contains(&"alternate")
                        && e.attr("disabled").is_none()
                        && let Some(href) = e.attr("href").filter(|h| !h.trim().is_empty())
                    {
                        sheets.push((id, SheetSource::Link(href.to_owned()), media()));
                    }
                }
                _ => {}
            }
        }
        let mut child = doc.node(id).last_child;
        while let Some(c) = child {
            pending.push(c);
            child = doc.node(c).previous_sibling;
        }
    }
    sheets
}

/// `<link rel=preload|modulepreload|prefetch href>` elements of the document
/// tree (not stylesheets), with their href: they fetch their resource and
/// fire `load` or `error`, which pages wait on before showing a route.
#[cfg(feature = "script")]
pub(crate) fn preload_links(doc: &Document) -> Vec<(NodeId, String)> {
    let mut links = Vec::new();
    let mut pending = vec![doc.root];
    while let Some(id) = pending.pop() {
        if let Some(e) = DomElement::new(doc, id)
            && e.is_html()
            && e.local_name() == "link"
        {
            let rel = e.attr("rel").unwrap_or_default().to_ascii_lowercase();
            let tokens: Vec<&str> = rel.split_ascii_whitespace().collect();
            if !tokens.contains(&"stylesheet")
                && tokens
                    .iter()
                    .any(|t| matches!(*t, "preload" | "modulepreload" | "prefetch"))
                && let Some(href) = e.attr("href").filter(|h| !h.trim().is_empty())
            {
                links.push((id, href.to_owned()));
            }
        }
        let mut child = doc.node(id).last_child;
        while let Some(c) = child {
            pending.push(c);
            child = doc.node(c).previous_sibling;
        }
    }
    links
}

/// The `<style>` and `<link rel=stylesheet>` elements that own a sheet, in
/// tree order (`document.styleSheets`).
#[cfg(feature = "script")]
pub(crate) fn stylesheet_owner_nodes(doc: &Document) -> Vec<NodeId> {
    stylesheet_owners(doc)
        .into_iter()
        .map(|(node, _, _)| node)
        .collect()
}

/// Text of every `<style>` element in tree order (excluding inert template contents).
pub fn collect_style_elements(doc: &Document) -> Vec<String> {
    collect_stylesheets(doc)
        .into_iter()
        .filter_map(|(source, _)| match source {
            SheetSource::Inline(text) => Some(text),
            SheetSource::Link(_) => None,
        })
        .collect()
}

fn hint(out: &mut Vec<Declaration>, name: &str, value: &str) {
    use std::hash::BuildHasher;
    // Hints repeat across a page (`width="16"`, `align="center"` on many cells), and
    // parsing a declaration costs far more than a lookup. Keyed by a hash so hits do
    // not allocate; entries keep the strings to resolve collisions.
    type Cache = aero_style::FxHashMap<u64, Vec<(Box<str>, Box<str>, Vec<Declaration>)>>;
    thread_local! {
        static CACHE: std::cell::RefCell<(Cache, usize)> = Default::default();
    }
    let key = aero_style::FxBuildHasher.hash_one((name, value));
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let (map, len) = &mut *cache;
        if let Some((_, _, decls)) = map
            .get(&key)
            .and_then(|b| b.iter().find(|(n, v, _)| **n == *name && **v == *value))
        {
            out.extend_from_slice(decls);
            return;
        }
        let decls = parse_declaration_str(name, value).unwrap_or_default();
        out.extend_from_slice(&decls);
        if *len > 10_000 {
            map.clear();
            *len = 0;
        }
        map.entry(key)
            .or_default()
            .push((name.into(), value.into(), decls));
        *len += 1;
    });
}

/// HTML legacy color attributes accept bare hex digits.
fn legacy_color(value: &str) -> String {
    let v = value.trim();
    if v.len() == 6 && v.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("#{v}")
    } else {
        v.to_owned()
    }
}

fn legacy_length(value: &str) -> Option<String> {
    let v = value.trim();
    let digits: String = v
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.is_empty() {
        return None;
    }
    Some(if v[digits.len()..].starts_with('%') {
        format!("{digits}%")
    } else {
        format!("{digits}px")
    })
}

/// Presentational hints (HTML Standard §15.3) for the supported attributes.
fn is_hint_attr(name: &str) -> bool {
    matches!(
        name,
        "fill"
            | "stroke"
            | "stroke-width"
            | "fill-opacity"
            | "stroke-opacity"
            | "width"
            | "height"
            | "bgcolor"
            | "text"
            | "color"
            | "face"
            | "size"
            | "align"
            | "cellspacing"
            | "valign"
            | "border"
            | "type"
            | "nowrap"
    )
}

trait HintElement: Copy {
    fn is_html_ns(&self) -> bool;
    fn is_svg_ns(&self) -> bool;
    fn hint_local_name(&self) -> &str;
    fn hint_attr(&self, name: &str) -> Option<&str>;
    fn has_relevant_attr(&self) -> bool;
    fn hint_parent(&self) -> Option<Self>;
}

impl HintElement for DomElement<'_> {
    fn is_html_ns(&self) -> bool {
        self.element().name.ns == html5ever::ns!(html)
    }
    fn is_svg_ns(&self) -> bool {
        self.element().name.ns == html5ever::ns!(svg)
    }
    fn hint_local_name(&self) -> &str {
        self.local_name()
    }
    fn hint_attr(&self, name: &str) -> Option<&str> {
        self.attr(name)
    }
    fn has_relevant_attr(&self) -> bool {
        self.element()
            .attrs
            .iter()
            .any(|attr| attr.name.ns.is_empty() && is_hint_attr(&attr.name.local))
    }
    fn hint_parent(&self) -> Option<Self> {
        self.parent_element()
    }
}

impl HintElement for SnapElement<'_, '_> {
    fn is_html_ns(&self) -> bool {
        self.node().is_html
    }
    fn is_svg_ns(&self) -> bool {
        self.node().is_svg
    }
    fn hint_local_name(&self) -> &str {
        self.node().local_name
    }
    fn hint_attr(&self, name: &str) -> Option<&str> {
        self.attr(name)
    }
    fn has_relevant_attr(&self) -> bool {
        let (start, end) = self.node().attrs;
        self.snap.attrs[start as usize..end as usize]
            .iter()
            .any(|(name, _)| is_hint_attr(name))
    }
    fn hint_parent(&self) -> Option<Self> {
        self.parent_element()
    }
}

pub fn presentational_hints(e: DomElement<'_>) -> PresentationalHints {
    presentational_hints_of(e)
}

fn presentational_hints_of<E: HintElement>(e: E) -> PresentationalHints {
    let mut out = Vec::new();
    // Most elements have none of the attributes below: skip the name tests.
    // Iframes and table cells get hints without attributes of their own.
    let name = e.hint_local_name();
    if !e.has_relevant_attr() && !(e.is_html_ns() && matches!(name, "iframe" | "td" | "th")) {
        return out;
    }
    if e.is_svg_ns() {
        // SVG presentation attributes (SVG 2 §6.6) take part in the cascade like hints.
        for attr in [
            "fill",
            "stroke",
            "stroke-width",
            "fill-opacity",
            "stroke-opacity",
        ] {
            if let Some(v) = e.hint_attr(attr) {
                let v = v.trim();
                // Presentation attributes accept unitless lengths.
                if attr == "stroke-width" && v.parse::<f32>().is_ok() {
                    hint(&mut out, attr, &format!("{v}px"));
                } else {
                    hint(&mut out, attr, v);
                }
            }
        }
        if name == "svg" {
            // `width`/`height` on an outer <svg> are presentation hints (SVG 2 §8.2), so they
            // beat `aspect-ratio`. Only plain numbers, `px` and `%` map to CSS lengths.
            for attr in ["width", "height"] {
                if let Some(v) = e.hint_attr(attr) {
                    let v = v.trim();
                    let n = v.strip_suffix("px").or(v.strip_suffix('%')).unwrap_or(v);
                    if n.parse::<f32>().is_ok_and(|n| n >= 0.) {
                        let css = if v.ends_with('%') || v.ends_with("px") {
                            v.to_string()
                        } else {
                            format!("{v}px")
                        };
                        hint(&mut out, attr, &css);
                    }
                }
            }
        }
        return out;
    }
    if !e.is_html_ns() {
        return out;
    }
    if matches!(
        name,
        "body" | "table" | "tr" | "td" | "th" | "thead" | "tbody" | "tfoot"
    ) && let Some(c) = e.hint_attr("bgcolor")
    {
        hint(&mut out, "background-color", &legacy_color(c));
    }
    if name == "body"
        && let Some(c) = e.hint_attr("text")
    {
        hint(&mut out, "color", &legacy_color(c));
    }
    if name == "font" {
        if let Some(c) = e.hint_attr("color") {
            hint(&mut out, "color", &legacy_color(c));
        }
        if let Some(face) = e.hint_attr("face") {
            hint(&mut out, "font-family", face);
        }
        if let Some(size) = e.hint_attr("size") {
            let s = size.trim();
            let n: i32 = s.trim_start_matches(['+', '-']).parse().unwrap_or(3);
            let n = if s.starts_with('+') {
                3 + n
            } else if s.starts_with('-') {
                3 - n
            } else {
                n
            };
            let keyword = [
                "x-small",
                "small",
                "medium",
                "large",
                "x-large",
                "xx-large",
                "xxx-large",
            ][(n.clamp(1, 7) - 1) as usize];
            hint(&mut out, "font-size", keyword);
        }
    }
    if matches!(
        name,
        "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "caption" | "td" | "th" | "tr"
    ) && let Some(align) = e.hint_attr("align")
    {
        let a = align.trim().to_ascii_lowercase();
        if matches!(a.as_str(), "left" | "right" | "center" | "justify") {
            hint(&mut out, "text-align", &a);
        }
    }
    if matches!(
        name,
        // Not canvas: its attributes size the bitmap, which is its natural
        // size and ratio (HTML §15.4.3), not CSS dimensions.
        "img" | "table" | "td" | "th" | "hr" | "iframe" | "video" | "col"
    ) {
        for attr in ["width", "height"] {
            if let Some(v) = e.hint_attr(attr).and_then(legacy_length) {
                hint(&mut out, attr, &v);
            } else if name == "iframe" {
                // The default object size of replaced elements (300x150),
                // which an iframe's document fills.
                hint(
                    &mut out,
                    attr,
                    if attr == "width" { "300px" } else { "150px" },
                );
            }
        }
    }
    if name == "table"
        && let Some(spacing) = e.hint_attr("cellspacing").and_then(legacy_length)
    {
        hint(&mut out, "border-spacing", &spacing);
    }
    if matches!(name, "td" | "th") {
        // Legacy attributes on the enclosing table apply to its cells.
        let mut ancestor = e.hint_parent();
        while let Some(a) = ancestor {
            if a.hint_local_name() == "table" {
                if let Some(padding) = a.hint_attr("cellpadding").and_then(legacy_length) {
                    hint(&mut out, "padding", &padding);
                }
                if a.hint_attr("border").is_some_and(|b| b.trim() != "0") {
                    hint(&mut out, "border", "1px inset gray");
                }
                break;
            }
            ancestor = a.hint_parent();
        }
        if e.hint_attr("nowrap").is_some() {
            hint(&mut out, "white-space", "nowrap");
        }
    }
    if matches!(name, "td" | "th" | "tr" | "tbody" | "thead" | "tfoot")
        && let Some(v) = e.hint_attr("valign")
    {
        let v = v.trim().to_ascii_lowercase();
        if matches!(v.as_str(), "top" | "middle" | "bottom" | "baseline") {
            hint(&mut out, "vertical-align", &v);
        }
    }
    if name == "table" {
        if let Some(b) = e.hint_attr("border").and_then(legacy_length) {
            hint(&mut out, "border", &format!("{b} outset gray"));
        }
        if e.hint_attr("align")
            .is_some_and(|a| a.eq_ignore_ascii_case("center"))
        {
            hint(&mut out, "margin-left", "auto");
            hint(&mut out, "margin-right", "auto");
        }
    }
    if matches!(name, "ol" | "ul" | "li")
        && let Some(t) = e.hint_attr("type")
    {
        let kind = match t.trim() {
            "1" => "decimal",
            "a" => "lower-alpha",
            "A" => "upper-alpha",
            "i" => "lower-roman",
            "I" => "upper-roman",
            other => match other.to_ascii_lowercase().as_str() {
                "disc" => "disc",
                "circle" => "circle",
                "square" => "square",
                _ => "",
            },
        };
        if !kind.is_empty() {
            hint(&mut out, "list-style-type", kind);
        }
    }
    out
}

/// Below this many elements the parallel traversal's task overhead outweighs the
/// cores it uses.
const PARALLEL_STYLE_MIN_ELEMENTS: usize = 512;

const NONE: u32 = u32::MAX;

/// The scope of shadow roots no sheet was collected for (no author rules apply).
const NO_RULES_SCOPE: u32 = u32::MAX - 1;

/// The style scope of each connected shadow root (see [`Element::tree_scope`]).
/// Roots with the same sheets share a scope, so their rules are indexed once.
type ShadowScopes = aero_style::FxHashMap<NodeId, u32>;

/// A flat, read-only copy of the element tree for styling: tree links are indices,
/// attributes and classes are borrowed slices found without walking DOM nodes, and
/// state and presentational hints are computed once. Unlike `Document` it is `Sync`,
/// so the parallel traversal can share it across threads.
struct Snapshot<'a> {
    nodes: Vec<SnapNode<'a>>,
    /// Elements whose descendants were left out: they and their subtrees
    /// are unchanged since the prior cascade, so all keep their styles
    /// (`Snapshot::new`'s `skip`).
    skipped: Vec<u32>,
    /// No-namespace attributes `(name, value)`; each node owns a range.
    attrs: Vec<(&'a str, &'a str)>,
}

struct SnapNode<'a> {
    node: NodeId,
    /// Tree links (within the element's own tree), for selector matching.
    parent: u32,
    prev: u32,
    next: u32,
    first_child: u32,
    /// Flat-tree links, which the style traversal and inheritance follow.
    flat_parent: u32,
    flat_next: u32,
    flat_first: u32,
    tree_scope: u32,
    /// The scope of the element's shadow root, if it is a host.
    shadow_scope: u32,
    /// The host, for the top-level elements of a shadow tree.
    shadow_host: u32,
    assigned_slot: u32,
    local_name: &'a str,
    id: Option<&'a str>,
    attrs: (u32, u32),
    /// The `class` attribute, scanned for a class only when matching (most
    /// elements of a restyle keep their styles and are never matched).
    class: Option<&'a str>,
    state: ElementState,
    document_element: bool,
    empty: bool,
    is_html: bool,
    is_svg: bool,
    #[cfg(feature = "script")]
    inline: Option<&'a [Declaration]>,
    /// `Document::touched` of the element (child list changes and edits of
    /// its character data children stamp it too, `:empty`).
    touched: u64,
    /// `Document::self_touched` of the element (attributes, text/`:empty`,
    /// interaction state; not bumped on non-empty child-list changes).
    self_touched: u64,
    /// `Document::self_touched` excluding interaction-only state changes.
    dom_self_touched: u64,
    /// `touched` plus interaction-state bumps that can affect following
    /// siblings via `+` / `~`.
    sibling_touched: u64,
    /// Bitmask of `ElementState` bits that changed since `prior` (0 if none).
    interaction_diff: u16,
    /// The latest `sibling_touched` among the preceding sibling elements,
    /// which `+`, `~` and `:nth-child(… of S)` look at.
    before_touched: u64,
    /// A `:has()` or `@container` rule may match differently for the
    /// element since the prior cascade (`Snapshot::mark_has_changes`,
    /// `Snapshot::mark_resized`).
    has_changed: bool,
}

impl<'a> Snapshot<'a> {
    /// Marks (`has_changed`) the elements in the flat subtrees of `resized`
    /// query containers: `@container` rules may match them differently.
    fn mark_resized(&mut self, resized: &aero_style::FxHashSet<NodeId>) {
        let n = self.nodes.len();
        // Per element: inside a resized container; flat parents may come
        // later (slots in shadow trees), so climb until a known answer.
        let mut inside: Vec<Option<bool>> = vec![None; n];
        let mut chain = Vec::new();
        for i in 0..n {
            let mut at = i as u32;
            let known = loop {
                if at == NONE {
                    break false;
                }
                if let Some(known) = inside[at as usize] {
                    break known;
                }
                if resized.contains(&self.nodes[at as usize].node) {
                    break true;
                }
                chain.push(at);
                at = self.nodes[at as usize].flat_parent;
            };
            if at != NONE && inside[at as usize].is_none() {
                inside[at as usize] = Some(true);
            }
            for link in chain.drain(..) {
                inside[link as usize] = Some(known);
            }
        }
        for (node, inside) in self.nodes.iter_mut().zip(inside) {
            node.has_changed |= inside == Some(true);
        }
    }

    /// Per element: whether it and its ancestors (in its tree, and the hosts
    /// of shadow trees it is in) were not touched since `version`, nor
    /// (`siblings`) their preceding siblings: selectors other than `:has()`
    /// match its descendants as they did then.
    fn matched_alike(
        &self,
        version: u64,
        siblings: bool,
        pure_append: bool,
        nth_ancestors: &[(aero_style::selector::Selector, u8)],
        interaction_ancestors: &[(aero_style::selector::Selector, u16)],
        quirks: bool,
    ) -> Vec<bool> {
        use aero_style::selector::{NTH_BACKWARD, NTH_FIRST_CHILD, NTH_FORWARD, NTH_LAST_CHILD};
        let mut alike = vec![false; self.nodes.len()];
        let cx = aero_style::selector::MatchContext {
            quirks,
            scope: None,
        };
        // Tree parents and shadow hosts come before the element.
        for (i, node) in self.nodes.iter().enumerate() {
            let up = |link: u32| link == NONE || alike[link as usize];
            let parent_changed_nth = if !nth_ancestors.is_empty()
                && node.parent != NONE
                && self.nodes[node.parent as usize].touched > version
            {
                let mut changed_mask = NTH_BACKWARD;
                if !(pure_append && node.before_touched <= version) {
                    changed_mask |= NTH_FORWARD;
                    let mut has_untouched_prev = false;
                    let mut p = node.prev;
                    while p != NONE {
                        if self.nodes[p as usize].touched <= version {
                            has_untouched_prev = true;
                            break;
                        }
                        p = self.nodes[p as usize].prev;
                    }
                    if !has_untouched_prev {
                        changed_mask |= NTH_FIRST_CHILD;
                    }
                }
                let mut has_untouched_next = false;
                let mut n = node.next;
                while n != NONE {
                    if self.nodes[n as usize].touched <= version {
                        has_untouched_next = true;
                        break;
                    }
                    n = self.nodes[n as usize].next;
                }
                if !has_untouched_next {
                    changed_mask |= NTH_LAST_CHILD;
                }
                self.element(i as u32).is_some_and(|e| {
                    nth_ancestors
                        .iter()
                        .any(|(s, m)| (*m & changed_mask) != 0 && s.matches(e, &cx))
                })
            } else {
                false
            };
            let interaction_breaks_descendants = node.interaction_diff != 0
                && !interaction_ancestors.is_empty()
                && self.element(i as u32).is_some_and(|e| {
                    interaction_ancestors
                        .iter()
                        .any(|(s, m)| (*m & node.interaction_diff) != 0 && s.matches(e, &cx))
                });
            alike[i] = node.dom_self_touched <= version
                && !interaction_breaks_descendants
                && (!siblings || node.before_touched <= version)
                && !parent_changed_nth
                && up(node.parent)
                && up(node.shadow_host);
        }
        alike
    }

    /// Marks the elements whose styles a `:has()` may have changed since the
    /// cascade of `version` (`has_changed`). A `:has()` looks at its anchor's
    /// descendants and later siblings, so the anchors of a changed element
    /// are its inclusive ancestors and their preceding siblings; those that
    /// match an anchor compound restyle themselves and, within the rule's
    /// reach, the elements that match its subject compound.
    /// Evaluates each matching anchor's `:has(...)` predicate against `doc` and
    /// compares with `prior_has_cache` so anchors whose truth value did not
    /// change do not invalidate descendants or bail out of subtree skipping.
    fn mark_has_changes(
        &mut self,
        doc: &Document,
        version: u64,
        anchors: &[HasAnchor],
        quirks: bool,
        prior_has_cache: &aero_style::FxHashMap<(NodeId, u32), bool>,
        has_updates: &mut Vec<((NodeId, u32), bool)>,
    ) -> bool {
        let n = self.nodes.len();
        let cx = aero_style::selector::MatchContext {
            quirks,
            scope: None,
        };
        let mut visited_ancestor = vec![false; n];
        let mut visited_sibling = vec![false; n];
        let any_sibling_has = anchors.iter().any(|a| a.looks_at_siblings);
        let mut changed = vec![false; n];
        // Per element: the anchors whose reach starts there (sparse; usually empty).
        let mut reaches: aero_style::FxHashMap<u32, Vec<u32>> = Default::default();
        let check = |i: usize,
                     only_siblings: bool,
                     snap: &Snapshot<'a>,
                     changed: &mut Vec<bool>,
                     reaches: &mut aero_style::FxHashMap<u32, Vec<u32>>,
                     has_updates: &mut Vec<((NodeId, u32), bool)>| {
            let Some(element) = snap.element(i as u32) else {
                return;
            };
            let node_id = snap.nodes[i].node;
            for (a, anchor) in anchors.iter().enumerate() {
                if only_siblings && !anchor.looks_at_siblings {
                    continue;
                }
                if !anchor.selector.matches(element, &cx) {
                    continue;
                }
                let key = (node_id, a as u32);
                let prev = prior_has_cache.get(&key).copied();
                // When the predicate was `false` on the prior cascade, no node
                // inside any skipped (unchanged) subtree matched it then or now,
                // so evaluating on `SnapElement` (which contains all touched
                // nodes, their ancestors, and their siblings) is exact and
                // avoids walking the full DOM.
                let now = if prev == Some(false) {
                    anchor.has_selector.matches(element, &cx)
                } else {
                    DomElement::new(doc, node_id)
                        .is_some_and(|dom_el| anchor.has_selector.matches(dom_el, &cx))
                };
                if prev == Some(now) {
                    continue;
                }
                has_updates.push((key, now));
                changed[i] = true;
                match anchor.reach {
                    HasReach::Anchor => {}
                    HasReach::Descendants => reaches.entry(i as u32).or_default().push(a as u32),
                    HasReach::Following => {
                        let mut next = i as u32;
                        while next != NONE {
                            reaches.entry(next).or_default().push(a as u32);
                            next = snap.nodes[next as usize].next;
                        }
                    }
                }
            }
        };
        for i in 0..n {
            if self.nodes[i].touched <= version && self.nodes[i].self_touched <= version {
                continue;
            }
            // Preorder: what an earlier change visited (its ancestors and their
            // preceding siblings) comes before this element, so the climb
            // stops where an earlier one went on.
            let mut a = i as u32;
            while a != NONE && !visited_ancestor[a as usize] {
                visited_ancestor[a as usize] = true;
                check(
                    a as usize,
                    false,
                    self,
                    &mut changed,
                    &mut reaches,
                    has_updates,
                );
                if any_sibling_has {
                    let mut prev = self.nodes[a as usize].prev;
                    while prev != NONE
                        && !visited_ancestor[prev as usize]
                        && !visited_sibling[prev as usize]
                    {
                        visited_sibling[prev as usize] = true;
                        check(
                            prev as usize,
                            true,
                            self,
                            &mut changed,
                            &mut reaches,
                            has_updates,
                        );
                        prev = self.nodes[prev as usize].prev;
                    }
                }
                a = self.nodes[a as usize].parent;
            }
        }
        // The anchors reaching each element: its own and its parent's (parents
        // come before their children in each tree's preorder).
        let mut skipped_reached = false;
        if !reaches.is_empty() {
            let mut groups: Vec<Vec<u32>> = Vec::new();
            let mut active: Vec<u32> = vec![NONE; n];
            for i in 0..n {
                let parent = self.nodes[i].parent;
                let inherited = if parent != NONE {
                    active[parent as usize]
                } else {
                    NONE
                };
                let own = reaches.remove(&(i as u32)).unwrap_or_default();
                let group = match (inherited != NONE, own.is_empty()) {
                    (_, true) => inherited,
                    (false, false) => {
                        let id = groups.len() as u32;
                        groups.push(own);
                        id
                    }
                    (true, false) => {
                        let mut all = groups[inherited as usize].clone();
                        for a in own {
                            if !all.contains(&a) {
                                all.push(a);
                            }
                        }
                        let id = groups.len() as u32;
                        groups.push(all);
                        id
                    }
                };
                active[i] = group;
                if !changed[i]
                    && group != NONE
                    && let Some(element) = self.element(i as u32)
                {
                    changed[i] = groups[group as usize]
                        .iter()
                        .any(|&a| anchors[a as usize].subject.matches(element, &cx));
                }
            }
            skipped_reached = self.skipped.iter().any(|&s| active[s as usize] != NONE);
        }
        for (node, changed) in self.nodes.iter_mut().zip(changed) {
            node.has_changed = changed;
        }
        skipped_reached
    }

    /// Snapshots the element subtree of `root` in tree order (`root` is index 0),
    /// then the shadow trees of its hosts, each scoped by `scopes`.
    /// With `skip` (the prior cascade and whether sibling combinators are
    /// used), the subtree of an element that will keep its style and whose
    /// descendants did not change since the prior cascade is left out: its
    /// descendants keep their styles too (see `fill_skipped`).
    #[allow(clippy::too_many_arguments)]
    fn new(
        root: DomElement<'a>,
        scopes: &ShadowScopes,
        prior: Option<&StylePrior>,
        skip: bool,
        siblings: bool,
        interaction_sibling_states: u16,
        interaction_sibling_compounds: &[(aero_style::selector::Selector, u16)],
        quirks: bool,
        dirty_scopes: &aero_style::FxHashSet<u32>,
        device_resized: bool,
    ) -> Self {
        let match_cx = aero_style::selector::MatchContext {
            quirks,
            scope: None,
        };
        let doc = root.doc;
        let ui = &doc.interaction;
        // Elements that contain the hovered/active/focused node are its inclusive
        // flat-tree ancestors (slots and shadow wrappers of slotted content, then
        // the host); a node outside the flat tree climbs its shadow-including ones.
        let flat = doc.has_shadow_trees();
        let ancestors = |node: Option<NodeId>| {
            let mut set = aero_style::FxHashSet::default();
            let mut next = node;
            while let Some(id) = next {
                set.insert(id);
                next = flat
                    .then(|| doc.flat_parent(id))
                    .flatten()
                    .or_else(|| doc.shadow_including_parent(id));
            }
            set
        };
        let (hovered, active, focus_within) = (
            ancestors(ui.hover),
            ancestors(ui.active),
            ancestors(ui.focus),
        );
        let interaction_changed = prior.is_some_and(|p| p.interaction != *ui);
        let (old_hovered, old_active, old_focus_within) = if interaction_changed {
            let old = &prior.expect("checked").interaction;
            (
                ancestors(old.hover),
                ancestors(old.active),
                ancestors(old.focus),
            )
        } else {
            Default::default()
        };
        let skip = prior.filter(|_| skip);
        let mut viewport_ancestors = aero_style::FxHashSet::default();
        if device_resized
            && let Some(prior) = skip
            && !prior.viewport_unit_nodes.is_empty()
        {
            for &id in prior.viewport_unit_nodes.iter() {
                let mut next = doc.shadow_including_parent(id);
                while let Some(anc) = next {
                    if !viewport_ancestors.insert(anc) {
                        break;
                    }
                    next = doc.shadow_including_parent(anc);
                }
            }
        }
        let cap = if skip.is_none() {
            prior.map_or(256, |p| p.styles.base_len())
        } else {
            256
        };
        let mut snap = Snapshot {
            nodes: Vec::with_capacity(cap),
            skipped: Vec::new(),
            attrs: Vec::with_capacity(cap * 2),
        };
        // One group per tree: its top-level elements, scope, host index and shadow
        // root. The document tree comes first; hosts queue their shadow trees.
        let mut groups: Vec<(Vec<DomElement<'a>>, u32, u32, NodeId)> =
            vec![(vec![root], DOCUMENT_SCOPE, NONE, doc.root)];
        // Per group: (first index, end index) of its nodes.
        let mut spans: Vec<(u32, u32)> = Vec::new();
        // Per snapshot node: whether it keeps its prior style (so a host's
        // shadow tree's top level may).
        let mut kept_flags: Vec<bool> = Vec::new();
        let mut g = 0;
        while g < groups.len() {
            let tops = std::mem::take(&mut groups[g].0);
            let (scope, host) = (groups[g].1, groups[g].2);
            let start = snap.nodes.len() as u32;
            // Depth-first preorder; `open` holds the chain of ancestors and, for each,
            // the index of its last child pushed so far (a virtual root first, so the
            // top-level elements are linked as siblings).
            let mut open: Vec<(u32, u32)> = vec![(NONE, NONE)];
            // With each element, whether its flat-tree parent keeps its style
            // (the document tree's top level has no parent; a shadow tree's
            // top level inherits from its host).
            let tops_kept =
                (host == NONE || kept_flags[host as usize]) && !dirty_scopes.contains(&scope);
            // A slot's flat subtree holds light children of the host, outside
            // the slot's own subtree: in a shadow tree with assigned slots,
            // nothing is left out (the host's whole tree is styled anew or
            // left out with the host).
            let may_leave_out = (host == NONE || !doc.has_assigned_slots(groups[g].3))
                && !dirty_scopes.contains(&scope);
            let mut stack: Vec<(DomElement<'a>, usize, bool)> =
                tops.into_iter().rev().map(|e| (e, 1, tops_kept)).collect();
            while let Some((e, depth, parent_kept)) = stack.pop() {
                open.truncate(depth);
                let index = snap.nodes.len() as u32;
                let (parent, prev) = open.last().map_or((NONE, NONE), |&(p, last)| (p, last));
                if prev != NONE {
                    snap.nodes[prev as usize].next = index;
                } else if parent != NONE {
                    snap.nodes[parent as usize].first_child = index;
                }
                if let Some(last) = open.last_mut() {
                    last.1 = index;
                }
                let element = e.element();
                let attrs_start = snap.attrs.len() as u32;
                for attr in &element.attrs {
                    if attr.name.ns.is_empty() {
                        snap.attrs.push((&attr.name.local, &attr.value));
                    }
                }
                let state = e.state_given(
                    hovered.contains(&e.id),
                    active.contains(&e.id),
                    focus_within.contains(&e.id),
                );
                // The element alone: inserting or removing a child, or changing a
                // text child (`:empty`), stamps the element itself; element
                // children matter only to `:has()`, whose documents never reuse.
                let mut touched = doc.touched(e.id);
                let mut dom_self_touched = doc.self_touched(e.id);
                let mut self_touched = dom_self_touched;
                let mut sibling_touched = touched;
                let mut interaction_diff = 0u16;
                if interaction_changed && let Some(p) = prior {
                    let diff = p
                        .styles
                        .get(e.id)
                        .map_or(u16::MAX, |kept| kept.state.0 ^ state.0);
                    if diff != 0 {
                        interaction_diff = diff;
                        let bump = p.version.saturating_add(1);
                        self_touched = self_touched.max(bump);
                        if (diff & interaction_sibling_states) != 0
                            && interaction_sibling_compounds
                                .iter()
                                .any(|(s, m)| (*m & diff) != 0 && s.matches(e, &match_cx))
                        {
                            sibling_touched = sibling_touched.max(bump);
                        }
                    }
                }
                let mut shadow_scope = NONE;
                if let Some(shadow) = doc.shadow_root(e.id) {
                    // A change to the shadow root's child list (which stamps the
                    // root) restyles the host and so its whole shadow tree.
                    let st = doc.touched(shadow);
                    touched = touched.max(st);
                    dom_self_touched = dom_self_touched.max(st);
                    self_touched = self_touched.max(st);
                    sibling_touched = sibling_touched.max(st);
                    shadow_scope = scopes.get(&shadow).copied().unwrap_or(NO_RULES_SCOPE);
                }
                snap.nodes.push(SnapNode {
                    node: e.id,
                    parent,
                    prev,
                    next: NONE,
                    first_child: NONE,
                    flat_parent: NONE,
                    flat_next: NONE,
                    flat_first: NONE,
                    tree_scope: scope,
                    shadow_scope,
                    shadow_host: if depth == 1 { host } else { NONE },
                    has_changed: false,
                    assigned_slot: NONE,
                    local_name: &element.name.local,
                    id: element.attr("id"),
                    attrs: (attrs_start, snap.attrs.len() as u32),
                    class: element.attr("class"),
                    state,
                    document_element: e.is_document_element(),
                    empty: false,
                    is_html: element.name.ns == html5ever::ns!(html),
                    is_svg: element.name.ns == html5ever::ns!(svg),
                    #[cfg(feature = "script")]
                    inline: element
                        .inline_style
                        .as_ref()
                        .map(|block| block.declarations.as_slice()),
                    touched,
                    self_touched,
                    dom_self_touched,
                    sibling_touched,
                    interaction_diff,
                    before_touched: if prev == NONE {
                        0
                    } else {
                        let prev = &snap.nodes[prev as usize];
                        prev.before_touched.max(prev.sibling_touched)
                    },
                });
                open.push((index, NONE));
                // Whether the element (or its interaction-only ancestor chain)
                // can allow unchanged descendant subtrees to be left out of the
                // snapshot. Left-out roots are verified by `Arc::ptr_eq` after
                // the cascade, falling back automatically if an ancestor's style
                // or descendant selector matching actually changed.
                let kept_for_children = skip.is_some_and(|prior| {
                    let node = &snap.nodes[index as usize];
                    parent_kept
                        && node.dom_self_touched <= prior.version
                        && (shadow_scope == NONE || !dirty_scopes.contains(&shadow_scope))
                        && (!siblings || node.before_touched <= prior.version)
                        && (parent == NONE || snap.nodes[parent as usize].touched <= prior.version)
                        && prior.styles.get(e.id).is_some()
                });
                let kept = kept_for_children && interaction_diff == 0;
                kept_flags.push(kept_for_children);
                let in_interaction_chain = interaction_changed
                    && (hovered.contains(&e.id)
                        || old_hovered.contains(&e.id)
                        || active.contains(&e.id)
                        || old_active.contains(&e.id)
                        || focus_within.contains(&e.id)
                        || old_focus_within.contains(&e.id));
                let in_viewport_chain = device_resized
                    && skip.is_some_and(|prior| {
                        prior.viewport_unit_nodes.contains(&e.id)
                            || viewport_ancestors.contains(&e.id)
                    });
                let leave_out = kept
                    && may_leave_out
                    && !in_interaction_chain
                    && !in_viewport_chain
                    && skip.is_some_and(|prior| doc.subtree_generation(e.id) <= prior.generation);
                if leave_out {
                    snap.skipped.push(index);
                } else if let Some(shadow) = doc.shadow_root(e.id) {
                    // A left-out host's shadow tree is left out with it.
                    let tops = doc
                        .children(shadow)
                        .filter_map(|c| DomElement::new(doc, c))
                        .collect();
                    groups.push((tops, shadow_scope, index, shadow));
                }
                // One pass over the children finds the element children and
                // `:empty` (no element child, no non-empty text).
                let mut is_empty = true;
                let at = stack.len();
                // The flat parent of a host's light children is a slot (or
                // none), and a slot's children are fallback content: their
                // DOM parent's state says nothing about it.
                let children_kept = kept
                    && shadow_scope == NONE
                    && !(element.name.ns == html5ever::ns!(html) && &*element.name.local == "slot");
                let mut child = doc.node(e.id).first_child;
                while let Some(c) = child {
                    let node = doc.node(c);
                    match &node.kind {
                        NodeKind::Element(_) => {
                            is_empty = false;
                            if leave_out {
                                break;
                            }
                            if let Some(c) = DomElement::new(doc, c) {
                                stack.push((c, depth + 1, children_kept));
                            }
                        }
                        NodeKind::Text(t) if !t.is_empty() => {
                            is_empty = false;
                            if leave_out {
                                break;
                            }
                        }
                        _ => {}
                    }
                    child = node.next_sibling;
                }
                // Reversed, so the first child is visited first.
                stack[at..].reverse();
                snap.nodes[index as usize].empty = is_empty;
            }
            spans.push((start, snap.nodes.len() as u32));
            g += 1;
        }
        for node in &mut snap.nodes {
            node.flat_parent = node.parent;
            node.flat_next = node.next;
            node.flat_first = node.first_child;
        }
        if groups.len() > 1 {
            snap.link_flat_tree(doc, &groups, &spans);
        }
        snap
    }

    /// The flat tree (CSS Scoping §2.2) over the snapshot: a host's children are its
    /// shadow tree's top-level elements (then light children assigned to no slot,
    /// which are styled but never rendered), and a slot's children are the elements
    /// assigned to it (then its fallback content).
    fn link_flat_tree(
        &mut self,
        doc: &Document,
        groups: &[(Vec<DomElement<'a>>, u32, u32, NodeId)],
        spans: &[(u32, u32)],
    ) {
        let tree_children = |snap: &Self, parent: u32| {
            let mut out = Vec::new();
            let mut child = snap.nodes[parent as usize].first_child;
            while child != NONE {
                out.push(child);
                child = snap.nodes[child as usize].next;
            }
            out
        };
        let mut lists: Vec<(u32, Vec<u32>)> = Vec::new();
        for (&(_, _, host, shadow), &(start, end)) in groups.iter().zip(spans).skip(1) {
            let light = tree_children(self, host);
            let light_ids: aero_style::FxHashMap<NodeId, u32> = light
                .iter()
                .map(|&i| (self.nodes[i as usize].node, i))
                .collect();
            let slots: aero_style::FxHashMap<NodeId, u32> = (start..end)
                .filter(|&i| self.nodes[i as usize].local_name == "slot")
                .map(|i| (self.nodes[i as usize].node, i))
                .collect();
            for (slot, assigned) in doc.slot_assignments(shadow) {
                let Some(&slot_index) = slots.get(&slot) else {
                    continue;
                };
                let mut list: Vec<u32> = assigned
                    .iter()
                    .filter_map(|n| light_ids.get(n).copied())
                    .collect();
                if list.is_empty() {
                    continue;
                }
                for &i in &list {
                    self.nodes[i as usize].assigned_slot = slot_index;
                }
                list.extend(tree_children(self, slot_index));
                lists.push((slot_index, list));
            }
            // Top-level elements of the shadow tree, linked as siblings at depth 1.
            let mut list = Vec::new();
            let mut top = if end > start { start } else { NONE };
            while top != NONE {
                list.push(top);
                top = self.nodes[top as usize].next;
            }
            list.extend(
                light
                    .into_iter()
                    .filter(|&i| self.nodes[i as usize].assigned_slot == NONE),
            );
            lists.push((host, list));
        }
        for (parent, list) in lists {
            self.nodes[parent as usize].flat_first = list.first().copied().unwrap_or(NONE);
            for (k, &i) in list.iter().enumerate() {
                let node = &mut self.nodes[i as usize];
                node.flat_parent = parent;
                node.flat_next = list.get(k + 1).copied().unwrap_or(NONE);
            }
        }
    }

    fn element(&self, index: u32) -> Option<SnapElement<'_, 'a>> {
        (index != NONE).then_some(SnapElement { snap: self, index })
    }

    /// Re-keys styles computed for snapshot elements by their DOM elements.
    fn dom_tree(
        &self,
        doc: &'a Document,
        tree: StyleTree<SnapElement<'_, 'a>>,
    ) -> StyleTree<DomElement<'a>> {
        let dom = |e: SnapElement<'_, 'a>| {
            DomElement::new(doc, self.nodes[e.index as usize].node).expect("snapshot element")
        };
        StyleTree {
            styles: tree.styles.into_iter().map(|(e, s)| (dom(e), s)).collect(),
            pseudo_styles: tree
                .pseudo_styles
                .into_iter()
                .map(|((e, p), s)| ((dom(e), p), s))
                .collect(),
            diagnostics: tree.diagnostics,
        }
    }

    /// Re-keys `tree` (styles of this document) by snapshot elements.
    fn snap_tree(&self, tree: &StyleTree<DomElement<'a>>) -> StyleTree<SnapElement<'_, 'a>> {
        let index: aero_style::FxHashMap<NodeId, u32> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.node, i as u32))
            .collect();
        let snap = |e: &DomElement<'a>| {
            index
                .get(&e.id)
                .map(|&index| SnapElement { snap: self, index })
        };
        StyleTree {
            styles: tree
                .styles
                .iter()
                .filter_map(|(e, s)| Some((snap(e)?, s.clone())))
                .collect(),
            pseudo_styles: tree
                .pseudo_styles
                .iter()
                .filter_map(|((e, p), s)| Some(((snap(e)?, *p), s.clone())))
                .collect(),
            diagnostics: tree.diagnostics.clone(),
        }
    }
}

/// An element of a [`Snapshot`].
#[derive(Clone, Copy)]
struct SnapElement<'s, 'a> {
    snap: &'s Snapshot<'a>,
    index: u32,
}

impl PartialEq for SnapElement<'_, '_> {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
    }
}
impl Eq for SnapElement<'_, '_> {}
impl std::hash::Hash for SnapElement<'_, '_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.index.hash(state)
    }
}

impl<'s, 'a> SnapElement<'s, 'a> {
    fn node(&self) -> &'s SnapNode<'a> {
        &self.snap.nodes[self.index as usize]
    }
    fn attrs(&self) -> &'s [(&'a str, &'a str)] {
        let (start, end) = self.node().attrs;
        &self.snap.attrs[start as usize..end as usize]
    }
}

impl Element for SnapElement<'_, '_> {
    fn opaque(&self) -> u64 {
        u64::from(self.index)
    }
    #[cfg(feature = "script")]
    fn inline_declarations(&self) -> Option<&[Declaration]> {
        self.node().inline
    }
    fn tree_scope(&self) -> u32 {
        self.node().tree_scope
    }
    fn shadow_scope(&self) -> Option<u32> {
        let scope = self.node().shadow_scope;
        (scope != NONE).then_some(scope)
    }
    fn shadow_host(&self) -> Option<Self> {
        self.snap.element(self.node().shadow_host)
    }
    fn assigned_slot(&self) -> Option<Self> {
        self.snap.element(self.node().assigned_slot)
    }
    fn style_first_child(&self) -> Option<Self> {
        self.snap.element(self.node().flat_first)
    }
    fn style_next_sibling(&self) -> Option<Self> {
        self.snap.element(self.node().flat_next)
    }
    fn style_parent(&self) -> Option<Self> {
        self.snap.element(self.node().flat_parent)
    }
    fn parent_element(&self) -> Option<Self> {
        self.snap.element(self.node().parent)
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.snap.element(self.node().prev)
    }
    fn next_sibling_element(&self) -> Option<Self> {
        self.snap.element(self.node().next)
    }
    fn first_child_element(&self) -> Option<Self> {
        self.snap.element(self.node().first_child)
    }
    fn is_document_element(&self) -> bool {
        self.node().document_element
    }
    fn local_name(&self) -> &str {
        self.node().local_name
    }
    fn id(&self) -> Option<&str> {
        self.node().id
    }
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs()
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| *v)
    }
    fn for_each_attr_name(&self, f: &mut dyn FnMut(&str)) {
        for (name, _) in self.attrs() {
            f(name);
        }
    }
    fn has_class(&self, class: &str, case_insensitive: bool) -> bool {
        self.node().class.is_some_and(|list| {
            aero_style::element::class_list_contains(list, class, case_insensitive)
        })
    }
    fn state(&self) -> ElementState {
        self.node().state
    }
    fn is_empty(&self) -> bool {
        self.node().empty
    }
}

/// Styles the tree of `root` through a [`Snapshot`], on all cores for large documents.
fn style_snapshot<'a>(
    stylist: &mut Stylist,
    root: DomElement<'a>,
    scopes: &ShadowScopes,
    container_size: impl Fn(NodeId) -> Option<(f32, f32)> + Sync,
    previous: Option<&StyleTree<DomElement<'a>>>,
) -> StyleTree<DomElement<'a>> {
    style_snapshot_reusing(
        stylist,
        root,
        scopes,
        container_size,
        previous,
        None,
        &Default::default(),
        &Default::default(),
        None,
        false,
        false,
        0,
    )
    .0
    .0
}

/// A cascade's styles, the style table (for O(1) lookup & O(dirty) reuse),
/// whether any styled element uses CSS counters, `:has()` predicate cache
/// updates, the skipped subtree roots, and elements whose style uses viewport units.
type Restyled<'a> = (
    StyleTree<DomElement<'a>>,
    Option<StyleTable>,
    bool,
    Vec<((NodeId, u32), bool)>,
    Unchanged,
    Arc<aero_style::FxHashSet<NodeId>>,
);

/// An element's computed styles from an earlier cascade, with the style it
/// inherited from then (see [`StylePrior`]).
#[derive(Clone)]
pub(crate) struct PriorStyle {
    node: NodeId,
    style: Arc<aero_style::ComputedStyle>,
    pseudos: aero_style::Pseudos,
    parent: Option<Arc<aero_style::ComputedStyle>>,
    state: ElementState,
}

/// Immutable, cheaply-cloneable element style table: a dense base array by
/// arena index plus a small delta overlay (`None` = tombstone for detached nodes).
#[derive(Clone, Default)]
pub(crate) struct StyleTable {
    base: Arc<Vec<Option<PriorStyle>>>,
    delta: Arc<aero_style::FxHashMap<NodeId, Option<PriorStyle>>>,
}

impl StyleTable {
    fn base_len(&self) -> usize {
        self.base.len()
    }

    fn from_base(base: Vec<Option<PriorStyle>>) -> Self {
        Self {
            base: Arc::new(base),
            delta: Arc::new(Default::default()),
        }
    }

    /// Returns a new table with `updates` and detached `removals` overlaid on `self`,
    /// compacting into a fresh `base` once `delta` grows past 25% of `base` or
    /// when `force_compact` is true.
    fn with_updates(
        &self,
        doc: &Document,
        updates: Vec<PriorStyle>,
        removals: &[NodeId],
        force_compact: bool,
    ) -> Self {
        let new_delta_est = self.delta.len() + updates.len() + removals.len();
        if force_compact || (new_delta_est > 512 && new_delta_est * 4 > self.base.len()) {
            let max_idx = updates
                .iter()
                .map(|u| u.node.arena_index() + 1)
                .chain(self.delta.keys().map(|id| id.arena_index() + 1))
                .max()
                .unwrap_or(0)
                .max(self.base.len());
            let mut base = (*self.base).clone();
            if base.len() < max_idx {
                base.resize_with(max_idx, || None);
            }
            for (id, ps) in self.delta.iter() {
                base[id.arena_index()] = ps.clone();
            }
            if force_compact {
                for slot in &mut base {
                    if let Some(ps) = slot
                        && !doc.in_document(ps.node)
                    {
                        *slot = None;
                    }
                }
            } else {
                for &id in removals {
                    if let Some(slot) = base.get_mut(id.arena_index())
                        && slot.as_ref().is_some_and(|ps| ps.node == id)
                    {
                        *slot = None;
                    }
                }
            }
            for ps in updates {
                let idx = ps.node.arena_index();
                base[idx] = Some(ps);
            }
            return Self::from_base(base);
        }
        let mut delta = (*self.delta).clone();
        delta.reserve(updates.len() + removals.len());
        for &id in removals {
            if self.get(id).is_some() {
                delta.insert(id, None);
            }
        }
        for ps in updates {
            delta.insert(ps.node, Some(ps));
        }
        Self {
            base: Arc::clone(&self.base),
            delta: Arc::new(delta),
        }
    }

    #[inline]
    fn get(&self, id: NodeId) -> Option<&PriorStyle> {
        if !self.delta.is_empty()
            && let Some(entry) = self.delta.get(&id)
        {
            return entry.as_ref();
        }
        self.base
            .get(id.arena_index())?
            .as_ref()
            .filter(|k| k.node == id)
    }

    #[inline]
    pub(crate) fn style_of(&self, id: NodeId) -> Option<&Arc<aero_style::ComputedStyle>> {
        Some(&self.get(id)?.style)
    }

    #[inline]
    pub(crate) fn pseudo_of(
        &self,
        id: NodeId,
        pseudo: aero_style::PseudoElement,
    ) -> Option<&Arc<aero_style::ComputedStyle>> {
        let kept = self.get(id)?;
        match pseudo {
            aero_style::PseudoElement::Before => kept.pseudos[0].as_ref(),
            aero_style::PseudoElement::After => kept.pseudos[1].as_ref(),
            aero_style::PseudoElement::Placeholder => kept.pseudos[2].as_ref(),
            _ => None,
        }
    }

    #[cfg(feature = "script")]
    #[inline]
    pub(crate) fn box_pseudo_of(
        &self,
        id: NodeId,
        pseudo: Option<crate::render::BoxPseudo>,
    ) -> Option<&Arc<aero_style::ComputedStyle>> {
        let kept = self.get(id)?;
        match pseudo {
            None => Some(&kept.style),
            Some(crate::render::BoxPseudo::Before) => kept.pseudos[0].as_ref(),
            Some(crate::render::BoxPseudo::After) => kept.pseudos[1].as_ref(),
            Some(crate::render::BoxPseudo::Marker | crate::render::BoxPseudo::Other) => None,
        }
    }

    fn for_each_live(&self, doc: &Document, mut f: impl FnMut(NodeId, &PriorStyle)) {
        for (id, entry) in self.delta.iter() {
            if let Some(ps) = entry
                && doc.in_document(*id)
            {
                f(*id, ps);
            }
        }
        for slot in self.base.iter() {
            if let Some(ps) = slot
                && !self.delta.contains_key(&ps.node)
                && doc.in_document(ps.node)
            {
                f(ps.node, ps);
            }
        }
    }
}

fn style_uses_counters(style: &aero_style::ComputedStyle) -> bool {
    !style.counter_reset.is_empty()
        || !style.counter_increment.is_empty()
        || !style.counter_set.is_empty()
}

fn pseudo_uses_counters(style: &aero_style::ComputedStyle) -> bool {
    style_uses_counters(style)
        || matches!(
            &*style.content,
            aero_style::Content::Items(items)
                if items.iter().any(|i| matches!(
                    i,
                    aero_style::ContentItem::Counter { .. }
                        | aero_style::ContentItem::Counters { .. }
                ))
        )
}

/// A document's computed styles kept for its next cascade, which reuses the
/// styles of elements that cannot have changed: the element and its child
/// nodes were not touched since `version` (attributes, children, `:empty`), no
/// preceding sibling was (sibling combinators), and it inherits from the very
/// same parent style object (so an ancestor that was restyled for any reason
/// restyles its whole subtree, including a host's shadow tree and the light
/// children slotted into it). The cascade-wide inputs must match too: the
/// device, the sheets and the trees they apply to, the interaction state and
/// the flat tree (`flat_epoch`: shadow attachment, manual slot assignment)
/// and the query container sizes (a cascade uses the sizes the last layout
/// measured; styles computed with other sizes are not reused); documents
/// with `:has()` rules never reuse.
pub(crate) struct StylePrior {
    version: u64,
    /// The cascade's render generation (`Document::begin_render`): subtrees
    /// with no newer change keep all their styles.
    generation: u32,
    device: Device,
    quirks: bool,
    /// Cached built stylist for reuse when stylesheets and shadow roots are unchanged.
    stylist: Stylist,
    sheet_epoch: u64,
    flat_epoch: u64,
    base_href: Option<String>,
    sheet_diagnostics: Arc<Vec<String>>,
    had_missing_sheets: bool,
    /// `media` attributes on document `<link>`/`<style>` elements; if none
    /// change match result on a viewport resize, the prior stylist can be
    /// reused with `set_device`.
    sheet_media: Arc<Vec<String>>,
    /// True if any sheet contains `@import` (which may carry its own media query).
    has_import_media: bool,
    /// Holding the sheets keeps their addresses from being reused.
    sheets: Vec<(Origin, Arc<aero_style::Stylesheet>)>,
    /// The tree scope of each sheet, and of each shadow root: the same sheets
    /// in the same trees.
    sheet_scopes: Vec<u32>,
    shadow_scopes: ShadowScopes,
    interaction: crate::dom::Interaction,
    /// Persistent base+delta style table by node arena index.
    styles: StyleTable,
    /// True if any element or pseudo-element in `styles` uses CSS counters.
    uses_counters: bool,
    /// Elements whose computed style or pseudo-element style uses viewport units
    /// (`vw`/`vh`/`vmin`/`vmax`).
    viewport_unit_nodes: Arc<aero_style::FxHashSet<NodeId>>,
    /// Cached `@font-face` rules from author sheets.
    font_faces: Arc<Vec<aero_style::stylesheet::FontFaceRule>>,
    /// Whether any active sheet contains `@container` rules.
    has_container_rules: bool,
    /// Cached `:has(...)` predicate truth values per `(anchor_node, anchor_idx)`.
    has_cache: Arc<aero_style::FxHashMap<(NodeId, u32), bool>>,
    /// The query container sizes the styles were computed with, and the
    /// sizes the layout after the cascade measured (the next cascade's).
    container_sizes: Arc<ContainerSizes>,
    measured: Option<Arc<ContainerSizes>>,
    skip_has_cooldown: u8,
}

/// Content-box sizes of query containers, as layout measured them.
pub(crate) type ContainerSizes = std::collections::HashMap<NodeId, (f32, f32)>;

/// Query container sizes equal for styling (the NaN heights of inline-size
/// containers are equal).
pub(crate) fn same_size(a: (f32, f32), b: (f32, f32)) -> bool {
    let same = |x: f32, y: f32| (x.is_nan() && y.is_nan()) || (x - y).abs() < 0.01;
    same(a.0, b.0) && same(a.1, b.1)
}

/// The query containers whose sizes differ between `a` and `b` (or that
/// only one has).
fn changed_containers(
    a: &ContainerSizes,
    b: &ContainerSizes,
    prior: &StylePrior,
    stylist: &mut Stylist,
) -> aero_style::FxHashSet<NodeId> {
    let mut out = aero_style::FxHashSet::default();
    let mut check = |id: NodeId, old: Option<(f32, f32)>, new: Option<(f32, f32)>| {
        if let (Some(o), Some(n)) = (old, new)
            && same_size(o, n)
        {
            return;
        }
        let differs = prior
            .styles
            .get(id)
            .is_none_or(|p| stylist.container_conditions_differ(&p.style.container_name, old, new));
        if differs {
            out.insert(id);
        }
    };
    for (&id, &old) in a {
        check(id, Some(old), b.get(&id).copied());
    }
    for (&id, &new) in b {
        if !a.contains_key(&id) {
            check(id, None, Some(new));
        }
    }
    out
}

impl StylePrior {
    /// Records the container sizes the layout of these styles measured.
    pub(crate) fn set_measured(&mut self, sizes: Arc<ContainerSizes>) {
        self.measured = Some(sizes);
    }

    /// Updates cached styles and container sizes after a `@container` second
    /// pass so the next cascade sees consistent `container_sizes` and styles.
    pub(crate) fn update_after_container_restyle(
        &mut self,
        doc: &Document,
        restyled: &StyledDocument<'_>,
        sizes: Arc<ContainerSizes>,
    ) {
        let len = restyled
            .tree
            .styles
            .keys()
            .map(|e| e.id.arena_index() + 1)
            .max()
            .unwrap_or(0)
            .max(self.styles.base_len());
        let mut base: Vec<Option<PriorStyle>> = Vec::with_capacity(len);
        base.resize_with(len, || None);
        let mut pseudos_by_idx: Vec<aero_style::Pseudos> = vec![Default::default(); len];
        let mut uses_counters = false;
        let mut viewport_unit_nodes = aero_style::FxHashSet::default();
        for ((e, p), style) in &restyled.tree.pseudo_styles {
            if pseudo_uses_counters(style) {
                uses_counters = true;
            }
            if style.uses_viewport_units {
                viewport_unit_nodes.insert(e.id);
            }
            let slot = match p {
                aero_style::PseudoElement::Before => 0,
                aero_style::PseudoElement::After => 1,
                aero_style::PseudoElement::Placeholder => 2,
                _ => continue,
            };
            let idx = e.id.arena_index();
            if idx < len {
                pseudos_by_idx[idx][slot] = Some(style.clone());
            }
        }
        let flat = doc.has_shadow_trees();
        for (e, style) in &restyled.tree.styles {
            if style_uses_counters(style) {
                uses_counters = true;
            }
            if style.uses_viewport_units {
                viewport_unit_nodes.insert(e.id);
            }
            let idx = e.id.arena_index();
            let parent_id = if flat {
                doc.flat_parent(e.id)
            } else {
                doc.node(e.id).parent
            };
            let parent = parent_id
                .and_then(|pid| DomElement::new(doc, pid))
                .and_then(|pe| restyled.tree.styles.get(&pe).cloned());
            let prev_state = self
                .styles
                .get(e.id)
                .map_or_else(ElementState::default, |k| k.state);
            base[idx] = Some(PriorStyle {
                node: e.id,
                style: style.clone(),
                pseudos: std::mem::take(&mut pseudos_by_idx[idx]),
                parent,
                state: prev_state,
            });
        }
        self.styles = StyleTable::from_base(base);
        self.uses_counters = uses_counters;
        self.viewport_unit_nodes = Arc::new(viewport_unit_nodes);
        self.container_sizes = sizes.clone();
        self.measured = Some(sizes);
    }

    /// Whether any active stylesheet rule sets `cursor` on an interaction pseudo-class.
    #[cfg(feature = "script")]
    #[allow(dead_code)]
    pub(crate) fn has_interaction_cursor_rules(&self) -> bool {
        self.stylist.has_interaction_cursor_rules()
    }

    /// O(1) lookup of an element's (or `::before`/`::after`) computed style by arena index.
    #[cfg(feature = "script")]
    pub(crate) fn style_for(
        &self,
        node: NodeId,
        pseudo: Option<crate::render::BoxPseudo>,
    ) -> Option<&Arc<aero_style::ComputedStyle>> {
        self.styles.box_pseudo_of(node, pseudo)
    }
}

/// `style_snapshot` that takes element styles from `prior` where they still
/// hold, and returns this cascade's styles to keep if `keep`.
#[allow(clippy::too_many_arguments)]
fn style_snapshot_reusing<'a>(
    stylist: &mut Stylist,
    root: DomElement<'a>,
    scopes: &ShadowScopes,
    container_size: impl Fn(NodeId) -> Option<(f32, f32)> + Sync,
    previous: Option<&StyleTree<DomElement<'a>>>,
    prior: Option<&StylePrior>,
    resized: &aero_style::FxHashSet<NodeId>,
    dirty_scopes: &aero_style::FxHashSet<u32>,
    added_filter: Option<&aero_style::SheetFilter>,
    device_resized: bool,
    keep: bool,
    skip_has_cooldown: u8,
) -> (Restyled<'a>, u8) {
    // Unchanged subtrees are left out of the snapshot (not with a previous
    // tree: container query passes restyle everything they reach).
    // With `:has()`, subtrees may still be left out when `has_anchors` is
    // available; if any `:has()` anchor reaches a skipped descendant, the skip
    // pass falls back to a full snapshot and cools down briefly so repeated
    // broad DOM mutations avoid double cascades.
    let skip = previous.is_none()
        && (!stylist.uses_has() || stylist.has_anchors().is_some())
        && resized.is_empty()
        && added_filter.is_none()
        && skip_has_cooldown == 0
        && std::env::var_os("AERO_NO_STYLE_SKIP").is_none();
    if skip
        && let Some(styled) = style_snapshot_pass(
            stylist,
            root,
            scopes,
            &container_size,
            previous,
            prior,
            resized,
            dirty_scopes,
            added_filter,
            device_resized,
            keep,
            true,
        )
    {
        return (styled, 0);
    }
    if skip && prior.is_some() && std::env::var_os("AERO_STYLE_TIMINGS").is_some() {
        eprintln!("style skip pass fell back");
    }
    // If a viewport resize changed the root element (e.g. `html { font-size: 2vw }`),
    // drop `prior` on the fallback pass so `rem` descendants recompute cleanly.
    let fallback_prior =
        if device_resized && prior.is_some_and(|p| p.viewport_unit_nodes.contains(&root.id)) {
            None
        } else {
            prior
        };
    let next_cooldown = 0;
    let styled = style_snapshot_pass(
        stylist,
        root,
        scopes,
        &container_size,
        previous,
        fallback_prior,
        resized,
        dirty_scopes,
        added_filter,
        device_resized,
        keep,
        false,
    )
    .expect("a pass without left-out subtrees completes");
    (styled, next_cooldown)
}

/// A prior cascade's styles for `style_snapshot_pass`.
struct PriorReuse<'p, 's, 'a> {
    prior: &'p StylePrior,
    snap: &'s Snapshot<'a>,
    siblings: bool,
    device_resized: bool,
    dirty_scopes: &'p aero_style::FxHashSet<u32>,
    added_filter: Option<&'p aero_style::SheetFilter>,
    /// By snapshot index: `Snapshot::matched_alike`.
    matched_alike: Vec<bool>,
}

impl PriorReuse<'_, '_, '_> {
    fn kept(&self, node: &SnapNode<'_>) -> Option<&PriorStyle> {
        self.prior.styles.get(node.node)
    }
}

impl<'s, 'a> aero_style::ReuseStyles<SnapElement<'s, 'a>> for PriorReuse<'_, 's, 'a> {
    fn reuse(
        &self,
        e: SnapElement<'s, 'a>,
        parent: Option<&Arc<aero_style::ComputedStyle>>,
    ) -> Option<(Arc<aero_style::ComputedStyle>, aero_style::Pseudos)> {
        let version = self.prior.version;
        let node = e.node();
        if node.self_touched > version
            || node.has_changed
            || (self.siblings && node.before_touched > version)
            || (!self.dirty_scopes.is_empty()
                && (self.dirty_scopes.contains(&node.tree_scope)
                    || (node.shadow_scope != NONE
                        && self.dirty_scopes.contains(&node.shadow_scope))
                    || self
                        .snap
                        .nodes
                        .get(node.flat_parent as usize)
                        .is_some_and(|p| self.dirty_scopes.contains(&p.tree_scope))))
            || (node.tree_scope == DOCUMENT_SCOPE
                && self
                    .added_filter
                    .is_some_and(|f| f.could_match(e, node.parent == NONE)))
            || self
                .snap
                .nodes
                .get(node.flat_parent as usize)
                .is_some_and(|parent| parent.touched > version)
        {
            return None;
        }
        let kept = self.kept(node)?;
        if self.device_resized
            && (kept.style.uses_viewport_units
                || kept.pseudos.iter().flatten().any(|p| p.uses_viewport_units))
        {
            return None;
        }
        match (parent, &kept.parent) {
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => {}
            (None, None) => {}
            _ => return None,
        }
        Some((kept.style.clone(), kept.pseudos.clone()))
    }

    /// The prior styles when equal to the new ones, for an element whose
    /// descendants match selectors as they did then: they may keep theirs.
    fn canonical(
        &self,
        e: SnapElement<'s, 'a>,
        style: &Arc<aero_style::ComputedStyle>,
        pseudos: &aero_style::Pseudos,
    ) -> Option<(Arc<aero_style::ComputedStyle>, aero_style::Pseudos)> {
        if !self
            .matched_alike
            .get(e.index as usize)
            .copied()
            .unwrap_or(false)
        {
            return None;
        }
        let kept = self.kept(e.node())?;
        (*kept.style == **style && kept.pseudos == *pseudos)
            .then(|| (kept.style.clone(), kept.pseudos.clone()))
    }
}

/// One `style_snapshot_reusing` pass; with `skip`, None if a left-out
/// subtree turns out not to keep its styles (then nothing is left out).
#[allow(clippy::too_many_arguments)]
fn style_snapshot_pass<'a>(
    stylist: &mut Stylist,
    root: DomElement<'a>,
    scopes: &ShadowScopes,
    container_size: &(impl Fn(NodeId) -> Option<(f32, f32)> + Sync),
    previous: Option<&StyleTree<DomElement<'a>>>,
    prior: Option<&StylePrior>,
    resized: &aero_style::FxHashSet<NodeId>,
    dirty_scopes: &aero_style::FxHashSet<u32>,
    added_filter: Option<&aero_style::SheetFilter>,
    device_resized: bool,
    keep: bool,
    skip: bool,
) -> Option<Restyled<'a>> {
    // Earlier siblings' attributes and state matter only to `+` and `~` (and
    // to `:has()` when skipping, so a touched element's later siblings stay in
    // the snapshot for `:has(+ ...)` / `:has(~ ...)` evaluation).
    let siblings =
        prior.is_some() && (stylist.uses_sibling_combinators() || (skip && stylist.uses_has()));
    let interaction_sibling_states = if prior.is_some() {
        stylist.interaction_sibling_states()
    } else {
        0
    };
    let interaction_sibling_compounds = if interaction_sibling_states != 0 {
        Some(stylist.interaction_sibling_compounds())
    } else {
        None
    };
    let mut snap = Snapshot::new(
        root,
        scopes,
        prior,
        skip,
        siblings,
        interaction_sibling_states,
        interaction_sibling_compounds.as_deref().unwrap_or(&[]),
        stylist.quirks_mode,
        dirty_scopes,
        device_resized,
    );
    let mut has_updates = Vec::new();
    if let Some(prior) = prior
        && stylist.uses_has()
        && let Some(anchors) = stylist.has_anchors()
    {
        let skipped_reached = snap.mark_has_changes(
            root.doc,
            prior.version,
            &anchors,
            stylist.quirks_mode,
            &prior.has_cache,
            &mut has_updates,
        );
        if skip && skipped_reached {
            return None;
        }
    }
    if !resized.is_empty() {
        snap.mark_resized(resized);
    }
    let snap = snap;
    let previous = previous.map(|tree| snap.snap_tree(tree));
    let first = snap.element(0).expect("the root is snapshotted");
    let hints = |e: SnapElement<'_, '_>| presentational_hints_of(e);
    let sizes = |e: SnapElement<'_, '_>| container_size(e.node().node);
    let nth_ancestors = prior.map(|_| stylist.nth_ancestor_compounds());
    let interaction_ancestors = prior.map(|_| stylist.interaction_ancestor_compounds());
    let matched_alike = prior.map(|prior| {
        let pure_append = root.doc.child_removed_epoch() <= prior.version;
        snap.matched_alike(
            prior.version,
            siblings,
            pure_append,
            nth_ancestors.as_deref().unwrap_or(&[]),
            interaction_ancestors.as_deref().unwrap_or(&[]),
            stylist.quirks_mode,
        )
    });
    let reuse = prior.map(|prior| PriorReuse {
        prior,
        snap: &snap,
        siblings,
        device_resized,
        dirty_scopes,
        added_filter,
        matched_alike: matched_alike.unwrap_or_default(),
    });
    let reuse = reuse
        .as_ref()
        .map(|reuse| reuse as &aero_style::Reuse<'_, SnapElement<'_, '_>>);
    let tree = if snap.nodes.len() >= PARALLEL_STYLE_MIN_ELEMENTS
        && std::env::var_os("AERO_SEQ_STYLE").is_none()
    {
        stylist.restyle_parallel_reusing(first, hints, sizes, previous.as_ref(), reuse)
    } else {
        stylist.restyle_reusing(first, hints, sizes, previous.as_ref(), reuse)
    };
    // If a viewport resize changed the root element's font-size (e.g. `html { font-size: 2vw }`),
    // `rem` units anywhere in skipped subtrees may have changed; fall back to a full pass.
    if skip
        && device_resized
        && let Some(prior) = prior
        && let Some(kept_root) = prior.styles.get(root.id)
        && let Some(new_root) = tree.styles.get(&first)
        && new_root.font_size != kept_root.style.font_size
    {
        return None;
    }
    // The left-out subtrees: verify only their roots kept their styles, and
    // record only those roots in `unchanged` (no O(N) descendant walk).
    let mut unchanged = Unchanged::default();
    if let Some(prior) = prior.filter(|_| !snap.skipped.is_empty()) {
        for &index in &snap.skipped {
            let element = snap.element(index).expect("snapshotted");
            let node = snap.nodes[index as usize].node;
            let kept = prior.styles.get(node)?;
            if !tree
                .styles
                .get(&element)
                .is_some_and(|style| Arc::ptr_eq(style, &kept.style))
            {
                return None;
            }
            unchanged.insert(node);
        }
    }
    let mut uses_counters = prior.is_some_and(|p| !snap.skipped.is_empty() && p.uses_counters);
    let mut viewport_unit_nodes: Arc<aero_style::FxHashSet<NodeId>> =
        Arc::new(aero_style::FxHashSet::default());
    let need_table = keep || (prior.is_some() && !snap.skipped.is_empty());
    let table = need_table.then(|| {
        // By snapshot index first, so parents are found without hashing.
        let mut styles: Vec<Option<&Arc<aero_style::ComputedStyle>>> = vec![None; snap.nodes.len()];
        for (e, style) in &tree.styles {
            if !uses_counters && style_uses_counters(style) {
                uses_counters = true;
            }
            styles[e.index as usize] = Some(style);
        }
        let mut pseudos: Vec<aero_style::Pseudos> = vec![Default::default(); snap.nodes.len()];
        for ((e, p), style) in &tree.pseudo_styles {
            if !uses_counters && pseudo_uses_counters(style) {
                uses_counters = true;
            }
            let slot = match p {
                aero_style::PseudoElement::Before => 0,
                aero_style::PseudoElement::After => 1,
                aero_style::PseudoElement::Placeholder => 2,
                _ => continue,
            };
            pseudos[e.index as usize][slot] = Some(style.clone());
        }
        if let Some(prior) = prior.filter(|_| !snap.skipped.is_empty()) {
            let mut updates = Vec::with_capacity(snap.nodes.len());
            let mut vp_add = Vec::new();
            let mut vp_remove = Vec::new();
            for (i, node) in snap.nodes.iter().enumerate() {
                let Some(style) = styles[i] else { continue };
                let node_pseudos = std::mem::take(&mut pseudos[i]);
                let uses_vp = style.uses_viewport_units
                    || node_pseudos.iter().flatten().any(|p| p.uses_viewport_units);
                let was_vp = prior.viewport_unit_nodes.contains(&node.node);
                if uses_vp && !was_vp {
                    vp_add.push(node.node);
                } else if !uses_vp && was_vp {
                    vp_remove.push(node.node);
                }
                let parent = styles
                    .get(node.flat_parent as usize)
                    .copied()
                    .flatten()
                    .cloned();
                updates.push(PriorStyle {
                    node: node.node,
                    style: style.clone(),
                    pseudos: node_pseudos,
                    parent,
                    state: node.state,
                });
            }
            let mut removals = Vec::new();
            let mut force_compact = false;
            match root.doc.detached_since(prior.version) {
                Some(roots) => {
                    let mut stack: Vec<NodeId> = Vec::new();
                    for detached_root in roots {
                        if root.doc.get(detached_root).is_some()
                            && !root.doc.in_document(detached_root)
                        {
                            stack.push(detached_root);
                        }
                    }
                    while let Some(id) = stack.pop() {
                        if DomElement::new(root.doc, id).is_some() {
                            removals.push(id);
                            if prior.viewport_unit_nodes.contains(&id) {
                                vp_remove.push(id);
                            }
                        }
                        if let Some(shadow) = root.doc.shadow_root(id) {
                            let mut c = root.doc.node(shadow).first_child;
                            while let Some(child) = c {
                                stack.push(child);
                                c = root.doc.node(child).next_sibling;
                            }
                        }
                        let mut c = root.doc.node(id).first_child;
                        while let Some(child) = c {
                            stack.push(child);
                            c = root.doc.node(child).next_sibling;
                        }
                    }
                }
                None => force_compact = true,
            }
            let need_vp_prune = force_compact
                && prior
                    .viewport_unit_nodes
                    .iter()
                    .any(|&id| !root.doc.in_document(id));
            viewport_unit_nodes = if vp_add.is_empty() && vp_remove.is_empty() && !need_vp_prune {
                Arc::clone(&prior.viewport_unit_nodes)
            } else {
                let mut set = (*prior.viewport_unit_nodes).clone();
                if need_vp_prune {
                    set.retain(|&id| root.doc.in_document(id));
                }
                for id in vp_remove {
                    set.remove(&id);
                }
                for id in vp_add {
                    set.insert(id);
                }
                Arc::new(set)
            };
            prior
                .styles
                .with_updates(root.doc, updates, &removals, force_compact)
        } else {
            let len = snap
                .nodes
                .iter()
                .map(|n| n.node.arena_index() + 1)
                .max()
                .unwrap_or(0);
            let mut base: Vec<Option<PriorStyle>> = Vec::with_capacity(len);
            base.resize_with(len, || None);
            let mut vp_set = aero_style::FxHashSet::default();
            for (i, node) in snap.nodes.iter().enumerate() {
                let Some(style) = styles[i] else { continue };
                let node_pseudos = std::mem::take(&mut pseudos[i]);
                if style.uses_viewport_units
                    || node_pseudos.iter().flatten().any(|p| p.uses_viewport_units)
                {
                    vp_set.insert(node.node);
                }
                let parent = styles
                    .get(node.flat_parent as usize)
                    .copied()
                    .flatten()
                    .cloned();
                base[node.node.arena_index()] = Some(PriorStyle {
                    node: node.node,
                    style: style.clone(),
                    pseudos: node_pseudos,
                    parent,
                    state: node.state,
                });
            }
            viewport_unit_nodes = Arc::new(vp_set);
            StyleTable::from_base(base)
        }
    });
    if !need_table && !uses_counters {
        uses_counters = tree.styles.values().any(|s| style_uses_counters(s))
            || tree.pseudo_styles.values().any(|s| pseudo_uses_counters(s));
    }
    let out = snap.dom_tree(root.doc, tree);
    Some((
        out,
        table,
        uses_counters,
        has_updates,
        unchanged,
        viewport_unit_nodes,
    ))
}

/// A set of skipped unchanged subtree root elements by arena index.
#[derive(Default)]
pub struct Unchanged(Vec<u64>);

impl Unchanged {
    fn insert(&mut self, id: NodeId) {
        let index = id.arena_index();
        if self.0.len() <= index / 64 {
            self.0.resize(index / 64 + 1, 0);
        }
        self.0[index / 64] |= 1 << (index % 64);
    }
    #[inline]
    pub fn contains_root(&self, id: NodeId) -> bool {
        let index = id.arena_index();
        self.0
            .get(index / 64)
            .is_some_and(|word| word & (1 << (index % 64)) != 0)
    }
    /// True if `id` or any of its shadow-including ancestors is a skipped
    /// unchanged subtree root.
    #[inline]
    pub fn contains_in(&self, doc: &Document, id: NodeId) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let mut cur = Some(id);
        while let Some(n) = cur {
            if self.contains_root(n) {
                return true;
            }
            cur = doc.shadow_including_parent(n);
        }
        false
    }
}

/// The result of styling a document: computed styles plus stylesheet diagnostics.
pub struct StyledDocument<'a> {
    pub tree: StyleTree<DomElement<'a>>,
    /// Complete O(1) style table when kept or when subtrees were skipped.
    /// When `Some`, `tree` contains only the newly-snapshotted elements.
    pub(crate) table: Option<StyleTable>,
    /// True if any element or pseudo-element in this styled document uses CSS counters.
    pub(crate) uses_counters: bool,
    /// Roots of subtrees whose whole subtree is unchanged since the prior cascade.
    pub unchanged: Unchanged,
    /// This cascade's render generation (`Document::begin_render`), and that
    /// of the prior cascade `unchanged` is relative to (None without one).
    pub generation: u32,
    pub prior_generation: Option<u32>,
    pub sheet_diagnostics: Arc<Vec<String>>,
    /// `@font-face` rules from all author sheets, with absolute source URLs.
    pub font_faces: Arc<Vec<aero_style::stylesheet::FontFaceRule>>,
    /// Kept for restyling once query containers have been measured.
    stylist: std::cell::RefCell<Stylist>,
    /// Some author rule depends on a `@container` query.
    pub has_container_rules: bool,
    /// The query container sizes the styles were computed with.
    pub container_sizes: Arc<ContainerSizes>,
    scopes: ShadowScopes,
}

impl<'a> StyledDocument<'a> {
    #[inline]
    pub fn has_table(&self) -> bool {
        self.table.is_some()
    }

    #[inline]
    pub fn is_unchanged(&self, doc: &Document, id: NodeId) -> bool {
        self.unchanged.contains_in(doc, id)
    }

    #[inline]
    pub fn style_for(&self, e: DomElement<'a>) -> Option<&Arc<aero_style::ComputedStyle>> {
        if let Some(table) = &self.table {
            return table.style_of(e.id);
        }
        self.tree.styles.get(&e)
    }

    #[inline]
    pub fn pseudo_for(
        &self,
        e: DomElement<'a>,
        pseudo: aero_style::PseudoElement,
    ) -> Option<&Arc<aero_style::ComputedStyle>> {
        if let Some(table) = &self.table
            && matches!(
                pseudo,
                aero_style::PseudoElement::Before
                    | aero_style::PseudoElement::After
                    | aero_style::PseudoElement::Placeholder
            )
        {
            return table.pseudo_of(e.id, pseudo);
        }
        self.tree.pseudo_styles.get(&(e, pseudo))
    }

    /// Visits every live `(NodeId, Option<PseudoElement>, &Arc<ComputedStyle>)` in the document.
    pub fn for_each_owner_style(
        &self,
        doc: &Document,
        mut f: impl FnMut(NodeId, Option<aero_style::PseudoElement>, &Arc<aero_style::ComputedStyle>),
    ) {
        if let Some(table) = &self.table {
            table.for_each_live(doc, |id, ps| {
                f(id, None, &ps.style);
                for (pseudo, style) in [
                    aero_style::PseudoElement::Before,
                    aero_style::PseudoElement::After,
                    aero_style::PseudoElement::Placeholder,
                ]
                .into_iter()
                .zip(&ps.pseudos)
                {
                    if let Some(style) = style {
                        f(id, Some(pseudo), style);
                    }
                }
            });
            for ((e, p), style) in &self.tree.pseudo_styles {
                if matches!(p, aero_style::PseudoElement::Marker) && doc.in_document(e.id) {
                    f(e.id, Some(*p), style);
                }
            }
        } else {
            for (e, style) in &self.tree.styles {
                f(e.id, None, style);
            }
            for ((e, p), style) in &self.tree.pseudo_styles {
                f(e.id, Some(*p), style);
            }
        }
    }

    /// Visits every live computed style (element + pseudo) in the document.
    pub fn for_each_style(
        &self,
        doc: &Document,
        mut f: impl FnMut(&Arc<aero_style::ComputedStyle>),
    ) {
        if let Some(table) = &self.table {
            table.for_each_live(doc, |_, ps| {
                f(&ps.style);
                for pseudo in ps.pseudos.iter().flatten() {
                    f(pseudo);
                }
            });
            for ((_, p), style) in &self.tree.pseudo_styles {
                if matches!(p, aero_style::PseudoElement::Marker) {
                    f(style);
                }
            }
        } else {
            for style in self
                .tree
                .styles
                .values()
                .chain(self.tree.pseudo_styles.values())
            {
                f(style);
            }
        }
    }
    /// Styles `doc` again with the content-box sizes of query containers measured by
    /// a layout, so `@container` rules can apply; `None` when no container condition
    /// holds for any of them (nothing would change).
    pub fn restyle_with_container_sizes(
        &self,
        doc: &'a Document,
        sizes: &std::collections::HashMap<NodeId, (f32, f32)>,
    ) -> Option<StyledDocument<'a>> {
        let root = document_element(doc)?;
        let mut stylist = self.stylist.borrow_mut();
        // Skip restyling if no resized container changes the truth value of
        // any `@container` condition between its old and new size.
        let any_changed_applies = sizes.iter().any(|(id, &size)| {
            let old = self.container_sizes.get(id).copied();
            if old.is_some_and(|o| same_size(o, size)) {
                return false;
            }
            DomElement::new(doc, *id)
                .and_then(|e| self.style_for(e))
                .is_some_and(|s| {
                    stylist.container_conditions_differ(&s.container_name, old, Some(size))
                })
        });
        if !any_changed_applies {
            return None;
        }
        let tree = style_snapshot(
            &mut stylist,
            root,
            &self.scopes,
            |id| sizes.get(&id).copied(),
            if self.table.is_none() {
                Some(&self.tree)
            } else {
                None
            },
        );
        let uses_counters = tree.styles.values().any(|s| style_uses_counters(s))
            || tree.pseudo_styles.values().any(|s| pseudo_uses_counters(s));
        Some(StyledDocument {
            tree,
            table: None,
            uses_counters,
            unchanged: Unchanged::default(),
            generation: self.generation,
            prior_generation: None,
            sheet_diagnostics: self.sheet_diagnostics.clone(),
            font_faces: self.font_faces.clone(),
            stylist: std::cell::RefCell::new(Stylist::empty(*stylist.device())),
            has_container_rules: false,
            container_sizes: Arc::new(sizes.clone()),
            scopes: self.scopes.clone(),
        })
    }
}

/// Computes styles for every element using the UA sheet and `<style>` elements.
pub fn style_document<'a>(doc: &'a Document, device: Device) -> Option<StyledDocument<'a>> {
    style_document_with(doc, device, &mut Subresources::none())
}

/// Computes styles using `<style>`, `<link rel=stylesheet>` and `@import` sheets
/// available in `resources`; unavailable ones are recorded there as missing.
pub fn style_document_with<'a>(
    doc: &'a Document,
    device: Device,
    resources: &mut Subresources<'_>,
) -> Option<StyledDocument<'a>> {
    style_document_kept(doc, device, resources, None, false).map(|(styled, _)| styled)
}

/// Whether `prior`'s styles may be reused with these sheets and shadow scopes:
/// the document scope has the same sheets, and every shadow root kept from
/// `prior` has the same sheets as then (scope numbers may differ). Roots new
/// since `prior` may have any: their hosts are stamped (attachment, adopted
/// sheets, insertion), so their flat subtrees restyle.
/// The sheets of one scope, in order, by identity.
fn scope_sheets<'s>(
    sheets: &'s [(Origin, Arc<aero_style::Stylesheet>)],
    ids: &'s [u32],
    scope: u32,
) -> impl Iterator<Item = (Origin, *const aero_style::Stylesheet)> + 's {
    sheets
        .iter()
        .zip(ids)
        .filter(move |(_, id)| **id == scope)
        .map(|((origin, sheet), _)| (*origin, Arc::as_ptr(sheet)))
}

/// Returns `Some((dirty_shadow_scopes, added_doc_filter))` if `prior` can be
/// reused (document sheets either match or only had keyed stylesheets added,
/// and any shadow root whose sheets changed has a stamped host so it and its
/// subtree will be re-cascaded), or `None` if a full cascade is required.
fn compatible_dirty_scopes(
    doc: &Document,
    prior: &StylePrior,
    sheets: &[(Origin, Arc<aero_style::Stylesheet>)],
    sheet_scopes: &[u32],
    scopes: &ShadowScopes,
    device: &Device,
    quirks: bool,
) -> Option<(aero_style::FxHashSet<u32>, Option<aero_style::SheetFilter>)> {
    if sheet_scopes.len() != sheets.len() || prior.sheet_scopes.len() != prior.sheets.len() {
        return None;
    }
    let same = |old: u32, new: u32| {
        scope_sheets(&prior.sheets, &prior.sheet_scopes, old).eq(scope_sheets(
            sheets,
            sheet_scopes,
            new,
        ))
    };
    let added_filter = if same(aero_style::DOCUMENT_SCOPE, aero_style::DOCUMENT_SCOPE) {
        None
    } else {
        if quirks {
            return None;
        }
        // Check whether the prior document sheets are an ordered subsequence of
        // the new document sheets (i.e. only new stylesheets were added).
        let old_doc: Vec<(Origin, *const aero_style::Stylesheet)> = scope_sheets(
            &prior.sheets,
            &prior.sheet_scopes,
            aero_style::DOCUMENT_SCOPE,
        )
        .collect();
        let mut old_idx = 0usize;
        let mut added: Vec<Arc<aero_style::Stylesheet>> = Vec::new();
        for ((origin, sheet), &scope) in sheets.iter().zip(sheet_scopes) {
            if scope != aero_style::DOCUMENT_SCOPE {
                continue;
            }
            if old_idx < old_doc.len() && old_doc[old_idx] == (*origin, Arc::as_ptr(sheet)) {
                old_idx += 1;
            } else {
                added.push(Arc::clone(sheet));
            }
        }
        if old_idx != old_doc.len() {
            return None;
        }
        Some(aero_style::SheetFilter::from_sheets(&added, device)?)
    };
    let mut dirty = aero_style::FxHashSet::default();
    for (root, scope) in scopes {
        match prior.shadow_scopes.get(root) {
            Some(old) if same(*old, *scope) => {}
            Some(_) | None => {
                if !doc.shadow_data(*root).is_some_and(|data| {
                    doc.touched(data.host) > prior.version
                        || doc.subtree_generation(data.host) > prior.generation
                }) {
                    return None;
                }
                dirty.insert(*scope);
            }
        }
    }
    Some((dirty, added_filter))
}

/// `style_document_with` that reuses the element styles of `prior` (an earlier
/// cascade of `doc`) that still hold, and returns this cascade's styles to keep
/// if `keep`.
pub(crate) fn style_document_kept<'a>(
    doc: &'a Document,
    device: Device,
    resources: &mut Subresources<'_>,
    prior: Option<&StylePrior>,
    keep: bool,
) -> Option<(StyledDocument<'a>, Option<StylePrior>)> {
    let root = document_element(doc)?;
    let generation = doc.begin_render();
    let quirks = doc.quirks == html5ever::interface::QuirksMode::Quirks;
    let sheet_epoch = doc.sheet_epoch();
    let flat_epoch = doc.flat_epoch();
    let reused_stylist = prior.filter(|prior| {
        prior.quirks == quirks
            && prior.sheet_epoch == sheet_epoch
            && prior.flat_epoch == flat_epoch
            && !prior.had_missing_sheets
            && (prior.device == device
                || (!prior.has_import_media
                    && prior.sheet_media.iter().all(|m| {
                        aero_style::media_matches(m, &prior.device)
                            == aero_style::media_matches(m, &device)
                    })))
    });
    let (
        mut stylist,
        sheet_diagnostics,
        scopes,
        base_href,
        had_missing_sheets,
        sheet_media,
        has_import_media,
        media_flipped,
    ) = if let Some(prior) = reused_stylist {
        if let Some(href) = &prior.base_href {
            resources.set_base(href);
        }
        let mut stylist = prior.stylist.clone();
        let media_flipped = if prior.device != device {
            stylist.set_device(device)
        } else {
            false
        };
        (
            stylist,
            prior.sheet_diagnostics.clone(),
            prior.shadow_scopes.clone(),
            prior.base_href.clone(),
            false,
            prior.sheet_media.clone(),
            prior.has_import_media,
            media_flipped,
        )
    } else {
        let base_href = find_base_href(doc);
        if let Some(href) = &base_href {
            resources.set_base(href);
        }
        let missing_before = resources.missing_len();
        let (stylist, sheet_diagnostics, scopes, sheet_media, has_import_media) =
            author_stylist(doc, device, resources);
        let had_missing_sheets = resources.missing_len() > missing_before;
        (
            stylist,
            Arc::new(sheet_diagnostics),
            scopes,
            base_href,
            had_missing_sheets,
            Arc::new(sheet_media),
            has_import_media,
            true,
        )
    };
    let sheets: Vec<(Origin, Arc<aero_style::Stylesheet>)> =
        stylist.stylesheets().cloned().collect();
    // `:has()` anchors are followed (`mark_has_changes`), except in
    // `::slotted()` and `:host()`: there a change may restyle anything.
    let can_reuse = !stylist.uses_has() || stylist.has_anchors().is_some();
    let keep = keep && can_reuse;
    let sheet_scopes = stylist.sheet_scopes().to_vec();
    let compatible_sheets = reused_stylist.is_some();
    let compatible = if compatible_sheets {
        Some((aero_style::FxHashSet::default(), None))
    } else {
        prior.and_then(|prior| {
            compatible_dirty_scopes(doc, prior, &sheets, &sheet_scopes, &scopes, &device, quirks)
        })
    };
    if std::env::var_os("AERO_DEBUG_PRIOR").is_some()
        && let Some(prior) = prior
    {
        eprintln!(
            "prior: can_reuse {can_reuse} keep {keep} device {} quirks {} interaction {} epoch {} sheets {}",
            prior.device == device,
            prior.quirks == quirks,
            prior.interaction == doc.interaction,
            doc.flat_epoch() <= prior.version,
            compatible.is_some()
        );
    }
    let prior = prior.filter(|prior| {
        let viewport_only_resize = prior.device.device_pixel_ratio == device.device_pixel_ratio
            && prior.device.print == device.print
            && prior.device.prefers_dark == device.prefers_dark
            && prior.device.prefers_reduced_motion == device.prefers_reduced_motion
            && !media_flipped;
        can_reuse
            && (prior.device == device || viewport_only_resize)
            && prior.quirks == quirks
            && doc.flat_epoch() <= prior.version
            && compatible.is_some()
    });
    let device_resized = prior.is_some_and(|p| p.device != device);
    let empty_dirty = aero_style::FxHashSet::default();
    let (dirty_scopes, added_filter) = match &compatible {
        Some((dirty, filter)) => (dirty, filter.as_ref()),
        None => (&empty_dirty, None),
    };
    // Query containers keep the sizes the last layout measured; the layout
    // after this cascade restyles if they turn out different.
    let container_sizes: Arc<ContainerSizes> = prior
        .and_then(|prior| prior.measured.clone())
        .unwrap_or_default();
    let prior_generation = prior.map(|prior| prior.generation);
    let prior_cooldown = prior
        .filter(|prior| prior.interaction == doc.interaction)
        .map_or(0, |prior| prior.skip_has_cooldown);
    let resized_containers = prior
        .map(|prior| {
            changed_containers(
                &prior.container_sizes,
                &container_sizes,
                prior,
                &mut stylist,
            )
        })
        .unwrap_or_default();
    let ((tree, table, uses_counters, has_updates, unchanged, viewport_unit_nodes), next_cooldown) =
        if let Some(prior) = prior
            && reused_stylist.is_some()
            && !media_flipped
            && doc.version() == prior.version
            && prior.interaction == doc.interaction
            && resized_containers.is_empty()
            && (!device_resized || prior.viewport_unit_nodes.is_empty())
            && std::env::var_os("AERO_NO_STYLE_SKIP").is_none()
        {
            // O(1) reuse: unchanged DOM, interaction, sheets, media and containers,
            // and either no viewport resize or no element uses viewport units.
            let mut unchanged = Unchanged::default();
            unchanged.insert(root.id);
            let empty_tree = StyleTree {
                styles: Default::default(),
                pseudo_styles: Default::default(),
                diagnostics: Vec::new(),
            };
            (
                (
                    empty_tree,
                    Some(prior.styles.clone()),
                    prior.uses_counters,
                    Vec::new(),
                    unchanged,
                    Arc::clone(&prior.viewport_unit_nodes),
                ),
                prior_cooldown,
            )
        } else {
            style_snapshot_reusing(
                &mut stylist,
                root,
                &scopes,
                |id| container_sizes.get(&id).copied(),
                None,
                prior,
                &resized_containers,
                dirty_scopes,
                added_filter,
                device_resized,
                keep,
                prior_cooldown,
            )
        };
    let (font_faces, has_container_rules) = if let Some(prior) = reused_stylist {
        (Arc::clone(&prior.font_faces), prior.has_container_rules)
    } else {
        let faces = Arc::new(
            stylist
                .stylesheets()
                .filter(|(origin, _)| *origin == Origin::Author)
                .flat_map(|(_, sheet)| sheet.font_faces.iter().cloned())
                .collect(),
        );
        let containers = stylist
            .stylesheets()
            .any(|(_, sheet)| sheet.has_container_rules());
        (faces, containers)
    };
    let has_cache = if keep {
        match (prior, has_updates.is_empty()) {
            (Some(p), true) => Arc::clone(&p.has_cache),
            (Some(p), false) => {
                let mut map = (*p.has_cache).clone();
                map.extend(has_updates);
                Arc::new(map)
            }
            (None, _) => Arc::new(Default::default()),
        }
    } else {
        Arc::new(Default::default())
    };
    let kept = if keep {
        table.clone().map(|styles| StylePrior {
            version: doc.version(),
            generation,
            device,
            quirks,
            stylist: stylist.clone(),
            sheet_epoch,
            flat_epoch,
            base_href,
            sheet_diagnostics: sheet_diagnostics.clone(),
            had_missing_sheets,
            sheet_media,
            has_import_media,
            sheets,
            sheet_scopes,
            shadow_scopes: scopes.clone(),
            interaction: doc.interaction,
            styles,
            uses_counters,
            viewport_unit_nodes,
            font_faces: Arc::clone(&font_faces),
            has_container_rules,
            has_cache,
            container_sizes: container_sizes.clone(),
            measured: None,
            skip_has_cooldown: next_cooldown,
        })
    } else {
        None
    };
    Some((
        StyledDocument {
            tree,
            table,
            uses_counters,
            unchanged,
            generation,
            prior_generation,
            sheet_diagnostics,
            font_faces,
            stylist: std::cell::RefCell::new(stylist),
            has_container_rules,
            container_sizes,
            scopes,
        },
        kept,
    ))
}

/// Discover only stylesheet links/imports, without cascading the document tree.
#[cfg(feature = "script")]
pub(crate) fn discover_stylesheet_resources(
    doc: &Document,
    device: Device,
    resources: &mut Subresources<'_>,
) {
    if let Some(href) = find_base_href(doc) {
        resources.set_base(&href);
    }
    let _ = author_stylist(doc, device, resources);
}

fn author_stylist(
    doc: &Document,
    device: Device,
    resources: &mut Subresources<'_>,
) -> (Stylist, Vec<String>, ShadowScopes, Vec<String>, bool) {
    let mut stylist = Stylist::new(device);
    stylist.quirks_mode = doc.quirks == html5ever::interface::QuirksMode::Quirks;
    if stylist.quirks_mode {
        stylist.add_stylesheet(Origin::UserAgent, aero_style::ua_quirks_stylesheet());
    }
    let mut sheet_diagnostics = Vec::new();
    let collected = collect_stylesheets(doc);
    let sheet_media: Vec<String> = collected
        .iter()
        .filter_map(|(_, media)| media.clone())
        .collect();
    let loaded: Vec<LoadedSheet> = collected
        .into_iter()
        .enumerate()
        .filter(|(_, (_, media))| {
            media
                .as_deref()
                .is_none_or(|m| aero_style::media_matches(m, &device))
        })
        .filter_map(|(i, (source, _))| load_source(source, i, resources, &mut sheet_diagnostics))
        .collect();
    parse_sheets_ahead(&loaded, resources);
    let mut has_import_media = false;
    for sheet in loaded {
        if sheet.0.contains("@import") {
            has_import_media = true;
        }
        add_loaded(&mut stylist, sheet, resources, &mut sheet_diagnostics);
    }
    // Constructed sheets in `document.adoptedStyleSheets` follow the
    // document's own sheets.
    #[cfg(feature = "script")]
    for (i, css) in doc.adopted_sheets(doc.root).iter().enumerate() {
        if css.contains("@import") {
            has_import_media = true;
        }
        add_sheet(
            &mut stylist,
            css,
            resources.base().cloned().as_ref(),
            &format!("adopted#{i}"),
            resources,
            &mut sheet_diagnostics,
            0,
        );
    }
    let scopes = shadow_scopes(doc, &mut stylist, resources, &mut sheet_diagnostics);
    (
        stylist,
        sheet_diagnostics,
        scopes,
        sheet_media,
        has_import_media,
    )
}

/// Connected shadow roots in a deterministic shadow-including tree order.
fn connected_shadow_roots(doc: &Document) -> Vec<NodeId> {
    let mut roots = Vec::new();
    if !doc.has_shadow_trees() {
        return roots;
    }
    let mut pending = vec![doc.root];
    while let Some(id) = pending.pop() {
        let mut child = doc.node(id).last_child;
        while let Some(c) = child {
            pending.push(c);
            child = doc.node(c).previous_sibling;
        }
        if let Some(root) = doc.shadow_root(id) {
            roots.push(root);
            pending.push(root);
        }
    }
    roots
}

/// Adds the sheets of every connected shadow root (its `<style>` and `<link>`
/// elements, then its adopted sheets) as scoped author sheets, one scope per
/// distinct list of sheets.
fn shadow_scopes(
    doc: &Document,
    stylist: &mut Stylist,
    resources: &mut Subresources<'_>,
    sheet_diagnostics: &mut Vec<String>,
) -> ShadowScopes {
    let mut scopes = ShadowScopes::default();
    let mut known: Vec<(Vec<*const Stylesheet>, u32)> = Vec::new();
    let device = *stylist.device();
    // Parsed adopted sheets by the address of their text (alive while `doc` is
    // borrowed).
    #[cfg(feature = "script")]
    let mut adopted: aero_style::FxHashMap<*const u8, (Vec<Arc<Stylesheet>>, Vec<String>)> =
        Default::default();
    for root in connected_shadow_roots(doc) {
        let mut sheets = Vec::new();
        let mut diagnostics = Vec::new();
        for (i, (_, source, media)) in stylesheet_owners_in(doc, root).into_iter().enumerate() {
            if media
                .as_deref()
                .is_some_and(|m| !aero_style::media_matches(m, &device))
            {
                continue;
            }
            if let Some((css, url, label)) = load_source(source, i, resources, &mut diagnostics) {
                collect_sheet(
                    &device,
                    &css,
                    url.as_ref(),
                    &label,
                    resources,
                    &mut diagnostics,
                    0,
                    &mut sheets,
                );
            }
        }
        #[cfg(feature = "script")]
        for (i, css) in doc.adopted_sheets(root).iter().enumerate() {
            // Roots usually adopt the same constructed sheets: parse (and hash) each
            // text once per pass.
            let (parsed, parse_diagnostics) = adopted
                .entry(Arc::as_ptr(css).cast::<u8>())
                .or_insert_with(|| {
                    let mut parsed = Vec::new();
                    let mut parse_diagnostics = Vec::new();
                    collect_sheet(
                        &device,
                        css,
                        resources.base().cloned().as_ref(),
                        &format!("shadow-adopted#{i}"),
                        resources,
                        &mut parse_diagnostics,
                        0,
                        &mut parsed,
                    );
                    (parsed, parse_diagnostics)
                });
            sheets.extend(parsed.iter().cloned());
            diagnostics.extend(parse_diagnostics.iter().cloned());
        }
        let key: Vec<*const Stylesheet> = sheets.iter().map(Arc::as_ptr).collect();
        let scope = match known.iter().find(|(k, _)| *k == key) {
            Some(&(_, scope)) => scope,
            None => {
                let scope = known.len() as u32 + 1;
                for sheet in sheets {
                    stylist.add_scoped_stylesheet(Origin::Author, sheet, scope);
                }
                sheet_diagnostics.extend(diagnostics);
                known.push((key, scope));
                scope
            }
        };
        scopes.insert(root, scope);
    }
    scopes
}

/// A top-level sheet's text, URL and diagnostic label.
type LoadedSheet = (String, Option<url::Url>, String);

#[cfg(feature = "script")]
fn add_source(
    stylist: &mut Stylist,
    source: SheetSource,
    i: usize,
    resources: &mut Subresources<'_>,
    sheet_diagnostics: &mut Vec<String>,
) {
    if let Some(sheet) = load_source(source, i, resources, sheet_diagnostics) {
        add_loaded(stylist, sheet, resources, sheet_diagnostics);
    }
}

fn load_source(
    source: SheetSource,
    i: usize,
    resources: &mut Subresources<'_>,
    sheet_diagnostics: &mut Vec<String>,
) -> Option<LoadedSheet> {
    Some(match source {
        SheetSource::Inline(text) => (text, resources.base().cloned(), format!("style#{i}")),
        SheetSource::Link(href) => {
            let Some(url) = resources.resolve(&href, None) else {
                sheet_diagnostics.push(format!("link#{i}: invalid URL {href:?}"));
                return None;
            };
            let bytes = resources.get(&url)?;
            (
                decode_stylesheet(&bytes),
                Some(url.clone()),
                url.to_string(),
            )
        }
    })
}

/// A stylesheet's text: decoded by its byte order mark (which is not
/// part of the text; a UTF-8 one before the first rule made its selector
/// invalid), else as UTF-8 (CSS Syntax §3.2).
pub fn decode_stylesheet(bytes: &[u8]) -> String {
    let (text, _, _) = encoding_rs::Encoding::for_bom(bytes)
        .map_or(encoding_rs::UTF_8, |(encoding, _)| encoding)
        .decode(bytes);
    text.into_owned()
}

fn add_loaded(
    stylist: &mut Stylist,
    (css, sheet_url, label): LoadedSheet,
    resources: &mut Subresources<'_>,
    sheet_diagnostics: &mut Vec<String>,
) {
    add_sheet(
        stylist,
        &css,
        sheet_url.as_ref(),
        &label,
        resources,
        sheet_diagnostics,
        0,
    );
}

/// Missing stylesheet URLs grouped by current document-tree owner. The same
/// CSS parser/import rules as author cascading provide dependency discovery.
#[cfg(feature = "script")]
pub(crate) fn stylesheet_dependencies(
    doc: &Document,
    device: Device,
    resources: &mut Subresources<'_>,
) -> Vec<(NodeId, Vec<String>)> {
    if let Some(href) = find_base_href(doc) {
        resources.set_base(&href);
    }
    let mut stylist = Stylist::new(device);
    let mut diagnostics = Vec::new();
    // Sheets of shadow trees (`<style>` / `<link>` in a shadow root) load too.
    let shadow_owners = connected_shadow_roots(doc)
        .into_iter()
        .flat_map(|root| stylesheet_owners_in(doc, root));
    stylesheet_owners(doc)
        .into_iter()
        .chain(shadow_owners)
        .enumerate()
        .filter_map(|(i, (node, source, media))| {
            if media
                .as_deref()
                .is_some_and(|m| !aero_style::media_matches(m, &device))
            {
                return None;
            }
            add_source(&mut stylist, source, i, resources, &mut diagnostics);
            Some((node, resources.take_missing()))
        })
        .collect()
}

/// Adds a sheet after the sheets it `@import`s (CSS Cascade §6.4: imports come first).
fn add_sheet(
    stylist: &mut Stylist,
    css: &str,
    url: Option<&url::Url>,
    label: &str,
    resources: &mut Subresources<'_>,
    diagnostics: &mut Vec<String>,
    depth: usize,
) {
    let mut sheets = Vec::new();
    let device = *stylist.device();
    collect_sheet(
        &device,
        css,
        url,
        label,
        resources,
        diagnostics,
        depth,
        &mut sheets,
    );
    for sheet in sheets {
        stylist.add_stylesheet(Origin::Author, sheet);
    }
}

/// Parses a sheet into `out` after the sheets it `@import`s.
#[allow(clippy::too_many_arguments)]
fn collect_sheet(
    device: &Device,
    css: &str,
    url: Option<&url::Url>,
    label: &str,
    resources: &mut Subresources<'_>,
    diagnostics: &mut Vec<String>,
    depth: usize,
    out: &mut Vec<Arc<Stylesheet>>,
) {
    let sheet = parse_sheet_cached(css, url, resources);
    for d in &sheet.diagnostics {
        diagnostics.push(format!("{label}:{}:{}: {}", d.line, d.column, d.message));
    }
    for import in &sheet.imports {
        if !import.media.matches(device) {
            continue;
        }
        let import = &import.url;
        if depth >= 4 {
            diagnostics.push(format!("{label}: @import nesting too deep: {import}"));
            continue;
        }
        let Some(import_url) = resources.resolve(import, url) else {
            continue;
        };
        if let Some(bytes) = resources.get(&import_url) {
            let text = decode_stylesheet(&bytes);
            collect_sheet(
                device,
                &text,
                Some(&import_url),
                import_url.as_str(),
                resources,
                diagnostics,
                depth + 1,
                out,
            );
        }
    }
    out.push(sheet);
}

type SheetKey = (u64, usize, Option<String>);
/// Entries keep the text: a hit is confirmed by comparing it, so a crafted hash
/// collision cannot substitute another sheet.
type SheetEntry = (Box<str>, Arc<Stylesheet>);

thread_local! {
    /// Parsed author sheets; see [`parse_sheet_cached`].
    static SHEET_CACHE: std::cell::RefCell<aero_style::FxHashMap<SheetKey, SheetEntry>> =
        Default::default();
}

fn sheet_key(css: &str, url: Option<&url::Url>, resources: &Subresources<'_>) -> SheetKey {
    use std::hash::BuildHasher;
    let base = resources.resolve("", url).map(|u| u.to_string());
    (aero_style::FxBuildHasher.hash_one(css), css.len(), base)
}

fn cached_sheet(key: &SheetKey, css: &str) -> Option<Arc<Stylesheet>> {
    SHEET_CACHE.with(|c| {
        c.borrow()
            .get(key)
            .filter(|(text, _)| **text == *css)
            .map(|(_, sheet)| sheet.clone())
    })
}

fn cache_sheet(key: SheetKey, css: &str, sheet: Arc<Stylesheet>) {
    const MAX_ENTRIES: usize = 2048;
    SHEET_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() >= MAX_ENTRIES {
            cache.clear();
        }
        cache.insert(key, (css.into(), sheet));
    });
}

/// Parses a sheet and absolutizes its URLs (the part that needs no `Subresources`).
fn parse_sheet(css: &str, url: Option<&url::Url>) -> Stylesheet {
    let mut sheet = Stylesheet::parse(css);
    if let Some(base) = url {
        absolutize_urls(&mut sheet.rules, base);
    }
    sheet
}

/// Resolves `@font-face` sources and caches the finished sheet.
fn finish_sheet(
    key: SheetKey,
    css: &str,
    mut sheet: Stylesheet,
    url: Option<&url::Url>,
    resources: &Subresources<'_>,
) -> Arc<Stylesheet> {
    for face in &mut sheet.font_faces {
        for (source, _) in &mut face.sources {
            if let Some(abs) = resources.resolve(source, url) {
                *source = abs.to_string();
            }
        }
    }
    let sheet = Arc::new(sheet);
    cache_sheet(key, css, sheet.clone());
    sheet
}

/// Parses the uncached ones of `sheets` on all cores into the sheet cache, so the
/// cascade-ordered pass that follows finds them there. Large sites ship several
/// sheets of hundreds of kilobytes each.
fn parse_sheets_ahead(sheets: &[LoadedSheet], resources: &Subresources<'_>) {
    let mut misses: Vec<(SheetKey, &LoadedSheet)> = Vec::new();
    for sheet in sheets {
        let key = sheet_key(&sheet.0, sheet.1.as_ref(), resources);
        if cached_sheet(&key, &sheet.0).is_none() && !misses.iter().any(|(k, _)| *k == key) {
            misses.push((key, sheet));
        }
    }
    if misses.len() < 2 {
        return;
    }
    // Largest first, so the longest parse starts immediately.
    misses.sort_by_key(|(_, (css, ..))| std::cmp::Reverse(css.len()));
    let parsed =
        crate::render::parallel_map(&misses, |(_, (css, url, _))| parse_sheet(css, url.as_ref()));
    for ((key, (css, url, _)), sheet) in misses.iter().zip(parsed) {
        finish_sheet(key.clone(), css, sheet, url.as_ref(), resources);
    }
}

/// Parses an author sheet and absolutizes its URLs, reusing the result for the same
/// text and base URL: resource discovery rounds and re-renders in a persistent
/// renderer would otherwise parse every sheet again (about 20% of style time on
/// GitHub). Bounded; cleared when full.
fn parse_sheet_cached(
    css: &str,
    url: Option<&url::Url>,
    resources: &Subresources<'_>,
) -> Arc<Stylesheet> {
    let key = sheet_key(css, url, resources);
    if let Some(sheet) = cached_sheet(&key, css) {
        return sheet;
    }
    finish_sheet(key, css, parse_sheet(css, url), url, resources)
}

/// Resolves `url()` values against the stylesheet's URL (CSS Values §4.5).
fn absolutize_urls(rules: &mut [aero_style::stylesheet::CssRule], base: &url::Url) {
    use aero_style::stylesheet::CssRule;
    for rule in rules {
        match rule {
            CssRule::Style(style) => {
                // Unique: the sheet was just parsed, so nothing is copied.
                for decl in Arc::make_mut(&mut style.declarations) {
                    if let aero_style::DeclValue::Value(value) = &mut decl.value
                        && let aero_style::Value::Images(images) = value.as_mut()
                    {
                        for image in images {
                            if let aero_style::Image::Url(u) = image
                                && let Ok(abs) = base.join(u)
                            {
                                *u = abs.to_string();
                            }
                        }
                    }
                }
            }
            CssRule::Media { rules, .. }
            | CssRule::Supports { rules }
            | CssRule::Container { rules, .. } => absolutize_urls(rules, base),
        }
    }
}

fn find_base_href(doc: &Document) -> Option<String> {
    doc.base_href(doc.root).map(str::to_owned)
}

/// Stable per-element dump of non-initial computed values, in tree order.
pub fn dump_styles(doc: &Document, styled: &StyledDocument<'_>) -> String {
    let mut out = String::new();
    for d in styled.sheet_diagnostics.iter() {
        let _ = writeln!(out, "! {d}");
    }
    // (node, depth, nearest styled ancestor's style)
    let mut pending = vec![(doc.root, 0usize, None)];
    while let Some((id, depth, parent)) = pending.pop() {
        let mut style_for_children = parent;
        if let Some(e) = DomElement::new(doc, id)
            && let Some(style) = styled.tree.get(e)
        {
            let indent = "  ".repeat(depth.min(64));
            let mut tag = e.local_name().to_owned();
            if let Some(id) = e.id() {
                let _ = write!(tag, "#{id}");
            }
            for class in e.attr("class").unwrap_or("").split_ascii_whitespace() {
                let _ = write!(tag, ".{class}");
            }
            let _ = writeln!(out, "{indent}<{tag}>");
            let lines = style.dump_non_initial() + &style.custom_property_changes(parent);
            for line in lines.lines() {
                let _ = writeln!(out, "{indent}  {line}");
            }
            style_for_children = Some(style);
        }
        let mut child = doc.node(id).last_child;
        while let Some(c) = child {
            pending.push((c, depth + 1, style_for_children));
            child = doc.node(c).previous_sibling;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheets_decode_without_their_byte_order_mark() {
        assert_eq!(decode_stylesheet(b"\xEF\xBB\xBF:root{}"), ":root{}");
        assert_eq!(decode_stylesheet(b"\xFF\xFEa\x00{\x00}\x00"), "a{}");
        assert_eq!(decode_stylesheet(b"p{}"), "p{}");
    }
    use crate::parser::parse;
    use aero_style::{Display, Rgba, TextAlign};

    #[cfg(feature = "script")]
    #[test]
    fn stylesheet_dependencies_keep_shared_import_owners_and_skip_disabled_or_non_css_sources() {
        let document=crate::parser::parse(b"<link id=a rel=stylesheet href=root.css><link id=b rel=stylesheet href=root.css><link rel=stylesheet href=disabled.css disabled><link rel=stylesheet href=media.css media='(min-width:99999px)'><style type=text/plain>@import 'wrong.css';</style>").unwrap();
        let inputs = [crate::protocol::Resource {
            url: "file:///fixture/root.css".into(),
            bytes: Some(b"@import 'nested.css';".to_vec()),
        }];
        let mut resources = Subresources::new(Some("file:///fixture/index.html"), &inputs);
        let deps = stylesheet_dependencies(&document, Device::default(), &mut resources);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].0, document.get_element_by_id("a").unwrap());
        assert_eq!(deps[1].0, document.get_element_by_id("b").unwrap());
        for (_, urls) in deps {
            assert_eq!(urls, vec!["file:///fixture/nested.css"]);
        }
    }

    /// Styling through the snapshot, sequentially and in parallel, equals styling the
    /// DOM directly: tree links, attributes, classes, states, hints and `:empty`.
    #[test]
    fn snapshot_styles_match_dom_styles() {
        let mut html = String::from(
            "<!doctype html><style>* { color: black } :hover > b { color: red }
             .A { margin-left: 3px } .a.b { margin-top: 1px } [data-x='2'] + i { color: blue }
             p:empty { width: 9px } li:nth-child(3n+1) b { color: green } :focus-within { padding: 2px }
             :disabled { color: gray } fieldset ~ * :checked { width: 3px }
             [class~=c i] { height: 4px } div > i:last-child { color: navy }</style>
             <body bgcolor=ffeedd><table border=1 width=50><tr><td align=center>t</td></tr></table>
             <fieldset disabled><legend><input id=in-legend></legend><input></fieldset>",
        );
        for i in 0..400 {
            html.push_str(&format!(
                "<div class='a {} C' data-x={}><b id=b{i}>x</b><!-- c --><i>y</i><p>{}</p></div><ul><li><b>z</b></li></ul>",
                ["b", "A", ""][i % 3],
                i % 4,
                if i % 2 == 0 { "" } else { "t" },
            ));
        }
        html.push_str("<input type=checkbox checked><font size=5 color=red>f</font>");
        let mut doc = parse(html.as_bytes()).unwrap();
        doc.interaction.hover = doc.node(doc.get_element_by_id("b7").unwrap()).first_child;
        doc.interaction.focus = doc.get_element_by_id("b9");
        let root = document_element(&doc).unwrap();
        let (mut stylist, _, scopes, _, _) =
            author_stylist(&doc, Device::default(), &mut Subresources::none());
        let expected = stylist.style_tree(root, presentational_hints);
        assert!(expected.styles.len() > PARALLEL_STYLE_MIN_ELEMENTS);
        let parallel = style_snapshot(&mut stylist, root, &scopes, |_| None, None);
        let snap = Snapshot::new(
            root,
            &scopes,
            None,
            false,
            false,
            0,
            &[],
            false,
            &Default::default(),
            false,
        );
        let first = snap.element(0).unwrap();
        let sequential = snap.dom_tree(
            &doc,
            stylist.style_tree(first, |e: SnapElement<'_, '_>| presentational_hints_of(e)),
        );
        for tree in [parallel, sequential] {
            assert_eq!(tree.styles.len(), expected.styles.len());
            assert_eq!(tree.pseudo_styles.len(), expected.pseudo_styles.len());
            for (e, style) in &expected.styles {
                assert!(tree.styles[e] == *style, "{:?}", e.id);
            }
        }
    }

    #[test]
    fn styles_come_from_style_elements_attributes_and_hints() {
        let doc = parse(
            b"<!doctype html><style>p { color: red } .x { color: blue }</style>\
              <body bgcolor=ffeedd><p class=x style='font-size: 20px'>a</p><p align=center>b</p><div hidden>c</div>",
        )
        .unwrap();
        let styled = style_document(&doc, Device::default()).unwrap();
        let mut ps = Vec::new();
        let mut pending = vec![doc.root];
        while let Some(id) = pending.pop() {
            if let Some(e) = DomElement::new(&doc, id)
                && matches!(e.local_name(), "p" | "div" | "body")
            {
                ps.push(e);
            }
            let mut child = doc.node(id).last_child;
            while let Some(c) = child {
                pending.push(c);
                child = doc.node(c).previous_sibling;
            }
        }
        let style = |i: usize| styled.tree.get(ps[i]).unwrap();
        assert_eq!(style(0).background_color, Rgba::new(255, 238, 221, 255));
        assert_eq!(style(1).color, Rgba::new(0, 0, 255, 255));
        assert_eq!(style(1).font_size, 20.0);
        assert_eq!(style(2).color, Rgba::new(255, 0, 0, 255));
        assert_eq!(style(2).text_align, TextAlign::Center);
        assert_eq!(style(3).display, Display::None);
        assert!(dump_styles(&doc, &styled).contains("text-align: center"));
    }

    #[test]
    fn interaction_and_form_states_match_pseudo_classes() {
        let mut doc = parse(
            b"<!doctype html><style>* { color: black } :hover { color: red }
              a:focus-visible { color: blue } :disabled { color: gray }
              :checked { color: green } div:focus-within { color: navy }</style>
              <div id=d><a id=a href=x>link <b id=b>bold</b></a></div>
              <fieldset disabled><legend><input id=in-legend></legend><input id=off></fieldset>
              <select><optgroup disabled><option id=opt>o</option></optgroup></select>
              <input type=checkbox id=on checked>",
        )
        .unwrap();
        let bold_text = doc.node(doc.get_element_by_id("b").unwrap()).first_child;
        doc.interaction.hover = bold_text;
        doc.interaction.focus = doc.get_element_by_id("a");
        doc.interaction.focus_visible = true;
        let styled = style_document(&doc, Device::default()).unwrap();
        let color = |id: &str| {
            let e = DomElement::new(&doc, doc.get_element_by_id(id).unwrap()).unwrap();
            let c = styled.tree.get(e).unwrap().color;
            [c.r, c.g, c.b]
        };
        // Hover reaches every ancestor of the hovered text; focus beats it by order.
        assert_eq!(color("b"), [255, 0, 0]);
        assert_eq!(color("a"), [0, 0, 255]);
        assert_eq!(color("d"), [0, 0, 128]);
        assert_eq!(color("in-legend"), [0, 0, 0]);
        assert_eq!(color("off"), [128, 128, 128]);
        assert_eq!(color("opt"), [128, 128, 128]);
        assert_eq!(color("on"), [0, 128, 0]);
    }

    #[test]
    fn kept_styles_in_shadow_trees_follow_hosts_slots_and_shadow_children() {
        let html = br#"<style>.dark x-card { color: white }</style>
        <div id=wrap><x-card id=h class=a><span id=s1 slot=t class=x>light</span><b id=s2>other</b>
        <template shadowrootmode=open><style>
            :host(.on) p { color: red } p + p { margin-left: 2px } p:first-child { padding: 3px }
            ::slotted(.x) { font-weight: bold } :host-context(.dark) p { color: blue }
        </style><p>one</p><p>two</p><slot name=t></slot><slot></slot><p>three</p></template>
        </x-card></div>"#;
        let mut doc = crate::parser::parse(html).unwrap();
        let device = Device::default();
        let snapshot = |doc: &Document, styled: &StyledDocument<'_>| {
            let mut styles: Vec<(NodeId, String)> = Vec::new();
            styled.for_each_owner_style(doc, |id, pseudo, s| {
                if pseudo.is_none() {
                    styles.push((id, format!("{s:?}")));
                }
            });
            styles.sort_by_key(|(id, _)| format!("{id:?}"));
            styles
        };
        let (first, prior) =
            style_document_kept(&doc, device, &mut Subresources::none(), None, true).unwrap();
        let ptrs = |doc: &Document, styled: &StyledDocument<'_>| {
            let mut ptrs: Vec<(String, usize)> = Vec::new();
            styled.for_each_owner_style(doc, |id, pseudo, s| {
                if pseudo.is_none() {
                    ptrs.push((format!("{id:?}"), Arc::as_ptr(s) as usize));
                }
            });
            ptrs.sort();
            ptrs
        };
        let first = ptrs(&doc, &first);
        let (again, prior) = style_document_kept(
            &doc,
            device,
            &mut Subresources::none(),
            prior.as_ref(),
            true,
        )
        .unwrap();
        // Nothing changed: every style object, shadow trees included, is reused.
        assert_eq!(ptrs(&doc, &again), first);
        let mut prior = prior.unwrap();
        let id = |doc: &Document, name: &str| doc.get_element_by_id(name).unwrap();
        let shadow_child = |doc: &Document, index: usize| {
            let root = doc.shadow_root(id(doc, "h")).unwrap();
            doc.children(root)
                .filter(|&c| DomElement::new(doc, c).is_some_and(|e| e.local_name() == "p"))
                .nth(index)
                .unwrap()
        };
        type Mutation = fn(
            &mut Document,
            &dyn Fn(&Document, &str) -> NodeId,
            &dyn Fn(&Document, usize) -> NodeId,
        );
        let mutations: [(&str, Mutation); 6] = [
            ("host class", |d, id, _| {
                d.set_attribute(id(d, "h"), "class", "a on").unwrap()
            }),
            ("slotted class", |d, id, _| {
                d.set_attribute(id(d, "s1"), "class", "").unwrap()
            }),
            ("slot attribute", |d, id, _| {
                d.set_attribute(id(d, "s2"), "slot", "t").unwrap()
            }),
            ("ancestor class", |d, id, _| {
                d.set_attribute(id(d, "wrap"), "class", "dark").unwrap()
            }),
            ("shadow child removed", |d, _, child| {
                d.detach(child(d, 0)).unwrap()
            }),
            ("shadow child inserted", |d, _, child| {
                let first = child(d, 0);
                let root = d.node(first).parent.unwrap();
                let p = d.create_element(html5ever::QualName::new(
                    None,
                    html5ever::ns!(html),
                    html5ever::local_name!("p"),
                ));
                d.insert_before(root, p, Some(first)).unwrap();
            }),
        ];
        for (name, mutate) in mutations {
            mutate(&mut doc, &id, &shadow_child);
            let (styled, kept) =
                style_document_kept(&doc, device, &mut Subresources::none(), Some(&prior), true)
                    .unwrap();
            let fresh = style_document(&doc, device).unwrap();
            assert_eq!(
                snapshot(&doc, &styled),
                snapshot(&doc, &fresh),
                "after {name}"
            );
            prior = kept.unwrap();
        }
    }

    #[test]
    fn unchanged_subtrees_are_left_out_and_keep_their_styles() {
        let html = br#"<style>.hot span { color: red } div > p > span { margin-left: 1px }
            p:empty { height: 2px }</style>
            <div id=a><p><span>1</span><span>2</span></p><p></p></div>
            <div id=b><p><span id=s>3</span></p></div>"#;
        let mut doc = crate::parser::parse(html).unwrap();
        let device = Device::default();
        let styles_of = |doc: &Document, styled: &StyledDocument<'_>| {
            let mut styles: Vec<(String, String, usize)> = Vec::new();
            styled.for_each_owner_style(doc, |id, pseudo, s| {
                if pseudo.is_none() {
                    styles.push((format!("{id:?}"), format!("{s:?}"), Arc::as_ptr(s) as usize));
                }
            });
            styles.sort();
            styles
        };
        let values = |styles: &[(String, String, usize)]| {
            styles
                .iter()
                .map(|(id, s, _)| (id.clone(), s.clone()))
                .collect::<Vec<_>>()
        };
        let fresh = |doc: &Document| values(&styles_of(doc, &style_document(doc, device).unwrap()));
        let round = |doc: &Document, prior: Option<&StylePrior>| {
            let (styled, kept) =
                style_document_kept(doc, device, &mut Subresources::none(), prior, true).unwrap();
            (styles_of(doc, &styled), kept.unwrap())
        };
        let (first, prior) = round(&doc, None);
        // Twice without changes: the same style objects (the second round
        // keeps what the first left out).
        let (again, prior) = round(&doc, Some(&prior));
        assert_eq!(again, first);
        let (again, mut prior) = round(&doc, Some(&prior));
        assert_eq!(again, first);
        let id = |doc: &Document, name: &str| doc.get_element_by_id(name).unwrap();
        // An ancestor's class restyles its subtree only.
        doc.set_attribute(id(&doc, "b"), "class", "hot").unwrap();
        let (styles, next) = round(&doc, Some(&prior));
        assert_eq!(values(&styles), fresh(&doc));
        let a = id(&doc, "a");
        let under_a = |doc: &Document, styles: &[(String, String, usize)]| {
            let mut ids: Vec<String> = Vec::new();
            let mut pending = vec![a];
            while let Some(n) = pending.pop() {
                if DomElement::new(doc, n).is_some() {
                    ids.push(format!("{n:?}"));
                }
                pending.extend(doc.children(n));
            }
            ids.sort();
            styles
                .iter()
                .filter(|(i, _, _)| ids.contains(i))
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(under_a(&doc, &styles), under_a(&doc, &first));
        prior = next;
        // A subtree built before a cascade and inserted after it: its
        // descendants were not changed since, but are new to the tree.
        let element = |d: &mut Document, name: &str| {
            d.create_element(html5ever::QualName::new(
                None,
                html5ever::ns!(html),
                html5ever::LocalName::from(name),
            ))
        };
        let p = element(&mut doc, "p");
        let span = element(&mut doc, "span");
        doc.append(p, span).unwrap();
        let (_, next) = round(&doc, Some(&prior));
        prior = next;
        doc.append(id(&doc, "b"), p).unwrap();
        let (styles, next) = round(&doc, Some(&prior));
        assert_eq!(values(&styles), fresh(&doc));
        prior = next;
        // Text in a left-out empty paragraph.
        let empty = doc.node(a).last_child.unwrap();
        let text = doc.create(NodeKind::Text("x".into()));
        doc.append(empty, text).unwrap();
        let (styles, _) = round(&doc, Some(&prior));
        assert_eq!(values(&styles), fresh(&doc));
    }

    #[test]
    fn subtrees_in_shadow_trees_are_left_out_only_where_flat_and_dom_trees_agree() {
        let html = br#"<style>.hot { color: red }</style>
        <div id=outer><x-a id=a><span id=light class=l>slotted</span>
          <template shadowrootmode=open><style>div p { margin-left: 2px } .on p { color: blue }</style>
            <div id=wrap><p>inner</p><slot></slot></div><section id=plain><p>static</p></section>
          </template></x-a>
          <x-b id=b><template shadowrootmode=open><style>i { font-weight: bold }</style>
            <div><i>no slots</i><div><i>deep</i></div></div></template></x-b></div>
        <div id=other><p>x</p></div>"#;
        let mut doc = crate::parser::parse(html).unwrap();
        let device = Device::default();
        let values = |doc: &Document, styled: &StyledDocument<'_>| {
            let mut styles: Vec<(String, String)> = Vec::new();
            styled.for_each_owner_style(doc, |id, pseudo, s| {
                if pseudo.is_none() {
                    styles.push((format!("{id:?}"), format!("{s:?}")));
                }
            });
            styles.sort();
            styles
        };
        let fresh = |doc: &Document| values(doc, &style_document(doc, device).unwrap());
        let round = |doc: &Document, prior: Option<&StylePrior>| {
            let (styled, kept) =
                style_document_kept(doc, device, &mut Subresources::none(), prior, true).unwrap();
            (values(doc, &styled), kept.unwrap())
        };
        let (_, mut prior) = round(&doc, None);
        let id = |doc: &Document, name: &str| doc.get_element_by_id(name).unwrap();
        type Mutation = fn(&mut Document, &dyn Fn(&Document, &str) -> NodeId);
        let mutations: [(&str, Mutation); 5] = [
            ("nothing", |_, _| {}),
            ("light child", |d, id| {
                d.set_attribute(id(d, "light"), "class", "l hot").unwrap()
            }),
            ("elsewhere", |d, id| {
                d.set_attribute(id(d, "other"), "class", "hot").unwrap()
            }),
            ("shadow wrapper", |d, id| {
                let root = d.shadow_root(id(d, "a")).unwrap();
                let wrap = d
                    .children(root)
                    .find(|&c| DomElement::new(d, c).is_some_and(|e| e.local_name() == "div"))
                    .unwrap();
                d.set_attribute(wrap, "class", "on").unwrap()
            }),
            ("host", |d, id| {
                d.set_attribute(id(d, "b"), "class", "hot").unwrap()
            }),
        ];
        for (name, mutate) in mutations {
            mutate(&mut doc, &id);
            let (styles, next) = round(&doc, Some(&prior));
            assert_eq!(styles, fresh(&doc), "after {name}");
            prior = next;
        }
    }

    #[test]
    fn has_rules_restyle_what_their_anchors_reach() {
        let html = br#"<style>
            .host:has(.flag) .child { color: red }
            section:has(+ .after) p { margin-left: 2px }
            li:has(~ .later) { font-weight: bold }
            div:not(:has(.x)) > em { color: green }
            .a:has(.y) + .b { color: blue }
        </style>
        <div id=far><p>far</p></div>
        <div id=host class=host><p id=deep><span id=s>x</span></p><i class=child>c</i></div>
        <section id=sec><p>in</p></section><div id=next></div>
        <ul><li id=l1>1</li><li id=l2>2</li><li id=l3>3</li></ul>
        <div id=nx><em>e</em><b id=xb>b</b></div>
        <div id=a class=a><u id=au>u</u></div><div id=b class=b>b</div>"#;
        let mut doc = crate::parser::parse(html).unwrap();
        let device = Device::default();
        let values = |doc: &Document, styled: &StyledDocument<'_>| {
            let mut styles: Vec<(String, String)> = Vec::new();
            styled.for_each_owner_style(doc, |id, pseudo, s| {
                if pseudo.is_none() {
                    styles.push((format!("{id:?}"), format!("{s:?}")));
                }
            });
            styles.sort();
            styles
        };
        let fresh = |doc: &Document| values(doc, &style_document(doc, device).unwrap());
        let round = |doc: &Document, prior: Option<&StylePrior>| {
            let (styled, kept) =
                style_document_kept(doc, device, &mut Subresources::none(), prior, true).unwrap();
            let far = doc.get_element_by_id("far").unwrap();
            let far = styled
                .style_for(DomElement::new(doc, far).unwrap())
                .cloned()
                .unwrap();
            (
                values(doc, &styled),
                kept.expect("documents with :has() keep styles"),
                far,
            )
        };
        let (_, mut prior, mut far) = round(&doc, None);
        let id = |doc: &Document, name: &str| doc.get_element_by_id(name).unwrap();
        type Mutation = fn(&mut Document, &dyn Fn(&Document, &str) -> NodeId);
        let mutations: [(&str, Mutation); 9] = [
            ("deep flag", |d, id| {
                d.set_attribute(id(d, "s"), "class", "flag").unwrap()
            }),
            ("flag gone", |d, id| {
                d.set_attribute(id(d, "s"), "class", "").unwrap()
            }),
            ("next sibling", |d, id| {
                d.set_attribute(id(d, "next"), "class", "after").unwrap()
            }),
            ("later item", |d, id| {
                d.set_attribute(id(d, "l3"), "class", "later").unwrap()
            }),
            ("negated", |d, id| {
                d.set_attribute(id(d, "xb"), "class", "x").unwrap()
            }),
            ("following", |d, id| {
                d.set_attribute(id(d, "au"), "class", "y").unwrap()
            }),
            ("removed child", |d, id| {
                let au = id(d, "au");
                d.detach(au).unwrap();
            }),
            ("inserted", |d, id| {
                let p = id(d, "deep");
                let flag = d.create_element(html5ever::QualName::new(
                    None,
                    html5ever::ns!(html),
                    html5ever::LocalName::from("b"),
                ));
                d.set_attribute(flag, "class", "flag").unwrap();
                d.append(p, flag).unwrap();
            }),
            ("nothing", |_, _| {}),
        ];
        for (name, mutate) in mutations {
            mutate(&mut doc, &id);
            let (styles, next, next_far) = round(&doc, Some(&prior));
            assert_eq!(styles, fresh(&doc), "after {name}");
            // Elements out of every anchor's reach (and before the changes:
            // sibling combinators restyle later siblings) keep their styles.
            assert!(Arc::ptr_eq(&far, &next_far), "after {name}");
            (prior, far) = (next, next_far);
        }
    }

    #[test]
    fn container_sizes_compare_nan_heights_as_equal() {
        let doc = crate::parser::parse(
            b"<style>@container (min-width: 100px) { p { color: red } }</style><p id=a></p><p id=b></p><p id=c></p>",
        )
        .unwrap();
        let id = |name| doc.get_element_by_id(name).unwrap();
        let (styled, kept) = style_document_kept(
            &doc,
            Device::default(),
            &mut Subresources::none(),
            None,
            true,
        )
        .unwrap();
        let prior = kept.unwrap();
        let mut stylist = styled.stylist.borrow_mut();
        let a: ContainerSizes = [(id("a"), (10., f32::NAN)), (id("b"), (50., 6.))].into();
        let mut b = a.clone();
        assert!(changed_containers(&a, &b, &prior, &mut stylist).is_empty());
        // Height-only change does not change any `@container (min-width: ...)` truth value.
        b.insert(id("b"), (50., 70.));
        assert!(changed_containers(&a, &b, &prior, &mut stylist).is_empty());
        // Width crossing the threshold and a new container satisfying the query both register.
        b.insert(id("b"), (150., 70.));
        b.insert(id("c"), (120., 1.));
        let changed = changed_containers(&a, &b, &prior, &mut stylist);
        assert_eq!(changed.len(), 2);
        assert!(changed.contains(&id("b")) && changed.contains(&id("c")));
    }

    #[test]
    fn kept_styles_are_reused_only_where_they_still_hold() {
        let html = br#"<style>
            .on { color: red } .on b { color: blue } li + li { margin-left: 3px }
            li.x ~ li { font-weight: bold } p:empty { height: 9px } p:nth-child(2) { padding: 1px }
            li:nth-last-child(3) { color: green } li:last-child { color: gray }
        </style>
        <div id=a class=on><b>bold</b><i>it</i></div>
        <ul id=u><li id=l1>1</li><li id=l2>2</li><li id=l3>3</li><li id=l4>4</li><li id=l5>5</li></ul>
        <section><p id=e></p><p id=f>x</p></section>"#;
        let mut doc = crate::parser::parse(html).unwrap();
        let device = Device::default();
        let style_all = |doc: &Document, prior: Option<&StylePrior>| {
            let (styled, kept) =
                style_document_kept(doc, device, &mut Subresources::none(), prior, true).unwrap();
            let mut styles: Vec<(NodeId, String)> = Vec::new();
            let mut ptrs: aero_style::FxHashMap<NodeId, usize> = Default::default();
            styled.for_each_owner_style(doc, |id, pseudo, s| {
                if pseudo.is_none() {
                    styles.push((id, format!("{s:?}")));
                    ptrs.insert(id, Arc::as_ptr(s) as usize);
                }
            });
            styles.sort_by_key(|(id, _)| format!("{id:?}"));
            (styles, ptrs, kept.unwrap())
        };
        let fresh = |doc: &Document| {
            let styled = style_document(doc, device).unwrap();
            let mut styles: Vec<(NodeId, String)> = styled
                .tree
                .styles
                .iter()
                .map(|(e, s)| (e.id, format!("{s:?}")))
                .collect();
            styles.sort_by_key(|(id, _)| format!("{id:?}"));
            styles
        };
        let (_, first, mut prior) = style_all(&doc, None);
        // Nothing changed: every style object is reused.
        let (styles, ptrs, next) = style_all(&doc, Some(&prior));
        assert_eq!(styles, fresh(&doc));
        assert!(ptrs.iter().all(|(id, p)| first[id] == *p));
        prior = next;
        let id = |doc: &Document, name: &str| doc.get_element_by_id(name).unwrap();
        type Mutation = fn(&mut Document, &dyn Fn(&Document, &str) -> NodeId);
        let mutations: [(&str, Mutation); 8] = [
            ("text data", |d, id| {
                // Only the text node changes; `p#f` starts matching `:empty`.
                let text = d.node(id(d, "f")).first_child.unwrap();
                d.set_text_content(text, "").unwrap()
            }),
            ("ancestor class", |d, id| {
                d.set_attribute(id(d, "a"), "class", "").unwrap()
            }),
            ("sibling class", |d, id| {
                d.set_attribute(id(d, "l1"), "class", "x").unwrap()
            }),
            ("empty", |d, id| {
                d.set_text_content(id(d, "e"), "now").unwrap()
            }),
            ("insert", |d, id| {
                let section = d.node(id(d, "e")).parent.unwrap();
                let p = d.create_element(html5ever::QualName::new(
                    None,
                    html5ever::ns!(html),
                    html5ever::local_name!("p"),
                ));
                d.insert_before(section, p, Some(id(d, "e"))).unwrap();
            }),
            ("remove", |d, id| d.detach(id(d, "l2")).unwrap()),
            ("insert in the middle", |d, id| {
                let li = d.create_element(html5ever::QualName::new(
                    None,
                    html5ever::ns!(html),
                    html5ever::local_name!("li"),
                ));
                // l3 stops being third from last though neither it nor its
                // neighbours change.
                d.insert_before(id(d, "u"), li, Some(id(d, "l5"))).unwrap();
            }),
            ("append", |d, id| {
                let li = d.create_element(html5ever::QualName::new(
                    None,
                    html5ever::ns!(html),
                    html5ever::local_name!("li"),
                ));
                d.append(id(d, "u"), li).unwrap();
            }),
        ];
        for (name, mutate) in mutations {
            let before = style_all(&doc, Some(&prior)).1;
            mutate(&mut doc, &id);
            let (styles, ptrs, next) = style_all(&doc, Some(&prior));
            assert_eq!(styles, fresh(&doc), "after {name}");
            // Untouched parts before the change keep their style objects.
            if name == "sibling class" {
                // Neither earlier elements nor the parent of the changed element
                // restyle.
                for kept in ["a", "u"] {
                    let node = id(&doc, kept);
                    assert_eq!(ptrs[&node], before[&node], "{kept} after {name}");
                }
            }
            prior = next;
        }
    }

    #[test]
    fn interaction_changes_reuse_unrelated_element_styles() {
        let mut doc = crate::parser::parse(
            br#"<!doctype html><style>
                #btn:hover { color: red }
                #btn:hover + #sib { color: green }
                #box:focus-within { color: purple }
                #other { color: blue }
            </style><div id=wrap><button id=btn>a</button><span id=sib>b</span></div>
            <div id=box><input id=inp></div><div id=other>c</div>"#,
        )
        .unwrap();
        let btn = doc.get_element_by_id("btn").unwrap();
        let sib = doc.get_element_by_id("sib").unwrap();
        let box_el = doc.get_element_by_id("box").unwrap();
        let inp = doc.get_element_by_id("inp").unwrap();
        let other = doc.get_element_by_id("other").unwrap();
        let device = Device::default();
        let (_s0, p0) =
            style_document_kept(&doc, device, &mut Subresources::none(), None, true).unwrap();
        let prior0 = p0.unwrap();

        // Hovering #btn restyles #btn and #btn:hover + #sib.
        doc.interaction.hover = Some(btn);
        let (s1, p1) =
            style_document_kept(&doc, device, &mut Subresources::none(), Some(&prior0), true)
                .unwrap();
        let prior1 = p1.unwrap();
        assert_eq!(
            s1.style_for(DomElement::new(&doc, btn).unwrap())
                .unwrap()
                .color,
            aero_style::Rgba::new(255, 0, 0, 255)
        );
        assert_eq!(
            s1.style_for(DomElement::new(&doc, sib).unwrap())
                .unwrap()
                .color,
            aero_style::Rgba::new(0, 128, 0, 255)
        );
        let other_ptr = Arc::as_ptr(s1.style_for(DomElement::new(&doc, other).unwrap()).unwrap());
        let box_ptr = Arc::as_ptr(
            s1.style_for(DomElement::new(&doc, box_el).unwrap())
                .unwrap(),
        );

        // Moving hover from #btn to #sib keeps #other and #box's exact Arc<ComputedStyle>
        // because shared ancestors (html, body, #wrap) already had :hover.
        doc.interaction.hover = Some(sib);
        let (s2, p2) =
            style_document_kept(&doc, device, &mut Subresources::none(), Some(&prior1), true)
                .unwrap();
        let prior2 = p2.unwrap();
        assert_ne!(
            s2.style_for(DomElement::new(&doc, btn).unwrap())
                .unwrap()
                .color,
            aero_style::Rgba::new(255, 0, 0, 255)
        );
        assert_eq!(
            Arc::as_ptr(s2.style_for(DomElement::new(&doc, other).unwrap()).unwrap()),
            other_ptr
        );
        assert_eq!(
            Arc::as_ptr(
                s2.style_for(DomElement::new(&doc, box_el).unwrap())
                    .unwrap()
            ),
            box_ptr
        );

        // Focusing #inp activates #box:focus-within.
        doc.interaction.focus = Some(inp);
        let (s3, _) =
            style_document_kept(&doc, device, &mut Subresources::none(), Some(&prior2), true)
                .unwrap();
        assert_eq!(
            s3.style_for(DomElement::new(&doc, box_el).unwrap())
                .unwrap()
                .color,
            aero_style::Rgba::new(128, 0, 128, 255)
        );
    }

    #[test]
    fn has_rules_skip_unchanged_subtrees_and_restyle_on_anchor_change() {
        let mut doc = crate::parser::parse(
            br#"<!doctype html><style>.card:has(.active) { color: red; } .btn.on { color: blue; }</style>
             <div id='unchanged'><span><em>static</em></span></div>
             <div id='card' class='card'><div id='inner'>x</div></div>
             <div id='btn' class='btn'>b</div>"#,
        )
        .unwrap();
        let unchanged_el = doc.get_element_by_id("unchanged").unwrap();
        let card_el = doc.get_element_by_id("card").unwrap();
        let inner_el = doc.get_element_by_id("inner").unwrap();
        let btn_el = doc.get_element_by_id("btn").unwrap();
        let device = Device::default();

        let (_s0, p0) =
            style_document_kept(&doc, device, &mut Subresources::none(), None, true).unwrap();
        let prior0 = p0.unwrap();

        // Mutating #btn (unrelated to .card:has(.active)) skips #unchanged and #card subtrees.
        doc.set_attribute(btn_el, "class", "btn on").unwrap();
        let (s1, p1) =
            style_document_kept(&doc, device, &mut Subresources::none(), Some(&prior0), true)
                .unwrap();
        let prior1 = p1.unwrap();
        assert!(
            s1.is_unchanged(&doc, unchanged_el),
            "unchanged subtree should be skipped even when document uses :has()"
        );
        assert!(
            s1.is_unchanged(&doc, card_el),
            "unrelated .card subtree should be skipped"
        );
        assert_eq!(
            s1.style_for(DomElement::new(&doc, btn_el).unwrap())
                .unwrap()
                .color,
            aero_style::Rgba::new(0, 0, 255, 255)
        );

        // Mutating #inner inside .card triggers the :has() anchor and restyles #card.
        doc.set_attribute(inner_el, "class", "active").unwrap();
        let (s2, _) =
            style_document_kept(&doc, device, &mut Subresources::none(), Some(&prior1), true)
                .unwrap();
        assert_eq!(
            s2.style_for(DomElement::new(&doc, card_el).unwrap())
                .unwrap()
                .color,
            aero_style::Rgba::new(255, 0, 0, 255)
        );
    }

    #[test]
    fn viewport_resize_reuses_and_skips_unchanged_subtrees() {
        let d1 = Device {
            viewport_width: 800.,
            viewport_height: 600.,
            ..Device::default()
        };
        let d2 = Device {
            viewport_width: 1200.,
            viewport_height: 900.,
            ..Device::default()
        };
        let values = |doc: &Document, styled: &StyledDocument<'_>| {
            let mut styles: Vec<(String, String)> = Vec::new();
            styled.for_each_owner_style(doc, |id, pseudo, s| {
                styles.push((format!("{id:?}:{pseudo:?}"), format!("{s:?}")));
            });
            styles.sort();
            styles
        };

        // 1. Document with zero viewport units: O(1) full reuse on resize.
        let doc_no_vp = crate::parser::parse(
            br#"<!doctype html><style>div { color: blue; padding: 8px; }</style>
                <div id=a><span>hello</span></div><div id=b><p>world</p></div>"#,
        )
        .unwrap();
        let (s0, p0) =
            style_document_kept(&doc_no_vp, d1, &mut Subresources::none(), None, true).unwrap();
        let prior0 = p0.unwrap();
        assert!(prior0.viewport_unit_nodes.is_empty());
        let a_el = doc_no_vp.get_element_by_id("a").unwrap();
        let a_ptr = Arc::as_ptr(
            s0.style_for(DomElement::new(&doc_no_vp, a_el).unwrap())
                .unwrap(),
        );
        let (s1, _p1) = style_document_kept(
            &doc_no_vp,
            d2,
            &mut Subresources::none(),
            Some(&prior0),
            true,
        )
        .unwrap();
        assert!(
            s1.tree.styles.is_empty(),
            "expected O(1) reuse without snapshotting"
        );
        assert!(s1.is_unchanged(&doc_no_vp, a_el));
        assert_eq!(
            Arc::as_ptr(
                s1.style_for(DomElement::new(&doc_no_vp, a_el).unwrap())
                    .unwrap()
            ),
            a_ptr
        );
        let fresh_no_vp = style_document(&doc_no_vp, d2).unwrap();
        assert_eq!(values(&doc_no_vp, &s1), values(&doc_no_vp, &fresh_no_vp));

        // 2. Document with a few viewport-unit elements (including body min-height: 100vh):
        // skips unrelated subtrees while updating viewport-unit elements and pseudos.
        let doc_vp = crate::parser::parse(
            br#"<!doctype html><style>
                body { min-height: 100vh; }
                #hero { width: 50vw; }
                #hero::before { content: ""; display: block; height: 10vh; }
                #static { width: 200px; color: green; }
            </style>
            <div id=hero><span>h</span></div>
            <section id=static><div><b>nested</b></div></section>"#,
        )
        .unwrap();
        let (_s0, p0) =
            style_document_kept(&doc_vp, d1, &mut Subresources::none(), None, true).unwrap();
        let prior0 = p0.unwrap();
        assert!(!prior0.viewport_unit_nodes.is_empty());
        let static_el = doc_vp.get_element_by_id("static").unwrap();
        let (s1, _p1) =
            style_document_kept(&doc_vp, d2, &mut Subresources::none(), Some(&prior0), true)
                .unwrap();
        assert!(
            s1.is_unchanged(&doc_vp, static_el),
            "unrelated #static subtree should be skipped on viewport resize"
        );
        let fresh_vp = style_document(&doc_vp, d2).unwrap();
        assert_eq!(values(&doc_vp, &s1), values(&doc_vp, &fresh_vp));

        // 3. Document where root font-size uses `vw` and a descendant uses `rem`:
        // falls back cleanly so `rem` units recompute to match fresh styles.
        let doc_rem = crate::parser::parse(
            br#"<!doctype html><style>
                html { font-size: 2vw; }
                body { font-size: 16px; }
                #box { width: 10rem; }
            </style><div><div id=box>x</div></div>"#,
        )
        .unwrap();
        let (_s0, p0) =
            style_document_kept(&doc_rem, d1, &mut Subresources::none(), None, true).unwrap();
        let prior0 = p0.unwrap();
        let (s1, _) =
            style_document_kept(&doc_rem, d2, &mut Subresources::none(), Some(&prior0), true)
                .unwrap();
        let fresh_rem = style_document(&doc_rem, d2).unwrap();
        assert_eq!(values(&doc_rem, &s1), values(&doc_rem, &fresh_rem));
    }
}
