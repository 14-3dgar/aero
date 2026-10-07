//! Bridges Aero's DOM to `aero-style`: the `Element` adapter, author style
//! collection, and presentational hints for legacy HTML attributes.
use crate::dom::{Document, NodeId, NodeKind};
use crate::subresource::Subresources;
use aero_style::{
    Declaration, Device, Element, ElementState, Origin, PresentationalHints, StyleTree, Stylesheet,
    Stylist, parse_declaration_str,
};
use std::fmt::Write as _;
use std::sync::Arc;

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const SVG_NS: &str = "http://www.w3.org/2000/svg";

/// A copyable element handle for style computation.
#[derive(Clone, Copy)]
pub struct DomElement<'a> {
    pub doc: &'a Document,
    pub id: NodeId,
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
        matches!(doc.get(id)?.kind, NodeKind::Element(_)).then_some(Self { doc, id })
    }

    fn element(&self) -> &'a crate::dom::Element {
        match &self.doc.node(self.id).kind {
            NodeKind::Element(e) => e,
            _ => unreachable!("DomElement always wraps an element"),
        }
    }

    pub fn is_html(&self) -> bool {
        &*self.element().name.ns == HTML_NS
    }

    /// `node` is this element or one of its descendants.
    fn contains(&self, node: Option<NodeId>) -> bool {
        let mut next = node;
        while let Some(id) = next {
            if id == self.id {
                return true;
            }
            next = self.doc.get(id).and_then(|n| n.parent);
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
    #[cfg(feature = "script")]
    fn inline_declarations(&self) -> Option<&[Declaration]> {
        self.element()
            .inline_style
            .as_ref()
            .map(|block| block.declarations.as_slice())
    }
    fn parent_element(&self) -> Option<Self> {
        Self::new(self.doc, self.doc.node(self.id).parent?)
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.element_from(self.doc.node(self.id).previous_sibling, false)
    }
    fn next_sibling_element(&self) -> Option<Self> {
        self.element_from(self.doc.node(self.id).next_sibling, true)
    }
    fn first_child_element(&self) -> Option<Self> {
        self.element_from(self.doc.node(self.id).first_child, true)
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
        set(
            ElementState::FOCUS_VISIBLE,
            ui.focus_visible && ui.focus == Some(self.id),
        );
        set(ElementState::FOCUS_WITHIN, focus_within);
        set(ElementState::TARGET, ui.target == Some(self.id));
        if self.is_html() {
            let name = self.local_name();
            set(
                ElementState::CHECKED,
                match name {
                    "input" => {
                        self.attr("checked").is_some()
                            && self.attr("type").is_some_and(|t| {
                                t.eq_ignore_ascii_case("checkbox")
                                    || t.eq_ignore_ascii_case("radio")
                            })
                    }
                    "option" => self.attr("selected").is_some(),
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
    let mut sheets = Vec::new();
    let mut pending = vec![doc.root];
    while let Some(id) = pending.pop() {
        if let Some(e) = DomElement::new(doc, id)
            && e.is_html()
        {
            let media = e.attr("media").map(str::to_owned);
            match e.local_name() {
                "style" => {
                    #[cfg(feature = "script")]
                    if e.element().stylesheet_disabled {
                        continue;
                    }
                    if e.attr("type").is_none_or(|value| {
                        value.trim().is_empty() || value.eq_ignore_ascii_case("text/css")
                    }) {
                        sheets.push((id, SheetSource::Inline(doc.text_content(id)), media));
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
                        sheets.push((id, SheetSource::Link(href.to_owned()), media));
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
pub fn presentational_hints(e: DomElement<'_>) -> PresentationalHints {
    let mut out = Vec::new();
    if &*e.element().name.ns == SVG_NS {
        // SVG presentation attributes (SVG 2 §6.6) take part in the cascade like hints.
        for name in [
            "fill",
            "stroke",
            "stroke-width",
            "fill-opacity",
            "stroke-opacity",
        ] {
            if let Some(v) = e.attr(name) {
                let v = v.trim();
                // Presentation attributes accept unitless lengths.
                if name == "stroke-width" && v.parse::<f32>().is_ok() {
                    hint(&mut out, name, &format!("{v}px"));
                } else {
                    hint(&mut out, name, v);
                }
            }
        }
        if e.local_name() == "svg" {
            // `width`/`height` on an outer <svg> are presentation hints (SVG 2 §8.2), so they
            // beat `aspect-ratio`. Only plain numbers, `px` and `%` map to CSS lengths.
            for attr in ["width", "height"] {
                if let Some(v) = e.attr(attr) {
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
    if !e.is_html() {
        return out;
    }
    let name = e.local_name();
    if matches!(
        name,
        "body" | "table" | "tr" | "td" | "th" | "thead" | "tbody" | "tfoot"
    ) && let Some(c) = e.attr("bgcolor")
    {
        hint(&mut out, "background-color", &legacy_color(c));
    }
    if name == "body"
        && let Some(c) = e.attr("text")
    {
        hint(&mut out, "color", &legacy_color(c));
    }
    if name == "font" {
        if let Some(c) = e.attr("color") {
            hint(&mut out, "color", &legacy_color(c));
        }
        if let Some(face) = e.attr("face") {
            hint(&mut out, "font-family", face);
        }
        if let Some(size) = e.attr("size") {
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
    ) && let Some(align) = e.attr("align")
    {
        let a = align.trim().to_ascii_lowercase();
        if matches!(a.as_str(), "left" | "right" | "center" | "justify") {
            hint(&mut out, "text-align", &a);
        }
    }
    if matches!(
        name,
        "img" | "table" | "td" | "th" | "hr" | "iframe" | "video" | "canvas" | "col"
    ) {
        for attr in ["width", "height"] {
            if let Some(v) = e.attr(attr).and_then(legacy_length) {
                hint(&mut out, attr, &v);
            }
        }
    }
    if name == "table"
        && let Some(spacing) = e.attr("cellspacing").and_then(legacy_length)
    {
        hint(&mut out, "border-spacing", &spacing);
    }
    if matches!(name, "td" | "th") {
        // Legacy attributes on the enclosing table apply to its cells.
        let mut ancestor = e.parent_element();
        while let Some(a) = ancestor {
            if a.local_name() == "table" {
                if let Some(padding) = a.attr("cellpadding").and_then(legacy_length) {
                    hint(&mut out, "padding", &padding);
                }
                if a.attr("border").is_some_and(|b| b.trim() != "0") {
                    hint(&mut out, "border", "1px inset gray");
                }
                break;
            }
            ancestor = a.parent_element();
        }
        if e.attr("nowrap").is_some() {
            hint(&mut out, "white-space", "nowrap");
        }
    }
    if matches!(name, "td" | "th" | "tr" | "tbody" | "thead" | "tfoot")
        && let Some(v) = e.attr("valign")
    {
        let v = v.trim().to_ascii_lowercase();
        if matches!(v.as_str(), "top" | "middle" | "bottom" | "baseline") {
            hint(&mut out, "vertical-align", &v);
        }
    }
    if name == "table" {
        if let Some(b) = e.attr("border").and_then(legacy_length) {
            hint(&mut out, "border", &format!("{b} outset gray"));
        }
        if e.attr("align")
            .is_some_and(|a| a.eq_ignore_ascii_case("center"))
        {
            hint(&mut out, "margin-left", "auto");
            hint(&mut out, "margin-right", "auto");
        }
    }
    if matches!(name, "ol" | "ul" | "li")
        && let Some(t) = e.attr("type")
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

/// A flat, read-only copy of the element tree for styling: tree links are indices,
/// attributes and classes are borrowed slices found without walking DOM nodes, and
/// state and presentational hints are computed once. Unlike `Document` it is `Sync`,
/// so the parallel traversal can share it across threads.
struct Snapshot<'a> {
    nodes: Vec<SnapNode<'a>>,
    /// No-namespace attributes `(name, value)`; each node owns a range.
    attrs: Vec<(&'a str, &'a str)>,
    /// Tokens of each node's `class` attribute; each node owns a range.
    classes: Vec<&'a str>,
}

struct SnapNode<'a> {
    node: NodeId,
    parent: u32,
    prev: u32,
    next: u32,
    first_child: u32,
    local_name: &'a str,
    id: Option<&'a str>,
    attrs: (u32, u32),
    classes: (u32, u32),
    state: ElementState,
    document_element: bool,
    empty: bool,
    #[cfg(feature = "script")]
    inline: Option<&'a [Declaration]>,
    hints: PresentationalHints,
}

impl<'a> Snapshot<'a> {
    /// Snapshots the element subtree of `root` in tree order (`root` is index 0).
    fn new(root: DomElement<'a>) -> Self {
        let doc = root.doc;
        let ui = &doc.interaction;
        // Elements that contain the hovered/active/focused node are its inclusive ancestors.
        let ancestors = |node: Option<NodeId>| {
            let mut set = aero_style::FxHashSet::default();
            let mut next = node;
            while let Some(id) = next {
                set.insert(id);
                next = doc.get(id).and_then(|n| n.parent);
            }
            set
        };
        let (hovered, active, focus_within) = (
            ancestors(ui.hover),
            ancestors(ui.active),
            ancestors(ui.focus),
        );
        let mut snap = Snapshot {
            nodes: Vec::new(),
            attrs: Vec::new(),
            classes: Vec::new(),
        };
        // Depth-first preorder; `open` holds the chain of ancestors and, for each, the
        // index of its last child pushed so far.
        let mut open: Vec<(u32, u32)> = Vec::new();
        let mut stack = vec![(root, 0usize)];
        while let Some((e, depth)) = stack.pop() {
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
            let classes_start = snap.classes.len() as u32;
            if let Some(class) = element.attr("class") {
                snap.classes.extend(class.split_ascii_whitespace());
            }
            let state = e.state_given(
                hovered.contains(&e.id),
                active.contains(&e.id),
                focus_within.contains(&e.id),
            );
            snap.nodes.push(SnapNode {
                node: e.id,
                parent,
                prev,
                next: NONE,
                first_child: NONE,
                local_name: &element.name.local,
                id: element.attr("id"),
                attrs: (attrs_start, snap.attrs.len() as u32),
                classes: (classes_start, snap.classes.len() as u32),
                state,
                document_element: e.is_document_element(),
                empty: e.is_empty(),
                #[cfg(feature = "script")]
                inline: element
                    .inline_style
                    .as_ref()
                    .map(|block| block.declarations.as_slice()),
                hints: presentational_hints(e),
            });
            open.push((index, NONE));
            // Pushed in reverse, so the first child is visited first.
            let children: Vec<DomElement<'a>> =
                std::iter::successors(e.first_child_element(), |c| c.next_sibling_element())
                    .collect();
            stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
        }
        snap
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
        let dom = |e: SnapElement<'_, 'a>| DomElement {
            doc,
            id: self.nodes[e.index as usize].node,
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
    #[cfg(feature = "script")]
    fn inline_declarations(&self) -> Option<&[Declaration]> {
        self.node().inline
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
        let (start, end) = self.node().classes;
        let classes = &self.snap.classes[start as usize..end as usize];
        if case_insensitive {
            classes.iter().any(|c| c.eq_ignore_ascii_case(class))
        } else {
            classes.contains(&class)
        }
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
    container_size: impl Fn(NodeId) -> Option<(f32, f32)> + Sync,
    previous: Option<&StyleTree<DomElement<'a>>>,
) -> StyleTree<DomElement<'a>> {
    let snap = Snapshot::new(root);
    let previous = previous.map(|tree| snap.snap_tree(tree));
    let first = snap.element(0).expect("the root is snapshotted");
    let hints = |e: SnapElement<'_, '_>| e.node().hints.clone();
    let sizes = |e: SnapElement<'_, '_>| container_size(e.node().node);
    let tree = if snap.nodes.len() >= PARALLEL_STYLE_MIN_ELEMENTS {
        stylist.restyle_parallel(first, hints, sizes, previous.as_ref())
    } else {
        stylist.restyle_with_containers(first, hints, sizes, previous.as_ref())
    };
    snap.dom_tree(root.doc, tree)
}

/// The result of styling a document: computed styles plus stylesheet diagnostics.
pub struct StyledDocument<'a> {
    pub tree: StyleTree<DomElement<'a>>,
    pub sheet_diagnostics: Vec<String>,
    /// `@font-face` rules from all author sheets, with absolute source URLs.
    pub font_faces: Vec<aero_style::stylesheet::FontFaceRule>,
    /// Kept for restyling once query containers have been measured.
    stylist: std::cell::RefCell<Stylist>,
    /// Some author rule depends on a `@container` query.
    pub has_container_rules: bool,
}

impl<'a> StyledDocument<'a> {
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
        let any_applies = sizes.iter().any(|(id, &size)| {
            DomElement::new(doc, *id)
                .and_then(|e| self.tree.get(e))
                .is_some_and(|s| stylist.container_condition_holds(&s.container_name, size))
        });
        if !any_applies {
            return None;
        }
        let tree = style_snapshot(
            &mut stylist,
            root,
            |id| sizes.get(&id).copied(),
            Some(&self.tree),
        );
        Some(StyledDocument {
            tree,
            sheet_diagnostics: self.sheet_diagnostics.clone(),
            font_faces: self.font_faces.clone(),
            stylist: std::cell::RefCell::new(Stylist::empty(*stylist.device())),
            has_container_rules: false,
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
    let root = document_element(doc)?;
    if let Some(href) = find_base_href(doc) {
        resources.set_base(&href);
    }
    let (mut stylist, sheet_diagnostics) = author_stylist(doc, device, resources);
    let tree = style_snapshot(&mut stylist, root, |_| None, None);
    let font_faces = stylist
        .stylesheets()
        .filter(|(origin, _)| *origin == Origin::Author)
        .flat_map(|(_, sheet)| sheet.font_faces.iter().cloned())
        .collect();
    let has_container_rules = stylist
        .stylesheets()
        .any(|(_, sheet)| sheet.has_container_rules());
    Some(StyledDocument {
        tree,
        sheet_diagnostics,
        font_faces,
        stylist: std::cell::RefCell::new(stylist),
        has_container_rules,
    })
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
) -> (Stylist, Vec<String>) {
    let mut stylist = Stylist::new(device);
    stylist.quirks_mode = doc.quirks == html5ever::interface::QuirksMode::Quirks;
    if stylist.quirks_mode {
        stylist.add_stylesheet(Origin::UserAgent, aero_style::ua_quirks_stylesheet());
    }
    let mut sheet_diagnostics = Vec::new();
    let loaded: Vec<LoadedSheet> = collect_stylesheets(doc)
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
    for sheet in loaded {
        add_loaded(&mut stylist, sheet, resources, &mut sheet_diagnostics);
    }
    (stylist, sheet_diagnostics)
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
                String::from_utf8_lossy(&bytes).into_owned(),
                Some(url.clone()),
                url.to_string(),
            )
        }
    })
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
    stylesheet_owners(doc)
        .into_iter()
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
    let sheet = parse_sheet_cached(css, url, resources);
    for d in &sheet.diagnostics {
        diagnostics.push(format!("{label}:{}:{}: {}", d.line, d.column, d.message));
    }
    for import in &sheet.imports {
        if !import.media.matches(stylist.device()) {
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
            let text = String::from_utf8_lossy(&bytes).into_owned();
            add_sheet(
                stylist,
                &text,
                Some(&import_url),
                import_url.as_str(),
                resources,
                diagnostics,
                depth + 1,
            );
        }
    }
    stylist.add_stylesheet(Origin::Author, sheet);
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
    const MAX_ENTRIES: usize = 128;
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
    let id = doc.find_element("base")?;
    DomElement::new(doc, id)?.attr("href").map(str::to_owned)
}

/// Stable per-element dump of non-initial computed values, in tree order.
pub fn dump_styles(doc: &Document, styled: &StyledDocument<'_>) -> String {
    let mut out = String::new();
    for d in &styled.sheet_diagnostics {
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
        let (mut stylist, _) = author_stylist(&doc, Device::default(), &mut Subresources::none());
        let expected = stylist.style_tree(root, presentational_hints);
        assert!(expected.styles.len() > PARALLEL_STYLE_MIN_ELEMENTS);
        let parallel = style_snapshot(&mut stylist, root, |_| None, None);
        let snap = Snapshot::new(root);
        let first = snap.element(0).unwrap();
        let sequential = snap.dom_tree(
            &doc,
            stylist.style_tree(first, |e: SnapElement<'_, '_>| e.node().hints.clone()),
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
}
