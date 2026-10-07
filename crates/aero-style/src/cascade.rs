//! The cascade: rule indexing, matching, ordering by origin/importance/
//! specificity/source order, and computed-style production for a tree.
use crate::computed::{ComputeContext, ComputedStyle, compute};
use crate::element::Element;
use crate::properties::{
    AnimationDirection, AnimationFillMode, ContainerType, DeclValue, Declaration, LonghandId,
};
use crate::selector::{MatchContext, PseudoElement, Selector, Simple, Specificity};
use crate::stylesheet::{Device, Diagnostic, Origin, Stylesheet, parse_style_attribute};
use rustc_hash::FxHashMap;
use std::collections::HashMap;
use std::sync::Arc;

/// Cascade level, lowest precedence first (CSS Cascade 5 §6.1; layers are ordered
/// within a level by `IndexedSelector::layer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CascadeLevel {
    UserAgentNormal,
    UserNormal,
    /// Presentational hints (non-CSS attributes) sit just below author rules.
    PresentationalHint,
    AuthorNormal,
    /// Settled values of finished, forward-filling CSS animations.
    Animation,
    AuthorImportant,
    UserImportant,
    UserAgentImportant,
}

impl CascadeLevel {
    fn of(origin: Origin, important: bool) -> Self {
        match (origin, important) {
            (Origin::UserAgent, false) => Self::UserAgentNormal,
            (Origin::User, false) => Self::UserNormal,
            (Origin::Author, false) => Self::AuthorNormal,
            (Origin::Author, true) => Self::AuthorImportant,
            (Origin::User, true) => Self::UserImportant,
            (Origin::UserAgent, true) => Self::UserAgentImportant,
        }
    }
}

/// One selector of one rule, flattened for indexing.
struct IndexedSelector {
    selector: Arc<Selector>,
    origin: Origin,
    /// Global source order across all sheets.
    order: u32,
    /// Cascade layer rank within the origin; unlayered rules rank last.
    layer: u32,
    /// Hashes of ids, classes and tags that ancestors must have for a match.
    ancestor_hashes: [u32; 4],
    /// The `@container` condition the rule depends on.
    container: Option<Arc<crate::stylesheet::ContainerCondition>>,
    declarations: Arc<[Declaration]>,
}

/// A Bloom filter of the ids, classes and tag names of an element's ancestors, used
/// to skip selectors whose ancestor compounds cannot match (as browsers do).
#[derive(Clone, Copy, Default)]
pub(crate) struct AncestorFilter([u64; 4]);

impl AncestorFilter {
    fn insert_hash(&mut self, hash: u32) {
        for bit in [hash & 0xFF, (hash >> 8) & 0xFF] {
            self.0[(bit >> 6) as usize] |= 1 << (bit & 63);
        }
    }
    fn may_contain(&self, hash: u32) -> bool {
        [hash & 0xFF, (hash >> 8) & 0xFF]
            .iter()
            .all(|bit| self.0[(bit >> 6) as usize] & (1 << (bit & 63)) != 0)
    }
    /// This filter plus `element`'s own keys, for its children.
    fn with_element<E: Element>(mut self, element: E, quirks: bool) -> Self {
        // Type selectors match case-insensitively (SVG keeps camelCase names).
        self.insert_hash(key_hash(b't', &element.local_name().to_ascii_lowercase()));
        if let Some(id) = element.id() {
            self.insert_hash(key_hash(b'#', &fold(id, quirks)));
        }
        if let Some(classes) = element.attr("class") {
            for class in classes.split_ascii_whitespace() {
                self.insert_hash(key_hash(b'.', &fold(class, quirks)));
            }
        }
        self
    }
}

/// Recently styled elements whose computed style a later sibling may reuse (the style
/// sharing cache of Blink/Gecko/WebKit). Siblings with the same tag, id, classes and
/// presentational hints, no `style` attribute, and equal results for every
/// revalidation selector match exactly the same rules, so they get the same style
/// without matching or computing. Most recently inserted last.
struct SharingCache<E: Element> {
    entries: Vec<SharingEntry<E>>,
}

struct SharingEntry<E: Element> {
    parent: E,
    element: E,
    hints: PresentationalHints,
    style: Arc<ComputedStyle>,
    /// `::before` and `::after` styles.
    pseudos: Pseudos,
    /// Computed the first time a sibling passes the cheap checks.
    revalidation: std::cell::OnceCell<Vec<usize>>,
}

/// An element's `::before` and `::after` styles, when they generate boxes.
type Pseudos = [Option<Arc<ComputedStyle>>; 2];
const PSEUDOS: [PseudoElement; 2] = [PseudoElement::Before, PseudoElement::After];

impl<E: Element> Default for SharingCache<E> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

/// Entries kept; also bounds the revalidation work per miss.
const SHARING_CACHE_SIZE: usize = 16;

impl<E: Element> SharingCache<E> {
    fn shareable(element: E) -> Option<E> {
        if element.is_document_element()
            || element.style_attribute().is_some()
            || element.inline_declarations().is_some()
        {
            return None;
        }
        element.parent_element()
    }

    /// A cached sibling whose styles `element` can take.
    fn find(
        &self,
        element: E,
        hints: &[Declaration],
        revalidation_set: impl Fn(E) -> Vec<usize>,
    ) -> Option<&SharingEntry<E>> {
        let parent = Self::shareable(element)?;
        let (name, id, class) = (element.local_name(), element.id(), element.attr("class"));
        let state = element.state();
        let own = std::cell::OnceCell::new();
        self.entries.iter().rev().find(|c| {
            c.parent == parent
                && c.element.local_name() == name
                && c.element.id() == id
                && c.element.attr("class") == class
                && c.element.state() == state
                && *c.hints == *hints
                && *c.revalidation.get_or_init(|| revalidation_set(c.element))
                    == *own.get_or_init(|| revalidation_set(element))
        })
    }

    fn insert(
        &mut self,
        element: E,
        hints: PresentationalHints,
        style: &Arc<ComputedStyle>,
        pseudos: &Pseudos,
    ) {
        let Some(parent) = Self::shareable(element) else {
            return;
        };
        if self.entries.len() >= SHARING_CACHE_SIZE {
            self.entries.remove(0);
        }
        self.entries.push(SharingEntry {
            parent,
            element,
            hints,
            style: style.clone(),
            pseudos: pseudos.clone(),
            revalidation: std::cell::OnceCell::new(),
        });
    }
}

/// Elements per parallel styling task (siblings and cousins, which also keeps the
/// sharing cache useful within a task).
const WORK_UNIT: usize = 16;

/// An element waiting to be styled, with what its parent hands down.
struct Pending<E: Element> {
    element: E,
    parent: Arc<ComputedStyle>,
    /// Ancestor Bloom filter, including the parent.
    filter: AncestorFilter,
    /// Query containers around the element.
    containers: Arc<[ContainerInfo]>,
}

impl<E: Element> Pending<E> {
    fn sibling(&self, element: E) -> Self {
        Self {
            element,
            parent: self.parent.clone(),
            filter: self.filter,
            containers: self.containers.clone(),
        }
    }
}

/// Styles computed for part of a tree.
struct Styled<E: Element> {
    styles: Vec<(E, Arc<ComputedStyle>)>,
    pseudos: Vec<((E, PseudoElement), Arc<ComputedStyle>)>,
    diagnostics: Vec<Diagnostic>,
}

impl<E: Element> Default for Styled<E> {
    fn default() -> Self {
        Self {
            styles: Vec::new(),
            pseudos: Vec::new(),
            diagnostics: Vec::new(),
        }
    }
}

impl<E: Element> Styled<E> {
    fn push(&mut self, element: E, style: Arc<ComputedStyle>, pseudos: &Pseudos) {
        for (pseudo, p) in PSEUDOS.into_iter().zip(pseudos) {
            if let Some(p) = p {
                self.pseudos.push(((element, pseudo), p.clone()));
            }
        }
        self.styles.push((element, style));
    }

    fn concat(parts: Vec<Self>) -> Self {
        let mut all = Self::default();
        for part in parts {
            all.styles.extend(part.styles);
            all.pseudos.extend(part.pseudos);
            all.diagnostics.extend(part.diagnostics);
        }
        all
    }

    /// Reused styles keep their diagnostics; recomputed ones would repeat them.
    fn into_tree(self, previous: Option<&StyleTree<E>>) -> StyleTree<E> {
        let mut styles = FxHashMap::default();
        styles.reserve(self.styles.len());
        styles.extend(self.styles);
        StyleTree {
            styles,
            pseudo_styles: self.pseudos.into_iter().collect(),
            diagnostics: match previous {
                Some(p) => p.diagnostics.clone(),
                None => self.diagnostics,
            },
        }
    }
}

/// What every element of one style traversal shares.
struct Traversal<'t, E: Element, H, C> {
    stylist: &'t Stylist,
    hints: &'t H,
    container_size: &'t C,
    previous: Option<&'t StyleTree<E>>,
    root_font_size: f32,
}

impl<'t, E, H, C> Traversal<'t, E, H, C>
where
    E: Element,
    H: Fn(E) -> PresentationalHints,
    C: Fn(E) -> Option<(f32, f32)>,
{
    /// Styles `root` into `out` and returns the traversal with its first child.
    fn start(
        stylist: &'t Stylist,
        root: E,
        hints: &'t H,
        container_size: &'t C,
        previous: Option<&'t StyleTree<E>>,
        out: &mut Styled<E>,
    ) -> Option<(Self, Pending<E>)> {
        let mut traversal = Self {
            stylist,
            hints,
            container_size,
            previous,
            root_font_size: 0.,
        };
        let filter = stylist.ancestors_filter(root);
        let no_containers: Arc<[ContainerInfo]> = Arc::from([]);
        let scope = MatchScope {
            filter: Some(&filter),
            containers: &no_containers,
        };
        let (style, pseudos) = match traversal.reuse(root) {
            Some(reused) => reused,
            None => {
                let style = Arc::new(stylist.cascade_element(
                    root,
                    ComputedStyle::initial_ref(),
                    None,
                    true,
                    &hints(root),
                    &mut out.diagnostics,
                    scope,
                ));
                let pseudos = stylist.style_pseudos(root, &style, style.font_size, scope);
                (style, pseudos)
            }
        };
        traversal.root_font_size = style.font_size;
        out.push(root, style.clone(), &pseudos);
        let root = Pending {
            element: root,
            parent: style.clone(),
            filter,
            containers: no_containers,
        };
        let first = traversal.first_child(&root, &style)?;
        Some((traversal, first))
    }

    /// Styles from the previous tree, for elements outside every query container.
    fn reuse(&self, element: E) -> Option<(Arc<ComputedStyle>, Pseudos)> {
        let previous = self.previous?;
        let style = previous.styles.get(&element)?.clone();
        let pseudos = PSEUDOS.map(|p| previous.pseudo_styles.get(&(element, p)).cloned());
        Some((style, pseudos))
    }

    /// The first child of `pending` (styled `style`), with what it inherits.
    fn first_child(&self, pending: &Pending<E>, style: &Arc<ComputedStyle>) -> Option<Pending<E>> {
        let child = pending.element.first_child_element()?;
        // Containers around the children: the element's own if it is one, plus outer ones.
        let containers = if style.container_type == ContainerType::Normal {
            pending.containers.clone()
        } else {
            let mut chain = pending.containers.to_vec();
            chain.push(ContainerInfo {
                names: style.container_name.clone(),
                size: (self.container_size)(pending.element),
            });
            Arc::from(chain)
        };
        Some(Pending {
            element: child,
            parent: style.clone(),
            filter: pending
                .filter
                .with_element(pending.element, self.stylist.quirks_mode),
            containers,
        })
    }

    /// Styles one element: reused from the previous tree, shared from a sibling, or
    /// cascaded. Records it (and its pseudo-elements) in `out`.
    fn style_one(
        &self,
        pending: &Pending<E>,
        sharing: &mut SharingCache<E>,
        out: &mut Styled<E>,
    ) -> Arc<ComputedStyle> {
        let element = pending.element;
        let stylist = self.stylist;
        let scope = MatchScope {
            filter: Some(&pending.filter),
            containers: &pending.containers,
        };
        let reused = if pending.containers.is_empty() {
            self.reuse(element)
        } else {
            None
        };
        let (style, pseudos) = match reused {
            Some(reused) => reused,
            None => {
                let hints = (self.hints)(element);
                let shared = stylist
                    .share_styles
                    .then(|| sharing.find(element, &hints, |e| stylist.revalidation_set(e, scope)))
                    .flatten()
                    .map(|c| (c.style.clone(), c.pseudos.clone()));
                match shared {
                    Some(shared) => shared,
                    None => {
                        let mut scratch = Vec::new();
                        let diagnostics = if self.previous.is_some() {
                            &mut scratch
                        } else {
                            &mut out.diagnostics
                        };
                        let style = Arc::new(stylist.cascade_element(
                            element,
                            &pending.parent,
                            Some(self.root_font_size),
                            false,
                            &hints,
                            diagnostics,
                            scope,
                        ));
                        let pseudos =
                            stylist.style_pseudos(element, &style, self.root_font_size, scope);
                        sharing.insert(element, hints, &style, &pseudos);
                        (style, pseudos)
                    }
                }
            }
        };
        out.push(element, style.clone(), &pseudos);
        style
    }
}

impl<'t, E, H, C> Traversal<'t, E, H, C>
where
    E: Element + Send + Sync,
    H: Fn(E) -> PresentationalHints + Sync,
    C: Fn(E) -> Option<(f32, f32)> + Sync,
{
    /// Spawns a task per [`WORK_UNIT`] of `level`.
    fn spawn_units<'s>(
        &'s self,
        scope: &rayon::Scope<'s>,
        mut level: Vec<Pending<E>>,
        results: &'s std::sync::Mutex<Vec<Styled<E>>>,
    ) {
        while !level.is_empty() {
            let unit: Vec<Pending<E>> = level.drain(..level.len().min(WORK_UNIT)).collect();
            scope.spawn(move |scope| self.style_unit(scope, unit, results));
        }
    }

    /// Styles a unit of elements, then spawns units for all their children.
    fn style_unit<'s>(
        &'s self,
        scope: &rayon::Scope<'s>,
        unit: Vec<Pending<E>>,
        results: &'s std::sync::Mutex<Vec<Styled<E>>>,
    ) {
        let mut out = Styled::default();
        let mut sharing = SharingCache::default();
        let mut children = Vec::new();
        for pending in &unit {
            let style = self.style_one(pending, &mut sharing, &mut out);
            let mut next = self.first_child(pending, &style);
            while let Some(child) = next {
                next = child
                    .element
                    .next_sibling_element()
                    .map(|e| child.sibling(e));
                children.push(child);
            }
        }
        if let Ok(mut results) = results.lock() {
            results.push(out);
        }
        self.spawn_units(scope, children, results);
    }
}

/// A query container around the element being styled.
#[derive(Clone)]
pub(crate) struct ContainerInfo {
    names: Arc<[Arc<str>]>,
    /// Content-box size from layout, if known.
    size: Option<(f32, f32)>,
}

/// What matching knows about an element's ancestors.
#[derive(Clone, Copy, Default)]
pub(crate) struct MatchScope<'s> {
    filter: Option<&'s AncestorFilter>,
    containers: &'s [ContainerInfo],
}

/// Quirks mode matches ids and classes ASCII case-insensitively, so hash them folded.
fn fold(s: &str, quirks: bool) -> std::borrow::Cow<'_, str> {
    if quirks {
        s.to_ascii_lowercase().into()
    } else {
        s.into()
    }
}

/// FNV-1a over a kind byte and the key; never 0 (0 marks an unused slot).
fn key_hash(kind: u8, key: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in std::iter::once(kind).chain(key.bytes()) {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h.max(1)
}

/// Up to four ancestor keys a selector requires: ids, classes and tags of compounds
/// reached from the subject through child/descendant combinators only.
fn ancestor_hashes(selector: &Selector, quirks: bool) -> [u32; 4] {
    use crate::selector::Combinator;
    let mut out = [0u32; 4];
    let mut n = 0;
    for pair in selector.compounds.windows(2) {
        // `pair[0].combinator` links pair[0] to pair[1] (its left neighbour).
        if !matches!(
            pair[0].combinator,
            Some(Combinator::Child | Combinator::Descendant)
        ) {
            break;
        }
        for simple in &pair[1].simples {
            let hash = match simple {
                Simple::Id(id) => key_hash(b'#', &fold(id, quirks)),
                Simple::Class(c) => key_hash(b'.', &fold(c, quirks)),
                Simple::Type(t) => key_hash(b't', &t.to_ascii_lowercase()),
                _ => continue,
            };
            if n < 4 {
                out[n] = hash;
                n += 1;
            }
        }
    }
    out
}

/// Ranks of an origin's cascade layers (CSS Cascade 5 §6.4): layers in order of first
/// declaration across the origin's sheets, a layer's sublayers before its own rules,
/// and unlayered rules (`None`) after all layers.
fn layer_ranks<'s>(sheets: impl Iterator<Item = &'s Stylesheet>) -> HashMap<Arc<str>, u32> {
    // Each layer's position path: indices among its siblings, by first declaration.
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut paths: Vec<(Arc<str>, Vec<u32>)> = Vec::new();
    for sheet in sheets {
        for name in &sheet.layer_order {
            if paths.iter().any(|(n, _)| n == name) {
                continue;
            }
            let (parent, _) = name.rsplit_once('.').unwrap_or(("", name));
            let siblings = children.entry(parent.to_owned()).or_default();
            siblings.push(name.to_string());
            let mut path = paths
                .iter()
                .find(|(n, _)| **n == *parent)
                .map(|(_, p)| p.clone())
                .unwrap_or_default();
            path.push(siblings.len() as u32 - 1);
            paths.push((name.clone(), path));
        }
    }
    // A layer's own rules follow its sublayers: compare paths ending in a maximal index.
    let mut keyed: Vec<(Vec<u32>, Arc<str>)> = paths
        .into_iter()
        .map(|(name, mut path)| {
            path.push(u32::MAX);
            (path, name)
        })
        .collect();
    keyed.sort();
    keyed
        .into_iter()
        .enumerate()
        .map(|(rank, (_, name))| (name, rank as u32))
        .collect()
}

/// The rank of unlayered rules: after every layer.
const UNLAYERED: u32 = u32::MAX - 1;

#[derive(Default)]
struct RuleIndex {
    by_id: FxHashMap<String, Vec<usize>>,
    by_class: FxHashMap<String, Vec<usize>>,
    by_tag: FxHashMap<String, Vec<usize>>,
    /// Subjects that require an attribute (`[data-x]`, `[type=text]`), by its name.
    by_attr: FxHashMap<String, Vec<usize>>,
    /// Subjects that only match the document element (`:root`).
    root: Vec<usize>,
    universal: Vec<usize>,
}

impl RuleIndex {
    /// Indices of the selectors in buckets `element` can match, each once (in no
    /// particular order: matches are sorted by cascade order afterwards).
    fn candidates<E: Element>(&self, element: E, out: &mut Vec<usize>) {
        if self.is_empty() {
            return;
        }
        let start = out.len();
        let mut buckets = 0;
        let mut add = |list: &Vec<usize>| {
            out.extend(list);
            buckets += 1;
        };
        if let Some(id) = element.id()
            && let Some(list) = self.by_id.get(id)
        {
            add(list);
        }
        if let Some(class_attr) = element.attr("class") {
            for class in class_attr.split_ascii_whitespace() {
                if let Some(list) = self.by_class.get(class) {
                    add(list);
                }
            }
        }
        if let Some(list) = self.by_tag.get(element.local_name()) {
            add(list);
        }
        if !self.by_attr.is_empty() {
            element.for_each_attr_name(&mut |name| {
                if let Some(list) = self.by_attr.get(name) {
                    add(list);
                }
            });
        }
        if element.is_document_element() {
            add(&self.root);
        }
        // A selector can sit in several keyed buckets (`:is()` alternatives, a repeated
        // class); universal selectors are in no other bucket.
        if buckets > 1 {
            out[start..].sort_unstable();
            let mut previous = None;
            let mut keep = start;
            for i in start..out.len() {
                if previous != Some(out[i]) {
                    previous = Some(out[i]);
                    out[keep] = out[i];
                    keep += 1;
                }
            }
            out.truncate(keep);
        }
        out.extend(&self.universal);
    }

    fn insert(&mut self, key: IndexKey, i: usize) {
        match key {
            IndexKey::Id(id) => self.by_id.entry(id).or_default().push(i),
            IndexKey::Class(c) => self.by_class.entry(c).or_default().push(i),
            IndexKey::Tag(t) => self.by_tag.entry(t).or_default().push(i),
            IndexKey::Attr(a) => self.by_attr.entry(a).or_default().push(i),
            IndexKey::Root => self.root.push(i),
            IndexKey::Universal => self.universal.push(i),
        }
    }

    fn is_empty(&self) -> bool {
        self.by_id.is_empty()
            && self.by_class.is_empty()
            && self.by_tag.is_empty()
            && self.by_attr.is_empty()
            && self.root.is_empty()
            && self.universal.is_empty()
    }
}

/// Slot in `Stylist::index` for rules whose subject is `pseudo` (`None` for unrendered
/// pseudo-elements, whose rules never apply and are not indexed).
fn pseudo_slot(pseudo: Option<PseudoElement>) -> Option<usize> {
    match pseudo {
        None => Some(0),
        Some(PseudoElement::Before) => Some(1),
        Some(PseudoElement::After) => Some(2),
        Some(PseudoElement::Marker) => Some(3),
        Some(PseudoElement::Unrendered) => None,
    }
}

/// The rules of a sheet set flattened and indexed for one device and quirks mode.
/// Immutable once built and shared: re-renders with the same sheets reuse it.
#[derive(Default)]
struct RuleData {
    /// Author `@keyframes` by name (the last definition wins).
    keyframes: FxHashMap<String, Arc<crate::stylesheet::Keyframes>>,
    selectors: Vec<IndexedSelector>,
    /// Rules by subject pseudo-element (see [`pseudo_slot`]), so element and
    /// `::before`/`::after` matching only visit their own rules.
    index: [RuleIndex; 4],
    /// Selectors of any slot that style sharing must re-check (see
    /// [`Selector::needs_revalidation`]), bucketed like the rules.
    revalidation: RuleIndex,
}

/// What a [`RuleData`] was built from. Sheets compare by identity; holding them keeps
/// the pointers from being reused while the entry lives.
struct RuleDataKey {
    sheets: Vec<(Origin, Arc<Stylesheet>)>,
    device: Device,
    quirks: bool,
}

impl RuleDataKey {
    fn matches(&self, sheets: &[(Origin, Arc<Stylesheet>)], device: &Device, quirks: bool) -> bool {
        self.quirks == quirks
            && self.device == *device
            && self.sheets.len() == sheets.len()
            && self
                .sheets
                .iter()
                .zip(sheets)
                .all(|((o1, s1), (o2, s2))| o1 == o2 && Arc::ptr_eq(s1, s2))
    }
}

/// Recently built rule data, most recent last. A renderer restyles the same document
/// (same parsed sheets) on every script turn, scroll-independent resize and
/// container-query pass, so indexing tens of thousands of selectors happens once.
const RULE_CACHE_SIZE: usize = 4;
thread_local! {
    static RULE_CACHE: std::cell::RefCell<Vec<(RuleDataKey, Arc<RuleData>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Holds stylesheets and a device, and computes styles for element trees.
pub struct Stylist {
    sheets: Vec<(Origin, Arc<Stylesheet>)>,
    device: Device,
    /// Built lazily from `sheets` (see [`Stylist::rebuild`]).
    rules: Arc<RuleData>,
    dirty: bool,
    pub quirks_mode: bool,
    /// `quirks_mode` when the index was built (ancestor hashes depend on it).
    built_quirks: bool,
    /// Style sharing between siblings (off only in tests that compare against it).
    pub(crate) share_styles: bool,
}

/// Computed styles for every element in a tree, plus diagnostics.
pub struct StyleTree<E: Element> {
    /// Shared: siblings that share a style, and restyles that reuse one, hold the
    /// same allocation.
    pub styles: FxHashMap<E, Arc<ComputedStyle>>,
    /// `::before`/`::after` styles for elements that have a matching rule.
    pub pseudo_styles: FxHashMap<(E, PseudoElement), Arc<ComputedStyle>>,
    pub diagnostics: Vec<Diagnostic>,
}

impl<E: Element> StyleTree<E> {
    pub fn get(&self, element: E) -> Option<&ComputedStyle> {
        self.styles.get(&element).map(|s| &**s)
    }
}

/// A presentational hint: a declaration derived from a non-CSS attribute such as `bgcolor`.
pub type PresentationalHints = Vec<Declaration>;

impl Stylist {
    pub fn new(device: Device) -> Self {
        let mut stylist = Self {
            sheets: Vec::new(),
            device,
            rules: Default::default(),
            dirty: true,
            quirks_mode: false,
            built_quirks: false,
            share_styles: true,
        };
        stylist.add_stylesheet(Origin::UserAgent, crate::ua_stylesheet());
        stylist
    }

    /// A stylist without the default UA sheet, for tests.
    pub fn empty(device: Device) -> Self {
        Self {
            sheets: Vec::new(),
            device,
            rules: Default::default(),
            dirty: true,
            quirks_mode: false,
            built_quirks: false,
            share_styles: true,
        }
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    pub fn set_device(&mut self, device: Device) {
        if device != self.device {
            self.device = device;
            self.dirty = true;
        }
    }

    pub fn add_stylesheet(&mut self, origin: Origin, sheet: Arc<Stylesheet>) {
        self.sheets.push((origin, sheet));
        self.dirty = true;
    }

    pub fn clear_author_sheets(&mut self) {
        self.sheets.retain(|(o, _)| *o != Origin::Author);
        self.dirty = true;
    }

    pub fn stylesheets(&self) -> impl Iterator<Item = &(Origin, Arc<Stylesheet>)> {
        self.sheets.iter()
    }

    fn rebuild(&mut self) {
        if !self.dirty && self.built_quirks == self.quirks_mode {
            return;
        }
        let quirks = self.quirks_mode;
        self.built_quirks = quirks;
        self.dirty = false;
        let cached = RULE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let hit = cache
                .iter()
                .position(|(key, _)| key.matches(&self.sheets, &self.device, quirks))?;
            let entry = cache.remove(hit);
            let rules = entry.1.clone();
            cache.push(entry);
            Some(rules)
        });
        if let Some(rules) = cached {
            self.rules = rules;
            return;
        }
        self.rules = Arc::new(RuleData::build(&self.sheets, &self.device, quirks));
        RULE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= RULE_CACHE_SIZE {
                cache.remove(0);
            }
            let key = RuleDataKey {
                sheets: self.sheets.clone(),
                device: self.device,
                quirks,
            };
            cache.push((key, self.rules.clone()));
        });
    }

    /// Computes styles for `root` and all its descendant elements.
    /// `hints` supplies presentational hints per element (may return empty).
    pub fn style_tree<E: Element>(
        &mut self,
        root: E,
        hints: impl Fn(E) -> PresentationalHints,
    ) -> StyleTree<E> {
        self.style_tree_with_containers(root, hints, |_| None)
    }

    /// Like `style_tree`; `container_size` gives the content-box size of query
    /// containers (from a previous layout) so `@container` rules can match.
    pub fn style_tree_with_containers<E: Element>(
        &mut self,
        root: E,
        hints: impl Fn(E) -> PresentationalHints,
        container_size: impl Fn(E) -> Option<(f32, f32)>,
    ) -> StyleTree<E> {
        self.restyle_with_containers(root, hints, container_size, None)
    }

    /// Like [`Self::style_tree_with_containers`], reusing `previous` styles (of the same
    /// document and sheets) for elements outside every query container: only
    /// container descendants can match `@container` rules or inherit from one that does.
    pub fn restyle_with_containers<E: Element>(
        &mut self,
        root: E,
        hints: impl Fn(E) -> PresentationalHints,
        container_size: impl Fn(E) -> Option<(f32, f32)>,
        previous: Option<&StyleTree<E>>,
    ) -> StyleTree<E> {
        self.rebuild();
        let mut out = Styled::default();
        let Some((traversal, first)) =
            Traversal::start(self, root, &hints, &container_size, previous, &mut out)
        else {
            return out.into_tree(previous);
        };
        // Iterative preorder walk, so deep documents need no deep native stack.
        let mut sharing = SharingCache::default();
        let mut stack = vec![first];
        while let Some(pending) = stack.pop() {
            if let Some(next) = pending.element.next_sibling_element() {
                stack.push(pending.sibling(next));
            }
            let style = traversal.style_one(&pending, &mut sharing, &mut out);
            if let Some(child) = traversal.first_child(&pending, &style) {
                stack.push(child);
            }
        }
        out.into_tree(previous)
    }

    /// [`Self::restyle_with_containers`] on a thread pool (Stylo-style): siblings and
    /// cousins are styled in work units of [`WORK_UNIT`] elements, each unit spawning
    /// units for the next level, so independent subtrees style concurrently. Tasks
    /// are heap-allocated by `rayon::scope`, so deep documents do not deepen stacks.
    /// The result equals the sequential traversal's.
    pub fn restyle_parallel<E: Element + Send + Sync>(
        &mut self,
        root: E,
        hints: impl Fn(E) -> PresentationalHints + Sync,
        container_size: impl Fn(E) -> Option<(f32, f32)> + Sync,
        previous: Option<&StyleTree<E>>,
    ) -> StyleTree<E> {
        self.rebuild();
        let mut out = Styled::default();
        let Some((traversal, first)) =
            Traversal::start(self, root, &hints, &container_size, previous, &mut out)
        else {
            return out.into_tree(previous);
        };
        let mut level = Vec::new();
        let mut next = Some(first);
        while let Some(pending) = next {
            next = pending
                .element
                .next_sibling_element()
                .map(|e| pending.sibling(e));
            level.push(pending);
        }
        let results = std::sync::Mutex::new(vec![out]);
        rayon::scope(|scope| traversal.spawn_units(scope, level, &results));
        let parts = results.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut styled = Styled::concat(parts);
        // Units finish in any order; keep diagnostics deterministic.
        styled
            .diagnostics
            .sort_by(|a, b| (a.line, a.column, &a.message).cmp(&(b.line, b.column, &b.message)));
        styled.into_tree(previous)
    }

    /// Whether some `@container` condition would hold for a container with these
    /// names and content-box size (used to skip restyling when none can apply).
    pub fn container_condition_holds(&mut self, names: &[Arc<str>], size: (f32, f32)) -> bool {
        self.rebuild();
        let info = [ContainerInfo {
            names: names.into(),
            size: Some(size),
        }];
        let mut seen: Vec<*const crate::stylesheet::ContainerCondition> = Vec::new();
        self.rules
            .selectors
            .iter()
            .filter_map(|e| e.container.as_ref())
            .any(|c| {
                let ptr = Arc::as_ptr(c);
                if seen.contains(&ptr) {
                    return false;
                }
                seen.push(ptr);
                self.container_matches(c, &info)
            })
    }

    /// Whether the nearest container named by `condition` (any container if unnamed)
    /// has a known size that satisfies it, evaluated like a media query.
    fn container_matches(
        &self,
        condition: &crate::stylesheet::ContainerCondition,
        containers: &[ContainerInfo],
    ) -> bool {
        let Some(container) = containers.iter().rev().find(|c| {
            condition
                .name
                .as_deref()
                .is_none_or(|n| c.names.iter().any(|m| **m == *n))
        }) else {
            return false;
        };
        container.size.is_some_and(|(width, height)| {
            condition.query.matches(&Device {
                viewport_width: width,
                viewport_height: height,
                ..self.device
            })
        })
    }

    /// The ancestor filter of `element`, from its actual ancestors.
    /// The revalidation selectors (any slot) that `element` matches, sorted. Siblings
    /// with equal tag, id and classes match the same other rules, so equal sets mean
    /// equal styles. Ancestor filtering and container conditions are the same for
    /// siblings; they only skip work here.
    fn revalidation_set<E: Element>(&self, element: E, scope: MatchScope<'_>) -> Vec<usize> {
        let cx = MatchContext {
            quirks: self.quirks_mode,
        };
        let mut candidates = Vec::new();
        self.rules.revalidation.candidates(element, &mut candidates);
        candidates.retain(|&i| {
            let entry = &self.rules.selectors[i];
            !entry
                .container
                .as_ref()
                .is_some_and(|c| !self.container_matches(c, scope.containers))
                && !scope.filter.is_some_and(|f| {
                    entry
                        .ancestor_hashes
                        .iter()
                        .any(|&h| h != 0 && !f.may_contain(h))
                })
                && entry.selector.matches(element, &cx)
        });
        candidates.sort_unstable();
        candidates
    }

    fn ancestors_filter<E: Element>(&self, element: E) -> AncestorFilter {
        let mut filter = AncestorFilter::default();
        let mut ancestor = element.parent_element();
        while let Some(a) = ancestor {
            filter = filter.with_element(a, self.quirks_mode);
            ancestor = a.parent_element();
        }
        filter
    }

    fn style_pseudos<E: Element>(
        &self,
        element: E,
        style: &ComputedStyle,
        root_font_size: f32,
        scope: MatchScope<'_>,
    ) -> Pseudos {
        PSEUDOS.map(|pseudo| {
            let matched = self.matching_declarations(element, Some(pseudo), None, &[], scope);
            // Without a `content` declaration the pseudo-element has no box (CSS
            // Pseudo §2.1); `*::before { box-sizing: … }` rules match everywhere.
            if !matched
                .iter()
                .any(|m| m.declaration.id == LonghandId::Content)
            {
                return None;
            }
            let pseudo_style = self.compute_from_matches(&matched, style, root_font_size, false);
            matches!(*pseudo_style.content, crate::Content::Items(_))
                .then(|| Arc::new(pseudo_style))
        })
    }

    /// Styles a single element given its parent's computed style.
    pub fn style_element<E: Element>(
        &mut self,
        element: E,
        parent: Option<&ComputedStyle>,
        root_font_size: Option<f32>,
    ) -> ComputedStyle {
        self.rebuild();
        let initial = ComputedStyle::initial();
        let mut diagnostics = Vec::new();
        self.cascade_element(
            element,
            parent.unwrap_or(&initial),
            root_font_size,
            parent.is_none(),
            &[],
            &mut diagnostics,
            MatchScope::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn cascade_element<E: Element>(
        &self,
        element: E,
        parent: &ComputedStyle,
        root_font_size: Option<f32>,
        is_root: bool,
        hints: &[Declaration],
        diagnostics: &mut Vec<Diagnostic>,
        scope: MatchScope<'_>,
    ) -> ComputedStyle {
        let inline = element
            .inline_declarations()
            .map(|decls| decls.to_vec())
            .or_else(|| {
                element.style_attribute().map(|text| {
                    let (decls, diags) = parse_style_attribute(text);
                    diagnostics.extend(diags);
                    decls
                })
            });
        let matched = self.matching_declarations(element, None, inline.as_deref(), hints, scope);
        let root_font_size = root_font_size.unwrap_or(parent.font_size);
        let style = self.compute_from_matches(&matched, parent, root_font_size, is_root);
        if style.animation_name.is_empty() || self.rules.keyframes.is_empty() {
            return style;
        }
        // Finished animations that fill forwards keep their final keyframe's values.
        let mut matched = matched;
        let before = matched.len();
        for (i, name) in style.animation_name.iter().enumerate() {
            let cycle = |len: usize| i % len.max(1);
            let fill = style.animation_fill_mode[cycle(style.animation_fill_mode.len())];
            let count =
                style.animation_iteration_count[cycle(style.animation_iteration_count.len())];
            let direction = style.animation_direction[cycle(style.animation_direction.len())];
            let (Some(count), AnimationFillMode::Forwards | AnimationFillMode::Both) =
                (count, fill)
            else {
                continue;
            };
            let Some(keyframes) = self.rules.keyframes.get(&**name) else {
                continue;
            };
            let odd_cycles = (count.ceil() as i64).max(1) % 2 == 1;
            let ends_at_to = match direction {
                AnimationDirection::Normal => true,
                AnimationDirection::Reverse => false,
                AnimationDirection::Alternate => odd_cycles,
                AnimationDirection::AlternateReverse => !odd_cycles,
            };
            let offset = if ends_at_to { 1. } else { 0. };
            for (_, declarations) in keyframes.frames.iter().filter(|(o, _)| *o == offset) {
                for declaration in declarations {
                    matched.push(Matched {
                        level: CascadeLevel::Animation,
                        layer: 0,
                        specificity: Specificity::default(),
                        order: (matched.len() - before) as u32,
                        declaration,
                    });
                }
            }
        }
        if matched.len() == before {
            return style;
        }
        matched.sort_by_key(|m| (m.level, m.layer, m.specificity, m.order));
        self.compute_from_matches(&matched, parent, root_font_size, is_root)
    }

    fn compute_from_matches(
        &self,
        matched: &[Matched<'_>],
        parent: &ComputedStyle,
        root_font_size: f32,
        is_root: bool,
    ) -> ComputedStyle {
        let mut winners: [Option<&DeclValue>; LonghandId::COUNT] = [None; LonghandId::COUNT];
        let mut customs = Vec::new();
        // Inline-axis logical properties need the element's own direction first.
        let rtl = match matched
            .iter()
            .rev()
            .find(|m| m.declaration.id == LonghandId::Direction)
            .map(|m| &m.declaration.value)
        {
            Some(DeclValue::Value(v)) => match **v {
                crate::properties::Value::Direction(d) => d == crate::properties::Direction::Rtl,
                _ => parent.direction == crate::properties::Direction::Rtl,
            },
            Some(DeclValue::Wide(crate::properties::CssWide::Initial)) => false,
            _ => parent.direction == crate::properties::Direction::Rtl,
        };
        // `matched` is sorted ascending by precedence, so later entries win.
        for m in matched {
            if m.declaration.id == LonghandId::Custom {
                customs.push(&m.declaration.value);
            } else {
                let id = if rtl && m.declaration.flip_in_rtl {
                    m.declaration.id.mirrored()
                } else {
                    m.declaration.id
                };
                winners[id as usize] = Some(&m.declaration.value);
            }
        }
        compute(
            &winners,
            &customs,
            parent,
            ComputeContext {
                root_font_size,
                viewport_width: self.device.viewport_width,
                viewport_height: self.device.viewport_height,
                is_root,
            },
        )
    }

    /// All declarations applying to `element`, sorted by ascending precedence.
    fn matching_declarations<'a, E: Element>(
        &'a self,
        element: E,
        pseudo: Option<PseudoElement>,
        inline: Option<&'a [Declaration]>,
        hints: &'a [Declaration],
        scope: MatchScope<'_>,
    ) -> Vec<Matched<'a>> {
        let cx = MatchContext {
            quirks: self.quirks_mode,
        };
        let mut candidates: Vec<usize> = Vec::new();
        // Without an index (no rule has this subject), inline styles and hints still apply.
        if let Some(slot) = pseudo_slot(pseudo) {
            self.rules.index[slot].candidates(element, &mut candidates);
        }

        let mut matched = Vec::new();
        for &i in &candidates {
            let entry = &self.rules.selectors[i];
            if entry.selector.pseudo_element != pseudo
                || entry
                    .container
                    .as_ref()
                    .is_some_and(|c| !self.container_matches(c, scope.containers))
                || scope.filter.is_some_and(|f| {
                    entry
                        .ancestor_hashes
                        .iter()
                        .any(|&h| h != 0 && !f.may_contain(h))
                })
                || !entry.selector.matches(element, &cx)
            {
                continue;
            }
            for declaration in entry.declarations.iter() {
                matched.push(Matched {
                    level: CascadeLevel::of(entry.origin, declaration.important),
                    // Important declarations reverse the layer order.
                    layer: if declaration.important {
                        UNLAYERED - entry.layer
                    } else {
                        entry.layer
                    },
                    specificity: entry.selector.specificity,
                    order: entry.order,
                    declaration,
                });
            }
        }
        if pseudo.is_none() {
            for declaration in hints {
                matched.push(Matched {
                    level: CascadeLevel::PresentationalHint,
                    layer: 0,
                    specificity: Specificity::default(),
                    order: 0,
                    declaration,
                });
            }
            for declaration in inline.unwrap_or(&[]) {
                matched.push(Matched {
                    level: CascadeLevel::of(Origin::Author, declaration.important),
                    // Element-attached styles beat any layer and selector within their
                    // origin and importance.
                    layer: u32::MAX,
                    specificity: Specificity(u32::MAX),
                    order: u32::MAX,
                    declaration,
                });
            }
        }
        // Stable sort keeps declaration order within one rule.
        matched.sort_by_key(|m| (m.level, m.layer, m.specificity, m.order));
        matched
    }
}

struct Matched<'a> {
    level: CascadeLevel,
    layer: u32,
    specificity: Specificity,
    order: u32,
    declaration: &'a Declaration,
}

#[derive(Clone)]
enum IndexKey {
    Id(String),
    Class(String),
    Tag(String),
    Attr(String),
    Root,
    Universal,
}

/// The buckets a selector is filed under: its subject compound's most selective key,
/// or one key per alternative of an `:is()`/`:where()` in it (an element must match
/// one alternative, so it has one of their keys). Duplicate candidates from several
/// buckets are removed when matching.
fn index_keys(selector: &Selector) -> Vec<IndexKey> {
    compound_keys(&selector.subject().simples)
}

/// Selector lists in `:is()` larger than this are filed as universal.
const MAX_ALTERNATIVE_KEYS: usize = 8;

fn compound_keys(simples: &[Simple]) -> Vec<IndexKey> {
    let rank = |key: &IndexKey| match key {
        IndexKey::Root | IndexKey::Id(_) => 4,
        IndexKey::Class(_) => 3,
        IndexKey::Attr(_) => 2,
        IndexKey::Tag(_) => 1,
        IndexKey::Universal => 0,
    };
    simples
        .iter()
        .map(|s| match s {
            Simple::Id(id) => vec![IndexKey::Id(id.clone())],
            Simple::Class(c) => vec![IndexKey::Class(c.clone())],
            Simple::Type(t) => vec![IndexKey::Tag(t.clone())],
            Simple::Root => vec![IndexKey::Root],
            Simple::Attr { name, .. } => vec![IndexKey::Attr(name.clone())],
            Simple::Is(list) | Simple::Where(list) if list.len() <= MAX_ALTERNATIVE_KEYS => {
                let keys: Vec<IndexKey> = list.iter().flat_map(index_keys).collect();
                if keys.is_empty() || keys.iter().any(|k| matches!(k, IndexKey::Universal)) {
                    vec![IndexKey::Universal]
                } else {
                    keys
                }
            }
            _ => vec![IndexKey::Universal],
        })
        // A key set is as selective as its weakest key; fewer buckets break ties.
        .max_by_key(|keys| {
            let weakest = keys.iter().map(rank).min().unwrap_or(0);
            (weakest, std::cmp::Reverse(keys.len()))
        })
        .unwrap_or_else(|| vec![IndexKey::Universal])
}

impl RuleData {
    fn build(sheets: &[(Origin, Arc<Stylesheet>)], device: &Device, quirks: bool) -> Self {
        let mut data = Self::default();
        for (_, sheet) in sheets {
            for k in &sheet.keyframes {
                data.keyframes.insert(k.name.clone(), Arc::new(k.clone()));
            }
        }
        let mut order = 0u32;
        let ranks: HashMap<Origin, HashMap<Arc<str>, u32>> =
            [Origin::UserAgent, Origin::User, Origin::Author]
                .into_iter()
                .map(|origin| {
                    let sheets = sheets
                        .iter()
                        .filter(|(o, _)| *o == origin)
                        .map(|(_, s)| &**s);
                    (origin, layer_ranks(sheets))
                })
                .collect();
        for (origin, sheet) in sheets {
            let ranks = &ranks[origin];
            sheet.for_each_rule_in_containers(device, |rule, container| {
                let layer = rule
                    .layer
                    .as_ref()
                    .and_then(|name| ranks.get(name).copied())
                    .unwrap_or(UNLAYERED);
                let declarations = &rule.declarations;
                for selector in &rule.selectors {
                    let i = data.selectors.len();
                    let Some(slot) = pseudo_slot(selector.pseudo_element) else {
                        continue;
                    };
                    for key in index_keys(selector) {
                        if selector.needs_revalidation() {
                            data.revalidation.insert(key.clone(), i);
                        }
                        data.index[slot].insert(key, i);
                    }
                    data.selectors.push(IndexedSelector {
                        selector: selector.clone(),
                        origin: *origin,
                        order,
                        layer,
                        ancestor_hashes: ancestor_hashes(selector, quirks),
                        container: container.cloned(),
                        declarations: declarations.clone(),
                    });
                }
                order += 1;
            });
        }
        data
    }
}
