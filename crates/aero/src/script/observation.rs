//! Owned observations of the shared native layout, never a retained DOM borrow.
use super::view::ViewState;
use crate::{
    dom::{Document, Interaction, NodeId, NodeKind},
    protocol,
    render::{BoxFragment, BoxPseudo, Rect},
};
use aero_style::FxHashMap as HashMap;
use aero_style::{
    ComputedStyle, Direction, Display, LonghandId, Position, Visibility, WhiteSpace,
    shorthand_longhands,
};
use std::sync::Arc;

type Owner = (NodeId, Option<BoxPseudo>);
/// Final computed styles by owner, shared with the cascade's tree.
type StyleMap = HashMap<Owner, Arc<ComputedStyle>>;

/// What one document's observations depend on: the document itself (its
/// tree version, interaction state and custom element definitions), the
/// host's own invalidations of it (`epoch`: shadow and slot assignment
/// changes that bypass the version) and its view inputs. Other documents of
/// the agent are not part of it: a document's layout never depends on
/// another document (iframes paint their documents from their own caches).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    document: NodeId,
    version: u64,
    interaction: Interaction,
    defined: usize,
    epoch: u64,
    view: u64,
}

impl Key {
    fn new(document: &Document, view: &ViewState, epoch: u64) -> Self {
        Self {
            document: document.root,
            version: document.connected_version(),
            interaction: document.interaction,
            defined: document.script_state.defined.len(),
            epoch,
            view: view.generation,
        }
    }

    /// True when everything except pointer/focus interaction state matches.
    fn same_geometry(&self, other: &Self) -> bool {
        self.document == other.document
            && self.version == other.version
            && self.defined == other.defined
            && self.epoch == other.epoch
            && self.view == other.view
    }
}

#[derive(Default)]
pub(super) struct ObservationCache {
    key: Option<Key>,
    snapshot: Option<Snapshot>,
    /// Styles without layout for the current key, for reads that need no box
    /// metrics (see `styles`). Dropped once a full snapshot has the key.
    styles: Option<(Key, CachedStyles)>,
    /// The last cascade of this document had `@container` rules, whose
    /// styles depend on layout: style reads go straight to a full snapshot.
    container_rules: Option<NodeId>,
    /// The snapshot was read for layout (`get`), not only through `styles`.
    layout_read: bool,
    /// Style reads are followed by layout reads of the same key (a style-only
    /// cascade was wasted on a key that then needed layout): style reads take
    /// a full snapshot while the previous key also needed layout.
    mixed: bool,
    #[cfg(test)]
    pub builds: usize,
    #[cfg(test)]
    pub style_builds: usize,
}

enum BoxEntry {
    One(u32),
    Many(Vec<u32>),
}

struct BoxIndex {
    raw: Vec<BoxFragment>,
    map: HashMap<Owner, BoxEntry>,
}

impl BoxIndex {
    fn from_raw(raw: Vec<BoxFragment>) -> Self {
        let mut map: HashMap<Owner, BoxEntry> =
            HashMap::with_capacity_and_hasher(raw.len(), Default::default());
        for (i, fragment) in raw.iter().enumerate() {
            let idx = i as u32;
            let owner = (fragment.metrics.node, fragment.metrics.pseudo);
            match map.entry(owner) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(BoxEntry::One(idx));
                }
                std::collections::hash_map::Entry::Occupied(mut e) => match e.get_mut() {
                    BoxEntry::One(first) => {
                        let first = *first;
                        *e.get_mut() = BoxEntry::Many(vec![first, idx]);
                    }
                    BoxEntry::Many(v) => v.push(idx),
                },
            }
        }
        Self { raw, map }
    }

    fn first(&self, owner: &Owner) -> Option<&BoxFragment> {
        let idx = match self.map.get(owner)? {
            BoxEntry::One(i) => *i,
            BoxEntry::Many(v) => *v.first()?,
        };
        self.raw.get(idx as usize)
    }

    fn contains_key(&self, owner: &Owner) -> bool {
        self.map.contains_key(owner)
    }

    fn for_each(&self, owner: &Owner, mut f: impl FnMut(&BoxFragment)) {
        match self.map.get(owner) {
            Some(BoxEntry::One(i)) => {
                if let Some(frag) = self.raw.get(*i as usize) {
                    f(frag);
                }
            }
            Some(BoxEntry::Many(v)) => {
                for &i in v {
                    if let Some(frag) = self.raw.get(i as usize) {
                        f(frag);
                    }
                }
            }
            None => {}
        }
    }
}

pub(super) struct Snapshot {
    raw_boxes: std::sync::Mutex<Vec<BoxFragment>>,
    boxes: std::sync::OnceLock<BoxIndex>,
    /// Populated only when `kept.style_prior()` cannot answer lookups (e.g.
    /// `AERO_NO_MEMO`, `::marker` pseudo-styles, or container query restyles).
    styles: Option<StyleMap>,
    /// The cascade had `@container` rules (see `ObservationCache`).
    container_rules: bool,
    /// The layout's items (without box metrics), whose kept groups are
    /// expanded into `flat` when painting or hit testing first needs them.
    display_list: crate::render::DisplayList,
    flat: std::sync::OnceLock<std::sync::Arc<crate::render::DisplayList>>,
    /// Layout results for the next snapshot of the same document, which
    /// replays the subtrees that did not change.
    kept: Option<protocol::KeptLayout>,
    /// Subresources the layout needed but the view did not have (images,
    /// fonts, stylesheets), for hosts that fetch render inputs.
    missing: Vec<String>,
    /// Whether this snapshot was built with full paint images/SVGs.
    for_paint: bool,
}

enum CachedStyles {
    Table(crate::style::StyleTable),
    Map(StyleMap),
}

impl CachedStyles {
    fn lookup(&self) -> StyleLookup<'_> {
        match self {
            Self::Table(table) => StyleLookup::Table(table),
            Self::Map(map) => StyleLookup::Map(map),
        }
    }
}

#[derive(Clone, Copy)]
enum StyleLookup<'a> {
    Map(&'a StyleMap),
    Prior(&'a crate::style::StylePrior),
    Table(&'a crate::style::StyleTable),
}

impl<'a> StyleLookup<'a> {
    fn get(&self, owner: Owner) -> Option<&'a Arc<ComputedStyle>> {
        match *self {
            Self::Map(map) => map.get(&owner),
            Self::Prior(prior) => prior.style_for(owner.0, owner.1),
            Self::Table(table) => table.box_pseudo_of(owner.0, owner.1),
        }
    }
}

/// Computed styles of a document, from a full snapshot or a style-only
/// cascade; only reads that need no box metrics.
pub(super) struct Styles<'a>(StyleLookup<'a>);

/// The CSSOM View client and scroll areas of an element (`client*`,
/// `scrollWidth/Height`), in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ScrollMetrics {
    pub client_top: f32,
    pub client_left: f32,
    pub client_width: f32,
    pub client_height: f32,
    pub scroll_width: f32,
    pub scroll_height: f32,
}

/// Drops `value` on a background thread. A replaced snapshot frees its display
/// list, boxes and styles (tens of thousands of allocations on large pages),
/// which the script thread need not wait for.
fn drop_later<T: Send + 'static>(value: T) {
    use std::sync::{Mutex, OnceLock, mpsc};
    type Garbage = Box<dyn Send>;
    static QUEUE: OnceLock<Option<Mutex<mpsc::Sender<Garbage>>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (send, receive) = mpsc::channel::<Garbage>();
        std::thread::Builder::new()
            .name("aero-drop".into())
            .spawn(move || receive.into_iter().for_each(drop))
            .ok()
            .map(|_| Mutex::new(send))
    });
    let value: Garbage = Box::new(value);
    match queue.as_ref().and_then(|queue| queue.lock().ok()) {
        Some(queue) => {
            if let Err(mpsc::SendError(value)) = queue.send(value) {
                drop(value);
            }
        }
        None => drop(value),
    }
}

impl ObservationCache {
    /// Whether some layout snapshot of the document was taken.
    pub fn laid_out(&self) -> bool {
        self.snapshot.is_some()
    }
    /// The layout snapshot of `document`. `epoch` counts the host's own
    /// invalidations of the document (see `Key`).
    pub fn get(
        &mut self,
        document: &Document,
        view: &ViewState,
        epoch: u64,
    ) -> anyhow::Result<&Snapshot> {
        self.get_mode(document, view, epoch, false)
    }

    /// Like [`Self::get`], ensuring full CSS images and serialized inline SVGs
    /// are populated for painting.
    pub fn get_for_paint(
        &mut self,
        document: &Document,
        view: &ViewState,
        epoch: u64,
    ) -> anyhow::Result<&Snapshot> {
        self.get_mode(document, view, epoch, true)
    }

    fn get_mode(
        &mut self,
        document: &Document,
        view: &ViewState,
        epoch: u64,
        for_paint: bool,
    ) -> anyhow::Result<&Snapshot> {
        let key = Key::new(document, view, epoch);
        if self.key != Some(key) && self.styles.as_ref().is_some_and(|(k, _)| *k == key) {
            self.mixed = true;
        }
        let for_paint = for_paint || self.snapshot.as_ref().is_some_and(|s| s.for_paint);
        self.snapshot(document, view, key, for_paint)?;
        self.layout_read = true;
        Ok(self.snapshot.as_ref().expect("matching observation"))
    }

    /// Like [`Self::get`], but reuses the existing snapshot when only
    /// `:hover`/`:active`/`:focus` interaction state changed (no DOM, viewport
    /// or resource changes). Used for pointer-down caret placement against the
    /// already-painted frame the user clicked.
    pub fn get_reuse_interaction(
        &mut self,
        document: &Document,
        view: &ViewState,
        epoch: u64,
    ) -> anyhow::Result<&Snapshot> {
        let key = Key::new(document, view, epoch);
        if self.snapshot.is_some() && self.key.is_some_and(|k| k.same_geometry(&key)) {
            return Ok(self.snapshot.as_ref().expect("checked"));
        }
        self.get(document, view, epoch)
    }

    /// Computed `cursor` keyword for `node`, never forcing a full layout (even
    /// on `@container` pages) and avoiding building a full `StyleMap` when
    /// `prepare_styles` runs.
    pub fn cursor_of(
        &mut self,
        document: &Document,
        view: &ViewState,
        epoch: u64,
        node: NodeId,
    ) -> anyhow::Result<String> {
        let key = Key::new(document, view, epoch);
        if self.key == Some(key)
            && let Some(snapshot) = self.snapshot.as_ref()
        {
            return Ok(Styles(snapshot.style_lookup()).resolved(node, "", "cursor"));
        }
        if let Some((k, styles)) = self.styles.as_ref()
            && *k == key
        {
            return Ok(Styles(styles.lookup()).resolved(node, "", "cursor"));
        }
        // When only pointer/focus interaction state changed and no rule sets
        // `cursor` under an interaction pseudo-class, reuse the prior snapshot's
        // cursor in O(1) instead of running a duplicate cascade before `paint()`.
        if let Some(prev_key) = self.key
            && prev_key.same_geometry(&key)
            && let Some(snapshot) = self.snapshot.as_ref()
            && snapshot
                .kept
                .as_ref()
                .is_some_and(|kept| !kept.has_interaction_cursor_rules())
        {
            return Ok(Styles(snapshot.style_lookup()).resolved(node, "", "cursor"));
        }
        let inputs = &view.inputs;
        let previous = self.snapshot.as_ref().and_then(|s| s.kept.as_ref());
        let styled = protocol::prepare_styles(
            document,
            inputs.width,
            inputs.height,
            view.resource_url(),
            &inputs.resources,
            previous,
        )?;
        let cursor = match styled.as_ref().and_then(|styled| {
            let elem = crate::style::DomElement::new(document, node)?;
            styled.style_for(elem)
        }) {
            Some(style) => super::computed_style::value(style, None, LonghandId::Cursor),
            None => String::new(),
        };
        if let Some(table) = styled.and_then(|styled| styled.table) {
            self.styles = Some((key, CachedStyles::Table(table)));
        }
        Ok(cursor)
    }

    fn snapshot(
        &mut self,
        document: &Document,
        view: &ViewState,
        key: Key,
        for_paint: bool,
    ) -> anyhow::Result<()> {
        let need_upgrade = for_paint && self.snapshot.as_ref().is_some_and(|s| !s.for_paint);
        if self.key != Some(key) || need_upgrade {
            // A failed observation must not poison a previously valid entry.
            let previous = self.snapshot.as_ref().and_then(|s| s.kept.as_ref());
            let snapshot = Snapshot::build(document, view, previous, for_paint)?;
            self.container_rules = snapshot.container_rules.then_some(document.root);
            if let Some(old) = self.snapshot.replace(snapshot) {
                drop_later(old);
            }
            self.key = Some(key);
            self.styles = None;
            self.layout_read = false;
            #[cfg(test)]
            {
                self.builds += 1;
            }
        }
        Ok(())
    }

    /// The computed styles of `document` for reads that need no box metrics
    /// (`layout_independent`): the current snapshot's when it is up to date,
    /// else those of a cascade without layout, resources or paint. On documents
    /// with `@container` rules, falls back to a full snapshot only when `node`
    /// (or an ancestor) is a query container (`container-type != normal`).
    pub fn styles_for(
        &mut self,
        document: &Document,
        view: &ViewState,
        epoch: u64,
        node: Option<NodeId>,
    ) -> anyhow::Result<Styles<'_>> {
        let key = Key::new(document, view, epoch);
        let current = self.styles.as_ref().is_some_and(|(k, _)| *k == key);
        if self.mixed && self.key != Some(key) && !current && !self.layout_read {
            // The previous key's snapshot served only style reads.
            self.mixed = false;
        }
        let interaction_only =
            self.snapshot.is_some() && self.key.is_some_and(|k| k.same_geometry(&key));
        if self.key != Some(key)
            && !current
            && !self.mixed
            && (self.container_rules != Some(document.root) || interaction_only || node.is_some())
        {
            let inputs = &view.inputs;
            let previous = self.snapshot.as_ref().and_then(|s| s.kept.as_ref());
            let styled = protocol::prepare_styles(
                document,
                inputs.width,
                inputs.height,
                view.resource_url(),
                &inputs.resources,
                previous,
            )?;
            #[cfg(test)]
            {
                self.style_builds += 1;
            }
            let has_containers = styled.as_ref().is_some_and(|s| s.has_container_rules);
            self.container_rules = has_containers.then_some(document.root);
            if !has_containers || node.is_some() || interaction_only {
                self.styles = Some((key, cached_styles(document, styled)));
            }
        }
        if self.styles.as_ref().is_some_and(|(k, _)| *k == key) {
            let needs_layout = self.container_rules == Some(document.root)
                && !interaction_only
                && node.is_none_or(|n| {
                    let (_, styles) = self.styles.as_ref().expect("matching styles");
                    has_query_container_ancestor(document, styles.lookup(), n)
                });
            if !needs_layout {
                let (_, styles) = self.styles.as_ref().expect("matching styles");
                return Ok(Styles(styles.lookup()));
            }
        }
        self.snapshot(document, view, key, false)?;
        Ok(Styles(
            self.snapshot
                .as_ref()
                .expect("matching observation")
                .style_lookup(),
        ))
    }

    #[cfg(test)]
    pub fn styles(
        &mut self,
        document: &Document,
        view: &ViewState,
        epoch: u64,
    ) -> anyhow::Result<Styles<'_>> {
        self.styles_for(document, view, epoch, None)
    }
}

fn has_query_container_ancestor(
    document: &Document,
    lookup: StyleLookup<'_>,
    node: NodeId,
) -> bool {
    let flat = document.has_shadow_trees();
    let mut current = Some(node);
    while let Some(id) = current {
        if lookup
            .get((id, None))
            .is_some_and(|s| s.container_type != aero_style::ContainerType::Normal)
        {
            return true;
        }
        current = flat
            .then(|| document.flat_parent(id))
            .flatten()
            .or_else(|| document.shadow_including_parent(id));
    }
    false
}

/// Whether a `getComputedStyle` read of `property` resolves from computed
/// styles alone: custom properties and longhands whose resolved value is
/// never a used value (CSSOM §resolved values: sizes, margins and paddings
/// are, and so are the transform values that depend on the border box).
pub(super) fn layout_independent(property: &str) -> bool {
    if property.starts_with("--") {
        return true;
    }
    shorthand_longhands(&property.to_ascii_lowercase()).is_none_or(|ids| {
        ids.into_iter()
            .all(|id| !uses_metrics(id) && !uses_metrics(id.mirrored()))
    })
}

fn uses_metrics(id: LonghandId) -> bool {
    super::computed_style::uses_metrics(id)
}

fn cached_styles(
    document: &Document,
    styled: Option<crate::style::StyledDocument<'_>>,
) -> CachedStyles {
    if let Some(styled) = styled {
        if let Some(table) = styled.table {
            return CachedStyles::Table(table);
        }
        return CachedStyles::Map(style_map(document, Some(styled)));
    }
    CachedStyles::Map(StyleMap::default())
}

fn style_map(document: &Document, styled: Option<crate::style::StyledDocument<'_>>) -> StyleMap {
    let Some(styled) = styled else {
        return StyleMap::default();
    };
    let mut styles = StyleMap::default();
    styled.for_each_owner_style(document, |id, pseudo, style| {
        styles.insert((id, pseudo.map(Into::into)), style.clone());
    });
    styles
}

impl Styles<'_> {
    pub fn names(&self, node: NodeId, pseudo: &str) -> Vec<String> {
        names(self.0, node, pseudo)
    }

    /// As `Snapshot::resolved`, for `layout_independent` properties only.
    pub fn resolved(&self, node: NodeId, pseudo: &str, property: &str) -> String {
        debug_assert!(layout_independent(property));
        resolved(self.0, None, node, pseudo, property)
    }
}

/// `AERO_VERIFY_MEMO`: lays the document out again without kept results and
/// reports where that differs from `list` (debugging aid for `LayoutMemo`).
fn verify_memo(
    document: &Document,
    view: &ViewState,
    list: &crate::render::DisplayList,
    styles: &StyleMap,
) {
    let inputs = &view.inputs;
    let Ok(fresh) = protocol::prepare_layout(
        document,
        inputs.width,
        inputs.height,
        view.resource_url(),
        &inputs.resources,
        false,
    ) else {
        return;
    };
    let fresh_styles = style_map(document, fresh.styled);
    let fresh = fresh.display_list;
    crate::render::memo_check::checked();
    let differing = fresh_styles
        .iter()
        .filter(|(owner, style)| styles.get(owner).is_none_or(|kept| kept != *style))
        .count();
    if differing > 0 || fresh_styles.len() != styles.len() {
        crate::render::memo_check::mismatch();
        eprintln!(
            "AERO_VERIFY_MEMO style mismatch: {differing} differing, {} vs {} fresh",
            styles.len(),
            fresh_styles.len()
        );
    }
    // Image indices differ when kept items index the previous layout's list
    // (appended to this one); compare the images they name.
    let show = |l: &crate::render::DisplayList| {
        use crate::render::DisplayItem as D;
        let item = |i: &D| {
            let mut i = i.clone();
            let image = match &mut i {
                D::Image { image, .. }
                | D::MaskedColor { image, .. }
                | D::BackgroundImage { image, .. } => Some(std::mem::take(image)),
                _ => None,
            };
            let named = image
                .and_then(|n| l.images.get(n))
                .map(|img| (img.width(), img.height()));
            round_numbers(&format!("{i:?} {named:?}"))
        };
        (
            l.items.iter().map(item).collect::<Vec<_>>(),
            l.boxes
                .iter()
                .map(|b| round_numbers(&format!("{:?}", b.metrics)))
                .collect::<Vec<_>>(),
            l.content_height,
        )
    };
    let (a, b) = (show(list), show(&fresh));
    if a != b {
        crate::render::memo_check::mismatch();
        let first = a.0.iter().zip(&b.0).position(|(x, y)| x != y);
        eprintln!(
            "AERO_VERIFY_MEMO mismatch: items {} vs {} fresh, boxes {} vs {}, height {} vs {}, first differing item {first:?}: {:?} vs {:?}",
            a.0.len(),
            b.0.len(),
            a.1.len(),
            b.1.len(),
            a.2,
            b.2,
            first.map(|i| &a.0[i]),
            first.map(|i| &b.0[i]),
        );
        let first_box = a.1.iter().zip(&b.1).position(|(x, y)| x != y);
        if let Some(i) = first_box {
            eprintln!("  first differing box {i}: {} vs {}", a.1[i], b.1[i]);
        }
    }
}

/// `text` with each decimal number rounded to 0.01 (kept results are placed by
/// summed offsets, which may differ from a fresh layout in the last bit).
fn round_numbers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail
            .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == 'e' || c == '-'))
            .unwrap_or(tail.len());
        let number = &tail[..end];
        match number.parse::<f64>() {
            Ok(value) if number.contains('.') => out.push_str(&format!("{value:.2}")),
            _ => out.push_str(number),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

impl Snapshot {
    fn build(
        document: &Document,
        view: &ViewState,
        previous: Option<&protocol::KeptLayout>,
        for_paint: bool,
    ) -> anyhow::Result<Self> {
        let inputs = &view.inputs;
        let (mut prepared, kept) = protocol::prepare_layout_kept(
            document,
            inputs.width,
            inputs.height,
            view.resource_url(),
            &inputs.resources,
            false,
            for_paint,
            // AERO_NO_MEMO: lay out from scratch each time (for comparisons).
            (std::env::var_os("AERO_NO_MEMO").is_none())
                .then_some((previous, view.resource_generation)),
        )?;
        let container_rules = prepared.container_rules;
        let missing = std::mem::take(&mut prepared.missing_resources);
        let verify = previous.is_some() && std::env::var_os("AERO_VERIFY_MEMO").is_some();
        let has_marker = prepared.styled.as_ref().is_some_and(|s| {
            s.tree
                .pseudo_styles
                .keys()
                .any(|(_, p)| *p == aero_style::PseudoElement::Marker)
        });
        let can_use_prior =
            !verify && !has_marker && kept.as_ref().and_then(|k| k.style_prior()).is_some();
        let styles = if can_use_prior {
            None
        } else {
            Some(style_map(document, prepared.styled.take()))
        };
        if verify {
            let mut flat = crate::render::flatten_kept_list(document, &prepared.display_list);
            flat.boxes = std::mem::take(&mut prepared.display_list.boxes);
            verify_memo(
                document,
                view,
                &flat,
                styles.as_ref().expect("built for verify"),
            );
            prepared.display_list.boxes = flat.boxes;
        }
        let raw_boxes = std::mem::take(&mut prepared.display_list.boxes);
        Ok(Self {
            raw_boxes: std::sync::Mutex::new(raw_boxes),
            boxes: std::sync::OnceLock::new(),
            styles,
            container_rules,
            display_list: prepared.display_list,
            flat: std::sync::OnceLock::new(),
            kept,
            missing,
            for_paint,
        })
    }

    fn boxes(&self) -> &BoxIndex {
        self.boxes.get_or_init(|| {
            let raw = std::mem::take(
                &mut *self
                    .raw_boxes
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()),
            );
            BoxIndex::from_raw(raw)
        })
    }

    fn style_lookup(&self) -> StyleLookup<'_> {
        if let Some(map) = &self.styles {
            StyleLookup::Map(map)
        } else if let Some(prior) = self.kept.as_ref().and_then(|k| k.style_prior()) {
            StyleLookup::Prior(prior)
        } else {
            static EMPTY: std::sync::OnceLock<StyleMap> = std::sync::OnceLock::new();
            StyleLookup::Map(EMPTY.get_or_init(StyleMap::default))
        }
    }

    /// Subresources the layout needed but the view did not supply.
    pub fn missing(&self) -> &[String] {
        &self.missing
    }

    /// The content box size of an element's first box fragment (an iframe's
    /// viewport), if it has one.
    pub fn content_size(&self, node: NodeId) -> Option<(f32, f32)> {
        let fragment = self.boxes().first(&(node, None))?;
        Some(fragment.metrics.content_size)
    }

    /// The content box of an element's first box fragment in document
    /// coordinates (where an iframe paints its document).
    pub fn content_box(&self, node: NodeId) -> Option<Rect> {
        Some(self.boxes().first(&(node, None))?.metrics.content_box())
    }

    /// The paint items of the document, for compositing into its embedder
    /// (`document` is the snapshot's, unchanged since).
    pub fn display_list(&self, document: &Document) -> &crate::render::DisplayList {
        self.flat.get_or_init(|| {
            std::sync::Arc::new(crate::render::flatten_kept_list(
                document,
                &self.display_list,
            ))
        })
    }

    /// Shared handle to the flattened display list (zero-copy when no
    /// selection/find/iframe/scrollbar mutations are needed).
    pub fn display_list_arc(
        &self,
        document: &Document,
    ) -> std::sync::Arc<crate::render::DisplayList> {
        std::sync::Arc::clone(self.flat.get_or_init(|| {
            std::sync::Arc::new(crate::render::flatten_kept_list(
                document,
                &self.display_list,
            ))
        }))
    }

    /// The topmost node hit at viewport point (`x`, `y`), as `node_at`
    /// reports it (text nodes for text).
    pub fn node_at(
        &self,
        document: &Document,
        x: f32,
        y: f32,
        scroll: f32,
        height: f32,
    ) -> Option<NodeId> {
        self.display_list(document)
            .node_at(x, y, scroll, &document.scroll_offsets, height)
    }

    /// Client and scroll areas. The root element's client area is the
    /// viewport and its scroll area the document's; other elements have a
    /// padding-box client area (no scrollbars) and a scroll area that covers
    /// The element's client and scroll areas: its own padding box, and (when
    /// `need_scroll` is true) the union of its padding box with its descendants'
    /// border boxes plus the end padding. Elements with no box or only inline
    /// boxes report zeros.
    pub fn scroll_metrics(
        &self,
        document: &Document,
        node: NodeId,
        viewport: (f32, f32),
    ) -> ScrollMetrics {
        self.scroll_metrics_mode(document, node, viewport, true)
    }

    pub fn scroll_metrics_mode(
        &self,
        document: &Document,
        node: NodeId,
        viewport: (f32, f32),
        need_scroll: bool,
    ) -> ScrollMetrics {
        let root = document
            .children(document.root)
            .find(|id| matches!(document.node(*id).kind, NodeKind::Element(_)));
        if root == Some(node) {
            let width = self.display_list.width.max(viewport.0 as u32) as f32;
            return ScrollMetrics {
                client_width: viewport.0,
                client_height: viewport.1,
                scroll_width: width.max(viewport.0),
                scroll_height: self.display_list.content_height.max(viewport.1),
                ..Default::default()
            };
        }
        let boxes = self.boxes();
        let Some(first) = boxes.first(&(node, None)) else {
            return ScrollMetrics::default();
        };
        let metrics = &first.metrics;
        if metrics.inline {
            return ScrollMetrics::default();
        }
        let [top, right, bottom, left] = metrics.border;
        let (x, y) = (metrics.border_box.x + left, metrics.border_box.y + top);
        let width = (metrics.border_box.width - left - right).max(0.);
        let height = (metrics.border_box.height - top - bottom).max(0.);
        if !need_scroll {
            return ScrollMetrics {
                client_top: top,
                client_left: left,
                client_width: width,
                client_height: height,
                scroll_width: width,
                scroll_height: height,
            };
        }
        let (mut extent_x, mut extent_y) = (x + width, y + height);
        let mut pending: Vec<NodeId> = document.children(node).collect();
        while let Some(id) = pending.pop() {
            boxes.for_each(&(id, None), |fragment| {
                let rect = fragment.metrics.border_box;
                extent_x = extent_x.max(rect.x + rect.width + metrics.padding[1]);
                extent_y = extent_y.max(rect.y + rect.height + metrics.padding[2]);
            });
            pending.extend(document.children(id));
        }
        ScrollMetrics {
            client_top: top,
            client_left: left,
            client_width: width,
            client_height: height,
            scroll_width: extent_x - x,
            scroll_height: extent_y - y,
        }
    }

    /// The overlay scrollbar thumbs of scroll container `node` at scroll
    /// position `offset`, in document coordinates: one per `overflow` auto or
    /// scroll axis whose content overflows, inside its padding box.
    pub fn scrollbar_thumbs(
        &self,
        document: &Document,
        node: NodeId,
        viewport: (f32, f32),
        offset: (f32, f32),
    ) -> Vec<Rect> {
        const THICKNESS: f32 = 6.;
        const INSET: f32 = 2.;
        const MIN_LENGTH: f32 = 20.;
        let Some(style) = self.style_lookup().get((node, None)) else {
            return Vec::new();
        };
        let scrolls_y = matches!(
            style.overflow_y,
            aero_style::Overflow::Auto | aero_style::Overflow::Scroll
        );
        let scrolls_x = matches!(
            style.overflow_x,
            aero_style::Overflow::Auto | aero_style::Overflow::Scroll
        );
        if !scrolls_y && !scrolls_x {
            return Vec::new();
        }
        let Some(first) = self.boxes().first(&(node, None)) else {
            return Vec::new();
        };
        let m = self.scroll_metrics(document, node, viewport);
        let (x, y) = (
            first.metrics.border_box.x + m.client_left,
            first.metrics.border_box.y + m.client_top,
        );
        // The thumb's start and length along a track of the client size.
        let thumb = |client: f32, scroll: f32, offset: f32| {
            let track = client - 2. * INSET;
            let length = (track * client / scroll).max(MIN_LENGTH);
            let progress = (offset / (scroll - client)).clamp(0., 1.);
            (INSET + progress * (track - length), length)
        };
        let mut thumbs = Vec::new();
        if scrolls_y && m.scroll_height > m.client_height + 0.5 && m.client_height > 2. * MIN_LENGTH
        {
            let (start, length) = thumb(m.client_height, m.scroll_height, offset.1);
            thumbs.push(Rect {
                x: x + m.client_width - INSET - THICKNESS,
                y: y + start,
                width: THICKNESS,
                height: length,
            });
        }
        if scrolls_x && m.scroll_width > m.client_width + 0.5 && m.client_width > 2. * MIN_LENGTH {
            let (start, length) = thumb(m.client_width, m.scroll_width, offset.0);
            thumbs.push(Rect {
                x: x + start,
                y: y + m.client_height - INSET - THICKNESS,
                width: length,
                height: THICKNESS,
            });
        }
        thumbs
    }

    pub fn rects(
        &self,
        node: NodeId,
        scroll: f32,
        offsets: &crate::render::ScrollOffsets,
        height: f32,
    ) -> Vec<Rect> {
        let mut rects = Vec::new();
        self.boxes().for_each(&(node, None), |fragment| {
            rects.push(fragment.client_rect(scroll, offsets, height));
        });
        rects
    }

    #[cfg(test)]
    pub fn names(&self, node: NodeId, pseudo: &str) -> Vec<String> {
        names(self.style_lookup(), node, pseudo)
    }

    pub fn resolved(&self, node: NodeId, pseudo: &str, property: &str) -> String {
        let boxes = (!layout_independent(property)).then(|| self.boxes());
        resolved(self.style_lookup(), boxes, node, pseudo, property)
    }
}

fn owner(node: NodeId, pseudo: &str) -> Option<Owner> {
    Some((
        node,
        match pseudo {
            ":before" | "::before" => Some(BoxPseudo::Before),
            ":after" | "::after" => Some(BoxPseudo::After),
            "::marker" => Some(BoxPseudo::Marker),
            value if !value.starts_with(':') => None,
            _ => return None,
        },
    ))
}

fn names(styles: StyleLookup<'_>, node: NodeId, pseudo: &str) -> Vec<String> {
    let Some(style) = owner(node, pseudo).and_then(|owner| styles.get(owner)) else {
        return Vec::new();
    };
    let mut names = supported_longhands().to_vec();
    names.extend(
        style
            .custom_properties
            .iter()
            .flat_map(|map| map.keys().map(ToString::to_string)),
    );
    names
}

/// The resolved value of `property`; `boxes` gives the used box metrics,
/// absent only for `layout_independent` properties.
fn resolved(
    styles: StyleLookup<'_>,
    boxes: Option<&BoxIndex>,
    node: NodeId,
    pseudo: &str,
    property: &str,
) -> String {
    let Some(owner) = owner(node, pseudo) else {
        return String::new();
    };
    let Some(style) = styles.get(owner) else {
        return String::new();
    };
    if property.starts_with("--") {
        return style
            .custom_properties
            .as_ref()
            .and_then(|map| map.get(property))
            .map_or(String::new(), ToString::to_string);
    }
    let property = property.to_ascii_lowercase();
    let Some(ids) = shorthand_longhands(&property) else {
        return String::new();
    };
    let metrics = boxes
        .and_then(|boxes| boxes.first(&owner))
        .map(|fragment| &fragment.metrics);
    let values: Vec<_> = ids
        .into_iter()
        .map(|id| {
            let id = if style.direction == Direction::Rtl
                && (property.contains("-inline-")
                    || property.starts_with("border-start-")
                    || property.starts_with("border-end-"))
            {
                id.mirrored()
            } else {
                id
            };
            super::computed_style::value(style, metrics, id)
        })
        .collect();
    if values.len() == 1 {
        return values[0].clone();
    }
    // Common axis/side shorthands share their resolved longhand values.
    // Complex shorthand canonicalization remains separate from longhands.
    if matches!(
        property.as_str(),
        "margin" | "padding" | "inset" | "border-width" | "border-style" | "border-color"
    ) {
        let mut n = values.len();
        if n == 4 && values[3] == values[1] {
            n = 3;
        }
        if n == 3 && values[2] == values[0] {
            n = 2;
        }
        if n == 2 && values[1] == values[0] {
            n = 1;
        }
        return values[..n].join(" ");
    }
    if values.len() == 2
        && (property.contains("-inline")
            || property.contains("-block")
            || matches!(property.as_str(), "overflow" | "gap" | "grid-gap"))
    {
        return if values[0] == values[1] {
            values[0].clone()
        } else {
            values.join(" ")
        };
    }
    String::new()
}

/// One piece of `innerText` output: text (collapsible when its white-space
/// collapses) or a required line break count.
enum TextItem {
    Text(String, bool),
    Break(u8),
}

impl Snapshot {
    /// HTML `innerText` of an element that is being rendered (None when it is
    /// not, so the caller falls back to its text content): text in tree order
    /// with CSS white-space collapsing, `<br>` as a newline, block-level boxes
    /// as one required line break, `<p>` as two, tabs between table cells and
    /// newlines between rows; hidden and undisplayed content is skipped.
    pub fn inner_text(&self, document: &Document, node: NodeId) -> Option<String> {
        let style = self.style_lookup().get((node, None))?;
        if style.display == Display::None || !self.boxes().contains_key(&(node, None)) {
            return None;
        }
        let mut items = Vec::new();
        self.collect_text(document, node, style, &mut items);
        let mut output = String::new();
        let mut pending = 0u8;
        let mut collapsible_end = false;
        for item in items {
            match item {
                TextItem::Break(count) => pending = pending.max(count),
                TextItem::Text(text, collapsible) => {
                    let mut text = text.as_str();
                    if text.is_empty() {
                        continue;
                    }
                    if pending > 0 && !output.is_empty() {
                        if collapsible_end {
                            output.truncate(output.trim_end_matches(' ').len());
                        }
                        output.extend(std::iter::repeat_n('\n', usize::from(pending)));
                    }
                    pending = 0;
                    if collapsible && (output.is_empty() || output.ends_with(['\n', ' '])) {
                        text = text.trim_start_matches(' ');
                    }
                    output.push_str(text);
                    collapsible_end = collapsible;
                }
            }
        }
        if collapsible_end {
            output.truncate(output.trim_end_matches(' ').len());
        }
        Some(output)
    }

    fn collect_text(
        &self,
        document: &Document,
        node: NodeId,
        style: &ComputedStyle,
        items: &mut Vec<TextItem>,
    ) {
        for child in document.children(node) {
            match &document.node(child).kind {
                NodeKind::Text(text) => {
                    if style.visibility != Visibility::Visible {
                        continue;
                    }
                    let collapsible = matches!(
                        style.white_space,
                        WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine
                    );
                    items.push(TextItem::Text(
                        collapse_white_space(text, style.white_space),
                        collapsible,
                    ));
                }
                NodeKind::Element(element) => {
                    let Some(child_style) = self.style_lookup().get((child, None)) else {
                        continue;
                    };
                    if child_style.display == Display::None {
                        continue;
                    }
                    let html = &*element.name.ns == "http://www.w3.org/1999/xhtml";
                    let local = &*element.name.local;
                    if html && local == "br" {
                        items.push(TextItem::Text("\n".into(), false));
                        continue;
                    }
                    // Replaced and form controls contribute no text.
                    if html
                        && matches!(
                            local,
                            "textarea"
                                | "select"
                                | "input"
                                | "video"
                                | "audio"
                                | "canvas"
                                | "iframe"
                                | "object"
                                | "img"
                        )
                    {
                        continue;
                    }
                    let display = child_style.display;
                    let paragraph = html && local == "p";
                    let block = !display.is_inline_level()
                        && !matches!(
                            display,
                            Display::Contents | Display::TableCell | Display::TableRow
                        );
                    let breaks = if paragraph { 2 } else { u8::from(block) };
                    if breaks > 0 {
                        items.push(TextItem::Break(breaks));
                    }
                    self.collect_text(document, child, child_style, items);
                    if breaks > 0 {
                        items.push(TextItem::Break(breaks));
                    }
                    let later_sibling = |wanted: Display| {
                        std::iter::successors(document.node(child).next_sibling, |&id| {
                            document.node(id).next_sibling
                        })
                        .any(|id| {
                            self.style_lookup()
                                .get((id, None))
                                .is_some_and(|s| s.display == wanted)
                        })
                    };
                    if display == Display::TableCell && later_sibling(Display::TableCell) {
                        items.push(TextItem::Text("\t".into(), false));
                    }
                    if display == Display::TableRow && later_sibling(Display::TableRow) {
                        items.push(TextItem::Break(1));
                    }
                }
                _ => {}
            }
        }
    }

    /// The `offset*` metrics of an element: its offsetParent and its border
    /// box's position (relative to the offsetParent's padding edge, or the
    /// initial containing block when that is null or the body) and size, all
    /// ignoring transforms. None when the element has no box.
    pub fn offset(&self, document: &Document, node: NodeId) -> Option<(Option<NodeId>, Rect)> {
        let boxes = self.boxes();
        let first = boxes.first(&(node, None))?.metrics.border_box;
        let (mut right, mut bottom) = (first.x + first.width, first.y + first.height);
        boxes.for_each(&(node, None), |fragment| {
            let rect = fragment.metrics.border_box;
            right = right.max(rect.x + rect.width);
            bottom = bottom.max(rect.y + rect.height);
        });
        let html_name = |id: NodeId, names: &[&str]| {
            matches!(&document.node(id).kind, NodeKind::Element(e)
                if &*e.name.ns == "http://www.w3.org/1999/xhtml" && names.contains(&&*e.name.local))
        };
        let styles = self.style_lookup();
        let style = styles.get((node, None));
        let fixed = style.is_some_and(|s| s.position == Position::Fixed);
        let mut parent = None;
        if !fixed && !html_name(node, &["body", "html"]) {
            let positioned = style.is_some_and(|s| s.position != Position::Static);
            let mut ancestor = document.node(node).parent;
            while let Some(id) = ancestor {
                if let Some(ancestor_style) = styles.get((id, None))
                    && (ancestor_style.position != Position::Static
                        || html_name(id, &["body"])
                        || (!positioned && html_name(id, &["td", "th", "table"])))
                {
                    parent = Some(id);
                    break;
                }
                ancestor = document.node(id).parent;
            }
        }
        let origin = parent
            .filter(|&id| !html_name(id, &["body"]))
            .and_then(|id| boxes.first(&(id, None)))
            .map_or((0., 0.), |fragment| {
                let metrics = &fragment.metrics;
                (
                    metrics.border_box.x + metrics.border[3],
                    metrics.border_box.y + metrics.border[0],
                )
            });
        Some((
            parent,
            Rect {
                x: first.x - origin.0,
                y: first.y - origin.1,
                width: right - first.x,
                height: bottom - first.y,
            },
        ))
    }
}

/// CSS white-space processing of one text node: collapsible runs become one
/// space (pre-line keeps its newlines, without the spaces around them).
fn collapse_white_space(text: &str, white_space: WhiteSpace) -> String {
    let preserve_newlines = match white_space {
        WhiteSpace::Normal | WhiteSpace::Nowrap => false,
        WhiteSpace::PreLine => true,
        _ => return text.replace("\r\n", "\n"),
    };
    let mut output = String::with_capacity(text.len());
    let mut space = false;
    for ch in text.chars() {
        if ch == '\n' && preserve_newlines {
            output.truncate(output.trim_end_matches(' ').len());
            output.push('\n');
            space = true;
        } else if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C') {
            if !space {
                output.push(' ');
            }
            space = true;
        } else {
            output.push(ch);
            space = false;
        }
    }
    // Spaces after a preserved newline collapse away.
    if preserve_newlines {
        output = output.replace("\n ", "\n");
    }
    output
}

fn supported_longhands() -> &'static [String] {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        super::cssom::properties()
            .into_iter()
            .filter(|name| shorthand_longhands(name).is_some_and(|ids| ids.len() == 1))
            .collect()
    })
}

pub(super) fn rect_json(rect: Rect) -> serde_json::Value {
    // JSON cannot encode nonfinite native results. Preserve the unrestricted
    // double value through a string rather than accidentally turning null into 0.
    let number = |value: f32| {
        if value.is_finite() {
            serde_json::json!(value)
        } else {
            serde_json::json!(if value.is_nan() {
                "NaN"
            } else if value.is_sign_negative() {
                "-Infinity"
            } else {
                "Infinity"
            })
        }
    };
    serde_json::json!({ "x":number(rect.x), "y":number(rect.y),
        "width":number(rect.width), "height":number(rect.height) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{ScriptView, ScriptViewport};

    #[test]
    fn json_geometry_preserves_nonfinite_values_across_the_ffi_boundary() {
        let value = rect_json(Rect {
            x: f32::NAN,
            y: f32::INFINITY,
            width: f32::NEG_INFINITY,
            height: 0.,
        });
        assert_eq!(value["x"], "NaN");
        assert_eq!(value["y"], "Infinity");
        assert_eq!(value["width"], "-Infinity");
        assert_eq!(value["height"], 0.);
    }

    #[test]
    fn public_style_reads_use_final_metrics_and_refresh_without_retaining_borrows() {
        let mut document=crate::parser::parse(br#"<!doctype html><style>
            body{margin:0} #parent{width:200px;container-type:inline-size;--Inherited:yes}
            #box{width:50%;height:30px;padding:5px 10px;border:2px solid;line-height:1.5;transform:scale(2);--Answer:blue;--cycle:var(--cycle)}
            #box::before{content:'hello';display:block;width:30px;height:10px;color:rgb(2,3,4)}
            #query{width:10px} @container(min-width:150px){#query{width:77px}}
            </style><div id=parent><div id=box></div><div id=query></div></div>"#).unwrap();
        let box_node = document.get_element_by_id("box").unwrap();
        let parent = document.get_element_by_id("parent").unwrap();
        let query = document.get_element_by_id("query").unwrap();
        let view = ViewState::new(Default::default()).unwrap();
        let mut cache = ObservationCache::default();
        let snapshot = cache.get(&document, &view, 0).unwrap();
        for (name, expected) in [
            ("width", "100px"),
            ("height", "30px"),
            ("padding", "5px 10px"),
            ("line-height", "24px"),
            ("transform", "matrix(2, 0, 0, 2, 0, 0)"),
            ("--Answer", "blue"),
            ("--Inherited", "yes"),
        ] {
            assert_eq!(snapshot.resolved(box_node, "", name), expected, "{name}");
        }
        assert_eq!(snapshot.resolved(query, "", "width"), "77px");
        assert_eq!(
            snapshot.rects(box_node, 0., &Default::default(), 600.)[0].width,
            248.
        );
        assert_eq!(snapshot.resolved(box_node, "::before", "width"), "30px");
        assert_eq!(
            snapshot.resolved(box_node, ":before", "content"),
            "\"hello\""
        );
        assert_eq!(snapshot.resolved(box_node, "::bogus", "width"), "");
        assert!(snapshot.names(box_node, "::bogus").is_empty());
        assert_eq!(snapshot.resolved(box_node, "", "--cycle"), "");
        let names = snapshot.names(box_node, "");
        assert!(!names.iter().any(|name| name == "--cycle"));
        let ordinary: Vec<_> = names
            .iter()
            .filter(|name| !name.starts_with("--"))
            .collect();
        assert!(ordinary.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            cache.builds, 1,
            "all property/geometry reads share a layout"
        );
        document
            .set_attribute(parent, "style", "width:240px")
            .unwrap();
        let snapshot = cache.get(&document, &view, 1).unwrap();
        assert_eq!(snapshot.resolved(box_node, "", "width"), "120px");
        assert_eq!(cache.builds, 2);
        document.detach(box_node).unwrap();
        let snapshot = cache.get(&document, &view, 2).unwrap();
        assert_eq!(snapshot.resolved(box_node, "", "width"), "");
        assert!(snapshot.names(box_node, "").is_empty());
    }

    #[test]
    fn observations_are_lazy_shared_and_refresh_after_mutation_view_and_resource_changes() {
        let mut document = crate::parser::parse(
            br#"<!doctype html><link rel=stylesheet href=site.css><style>
          body{margin:0} #box{width:40px;height:20px} @media(min-width:500px){#box{width:80px}}
        </style><div id=box></div>"#,
        )
        .unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let mut view = ViewState::new(ScriptView {
            width: 320,
            height: 200,
            url: Some("file:///test/index.html".into()),
            ..Default::default()
        })
        .unwrap();
        let mut cache = ObservationCache::default();
        assert_eq!(cache.builds, 0);
        let old =
            cache
                .get(&document, &view, 0)
                .unwrap()
                .rects(node, 0., &Default::default(), 200.);
        assert_eq!(old[0].width, 40.);
        assert_eq!(
            cache
                .get(&document, &view, 0)
                .unwrap()
                .resolved(node, "", "width"),
            "40px"
        );
        assert_eq!(cache.builds, 1);
        document
            .set_attribute(node, "style", "height:30px")
            .unwrap();
        document.set_attribute(node, "class", "changed").unwrap();
        assert_eq!(cache.builds, 1, "mutations alone do not build a layout");
        assert_eq!(
            cache
                .get(&document, &view, 2)
                .unwrap()
                .rects(node, 0., &Default::default(), 200.)[0]
                .height,
            30.
        );
        assert_eq!(
            cache.builds, 2,
            "unobserved mutations share the next layout"
        );
        view.viewport(ScriptViewport {
            width: 640,
            height: 300,
            scroll_y: 10.,
        })
        .unwrap();
        let rect =
            cache
                .get(&document, &view, 2)
                .unwrap()
                .rects(node, 10., &Default::default(), 300.)[0];
        assert_eq!((rect.width, rect.y), (80., -10.));
        assert_eq!(cache.builds, 3);
        view.supply(protocol::Resource {
            url: "file:///test/site.css".into(),
            bytes: Some(b"#box{width:99px!important}".to_vec()),
        })
        .unwrap();
        assert_eq!(
            cache
                .get(&document, &view, 2)
                .unwrap()
                .rects(node, 10., &Default::default(), 300.)[0]
                .width,
            99.
        );
        assert_eq!(cache.builds, 4);
        assert_eq!(old[0].width, 40., "earlier observations are snapshots");
        document.detach(node).unwrap();
        assert!(
            cache
                .get(&document, &view, 3)
                .unwrap()
                .rects(node, 10., &Default::default(), 300.)
                .is_empty()
        );
        assert_eq!(
            cache
                .get(&document, &view, 3)
                .unwrap()
                .resolved(node, "", "width"),
            ""
        );
        assert_eq!(cache.builds, 5);
    }

    #[test]
    fn final_container_styles_agree_with_geometry_and_failed_reads_do_not_poison_cache() {
        let document=crate::parser::parse(br#"<!doctype html><style>body{margin:0} #container{width:200px;container-type:inline-size} #box{width:10px;height:20px;--Answer:ok} @container(min-width:150px){#box{width:77px}}</style><div id=container><div id=box></div></div>"#).unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let mut view = ViewState::new(Default::default()).unwrap();
        let mut cache = ObservationCache::default();
        let snapshot = cache.get(&document, &view, 0).unwrap();
        assert_eq!(snapshot.resolved(node, "", "width"), "77px");
        assert_eq!(
            snapshot.rects(node, 0., &Default::default(), 600.)[0].width,
            77.
        );
        assert_eq!(snapshot.resolved(node, "", "--Answer"), "ok");
        assert_eq!(snapshot.resolved(node, "", "--answer"), "");
        let generation = view.generation;
        view.inputs.width = 0;
        view.generation += 1;
        assert!(cache.get(&document, &view, 0).is_err());
        assert_eq!(cache.builds, 1);
        view.inputs.width = 800;
        view.generation = generation;
        assert_eq!(
            cache
                .get(&document, &view, 0)
                .unwrap()
                .resolved(node, "", "width"),
            "77px"
        );
        assert_eq!(cache.builds, 1);
        let fresh =
            crate::parser::parse(b"<div id=box style='width:13px;height:20px'></div>").unwrap();
        let fresh_node = fresh.get_element_by_id("box").unwrap();
        assert_eq!(
            cache
                .get(&fresh, &view, 0)
                .unwrap()
                .rects(fresh_node, 0., &Default::default(), 600.)[0]
                .width,
            13.
        );
        assert_eq!(cache.builds, 2, "document identity belongs to the key");
    }

    #[test]
    fn layout_independent_properties_exclude_used_value_longhands() {
        for property in [
            "display",
            "Visibility",
            "color",
            "font-size",
            "top",
            "inset",
            "min-width",
            "max-height",
            "border-top-width",
            "--Custom",
            "unknown-property",
        ] {
            assert!(layout_independent(property), "{property}");
        }
        for property in [
            "width",
            "HEIGHT",
            "margin",
            "margin-left",
            "padding",
            "padding-inline-start",
            "margin-block",
            "inline-size",
            "transform",
            "transform-origin",
        ] {
            assert!(!layout_independent(property), "{property}");
        }
    }

    #[test]
    fn style_reads_cascade_without_layout_and_agree_with_the_snapshot() {
        let mut document = crate::parser::parse(
            br#"<!doctype html><style>
            body{margin:0} #box{display:flex;color:rgb(1,2,3);width:50%;--Answer:yes}
            .hidden{visibility:hidden} #box::before{content:'x';color:red}
            </style><div id=box></div>"#,
        )
        .unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let view = ViewState::new(Default::default()).unwrap();
        let mut cache = ObservationCache::default();
        let styles = cache.styles(&document, &view, 0).unwrap();
        assert_eq!(styles.resolved(node, "", "display"), "flex");
        assert_eq!(styles.resolved(node, "", "color"), "rgb(1, 2, 3)");
        assert_eq!(styles.resolved(node, "", "--Answer"), "yes");
        assert_eq!(styles.resolved(node, "::before", "color"), "rgb(255, 0, 0)");
        assert!(styles.names(node, "").iter().any(|name| name == "--Answer"));
        assert_eq!((cache.builds, cache.style_builds), (0, 1));
        cache.styles(&document, &view, 0).unwrap();
        assert_eq!(
            (cache.builds, cache.style_builds),
            (0, 1),
            "an unchanged document reuses its styles"
        );
        document.set_attribute(node, "class", "hidden").unwrap();
        assert_eq!(
            cache
                .styles(&document, &view, 0)
                .unwrap()
                .resolved(node, "", "visibility"),
            "hidden"
        );
        assert_eq!((cache.builds, cache.style_builds), (0, 2));
        let snapshot = cache.get(&document, &view, 0).unwrap();
        assert_eq!(snapshot.resolved(node, "", "width"), "400px");
        assert_eq!(snapshot.resolved(node, "", "visibility"), "hidden");
        assert_eq!(snapshot.resolved(node, "", "color"), "rgb(1, 2, 3)");
        assert_eq!((cache.builds, cache.style_builds), (1, 2));
        cache.styles(&document, &view, 0).unwrap();
        assert_eq!(
            (cache.builds, cache.style_builds),
            (1, 2),
            "a current snapshot answers style reads"
        );
        cache.styles(&document, &view, 1).unwrap();
        assert_eq!(
            (cache.builds, cache.style_builds),
            (2, 2),
            "host invalidations (epoch) belong to the key; after a key whose \
             style reads were followed by layout reads, style reads take a snapshot"
        );
        document.interaction.hover = Some(node);
        cache.styles(&document, &view, 1).unwrap();
        assert_eq!(
            (cache.builds, cache.style_builds),
            (2, 3),
            "interaction state belongs to the key; a snapshot that served only \
             style reads returns them to the cascade alone"
        );
        cache.styles(&document, &view, 2).unwrap();
        assert_eq!((cache.builds, cache.style_builds), (2, 4));
    }

    #[test]
    fn container_query_documents_take_style_reads_from_layout() {
        let mut document = crate::parser::parse(br#"<!doctype html><style>
            body{margin:0} #c{width:200px;container-type:inline-size} #box{color:blue}
            @container(min-width:150px){#box{color:green}}</style><div id=c><div id=box></div></div>"#).unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let container = document.get_element_by_id("c").unwrap();
        let view = ViewState::new(Default::default()).unwrap();
        let mut cache = ObservationCache::default();
        assert_eq!(
            cache
                .styles(&document, &view, 0)
                .unwrap()
                .resolved(node, "", "color"),
            "rgb(0, 128, 0)"
        );
        assert_eq!((cache.builds, cache.style_builds), (1, 1));
        document
            .set_attribute(container, "style", "width:100px")
            .unwrap();
        assert_eq!(
            cache
                .styles(&document, &view, 0)
                .unwrap()
                .resolved(node, "", "color"),
            "rgb(0, 0, 255)"
        );
        assert_eq!(
            (cache.builds, cache.style_builds),
            (2, 1),
            "no second cascade without layout"
        );
    }

    #[test]
    fn detached_mutations_do_not_invalidate_observations() {
        let mut document =
            crate::parser::parse(b"<!doctype html><div id=box style='width:50px'></div>").unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let view = ViewState::new(Default::default()).unwrap();
        let mut cache = ObservationCache::default();
        let _ = cache.get(&document, &view, 0).unwrap();
        assert_eq!(cache.builds, 1);
        // Building and mutating a detached subtree must not force a fresh layout.
        let detached = document.create_element(html5ever::QualName::new(
            None,
            html5ever::ns!(html),
            "div".into(),
        ));
        let child = document.create_element(html5ever::QualName::new(
            None,
            html5ever::ns!(html),
            "span".into(),
        ));
        document
            .set_attribute(detached, "class", "off-dom")
            .unwrap();
        document.append(detached, child).unwrap();
        let _ = cache.get(&document, &view, 0).unwrap();
        assert_eq!(cache.builds, 1);
        // Appending it into the connected tree must invalidate the cache.
        document.append(node, detached).unwrap();
        let _ = cache.get(&document, &view, 0).unwrap();
        assert_eq!(cache.builds, 2);
    }
}
