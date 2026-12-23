//! The cascade: rule indexing, matching, ordering by origin/importance/
//! specificity/source order, and computed-style production for a tree.
use crate::computed::{ComputeContext, ComputedStyle, compute};
use crate::element::{DOCUMENT_SCOPE, Element};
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
#[derive(Clone)]
struct IndexedSelector {
    selector: Arc<Selector>,
    origin: Origin,
    /// The tree scope whose elements the rule applies to ([`ANY_SCOPE`] for
    /// user-agent and user rules).
    scope: u32,
    /// Global source order across all sheets.
    order: u32,
    /// Cascade layer rank within the origin; unlayered rules rank last.
    layer: u32,
    /// Hashes of ids, classes and tags that ancestors must have for a match.
    ancestor_hashes: [u32; 4],
    /// The `@container` condition the rule depends on.
    container: Option<Arc<crate::stylesheet::ContainerCondition>>,
    declarations: Arc<[Declaration]>,
    /// Some declaration sets `content` (which `::before`/`::after` need for a box).
    sets_content: bool,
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
    /// Computed styles by what determines them (see `Stylist::cascade_cached`).
    rules: RuleCache,
}

/// Computed styles by parent style, root font size and the exact list of
/// matched declarations: elements that match the same rules under the same
/// parent style compute the same values, whatever else differs. The parent
/// style is held, so its address stays unique while the entry lives;
/// declarations belong to the stylist's sheets, which outlive a traversal.
#[derive(Default)]
struct RuleCache {
    /// Per key: the presentational hints (compared by value), the parent
    /// style (held) and the computed style.
    map: FxHashMap<RuleKey, Vec<CachedRule>>,
}
type CachedRule = (Vec<Declaration>, Arc<ComputedStyle>, Arc<ComputedStyle>);

#[derive(PartialEq, Eq, Hash)]
struct RuleKey {
    parent: usize,
    root_font_size: u32,
    /// (declaration address, cascade level and context) in cascade order.
    matched: Box<[(usize, u32)]>,
}

const STYLE_CACHE_SIZE: usize = 512;

struct SharingEntry<E: Element> {
    parent: E,
    parent_style: Arc<ComputedStyle>,
    element: E,
    hints: PresentationalHints,
    style: Arc<ComputedStyle>,
    /// `::before` and `::after` styles.
    pseudos: Pseudos,
    /// Computed the first time a sibling passes the cheap checks.
    revalidation: std::cell::OnceCell<Vec<usize>>,
}

/// An element's `::before` and `::after` styles, when they generate boxes,
/// and its `::placeholder` style (inputs and textareas with matching rules).
pub type Pseudos = [Option<Arc<ComputedStyle>>; 3];

/// A caller's styles from an earlier cascade of the same document, sheets and
/// device: given an element and the style it now inherits from (`None` for the
/// root), the element's earlier style and `::before`/`::after` styles if they
/// still hold. The traversal uses them as they are, without matching. It is
/// asked inside query containers too: styles computed with other container
/// sizes than this cascade's do not hold.
pub type Reuse<'r, E> = dyn ReuseStyles<E> + 'r;

/// See [`Reuse`]; a closure implements it with only `reuse`.
pub trait ReuseStyles<E>: Sync {
    fn reuse(
        &self,
        element: E,
        parent: Option<&Arc<ComputedStyle>>,
    ) -> Option<(Arc<ComputedStyle>, Pseudos)>;

    /// Given the styles just computed for `element`, the caller's earlier
    /// equal ones, when descendants may keep relying on them: the traversal
    /// uses those objects instead, so descendants inheriting from the very
    /// same style can be reused.
    fn canonical(
        &self,
        _element: E,
        _style: &Arc<ComputedStyle>,
        _pseudos: &Pseudos,
    ) -> Option<(Arc<ComputedStyle>, Pseudos)> {
        None
    }
}

impl<E, F> ReuseStyles<E> for F
where
    F: Fn(E, Option<&Arc<ComputedStyle>>) -> Option<(Arc<ComputedStyle>, Pseudos)> + Sync,
{
    fn reuse(
        &self,
        element: E,
        parent: Option<&Arc<ComputedStyle>>,
    ) -> Option<(Arc<ComputedStyle>, Pseudos)> {
        self(element, parent)
    }
}
const PSEUDOS: [PseudoElement; 3] = [
    PseudoElement::Before,
    PseudoElement::After,
    PseudoElement::Placeholder,
];

impl<E: Element> Default for SharingCache<E> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            rules: RuleCache::default(),
        }
    }
}

/// Entries kept; also bounds the revalidation work per miss.
const SHARING_CACHE_SIZE: usize = 16;

impl<E: Element> SharingCache<E> {
    fn shareable(element: E) -> Option<E> {
        // Hosts and slotted elements match rules of other trees too.
        if element.is_document_element()
            || element.style_attribute().is_some()
            || element.inline_declarations().is_some()
            || element.shadow_scope().is_some()
            || element.assigned_slot().is_some()
        {
            return None;
        }
        element.style_parent()
    }

    /// A cached sibling whose styles `element` can take.
    /// `a` and `b` (at the same depth) and their ancestors up to a common
    /// one are pairwise alike: same name, id, attributes, state and scopes,
    /// so selectors that look at ancestors only through those
    /// match below them alike, except selectors that look further
    /// (`Selector::ancestors_beyond_attributes`), which revalidation checks.
    /// Gives up after a few levels.
    fn alike_ancestors(mut a: E, mut b: E) -> bool {
        for _ in 0..4 {
            if a == b {
                return true;
            }
            if a.local_name() != b.local_name()
                || a.id() != b.id()
                || a.state() != b.state()
                || a.tree_scope() != b.tree_scope()
                || a.shadow_scope() != b.shadow_scope()
                || a.is_document_element()
                || b.is_document_element()
                || !same_attributes(a, b)
            {
                return false;
            }
            match (a.parent_element(), b.parent_element()) {
                (Some(pa), Some(pb)) => (a, b) = (pa, pb),
                _ => return false,
            }
        }
        false
    }

    fn find(
        &self,
        element: E,
        parent_style: &Arc<ComputedStyle>,
        cousins: bool,
        hints: &[Declaration],
        revalidation_set: impl Fn(E) -> Vec<usize>,
    ) -> Option<&SharingEntry<E>> {
        let parent = Self::shareable(element)?;
        let (name, id, class) = (element.local_name(), element.id(), element.attr("class"));
        let state = element.state();
        let scope = element.tree_scope();
        let own = std::cell::OnceCell::new();
        self.entries.iter().rev().find(|c| {
            (c.parent == parent
                || (cousins
                    && Arc::ptr_eq(&c.parent_style, parent_style)
                    && c.element.local_name() == name
                    && Self::alike_ancestors(c.parent, parent)))
                && c.element.tree_scope() == scope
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
        parent_style: &Arc<ComputedStyle>,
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
            parent_style: parent_style.clone(),
            element,
            hints,
            style: style.clone(),
            pseudos: pseudos.clone(),
            revalidation: std::cell::OnceCell::new(),
        });
    }
}

/// Whether two elements have the same attributes (names and values).
fn same_attributes<E: Element>(a: E, b: E) -> bool {
    let mut count = 0usize;
    let mut same = true;
    a.for_each_attr_name(&mut |name| {
        count += 1;
        if same && a.attr(name) != b.attr(name) {
            same = false;
        }
    });
    if !same {
        return false;
    }
    let mut other = 0usize;
    b.for_each_attr_name(&mut |_| other += 1);
    count == other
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
    reuse: Option<&'t Reuse<'t, E>>,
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
        reuse: Option<&'t Reuse<'t, E>>,
        out: &mut Styled<E>,
    ) -> Option<(Self, Pending<E>)> {
        let mut traversal = Self {
            stylist,
            hints,
            container_size,
            previous,
            reuse,
            root_font_size: 0.,
        };
        let filter = stylist.ancestors_filter(root);
        let no_containers: Arc<[ContainerInfo]> = Arc::from([]);
        let scope = MatchScope {
            filter: Some(&filter),
            containers: &no_containers,
        };
        let reused = traversal
            .reuse(root)
            .or_else(|| traversal.reuse.and_then(|reuse| reuse.reuse(root, None)));
        let (style, pseudos) = match reused {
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
                traversal.canonical(root, style, pseudos)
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
    /// Newly computed styles, or the caller's equal earlier ones.
    fn canonical(
        &self,
        element: E,
        style: Arc<ComputedStyle>,
        pseudos: Pseudos,
    ) -> (Arc<ComputedStyle>, Pseudos) {
        self.reuse
            .and_then(|reuse| reuse.canonical(element, &style, &pseudos))
            .unwrap_or((style, pseudos))
    }

    fn reuse(&self, element: E) -> Option<(Arc<ComputedStyle>, Pseudos)> {
        let previous = self.previous?;
        let style = previous.styles.get(&element)?.clone();
        let pseudos = PSEUDOS.map(|p| previous.pseudo_styles.get(&(element, p)).cloned());
        Some((style, pseudos))
    }

    /// The first child of `pending` (styled `style`), with what it inherits.
    fn first_child(&self, pending: &Pending<E>, style: &Arc<ComputedStyle>) -> Option<Pending<E>> {
        let child = pending.element.style_first_child()?;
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
        // The previous tree's styles hold outside query containers only; the
        // caller's `reuse` answers for container descendants too (it knows
        // whether container sizes changed since its styles were computed).
        let reused = if pending.containers.is_empty() {
            self.reuse(element)
        } else {
            None
        }
        .or_else(|| {
            self.reuse
                .and_then(|reuse| reuse.reuse(element, Some(&pending.parent)))
        });
        let stats = STYLE_STATS_ON.load(std::sync::atomic::Ordering::Relaxed);
        let (style, pseudos) = match reused {
            Some(reused) => {
                if stats {
                    STYLE_STATS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                reused
            }
            None => {
                let hints = (self.hints)(element);
                let shared = stylist
                    .share_styles
                    .then(|| {
                        sharing.find(element, &pending.parent, true, &hints, |e| {
                            stylist.revalidation_set(e, scope)
                        })
                    })
                    .flatten()
                    .map(|c| (c.style.clone(), c.pseudos.clone()));
                if stats {
                    let i = if shared.is_some() { 1 } else { 2 };
                    STYLE_STATS[i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                match shared {
                    Some((style, pseudos)) => self.canonical(element, style, pseudos),
                    None => {
                        let mut scratch = Vec::new();
                        let diagnostics = if self.previous.is_some() {
                            &mut scratch
                        } else {
                            &mut out.diagnostics
                        };
                        let style = stylist.cascade_cached(
                            element,
                            &pending.parent,
                            self.root_font_size,
                            &hints,
                            diagnostics,
                            scope,
                            &mut sharing.rules,
                        );
                        let pseudos =
                            stylist.style_pseudos(element, &style, self.root_font_size, scope);
                        let (style, pseudos) = self.canonical(element, style, pseudos);
                        sharing.insert(element, &pending.parent, hints, &style, &pseudos);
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
                next = child.element.style_next_sibling().map(|e| child.sibling(e));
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

#[derive(Clone, Default)]
struct RuleIndex {
    by_id: FxHashMap<Arc<str>, Vec<usize>>,
    by_class: FxHashMap<Arc<str>, Vec<usize>>,
    by_tag: FxHashMap<Arc<str>, Vec<usize>>,
    /// Subjects that require an attribute (`[data-x]`, `[type=text]`), by its name.
    by_attr: FxHashMap<Arc<str>, Vec<usize>>,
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
            IndexKey::Id(id) => self.by_id.entry(Arc::from(id)).or_default().push(i),
            IndexKey::Class(c) => self.by_class.entry(Arc::from(c)).or_default().push(i),
            IndexKey::Tag(t) => self.by_tag.entry(Arc::from(t)).or_default().push(i),
            IndexKey::Attr(a) => self.by_attr.entry(Arc::from(a)).or_default().push(i),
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
        Some(PseudoElement::Placeholder) => Some(4),
        Some(PseudoElement::Unrendered) => None,
    }
}

/// The [`IndexedSelector::scope`] of user-agent and user rules, which apply in
/// every tree.
const ANY_SCOPE: u32 = u32::MAX;

/// Diagnostics: elements whose style was reused, shared from a sibling or
/// cousin, and cascaded, counted while [`STYLE_STATS_ON`] is set.
pub static STYLE_STATS: [std::sync::atomic::AtomicUsize; 4] = [
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
];
pub static STYLE_STATS_ON: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The rules of a sheet set flattened and indexed for one device and quirks mode.
/// Immutable once built and shared: re-renders with the same sheets reuse it.
fn rules_media_changed(rules: &[crate::stylesheet::CssRule], old: &Device, new: &Device) -> bool {
    for rule in rules {
        match rule {
            crate::stylesheet::CssRule::Style(_) => {}
            crate::stylesheet::CssRule::Media { query, rules } => {
                let was = query.matches(old);
                let now = query.matches(new);
                if was != now || (now && rules_media_changed(rules, old, new)) {
                    return true;
                }
            }
            crate::stylesheet::CssRule::Supports { rules }
            | crate::stylesheet::CssRule::Container { rules, .. } => {
                if rules_media_changed(rules, old, new) {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Default)]
struct RuleData {
    /// `@keyframes` by tree scope (tree-scoped names, CSS Scoping 1 §3.5), then by
    /// name (the last definition in a scope wins).
    keyframes: FxHashMap<u32, FxHashMap<String, Arc<crate::stylesheet::Keyframes>>>,
    selectors: Vec<IndexedSelector>,
    /// Rules of the document tree and of every tree (user agent, user) by subject
    /// pseudo-element (see [`pseudo_slot`]), so element and `::before`/`::after`
    /// matching only visit their own rules.
    index: [RuleIndex; 5],
    /// Selectors of any slot that style sharing must re-check (see
    /// [`Selector::needs_revalidation`]), bucketed like the rules.
    revalidation: RuleIndex,
    /// Rules of shadow trees, by tree scope.
    scoped: FxHashMap<u32, ScopedRules>,
    /// Next rule source-order index to assign when incrementally appending sheets.
    next_order: u32,
    /// Whether any indexed sheet declared `@layer` rules.
    has_layers: bool,
    /// Whether any selector uses `:has()`, computed during indexing.
    uses_has: bool,
    /// Whether any selector uses `+` or `~`, computed during indexing.
    uses_sibling_combinators: bool,
    /// Interaction `ElementState` bits that appear on the left of `+`/`~`.
    interaction_sibling_states: u16,
    has_anchors: std::sync::OnceLock<Option<Arc<[crate::selector::HasAnchor]>>>,
    nth_ancestor_compounds: std::sync::OnceLock<Arc<[(crate::selector::Selector, u8)]>>,
    interaction_ancestor_compounds: std::sync::OnceLock<Arc<[(crate::selector::Selector, u16)]>>,
    interaction_sibling_compounds: std::sync::OnceLock<Arc<[(crate::selector::Selector, u16)]>>,
    has_interaction_cursor_rules: std::sync::OnceLock<bool>,
}

/// The rules of the sheets of one shadow tree scope (CSS Scoping 1).
#[derive(Clone, Default)]
struct ScopedRules {
    /// Rules for the elements of the tree.
    index: [RuleIndex; 5],
    /// `:host` rules, for the tree's host.
    host: [RuleIndex; 5],
    /// `::slotted()` rules, keyed by their argument, for elements assigned to the
    /// tree's slots.
    slotted: [RuleIndex; 5],
    revalidation: RuleIndex,
}

/// What a [`RuleData`] was built from. Sheets compare by identity; holding them keeps
/// the pointers from being reused while the entry lives.
struct RuleDataKey {
    sheets: Vec<(Origin, Arc<Stylesheet>)>,
    scopes: Vec<u32>,
    device: Device,
    quirks: bool,
}

impl RuleDataKey {
    fn matches(
        &self,
        sheets: &[(Origin, Arc<Stylesheet>)],
        scopes: &[u32],
        device: &Device,
        quirks: bool,
    ) -> bool {
        self.quirks == quirks
            && self.device == *device
            && self.scopes == scopes
            && self.sheets.len() == sheets.len()
            && self
                .sheets
                .iter()
                .zip(sheets)
                .all(|((o1, s1), (o2, s2))| o1 == o2 && Arc::ptr_eq(s1, s2))
    }

    fn is_prefix_of(
        &self,
        sheets: &[(Origin, Arc<Stylesheet>)],
        scopes: &[u32],
        device: &Device,
        quirks: bool,
    ) -> bool {
        let len = self.sheets.len();
        len > 0
            && len < sheets.len()
            && self.quirks == quirks
            && self.device == *device
            && self.scopes.len() == len
            && scopes.len() >= len
            && self.scopes.as_slice() == &scopes[..len]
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
#[derive(Clone)]
pub struct Stylist {
    sheets: Vec<(Origin, Arc<Stylesheet>)>,
    /// The tree scope of each sheet (see [`Element::tree_scope`]).
    scopes: Vec<u32>,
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
            scopes: Vec::new(),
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
            scopes: Vec::new(),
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

    /// Updates the device and returns `true` if any `@media` query result flipped.
    pub fn set_device(&mut self, device: Device) -> bool {
        if device != self.device {
            let media_changed = self
                .sheets
                .iter()
                .any(|(_, sheet)| rules_media_changed(&sheet.rules, &self.device, &device));
            self.device = device;
            if media_changed {
                self.dirty = true;
            }
            media_changed
        } else {
            false
        }
    }

    pub fn add_stylesheet(&mut self, origin: Origin, sheet: Arc<Stylesheet>) {
        self.add_scoped_stylesheet(origin, sheet, DOCUMENT_SCOPE);
    }

    /// Adds an author sheet of the tree scope `scope` (a shadow root's sheets; see
    /// [`Element::tree_scope`]). User-agent and user sheets apply in every tree.
    pub fn add_scoped_stylesheet(&mut self, origin: Origin, sheet: Arc<Stylesheet>, scope: u32) {
        self.sheets.push((origin, sheet));
        self.scopes.push(scope);
        self.dirty = true;
    }

    pub fn clear_author_sheets(&mut self) {
        let mut scopes = std::mem::take(&mut self.scopes).into_iter();
        self.sheets.retain(|(o, _)| {
            let keep = *o != Origin::Author;
            let scope = scopes.next().unwrap_or(DOCUMENT_SCOPE);
            if keep {
                self.scopes.push(scope);
            }
            keep
        });
        self.dirty = true;
    }

    pub fn stylesheets(&self) -> impl Iterator<Item = &(Origin, Arc<Stylesheet>)> {
        self.sheets.iter()
    }

    /// The tree scope of each sheet of [`Self::stylesheets`] (author sheets added
    /// with [`Self::add_scoped_stylesheet`]; the document's own are unscoped).
    pub fn sheet_scopes(&self) -> &[u32] {
        &self.scopes
    }

    /// Whether some rule uses `:has()`.
    pub fn uses_has(&mut self) -> bool {
        self.rebuild();
        self.rules.uses_has
    }

    /// The `:has()` anchors of all rules ([`Selector::has_anchors`]), without
    /// repeats; `None` when some `:has()` is placed where anchors are not
    /// followed.
    pub fn has_anchors(&mut self) -> Option<Arc<[crate::selector::HasAnchor]>> {
        self.rebuild();
        let rules = &self.rules;
        rules
            .has_anchors
            .get_or_init(|| {
                let mut all: Vec<crate::selector::HasAnchor> = Vec::new();
                let mut one = Vec::new();
                for s in &rules.selectors {
                    one.clear();
                    if !s.selector.has_anchors(&mut one) {
                        return None;
                    }
                    for anchor in one.drain(..) {
                        match all.iter_mut().find(|a| {
                            a.selector == anchor.selector
                                && a.subject == anchor.subject
                                && a.has_selector == anchor.has_selector
                        }) {
                            Some(known) => known.reach = known.reach.max(anchor.reach),
                            None => all.push(anchor),
                        }
                    }
                }
                Some(all.into())
            })
            .clone()
    }

    /// Non-subject compounds in this stylist that use `:nth-*` / `:last-child` etc.
    pub fn nth_ancestor_compounds(&mut self) -> Arc<[(crate::selector::Selector, u8)]> {
        self.rebuild();
        let rules = &self.rules;
        rules
            .nth_ancestor_compounds
            .get_or_init(|| {
                let mut out = Vec::new();
                for s in &rules.selectors {
                    s.selector.nth_ancestor_compounds(&mut out);
                }
                out.into()
            })
            .clone()
    }

    /// Non-subject compounds (and `:host-context(...)` arguments) that test
    /// interaction states (`:hover`, `:active`, `:focus`, `:focus-visible`,
    /// `:focus-within`), stripped of those state checks.
    pub fn interaction_ancestor_compounds(&mut self) -> Arc<[(crate::selector::Selector, u16)]> {
        self.rebuild();
        let rules = &self.rules;
        rules
            .interaction_ancestor_compounds
            .get_or_init(|| {
                let mut out = Vec::new();
                for s in &rules.selectors {
                    s.selector.interaction_ancestor_compounds(&mut out);
                }
                out.into()
            })
            .clone()
    }

    /// Compounds to the left of `+`/`~` that test interaction states, stripped
    /// of those state checks.
    pub fn interaction_sibling_compounds(&mut self) -> Arc<[(crate::selector::Selector, u16)]> {
        self.rebuild();
        let rules = &self.rules;
        rules
            .interaction_sibling_compounds
            .get_or_init(|| {
                let mut out = Vec::new();
                for s in &rules.selectors {
                    if s.selector.uses_sibling_combinators() {
                        s.selector.interaction_sibling_compounds(&mut out);
                    }
                }
                out.into()
            })
            .clone()
    }

    /// Whether some rule has a `+` or `~` combinator.
    pub fn uses_sibling_combinators(&mut self) -> bool {
        self.rebuild();
        self.rules.uses_sibling_combinators
    }

    pub fn interaction_sibling_states(&mut self) -> u16 {
        self.rebuild();
        self.rules.interaction_sibling_states
    }

    /// Whether any active rule sets `cursor` and has a selector testing an
    /// interaction pseudo-class (`:hover`, `:active`, `:focus`,
    /// `:focus-visible`, `:focus-within`).
    pub fn has_interaction_cursor_rules(&self) -> bool {
        if !self.dirty && self.built_quirks == self.quirks_mode {
            return *self.rules.has_interaction_cursor_rules.get_or_init(|| {
                self.rules
                    .selectors
                    .iter()
                    .any(is_interaction_cursor_selector)
            });
        }
        let mut found = false;
        for (i, (origin, sheet)) in self.sheets.iter().enumerate() {
            let scope = match origin {
                Origin::Author => self.scopes.get(i).copied().unwrap_or(DOCUMENT_SCOPE),
                _ => ANY_SCOPE,
            };
            sheet.for_each_rule_in_containers(&self.device, |rule, _| {
                if found || !rule.declarations.iter().any(|d| d.id == LonghandId::Cursor) {
                    return;
                }
                if rule.selectors.iter().any(|sel| {
                    pseudo_slot(sel.pseudo_element).is_some()
                        && !((scope == ANY_SCOPE || scope == DOCUMENT_SCOPE)
                            && (sel.is_host_only_rule() || sel.slotted.is_some()))
                        && sel.uses_interaction_state()
                }) {
                    found = true;
                }
            });
            if found {
                break;
            }
        }
        found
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
            let hit = cache.iter().position(|(key, _)| {
                key.matches(&self.sheets, &self.scopes, &self.device, quirks)
            })?;
            let entry = cache.remove(hit);
            let rules = entry.1.clone();
            cache.push(entry);
            Some(rules)
        });
        if let Some(rules) = cached {
            self.rules = rules;
            return;
        }
        // If a cached RuleData is a strict prefix of our sheets and neither the
        // prefix nor the newly appended sheets use `@layer`, clone the prefix
        // index and incrementally index only the appended sheets.
        let prefix = RULE_CACHE.with(|cache| {
            let cache = cache.borrow();
            cache
                .iter()
                .filter(|(key, rules)| {
                    !rules.has_layers
                        && key.is_prefix_of(&self.sheets, &self.scopes, &self.device, quirks)
                        && self.sheets[key.sheets.len()..]
                            .iter()
                            .all(|(_, s)| s.layer_order.is_empty())
                })
                .max_by_key(|(key, _)| key.sheets.len())
                .map(|(key, rules)| (key.sheets.len(), Arc::clone(rules)))
        });
        let built = if let Some((prefix_len, prev)) = prefix {
            let mut data = prev.clone_for_append();
            data.extend_unlayered(&self.sheets, &self.scopes, prefix_len, &self.device, quirks);
            data
        } else {
            RuleData::build(&self.sheets, &self.scopes, &self.device, quirks)
        };
        self.rules = Arc::new(built);
        RULE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= RULE_CACHE_SIZE {
                cache.remove(0);
            }
            let key = RuleDataKey {
                sheets: self.sheets.clone(),
                scopes: self.scopes.clone(),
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
        self.restyle_reusing(root, hints, container_size, previous, None)
    }

    /// [`Self::restyle_with_containers`] that also takes styles from `reuse`.
    pub fn restyle_reusing<E: Element>(
        &mut self,
        root: E,
        hints: impl Fn(E) -> PresentationalHints,
        container_size: impl Fn(E) -> Option<(f32, f32)>,
        previous: Option<&StyleTree<E>>,
        reuse: Option<&Reuse<'_, E>>,
    ) -> StyleTree<E> {
        self.rebuild();
        let mut out = Styled::default();
        let Some((traversal, first)) = Traversal::start(
            self,
            root,
            &hints,
            &container_size,
            previous,
            reuse,
            &mut out,
        ) else {
            return out.into_tree(previous);
        };
        // Iterative preorder walk, so deep documents need no deep native stack.
        let mut sharing = SharingCache::default();
        let mut stack = vec![first];
        while let Some(pending) = stack.pop() {
            if let Some(next) = pending.element.style_next_sibling() {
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
        self.restyle_parallel_reusing(root, hints, container_size, previous, None)
    }

    /// [`Self::restyle_parallel`] that also takes styles from `reuse`.
    pub fn restyle_parallel_reusing<E: Element + Send + Sync>(
        &mut self,
        root: E,
        hints: impl Fn(E) -> PresentationalHints + Sync,
        container_size: impl Fn(E) -> Option<(f32, f32)> + Sync,
        previous: Option<&StyleTree<E>>,
        reuse: Option<&Reuse<'_, E>>,
    ) -> StyleTree<E> {
        self.rebuild();
        let mut out = Styled::default();
        let Some((traversal, first)) = Traversal::start(
            self,
            root,
            &hints,
            &container_size,
            previous,
            reuse,
            &mut out,
        ) else {
            return out.into_tree(previous);
        };
        let mut level = Vec::new();
        let mut next = Some(first);
        while let Some(pending) = next {
            next = pending
                .element
                .style_next_sibling()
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

    /// Whether any `@container` condition in the stylesheet evaluates
    /// differently for a container with `names` at `old` vs `new` size.
    pub fn container_conditions_differ(
        &mut self,
        names: &[Arc<str>],
        old: Option<(f32, f32)>,
        new: Option<(f32, f32)>,
    ) -> bool {
        self.rebuild();
        let old_info = old.map(|size| {
            [ContainerInfo {
                names: names.into(),
                size: Some(size),
            }]
        });
        let new_info = new.map(|size| {
            [ContainerInfo {
                names: names.into(),
                size: Some(size),
            }]
        });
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
                let before = old_info
                    .as_ref()
                    .is_some_and(|info| self.container_matches(c, info));
                let after = new_info
                    .as_ref()
                    .is_some_and(|info| self.container_matches(c, info));
                before != after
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

    /// The revalidation selectors (any slot) that `element` matches, sorted. Siblings
    /// with equal tag, id and classes match the same other rules, so equal sets mean
    /// equal styles. Ancestor filtering and container conditions are the same for
    /// siblings; they only skip work here.
    fn revalidation_set<E: Element>(&self, element: E, scope: MatchScope<'_>) -> Vec<usize> {
        let cx = MatchContext {
            quirks: self.quirks_mode,
            scope: None,
        };
        let mut candidates = Vec::new();
        let tree = element.tree_scope();
        self.rules.revalidation.candidates(element, &mut candidates);
        if tree != DOCUMENT_SCOPE
            && let Some(rules) = self.rules.scoped.get(&tree)
        {
            rules.revalidation.candidates(element, &mut candidates);
        }
        candidates.retain(|&i| {
            let entry = &self.rules.selectors[i];
            (entry.scope == ANY_SCOPE || entry.scope == tree)
                && !entry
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

    /// The ancestor filter of `element`, from its flat-tree ancestors.
    fn ancestors_filter<E: Element>(&self, element: E) -> AncestorFilter {
        let mut filter = AncestorFilter::default();
        let mut ancestor = element.style_parent();
        while let Some(a) = ancestor {
            filter = filter.with_element(a, self.quirks_mode);
            ancestor = a.style_parent();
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
            if pseudo == PseudoElement::Placeholder {
                if !matches!(element.local_name(), "input" | "textarea")
                    || !self.content_rule_matches(element, pseudo, scope)
                {
                    return None;
                }
                let matched = self.matching_declarations(element, Some(pseudo), None, &[], scope);
                let placeholder = self.compute_from_matches(&matched, style, root_font_size, false);
                return Some(Arc::new(placeholder));
            }
            if !self.content_rule_matches(element, pseudo, scope) {
                return None;
            }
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

    /// `cascade_element` (not for the root) through `cache`: elements without
    /// style attributes whose matched declarations and parent style equal an
    /// earlier element's take its style. Animated styles are not cached.
    #[allow(clippy::too_many_arguments)]
    fn cascade_cached<E: Element>(
        &self,
        element: E,
        parent: &Arc<ComputedStyle>,
        root_font_size: f32,
        hints: &[Declaration],
        diagnostics: &mut Vec<Diagnostic>,
        scope: MatchScope<'_>,
        cache: &mut RuleCache,
    ) -> Arc<ComputedStyle> {
        if element.inline_declarations().is_some() || element.style_attribute().is_some() {
            return Arc::new(self.cascade_element(
                element,
                parent,
                Some(root_font_size),
                false,
                hints,
                diagnostics,
                scope,
            ));
        }
        let matched = self.matching_declarations(element, None, None, hints, scope);
        let key = RuleKey {
            parent: Arc::as_ptr(parent) as usize,
            root_font_size: root_font_size.to_bits(),
            // Hints are owned by the caller (their addresses are not
            // identities): they are compared by value instead.
            matched: matched
                .iter()
                .filter(|m| m.level != CascadeLevel::PresentationalHint)
                .map(|m| {
                    (
                        std::ptr::from_ref(m.declaration) as usize,
                        (m.level as u32) << 24 | m.context,
                    )
                })
                .collect(),
        };
        if let Some((_, _, style)) = cache
            .map
            .get(&key)
            .and_then(|entries| entries.iter().find(|(h, _, _)| h.as_slice() == hints))
        {
            if STYLE_STATS_ON.load(std::sync::atomic::Ordering::Relaxed) {
                STYLE_STATS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return style.clone();
        }
        let style = self.compute_from_matches(&matched, parent, root_font_size, false);
        if !style.animation_name.is_empty() && !self.rules.keyframes.is_empty() {
            return Arc::new(self.cascade_element(
                element,
                parent,
                Some(root_font_size),
                false,
                hints,
                diagnostics,
                scope,
            ));
        }
        let style = Arc::new(style);
        if cache.map.len() >= STYLE_CACHE_SIZE {
            cache.map.clear();
        }
        cache
            .map
            .entry(key)
            .or_default()
            .push((hints.to_vec(), parent.clone(), style.clone()));
        style
    }

    /// Whether some rule that sets `content` matches `pseudo` of `element`
    /// (as `matching_declarations` gathers them): without one the
    /// pseudo-element has no box, whatever else matches. For `::placeholder`,
    /// whether any rule matches.
    fn content_rule_matches<E: Element>(
        &self,
        element: E,
        pseudo: PseudoElement,
        scope: MatchScope<'_>,
    ) -> bool {
        let Some(slot) = pseudo_slot(Some(pseudo)) else {
            return false;
        };
        let cx = MatchContext {
            quirks: self.quirks_mode,
            scope: None,
        };
        // Placeholder styles need no `content`.
        let usable = |entry: &IndexedSelector| {
            (entry.sets_content || pseudo == PseudoElement::Placeholder)
                && entry.selector.pseudo_element == Some(pseudo)
                && !entry
                    .container
                    .as_ref()
                    .is_some_and(|c| !self.container_matches(c, scope.containers))
                && !scope.filter.is_some_and(|f| {
                    entry
                        .ancestor_hashes
                        .iter()
                        .any(|&h| h != 0 && !f.may_contain(h))
                })
        };
        let tree = element.tree_scope();
        let mut candidates: Vec<usize> = Vec::new();
        self.rules.index[slot].candidates(element, &mut candidates);
        if tree != DOCUMENT_SCOPE
            && let Some(rules) = self.rules.scoped.get(&tree)
        {
            rules.index[slot].candidates(element, &mut candidates);
        }
        if candidates.iter().any(|&i| {
            let entry = &self.rules.selectors[i];
            (entry.scope == ANY_SCOPE || entry.scope == tree)
                && usable(entry)
                && entry.selector.matches(element, &cx)
        }) {
            return true;
        }
        if let Some(rules) = element
            .shadow_scope()
            .and_then(|shadow| self.rules.scoped.get(&shadow))
        {
            candidates.clear();
            rules.host[slot].candidates(element, &mut candidates);
            if candidates.iter().any(|&i| {
                let entry = &self.rules.selectors[i];
                usable(entry) && entry.selector.matches_host(element, &cx)
            }) {
                return true;
            }
        }
        let mut assigned = element.assigned_slot();
        let mut depth = 1;
        while let Some(slot_element) = assigned
            && depth < 32
        {
            if let Some(rules) = self.rules.scoped.get(&slot_element.tree_scope()) {
                candidates.clear();
                rules.slotted[slot].candidates(element, &mut candidates);
                if candidates.iter().any(|&i| {
                    let entry = &self.rules.selectors[i];
                    usable(entry) && entry.selector.matches_slotted(element, slot_element, &cx)
                }) {
                    return true;
                }
            }
            assigned = slot_element.assigned_slot();
            depth += 1;
        }
        false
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
        // The cascaded `animation-name` (the last after sorting) names keyframes of
        // its declaring rule's tree.
        let name_scope = matched
            .iter()
            .rev()
            .find(|m| m.declaration.id == LonghandId::AnimationName)
            .map_or(ANY_SCOPE, |m| m.scope);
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
            let Some(keyframes) = self.keyframes_for(element, name_scope, name) else {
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
                        context: OWN_CONTEXT,
                        layer: 0,
                        specificity: Specificity::default(),
                        order: (matched.len() - before) as u32,
                        scope: ANY_SCOPE,
                        declaration,
                    });
                }
            }
        }
        if matched.len() == before {
            return style;
        }
        matched.sort_by_key(Matched::key);
        self.compute_from_matches(&matched, parent, root_font_size, is_root)
    }

    /// The `@keyframes` named `name` for `element`: the definition of the element's
    /// tree, else of the closest outer tree (its host's, up to the document), else of
    /// the user-agent and user origins.
    fn keyframes_for<E: Element>(
        &self,
        element: E,
        declared_in: u32,
        name: &str,
    ) -> Option<&Arc<crate::stylesheet::Keyframes>> {
        let lookup = |scope: u32| self.rules.keyframes.get(&scope)?.get(name);
        // A `:host` rule declares in the element's shadow tree and a `::slotted()`
        // rule in the tree of one of its slots: resolve there first, then in that
        // tree's outer trees.
        let mut start = element;
        if declared_in != ANY_SCOPE && declared_in != element.tree_scope() {
            if element.shadow_scope() == Some(declared_in) {
                if let Some(k) = lookup(declared_in) {
                    return Some(k);
                }
            } else {
                let mut slot = element.assigned_slot();
                let mut depth = 0;
                while let Some(s) = slot
                    && depth < 32
                {
                    if s.tree_scope() == declared_in {
                        start = s;
                        break;
                    }
                    slot = s.assigned_slot();
                    depth += 1;
                }
            }
        }
        let mut tree = Some(start);
        while let Some(e) = tree {
            if let Some(k) = lookup(e.tree_scope()) {
                return Some(k);
            }
            if e.tree_scope() == DOCUMENT_SCOPE {
                break;
            }
            // The host of the tree `e` is in: climb to the tree's top-level element.
            let mut top = e;
            while let Some(p) = top.parent_element() {
                top = p;
            }
            tree = top.shadow_host();
        }
        lookup(DOCUMENT_SCOPE).or_else(|| lookup(ANY_SCOPE))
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
            scope: None,
        };
        let mut matched = Vec::new();
        let mut candidates: Vec<usize> = Vec::new();
        // Without an index (no rule has this subject), inline styles and hints still apply.
        if let Some(slot) = pseudo_slot(pseudo) {
            let tree = element.tree_scope();
            let usable = |entry: &IndexedSelector| {
                entry.selector.pseudo_element == pseudo
                    && !entry
                        .container
                        .as_ref()
                        .is_some_and(|c| !self.container_matches(c, scope.containers))
                    && !scope.filter.is_some_and(|f| {
                        entry
                            .ancestor_hashes
                            .iter()
                            .any(|&h| h != 0 && !f.may_contain(h))
                    })
            };
            // Rules of the element's own tree (and of every tree).
            self.rules.index[slot].candidates(element, &mut candidates);
            if tree != DOCUMENT_SCOPE
                && let Some(rules) = self.rules.scoped.get(&tree)
            {
                rules.index[slot].candidates(element, &mut candidates);
            }
            for &i in &candidates {
                let entry = &self.rules.selectors[i];
                if (entry.scope == ANY_SCOPE || entry.scope == tree)
                    && usable(entry)
                    && entry.selector.matches(element, &cx)
                {
                    push_rule(&mut matched, entry, 0);
                }
            }
            // `:host` rules of the element's shadow tree, which the outer tree's
            // rules beat (CSS Scoping §3.3: the shadow tree is the inner context).
            if let Some(rules) = element
                .shadow_scope()
                .and_then(|shadow| self.rules.scoped.get(&shadow))
            {
                candidates.clear();
                rules.host[slot].candidates(element, &mut candidates);
                for &i in &candidates {
                    let entry = &self.rules.selectors[i];
                    if usable(entry) && entry.selector.matches_host(element, &cx) {
                        push_rule(&mut matched, entry, 1);
                    }
                }
            }
            // `::slotted()` rules of the trees of the slots the element is assigned to,
            // each one context further in.
            let mut assigned = element.assigned_slot();
            let mut depth = 1;
            while let Some(slot_element) = assigned
                && depth < 32
            {
                if let Some(rules) = self.rules.scoped.get(&slot_element.tree_scope()) {
                    candidates.clear();
                    rules.slotted[slot].candidates(element, &mut candidates);
                    for &i in &candidates {
                        let entry = &self.rules.selectors[i];
                        if usable(entry)
                            && entry.selector.matches_slotted(element, slot_element, &cx)
                        {
                            push_rule(&mut matched, entry, depth);
                        }
                    }
                }
                assigned = slot_element.assigned_slot();
                depth += 1;
            }
        }
        if pseudo.is_none() {
            for declaration in hints {
                matched.push(Matched {
                    level: CascadeLevel::PresentationalHint,
                    context: OWN_CONTEXT,
                    layer: 0,
                    specificity: Specificity::default(),
                    order: 0,
                    scope: ANY_SCOPE,
                    declaration,
                });
            }
            for declaration in inline.unwrap_or(&[]) {
                matched.push(Matched {
                    level: CascadeLevel::of(Origin::Author, declaration.important),
                    context: context_rank(0, declaration.important),
                    // Element-attached styles beat any layer and selector within their
                    // origin and importance.
                    layer: u32::MAX,
                    specificity: Specificity(u32::MAX),
                    order: u32::MAX,
                    scope: ANY_SCOPE,
                    declaration,
                });
            }
        }
        // Stable sort keeps declaration order within one rule.
        matched.sort_by_key(Matched::key);
        matched
    }
}

/// The context rank of normal declarations of the element's own tree.
const OWN_CONTEXT: u32 = u32::MAX;

/// Orders declarations of different tree contexts (CSS Cascade 5 §6.1, Scoping
/// §3.3): `depth` counts how far inside the element's own tree the rule's tree is
/// (1 for its shadow tree's `:host` rules or its slot's `::slotted` rules). Outer
/// contexts win for normal declarations and inner ones for important ones.
fn context_rank(depth: u32, important: bool) -> u32 {
    if important {
        depth
    } else {
        OWN_CONTEXT - depth
    }
}

/// Adds the declarations of a matched rule from the tree context `depth`.
fn push_rule<'a>(matched: &mut Vec<Matched<'a>>, entry: &'a IndexedSelector, depth: u32) {
    for declaration in entry.declarations.iter() {
        matched.push(Matched {
            level: CascadeLevel::of(entry.origin, declaration.important),
            context: context_rank(depth, declaration.important),
            // Important declarations reverse the layer order.
            layer: if declaration.important {
                UNLAYERED - entry.layer
            } else {
                entry.layer
            },
            specificity: entry.selector.specificity,
            order: entry.order,
            scope: entry.scope,
            declaration,
        });
    }
}

struct Matched<'a> {
    level: CascadeLevel,
    /// See [`context_rank`].
    context: u32,
    layer: u32,
    specificity: Specificity,
    order: u32,
    /// The tree scope of the declaring rule ([`ANY_SCOPE`] for UA/user rules and
    /// element-attached declarations), which resolves tree-scoped names such as
    /// `animation-name` (CSS Scoping §3.5).
    scope: u32,
    declaration: &'a Declaration,
}

impl Matched<'_> {
    /// Ascending precedence.
    fn key(&self) -> (CascadeLevel, u32, u32, Specificity, u32) {
        (
            self.level,
            self.context,
            self.layer,
            self.specificity,
            self.order,
        )
    }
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

/// Subject-key filter for a set of newly-appended document stylesheets.
/// Any element that does not match any key in this filter cannot match any rule
/// in those stylesheets, so it can safely reuse its prior computed style.
#[derive(Clone, Debug, Default)]
pub struct SheetFilter {
    ids: rustc_hash::FxHashSet<String>,
    classes: rustc_hash::FxHashSet<String>,
    tags: rustc_hash::FxHashSet<String>,
    attrs: rustc_hash::FxHashSet<String>,
    root: bool,
}

impl SheetFilter {
    /// Builds a filter for `sheets` on `device`, or `None` if any rule is
    /// unkeyed (`Universal`), uses `:has()`, or declares cascade layers or
    /// `@keyframes` (in which case a full cascade is required).
    pub fn from_sheets(sheets: &[Arc<Stylesheet>], device: &Device) -> Option<Self> {
        let mut filter = Self::default();
        for sheet in sheets {
            if !sheet.layer_order.is_empty() || !sheet.keyframes.is_empty() {
                return None;
            }
            if !filter.collect_rules(&sheet.rules, device) {
                return None;
            }
        }
        Some(filter)
    }

    fn collect_rules(&mut self, rules: &[crate::stylesheet::CssRule], device: &Device) -> bool {
        use crate::stylesheet::CssRule;
        for rule in rules {
            match rule {
                CssRule::Style(style) => {
                    for selector in &style.selectors {
                        if selector.uses_has() {
                            return false;
                        }
                        for key in index_keys(selector) {
                            match key {
                                IndexKey::Id(s) => {
                                    self.ids.insert(s);
                                }
                                IndexKey::Class(s) => {
                                    self.classes.insert(s);
                                }
                                IndexKey::Tag(s) => {
                                    self.tags.insert(s.to_ascii_lowercase());
                                }
                                IndexKey::Attr(s) => {
                                    self.attrs.insert(s);
                                }
                                IndexKey::Root => {
                                    self.root = true;
                                }
                                IndexKey::Universal => return false,
                            }
                        }
                    }
                }
                CssRule::Media { query, rules } => {
                    if query.matches(device) && !self.collect_rules(rules, device) {
                        return false;
                    }
                }
                CssRule::Supports { rules } | CssRule::Container { rules, .. } => {
                    if !self.collect_rules(rules, device) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Whether `element` could possibly match any rule in the filtered sheets.
    pub fn could_match<E: Element>(&self, element: E, is_root: bool) -> bool {
        if self.root && is_root {
            return true;
        }
        if !self.tags.is_empty() {
            let name = element.local_name();
            if self.tags.contains(name)
                || (name.bytes().any(|b| b.is_ascii_uppercase())
                    && self.tags.contains(&name.to_ascii_lowercase()))
            {
                return true;
            }
        }
        if !self.ids.is_empty() && element.id().is_some_and(|id| self.ids.contains(id)) {
            return true;
        }
        if !self.classes.is_empty()
            && element.attr("class").is_some_and(|list| {
                list.split_ascii_whitespace()
                    .any(|c| self.classes.contains(c))
            })
        {
            return true;
        }
        if !self.attrs.is_empty() && self.attrs.iter().any(|a| element.attr(a).is_some()) {
            return true;
        }
        false
    }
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
            // Stylesheets have no scoping root: `:scope` is `:root` there.
            Simple::Root | Simple::Scope => vec![IndexKey::Root],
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
    fn clone_for_append(&self) -> Self {
        let has_anchors = std::sync::OnceLock::new();
        if let Some(prev) = self.has_anchors.get() {
            let _ = has_anchors.set(prev.clone());
        }
        let nth_ancestor_compounds = std::sync::OnceLock::new();
        if let Some(prev) = self.nth_ancestor_compounds.get() {
            let _ = nth_ancestor_compounds.set(prev.clone());
        }
        let interaction_ancestor_compounds = std::sync::OnceLock::new();
        if let Some(prev) = self.interaction_ancestor_compounds.get() {
            let _ = interaction_ancestor_compounds.set(prev.clone());
        }
        let interaction_sibling_compounds = std::sync::OnceLock::new();
        if let Some(prev) = self.interaction_sibling_compounds.get() {
            let _ = interaction_sibling_compounds.set(prev.clone());
        }
        let has_interaction_cursor_rules = std::sync::OnceLock::new();
        if let Some(&prev) = self.has_interaction_cursor_rules.get() {
            let _ = has_interaction_cursor_rules.set(prev);
        }
        Self {
            keyframes: self.keyframes.clone(),
            selectors: self.selectors.clone(),
            index: self.index.clone(),
            revalidation: self.revalidation.clone(),
            scoped: self.scoped.clone(),
            next_order: self.next_order,
            has_layers: self.has_layers,
            uses_has: self.uses_has,
            uses_sibling_combinators: self.uses_sibling_combinators,
            interaction_sibling_states: self.interaction_sibling_states,
            has_anchors,
            nth_ancestor_compounds,
            interaction_ancestor_compounds,
            interaction_sibling_compounds,
            has_interaction_cursor_rules,
        }
    }

    fn index_sheet(
        &mut self,
        origin: Origin,
        sheet: &Stylesheet,
        scope: u32,
        ranks: Option<&HashMap<Arc<str>, u32>>,
        device: &Device,
        quirks: bool,
        order: &mut u32,
    ) {
        for k in &sheet.keyframes {
            self.keyframes
                .entry(scope)
                .or_default()
                .insert(k.name.clone(), Arc::new(k.clone()));
        }
        sheet.for_each_rule_in_containers(device, |rule, container| {
            let layer = ranks
                .and_then(|ranks| {
                    rule.layer
                        .as_ref()
                        .and_then(|name| ranks.get(name).copied())
                })
                .unwrap_or(UNLAYERED);
            let declarations = &rule.declarations;
            for selector in &rule.selectors {
                let i = self.selectors.len();
                let Some(slot) = pseudo_slot(selector.pseudo_element) else {
                    continue;
                };
                let host = selector.is_host_rule();
                // `:is(:host, .a)` may match both the host and shadow elements.
                let host_only = selector.is_host_only_rule();
                let slotted = selector.slotted.as_deref();
                if scope == ANY_SCOPE || scope == DOCUMENT_SCOPE {
                    // The document tree has no host and no assigned slots.
                    if host_only || slotted.is_some() {
                        continue;
                    }
                    for key in index_keys(selector) {
                        if selector.needs_revalidation() || selector.ancestors_beyond_attributes() {
                            self.revalidation.insert(key.clone(), i);
                        }
                        self.index[slot].insert(key, i);
                    }
                } else {
                    let rules = self.scoped.entry(scope).or_default();
                    if let Some(inner) = slotted {
                        for key in compound_keys(inner) {
                            rules.slotted[slot].insert(key, i);
                        }
                    } else {
                        if host {
                            for key in index_keys(selector) {
                                rules.host[slot].insert(key, i);
                            }
                        }
                        // A `:host` subject alone matches only the featureless host.
                        if !host_only {
                            for key in index_keys(selector) {
                                if selector.needs_revalidation()
                                    || selector.ancestors_beyond_attributes()
                                {
                                    rules.revalidation.insert(key.clone(), i);
                                }
                                rules.index[slot].insert(key, i);
                            }
                        }
                    }
                }
                if !self.uses_has && selector.uses_has() {
                    self.uses_has = true;
                }
                if !self.uses_sibling_combinators && selector.uses_sibling_combinators() {
                    self.uses_sibling_combinators = true;
                }
                if selector.uses_sibling_combinators() {
                    self.interaction_sibling_states |= selector.interaction_sibling_states();
                }
                self.selectors.push(IndexedSelector {
                    selector: selector.clone(),
                    origin,
                    scope,
                    order: *order,
                    layer,
                    ancestor_hashes: ancestor_hashes(selector, quirks),
                    container: container.cloned(),
                    declarations: declarations.clone(),
                    sets_content: declarations.iter().any(|d| d.id == LonghandId::Content),
                });
            }
            *order += 1;
        });
    }

    fn extend_unlayered(
        &mut self,
        sheets: &[(Origin, Arc<Stylesheet>)],
        scopes: &[u32],
        start_sheet: usize,
        device: &Device,
        quirks: bool,
    ) {
        let scope_of = |i: usize, origin: Origin| match origin {
            Origin::Author => scopes.get(i).copied().unwrap_or(DOCUMENT_SCOPE),
            _ => ANY_SCOPE,
        };
        let old_len = self.selectors.len();
        let mut order = self.next_order;
        for (sheet_index, (origin, sheet)) in sheets.iter().enumerate().skip(start_sheet) {
            let scope = scope_of(sheet_index, *origin);
            self.index_sheet(*origin, sheet, scope, None, device, quirks, &mut order);
        }
        self.next_order = order;
        // Incrementally extend cached `has_anchors` and `nth_ancestor_compounds`
        // over only the newly appended selectors so callers avoid re-scanning
        // all 20k+ existing selectors.
        let added = &self.selectors[old_len..];
        if let Some(prev_anchors) = self.has_anchors.take() {
            let next_anchors = match prev_anchors {
                None => None,
                Some(prev) => {
                    let mut all: Option<Vec<crate::selector::HasAnchor>> = None;
                    let mut one = Vec::new();
                    let mut valid = true;
                    for s in added {
                        if !s.selector.uses_has() {
                            continue;
                        }
                        one.clear();
                        if !s.selector.has_anchors(&mut one) {
                            valid = false;
                            break;
                        }
                        let list = all.get_or_insert_with(|| prev.to_vec());
                        for anchor in one.drain(..) {
                            match list.iter_mut().find(|a| {
                                a.selector == anchor.selector
                                    && a.subject == anchor.subject
                                    && a.has_selector == anchor.has_selector
                            }) {
                                Some(known) => known.reach = known.reach.max(anchor.reach),
                                None => list.push(anchor),
                            }
                        }
                    }
                    if !valid {
                        None
                    } else if let Some(list) = all {
                        Some(list.into())
                    } else {
                        Some(prev)
                    }
                }
            };
            let _ = self.has_anchors.set(next_anchors);
        }
        if let Some(prev_nth) = self.nth_ancestor_compounds.take() {
            let mut extra = Vec::new();
            for s in added {
                s.selector.nth_ancestor_compounds(&mut extra);
            }
            let next_nth = if extra.is_empty() {
                prev_nth
            } else {
                let mut combined = prev_nth.to_vec();
                combined.extend(extra);
                combined.into()
            };
            let _ = self.nth_ancestor_compounds.set(next_nth);
        }
        if let Some(prev_ia) = self.interaction_ancestor_compounds.take() {
            let mut extra = Vec::new();
            for s in added {
                s.selector.interaction_ancestor_compounds(&mut extra);
            }
            let next_ia = if extra.is_empty() {
                prev_ia
            } else {
                let mut combined = prev_ia.to_vec();
                for (sel, mask) in extra {
                    if let Some(existing) = combined.iter_mut().find(|(s, _)| *s == sel) {
                        existing.1 |= mask;
                    } else {
                        combined.push((sel, mask));
                    }
                }
                combined.into()
            };
            let _ = self.interaction_ancestor_compounds.set(next_ia);
        }
        if let Some(prev_is) = self.interaction_sibling_compounds.take() {
            let mut extra = Vec::new();
            for s in added {
                if s.selector.uses_sibling_combinators() {
                    s.selector.interaction_sibling_compounds(&mut extra);
                }
            }
            let next_is = if extra.is_empty() {
                prev_is
            } else {
                let mut combined = prev_is.to_vec();
                for (sel, mask) in extra {
                    if let Some(existing) = combined.iter_mut().find(|(s, _)| *s == sel) {
                        existing.1 |= mask;
                    } else {
                        combined.push((sel, mask));
                    }
                }
                combined.into()
            };
            let _ = self.interaction_sibling_compounds.set(next_is);
        }
        if let Some(prev_cursor) = self.has_interaction_cursor_rules.take() {
            let next_cursor = prev_cursor || added.iter().any(is_interaction_cursor_selector);
            let _ = self.has_interaction_cursor_rules.set(next_cursor);
        }
    }

    fn build(
        sheets: &[(Origin, Arc<Stylesheet>)],
        scopes: &[u32],
        device: &Device,
        quirks: bool,
    ) -> Self {
        let mut data = Self::default();
        let scope_of = |i: usize, origin: Origin| match origin {
            Origin::Author => scopes.get(i).copied().unwrap_or(DOCUMENT_SCOPE),
            _ => ANY_SCOPE,
        };
        data.has_layers = sheets.iter().any(|(_, s)| !s.layer_order.is_empty());
        let mut order = 0u32;
        // Layers are ordered per origin and tree.
        let mut ranks: HashMap<(Origin, u32), HashMap<Arc<str>, u32>> = HashMap::new();
        if data.has_layers {
            for (i, (origin, _)) in sheets.iter().enumerate() {
                let key = (*origin, scope_of(i, *origin));
                if ranks.contains_key(&key) {
                    continue;
                }
                let same = sheets
                    .iter()
                    .enumerate()
                    .filter(|(j, (o, _))| (*o, scope_of(*j, *o)) == key)
                    .map(|(_, (_, s))| &**s);
                ranks.insert(key, layer_ranks(same));
            }
        }
        for (sheet_index, (origin, sheet)) in sheets.iter().enumerate() {
            let scope = scope_of(sheet_index, *origin);
            let sheet_ranks = if data.has_layers {
                ranks.get(&(*origin, scope))
            } else {
                None
            };
            data.index_sheet(
                *origin,
                sheet,
                scope,
                sheet_ranks,
                device,
                quirks,
                &mut order,
            );
        }
        data.next_order = order;
        data
    }
}

fn is_interaction_cursor_selector(s: &IndexedSelector) -> bool {
    s.declarations.iter().any(|d| d.id == LonghandId::Cursor) && s.selector.uses_interaction_state()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_interaction_cursor_rules_detects_interaction_cursor_declarations() {
        let mut stylist = Stylist::new(Device::default());
        assert!(!stylist.has_interaction_cursor_rules());
        stylist.rebuild();
        assert!(!stylist.has_interaction_cursor_rules());

        // Non-interaction cursor rules and non-cursor interaction rules return false.
        let benign = Arc::new(Stylesheet::parse(
            "a { cursor: pointer; } \
             a:hover { color: red; } \
             button:disabled { cursor: not-allowed; } \
             .row:hover .cell { background: #eee; }",
        ));
        stylist.add_stylesheet(Origin::Author, benign);
        assert!(!stylist.has_interaction_cursor_rules());
        stylist.rebuild();
        assert!(!stylist.has_interaction_cursor_rules());

        // Appending a sheet with an interaction cursor rule flips to true (both unbuilt and built).
        let hover_cursor = Arc::new(Stylesheet::parse("a:hover { cursor: pointer; }"));
        stylist.add_stylesheet(Origin::Author, hover_cursor);
        assert!(stylist.has_interaction_cursor_rules());
        stylist.rebuild();
        assert!(stylist.has_interaction_cursor_rules());

        // Clearing author sheets resets to false.
        stylist.clear_author_sheets();
        assert!(!stylist.has_interaction_cursor_rules());
        stylist.rebuild();
        assert!(!stylist.has_interaction_cursor_rules());

        // Media-gated interaction cursor rule responds to device changes.
        let media_cursor = Arc::new(Stylesheet::parse(
            "@media (min-width: 1000px) { .card:focus-within button { cursor: grab; } }",
        ));
        stylist.add_stylesheet(Origin::Author, media_cursor);
        stylist.rebuild();
        assert!(!stylist.has_interaction_cursor_rules());
        let wide = Device {
            viewport_width: 1200.,
            ..Device::default()
        };
        assert!(stylist.set_device(wide));
        assert!(stylist.has_interaction_cursor_rules());
        stylist.rebuild();
        assert!(stylist.has_interaction_cursor_rules());
    }
}
