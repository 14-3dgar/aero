//! Cascade tests over a tiny in-memory element tree.
use crate::*;
use std::sync::Arc;

struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    parent: Option<usize>,
    children: Vec<usize>,
    has_text: bool,
    /// Shadow trees: the element's tree scope, its shadow root's scope and
    /// top-level children (hosts), its host (shadow tree top-level elements) and
    /// assigned slot (slotted elements).
    scope: u32,
    shadow: Option<(u32, Vec<usize>)>,
    host: Option<usize>,
    slot: Option<usize>,
}

/// Builds a tree from a compact notation: `div#id.a.b[k=v](child child)`.
pub(crate) struct Tree {
    nodes: Vec<Node>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct El<'a> {
    tree: &'a Tree,
    index: usize,
}

impl Tree {
    pub(crate) fn new() -> Self {
        Self { nodes: Vec::new() }
    }
    pub(crate) fn add(
        &mut self,
        parent: Option<usize>,
        name: &str,
        attrs: &[(&str, &str)],
    ) -> usize {
        let index = self.nodes.len();
        self.nodes.push(Node {
            name: name.into(),
            attrs: attrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            parent,
            children: Vec::new(),
            has_text: false,
            scope: parent.map_or(DOCUMENT_SCOPE, |p| self.nodes[p].scope),
            shadow: None,
            host: None,
            slot: None,
        });
        if let Some(p) = parent {
            self.nodes[p].children.push(index);
        }
        index
    }
    /// Adds a top-level element to the shadow root (of scope `scope`) of `host`.
    pub(crate) fn add_shadow(
        &mut self,
        host: usize,
        scope: u32,
        name: &str,
        attrs: &[(&str, &str)],
    ) -> usize {
        let index = self.add(None, name, attrs);
        self.nodes[index].scope = scope;
        self.nodes[index].host = Some(host);
        self.nodes[host]
            .shadow
            .get_or_insert_with(|| (scope, Vec::new()))
            .1
            .push(index);
        index
    }
    pub(crate) fn assign(&mut self, element: usize, slot: usize) {
        self.nodes[element].slot = Some(slot);
    }
    /// Children in the flat tree: a host's shadow tree, a slot's assigned
    /// elements (else its fallback).
    fn flat_children(&self, index: usize) -> Vec<usize> {
        if let Some((_, top)) = &self.nodes[index].shadow {
            return top.clone();
        }
        let assigned: Vec<usize> = (0..self.nodes.len())
            .filter(|&i| self.nodes[i].slot == Some(index))
            .collect();
        if assigned.is_empty() {
            self.nodes[index].children.clone()
        } else {
            assigned
        }
    }
    fn flat_parent(&self, index: usize) -> Option<usize> {
        let node = &self.nodes[index];
        node.slot.or(node.host).or(node.parent)
    }
    pub(crate) fn el(&self, index: usize) -> El<'_> {
        El { tree: self, index }
    }
}

impl PartialEq for Tree {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for Tree {}
impl std::hash::Hash for Tree {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (self as *const Self).hash(state)
    }
}
impl std::fmt::Debug for Tree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tree")
    }
}

impl<'a> El<'a> {
    fn node(&self) -> &'a Node {
        &self.tree.nodes[self.index]
    }
    fn sibling(&self, delta: isize) -> Option<Self> {
        let parent = self.node().parent?;
        let siblings = &self.tree.nodes[parent].children;
        let pos = siblings.iter().position(|&c| c == self.index)? as isize + delta;
        (pos >= 0)
            .then(|| siblings.get(pos as usize))
            .flatten()
            .map(|&i| self.tree.el(i))
    }
}

impl Element for El<'_> {
    fn opaque(&self) -> u64 {
        self.index as u64
    }
    fn parent_element(&self) -> Option<Self> {
        self.node().parent.map(|p| self.tree.el(p))
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.sibling(-1)
    }
    fn next_sibling_element(&self) -> Option<Self> {
        self.sibling(1)
    }
    fn first_child_element(&self) -> Option<Self> {
        self.node().children.first().map(|&c| self.tree.el(c))
    }
    fn is_document_element(&self) -> bool {
        self.node().parent.is_none() && self.node().host.is_none()
    }
    fn tree_scope(&self) -> u32 {
        self.node().scope
    }
    fn shadow_scope(&self) -> Option<u32> {
        self.node().shadow.as_ref().map(|(scope, _)| *scope)
    }
    fn shadow_host(&self) -> Option<Self> {
        self.node().host.map(|h| self.tree.el(h))
    }
    fn assigned_slot(&self) -> Option<Self> {
        self.node().slot.map(|s| self.tree.el(s))
    }
    fn style_first_child(&self) -> Option<Self> {
        self.tree
            .flat_children(self.index)
            .first()
            .map(|&c| self.tree.el(c))
    }
    fn style_next_sibling(&self) -> Option<Self> {
        let parent = self.tree.flat_parent(self.index)?;
        let siblings = self.tree.flat_children(parent);
        let pos = siblings.iter().position(|&c| c == self.index)?;
        siblings.get(pos + 1).map(|&c| self.tree.el(c))
    }
    fn style_parent(&self) -> Option<Self> {
        self.tree.flat_parent(self.index).map(|p| self.tree.el(p))
    }
    fn local_name(&self) -> &str {
        &self.node().name
    }
    fn id(&self) -> Option<&str> {
        self.attr("id")
    }
    fn attr(&self, name: &str) -> Option<&str> {
        self.node()
            .attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    fn for_each_attr_name(&self, f: &mut dyn FnMut(&str)) {
        for (k, _) in &self.node().attrs {
            f(k);
        }
    }
    fn is_empty(&self) -> bool {
        self.node().children.is_empty() && !self.node().has_text
    }
}

fn author(css: &str) -> Stylist {
    let mut s = Stylist::new(Device::default());
    s.add_stylesheet(Origin::Author, Arc::new(Stylesheet::parse(css)));
    s
}

/// html > body > [div#main.box > p.intro + p, ul > li*3]
fn sample() -> (Tree, Vec<usize>) {
    let mut t = Tree::new();
    let html = t.add(None, "html", &[]);
    let body = t.add(Some(html), "body", &[]);
    let div = t.add(Some(body), "div", &[("id", "main"), ("class", "box wide")]);
    let p1 = t.add(Some(div), "p", &[("class", "intro")]);
    let p2 = t.add(Some(div), "p", &[("style", "color: green")]);
    let ul = t.add(Some(body), "ul", &[]);
    let li1 = t.add(Some(ul), "li", &[]);
    let li2 = t.add(Some(ul), "li", &[("data-x", "en-US")]);
    let li3 = t.add(Some(ul), "li", &[]);
    (t, vec![html, body, div, p1, p2, ul, li1, li2, li3])
}

#[test]
fn ua_sheet_parses_cleanly() {
    let sheet = ua_stylesheet();
    let unexpected: Vec<_> = sheet
        .diagnostics
        .iter()
        .filter(|d| {
            !(d.message.contains("unsupported property")
                || d.message.contains("unsupported value")
                || d.message.contains("`display`") // ruby
                || d.message.contains("`border`")) // ThreeDFace system color
        })
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:#?}");
}

#[test]
fn ua_defaults() {
    let (t, ids) = sample();
    let mut s = Stylist::new(Device::default());
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let body = styles.get(t.el(ids[1])).unwrap();
    assert_eq!(body.display, Display::Block);
    assert_eq!(
        body.margin[TOP],
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(8.0))
    );
    let p = styles.get(t.el(ids[3])).unwrap();
    assert_eq!(
        p.margin[TOP],
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(16.0))
    );
    let li = styles.get(t.el(ids[6])).unwrap();
    assert_eq!(li.display, Display::ListItem);
    let ul = styles.get(t.el(ids[5])).unwrap();
    assert_eq!(ul.padding[LEFT], ComputedLengthPercentage::Px(40.0));
}

#[test]
fn specificity_order_and_importance() {
    let (t, ids) = sample();
    let mut s = author(
        "p { color: red }\n\
         .intro { color: blue }\n\
         div p { color: orange }\n\
         #main .intro { color: purple }\n\
         p { color: black !important }\n\
         p:last-child { color: yellow !important }\n\
         div > p.intro { color: teal }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let c = |i: usize| styles.get(t.el(ids[i])).unwrap().color;
    assert_eq!(c(3), Rgba::new(0, 0, 0, 255), "important beats specificity");
    assert_eq!(
        c(4),
        Rgba::new(255, 255, 0, 255),
        "more specific important wins, beats inline normal"
    );
}

#[test]
fn inline_style_and_source_order() {
    let (t, ids) = sample();
    let mut s = author("#main p { color: red } p { color: blue } p { color: navy }");
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    assert_eq!(
        styles.get(t.el(ids[4])).unwrap().color,
        Rgba::new(0, 128, 0, 255),
        "inline beats id selector"
    );
    let mut s = author("li { color: red } li { color: blue }");
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    assert_eq!(
        styles.get(t.el(ids[6])).unwrap().color,
        Rgba::new(0, 0, 255, 255)
    );
}

#[test]
fn inheritance_and_relative_units() {
    let (t, ids) = sample();
    let mut s = author(
        "html { font-size: 20px }\n\
         body { font-size: 1.5em; color: rgb(10 20 30); border-color: currentcolor; padding: 1rem }\n\
         div { font-size: 50%; border: solid; width: 10em; margin: 0 auto }\n\
         p { line-height: 1.5; font-weight: bolder }\n\
         .intro { line-height: 2em; color: inherit; background-color: initial; border-style: solid; border-width: thin 0.5px 2.7px }\n\
         li { margin-left: inherit; font-size: larger }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(get(1).font_size, 30.0);
    assert_eq!(
        get(1).padding[TOP],
        ComputedLengthPercentage::Px(20.0),
        "rem uses the root font size"
    );
    assert_eq!(get(2).font_size, 15.0);
    assert_eq!(
        get(2).width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(150.0))
    );
    assert_eq!(get(2).margin[LEFT], ComputedSize::Auto);
    assert_eq!(get(2).border_width, [3.0; 4]);
    assert_eq!(
        get(2).border_color[TOP],
        Rgba::new(10, 20, 30, 255),
        "currentcolor uses the inherited color"
    );
    assert_eq!(get(3).color, Rgba::new(10, 20, 30, 255));
    assert_eq!(get(3).line_height, ComputedLineHeight::Px(30.0));
    assert_eq!(get(4).line_height, ComputedLineHeight::Number(1.5));
    assert_eq!(get(3).font_weight, 700);
    assert_eq!(
        get(3).border_width,
        [1.0, 1.0, 2.0, 1.0],
        "border widths snap to whole pixels"
    );
    assert_eq!(get(6).font_size, 36.0);
    assert_eq!(get(6).margin[LEFT], ComputedSize::ZERO);
    assert_eq!(
        get(5).border_width,
        [0.0; 4],
        "border-style none zeroes width"
    );
}

#[test]
fn display_fixups_and_none() {
    let (t, ids) = sample();
    let mut s = author(
        "html { display: inline } li { float: left; display: inline } ul { position: absolute; display: inline-flex } .intro { overflow-x: hidden; display: inline-table } \
         div { display: grid } p + p { display: inline }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(get(0).display, Display::Block);
    assert_eq!(get(6).display, Display::Block);
    assert_eq!(get(5).display, Display::Flex);
    assert_eq!(get(3).overflow_y, Overflow::Auto);
    // Grid (and flex) items are blockified.
    assert_eq!(get(3).display, Display::Table);
    assert_eq!(get(4).display, Display::Block);
}

#[test]
fn selectors_match() {
    let (t, ids) = sample();
    let mut s = author(
        "li:first-child { color: red }\n\
         li:nth-child(2n) { color: green }\n\
         li:last-of-type { color: blue }\n\
         [data-x|=en] { font-weight: 900 }\n\
         ul > li ~ li { font-style: italic }\n\
         p + p { text-align: center }\n\
         :not(.intro):is(p) { white-space: pre }\n\
         :root { background-color: white }\n\
         .box.wide { display: flow-root }\n\
         *:where(#main) { visibility: hidden }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(get(6).color, Rgba::new(255, 0, 0, 255));
    assert_eq!(get(7).color, Rgba::new(0, 128, 0, 255));
    assert_eq!(get(8).color, Rgba::new(0, 0, 255, 255));
    assert_eq!(get(7).font_weight, 900);
    assert_eq!(get(6).font_style, FontStyle::Normal);
    assert_eq!(get(8).font_style, FontStyle::Italic);
    assert_eq!(get(4).text_align, TextAlign::Center);
    assert_eq!(get(3).text_align, TextAlign::Start);
    assert_eq!(get(4).white_space, WhiteSpace::Pre);
    assert_eq!(get(3).white_space, WhiteSpace::Normal);
    assert_eq!(get(0).background_color, Rgba::WHITE);
    assert_eq!(get(2).display, Display::FlowRoot);
    assert_eq!(get(2).visibility, Visibility::Hidden);
    assert_eq!(get(3).visibility, Visibility::Hidden, "visibility inherits");
}

#[test]
fn has_matches_relative_selectors() {
    let (t, ids) = sample();
    let mut s = author(
        "div:has(> .intro) { color: red }\n\
         body:has(li[data-x]) { font-weight: 900 }\n\
         li:has(+ [data-x]) { font-style: italic }\n\
         p:has(~ p) { text-align: center }\n\
         ul:has(> p), ul:has(+ *) { visibility: hidden }\n\
         div:has(+ ul li:nth-child(3)) { white-space: pre }",
    );
    let nested = Stylesheet::parse("li:has(:has(p)) { color: red }");
    assert!(nested.rules.is_empty(), "nested :has() is invalid");
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(get(2).color, Rgba::new(255, 0, 0, 255));
    assert_eq!(get(1).font_weight, 900);
    assert_eq!(get(0).font_weight, 400);
    assert_eq!(get(6).font_style, FontStyle::Italic);
    assert_eq!(get(7).font_style, FontStyle::Normal);
    assert_eq!(get(8).font_style, FontStyle::Normal);
    assert_eq!(get(3).text_align, TextAlign::Center);
    assert_eq!(get(4).text_align, TextAlign::Start);
    assert_eq!(get(5).visibility, Visibility::Visible);
    assert_eq!(get(2).white_space, WhiteSpace::Pre);
}

#[test]
fn nested_rules_desugar_against_their_parent() {
    let (t, ids) = sample();
    let mut s = author(
        "div {\n\
           color: red;\n\
           > .intro { color: blue }\n\
           & + ul { font-weight: 900 }\n\
           .missing & { color: green }\n\
           @media (min-width: 1px) { font-style: italic; p { text-align: center } }\n\
           white-space: pre;\n\
         }\n\
         ul { li:first-child, &:empty { color: green } li { color: red; & { color: blue } color: lime } }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(get(2).color, Rgba::new(255, 0, 0, 255));
    assert_eq!(get(3).color, Rgba::new(0, 0, 255, 255));
    assert_eq!(get(4).color, Rgba::new(0, 128, 0, 255), "style attribute");
    assert_eq!(get(5).font_weight, 900);
    assert_eq!(get(2).font_weight, 400);
    assert_eq!(get(2).font_style, FontStyle::Italic);
    assert_eq!(
        get(2).white_space,
        WhiteSpace::Pre,
        "declarations after nested rules apply"
    );
    assert_eq!(get(3).text_align, TextAlign::Center);
    assert_eq!(get(2).text_align, TextAlign::Start);
    assert_eq!(
        get(6).color,
        Rgba::new(0, 128, 0, 255),
        "li:first-child (0,1,2) beats li (0,0,2)"
    );
    assert_eq!(
        get(7).color,
        Rgba::new(0, 255, 0, 255),
        "later declarations win in source order"
    );

    let deep = "a{".repeat(10_000);
    let sheet = Stylesheet::parse(&deep);
    assert!(
        sheet
            .diagnostics
            .iter()
            .any(|d| d.message.contains("too deeply"))
    );
}

#[test]
fn cascade_layers_order_rules_before_specificity() {
    let (t, ids) = sample();
    let mut s = author(
        "@layer base, components;\n\
         @layer components { #main { color: red } p { text-align: center } }\n\
         @layer base { div { color: blue } p.intro { text-align: right; font-style: italic !important } }\n\
         div { color: green }\n\
         p { font-style: normal !important }\n\
         @layer components.inner { #main { font-weight: 900 } }\n\
         @layer components { #main { font-weight: 100 } }\n\
         @layer { li { color: red } }\n\
         li { color: blue }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(
        get(2).color,
        Rgba::new(0, 128, 0, 255),
        "unlayered beats layered #id"
    );
    assert_eq!(
        get(3).text_align,
        TextAlign::Center,
        "later layer beats specificity"
    );
    assert_eq!(
        get(3).font_style,
        FontStyle::Italic,
        "important: earlier layer wins"
    );
    assert_eq!(
        get(2).font_weight,
        100,
        "a layer's own rules beat its sublayers"
    );
    assert_eq!(get(6).color, Rgba::new(0, 0, 255, 255));
    let sheet = Stylesheet::parse("@layer a.b { p {} } @layer c; @layer a { }");
    let order: Vec<&str> = sheet.layer_order.iter().map(|l| &**l).collect();
    assert_eq!(order, ["a", "a.b", "c"]);
    assert!(sheet.diagnostics.is_empty(), "{:?}", sheet.diagnostics);
}

#[test]
fn modern_units_and_light_dark() {
    use crate::properties::parse_declaration_str;
    for (value, ok) in [
        ("light-dark(#fff, #000)", true),
        ("light-dark(red)", false),
        ("light-dark(var(--a), blue)", true),
    ] {
        assert_eq!(parse_declaration_str("color", value).is_ok(), ok, "{value}");
    }
    let (t, ids) = sample();
    let mut s = author(
        "div { color: light-dark(rgb(1 2 3), white); height: 50dvh; width: 2lh; margin-top: 10cqw } \
         p { text-decoration: underline !important }",
    );
    s.set_device(Device {
        viewport_width: 1000.0,
        viewport_height: 600.0,
        ..Device::default()
    });
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let div = styles.get(t.el(ids[2])).unwrap();
    assert_eq!(div.color, Rgba::new(1, 2, 3, 255));
    assert_eq!(
        div.height,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(300.0))
    );
    assert_eq!(
        div.width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(2.0 * 1.2 * 16.0))
    );
    let p = styles.get(t.el(ids[3])).unwrap();
    assert_eq!(p.text_decoration_line, TextDecorationLine::UNDERLINE);
}

#[test]
fn lang_pseudo_class_uses_the_nearest_lang_attribute() {
    let mut t = Tree::new();
    let html = t.add(None, "html", &[("lang", "en-US")]);
    let body = t.add(Some(html), "body", &[]);
    let p = t.add(Some(body), "p", &[("lang", "fr")]);
    let span = t.add(Some(body), "span", &[]);
    let mut s = author(
        ":lang(en) { color: red } p:lang(fr, de) { color: blue } :lang(\"en-gb\") { font-weight: 900 }",
    );
    let styles = s.style_tree(t.el(html), |_| Vec::new());
    assert_eq!(
        styles.get(t.el(span)).unwrap().color,
        Rgba::new(255, 0, 0, 255)
    );
    assert_eq!(
        styles.get(t.el(p)).unwrap().color,
        Rgba::new(0, 0, 255, 255)
    );
    assert_eq!(styles.get(t.el(span)).unwrap().font_weight, 400);
}

#[test]
fn form_and_definition_pseudo_classes() {
    let mut t = Tree::new();
    let html = t.add(None, "html", &[]);
    let text = t.add(
        Some(html),
        "input",
        &[("placeholder", "x"), ("required", "")],
    );
    let ro = t.add(Some(html), "input", &[("readonly", "")]);
    let check = t.add(Some(html), "input", &[("type", "checkbox")]);
    let custom = t.add(Some(html), "my-widget", &[]);
    let mut s = author(
        ":read-write { color: red } :read-only { font-weight: 900 } \
         :placeholder-shown:required { font-style: italic } :not(:defined) { display: none } \
         :invalid, :modal { color: blue } :valid:optional { text-align: center }",
    );
    let styles = s.style_tree(t.el(html), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(i)).unwrap();
    assert_eq!(get(text).color, Rgba::new(255, 0, 0, 255));
    assert_eq!(get(text).font_style, FontStyle::Italic);
    assert_eq!(get(ro).font_weight, 900);
    assert_eq!(get(check).font_weight, 900);
    assert_eq!(get(check).text_align, TextAlign::Center);
    assert_eq!(get(custom).display, Display::None);
}

#[test]
fn ancestor_filter_keeps_descendant_and_child_matches_exact() {
    let (t, ids) = sample();
    let mut s = author(
        "#main .intro { color: red } body > ul li { font-weight: 900 } \
         .missing li { font-style: italic } div + ul li { text-align: center } \
         HTML BODY UL > LI:first-child { white-space: pre }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(get(3).color, Rgba::new(255, 0, 0, 255));
    assert_eq!(get(6).font_weight, 900);
    assert_eq!(get(6).font_style, FontStyle::Normal);
    assert_eq!(
        get(6).text_align,
        TextAlign::Center,
        "sibling compounds are not ancestors"
    );
    assert_eq!(get(6).white_space, WhiteSpace::Pre);
    // Styling a subtree starts from the subtree root's real ancestors.
    let styles = s.style_tree(t.el(ids[5]), |_| Vec::new());
    assert_eq!(styles.get(t.el(ids[6])).unwrap().font_weight, 900);
}

#[test]
fn logical_properties_follow_the_element_direction() {
    let mut t = Tree::new();
    let html = t.add(None, "html", &[("dir", "rtl")]);
    let p = t.add(Some(html), "p", &[]);
    let q = t.add(Some(html), "p", &[("style", "direction: ltr")]);
    let mut s = Stylist::new(Device::default());
    s.add_stylesheet(
        Origin::Author,
        Arc::new(Stylesheet::parse(
            "p { margin-inline-start: 10px; padding-inline: 1px 2px; --w: 7px; border-inline-end-width: var(--w); border-inline-end-style: solid }",
        )),
    );
    let styles = s.style_tree(t.el(html), |_| Vec::new());
    let px = |v: f32| ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(v));
    let rtl = styles.get(t.el(p)).unwrap();
    assert_eq!((rtl.margin[RIGHT], rtl.margin[LEFT]), (px(10.), px(0.)));
    assert_eq!(
        rtl.border_width[LEFT], 7.,
        "var() values land on the mirrored side"
    );
    let ltr = styles.get(t.el(q)).unwrap();
    assert_eq!((ltr.margin[LEFT], ltr.margin[RIGHT]), (px(10.), px(0.)));
    assert_eq!(ltr.border_width[RIGHT], 7.);
    assert_eq!(
        (rtl.padding[RIGHT], rtl.padding[LEFT]),
        (
            ComputedLengthPercentage::Px(1.),
            ComputedLengthPercentage::Px(2.)
        )
    );
}

#[test]
fn finished_forward_filling_animations_keep_their_last_keyframe() {
    let (t, ids) = sample();
    let css = "@keyframes fade { from { opacity: 0; color: red } to { opacity: 1; color: blue } }\n\
               div { opacity: 0; animation: fade .3s ease-out both }\n\
               p { opacity: 0; animation: fade 1s infinite both }\n\
               li { opacity: .5; animation: fade 1s }\n\
               ul { animation: fade 1s reverse forwards }\n\
               body { animation: 2 alternate fade forwards }";
    let sheet = Stylesheet::parse(css);
    assert!(sheet.diagnostics.is_empty(), "{:?}", sheet.diagnostics);
    assert_eq!(sheet.keyframes.len(), 1);
    let mut s = author(css);
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(get(2).opacity, 1., "settled after fading in");
    assert_eq!(get(2).color, Rgba::new(0, 0, 255, 255));
    assert_eq!(get(3).opacity, 0., "infinite animations never settle");
    assert_eq!(get(6).opacity, 0.5, "no fill: the base style returns");
    assert_eq!(
        get(5).color,
        Rgba::new(255, 0, 0, 255),
        "reverse ends on `from`"
    );
    assert_eq!(
        get(1).color,
        Rgba::new(255, 0, 0, 255),
        "two alternate cycles end on `from`"
    );
}

#[test]
fn unrendered_pseudo_elements_keep_selector_lists_valid() {
    let (t, ids) = sample();
    let mut s = author(
        ".intro, input::placeholder { color: red } \
         p::selection, ::part(x), :first-letter { color: blue } \
         ul, li::-webkit-unknown { font-weight: 900 }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    assert_eq!(
        styles.get(t.el(ids[3])).unwrap().color,
        Rgba::new(255, 0, 0, 255)
    );
    assert_eq!(
        styles.get(t.el(ids[2])).unwrap().color,
        Rgba::BLACK,
        "never matches elements"
    );
    assert_eq!(
        styles.get(t.el(ids[5])).unwrap().font_weight,
        400,
        "unknown ones still drop the rule"
    );
}

#[test]
fn container_queries_use_the_container_size() {
    let (t, ids) = sample();
    let css = "div { container: card / inline-size } \
               @container card (min-width: 300px) { p { color: red } } \
               @container (width < 300px) { .intro { font-weight: 900 } } \
               @container other (min-width: 1px) { p { font-style: italic } }";
    let sheet = Stylesheet::parse(css);
    assert!(sheet.diagnostics.is_empty(), "{:?}", sheet.diagnostics);
    assert!(sheet.has_container_rules());
    let div = t.el(ids[2]);
    let style_with = |size: Option<(f32, f32)>| {
        let mut s = author(css);
        let styles = s.style_tree_with_containers(
            t.el(ids[0]),
            |_| Vec::new(),
            |e| (e == div).then_some(size).flatten(),
        );
        let p = styles.get(t.el(ids[3])).unwrap();
        (p.color, p.font_weight, p.font_style)
    };
    assert_eq!(
        style_with(Some((400., 50.))),
        (Rgba::new(255, 0, 0, 255), 400, FontStyle::Normal)
    );
    assert_eq!(
        style_with(Some((200., 50.))),
        (Rgba::BLACK, 900, FontStyle::Normal)
    );
    assert_eq!(
        style_with(None),
        (Rgba::BLACK, 400, FontStyle::Normal),
        "unknown size: no match"
    ); // Restyling with a previous tree reuses styles outside containers and matches
    // a full restyle everywhere.
    let mut s = author(css);
    let first = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let size = |e| (e == div).then_some((400., 50.));
    let full = s.style_tree_with_containers(t.el(ids[0]), |_| Vec::new(), size);
    let incremental = s.restyle_with_containers(t.el(ids[0]), |_| Vec::new(), size, Some(&first));
    assert_eq!(full.styles.len(), incremental.styles.len());
    for (e, style) in &full.styles {
        assert!(incremental.get(*e) == Some(style));
    }
}

#[test]
fn media_and_viewport_units() {
    let (t, ids) = sample();
    let css = "div { width: 50vw } @media (max-width: 600px) { div { width: 100% } }";
    let mut s = author(css);
    s.set_device(Device {
        viewport_width: 1000.0,
        viewport_height: 500.0,
        ..Device::default()
    });
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    assert_eq!(
        styles.get(t.el(ids[2])).unwrap().width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(500.0))
    );
    s.set_device(Device {
        viewport_width: 400.0,
        viewport_height: 500.0,
        ..Device::default()
    });
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    assert_eq!(
        styles.get(t.el(ids[2])).unwrap().width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Percent(100.0))
    );
}

#[test]
fn media_features_accept_calc_lengths() {
    let device = Device {
        viewport_width: 800.0,
        viewport_height: 600.0,
        ..Device::default()
    };
    assert!(crate::media_matches(
        "screen and (max-width: calc(1119px))",
        &device
    ));
    assert!(!crate::media_matches(
        "(min-width: calc(50em + 1px))",
        &device
    ));
    assert!(crate::media_matches("(width < calc(100vw + 1px))", &device));
    assert!(!crate::media_matches("(max-width: 50%)", &device));
    // Range syntax: strict and inclusive comparisons, value-first and double-ended forms.
    assert!(!crate::media_matches("(width < calc(50rem))", &device));
    assert!(crate::media_matches("(width <= 800px)", &device));
    assert!(!crate::media_matches("(width > 800px)", &device));
    assert!(crate::media_matches("(width >= 800px)", &device));
    assert!(crate::media_matches("(width = 800px)", &device));
    assert!(crate::media_matches("(600px < width)", &device));
    assert!(!crate::media_matches("(800px < width)", &device));
    assert!(crate::media_matches("(400px <= width < 900px)", &device));
    assert!(!crate::media_matches("(400px <= width < 800px)", &device));
    assert!(crate::media_matches("(500px < height <= 600px)", &device));
}

#[test]
fn invalid_declarations_do_not_override() {
    let (t, ids) = sample();
    let mut s = author(
        "p { color: blue; color: 12px; width: 10px; width: -5px; margin: 1px 2px 3px 4px 5px; margin-top: 7px }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let p = styles.get(t.el(ids[3])).unwrap();
    assert_eq!(p.color, Rgba::new(0, 0, 255, 255));
    assert_eq!(
        p.width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(10.0))
    );
    assert_eq!(
        p.margin[TOP],
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(7.0))
    );
    assert_eq!(p.margin[LEFT], ComputedSize::ZERO);
}

#[test]
fn presentational_hints_rank_below_author() {
    let (t, ids) = sample();
    let mut s = author("ul { background-color: red }");
    let hint = |e: tests::El<'_>| -> PresentationalHints {
        if e.local_name() == "ul" || e.local_name() == "div" {
            parse_declaration_str("background-color", "blue").unwrap()
        } else {
            Vec::new()
        }
    };
    let styles = s.style_tree(t.el(ids[0]), hint);
    assert_eq!(
        styles.get(t.el(ids[5])).unwrap().background_color,
        Rgba::new(255, 0, 0, 255)
    );
    assert_eq!(
        styles.get(t.el(ids[2])).unwrap().background_color,
        Rgba::new(0, 0, 255, 255)
    );
}

#[test]
fn pseudo_element_styles() {
    let (t, ids) = sample();
    let mut s = author(
        "p::before { color: red; content: 'x' } .intro::after { font-size: 2em; content: 'y' } \
         p::after { color: blue } p + p::before { content: none }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    assert_eq!(
        styles.pseudo_styles[&(t.el(ids[3]), PseudoElement::Before)].color,
        Rgba::new(255, 0, 0, 255)
    );
    assert_eq!(
        styles.pseudo_styles[&(t.el(ids[3]), PseudoElement::After)].font_size,
        32.0
    );
    assert!(
        !styles
            .pseudo_styles
            .contains_key(&(t.el(ids[4]), PseudoElement::After))
    );
    // No box without `content` (or with `content: none`): no style is kept.
    assert!(
        !styles
            .pseudo_styles
            .contains_key(&(t.el(ids[4]), PseudoElement::Before))
    );
    assert_eq!(styles.get(t.el(ids[3])).unwrap().color, Rgba::BLACK);
}

#[test]
fn text_decoration_propagates() {
    let (t, ids) = sample();
    let mut s =
        author("div { text-decoration: underline } p { text-decoration-line: line-through }");
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let p = styles.get(t.el(ids[3])).unwrap();
    let lines: Vec<_> = p
        .text_decorations_in_effect
        .iter()
        .map(|d| d.lines)
        .collect();
    assert_eq!(
        lines,
        [
            TextDecorationLine::UNDERLINE,
            TextDecorationLine::LINE_THROUGH
        ]
    );

    let mut s = author(
        "div { color: blue; text-decoration: underline dotted red 2px; text-underline-offset: 0.25em } \
         p { color: green; text-decoration-line: overline; text-shadow: 1px 2px 3px, red 0 0 }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let p = styles.get(t.el(ids[3])).unwrap();
    let [div_line, p_line] = &p.text_decorations_in_effect[..] else {
        panic!("{:?}", p.text_decorations_in_effect);
    };
    assert_eq!(div_line.color, Rgba::new(255, 0, 0, 255));
    assert_eq!(div_line.style, TextDecorationStyle::Dotted);
    assert_eq!(div_line.thickness, Some(2.));
    assert_eq!(div_line.underline_offset, Some(4.));
    assert_eq!(
        p_line.color,
        Rgba::new(0, 128, 0, 255),
        "currentcolor of the decorating box"
    );
    assert_eq!(p.text_shadow.len(), 2);
    assert_eq!(
        (
            p.text_shadow[0].x,
            p.text_shadow[0].y,
            p.text_shadow[0].blur
        ),
        (1., 2., 3.)
    );
    assert_eq!(p.text_shadow[0].color, Rgba::new(0, 128, 0, 255));
    assert!(parse_declaration_str("text-shadow", "inset 1px 1px").is_err());
}

#[test]
fn custom_properties_and_var() {
    let (t, ids) = sample();
    let mut s = author(
        ":root { --gap: 12px; --accent: rgb(1 2 3); --wide: calc(var(--gap) * 10) }\n\
         body { --accent: navy; margin: var(--gap) }\n\
         div { width: var(--wide); color: var(--accent); padding: var(--missing, 4px) var(--gap) }\n\
         p { border: var(--undefined) solid; color: var(--nope); background-color: var(--accent) }\n\
         ul { --gap: 1px; margin: var(--gap) 0 }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    assert_eq!(
        get(1).margin[TOP],
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(12.0))
    );
    assert_eq!(
        get(2).width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(120.0))
    );
    assert_eq!(
        get(2).color,
        Rgba::new(0, 0, 128, 255),
        "body overrides --accent for descendants"
    );
    assert_eq!(get(2).padding[TOP], ComputedLengthPercentage::Px(4.0));
    assert_eq!(get(2).padding[RIGHT], ComputedLengthPercentage::Px(12.0));
    // Invalid at computed-value time: color behaves as unset (inherited), border width invalid -> initial.
    assert_eq!(get(3).color, Rgba::new(0, 0, 128, 255));
    assert_eq!(get(3).border_width, [0.0; 4]);
    assert_eq!(get(3).background_color, Rgba::new(0, 0, 128, 255));
    assert_eq!(
        get(5).margin[TOP],
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(1.0))
    );
}

#[test]
fn style_sharing_matches_unshared_styling() {
    let css = "li:first-child { color: red } .a + .a { margin-left: 3px }\n\
        [data-x] { padding-top: 2px } [data-x=v] { width: 5px } :nth-child(2n) { height: 7px }\n\
        .a ~ .b { font-weight: 700 } li:empty { width: 9px } ul:has(> .c) { color: blue }\n\
        li:not(.a) { z-index: 3 } :is(.a, .b) .c { opacity: .5 } li::before { content: 'x' }\n\
        .b:last-child::after { content: 'y' } li:hover { color: green } ul > .c { top: 1px }\n\
        ul li:nth-last-child(1 of .a) { left: 4px } [lang|=en] { right: 4px }";
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let class = ["a", "b", "a b", "c", "b c"];
    for _ in 0..30 {
        let mut t = Tree::new();
        let html = t.add(None, "html", &[]);
        let body = t.add(Some(html), "body", &[]);
        let mut parents = vec![body];
        for _ in 0..80 {
            let parent = parents[rand(parents.len() as u64) as usize];
            let mut attrs = vec![("class", class[rand(5) as usize])];
            match rand(6) {
                0 => attrs.push(("data-x", "v")),
                1 => attrs.push(("data-x", "w")),
                2 => attrs.push(("lang", "en-US")),
                3 => attrs.push(("w", "1")),
                _ => {}
            }
            let tag = if rand(3) == 0 { "ul" } else { "li" };
            let n = t.add(Some(parent), tag, &attrs);
            if tag == "ul" {
                parents.push(n);
            }
        }
        let hints = |e: El<'_>| {
            e.attr("w")
                .map(|_| parse_declaration_str("width", "11px").unwrap())
                .unwrap_or_default()
        };
        let mut shared = author(css);
        let mut plain = author(css);
        plain.share_styles = false;
        let a = shared.style_tree(t.el(html), hints);
        let b = plain.style_tree(t.el(html), hints);
        assert_eq!(a.styles.len(), b.styles.len());
        for (e, style) in &b.styles {
            assert!(a.get(*e) == Some(style), "style of node {}", e.index);
        }
        assert_eq!(a.pseudo_styles.len(), b.pseudo_styles.len());
        for (k, style) in &b.pseudo_styles {
            assert!(a.pseudo_styles.get(k) == Some(style));
        }
    }
}

#[test]
fn is_alternatives_are_indexed_by_each_key() {
    let (t, ids) = sample();
    let mut s = author(
        ":is(.intro, li) { color: red }\n\
         :where(#main, ul):not(.x) { color: blue }\n\
         :is(.intro, *) { margin-left: 3px }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let get = |i: usize| styles.get(t.el(ids[i])).unwrap();
    let red = Rgba::new(255, 0, 0, 255);
    let blue = Rgba::new(0, 0, 255, 255);
    assert_eq!(get(3).color, red, ".intro");
    assert_eq!(get(6).color, red, "li");
    assert_eq!(get(2).color, blue, "#main");
    assert_eq!(get(5).color, blue, "ul");
    assert_ne!(get(4).color, red, "plain p");
    assert_eq!(
        get(4).margin[LEFT],
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(3.0)),
        "universal alternative"
    );
}

#[test]
fn parallel_styling_matches_sequential() {
    let css = "li:first-child { color: red } .a + .a { margin-left: 3px }\n\
        [data-x] { padding-top: 2px } :nth-child(2n) { height: 7px } .a ~ .b { font-weight: 700 }\n\
        ul:has(> .c) { color: blue } li:not(.a) { z-index: 3 } :is(.a, .b) .c { opacity: .5 }\n\
        li::before { content: 'x' } .b:last-child::after { content: 'y' } ul ul li { width: 3px }\n\
        .q { container-type: inline-size } @container (min-width: 300px) { .c { color: green } }\n\
        :root { --g: 4px } .b { --g: 9px } li { margin-top: var(--g) }";
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let class = ["a", "b", "a b", "c", "b c", "q"];
    for round in 0..12 {
        let mut t = Tree::new();
        let html = t.add(None, "html", &[]);
        let body = t.add(Some(html), "body", &[]);
        let mut parents = vec![body];
        let count = if round % 3 == 0 { 2000 } else { 150 };
        for i in 0..count {
            // Deep chains as well as wide lists.
            let parent = if i % 7 == 0 {
                *parents.last().unwrap()
            } else {
                parents[rand(parents.len() as u64) as usize]
            };
            let mut attrs = vec![("class", class[rand(6) as usize])];
            if rand(5) == 0 {
                attrs.push(("data-x", "v"));
            }
            if rand(9) == 0 {
                attrs.push(("style", "color: purple"));
            }
            let tag = if rand(3) == 0 { "ul" } else { "li" };
            let n = t.add(Some(parent), tag, &attrs);
            if tag == "ul" {
                parents.push(n);
            }
        }
        let hints = |_: El<'_>| Vec::new();
        let size = |e: El<'_>| (e.attr("class") == Some("q")).then_some((400., 50.));
        let mut s = author(css);
        let seq = s.restyle_with_containers(t.el(html), hints, size, None);
        let par = s.restyle_parallel(t.el(html), hints, size, None);
        let compare = |a: &StyleTree<El<'_>>, b: &StyleTree<El<'_>>| {
            assert_eq!(a.styles.len(), b.styles.len());
            for (e, style) in &a.styles {
                assert!(b.get(*e) == Some(&**style), "node {}", e.index);
            }
            assert_eq!(a.pseudo_styles.len(), b.pseudo_styles.len());
            for (k, style) in &a.pseudo_styles {
                assert!(b.pseudo_styles.get(k) == Some(style));
            }
        };
        compare(&seq, &par);
        // Restyling against a previous tree (the container-query pass) agrees as well.
        let seq2 = s.restyle_with_containers(t.el(html), hints, size, Some(&seq));
        let par2 = s.restyle_parallel(t.el(html), hints, size, Some(&seq));
        compare(&seq2, &par2);
    }
}

/// `cargo test -p aero-style --release parallel_speed -- --ignored --nocapture`
#[test]
#[ignore]
fn parallel_speed() {
    let mut css = String::from(":root { --c: red } div { color: var(--c) } ");
    for i in 0..3000 {
        css.push_str(&format!(
            ".k{i} .x{} > span:not(.y{i}) {{ margin-left: {}px }} ",
            i % 50,
            i % 9
        ));
        css.push_str(&format!(".x{} {{ padding: {}px }} ", i % 200, i % 7));
    }
    let mut t = Tree::new();
    let html = t.add(None, "html", &[]);
    let body = t.add(Some(html), "body", &[]);
    let mut parents = vec![body];
    for i in 0..20000usize {
        let parent = parents[(i * 7919) % parents.len()];
        let class = format!("x{} k{}", i % 200, i % 3000);
        let n = t.add(
            Some(parent),
            if i % 4 == 0 { "div" } else { "span" },
            &[("class", &class)],
        );
        if i % 4 == 0 {
            parents.push(n);
        }
    }
    let mut s = author(&css);
    let _ = s.style_tree(t.el(html), |_| Vec::new());
    for _ in 0..3 {
        let t0 = std::time::Instant::now();
        let a = s.restyle_with_containers(t.el(html), |_| Vec::new(), |_| None, None);
        let t1 = std::time::Instant::now();
        let b = s.restyle_parallel(t.el(html), |_| Vec::new(), |_| None, None);
        let t2 = std::time::Instant::now();
        assert_eq!(a.styles.len(), b.styles.len());
        eprintln!("sequential {:?} parallel {:?}", t1 - t0, t2 - t1);
    }
}

/// html > body > [x-host#h.on > (span.a, b), p] with a shadow tree (scope 1)
/// `div.inner > slot`, `em`; `span.a` is assigned to the slot.
#[test]
fn shadow_trees_scope_rules_and_follow_the_flat_tree() {
    let mut t = Tree::new();
    let html = t.add(None, "html", &[]);
    let body = t.add(Some(html), "body", &[]);
    let host = t.add(Some(body), "x-host", &[("id", "h"), ("class", "on")]);
    let span = t.add(Some(host), "span", &[("class", "a")]);
    let b = t.add(Some(host), "b", &[]);
    let p = t.add(Some(body), "p", &[]);
    let inner = t.add_shadow(host, 1, "div", &[("class", "inner")]);
    let slot = t.add(Some(inner), "slot", &[]);
    let em = t.add_shadow(host, 1, "em", &[]);
    t.assign(span, slot);
    let mut s = Stylist::new(Device::default());
    s.add_stylesheet(
        Origin::Author,
        Arc::new(Stylesheet::parse(
            "body { color: rgb(0, 0, 255) } em, div { font-weight: 900 } \
             #h { width: 10px } :host { width: 99px }",
        )),
    );
    s.add_scoped_stylesheet(
        Origin::Author,
        Arc::new(Stylesheet::parse(
            ":host { display: block; width: 20px; height: 5px } \
             :host(.on) { height: 6px !important } \
             :host-context(body) em { font-style: italic } \
             :host(.off) em { font-weight: 100 } \
             .inner { color: rgb(0, 128, 0) } \
             ::slotted(.a) { font-weight: 700 } ::slotted(b) { font-weight: 300 } \
             span, p { text-decoration-line: underline } \
             :host > em { margin-left: 3px } body em { margin-right: 4px }",
        )),
        1,
    );
    let styles = s.style_tree(t.el(html), |_| Vec::new());
    let get = |i| styles.get(t.el(i)).unwrap();
    // `:host` rules lose to outer rules unless important.
    assert_eq!(get(host).display, Display::Block);
    assert_eq!(
        get(host).width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(10.0))
    );
    assert_eq!(
        get(host).height,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(6.0))
    );
    // Document rules do not reach the shadow tree, shadow rules not the light tree.
    assert_eq!(get(em).font_weight, 400);
    assert_eq!(get(inner).font_weight, 400);
    assert_eq!(get(p).text_decoration_line, TextDecorationLine::default());
    assert_eq!(
        get(span).text_decoration_line,
        TextDecorationLine::default()
    );
    // `:host-context()` and the host as the parent of top-level elements.
    assert_eq!(get(em).font_style, FontStyle::Italic);
    assert_eq!(
        get(em).margin[LEFT],
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(3.0))
    );
    assert_eq!(get(em).margin[RIGHT], ComputedSize::ZERO);
    // Inheritance follows the flat tree: host -> div -> slot -> slotted span.
    assert_eq!(get(em).color, Rgba::new(0, 0, 255, 255));
    assert_eq!(get(slot).color, Rgba::new(0, 128, 0, 255));
    assert_eq!(get(slot).display, Display::Contents);
    assert_eq!(get(span).color, Rgba::new(0, 128, 0, 255));
    assert_eq!(get(span).font_weight, 700);
    // Unassigned light children are not in the flat tree.
    assert!(styles.get(t.el(b)).is_none());
}

#[test]
fn shadow_keyframes_are_tree_scoped_and_star_skips_the_featureless_host() {
    let mut t = Tree::new();
    let html = t.add(None, "html", &[]);
    let body = t.add(Some(html), "body", &[]);
    let host = t.add(Some(body), "x-host", &[]);
    let p = t.add(Some(body), "p", &[]);
    let em = t.add_shadow(host, 1, "em", &[]);
    let i = t.add_shadow(host, 1, "i", &[]);
    let mut s = Stylist::new(Device::default());
    s.add_stylesheet(
        Origin::Author,
        Arc::new(Stylesheet::parse(
            "@keyframes fade { to { color: rgb(0, 0, 255) } }              @keyframes outer { to { color: rgb(0, 128, 0) } }              p { animation: fade .1s forwards }",
        )),
    );
    s.add_scoped_stylesheet(
        Origin::Author,
        Arc::new(Stylesheet::parse(
            "@keyframes fade { to { color: rgb(255, 0, 0) } }              em { animation: fade .1s forwards } i { animation: outer .1s forwards }              * > em { font-weight: 900 } :host > em { font-style: italic }              :is(*) > i { font-weight: 100 }",
        )),
        1,
    );
    let styles = s.style_tree(t.el(html), |_| Vec::new());
    let get = |n| styles.get(t.el(n)).unwrap();
    // Each tree sees its own `fade`; a name the shadow tree lacks resolves outside.
    assert_eq!(get(p).color, Rgba::new(0, 0, 255, 255));
    assert_eq!(get(em).color, Rgba::new(255, 0, 0, 255));
    assert_eq!(get(i).color, Rgba::new(0, 128, 0, 255));
    // `*` alone does not match the featureless host; `:host` does.
    assert_eq!(get(em).font_weight, 400);
    assert_eq!(get(i).font_weight, 400);
    assert_eq!(get(em).font_style, FontStyle::Italic);
}

/// `:host` / `::slotted()` animations find the shadow tree's `@keyframes` (the
/// declaring rule's tree), and `:is(:host)` subjects match the featureless host.
#[test]
fn host_and_slotted_rules_resolve_shadow_keyframes_and_is_host() {
    let mut t = Tree::new();
    let html = t.add(None, "html", &[]);
    let body = t.add(Some(html), "body", &[]);
    let host = t.add(Some(body), "x-host", &[]);
    let span = t.add(Some(host), "span", &[]);
    let div = t.add_shadow(host, 1, "div", &[("class", "a")]);
    let slot = t.add(Some(div), "slot", &[]);
    t.assign(span, slot);
    let mut s = Stylist::new(Device::default());
    s.add_stylesheet(
        Origin::Author,
        Arc::new(Stylesheet::parse(
            "@keyframes doc { to { color: rgb(1, 2, 3) } }",
        )),
    );
    s.add_scoped_stylesheet(
        Origin::Author,
        Arc::new(Stylesheet::parse(
            "@keyframes spin { to { color: rgb(9, 8, 7) } } \
             @keyframes sk { to { color: rgb(4, 5, 6) } } \
             :host { animation: spin 0s forwards } \
             ::slotted(span) { animation: sk 0s forwards } \
             :is(:host) { width: 10px } :where(:host, .a) { height: 7px }",
        )),
        1,
    );
    let styles = s.style_tree(t.el(html), |_| Vec::new());
    let get = |n| styles.get(t.el(n)).unwrap();
    assert_eq!(get(host).color, Rgba::new(9, 8, 7, 255));
    assert_eq!(get(span).color, Rgba::new(4, 5, 6, 255));
    assert_eq!(
        get(host).width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(10.0))
    );
    assert_eq!(
        get(host).height,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(7.0))
    );
    assert_eq!(
        get(div).height,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(7.0))
    );
}

#[test]
fn shadow_selectors_parse() {
    let valid = [
        ":host",
        ":host(.a)",
        ":host(div#x.y)",
        ":host-context(.dark) p",
        "::slotted(span)",
        "slot::slotted(*)",
        ":host(.a) ::slotted(.b)",
        "::slotted(span)::before",
    ];
    for selector in valid {
        let sheet = Stylesheet::parse(&format!("{selector} {{ color: red }}"));
        assert_eq!(sheet.rules.len(), 1, "{selector} parses");
    }
    let invalid = [
        ":host(.a .b)",
        ":host()",
        "::slotted(a b)",
        "::slotted(span) b",
        "::slotted(span)::slotted(b)",
        ":host-context()",
    ];
    for selector in invalid {
        let sheet = Stylesheet::parse(&format!("{selector} {{ color: red }}"));
        assert!(sheet.rules.is_empty(), "{selector} is invalid");
    }
}

/// Runs `f` on a thread with a 2 MB stack, the size of the style and live-page threads.
fn on_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("no panic");
}

/// `open` × n, then `inner`, then `close` × n.
fn nest(open: &str, inner: &str, close: &str, n: usize) -> String {
    format!("{}{inner}{}", open.repeat(n), close.repeat(n))
}

/// cssparser caps block nesting at 75 per parser, which bounds recursion; these
/// also cover what grows with depth on top of that: nested rules copying their
/// parent selectors for each `&` (doubling per level) and selector analyses
/// that visit nested `:is()` arguments more than once (exponential in depth).
#[test]
fn deeply_nested_css_parses_and_styles_quickly_on_a_small_stack() {
    on_small_stack(|| {
        let n = 20_000;
        let sheets = [
            nest("@media all { ", "a { color: red }", " }", n),
            nest("@supports (color: red) { ", "a { color: red }", " }", n),
            nest("@layer { ", "a { color: red }", " }", n),
            nest(
                "@container (min-width: 1px) { ",
                "a { color: red }",
                " }",
                n,
            ),
            nest("a { ", "color: red", " }", n),
            nest("a { @media all { ", "color: red", " } }", n),
            // Each `&` copies the parent selectors: the size doubles per level.
            format!("a, b {{ {} }}", nest("& & { ", "color: red", " }", n)),
            format!(
                "a {{ {} }}",
                nest(":is(&, &) :is(&, &) { ", "color: red", " }", n)
            ),
            format!(".a {{ width: {} }}", nest("calc(", "1px", ")", n)),
            format!(".a {{ width: calc({}) }}", nest("(", "1px", ")", n)),
            format!("{} {{ color: red }}", nest(":not(", "a", ")", n)),
            format!("{} {{ color: red }}", nest(":is(", "a", ")", n)),
            format!(":has({}) {{ color: red }}", nest(":where(", "a", ")", n)),
            format!(
                "@media {} {{ a {{ color: red }} }}",
                nest("not (", "(min-width: 1px)", ")", n)
            ),
            format!(
                "@supports {} {{ a {{ color: red }} }}",
                nest("(", "color: red", ")", n)
            ),
            format!(
                "@supports {} {{ a {{ color: red }} }}",
                nest("not (", "color: red", ")", n)
            ),
            format!(
                ".a {{ color: {} }}",
                nest("light-dark(", "red, blue", ", red)", n)
            ),
            format!(".a {{ width: var(--x, {}) }}", nest("(", "", ")", n)),
            format!(".a {{ --x: {}; width: var(--x) }}", nest("(", "", ")", n)),
            format!(".a {{ --x: {}; }}", nest("[", "", "]", n)),
        ];
        let (t, ids) = sample();
        for (i, css) in sheets.iter().enumerate() {
            let started = std::time::Instant::now();
            // Also spread over parallel-parse parts (sheets of 64 KB and more).
            let css = format!("{}{css}", "b { color: blue }\n".repeat(4000));
            let mut s = author(&css);
            let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
            assert!(styles.get(t.el(ids[2])).is_some());
            let (declarations, _) = parse_style_attribute(&css[css.len() - 2000..]);
            drop(declarations);
            let elapsed = started.elapsed();
            assert!(
                elapsed < std::time::Duration::from_secs(5),
                "case {i}: {elapsed:?}"
            );
        }
        // Shallow nesting still works.
        let sheet = Stylesheet::parse(&nest("@media all { ", "a { color: red }", " }", 20));
        let mut rules = 0;
        sheet.for_each_rule(&Device::default(), |_| rules += 1);
        assert_eq!(rules, 1);
        let mut s = author(&format!(
            "div {{ width: calc({}) }} {} {{ height: 3px }}",
            nest("(", "2px", ")", 40),
            nest(":is(", "div", ")", 40)
        ));
        let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
        let div = styles.get(t.el(ids[2])).unwrap();
        assert_eq!(
            div.width,
            ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(2.0))
        );
        assert_eq!(
            div.height,
            ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(3.0))
        );
    });
}

#[test]
fn var_expansion_is_bounded() {
    // --v(i+1) uses --v(i) ten times: --v10 would be 10^10 times --v0.
    let mut css = String::from(":root { --v0: xxxxxxxxxx;");
    for i in 0..10 {
        css += &format!(" --v{}: {};", i + 1, format!("var(--v{i}) ").repeat(10));
    }
    css += " } div { width: var(--v10, 5px); height: var(--v3, 1px); margin-top: var(--v10) }";
    let (t, ids) = sample();
    let started = std::time::Instant::now();
    let mut s = author(&css);
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let div = styles.get(t.el(ids[2])).unwrap();
    // --v10 is too long, so it is the guaranteed-invalid value and the fallback
    // applies; --v3 (10^4 x's) is valid but no length, so height is initial.
    assert_eq!(
        div.width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(5.0))
    );
    assert_eq!(div.height, ComputedSize::Auto);
    assert_eq!(
        div.margin[TOP],
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(0.0))
    );
    let root = styles.get(t.el(ids[0])).unwrap();
    let sizes = |name: &str| {
        root.custom_properties
            .as_ref()
            .and_then(|c| c.get(name))
            .map(|v| v.len())
    };
    assert!(sizes("--v5").is_some_and(|n| n > 1_000_000));
    assert_eq!(sizes("--v7"), None);
    assert_eq!(sizes("--v10"), None);
}

#[test]
fn huge_and_infinite_lengths_compute_to_finite_values() {
    let (t, ids) = sample();
    let mut s = author(
        "div { width: 1e39px; height: -1e39px; margin-left: 1e30em; padding-top: 1e39%; \
           line-height: 1e39; letter-spacing: 1e39px; flex-grow: 1e39; font-size: 1e39px; \
           min-width: calc(1e39px - 1e39px); max-width: calc(1e39px * 1e39); \
           border-top: 1e39px solid; box-shadow: 0 0 1e39px 1e39px red; aspect-ratio: 1e30 / 1e-30; \
           transform: scale(1e39) rotate(1e39deg) matrix(1e39, 0, 0, 1e39, 1e39, 0) }\n\
         p { font-size: 1e30em; line-height: 1e30; width: 1e30% }",
    );
    let styles = s.style_tree(t.el(ids[0]), |_| Vec::new());
    let max = crate::values::MAX_PX;
    let finite = |v: f32| v.is_finite() && v.abs() <= max;
    let size = |v: ComputedSize| match v {
        ComputedSize::LengthPercentage(lp) => lp.resolve(1e30),
        _ => 0.0,
    };
    for i in [2, 3] {
        let e = styles.get(t.el(ids[i])).unwrap();
        for v in [
            size(e.width),
            size(e.height),
            size(e.min_width),
            size(e.max_width),
            size(e.margin[LEFT]),
            e.padding[TOP].resolve(1e30),
            e.used_line_height(),
            e.letter_spacing,
            e.flex_grow,
            e.font_size,
            e.border_width[TOP],
        ] {
            assert!(finite(v), "{v} in element {i}");
        }
        for shadow in e.box_shadow.iter() {
            assert!([shadow.blur, shadow.spread].into_iter().all(finite));
        }
        if let (_, Some(ratio)) = e.aspect_ratio {
            assert!(finite(ratio) && ratio > 0.0);
        }
        let m = crate::transform::to_matrix(&e.transform, 1e30, 1e30);
        assert!(m.into_iter().all(finite), "{m:?}");
    }
    let div = styles.get(t.el(ids[2])).unwrap();
    assert_eq!(
        div.width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(max))
    );
    assert_eq!(
        div.min_width,
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(0.0))
    );
}
