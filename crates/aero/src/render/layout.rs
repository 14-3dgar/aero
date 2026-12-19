//! Block, inline, float and positioned layout producing display items.
use super::*;
use crate::dom::{Document, NodeId, NodeKind};
use crate::style::{DomElement, StyledDocument, document_element, style_document};
use aero_style::{BOTTOM, LEFT, RIGHT, TOP};
use aero_style::{
    BorderStyle, Clear, ComputedLengthPercentage, ComputedSize, ComputedStyle, Device, Display,
    Element as _, Float, ListStyleType, Overflow, Position, PseudoElement, TextAlign,
    TextDecorationLine, Visibility, WhiteSpace,
};

mod flex;
mod grid;
mod inline_geometry;
use inline_geometry::{InlineGeometry, InlineItem};
mod table;
mod table_geometry;
mod widgets;

#[derive(Clone, Copy, Debug, Default)]
struct Collapse {
    pos: f32,
    neg: f32,
}

impl Collapse {
    fn of(m: f32) -> Self {
        Self {
            pos: m.max(0.),
            neg: m.min(0.),
        }
    }
    fn join(self, o: Self) -> Self {
        Self {
            pos: self.pos.max(o.pos),
            neg: self.neg.min(o.neg),
        }
    }
    fn value(self) -> f32 {
        self.pos + self.neg
    }
}

fn lp(v: ComputedLengthPercentage, basis: f32) -> f32 {
    v.resolve(basis)
}

/// A placed float's margin box.
#[derive(Clone, Copy, Debug)]
struct FloatBox {
    rect: Rect,
    left: bool,
}

/// Horizontal space left by floats over the band `[y, y + height)`.
fn float_space(floats: &[FloatBox], y: f32, height: f32, left: f32, right: f32) -> (f32, f32) {
    let (mut l, mut r) = (left, right);
    for f in floats {
        if f.rect.y < y + height.max(0.01) && f.rect.y + f.rect.height > y {
            if f.left {
                l = l.max(f.rect.x + f.rect.width);
            } else {
                r = r.min(f.rect.x);
            }
        }
    }
    (l, r)
}

/// The lowest float bottom below `y` that overlaps the band, used to move past floats.
fn next_float_bottom(floats: &[FloatBox], y: f32) -> Option<f32> {
    floats
        .iter()
        .map(|f| f.rect.y + f.rect.height)
        .filter(|&b| b > y)
        .min_by(f32::total_cmp)
}

/// An absolutely positioned box waiting for its containing block's size.
#[derive(Clone, Copy)]
struct Deferred<'a> {
    element: BoxRef<'a>,
    /// The `DisplayItem::Anchor` marking the static position. Content is often laid
    /// out at a provisional origin and moved (flex items, floats) or discarded
    /// (measuring passes), so the position is read from the anchor when the box is
    /// laid out, and a box whose anchor was discarded is dropped.
    anchor: u32,
    static_x: f32,
    static_y: f32,
    /// The paint order counter where the box is in the tree: it is laid
    /// out later (with its containing block), but paints among its
    /// stacking context's other layers in tree order.
    order: u32,
}

const MAX_DEPTH: usize = 512;
/// Remaining stack below which recursive layout entry points allocate more.
const STACK_RED_ZONE: usize = 128 * 1024;
/// Size of each additional stack segment.
const STACK_GROWTH: usize = 2 * 1024 * 1024;
pub static BLOCK_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Layout<'a> {
    doc: &'a Document,
    styled: &'a StyledDocument<'a>,
    items: Vec<DisplayItem>,
    /// Floats of each enclosing block formatting context, innermost last.
    bfcs: Vec<Vec<FloatBox>>,
    /// Absolutely positioned descendants per positioned ancestor; index 0 is the initial containing block.
    positioned: Vec<Vec<Deferred<'a>>>,
    viewport: Rect,
    /// Definite height of the flex container whose items are being laid out.
    flex_cb_height: Option<f32>,
    /// Definite height of the block container whose lines are being laid
    /// out: the containing block of its atomic inlines' percentage heights.
    inline_cb_height: Option<f32>,
    /// Positioned boxes waiting to be painted, per stacking context (innermost last).
    stacking: Vec<Vec<Chunk>>,
    /// Pre-order counter giving positioned boxes their tree order.
    order: u32,
    images: &'a super::ImageCache,
    /// Content min/max-content widths; they do not depend on the available width.
    intrinsic_cache: std::cell::RefCell<aero_style::FxHashMap<BoxRef<'a>, (f32, f32)>>,
    /// `is_empty_through` results (the check walks whole subtrees).
    empty_cache: std::cell::RefCell<aero_style::FxHashMap<BoxRef<'a>, bool>>,
    /// `effective_top_margin` by box and containing block width (it depends on
    /// styles and the box tree only, and parents ask before children lay out).
    top_margin_cache: std::cell::RefCell<aero_style::FxHashMap<(BoxRef<'a>, u32), Collapse>>,
    /// Images referenced by `DisplayItem::Image`.
    image_list: ImageList,
    /// Next `DisplayItem::Anchor` id.
    next_anchor: u32,
    /// Link target of an `<a>` around a block laid out inside an inline (block-in-inline).
    link: Option<String>,
    /// `counter()`/`counters()` texts of pseudo-elements.
    counter_texts: std::sync::Arc<super::counters::CounterTexts>,
    /// Whether `counter_texts` is identical to `memo.counters` (so unchanged
    /// subtrees can skip walking even on documents that use CSS counters).
    counters_unchanged: bool,
    /// Tree order of the containing block of the absolutely positioned box about to be laid out.
    abs_cb_order: Option<u32>,
    /// The tree order of the absolutely positioned box laid out next
    /// (`Deferred::order`).
    abs_tree_order: Option<u32>,
    /// Content-box sizes of query containers (`container-type`), for `@container`.
    container_sizes: std::collections::HashMap<NodeId, (f32, f32)>,
    /// Laid-out flex items by box and constraints (see `flex_layout_item`).
    flex_item_cache: aero_style::FxHashMap<FlexItemKey<'a>, std::rc::Rc<FlexItemLayout>>,
    /// Whether `block_cache` and `flex_item_cache` are used (off only in tests that
    /// compare against uncached layout).
    caching: bool,
    /// Laid-out formatting roots by box and constraints (see `block_cached`).
    block_cache: aero_style::FxHashMap<BlockKey<'a>, std::rc::Rc<CachedBlock<'a>>>,
    /// The next `block_cached` call lays out a flex item that the flex item
    /// cache stores, so it skips the block cache (set and consumed in pairs).
    skip_block_cache: bool,
    /// The next box laid out is a flex or grid item: `z-index` applies to it even
    /// when it is not positioned (CSS Flexbox §4.3, CSS Grid §9.5).
    item_z_index: bool,
    /// The previous layout of this document, whose formatting-root results are
    /// replayed for subtrees that did not change since (see `LayoutMemo`).
    memo: Option<std::sync::Arc<LayoutMemo>>,
    /// Roots cleanly recalled from `memo` during this layout (for carrying
    /// forward still-valid descendant entries without cross-section miss storms).
    recalled_roots: std::cell::RefCell<aero_style::FxHashSet<NodeId>>,
    /// Per-node bitmask of `memo.recalled_history` frames covering each node.
    covered_cache: std::cell::RefCell<aero_style::FxHashMap<NodeId, u8>>,
    /// Connected `<canvas>` elements in `doc`.
    canvas_nodes: std::sync::Arc<aero_style::FxHashSet<NodeId>>,
    /// Inclusive flat-tree and DOM ancestors of `canvas_nodes` (O(1) scoped check).
    canvas_ancestors: std::sync::Arc<aero_style::FxHashSet<NodeId>>,
    /// `subtree_clean` results by node.
    clean: std::cell::RefCell<aero_style::FxHashMap<NodeId, bool>>,
    /// `light_tree_clean` results by shadow host.
    light_clean: std::cell::RefCell<aero_style::FxHashMap<NodeId, bool>>,
}

/// The formatting-root results of one layout of a document, kept so its next
/// layout replays the ones whose subtrees did not change: a script that
/// mutates one part of a page and then reads geometry pays for that part.
///
/// A result is reused when its key (box and constraints) matches and nothing
/// in the box's flat subtree changed: no node was mutably accessed since
/// `version` (`Document::touched`), every computed style (including
/// `::before`/`::after`) and generated counter text is equal, there is no
/// canvas, and for boxes in shadow trees the hosts' light trees are unchanged
/// (slot assignment). Changes no node shows (`Document::flat_epoch`), and the
/// layout inputs outside the document (viewport, resources, fonts) are checked
/// by the caller, which drops the memo when they differ.
enum MemoStyles {
    Table(crate::style::StyleTable),
    Map(aero_style::FxHashMap<(NodeId, Option<PseudoElement>), std::sync::Arc<ComputedStyle>>),
}

impl MemoStyles {
    #[inline]
    fn get(
        &self,
        id: NodeId,
        pseudo: Option<PseudoElement>,
    ) -> Option<&std::sync::Arc<ComputedStyle>> {
        match self {
            Self::Table(table) => match pseudo {
                None => table.style_of(id),
                Some(p) => table.pseudo_of(id, p),
            },
            Self::Map(map) => map.get(&(id, pseudo)),
        }
    }
}

/// Maximum incremental frames carried in `LayoutMemo::recalled_history` before
/// compacting base + delta (fits in a `u8` bitmask).
const MAX_MEMO_HISTORY: usize = 8;

/// Persistent base + delta map of memoized layout entries, carrying forward
/// descendant entries of recalled subtrees across incremental layouts.
struct MemoStore<T> {
    base: std::sync::Arc<aero_style::FxHashMap<MemoKey, std::sync::Arc<T>>>,
    delta: aero_style::FxHashMap<MemoKey, (u32, std::sync::Arc<T>)>,
}

impl<T> Default for MemoStore<T> {
    fn default() -> Self {
        Self {
            base: std::sync::Arc::new(aero_style::FxHashMap::default()),
            delta: aero_style::FxHashMap::default(),
        }
    }
}

impl<T> MemoStore<T> {
    fn from_base(map: aero_style::FxHashMap<MemoKey, std::sync::Arc<T>>) -> Self {
        Self {
            base: std::sync::Arc::new(map),
            delta: aero_style::FxHashMap::default(),
        }
    }

    #[inline]
    fn get(&self, key: &MemoKey) -> Option<(u32, &T)> {
        if let Some((epoch, val)) = self.delta.get(key) {
            return Some((*epoch, &**val));
        }
        self.base.get(key).map(|val| (0, &**val))
    }
}

pub(crate) struct LayoutMemo {
    version: u64,
    generation: u32,
    styles: MemoStyles,
    counters: std::sync::Arc<super::counters::CounterTexts>,
    /// Number of incremental frames since the last compaction (`== recalled_history.len()`).
    epoch: u32,
    /// For each incremental frame `k` in `0..epoch`, nodes cleanly recalled on frame `k + 1`.
    recalled_history: Vec<std::sync::Arc<aero_style::FxHashSet<NodeId>>>,
    blocks: MemoStore<MemoBlock>,
    flex: MemoStore<MemoFlex>,
    /// The image list the kept items index.
    images: Vec<std::sync::Arc<super::images::ImageData>>,
    /// Live image count at the last compaction, used to trigger amortized compaction.
    last_compacted_images: usize,
    /// Connected `<canvas>` elements as of `version`/`generation`.
    canvas_nodes: std::sync::Arc<aero_style::FxHashSet<NodeId>>,
    /// Inclusive ancestors of `canvas_nodes` for O(1) scoped canvas checks.
    canvas_ancestors: std::sync::Arc<aero_style::FxHashSet<NodeId>>,
}

impl LayoutMemo {
    #[inline]
    pub(crate) fn version(&self) -> u64 {
        self.version
    }
}

/// A `BlockKey` or `FlexItemKey` by node, plus the direction of the box's
/// container (read from outside the subtree).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MemoKey {
    id: NodeId,
    pseudo: Option<PseudoElement>,
    flex: bool,
    rtl: bool,
    cb_width: u32,
    width: Option<u32>,
    height: Option<u32>,
    cb_height: Option<u32>,
    content_offset: u32,
    flex_cb_height: Option<u32>,
}

type MemoChunk = (i32, u32, u32, std::sync::Arc<[DisplayItem]>);

/// A kept `CachedBlock` (only those without positioned boxes handed outward).
struct MemoBlock {
    items: std::sync::Arc<[DisplayItem]>,
    out: BlockOut,
    x: f32,
    y: f32,
    order: u32,
    anchor: u32,
    order_delta: u32,
    anchor_delta: u32,
    chunks: Vec<MemoChunk>,
}

/// A kept `FlexItemLayout`.
struct MemoFlex {
    items: std::sync::Arc<[DisplayItem]>,
    height: f32,
    baseline: Option<f32>,
    order_delta: u32,
    anchor_delta: u32,
    anchor: u32,
    order: u32,
    chunks: Vec<MemoChunk>,
}

thread_local! {
    /// Layout result caching; tests turn it off to compare against uncached layout.
    static LAYOUT_CACHING: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
thread_local! {
    /// Results recalled from a `LayoutMemo`.
    static RECALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The constraints a formatting root's layout depends on (see `Layout::block_cached`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BlockKey<'a> {
    item: BoxRef<'a>,
    cb_width: u32,
    width: Option<u32>,
    height: Option<u32>,
    cb_height: Option<u32>,
    content_offset: u32,
    flex_cb_height: Option<u32>,
}

/// A formatting root laid out at (`x`, `y`) when the tree-order and anchor counters
/// were `order` and `anchor`; replays translate and renumber it.
struct CachedBlock<'a> {
    items: std::sync::Arc<[DisplayItem]>,
    out: BlockOut,
    x: f32,
    y: f32,
    order: u32,
    anchor: u32,
    order_delta: u32,
    anchor_delta: u32,
    escaped: Escaped<'a>,
}

/// Side effects of a layout outside its own items (see `Layout::escaped_effects`).
#[derive(Default)]
struct Escaped<'a> {
    /// Positioned boxes for the enclosing (`false`) or initial (`true`) containing block.
    deferred: Vec<(bool, Deferred<'a>)>,
    /// Chunks for the enclosing stacking context.
    chunks: Vec<Chunk>,
}

/// The inputs of a flex item's layout besides its subtree: it is laid out at the
/// origin as its own formatting root, so the output depends only on these.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FlexItemKey<'a> {
    item: BoxRef<'a>,
    cb_width: u32,
    width: u32,
    height: Option<u32>,
    flex_cb_height: Option<u32>,
}

/// A cached flex item layout, with how far it advanced the tree-order and anchor
/// counters so that a replay leaves later boxes numbered as a fresh layout would.
struct FlexItemLayout {
    items: std::sync::Arc<[DisplayItem]>,
    height: f32,
    baseline: Option<f32>,
    order_delta: u32,
    anchor_delta: u32,
    /// The anchor counter when the item was laid out.
    anchor: u32,
    /// The tree-order counter when the item was laid out.
    order: u32,
    /// Positioned descendants for the enclosing stacking context, at the item's origin.
    chunks: Vec<Chunk>,
}

/// Deduplicated image table for `DisplayItem::Image`-like items, keyed by
/// `Arc::as_ptr` so repeated images and incremental layouts do not grow the list.
#[derive(Default)]
struct ImageTable {
    images: Vec<std::sync::Arc<super::images::ImageData>>,
    by_ptr: aero_style::FxHashMap<usize, usize>,
}

impl ImageTable {
    fn from_memo(memo_images: &[std::sync::Arc<super::images::ImageData>]) -> Self {
        let mut by_ptr = aero_style::FxHashMap::default();
        by_ptr.reserve(memo_images.len());
        for (i, img) in memo_images.iter().enumerate() {
            by_ptr
                .entry(std::sync::Arc::as_ptr(img) as usize)
                .or_insert(i);
        }
        Self {
            images: memo_images.to_vec(),
            by_ptr,
        }
    }

    fn push(&mut self, image: std::sync::Arc<super::images::ImageData>) -> usize {
        let ptr = std::sync::Arc::as_ptr(&image) as usize;
        if let Some(&idx) = self.by_ptr.get(&ptr) {
            return idx;
        }
        let idx = self.images.len();
        self.images.push(image);
        self.by_ptr.insert(ptr, idx);
        idx
    }
}

/// Images referenced by `DisplayItem::Image`-like items, shared with inline formatters.
type ImageList = std::rc::Rc<std::cell::RefCell<ImageTable>>;

/// The display items of a positioned box, painted in its stacking context by (z-index, tree order).
#[derive(Clone)]
struct Chunk {
    z: i32,
    order: u32,
    /// Tree order of the box establishing its containing block (0 for the viewport).
    /// Ancestor clips apply to the chunk when that box is the clipper or inside it.
    cb_order: u32,
    items: Vec<DisplayItem>,
}

/// Horizontal box metrics of a block-level box.
struct HBox {
    margin_left: f32,
    margin_right: f32,
    border: [f32; 4],
    padding: [f32; 4],
    content_width: f32,
}

impl HBox {
    fn border_box_width(&self) -> f32 {
        self.content_width
            + self.padding[LEFT]
            + self.padding[RIGHT]
            + self.border[LEFT]
            + self.border[RIGHT]
    }
}

/// `text` as `text-transform` shows it (capitalize uppercases the first
/// letter after whitespace or the text's start).
fn transformed_text<'t>(text: &'t str, s: &ComputedStyle) -> std::borrow::Cow<'t, str> {
    use aero_style::TextTransform;
    match s.text_transform {
        TextTransform::None | TextTransform::FullWidth => text.into(),
        TextTransform::Uppercase => text.to_uppercase().into(),
        TextTransform::Lowercase => text.to_lowercase().into(),
        TextTransform::Capitalize => {
            let mut previous_space = true;
            let mut out = String::with_capacity(text.len());
            for c in text.chars() {
                if previous_space {
                    out.extend(c.to_uppercase());
                } else {
                    out.push(c);
                }
                previous_space = c.is_whitespace();
            }
            out.into()
        }
    }
}

/// Whether `width` depends on the containing block's width.
fn percent_width(s: &ComputedStyle) -> bool {
    matches!(s.width, ComputedSize::LengthPercentage(lp) if lp.has_percentage())
}

fn frame_h(s: &ComputedStyle, cb_width: f32) -> f32 {
    s.border_width[LEFT]
        + s.border_width[RIGHT]
        + lp(s.padding[LEFT], cb_width)
        + lp(s.padding[RIGHT], cb_width)
}

/// Resolves horizontal metrics. `forced` is a content width chosen by the caller
/// (shrink-to-fit or abs-pos stretch); it treats auto margins as zero.
/// `cb_rtl`: the containing block is right-to-left (over-constrained margins resolve
/// against its direction).
fn horizontal_box(s: &ComputedStyle, cb_width: f32, forced: Option<f32>, cb_rtl: bool) -> HBox {
    let padding = s.padding.map(|p| lp(p, cb_width));
    let border = s.border_width;
    let ml = s.margin[LEFT].resolve(cb_width);
    let mr = s.margin[RIGHT].resolve(cb_width);
    let frame = border[LEFT] + border[RIGHT] + padding[LEFT] + padding[RIGHT];
    let to_content = |border_box: f32| match s.box_sizing {
        aero_style::BoxSizing::BorderBox => (border_box - frame).max(0.),
        aero_style::BoxSizing::ContentBox => border_box,
    };
    let clamp = |w: f32| {
        let mut w = w;
        if let Some(max) = s.max_width.resolve(cb_width).map(to_content) {
            w = w.min(max);
        }
        if let Some(min) = s.min_width.resolve(cb_width).map(to_content) {
            w = w.max(min);
        }
        w.max(0.)
    };
    if let Some(width) = forced {
        return HBox {
            margin_left: ml.unwrap_or(0.),
            margin_right: mr.unwrap_or(0.),
            border,
            padding,
            content_width: clamp(width),
        };
    }
    let specified = s.width.resolve(cb_width).map(to_content);
    let (margin_left, margin_right, content_width) = match specified {
        None => {
            let (l, r) = (ml.unwrap_or(0.), mr.unwrap_or(0.));
            let auto_width = (cb_width - l - r - frame).max(0.);
            let width = clamp(auto_width);
            if width != auto_width {
                // max/min-width turned the width definite: redistribute like a fixed width.
                resolve_margins(cb_rtl, ml, mr, cb_width - width - frame, width)
            } else {
                (l, r, width)
            }
        }
        Some(w) => {
            let w = clamp(w);
            resolve_margins(cb_rtl, ml, mr, cb_width - w - frame, w)
        }
    };
    HBox {
        margin_left,
        margin_right,
        border,
        padding,
        content_width,
    }
}

/// CSS 2 §10.3.3 with a definite width; `space` is what remains for margins.
fn resolve_margins(
    rtl: bool,
    ml: Option<f32>,
    mr: Option<f32>,
    space: f32,
    width: f32,
) -> (f32, f32, f32) {
    match (ml, mr) {
        (None, None) => {
            let m = (space / 2.).max(0.);
            (m, m, width)
        }
        (None, Some(r)) => (space - r, r, width),
        (Some(l), None) => (l, space - l, width),
        // Over-constrained (CSS 2 §10.3.3): the end-side margin absorbs the difference.
        (Some(l), Some(r)) => {
            if rtl {
                (space - r, r, width)
            } else {
                (l, space - l, width)
            }
        }
    }
}

fn is_block_level(d: Display) -> bool {
    !d.is_inline_level() && !matches!(d, Display::None | Display::Contents)
}

fn is_table_internal(d: Display) -> bool {
    matches!(
        d,
        Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableColumn
            | Display::TableColumnGroup
            | Display::TableCaption
    )
}

fn is_out_of_flow(s: &ComputedStyle) -> bool {
    s.float != Float::None || matches!(s.position, Position::Absolute | Position::Fixed)
}

fn is_absolute(s: &ComputedStyle) -> bool {
    matches!(s.position, Position::Absolute | Position::Fixed)
}

/// Boxes that establish a new block formatting context (CSS 2 §9.4.1, Display 3).
fn establishes_bfc(s: &ComputedStyle, root: bool) -> bool {
    root || is_out_of_flow(s)
        || s.overflow_x != Overflow::Visible
        || s.overflow_y != Overflow::Visible
        || !matches!(s.display, Display::Block | Display::ListItem)
}

/// Whether a block's top margin can collapse with its first child's.
fn collapses_through(s: &ComputedStyle) -> bool {
    !establishes_bfc(s, false)
}

fn definite_px(size: ComputedSize) -> Option<f32> {
    match size {
        ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(v)) => Some(v),
        _ => None,
    }
}

fn is_collapsible_space(text: &str) -> bool {
    text.chars()
        .all(|c| matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{c}'))
}

/// Size constraints for one block layout call.
#[derive(Clone, Copy, Default)]
struct Sizing {
    /// Content width chosen by the caller (shrink-to-fit or stretch).
    width: Option<f32>,
    /// Content height chosen by the caller (abs-pos stretch).
    height: Option<f32>,
    /// The box establishes an independent formatting context (e.g. a flex item).
    formatting_root: bool,
    /// Definite height of the containing block, for percentage heights.
    cb_height: Option<f32>,
    /// Shifts the content down inside the content box (table-cell vertical alignment).
    content_offset: f32,
}

/// A box-generating element or one of its `::before`/`::after` pseudo-elements.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BoxRef<'a> {
    element: DomElement<'a>,
    pseudo: Option<PseudoElement>,
    /// The element's node id (the owner's for pseudo-elements).
    id: NodeId,
}

impl<'a> BoxRef<'a> {
    fn new(element: DomElement<'a>) -> Self {
        Self {
            element,
            pseudo: None,
            id: element.id,
        }
    }
    fn pseudo(element: DomElement<'a>, pseudo: PseudoElement) -> Self {
        Self {
            element,
            pseudo: Some(pseudo),
            id: element.id,
        }
    }
    fn is_document_element(&self) -> bool {
        self.pseudo.is_none() && self.element.is_document_element()
    }
    fn local_name(&self) -> &str {
        if self.pseudo.is_some() {
            ""
        } else {
            self.element.local_name()
        }
    }
    fn attr(&self, name: &str) -> Option<&str> {
        if self.pseudo.is_some() {
            None
        } else {
            self.element.attr(name)
        }
    }
    fn parent_element(&self) -> Option<DomElement<'a>> {
        if self.pseudo.is_some() {
            Some(self.element)
        } else {
            self.element.parent_element()
        }
    }
    fn prev_sibling_element(&self) -> Option<BoxRef<'a>> {
        if self.pseudo.is_some() {
            None
        } else {
            self.element.prev_sibling_element().map(BoxRef::new)
        }
    }
}

/// An item in a box's flattened child list.
#[derive(Clone, Copy)]
enum Flow<'a> {
    Text(NodeId),
    Box(BoxRef<'a>),
    /// The `content` text of a pseudo-element box.
    Generated(BoxRef<'a>),
    /// The marker of a `list-style-position: inside` list item, as inline text.
    Marker(BoxRef<'a>),
}

impl<'a> Layout<'a> {
    /// The style `vertical-align` of an inline box `e` is relative to: its parent
    /// box's (the element for a pseudo-element), else the block container's.
    fn inline_parent_style(
        &self,
        e: BoxRef<'a>,
        container: &'a ComputedStyle,
    ) -> &'a ComputedStyle {
        let parent = match e.pseudo {
            Some(_) => Some(e.element),
            None => e.element.parent_element(),
        };
        parent
            .and_then(|p| self.styled.style_for(p).map(|s| &**s))
            .unwrap_or(container)
    }

    fn style(&self, b: BoxRef<'a>) -> &'a ComputedStyle {
        match b.pseudo {
            None => self.styled.style_for(b.element).map(|s| &**s),
            Some(p) => self.styled.pseudo_for(b.element, p).map(|s| &**s),
        }
        .expect("every box in the tree is styled")
    }

    fn element(&self, id: NodeId) -> Option<BoxRef<'a>> {
        // Inline `<svg>` roots render as replaced elements; other foreign content is skipped.
        DomElement::new(self.doc, id)
            .filter(|e| {
                e.is_html() || (e.local_name() == "svg" && self.images.svg_size(e.id).is_some())
            })
            .map(BoxRef::new)
    }

    /// Style for a text node: its parent element's style (in the flat tree: a
    /// slotted node's slot, a shadow root child's host).
    fn text_style(&self, id: NodeId) -> Option<&'a ComputedStyle> {
        let mut parent = self.doc.node(id).parent?;
        if self.doc.has_shadow_trees() {
            parent = self.doc.flat_parent(id).unwrap_or(parent);
        }
        self.styled
            .style_for(DomElement::new(self.doc, parent)?)
            .map(|s| &**s)
    }

    fn floats(&self) -> &[FloatBox] {
        self.bfcs.last().map_or(&[], Vec::as_slice)
    }

    /// The pseudo-element box of `e`, if one is generated (`content` is not `none`/`normal`).
    fn pseudo_box(&self, e: DomElement<'a>, pseudo: PseudoElement) -> Option<BoxRef<'a>> {
        // Replaced elements have no ::before/::after boxes; a broken image
        // is not replaced and keeps them (as in Chrome; CSS 2.1 §12.1).
        let replaced = match e.local_name() {
            "img" => self.images.get(e.id).is_some() || self.images.svg_size(e.id).is_some(),
            "video" | "canvas" | "iframe" | "embed" | "object" => true,
            _ => false,
        };
        if replaced {
            return None;
        }
        let style = self.styled.pseudo_for(e, pseudo)?;
        let generates = matches!(*style.content, aero_style::Content::Items(_))
            && style.display != Display::None;
        generates.then(|| BoxRef::pseudo(e, pseudo))
    }

    /// Whether `e`'s containing block (its parent; the owner element for a
    /// pseudo-element) is right-to-left.
    fn container_rtl(&self, e: BoxRef<'a>) -> bool {
        let parent = if e.pseudo.is_some() {
            Some(e.element)
        } else {
            e.element.parent_element()
        };
        parent
            .and_then(|p| self.styled.style_for(p))
            .is_some_and(|p| p.direction == aero_style::Direction::Rtl)
    }

    /// The text produced by a pseudo-element's `content`.
    fn generated_text(&self, b: BoxRef<'a>) -> String {
        let aero_style::Content::Items(items) = &*self.style(b).content else {
            return String::new();
        };
        let mut counters = b
            .pseudo
            .and_then(|p| self.counter_texts.get(&(b.id, p)))
            .into_iter()
            .flatten();
        items
            .iter()
            .map(|item| match item {
                aero_style::ContentItem::Counter { .. }
                | aero_style::ContentItem::Counters { .. } => {
                    counters.next().cloned().unwrap_or_default()
                }
                aero_style::ContentItem::String(s) => s.clone(),
                aero_style::ContentItem::Attr(name) => {
                    b.element.attr(name).unwrap_or_default().to_owned()
                }
                aero_style::ContentItem::OpenQuote => "\u{201C}".to_owned(),
                aero_style::ContentItem::CloseQuote => "\u{201D}".to_owned(),
                aero_style::ContentItem::Unsupported => String::new(),
            })
            .collect()
    }

    /// Flattens `display: contents`, adds pseudo-element boxes, and drops
    /// `display: none` and non-HTML elements.
    fn flat_children(&self, b: BoxRef<'a>, out: &mut Vec<Flow<'a>>, depth: usize) {
        if b.pseudo.is_some() {
            out.push(Flow::Generated(b));
            return;
        }
        let push_box = |child: BoxRef<'a>, out: &mut Vec<Flow<'a>>| match self.style(child).display
        {
            Display::None => {}
            Display::Contents if depth < MAX_DEPTH => self.flat_children(child, out, depth + 1),
            Display::Inline if depth < MAX_DEPTH && self.splits_around_blocks(child, depth) => {
                self.flat_children(child, out, depth + 1)
            }
            _ => out.push(Flow::Box(child)),
        };
        let s = self.style(b);
        if s.display == Display::ListItem
            && s.list_style_position == aero_style::ListStylePosition::Inside
            && self.marker_text(b, s).is_some()
        {
            out.push(Flow::Marker(b));
        }
        if let Some(before) = self.pseudo_box(b.element, PseudoElement::Before) {
            push_box(before, out);
        }
        // The flat tree (CSS Scoping §2.2): a host renders its shadow tree, and a
        // slot the nodes assigned to it (else its fallback content).
        let flat: Vec<NodeId>;
        let children: &mut dyn Iterator<Item = NodeId> = match self.doc.shadow_root(b.id) {
            Some(root) => &mut self.doc.children(root),
            None if self.doc.has_shadow_trees() && self.doc.is_slot(b.id) => {
                flat = self.doc.flat_children(b.id);
                &mut flat.iter().copied()
            }
            None => &mut self.doc.children(b.id),
        };
        for child in children {
            match &self.doc.node(child).kind {
                NodeKind::Text(_) => out.push(Flow::Text(child)),
                NodeKind::Element(_) => {
                    if let Some(e) = self.element(child) {
                        push_box(e, out);
                    }
                }
                _ => {}
            }
        }
        if let Some(after) = self.pseudo_box(b.element, PseudoElement::After) {
            push_box(after, out);
        }
    }

    /// An inline box that holds in-flow blocks and draws nothing of its own
    /// (no border, padding, margin, background, offset or effect): it is
    /// split around its blocks (CSS 2 §9.2.1.1) into empty anonymous pieces
    /// that margins collapse through, so it lays out as its contents.
    /// Links keep their own path, which carries their target.
    fn splits_around_blocks(&self, b: BoxRef<'a>, depth: usize) -> bool {
        if b.pseudo.is_some()
            || depth >= MAX_DEPTH
            || matches!(
                b.local_name(),
                "a" | "img"
                    | "video"
                    | "canvas"
                    | "iframe"
                    | "embed"
                    | "object"
                    | "input"
                    | "select"
                    | "textarea"
                    | "button"
                    | "br"
            )
        {
            return false;
        }
        let s = self.style(b);
        // Resolved against a nonzero width, so percentages count.
        let plain = s.position == aero_style::Position::Static
            && s.border_width.iter().all(|w| *w == 0.)
            && s.padding.iter().all(|p| lp(*p, 100.) == 0.)
            && s.margin.iter().all(|m| m.resolve(100.) == Some(0.))
            && s.background_color.a == 0
            && s.background_image.is_empty()
            && s.opacity == 1.
            && s.transform.is_empty()
            && s.filter.is_empty()
            && s.outline_width == 0.
            && matches!(
                s.vertical_align,
                aero_style::ComputedVerticalAlign::Keyword(
                    aero_style::VerticalAlignKeyword::Baseline
                )
            );
        if !plain {
            return false;
        }
        let mut children = Vec::new();
        self.flat_children(b, &mut children, depth + 1);
        children.iter().any(|&f| self.is_in_flow_block(f))
    }

    fn is_in_flow_block(&self, flow: Flow<'a>) -> bool {
        match flow {
            Flow::Box(b) => {
                let s = self.style(b);
                is_block_level(s.display) && !is_out_of_flow(s)
            }
            _ => false,
        }
    }

    fn classify(&self, b: BoxRef<'a>) -> Vec<Child<'a>> {
        let mut nodes = Vec::new();
        self.flat_children(b, &mut nodes, 0);
        // Out-of-flow boxes stay in inline runs unless in-flow blocks are present.
        if !nodes.iter().any(|&n| self.is_in_flow_block(n)) {
            return if nodes.is_empty() {
                Vec::new()
            } else {
                vec![Child::Inline(nodes)]
            };
        }
        let mut children = Vec::new();
        let mut run: Vec<Flow<'a>> = Vec::new();
        let mut table_run: Vec<Flow<'a>> = Vec::new();
        let is_ignorable_ws = |n: Flow<'a>| match n {
            Flow::Text(id) => match &self.doc.node(id).kind {
                NodeKind::Text(t) => {
                    is_collapsible_space(t)
                        && self.text_style(id).is_none_or(|s| {
                            !matches!(
                                s.white_space,
                                WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
                            )
                        })
                }
                _ => true,
            },
            _ => false,
        };
        let meaningful = |run: &[Flow<'a>]| run.iter().any(|&n| !is_ignorable_ws(n));
        let flush_run = |run: &mut Vec<Flow<'a>>, children: &mut Vec<Child<'a>>| {
            if meaningful(run) {
                children.push(Child::Inline(std::mem::take(run)));
            } else {
                run.clear();
            }
        };
        let flush_table = |table_run: &mut Vec<Flow<'a>>, children: &mut Vec<Child<'a>>| {
            if !table_run.is_empty() {
                children.push(Child::AnonymousTable(std::mem::take(table_run)));
            }
        };
        for n in nodes {
            match n {
                // Consecutive table-internal children of a non-table container
                // generate an anonymous table box (CSS 2 §17.2.1).
                Flow::Box(e)
                    if is_table_internal(self.style(e).display)
                        && !is_out_of_flow(self.style(e)) =>
                {
                    flush_run(&mut run, &mut children);
                    table_run.push(n);
                }
                _ if !table_run.is_empty() && is_ignorable_ws(n) => {}
                // A float amid inline content belongs to that content's
                // anonymous block, so it can sit beside the current line.
                // So does an absolutely positioned box that was inline-level:
                // its static position follows that content.
                Flow::Box(e)
                    if is_block_level(self.style(e).display)
                        && !((self.style(e).float != Float::None
                            || (is_absolute(self.style(e)) && self.style(e).inline_static))
                            && meaningful(&run)) =>
                {
                    flush_table(&mut table_run, &mut children);
                    flush_run(&mut run, &mut children);
                    children.push(Child::Block(e));
                }
                _ => {
                    flush_table(&mut table_run, &mut children);
                    run.push(n);
                }
            }
        }
        flush_table(&mut table_run, &mut children);
        flush_run(&mut run, &mut children);
        children
    }

    /// The top margin of `e` after collapsing with its first in-flow child.
    fn effective_top_margin(&self, e: BoxRef<'a>, cb_width: f32, depth: usize) -> Collapse {
        let key = (e, cb_width.to_bits());
        if let Some(&cached) = self.top_margin_cache.borrow().get(&key) {
            return cached;
        }
        let margin = self.effective_top_margin_uncached(e, cb_width, depth);
        self.top_margin_cache.borrow_mut().insert(key, margin);
        margin
    }

    fn effective_top_margin_uncached(
        &self,
        e: BoxRef<'a>,
        cb_width: f32,
        depth: usize,
    ) -> Collapse {
        let s = self.style(e);
        let own = Collapse::of(s.margin[TOP].resolve(cb_width).unwrap_or(0.));
        if depth >= MAX_DEPTH
            || e.is_document_element()
            || !collapses_through(s)
            || s.border_width[TOP] > 0.
            || lp(s.padding[TOP], cb_width) > 0.
        {
            return own;
        }
        // Empty children that margins collapse through are skipped: their margins and
        // the next child's top margin all adjoin this box's top margin (CSS 2 §8.3.1).
        let content_width = horizontal_box(s, cb_width, None, false).content_width;
        let mut margin = own;
        for child in self.classify(e) {
            match child {
                Child::Block(c) if is_out_of_flow(self.style(c)) => continue,
                Child::Block(c) => {
                    margin = margin.join(self.effective_top_margin(c, content_width, depth + 1));
                    if !self.is_empty_through(c, depth + 1) {
                        return margin;
                    }
                    let bottom = self.style(c).margin[BOTTOM].resolve(content_width);
                    margin = margin.join(Collapse::of(bottom.unwrap_or(0.)));
                }
                Child::Inline(nodes) if self.is_blank_run(&nodes) => continue,
                Child::Inline(_) | Child::AnonymousTable(_) => return margin,
            }
        }
        margin
    }

    /// An in-flow block with no content, height, padding or border, whose top and
    /// bottom margins collapse through it.
    fn is_empty_through(&self, e: BoxRef<'a>, depth: usize) -> bool {
        if let Some(&cached) = self.empty_cache.borrow().get(&e) {
            return cached;
        }
        let empty = stacker::maybe_grow(STACK_RED_ZONE, STACK_GROWTH, || {
            self.is_empty_through_uncached(e, depth)
        });
        self.empty_cache.borrow_mut().insert(e, empty);
        empty
    }

    fn is_empty_through_uncached(&self, e: BoxRef<'a>, depth: usize) -> bool {
        let s = self.style(e);
        if depth >= MAX_DEPTH
            || !collapses_through(s)
            || e.is_document_element()
            || [TOP, BOTTOM].iter().any(|&side| s.border_width[side] > 0.)
            || [TOP, BOTTOM]
                .iter()
                .any(|&side| lp(s.padding[side], 0.) != 0.)
            || !matches!(definite_px(s.height), None | Some(0.))
            || matches!(s.height, ComputedSize::LengthPercentage(ComputedLengthPercentage::Percent(p)) if p > 0.)
            || definite_px(s.min_height).is_some_and(|m| m > 0.)
            || s.aspect_ratio.1.is_some()
            || self.widget(e).is_some()
            || self.replaced_size(e, 0., None, None).is_some()
        {
            return false;
        }
        self.classify(e).into_iter().all(|child| match child {
            Child::Block(c) => is_out_of_flow(self.style(c)) || self.is_empty_through(c, depth + 1),
            Child::Inline(nodes) => self.is_blank_run(&nodes),
            Child::AnonymousTable(_) => false,
        })
    }

    /// An inline run of collapsible white space only (it generates no line boxes).
    fn is_blank_run(&self, nodes: &[Flow<'a>]) -> bool {
        nodes.iter().all(|&n| match n {
            Flow::Text(id) => match &self.doc.node(id).kind {
                NodeKind::Text(t) => {
                    is_collapsible_space(t)
                        && self.text_style(id).is_some_and(|s| {
                            !matches!(
                                s.white_space,
                                WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
                            )
                        })
                }
                _ => true,
            },
            Flow::Box(c) => is_out_of_flow(self.style(c)),
            _ => false,
        })
    }

    // ---------------------------------------------------------------- intrinsic sizes

    /// (min-content, max-content) content-box widths.
    fn intrinsic(&self, e: BoxRef<'a>, depth: usize) -> (f32, f32) {
        let s = self.style(e);
        if depth >= MAX_DEPTH {
            return (0., 0.);
        }
        let content = |size: ComputedSize| match size {
            ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(w)) => {
                Some(match s.box_sizing {
                    aero_style::BoxSizing::BorderBox => (w - frame_h(s, 0.)).max(0.),
                    aero_style::BoxSizing::ContentBox => w,
                })
            }
            // Contributions size fit-content like min-content (no available width).
            ComputedSize::Intrinsic(k) => Some(self.keyword_width(e, k, 0., depth)),
            _ => None,
        };
        let (mut min, mut max) = match s.width {
            ComputedSize::Intrinsic(aero_style::IntrinsicSize::FitContent) => {
                self.content_intrinsic(e, depth)
            }
            width => match content(width) {
                Some(w) => (w, w),
                None => self.content_intrinsic(e, depth),
            },
        };
        // Min/max sizes clamp the contributions (CSS Sizing 3 §5.2).
        if let Some(limit) = content(s.max_width) {
            (min, max) = (min.min(limit), max.min(limit));
        }
        if let Some(limit) = content(s.min_width) {
            (min, max) = (min.max(limit), max.max(limit));
        }
        (min, max)
    }

    /// The content-box width an intrinsic size keyword stands for (CSS Sizing 3 §3.2),
    /// given the `available` content width for `fit-content`.
    fn keyword_width(
        &self,
        e: BoxRef<'a>,
        keyword: aero_style::IntrinsicSize,
        available: f32,
        depth: usize,
    ) -> f32 {
        let (min, max) = self.content_intrinsic(e, depth);
        match keyword {
            aero_style::IntrinsicSize::MinContent => min,
            aero_style::IntrinsicSize::MaxContent => max,
            aero_style::IntrinsicSize::FitContent => min.max(available).min(max),
        }
    }

    /// Intrinsic sizes of the content, ignoring the element's own `width`.
    fn content_intrinsic(&self, e: BoxRef<'a>, depth: usize) -> (f32, f32) {
        if let Some(cached) = self.intrinsic_cache.borrow().get(&e) {
            return *cached;
        }
        let sizes = stacker::maybe_grow(STACK_RED_ZONE, STACK_GROWTH, || {
            self.content_intrinsic_uncached(e, depth)
        });
        self.intrinsic_cache.borrow_mut().insert(e, sizes);
        sizes
    }

    fn content_intrinsic_uncached(&self, e: BoxRef<'a>, depth: usize) -> (f32, f32) {
        let s = self.style(e);
        if matches!(s.display, Display::Table | Display::InlineTable) {
            return self.table_intrinsic(e, depth);
        }
        if matches!(s.display, Display::Grid | Display::InlineGrid) {
            return self.grid_intrinsic(e, depth);
        }
        if let Some((w, _)) = self.replaced_size(e, 0., None, None) {
            // An inline SVG with only a ratio (viewBox) fills its container: it has no
            // min-content width, and the default object width as max-content.
            if e.local_name() == "svg" && s.width.is_auto() && !self.images.svg_natural_width(e.id)
            {
                return (0., w);
            }
            // A replaced element with a percentage width is compressible: no
            // min-content contribution, its natural width as max-content.
            if percent_width(s) {
                return (0., w);
            }
            return (w, w);
        }
        if let Some(widget) = self.widget(e) {
            let (w, _) = self.widget_size(e, &widget);
            return (w, w);
        }
        let (mut min, mut max) = (0f32, 0f32);
        let row_flex = matches!(s.display, Display::Flex | Display::InlineFlex)
            && matches!(
                s.flex_direction,
                aero_style::FlexDirection::Row | aero_style::FlexDirection::RowReverse
            );
        if row_flex {
            let mut nodes = Vec::new();
            self.flat_children(e, &mut nodes, 0);
            let gap = s.column_gap.map_or(0., |g| g.resolve(0.));
            let mut count = 0;
            for n in nodes {
                let (cmin, cmax) = match n {
                    Flow::Box(c) if is_absolute(self.style(c)) => continue,
                    // White space between flex items is not rendered (Flexbox §4).
                    Flow::Text(id) if matches!(&self.doc.node(id).kind, NodeKind::Text(t) if is_collapsible_space(t)) =>
                    {
                        continue;
                    }
                    Flow::Box(c) => self.outer_intrinsic(c, depth + 1),
                    other => {
                        let mut acc = InlineIntrinsic::default();
                        self.inline_intrinsic(other, &mut acc, depth + 1);
                        acc.finish()
                    }
                };
                if cmax == 0. && !matches!(n, Flow::Box(_)) {
                    continue;
                }
                count += 1;
                min = if s.flex_wrap == aero_style::FlexWrap::Nowrap {
                    min + cmin
                } else {
                    min.max(cmin)
                };
                max += cmax;
            }
            let gaps = gap * (count.max(1) - 1) as f32;
            return (
                min + if s.flex_wrap == aero_style::FlexWrap::Nowrap {
                    gaps
                } else {
                    0.
                },
                max + gaps,
            );
        }
        // Floats sit side by side, followed by any inline content beside them, so
        // their max-content widths add up until an in-flow block starts a new row.
        let mut row = 0f32;
        for child in self.classify(e) {
            let (cmin, cmax, beside_floats) = match child {
                Child::Block(c) => {
                    let cs = self.style(c);
                    if is_absolute(cs) {
                        continue;
                    }
                    let (cmin, cmax) = self.outer_intrinsic(c, depth + 1);
                    (cmin, cmax, cs.float != Float::None)
                }
                Child::Inline(nodes) => {
                    let mut acc = InlineIntrinsic::default();
                    for n in nodes {
                        self.inline_intrinsic(n, &mut acc, depth + 1);
                    }
                    let (cmin, cmax) = acc.finish();
                    (cmin, cmax, true)
                }
                Child::AnonymousTable(table_nodes) => {
                    let (cmin, cmax) =
                        self.table_intrinsic_from_children(s, &table_nodes, depth + 1);
                    (cmin, cmax, false)
                }
            };
            min = min.max(cmin);
            if beside_floats {
                row += cmax;
            } else {
                row = cmax;
            }
            max = max.max(row);
            if !beside_floats {
                row = 0.;
            }
        }
        (min, max.max(min))
    }

    fn outer_intrinsic(&self, e: BoxRef<'a>, depth: usize) -> (f32, f32) {
        let s = self.style(e);
        let (min, max) = self.intrinsic(e, depth);
        let margins =
            s.margin[LEFT].resolve(0.).unwrap_or(0.) + s.margin[RIGHT].resolve(0.).unwrap_or(0.);
        let extra = frame_h(s, 0.) + margins;
        (min + extra, max + extra)
    }

    fn inline_intrinsic(&self, flow: Flow<'a>, acc: &mut InlineIntrinsic, depth: usize) {
        if depth >= MAX_DEPTH {
            return;
        }
        let generated;
        let (text, s) = match flow {
            Flow::Text(id) => match (&self.doc.node(id).kind, self.text_style(id)) {
                (NodeKind::Text(text), Some(s)) => (text.as_str(), s),
                _ => return,
            },
            Flow::Generated(b) => {
                generated = self.generated_text(b);
                (generated.as_str(), self.style(b))
            }
            Flow::Marker(b) => {
                let s = self.style(b);
                generated = self.marker_text(b, s).map(|t| t + " ").unwrap_or_default();
                (generated.as_str(), s)
            }
            Flow::Box(e) => return self.inline_box_intrinsic(e, acc, depth),
        };
        {
            {
                let face = Face::for_style(s);
                // Match the inline formatter: transformed text, letter and word spacing.
                let transformed = transformed_text(text, s);
                let text = transformed.as_ref();
                let measure = |t: &str| {
                    let spacing = s.letter_spacing * t.chars().count() as f32;
                    match synthetic_caps(t, s) {
                        Some(runs) => {
                            runs.iter()
                                .map(|(run, small)| {
                                    let scale = if *small { SMALL_CAPS_SCALE } else { 1. };
                                    text_width(run, face, s.font_size * scale)
                                })
                                .sum::<f32>()
                                + spacing
                        }
                        None => text_width(t, face, s.font_size) + spacing,
                    }
                };
                let space = measure(" ") + s.word_spacing;
                let preserve = matches!(
                    s.white_space,
                    WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
                );
                let nowrap = matches!(s.white_space, WhiteSpace::Pre | WhiteSpace::Nowrap)
                    || s.text_wrap_mode == aero_style::TextWrapMode::Nowrap;
                if preserve {
                    acc.flush_space();
                    for (i, line) in text.split('\n').enumerate() {
                        if i > 0 {
                            acc.hard_break();
                        }
                        // The pieces inline layout places (and shapes, so the
                        // shape cache serves both passes).
                        let line = preserved_line(line);
                        if nowrap {
                            let w = measure(&line);
                            acc.line += w;
                            acc.word += w;
                            continue;
                        }
                        // A preserved space is a soft wrap opportunity after
                        // it (CSS Text 3 §4.1.2); with pre-wrap it hangs at
                        // the end of the line, so it adds no min-content.
                        let hang = s.white_space == WhiteSpace::PreWrap;
                        for piece in line.split_inclusive(' ') {
                            let w = measure(piece);
                            acc.line += w;
                            let word = piece.trim_end_matches(' ');
                            acc.word += if hang && word.len() < piece.len() {
                                if word.is_empty() { 0. } else { measure(word) }
                            } else {
                                w
                            };
                            if piece.ends_with(' ') {
                                acc.word_break();
                            }
                        }
                        acc.word_break();
                    }
                    return;
                }
                let mut first = true;
                for word in text.split([' ', '\t', '\r', '\n', '\u{c}']) {
                    if !first {
                        acc.space(space, !nowrap);
                    }
                    first = false;
                    if word.is_empty() {
                        continue;
                    }
                    acc.flush_space();
                    let w = measure(word);
                    acc.line += w;
                    acc.word += w;
                }
            }
        }
    }

    fn inline_box_intrinsic(&self, e: BoxRef<'a>, acc: &mut InlineIntrinsic, depth: usize) {
        {
            {
                let s = self.style(e);
                if e.local_name() == "br" {
                    acc.hard_break();
                    return;
                }
                if is_absolute(s) {
                    return;
                }
                if s.float != Float::None {
                    // Floats line up beside the inline content; they are not inline
                    // content, so white space around them stays collapsible.
                    let (min, max) = self.outer_intrinsic(e, depth + 1);
                    acc.word_break();
                    acc.min = acc.min.max(min);
                    acc.line += max;
                    return;
                }
                if is_block_level(s.display) {
                    acc.hard_break();
                    let (min, max) = self.outer_intrinsic(e, depth + 1);
                    acc.min = acc.min.max(min);
                    acc.max = acc.max.max(max);
                    return;
                }
                let atomic_replaced = self.replaced_size(e, 0., None, None).is_some()
                    || (matches!(e.local_name(), "img" | "video")
                        && (!s.width.is_auto() || !s.height.is_auto()));
                if atomic_replaced
                    || matches!(
                        s.display,
                        Display::InlineBlock
                            | Display::InlineFlex
                            | Display::InlineGrid
                            | Display::InlineTable
                    )
                {
                    let (min, max) = self.outer_intrinsic(e, depth + 1);
                    acc.flush_space();
                    acc.word_break();
                    acc.min = acc.min.max(min);
                    acc.line += max;
                    return;
                }
                let edge = |side: usize| {
                    s.margin[side].resolve(0.).unwrap_or(0.)
                        + s.border_width[side]
                        + lp(s.padding[side], 0.)
                };
                // Inline box edges are content; an edgeless box lets white space collapse
                // across it (an empty `<span>` keeps a trailing space trailing).
                let (left, right) = (edge(LEFT), edge(RIGHT));
                if left != 0. {
                    acc.flush_space();
                    acc.line += left;
                    acc.word += left;
                }
                let mut children = Vec::new();
                self.flat_children(e, &mut children, depth);
                for child in children {
                    self.inline_intrinsic(child, acc, depth + 1);
                }
                if right != 0. {
                    acc.flush_space();
                    acc.line += right;
                    acc.word += right;
                }
            }
        }
    }

    /// Used content size of a replaced element with a decoded image (CSS 2 §10.3.2, §10.6.2).
    /// `forced_width` is a content width imposed by the parent (stretch, flexing).
    fn replaced_size(
        &self,
        e: BoxRef<'a>,
        cb_width: f32,
        cb_height: Option<f32>,
        forced_width: Option<f32>,
    ) -> Option<(f32, f32)> {
        if e.pseudo.is_some() || !matches!(e.local_name(), "img" | "video" | "svg" | "canvas") {
            return None;
        }
        // A canvas's natural size is its bitmap's: the `width` and `height`
        // attributes, 300x150 by default (HTML §4.12.5).
        let canvas = e.local_name() == "canvas";
        let video = e.local_name() == "video";
        let (iw, ih) = match self.images.get(e.id) {
            // A video's natural size is its picture's, else its poster's,
            // else 300x150 (HTML §4.8.9).
            _ if video => match crate::media::snapshot(e.id) {
                Some(frame) => (frame.width() as f32, frame.height() as f32),
                None => match self.images.get(e.id) {
                    Some(poster) => (poster.width() as f32, poster.height() as f32),
                    None => (300., 150.),
                },
            },
            _ if canvas => {
                let (w, h) = super::canvas::attribute_size(
                    e.element.attr("width"),
                    e.element.attr("height"),
                );
                (w as f32, h as f32)
            }
            Some(image) => (image.width() as f32, image.height() as f32),
            None => self.images.svg_size(e.id)?,
        };
        let s = self.style(e);
        let fh = frame_h(s, cb_width);
        let fv = s.border_width[TOP]
            + s.border_width[BOTTOM]
            + lp(s.padding[TOP], cb_width)
            + lp(s.padding[BOTTOM], cb_width);
        let content = |v: f32, frame: f32| match s.box_sizing {
            aero_style::BoxSizing::BorderBox => (v - frame).max(0.),
            aero_style::BoxSizing::ContentBox => v,
        };
        let height_of = |size: ComputedSize| match (size, cb_height) {
            (ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(v)), _) => Some(v),
            (ComputedSize::LengthPercentage(lp), Some(cb)) => Some(lp.resolve(cb)),
            _ => None,
        };
        // In intrinsic sizing (no containing width yet) a percentage width
        // has nothing to resolve against and behaves as `auto` (CSS Sizing 3
        // §5.2.1: cyclic percentages of replaced elements).
        let intrinsic_percent = cb_width <= 0. && percent_width(s);
        let w = forced_width.or_else(|| {
            (!intrinsic_percent)
                .then(|| s.width.resolve(cb_width).map(|v| content(v, fh)))
                .flatten()
        });
        let h = height_of(s.height).map(|v| content(v, fv));
        let ratio = match s.aspect_ratio {
            (false, Some(r)) => r,
            _ if ih > 0. => iw / ih,
            _ => 1.,
        };
        let (mut w, mut h) = match (w, h) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, if ratio > 0. { w / ratio } else { ih }),
            (None, Some(h)) => (h * ratio, h),
            // An SVG with only a viewBox fills the available width (margins aside).
            (None, None)
                if cb_width > 0. && !canvas && !video && !self.images.svg_natural_width(e.id) =>
            {
                let margins = s.margin[LEFT].resolve(cb_width).unwrap_or(0.)
                    + s.margin[RIGHT].resolve(cb_width).unwrap_or(0.);
                let w = (cb_width - fh - margins).max(0.);
                (w, w / ratio)
            }
            (None, None) => (iw, ih),
        };
        // Percentage maximums do not constrain intrinsic contributions (no containing width yet).
        let percent_max =
            matches!(s.max_width, ComputedSize::LengthPercentage(lp) if lp.has_percentage());
        if !(percent_max && cb_width <= 0.)
            && let Some(max) = s.max_width.resolve(cb_width).map(|v| content(v, fh))
            && w > max
        {
            h = if s.height.is_auto() { max / ratio } else { h };
            w = max;
        }
        if let Some(max) = height_of(s.max_height).map(|v| content(v, fv))
            && h > max
        {
            w = if s.width.is_auto() { max * ratio } else { w };
            h = max;
        }
        Some((w.max(0.), h.max(0.)))
    }

    /// Shrink-to-fit content width (CSS 2 §10.3.5).
    fn shrink_to_fit(&self, e: BoxRef<'a>, available: f32) -> f32 {
        let s = self.style(e);
        if let Some(w) = s.width.resolve(available) {
            return match s.box_sizing {
                aero_style::BoxSizing::BorderBox => (w - frame_h(s, available)).max(0.),
                aero_style::BoxSizing::ContentBox => w,
            };
        }
        let (min, max) = self.intrinsic(e, 0);
        match s.width {
            ComputedSize::Intrinsic(aero_style::IntrinsicSize::MinContent) => return min,
            ComputedSize::Intrinsic(aero_style::IntrinsicSize::MaxContent) => return max,
            _ => {}
        }
        let margins = s.margin[LEFT].resolve(available).unwrap_or(0.)
            + s.margin[RIGHT].resolve(available).unwrap_or(0.);
        let available = (available - frame_h(s, available) - margins).max(0.);
        min.max(available).min(max)
    }

    // ---------------------------------------------------------------- block layout

    /// Lays out a block-level box whose margin box starts at `x` and border box at `y`.
    fn block(
        &mut self,
        e: BoxRef<'a>,
        cb_width: f32,
        x: f32,
        y: f32,
        sizing: Sizing,
        depth: usize,
    ) -> anyhow::Result<BlockOut> {
        // Deeply nested documents recurse through here; grow the stack on demand
        // rather than relying on the thread's stack size (debug frames are large).
        stacker::maybe_grow(STACK_RED_ZONE, STACK_GROWTH, || {
            self.block_cached(e, cb_width, x, y, sizing, depth)
        })
    }

    /// Lays out `e`, replaying an earlier layout of it under the same constraints when
    /// one is cached (the LayoutNG approach: results are cached at formatting-context
    /// roots). Flex measure/stretch passes and table natural/final passes lay out the
    /// same subtree repeatedly; without this, nested containers multiply that work.
    ///
    /// Only explicit formatting roots (flex, grid and table items, positioned boxes)
    /// with no floats around them are cached, so the result depends only on the key
    /// and translates with the box. Layouts with side effects outside their own items
    /// (positioned descendants handed to an outer containing block, z-index chunks in
    /// an outer stacking context, a block-in-inline link) are not cached.
    fn block_cached(
        &mut self,
        e: BoxRef<'a>,
        cb_width: f32,
        x: f32,
        y: f32,
        sizing: Sizing,
        depth: usize,
    ) -> anyhow::Result<BlockOut> {
        let skip = std::mem::take(&mut self.skip_block_cache);
        // In-flow blocks qualify too when no float is around them: their result
        // then depends on the key alone unless a float inside escapes into the
        // enclosing formatting context (checked below).
        let cacheable = self.caching
            && !skip
            && self.floats().is_empty()
            && self.link.is_none()
            && self.abs_cb_order.is_none();
        if !cacheable {
            return self.block_impl(e, cb_width, x, y, sizing, depth);
        }
        let key = BlockKey {
            item: e,
            cb_width: cb_width.to_bits(),
            width: sizing.width.map(f32::to_bits),
            height: sizing.height.map(f32::to_bits),
            cb_height: sizing.cb_height.map(f32::to_bits),
            content_offset: sizing.content_offset.to_bits(),
            flex_cb_height: self.flex_cb_height.map(f32::to_bits),
        };
        if let Some(hit) = self.block_cache.get(&key).cloned() {
            return Ok(self.replay_block(&hit, x, y));
        }
        if let Some(hit) = self.recall_block(&key) {
            self.block_cache.insert(key, hit.clone());
            return Ok(self.replay_block(&hit, x, y));
        }
        let (order, anchor, start) = (self.order, self.next_anchor, self.items.len());
        let deferred: Vec<usize> = self.positioned.iter().map(Vec::len).collect();
        let chunks: Vec<usize> = self.stacking.iter().map(Vec::len).collect();
        let out = self.block_impl(e, cb_width, x, y, sizing, depth)?;
        // Chunks this layout handed to the enclosing stacking context are kept with
        // it: share their items instead of copying them.
        if let (Some(frame), Some(&before)) = (self.stacking.last_mut(), chunks.last()) {
            for chunk in frame.iter_mut().skip(before) {
                if chunk.items.len() > 1 {
                    let items: std::sync::Arc<[DisplayItem]> =
                        std::mem::take(&mut chunk.items).into();
                    chunk.items.push(group(items, 0., 0., 0));
                }
            }
        }
        if self.floats().is_empty()
            && let Some(escaped) = self.escaped_effects(&deferred, &chunks, order)
            && self.items.len() >= start
            && self.link.is_none()
            && self.abs_cb_order.is_none()
        {
            // The items move into a shared group that stays in place here.
            let items: std::sync::Arc<[DisplayItem]> = self.items.drain(start..).collect();
            if !items.is_empty() {
                self.items.push(group(items.clone(), 0., 0., 0));
            }
            self.block_cache.insert(
                key,
                std::rc::Rc::new(CachedBlock {
                    items,
                    out,
                    x,
                    y,
                    order,
                    anchor,
                    order_delta: self.order - order,
                    anchor_delta: self.next_anchor - anchor,
                    escaped,
                }),
            );
        }
        Ok(out)
    }

    /// What a layout left outside its own items, given the frame lengths before it:
    /// chunks appended to the enclosing stacking context, and positioned boxes handed
    /// to the enclosing or initial containing block. `None` when a replay could not
    /// reproduce them (frames pushed or popped, or a chunk clipped by a box outside
    /// the laid-out subtree).
    fn escaped_effects(
        &self,
        deferred: &[usize],
        chunks: &[usize],
        order: u32,
    ) -> Option<Escaped<'a>> {
        if self.positioned.len() != deferred.len() || self.stacking.len() != chunks.len() {
            return None;
        }
        let mut escaped = Escaped::default();
        for (i, (frame, &before)) in self.positioned.iter().zip(deferred).enumerate() {
            if frame.len() == before {
                continue;
            }
            let first = i == 0;
            if !first && i + 1 != self.positioned.len() {
                return None;
            }
            escaped
                .deferred
                .extend(frame[before..].iter().map(|&d| (first, d)));
        }
        for (i, (frame, &before)) in self.stacking.iter().zip(chunks).enumerate() {
            if frame.len() == before {
                continue;
            }
            if i + 1 != self.stacking.len()
                || frame[before..]
                    .iter()
                    .any(|c| c.order <= order || (c.cb_order != 0 && c.cb_order <= order))
            {
                return None;
            }
            escaped.chunks.extend(frame[before..].iter().cloned());
        }
        Some(escaped)
    }

    /// Replays a cached formatting-root layout at (`x`, `y`). Tree-order numbers and
    /// anchor ids are shifted to what a fresh layout at this point would assign, so
    /// paint order and static positions resolve exactly as without the cache.
    fn replay_block(&mut self, hit: &CachedBlock<'a>, x: f32, y: f32) -> BlockOut {
        let (dx, dy) = (x - hit.x, y - hit.y);
        // Shifts wrap: a result kept from an earlier layout may have been laid
        // out at higher counters than this layout has reached.
        let order_shift = self.order.wrapping_sub(hit.order);
        let anchor_shift = self.next_anchor.wrapping_sub(hit.anchor);
        let place = |item: &mut DisplayItem| {
            if dx != 0. || dy != 0. {
                translate(item, dx, dy);
            }
            match item {
                DisplayItem::Anchor { id, .. } => *id = id.wrapping_add(anchor_shift),
                DisplayItem::Group {
                    anchor_shift: shift,
                    ..
                } => *shift = shift.wrapping_add(anchor_shift),
                _ => {}
            }
        };
        if !hit.items.is_empty() {
            self.items
                .push(group(hit.items.clone(), dx, dy, anchor_shift));
        }
        for &(first, d) in &hit.escaped.deferred {
            let frame = if first {
                self.positioned.first_mut()
            } else {
                self.positioned.last_mut()
            };
            if let Some(frame) = frame {
                frame.push(Deferred {
                    anchor: d.anchor.wrapping_add(anchor_shift),
                    static_x: d.static_x + dx,
                    static_y: d.static_y + dy,
                    order: d.order.wrapping_add(order_shift),
                    ..d
                });
            }
        }
        if let Some(frame) = self.stacking.last_mut() {
            for chunk in &hit.escaped.chunks {
                let mut chunk = chunk.clone();
                chunk.order = chunk.order.wrapping_add(order_shift);
                if chunk.cb_order != 0 {
                    chunk.cb_order = chunk.cb_order.wrapping_add(order_shift);
                }
                chunk.items.iter_mut().for_each(place);
                frame.push(chunk);
            }
        }
        self.order += hit.order_delta;
        self.next_anchor += hit.anchor_delta;
        let out = &hit.out;
        BlockOut {
            height: out.height,
            margin_right_edge: out.margin_right_edge + dx,
            margin_bottom: out.margin_bottom,
            first_baseline: out.first_baseline.map(|b| b + dy),
            last_baseline: out.last_baseline.map(|b| b + dy),
        }
    }

    fn memo_key(&self, item: BoxRef<'a>, flex: bool) -> MemoKey {
        MemoKey {
            id: item.id,
            pseudo: item.pseudo,
            flex,
            rtl: self.container_rtl(item),
            cb_width: 0,
            width: None,
            height: None,
            cb_height: None,
            content_offset: 0,
            flex_cb_height: None,
        }
    }

    fn block_memo_key(&self, key: &BlockKey<'a>) -> MemoKey {
        MemoKey {
            cb_width: key.cb_width,
            width: key.width,
            height: key.height,
            cb_height: key.cb_height,
            content_offset: key.content_offset,
            flex_cb_height: key.flex_cb_height,
            ..self.memo_key(key.item, false)
        }
    }

    fn flex_memo_key(&self, key: &FlexItemKey<'a>) -> MemoKey {
        MemoKey {
            cb_width: key.cb_width,
            width: Some(key.width),
            height: key.height,
            flex_cb_height: key.flex_cb_height,
            ..self.memo_key(key.item, true)
        }
    }

    /// The previous layout's result for `key`, as a cache entry of this layout,
    /// if the box's subtree did not change since.
    fn recall_block(&self, key: &BlockKey<'a>) -> Option<std::rc::Rc<CachedBlock<'a>>> {
        let memo = self.memo.as_ref()?;
        let mkey = self.block_memo_key(key);
        let (entry_epoch, entry) = memo.blocks.get(&mkey)?;
        if !is_entry_valid_at(
            self.doc,
            &memo.recalled_history,
            &mut self.covered_cache.borrow_mut(),
            mkey.id,
            entry_epoch,
        ) {
            return None;
        }
        if !self.recallable(key.item) {
            return None;
        }
        if key.item.pseudo.is_none() {
            self.recalled_roots.borrow_mut().insert(key.item.id);
        }
        #[cfg(test)]
        RECALLS.with(|r| r.set(r.get() + 1));
        Some(std::rc::Rc::new(CachedBlock {
            items: entry.items.clone(),
            out: entry.out,
            x: entry.x,
            y: entry.y,
            order: entry.order,
            anchor: entry.anchor,
            order_delta: entry.order_delta,
            anchor_delta: entry.anchor_delta,
            escaped: Escaped {
                deferred: Vec::new(),
                chunks: entry
                    .chunks
                    .iter()
                    .map(|(z, order, cb_order, items)| Chunk {
                        z: *z,
                        order: *order,
                        cb_order: *cb_order,
                        items: if items.is_empty() {
                            Vec::new()
                        } else {
                            vec![group(items.clone(), 0., 0., 0)]
                        },
                    })
                    .collect(),
            },
        }))
    }

    /// As `recall_block`, for the flex item cache.
    fn recall_flex(&mut self, key: FlexItemKey<'a>) -> Option<std::rc::Rc<FlexItemLayout>> {
        let memo = self.memo.clone()?;
        let mkey = self.flex_memo_key(&key);
        let (entry_epoch, entry) = memo.flex.get(&mkey)?;
        if !is_entry_valid_at(
            self.doc,
            &memo.recalled_history,
            &mut self.covered_cache.borrow_mut(),
            mkey.id,
            entry_epoch,
        ) {
            return None;
        }
        if !self.recallable(key.item) {
            return None;
        }
        if key.item.pseudo.is_none() {
            self.recalled_roots.borrow_mut().insert(key.item.id);
        }
        #[cfg(test)]
        RECALLS.with(|r| r.set(r.get() + 1));
        let layout = std::rc::Rc::new(FlexItemLayout {
            items: entry.items.clone(),
            height: entry.height,
            baseline: entry.baseline,
            order_delta: entry.order_delta,
            anchor_delta: entry.anchor_delta,
            anchor: entry.anchor,
            order: entry.order,
            chunks: entry
                .chunks
                .iter()
                .map(|(z, order, cb_order, items)| Chunk {
                    z: *z,
                    order: *order,
                    cb_order: *cb_order,
                    items: if items.is_empty() {
                        Vec::new()
                    } else {
                        vec![group(items.clone(), 0., 0., 0)]
                    },
                })
                .collect(),
        });
        self.flex_item_cache.insert(key, layout.clone());
        Some(layout)
    }

    /// Whether the previous layout of `b` still holds (see `LayoutMemo`).
    fn recallable(&self, b: BoxRef<'a>) -> bool {
        let Some(memo) = &self.memo else {
            return false;
        };
        // A numbered list item's marker depends on its earlier siblings.
        let s = self.style(b);
        if s.display == Display::ListItem
            && !matches!(
                s.list_style_type,
                ListStyleType::None
                    | ListStyleType::Disc
                    | ListStyleType::Circle
                    | ListStyleType::Square
                    | ListStyleType::DisclosureOpen
                    | ListStyleType::DisclosureClosed
            )
        {
            return false;
        }
        let mut current = b.id;
        while let Some(root) = self.doc.tree_root(current)
            && let Some(data) = self.doc.shadow_data(root)
        {
            if !self.light_tree_clean(data.host, memo) {
                return false;
            }
            current = data.host;
        }
        self.subtree_clean(b.id, memo)
    }

    /// No node of `host`'s light tree changed since `memo`: its shadow
    /// tree's slot assignments are as they were.
    fn light_tree_clean(&self, host: NodeId, memo: &LayoutMemo) -> bool {
        if self.doc.subtree_generation(host) <= memo.generation {
            return true;
        }
        if let Some(&clean) = self.light_clean.borrow().get(&host) {
            return clean;
        }
        let mut clean = self.doc.touched(host) <= memo.version;
        if clean {
            let mut pending: Vec<NodeId> = self
                .doc
                .children(host)
                .filter(|&c| self.doc.subtree_generation(c) > memo.generation)
                .collect();
            while let Some(id) = pending.pop() {
                if self.doc.touched(id) > memo.version {
                    clean = false;
                    break;
                }
                pending.extend(
                    self.doc
                        .children(id)
                        .filter(|&c| self.doc.subtree_generation(c) > memo.generation),
                );
            }
        }
        self.light_clean.borrow_mut().insert(host, clean);
        clean
    }

    /// The node itself is as the memo's layout saw it (see `LayoutMemo`).
    fn node_clean(&self, id: NodeId, memo: &LayoutMemo) -> bool {
        if self.doc.touched(id) > memo.version {
            return false;
        }
        let Some(e) = DomElement::new(self.doc, id) else {
            return true;
        };
        // Drawing changes a canvas without touching its node. (A video's
        // picture size changes touch it; new pictures are swapped in at paint.)
        if e.local_name() == "canvas" {
            return false;
        }
        if let Some(root) = self.doc.shadow_root(id)
            && (self.doc.touched(root) > memo.version || !self.light_tree_clean(id, memo))
        {
            return false;
        }
        let same = |new: Option<&std::sync::Arc<ComputedStyle>>,
                    old: Option<&std::sync::Arc<ComputedStyle>>| match (new, old)
        {
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b) || **a == **b,
            (None, None) => true,
            _ => false,
        };
        same(self.styled.style_for(e), memo.styles.get(id, None))
            && [
                PseudoElement::Before,
                PseudoElement::After,
                PseudoElement::Placeholder,
            ]
            .iter()
            .all(|&p| same(self.styled.pseudo_for(e, p), memo.styles.get(id, Some(p))))
            && (self.counters_unchanged
                || [
                    PseudoElement::Before,
                    PseudoElement::After,
                    PseudoElement::Marker,
                ]
                .iter()
                .all(|&p| self.counter_texts.get(&(id, p)) == memo.counters.get(&(id, p))))
    }

    fn flat_children_of(&self, id: NodeId) -> Vec<NodeId> {
        if self.doc.has_shadow_trees() {
            self.doc.flat_children(id)
        } else {
            self.doc.children(id).collect()
        }
    }

    /// No node of `root`'s flat subtree changed (`node_clean`), memoized per node.
    fn subtree_clean(&self, root: NodeId, memo: &LayoutMemo) -> bool {
        // The cascade left the subtree out: no node in it changed and every
        // style object is the prior one, which this memo's layout used (both
        // were kept by the same layout). Counters depend on earlier elements
        // and canvases change without their node, so only subtrees containing
        // a `<canvas>` (or documents with changed counters) need to walk.
        if self.styled.is_unchanged(self.doc, root)
            && self.counters_unchanged
            && !self.canvas_ancestors.contains(&root)
        {
            return true;
        }
        if let Some(&clean) = self.clean.borrow().get(&root) {
            return clean;
        }
        let set = |id: NodeId, clean: bool| {
            self.clean.borrow_mut().insert(id, clean);
        };
        if !self.node_clean(root, memo) {
            set(root, false);
            return false;
        }
        // Post-order walk: a node is clean once all its children are.
        let mut stack = vec![(root, self.flat_children_of(root), 0usize)];
        let mut last = true;
        while let Some((id, children, next)) = stack.last_mut() {
            let id = *id;
            if !last || *next == children.len() {
                set(id, last);
                stack.pop();
                continue;
            }
            let child = children[*next];
            *next += 1;
            let known = self.clean.borrow().get(&child).copied();
            last = match known {
                Some(clean) => clean,
                None if !self.node_clean(child, memo) => {
                    set(child, false);
                    false
                }
                None => {
                    let grandchildren = self.flat_children_of(child);
                    stack.push((child, grandchildren, 0));
                    true
                }
            };
        }
        last
    }

    /// This layout's results, for the next layout of the same document.
    // The cache keys hash a `Document` by address, not through its cells.
    #[allow(clippy::mutable_key_type)]
    fn take_memo(&mut self) -> LayoutMemo {
        let blocks_raw = std::mem::take(&mut self.block_cache);
        let flex_raw = std::mem::take(&mut self.flex_item_cache);
        let styles = if let Some(table) = &self.styled.table {
            MemoStyles::Table(table.clone())
        } else {
            let tree = &self.styled.tree;
            let mut map = aero_style::FxHashMap::default();
            map.reserve(tree.styles.len() + tree.pseudo_styles.len());
            map.extend(tree.styles.iter().map(|(e, s)| ((e.id, None), s.clone())));
            map.extend(
                tree.pseudo_styles
                    .iter()
                    .map(|((e, p), s)| ((e.id, Some(*p)), s.clone())),
            );
            MemoStyles::Map(map)
        };
        let new_blocks: Vec<(MemoKey, std::sync::Arc<MemoBlock>)> = blocks_raw
            .into_iter()
            .filter(|(_, entry)| entry.escaped.deferred.is_empty())
            .map(|(key, entry)| {
                (
                    self.block_memo_key(&key),
                    std::sync::Arc::new(MemoBlock {
                        items: entry.items.clone(),
                        out: entry.out,
                        x: entry.x,
                        y: entry.y,
                        order: entry.order,
                        anchor: entry.anchor,
                        order_delta: entry.order_delta,
                        anchor_delta: entry.anchor_delta,
                        chunks: entry
                            .escaped
                            .chunks
                            .iter()
                            .map(|c| (c.z, c.order, c.cb_order, c.items.as_slice().into()))
                            .collect(),
                    }),
                )
            })
            .collect();
        let new_flex: Vec<(MemoKey, std::sync::Arc<MemoFlex>)> = flex_raw
            .into_iter()
            .map(|(key, entry)| {
                (
                    self.flex_memo_key(&key),
                    std::sync::Arc::new(MemoFlex {
                        items: entry.items.clone(),
                        height: entry.height,
                        baseline: entry.baseline,
                        order_delta: entry.order_delta,
                        anchor_delta: entry.anchor_delta,
                        anchor: entry.anchor,
                        order: entry.order,
                        chunks: entry
                            .chunks
                            .iter()
                            .map(|c| (c.z, c.order, c.cb_order, c.items.as_slice().into()))
                            .collect(),
                    }),
                )
            })
            .collect();
        let recalled_roots = self.recalled_roots.take();
        let mut images = self.image_list.borrow().images.clone();
        let prev_last_compacted = self
            .memo
            .as_ref()
            .map_or(images.len(), |m| m.last_compacted_images);
        let (epoch, recalled_history, blocks, flex, last_compacted_images) =
            if let Some(prior) = self.memo.as_ref()
                && !recalled_roots.is_empty()
            {
                let new_epoch = prior.epoch + 1;
                let mut history = prior.recalled_history.clone();
                history.push(std::sync::Arc::new(recalled_roots));
                let mut blocks_delta = prior.blocks.delta.clone();
                blocks_delta.reserve(new_blocks.len());
                for (k, v) in new_blocks {
                    blocks_delta.insert(k, (new_epoch, v));
                }
                let mut flex_delta = prior.flex.delta.clone();
                flex_delta.reserve(new_flex.len());
                for (k, v) in new_flex {
                    flex_delta.insert(k, (new_epoch, v));
                }
                let max_entries = (self.doc.len() * 4).max(1024);
                let need_image_compact =
                    images.len() > prev_last_compacted.saturating_mul(2).max(16);
                let need_store_compact = need_image_compact
                    || history.len() >= MAX_MEMO_HISTORY
                    || (blocks_delta.len() > 512
                        && blocks_delta.len() * 4 > prior.blocks.base.len())
                    || (flex_delta.len() > 512 && flex_delta.len() * 4 > prior.flex.base.len())
                    || (prior.blocks.base.len() + blocks_delta.len() > max_entries)
                    || (prior.flex.base.len() + flex_delta.len() > max_entries);
                if need_store_compact {
                    let mut cache = aero_style::FxHashMap::default();
                    let mut compact_blocks = compact_memo_store(
                        self.doc,
                        &prior.blocks.base,
                        &blocks_delta,
                        &history,
                        &mut cache,
                    );
                    let mut compact_flex = compact_memo_store(
                        self.doc,
                        &prior.flex.base,
                        &flex_delta,
                        &history,
                        &mut cache,
                    );
                    let last_compacted = if need_image_compact {
                        compact_memo_images(&mut images, &mut compact_blocks, &mut compact_flex);
                        images.len()
                    } else {
                        prev_last_compacted
                    };
                    (
                        0,
                        Vec::new(),
                        MemoStore::from_base(compact_blocks),
                        MemoStore::from_base(compact_flex),
                        last_compacted,
                    )
                } else {
                    (
                        new_epoch,
                        history,
                        MemoStore {
                            base: std::sync::Arc::clone(&prior.blocks.base),
                            delta: blocks_delta,
                        },
                        MemoStore {
                            base: std::sync::Arc::clone(&prior.flex.base),
                            delta: flex_delta,
                        },
                        prev_last_compacted,
                    )
                }
            } else {
                let mut blocks_map: aero_style::FxHashMap<MemoKey, std::sync::Arc<MemoBlock>> =
                    new_blocks.into_iter().collect();
                let mut flex_map: aero_style::FxHashMap<MemoKey, std::sync::Arc<MemoFlex>> =
                    new_flex.into_iter().collect();
                if self.memo.is_some() && images.len() > 16 {
                    compact_memo_images(&mut images, &mut blocks_map, &mut flex_map);
                }
                let last_compacted = images.len();
                (
                    0,
                    Vec::new(),
                    MemoStore::from_base(blocks_map),
                    MemoStore::from_base(flex_map),
                    last_compacted,
                )
            };
        LayoutMemo {
            version: self.doc.version(),
            generation: self.styled.generation,
            styles,
            counters: std::sync::Arc::clone(&self.counter_texts),
            epoch,
            recalled_history,
            blocks,
            flex,
            images,
            last_compacted_images,
            canvas_nodes: std::sync::Arc::clone(&self.canvas_nodes),
            canvas_ancestors: std::sync::Arc::clone(&self.canvas_ancestors),
        }
    }

    fn block_impl(
        &mut self,
        e: BoxRef<'a>,
        cb_width: f32,
        x: f32,
        y: f32,
        sizing: Sizing,
        depth: usize,
    ) -> anyhow::Result<BlockOut> {
        // Content nested deeper than browsers render (their HTML parsers
        // flatten such trees) is skipped, not the page.
        if depth > MAX_DEPTH {
            return Ok(BlockOut {
                height: 0.,
                margin_right_edge: x,
                margin_bottom: Collapse::of(0.),
                first_baseline: None,
                last_baseline: None,
            });
        }
        BLOCK_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let s = self.style(e);
        let z_item = std::mem::take(&mut self.item_z_index)
            && s.z_index.is_some()
            && s.position == Position::Static;
        let mut h = horizontal_box(s, cb_width, sizing.width, self.container_rtl(e));
        if matches!(s.display, Display::Table | Display::InlineTable)
            && sizing.width.is_none()
            && s.width.is_auto()
        {
            // Tables with auto width shrink to fit their columns (CSS 2 §17.5.2).
            let fit = self.shrink_to_fit(e, cb_width);
            let ml = s.margin[LEFT].resolve(cb_width);
            let mr = s.margin[RIGHT].resolve(cb_width);
            let (l, r, w) = resolve_margins(
                self.container_rtl(e),
                ml,
                mr,
                cb_width - fit - frame_h(s, cb_width),
                fit,
            );
            h.margin_left = l;
            h.margin_right = r;
            h.content_width = w;
        }
        if let (ComputedSize::Intrinsic(keyword), None) = (s.width, sizing.width) {
            self.intrinsic_keyword_width(e, s, keyword, cb_width, &mut h, depth);
        }
        // Keyword min/max widths (lengths were applied by `horizontal_box`). They also
        // clamp widths forced by the parent (grid and flex items).
        if matches!(s.min_width, ComputedSize::Intrinsic(_))
            || matches!(s.max_width, ComputedSize::Intrinsic(_))
        {
            let available = sizing
                .width
                .unwrap_or((cb_width - frame_h(s, cb_width)).max(0.));
            let mut w = h.content_width;
            if let ComputedSize::Intrinsic(k) = s.max_width {
                w = w.min(self.keyword_width(e, k, available, depth));
            }
            if let ComputedSize::Intrinsic(k) = s.min_width {
                w = w.max(self.keyword_width(e, k, available, depth));
            }
            if sizing.width.is_some() {
                h.content_width = w;
            } else if w != h.content_width {
                let ml = s.margin[LEFT].resolve(cb_width);
                let mr = s.margin[RIGHT].resolve(cb_width);
                let space = cb_width - w - frame_h(s, cb_width);
                let (l, r, w) = resolve_margins(self.container_rtl(e), ml, mr, space, w);
                (h.margin_left, h.margin_right, h.content_width) = (l, r, w);
            }
        }
        let replaced = self.replaced_size(e, cb_width, sizing.cb_height, sizing.width);
        let intrinsic_width = replaced
            .map(|(w, _)| w)
            .or_else(|| self.widget(e).map(|widget| self.widget_size(e, &widget).0));
        if let Some(w) = intrinsic_width
            && sizing.width.is_none()
            && s.width.is_auto()
        {
            // Block-level replaced elements use their intrinsic width, not the containing block's.
            let ml = s.margin[LEFT].resolve(cb_width);
            let mr = s.margin[RIGHT].resolve(cb_width);
            let (l, r, w) = resolve_margins(
                self.container_rtl(e),
                ml,
                mr,
                cb_width - w - frame_h(s, cb_width),
                w,
            );
            h.margin_left = l;
            h.margin_right = r;
            h.content_width = w;
        }
        let border_x = x + h.margin_left;
        let content_x = border_x + h.border[LEFT] + h.padding[LEFT];
        let content_top = y + h.border[TOP] + h.padding[TOP];
        let start = self.items.len();
        let clips = !self.overflow_propagated(e)
            && (s.overflow_x != Overflow::Visible || s.overflow_y != Overflow::Visible);
        let new_bfc = establishes_bfc(s, e.is_document_element()) || sizing.formatting_root;
        if new_bfc {
            self.bfcs.push(Vec::new());
        }
        let positioned = s.position != Position::Static;
        if positioned {
            self.positioned.push(Vec::new());
        }
        self.order += 1;
        let my_order = self.order;
        let cb_order = match s.position {
            Position::Fixed => 0,
            Position::Absolute => self.abs_cb_order.take().unwrap_or(0),
            _ => my_order,
        };
        // Where an out-of-flow box sits in the tree decides its paint order
        // among equal z-indexes, not when it was laid out (CSS 2 App. E).
        let tree_order = match s.position {
            Position::Absolute | Position::Fixed => self.abs_tree_order.take().unwrap_or(my_order),
            _ => my_order,
        };
        // CSS 2 Appendix E / Compositing: z-index on positioned boxes, opacity < 1 and the root.
        let stacking_context = e.is_document_element()
            || (positioned && s.z_index.is_some())
            || z_item
            || matches!(s.position, Position::Sticky | Position::Fixed)
            || s.opacity < 1.
            || has_transform(s)
            || !s.filter.is_empty();
        if stacking_context {
            self.stacking.push(Vec::new());
        }

        let mut first_baseline = None;
        let mut last_baseline = None;
        let collapse_top = !new_bfc && h.border[TOP] == 0. && h.padding[TOP] == 0.;
        let mut cursor = content_top + sizing.content_offset;
        let mut pending = Collapse::default();
        let mut seen_in_flow = false;
        let frame_v = h.border[TOP] + h.border[BOTTOM] + h.padding[TOP] + h.padding[BOTTOM];
        let to_content = |v: f32| match s.box_sizing {
            aero_style::BoxSizing::BorderBox => (v - frame_v).max(0.),
            aero_style::BoxSizing::ContentBox => v,
        };
        // Percentage heights resolve only against a definite containing block height.
        let px = |size: ComputedSize| match (size, sizing.cb_height) {
            (ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(v)), _) => {
                Some(to_content(v))
            }
            (ComputedSize::LengthPercentage(ComputedLengthPercentage::Percent(p)), Some(cb)) => {
                Some(to_content(cb * p / 100.))
            }
            (
                ComputedSize::LengthPercentage(calc @ ComputedLengthPercentage::Calc(_)),
                Some(cb),
            ) => Some(to_content(calc.resolve(cb))),
            _ => None,
        };
        let definite_height = sizing.height.or(px(s.height)).map(|h| {
            let h = px(s.max_height).map_or(h, |max| h.min(max));
            px(s.min_height).map_or(h, |min| h.max(min))
        });
        let flex = matches!(s.display, Display::Flex | Display::InlineFlex);
        if flex {
            let limits = (
                px(s.min_height).unwrap_or(0.),
                px(s.max_height).unwrap_or(f32::INFINITY),
            );
            let (height, baseline) = self.flex(
                e,
                s,
                content_x,
                content_top,
                h.content_width,
                definite_height,
                limits,
                depth + 1,
            )?;
            cursor = content_top + height;
            first_baseline = baseline;
            last_baseline = baseline;
        }
        let grid = matches!(s.display, Display::Grid | Display::InlineGrid);
        if grid {
            let (height, baseline) = self.grid(
                e,
                s,
                content_x,
                content_top,
                h.content_width,
                definite_height,
                depth + 1,
            )?;
            cursor = content_top + height;
            first_baseline = baseline;
            last_baseline = baseline;
        }
        let table = matches!(s.display, Display::Table | Display::InlineTable);
        if table {
            let (height, baseline) =
                self.table(e, s, content_x, content_top, h.content_width, depth + 1)?;
            cursor = content_top + height;
            first_baseline = baseline;
            last_baseline = baseline;
        }
        let widget = self.widget(e);
        if let Some(widget) = &widget {
            let (_, widget_height) = self.widget_size(e, widget);
            let height = definite_height.unwrap_or(widget_height);
            cursor = content_top + height;
            if matches!(widget, widgets::Widget::Range(_)) {
                // Sliders sit on their bottom border edge (as in Chrome).
                let bottom =
                    content_top + height + lp(s.padding[BOTTOM], cb_width) + s.border_width[BOTTOM];
                first_baseline = Some(bottom);
                last_baseline = Some(bottom);
            } else if !matches!(
                widget,
                widgets::Widget::Check { .. }
                    | widgets::Widget::Progress(_)
                    | widgets::Widget::Meter(..)
                    | widgets::Widget::Color(_)
            ) {
                // Controls align on their text baseline (first line for textareas).
                let (ascent, descent) = Face::for_style(s).metrics(s.font_size);
                let line = if matches!(widget, widgets::Widget::TextArea { .. }) {
                    line_height(s)
                } else {
                    height
                };
                let baseline = content_top + (line - (ascent + descent)) / 2. + ascent;
                first_baseline = Some(baseline);
                last_baseline = Some(baseline);
            }
        }
        if let Some((_, image_height)) = replaced {
            let image = match self.images.get(e.id) {
                // A canvas paints its bitmap, once a rendering context drew it.
                _ if e.local_name() == "canvas" => super::canvas::snapshot(e.id),
                // A video paints its current picture, else its poster.
                image if e.local_name() == "video" => {
                    crate::media::snapshot(e.id).or_else(|| image.cloned())
                }
                Some(image) => Some(image.clone()),
                None => self.images.svg_bitmap(e.id, h.content_width, image_height),
            };
            if let (Visibility::Visible, Some(image)) = (s.visibility, image) {
                let content = Rect {
                    x: content_x,
                    y: content_top,
                    width: h.content_width,
                    height: image_height,
                };
                let rect = object_fit_rect(s, content, image.width() as f32, image.height() as f32);
                let image_idx = self.image_list.borrow_mut().push(image);
                let clip = rect.width > content.width + 0.01 || rect.height > content.height + 0.01;
                if clip {
                    self.items.push(DisplayItem::PushClip {
                        rect: content,
                        radii: [(0., 0.); 4],
                    });
                }
                self.items.push(DisplayItem::Image {
                    rect,
                    image: image_idx,
                });
                if clip {
                    self.items.push(DisplayItem::PopClip);
                }
            }
            cursor = content_top + image_height;
        }
        for child in if flex || grid || table || replaced.is_some() || widget.is_some() {
            Vec::new()
        } else {
            self.classify(e)
        } {
            match child {
                Child::Block(c) => {
                    let cs = self.style(c);
                    if is_absolute(cs) {
                        self.defer_absolute(c, content_x, cursor + pending.value());
                        continue;
                    }
                    if cs.float != Float::None {
                        self.place_float(
                            c,
                            content_x,
                            h.content_width,
                            definite_height,
                            cursor + pending.value(),
                            depth + 1,
                        )?;
                        continue;
                    }
                    let top = self.effective_top_margin(c, h.content_width, depth + 1);
                    let gap = if !seen_in_flow && collapse_top {
                        0.
                    } else {
                        pending.join(top).value()
                    };
                    let mut child_y = cursor + gap;
                    child_y = self.clearance(cs, child_y);
                    // BFC roots (e.g. overflow:hidden) are placed beside floats, not under them.
                    let (mut child_x, mut child_cb) = (content_x, h.content_width);
                    if establishes_bfc(cs, false) {
                        let (l, r) = float_space(
                            self.floats(),
                            child_y,
                            1.,
                            content_x,
                            content_x + h.content_width,
                        );
                        child_x = l;
                        child_cb = (r - l).max(0.);
                    }
                    let out = self.block(
                        c,
                        child_cb,
                        child_x,
                        child_y,
                        Sizing {
                            cb_height: definite_height,
                            ..Sizing::default()
                        },
                        depth + 1,
                    )?;
                    first_baseline = first_baseline.or(out.first_baseline);
                    last_baseline = out.last_baseline.or(last_baseline);
                    cursor = child_y + out.height;
                    if !seen_in_flow && collapse_top && self.is_empty_through(c, depth + 1) {
                        // Its margins already joined this box's top margin.
                        continue;
                    }
                    pending = out.margin_bottom;
                    seen_in_flow = true;
                }
                Child::Inline(nodes) => {
                    let gap = if !seen_in_flow && collapse_top {
                        0.
                    } else {
                        pending.value()
                    };
                    cursor += gap;
                    let saved = std::mem::replace(&mut self.inline_cb_height, definite_height);
                    let out = self.inline(s, &nodes, content_x, h.content_width, cursor, depth);
                    self.inline_cb_height = saved;
                    let out = out?;
                    first_baseline = first_baseline.or(out.first_baseline);
                    last_baseline = out.last_baseline.or(last_baseline);
                    cursor += out.height;
                    pending = Collapse::default();
                    seen_in_flow = true;
                }
                Child::AnonymousTable(table_nodes) => {
                    let gap = if !seen_in_flow && collapse_top {
                        0.
                    } else {
                        pending.value()
                    };
                    let child_y = cursor + gap;
                    let (child_x, child_cb) = float_space(
                        self.floats(),
                        child_y,
                        1.,
                        content_x,
                        content_x + h.content_width,
                    );
                    let available = (child_cb - child_x).max(0.);
                    let (min_w, max_w) =
                        self.table_intrinsic_from_children(s, &table_nodes, depth + 1);
                    let table_w = available.max(min_w).min(max_w);
                    let (height, baseline) = self.table_from_children(
                        s,
                        &table_nodes,
                        child_x,
                        child_y,
                        table_w,
                        true,
                        depth + 1,
                    )?;
                    cursor = child_y + height;
                    seen_in_flow = true;
                    pending = Collapse::default();
                    first_baseline = first_baseline.or(baseline);
                    last_baseline = baseline.or(last_baseline);
                }
            }
        }
        let auto_height = px(s.height).is_none();
        let collapse_bottom = !new_bfc
            && auto_height
            && sizing.height.is_none()
            && h.border[BOTTOM] == 0.
            && h.padding[BOTTOM] == 0.;
        let own_bottom = Collapse::of(s.margin[BOTTOM].resolve(cb_width).unwrap_or(0.));
        let (mut content_height, margin_bottom) = if collapse_bottom {
            (cursor - content_top, pending.join(own_bottom))
        } else {
            (cursor + pending.value() - content_top, own_bottom)
        };
        if new_bfc {
            // A BFC root's auto height includes its floats (CSS 2 §10.6.7).
            let floats = self.bfcs.pop().unwrap_or_default();
            if let Some(bottom) = floats
                .iter()
                .map(|f| f.rect.y + f.rect.height)
                .max_by(f32::total_cmp)
            {
                content_height = content_height.max(bottom - content_top);
            }
        }
        let natural_height = content_height;
        if let Some(height) = sizing.height {
            content_height = height;
        } else if let Some(height) = px(s.height) {
            // A table cell's height is a minimum: its content can make it taller.
            content_height = if s.display == Display::TableCell {
                content_height.max(height)
            } else {
                height
            };
        }
        if let Some(max) = px(s.max_height) {
            content_height = content_height.min(max);
        }
        if let Some(min) = px(s.min_height) {
            content_height = content_height.max(min);
        }
        if let (_, Some(ratio)) = s.aspect_ratio
            && replaced.is_none()
            && sizing.height.is_none()
            && px(s.height).is_none()
        {
            // CSS Sizing 4 §5: the ratio sets the automatic height (a minimum when content is larger).
            let box_width = match s.box_sizing {
                aero_style::BoxSizing::BorderBox => h.border_box_width(),
                aero_style::BoxSizing::ContentBox => h.content_width,
            };
            let ratio_height = to_content(box_width / ratio.max(0.0001));
            content_height = content_height.max(ratio_height);
        }
        // Buttons center their content vertically when taller than it (HTML §15.5.4,
        // the anonymous button content box).
        if e.local_name() == "button"
            && e.pseudo.is_none()
            && e.element.is_html()
            && matches!(s.display, Display::Block | Display::InlineBlock)
            && content_height > natural_height + 0.01
        {
            let dy = (content_height - natural_height) / 2.;
            for item in &mut self.items[start..] {
                translate(item, 0., dy);
            }
            // Positioned descendants already hoisted into a stacking context move too.
            if let Some(chunks) = self.stacking.last_mut() {
                for chunk in chunks.iter_mut().filter(|c| c.order > my_order) {
                    for item in &mut chunk.items {
                        translate(item, 0., dy);
                    }
                }
            }
            first_baseline = first_baseline.map(|b| b + dy);
            last_baseline = last_baseline.map(|b| b + dy);
        }
        let height = content_height + frame_v;
        let border_box = Rect {
            x: border_x,
            y,
            width: h.border_box_width(),
            height,
        };
        if let Some(widget) = &widget {
            let content = Rect {
                x: content_x,
                y: content_top,
                width: h.content_width,
                height: content_height,
            };
            self.paint_widget(e, widget, content, border_box);
        }

        if positioned {
            let deferred = self.positioned.pop().unwrap_or_default();
            let deferred = self.place_deferred(deferred, start);
            let padding_box = Rect {
                x: border_box.x + h.border[LEFT],
                y: border_box.y + h.border[TOP],
                width: border_box.width - h.border[LEFT] - h.border[RIGHT],
                height: border_box.height - h.border[TOP] - h.border[BOTTOM],
            };
            for d in deferred {
                self.absolute(d, padding_box, my_order, depth + 1)?;
            }
        }
        if stacking_context {
            // Negative z-index layers paint right after this box's own background.
            let mut chunks = self.stacking.pop().unwrap_or_default();
            chunks.sort_by_key(|c| (c.z, c.order));
            let split = chunks.partition_point(|c| c.z < 0);
            let positive = chunks.split_off(split);
            let negative: Vec<DisplayItem> = chunks.into_iter().flat_map(|c| c.items).collect();
            self.items.splice(start..start, negative);
            if e.is_document_element()
                && let Some(root) = self.stacking.last_mut()
            {
                // The root stacking context also holds the boxes the
                // initial containing block contains, laid out after this
                // one: its layers are ordered together with theirs.
                root.extend(positive);
            } else {
                for chunk in positive {
                    self.items.extend(chunk.items);
                }
            }
        }

        // Paint this box's background and borders beneath its contents.
        let mut under = Vec::new();
        under.push(DisplayItem::BoxFragment {
            metrics: super::BoxMetrics {
                node: e.id,
                pseudo: e.pseudo.map(Into::into),
                border_box,
                content_size: (h.content_width, content_height),
                padding: h.padding,
                border: h.border,
                margin: [
                    s.margin[TOP].resolve(cb_width).unwrap_or(0.),
                    h.margin_right,
                    s.margin[BOTTOM].resolve(cb_width).unwrap_or(0.),
                    h.margin_left,
                ],
                inline: false,
            },
        });
        if s.opacity < 1. {
            under.push(DisplayItem::PushOpacity { opacity: s.opacity });
        }
        if s.visibility == Visibility::Visible {
            let paint_background = !self.background_propagated(e);
            let native = match self.widget(e) {
                Some(widgets::Widget::Text { .. }) => native_frame(s, false),
                Some(widgets::Widget::Button(_)) => native_frame(s, true),
                None if e.local_name() == "button" => native_frame(s, true),
                _ => None,
            };
            box_decorations(
                &mut under,
                border_box,
                native.as_ref().unwrap_or(s),
                paint_background,
                self.images,
                &mut self.image_list.borrow_mut(),
            );
        }
        if hit_testable(s) {
            under.push(DisplayItem::HitRegion {
                rect: border_box,
                node: e.id,
            });
        }
        if s.display == Display::ListItem {
            let baseline = first_baseline.unwrap_or_else(|| {
                let (ascent, _) = Face::for_style(s).metrics(s.font_size);
                content_top + ascent
            });
            under.extend(self.marker(e, s, content_x, h.content_width, baseline));
        }
        if clips {
            let padding_box = Rect {
                x: border_box.x + h.border[LEFT],
                y: border_box.y + h.border[TOP],
                width: border_box.width - h.border[LEFT] - h.border[RIGHT],
                height: border_box.height - h.border[TOP] - h.border[BOTTOM],
            };
            under.push(DisplayItem::PushClip {
                rect: padding_box,
                radii: padding_radii(s, border_box, h.border),
            });
            if self.scrolls(e, s) {
                under.push(DisplayItem::PushScroll { node: e.id });
                self.items.push(DisplayItem::PopScroll);
            }
            self.items.push(DisplayItem::PopClip);
        }
        if s.opacity < 1. {
            self.items.push(DisplayItem::PopOpacity);
        }
        self.items.splice(start..start, under);
        if s.outline_width > 0. && s.visibility == Visibility::Visible && s.outline_color.a > 0 {
            let (w, o) = (s.outline_width, s.outline_offset);
            let outer = Rect {
                x: border_box.x - o - w,
                y: border_box.y - o - w,
                width: border_box.width + 2. * (o + w),
                height: border_box.height + 2. * (o + w),
            };
            let color = rgba(s.outline_color);
            for rect in [
                Rect { height: w, ..outer },
                Rect {
                    y: outer.y + outer.height - w,
                    height: w,
                    ..outer
                },
                Rect { width: w, ..outer },
                Rect {
                    x: outer.x + outer.width - w,
                    width: w,
                    ..outer
                },
            ] {
                self.items.push(DisplayItem::Rect { rect, color });
            }
        }
        if s.opacity <= 0. {
            // Fully transparent boxes still take part in layout but paint nothing.
            self.items.truncate(start);
        }

        self.wrap_filter_and_clip(s, start, border_box);
        if has_transform(s) {
            let matrix = transform_matrix(s, border_box);
            if matrix[..4] == [1., 0., 0., 1.] {
                for item in &mut self.items[start..] {
                    translate(item, matrix[4], matrix[5]);
                }
            } else if self.items.len() > start {
                self.items
                    .insert(start, DisplayItem::PushTransform { matrix });
                self.items.push(DisplayItem::PopTransform);
            }
        }
        if s.position == Position::Relative {
            let dx = s.inset[LEFT]
                .resolve(cb_width)
                .or_else(|| s.inset[RIGHT].resolve(cb_width).map(|r| -r))
                .unwrap_or(0.);
            let dy = resolve_vertical_inset(s.inset[TOP], sizing.cb_height)
                .or_else(|| {
                    resolve_vertical_inset(s.inset[BOTTOM], sizing.cb_height).map(|b| -b)
                })
                .unwrap_or(0.);
            if dx != 0. || dy != 0. {
                for item in &mut self.items[start..] {
                    translate(item, dx, dy);
                }
                // Positioned descendants already moved into the enclosing stacking context move too.
                if !stacking_context && let Some(chunks) = self.stacking.last_mut() {
                    for chunk in chunks.iter_mut().filter(|c| c.order > my_order) {
                        for item in &mut chunk.items {
                            translate(item, dx, dy);
                        }
                    }
                }
            }
        }
        if s.container_type != aero_style::ContainerType::Normal && e.pseudo.is_none() {
            // The last layout of a box (after any measuring passes) wins. Inline-size
            // containers have no queryable height: NaN fails every height condition.
            let height = if s.container_type == aero_style::ContainerType::Size {
                content_height
            } else {
                f32::NAN
            };
            self.container_sizes.insert(e.id, (h.content_width, height));
        }
        self.finish_sticky(
            s,
            start,
            my_order,
            cb_width,
            border_box,
            Rect {
                x: content_x,
                y: content_top,
                width: h.content_width,
                height: content_height,
            },
        );
        if !stacking_context {
            self.clip_descendant_chunks(e, s, border_box, h.border, my_order);
        }
        if (positioned || z_item)
            && !e.is_document_element()
            && let Some(chunks) = self.stacking.last_mut()
        {
            let items = self.items.split_off(start);
            chunks.push(Chunk {
                z: s.z_index.unwrap_or(0),
                order: tree_order,
                cb_order,
                items,
            });
        }
        // Baselines are only used for line alignment, which ignores relative offsets.
        Ok(BlockOut {
            height,
            margin_right_edge: border_box.x + border_box.width + h.margin_right,
            margin_bottom,
            first_baseline,
            last_baseline,
        })
    }

    /// `min-content`, `max-content` and `fit-content` widths (CSS Sizing 3 §3.2) behave
    /// like a specified width, so auto margins still center the box. Out of line to keep
    /// `block`'s stack frame small.
    #[inline(never)]
    fn intrinsic_keyword_width(
        &self,
        e: BoxRef<'a>,
        s: &ComputedStyle,
        keyword: aero_style::IntrinsicSize,
        cb_width: f32,
        h: &mut HBox,
        depth: usize,
    ) {
        let (min, max) = self.content_intrinsic(e, depth);
        let ml = s.margin[LEFT].resolve(cb_width);
        let mr = s.margin[RIGHT].resolve(cb_width);
        let frame = frame_h(s, cb_width);
        let available = cb_width - ml.unwrap_or(0.) - mr.unwrap_or(0.) - frame;
        let mut w = match keyword {
            aero_style::IntrinsicSize::MinContent => min,
            aero_style::IntrinsicSize::MaxContent => max,
            aero_style::IntrinsicSize::FitContent => min.max(available).min(max),
        };
        if let Some(max_width) = s.max_width.resolve(cb_width) {
            w = w.min(max_width);
        }
        if let Some(min_width) = s.min_width.resolve(cb_width) {
            w = w.max(min_width);
        }
        let (l, r, w) = resolve_margins(self.container_rtl(e), ml, mr, cb_width - w - frame, w);
        h.margin_left = l;
        h.margin_right = r;
        h.content_width = w;
    }

    /// Positioned descendants are painted in the enclosing stacking context, outside this
    /// box's items, but its overflow clip and `clip`/`clip-path` still apply to those whose
    /// containing block is this box or inside it (relative and sticky boxes always).
    #[inline(never)]
    fn clip_descendant_chunks(
        &mut self,
        e: BoxRef<'a>,
        s: &ComputedStyle,
        border_box: Rect,
        border: [f32; 4],
        my_order: u32,
    ) {
        let rect_clip = clip_rect(s, border_box);
        let overflow_clip = (!self.overflow_propagated(e)
            && (s.overflow_x != Overflow::Visible || s.overflow_y != Overflow::Visible))
            .then(|| {
                let padding_box = Rect {
                    x: border_box.x + border[LEFT],
                    y: border_box.y + border[TOP],
                    width: border_box.width - border[LEFT] - border[RIGHT],
                    height: border_box.height - border[TOP] - border[BOTTOM],
                };
                (padding_box, padding_radii(s, border_box, border))
            });
        if rect_clip.is_none() && overflow_clip.is_none() {
            return;
        }
        let scroller = self.scrolls(e, s).then_some(e.id);
        let Some(chunks) = self.stacking.last_mut() else {
            return;
        };
        for chunk in chunks
            .iter_mut()
            .filter(|c| c.order > my_order && c.cb_order >= my_order)
        {
            if let Some(node) = scroller {
                chunk.items.insert(0, DisplayItem::PushScroll { node });
                chunk.items.push(DisplayItem::PopScroll);
            }
            if let Some((rect, radii)) = overflow_clip {
                chunk.items.insert(0, DisplayItem::PushClip { rect, radii });
                chunk.items.push(DisplayItem::PopClip);
            }
            if let Some(rect) = rect_clip {
                chunk.items.insert(
                    0,
                    DisplayItem::PushClip {
                        rect,
                        radii: [(0., 0.); 4],
                    },
                );
                chunk.items.push(DisplayItem::PopClip);
            }
        }
    }

    /// Wraps the box's items in its `filter` group and then its `clip`/`clip-path` clip.
    #[inline(never)]
    fn wrap_filter_and_clip(&mut self, s: &ComputedStyle, start: usize, border_box: Rect) {
        if !s.filter.is_empty() && self.items.len() > start {
            let filters = s.filter.iter().map(filter_op).collect();
            self.items
                .insert(start, DisplayItem::PushFilter { filters });
            self.items.push(DisplayItem::PopFilter);
        }
        if let Some(rect) = clip_rect(s, border_box)
            && self.items.len() > start
        {
            self.items.insert(
                start,
                DisplayItem::PushClip {
                    rect,
                    radii: [(0., 0.); 4],
                },
            );
            self.items.push(DisplayItem::PopClip);
        }
    }

    /// Gives pending sticky descendants this box's content box as their container, and
    /// wraps this box's items in a sticky group if it is `position: sticky`. Kept out of
    /// `block` so its stack frame stays small for deep trees.
    #[inline(never)]
    fn finish_sticky(
        &mut self,
        s: &ComputedStyle,
        start: usize,
        my_order: u32,
        cb_width: f32,
        border_box: Rect,
        content_box: Rect,
    ) {
        expand_open_sticky(&mut self.items, start);
        if let Some(chunks) = self.stacking.last_mut() {
            for chunk in chunks.iter_mut().filter(|c| c.order > my_order) {
                expand_open_sticky(&mut chunk.items, 0);
            }
        }
        let pending_chunks = self
            .stacking
            .last_mut()
            .into_iter()
            .flatten()
            .filter(|c| c.order > my_order)
            .flat_map(|c| c.items.iter_mut());
        for item in self.items[start..].iter_mut().chain(pending_chunks) {
            if let DisplayItem::PushSticky {
                container: container @ None,
                ..
            } = item
            {
                *container = Some(content_box);
            }
        }
        if s.position == Position::Fixed && self.items.len() > start {
            self.items.insert(start, DisplayItem::PushFixed);
            self.items.push(DisplayItem::PopSticky);
        }
        if s.position == Position::Sticky && self.items.len() > start {
            let (width, height) = (self.viewport.width, self.viewport.height);
            let margin = [TOP, RIGHT, BOTTOM, LEFT]
                .map(|side| s.margin[side].resolve(cb_width).unwrap_or(0.));
            self.items.insert(
                start,
                DisplayItem::PushSticky {
                    sticky: super::StickyBox {
                        rect: border_box,
                        margin,
                        top: s.inset[TOP].resolve(height),
                        bottom: s.inset[BOTTOM].resolve(height),
                        min_x: s.inset[LEFT].resolve(width),
                        max_x: s.inset[RIGHT].resolve(width).map(|right| width - right),
                    },
                    container: None,
                },
            );
            self.items.push(DisplayItem::PopSticky);
        }
    }

    /// Runs a sub-layout whose items the caller moves or discards as a unit, keeping
    /// positioned descendants inside it rather than in the enclosing stacking context.
    fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> anyhow::Result<T>) -> anyhow::Result<T> {
        self.stacking.push(Vec::new());
        let result = f(self);
        let mut chunks = self.stacking.pop().unwrap_or_default();
        chunks.sort_by_key(|c| (c.z, c.order));
        for chunk in chunks {
            self.items.extend(chunk.items);
        }
        result
    }

    /// Runs the layout of a flex or grid item, which is laid out at the origin and
    /// moved into place later: positioned descendants are returned instead of being
    /// handed to the enclosing stacking context, so the caller can move them with the
    /// item (`place_chunks`) and they still paint by z-index against the boxes around
    /// the container.
    fn scoped_chunks<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> anyhow::Result<T>,
    ) -> (anyhow::Result<T>, Vec<Chunk>) {
        self.stacking.push(Vec::new());
        let result = f(self);
        let chunks = self.stacking.pop().unwrap_or_default();
        (result, chunks)
    }

    /// Hands chunks from `scoped_chunks` to the enclosing stacking context, moved by (`dx`, `dy`).
    fn place_chunks(&mut self, chunks: Vec<Chunk>, dx: f32, dy: f32) {
        let Some(frame) = self.stacking.last_mut() else {
            return;
        };
        for mut chunk in chunks {
            if dx != 0. || dy != 0. {
                chunk.items.iter_mut().for_each(|i| translate(i, dx, dy));
            }
            frame.push(chunk);
        }
    }

    /// Moves `y` below floats cleared by `s.clear`.
    fn clearance(&self, s: &ComputedStyle, y: f32) -> f32 {
        let sides = match s.clear {
            Clear::None => return y,
            Clear::Left | Clear::InlineStart => (true, false),
            Clear::Right | Clear::InlineEnd => (false, true),
            Clear::Both => (true, true),
        };
        self.floats()
            .iter()
            .filter(|f| if f.left { sides.0 } else { sides.1 })
            .map(|f| f.rect.y + f.rect.height)
            .fold(y, f32::max)
    }

    /// Takes the floats `f` placed after their lines into this formatting
    /// context's floats.
    fn take_late_floats(&mut self, f: &mut InlineFormatter<'a>) {
        if let Some(floats) = self.bfcs.last_mut() {
            floats.append(&mut f.late_placed);
        }
        f.late_placed.clear();
    }

    /// Lays out float `e` at the origin, for the inline formatter to place
    /// once the line at `y` ends.
    fn late_float(
        &mut self,
        e: BoxRef<'a>,
        cb_width: f32,
        cb_height: Option<f32>,
        y: f32,
        depth: usize,
    ) -> anyhow::Result<LateFloat> {
        let s = self.style(e);
        let left = !matches!(s.float, Float::Right | Float::InlineEnd);
        let width = self.shrink_to_fit(e, cb_width);
        let margin_top = s.margin[TOP].resolve(cb_width).unwrap_or(0.);
        let margin_bottom = s.margin[BOTTOM].resolve(cb_width).unwrap_or(0.);
        let start = self.items.len();
        let out = self.scoped(|l| {
            l.block(
                e,
                cb_width,
                0.,
                0.,
                Sizing {
                    width: Some(width),
                    height: None,
                    formatting_root: true,
                    cb_height,
                    content_offset: 0.,
                },
                depth,
            )
        })?;
        Ok(LateFloat {
            items: self.items.split_off(start),
            width: out.margin_right_edge.max(0.),
            height: margin_top + out.height + margin_bottom,
            margin_top,
            left,
            min_top: self.clearance(s, y),
        })
    }

    /// Lays out and places a float within `[cb_left, cb_left + cb_width]`, no higher than `y`.
    fn place_float(
        &mut self,
        e: BoxRef<'a>,
        cb_left: f32,
        cb_width: f32,
        cb_height: Option<f32>,
        y: f32,
        depth: usize,
    ) -> anyhow::Result<FloatBox> {
        Ok(self
            .place_float_beside(e, cb_left, cb_width, cb_height, y, None, depth)?
            .expect("floats without a reserve are always placed"))
    }

    /// Places a float at or below `y`. With `reserve` (the width of inline content
    /// already on the line at `y`), the float is placed only if it fits beside that
    /// content at `y`; otherwise nothing is placed and `None` is returned.
    #[allow(clippy::too_many_arguments)]
    fn place_float_beside(
        &mut self,
        e: BoxRef<'a>,
        cb_left: f32,
        cb_width: f32,
        cb_height: Option<f32>,
        y: f32,
        reserve: Option<f32>,
        depth: usize,
    ) -> anyhow::Result<Option<FloatBox>> {
        let s = self.style(e);
        let left = !matches!(s.float, Float::Right | Float::InlineEnd);
        let width = self.shrink_to_fit(e, cb_width);
        let margin_top = s.margin[TOP].resolve(cb_width).unwrap_or(0.);
        let margin_bottom = s.margin[BOTTOM].resolve(cb_width).unwrap_or(0.);
        let start = self.items.len();
        let out = self.scoped(|l| {
            l.block(
                e,
                cb_width,
                0.,
                0.,
                Sizing {
                    width: Some(width),
                    height: None,
                    formatting_root: true,
                    cb_height,
                    content_offset: 0.,
                },
                depth,
            )
        })?;
        let outer_width = out.margin_right_edge.max(0.);
        let outer_height = margin_top + out.height + margin_bottom;
        // Float rules: not above earlier floats, below cleared floats, and where it fits.
        let mut top = self.clearance(s, y);
        if let Some(last) = self.floats().last() {
            top = top.max(last.rect.y);
        }
        let cb_right = cb_left + cb_width;
        if let Some(reserve) = reserve {
            let (l, r) = float_space(self.floats(), top, outer_height, cb_left, cb_right);
            if top > y + 0.01 || r - l < outer_width + reserve - FIT_TOLERANCE {
                self.items.truncate(start);
                return Ok(None);
            }
        }
        let (x, top) = position_float(
            self.floats(),
            top,
            outer_width,
            outer_height,
            cb_left,
            cb_right,
            left,
        );
        for item in &mut self.items[start..] {
            translate(item, x, top + margin_top);
        }
        let float = FloatBox {
            rect: Rect {
                x,
                y: top,
                width: outer_width,
                height: outer_height,
            },
            left,
        };
        if let Some(floats) = self.bfcs.last_mut() {
            floats.push(float);
        }
        Ok(Some(float))
    }

    fn defer_absolute(&mut self, e: BoxRef<'a>, static_x: f32, static_y: f32) {
        let fixed = self.style(e).position == Position::Fixed;
        let frame = if fixed {
            self.positioned.first_mut()
        } else {
            self.positioned.last_mut()
        };
        if let Some(frame) = frame {
            let anchor = self.next_anchor;
            self.next_anchor += 1;
            // Its place in paint order: after its ancestors and what
            // precedes it in the tree.
            self.order += 1;
            frame.push(Deferred {
                element: e,
                anchor,
                static_x,
                static_y,
                order: self.order,
            });
            self.items.push(DisplayItem::Anchor {
                id: anchor,
                x: static_x,
                y: static_y,
            });
        }
    }

    /// Updates deferred boxes to their anchors' current positions (in `items[from..]`
    /// or a pending stacking chunk), dropping boxes whose anchors were discarded.
    fn place_deferred(&self, deferred: Vec<Deferred<'a>>, from: usize) -> Vec<Deferred<'a>> {
        if deferred.is_empty() {
            return deferred;
        }
        // Anchors are usually among this box's own items, so look for just the wanted
        // ids and stop once all are found: building a map of every anchor on the page
        // for each positioned box made this quadratic.
        let mut found: Vec<Option<(f32, f32)>> = vec![None; deferred.len()];
        let mut missing = deferred.len();
        let chunks = self.stacking.iter().flatten().flat_map(|c| &c.items);
        let mut visit = |id: u32, x: f32, y: f32| {
            for (d, slot) in deferred.iter().zip(&mut found) {
                if d.anchor == id && slot.is_none() {
                    *slot = Some((x, y));
                    missing -= 1;
                }
            }
            missing == 0
        };
        for item in self.items[from.min(self.items.len())..]
            .iter()
            .chain(chunks)
        {
            if visit_anchors(std::slice::from_ref(item), 0., 0., 0, &mut visit) {
                break;
            }
        }
        deferred
            .into_iter()
            .zip(found)
            .filter_map(|(d, position)| {
                let (static_x, static_y) = position?;
                Some(Deferred {
                    static_x,
                    static_y,
                    ..d
                })
            })
            .collect()
    }

    /// CSS 2 §10.3.7 / §10.6.4 for an absolutely positioned box in containing block `cb`.
    fn absolute(
        &mut self,
        d: Deferred<'a>,
        cb: Rect,
        cb_order: u32,
        depth: usize,
    ) -> anyhow::Result<()> {
        let e = d.element;
        let s = self.style(e);
        let cb = if s.position == Position::Fixed {
            self.viewport
        } else {
            cb
        };
        let inset = |side: usize, basis: f32| s.inset[side].resolve(basis);
        let (l, r) = (inset(LEFT, cb.width), inset(RIGHT, cb.width));
        let (t, b) = (inset(TOP, cb.height), inset(BOTTOM, cb.height));
        let ml = s.margin[LEFT].resolve(cb.width).unwrap_or(0.);
        let mr = s.margin[RIGHT].resolve(cb.width).unwrap_or(0.);
        let mt = s.margin[TOP].resolve(cb.width).unwrap_or(0.);
        let mb = s.margin[BOTTOM].resolve(cb.width).unwrap_or(0.);
        let frame = frame_h(s, cb.width);
        // `min-content`, `max-content` and `fit-content` widths act as a
        // definite width (so auto margins center the box), measured in the
        // space the insets leave.
        let keyword_width = match s.width {
            ComputedSize::Intrinsic(keyword) => {
                let available =
                    (cb.width - l.unwrap_or(0.) - r.unwrap_or(0.) - ml - mr - frame).max(0.);
                Some(self.keyword_width(e, keyword, available, depth))
            }
            _ => None,
        };
        let width = match (s.width.resolve(cb.width), l, r) {
            _ if let Some(w) = keyword_width => w,
            (None, Some(l), Some(r)) => (cb.width - l - r - ml - mr - frame).max(0.),
            (None, _, _) => self.shrink_to_fit(e, cb.width - l.unwrap_or(0.) - r.unwrap_or(0.)),
            (Some(_), _, _) => horizontal_box(s, cb.width, None, false).content_width,
        };
        let frame_v = s.border_width[TOP]
            + s.border_width[BOTTOM]
            + lp(s.padding[TOP], cb.width)
            + lp(s.padding[BOTTOM], cb.width);
        // Intrinsic heights are the content's, like `auto` without both insets.
        let intrinsic_height = matches!(s.height, ComputedSize::Intrinsic(_));
        let height = match (s.height.resolve(cb.height), t, b) {
            (None, Some(t), Some(b)) if !intrinsic_height => {
                Some((cb.height - t - b - mt - mb - frame_v).max(0.))
            }
            _ => None,
        };
        let border_width = width + frame;
        // Both insets and the width fixed: `auto` margins take the space left
        // (CSS 2.1 §10.3.7), equally when both are auto (centering), with
        // the left one 0 when it would be negative.
        let auto_x = |free: f32, before: bool, after: bool| match (before, after) {
            (true, true) => (free / 2.).max(0.),
            (true, false) => free,
            _ => 0.,
        };
        let margin_auto = |side: usize| s.margin[side].resolve(cb.width).is_none();
        let fixed_width = s.width.resolve(cb.width).is_some() || keyword_width.is_some();
        let shift_x = match (fixed_width, l, r) {
            (true, Some(l), Some(r)) => auto_x(
                cb.width - l - r - ml - mr - border_width,
                margin_auto(LEFT),
                margin_auto(RIGHT),
            ),
            _ => 0.,
        };
        let x = match (l, r) {
            (Some(l), _) => cb.x + l + shift_x,
            (None, Some(r)) => cb.x + cb.width - r - mr - border_width - ml,
            (None, None) => d.static_x,
        };
        let sizing = Sizing {
            width: Some(width),
            height,
            formatting_root: true,
            cb_height: Some(cb.height),
            content_offset: 0.,
        };
        // The same vertically with a definite height (§10.6.4).
        let shift_y = match (s.height.resolve(cb.height), t, b) {
            (Some(h), Some(t), Some(b)) => {
                let border_height = match s.box_sizing {
                    aero_style::BoxSizing::BorderBox => h.max(frame_v),
                    aero_style::BoxSizing::ContentBox => h + frame_v,
                };
                auto_x(
                    cb.height - t - b - mt - mb - border_height,
                    margin_auto(TOP),
                    margin_auto(BOTTOM),
                )
            }
            (None, Some(t), Some(b)) if intrinsic_height => {
                // Measured first: auto margins center the content's height.
                let start = self.items.len();
                self.abs_cb_order = Some(cb_order);
                self.abs_tree_order = Some(d.order);
                let measured = self.scoped(|l| l.block(e, cb.width, x, 0., sizing, depth));
                self.items.truncate(start);
                auto_x(
                    cb.height - t - b - mt - mb - measured?.height,
                    margin_auto(TOP),
                    margin_auto(BOTTOM),
                )
            }
            _ => 0.,
        };
        let y = match (t, b) {
            (Some(t), _) => cb.y + t + mt + shift_y,
            // Bottom-anchored: measure the height first, then lay out in place.
            (None, Some(b)) => {
                let start = self.items.len();
                self.abs_cb_order = Some(cb_order);
                self.abs_tree_order = Some(d.order);
                let measured = self.scoped(|l| l.block(e, cb.width, x, 0., sizing, depth));
                self.items.truncate(start);
                cb.y + cb.height - b - mb - measured?.height
            }
            (None, None) => d.static_y + mt,
        };
        self.abs_cb_order = Some(cb_order);
        self.abs_tree_order = Some(d.order);
        self.block(e, cb.width, x, y, sizing, depth)?;
        Ok(())
    }

    /// Lays out inline-block-like boxes and sized replaced elements as atomic inlines.
    fn atomic_inline(
        &mut self,
        e: BoxRef<'a>,
        cb_width: f32,
        depth: usize,
    ) -> anyhow::Result<Option<Atomic>> {
        let s = self.style(e);
        let replaced = matches!(
            e.local_name(),
            "svg"
                | "img"
                | "video"
                | "canvas"
                | "iframe"
                | "embed"
                | "object"
                | "input"
                | "select"
                | "textarea"
                | "button"
        );
        let inline_block = matches!(
            s.display,
            Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable
        );
        let sized_replaced = replaced
            && e.local_name() != "button"
            && (s.width.resolve(cb_width).is_some()
                || s.height.resolve(0.).is_some()
                || self.images.get(e.id).is_some()
                || self.images.svg_size(e.id).is_some()
                || matches!(e.local_name(), "canvas" | "video"));
        if !(inline_block || sized_replaced) {
            return Ok(None);
        }
        let width = self.shrink_to_fit(e, cb_width);
        let mt = s.margin[TOP].resolve(cb_width).unwrap_or(0.);
        let mb = s.margin[BOTTOM].resolve(cb_width).unwrap_or(0.);
        let start = self.items.len();
        self.bfcs.push(Vec::new());
        let cb_height = self.inline_cb_height;
        let out = self.scoped(|l| {
            l.block(
                e,
                cb_width,
                0.,
                mt,
                Sizing {
                    width: Some(width),
                    height: None,
                    formatting_root: true,
                    cb_height,
                    content_offset: 0.,
                },
                depth + 1,
            )
        });
        self.bfcs.pop();
        let out = out?;
        let items: Vec<DisplayItem> = self.items.drain(start..).collect();
        let height = mt + out.height + mb;
        // Inline flex, grid and table boxes use their first baseline (CSS Align 3 §9.1).
        // Inline blocks use the last line box's baseline, or the bottom margin edge when
        // they have none or clip their overflow (CSS 2 §10.8.1). Form controls
        // keep their text baseline whatever their overflow (as in Chrome; the
        // UA sheet clips text fields).
        let clips = (s.overflow_x != Overflow::Visible || s.overflow_y != Overflow::Visible)
            && self.widget(e).is_none();
        let baseline = if matches!(
            s.display,
            Display::InlineFlex | Display::InlineGrid | Display::InlineTable
        ) {
            out.first_baseline.unwrap_or(height)
        } else {
            match out.last_baseline {
                Some(b) if !clips => b,
                _ => height,
            }
        };
        Ok(Some(Atomic {
            items,
            width: out.margin_right_edge.max(0.),
            height,
            baseline,
        }))
    }

    /// HTML §15.3.2: the body's background moves to the canvas when the root has none.
    fn background_propagated(&self, e: BoxRef<'a>) -> bool {
        if e.is_document_element() {
            return true;
        }
        e.local_name() == "body"
            && e.parent_element().is_some_and(|p| {
                p.is_document_element() && self.style(BoxRef::new(p)).background_color.a == 0
            })
    }

    /// CSS Overflow 3 §3.2: the root's overflow belongs to the viewport, and
    /// when the root has `overflow: visible` on both axes, the HTML `<body>`
    /// element's overflow propagates to the viewport instead of making `<body>`
    /// a clipping scroll container.
    fn overflow_propagated(&self, e: BoxRef<'a>) -> bool {
        if e.is_document_element() {
            return true;
        }
        e.pseudo.is_none()
            && e.local_name() == "body"
            && e.element.is_html()
            && e.parent_element().is_some_and(|p| {
                if !p.is_document_element() {
                    return false;
                }
                let root = self.style(BoxRef::new(p));
                root.overflow_x == Overflow::Visible && root.overflow_y == Overflow::Visible
            })
    }

    /// Whether `e` is a scroll container whose content moves with its scroll
    /// position: `overflow` is `hidden`, `scroll` or `auto` (`clip` does not
    /// scroll). Overflow propagated to the viewport does not make an element
    /// a scroll container.
    fn scrolls(&self, e: BoxRef<'a>, s: &ComputedStyle) -> bool {
        let scrollable = |o| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
        !self.overflow_propagated(e)
            && e.pseudo.is_none()
            && (scrollable(s.overflow_x) || scrollable(s.overflow_y))
    }

    fn marker(
        &self,
        e: BoxRef<'a>,
        s: &ComputedStyle,
        content_x: f32,
        content_width: f32,
        baseline: f32,
    ) -> Option<DisplayItem> {
        if s.visibility != Visibility::Visible
            || s.list_style_position == aero_style::ListStylePosition::Inside
        {
            return None;
        }
        let face = Face::for_style(s);
        let gap = text_width(" ", face, s.font_size).max(s.font_size * 0.3);
        // `list-style-image` replaces the marker glyph, sitting on the baseline.
        if let Some(aero_style::ComputedImage::Url(url)) = &s.list_style_image
            && let Some(image) = self.images.css(url)
        {
            let (w, h) = (image.width() as f32, image.height() as f32);
            let x = if s.direction == aero_style::Direction::Rtl {
                content_x + content_width + gap
            } else {
                content_x - w - gap
            };
            let image_idx = self.image_list.borrow_mut().push(image.clone());
            return Some(DisplayItem::Image {
                rect: Rect {
                    x,
                    y: baseline - h,
                    width: w,
                    height: h,
                },
                image: image_idx,
            });
        }
        let text = self.marker_text(e, s)?;
        let width = text_width(&text, face, s.font_size);
        // Outside markers sit before the start edge: the right one in right-to-left text.
        let x = if s.direction == aero_style::Direction::Rtl {
            content_x + content_width + gap
        } else {
            content_x - width - gap
        };
        Some(DisplayItem::Text {
            node: e.id,
            x,
            baseline,
            text: text.into(),
            size: s.font_size,
            face,
            color: rgba(s.color),
            href: None,
            letter_spacing: 0.,
        })
    }

    /// The marker string of a list item (`•`, `3.`, …), or `None` for `list-style-type: none`.
    fn marker_text(&self, e: BoxRef<'a>, s: &ComputedStyle) -> Option<String> {
        Some(match s.list_style_type {
            ListStyleType::None => return None,
            ListStyleType::Disc => "•".to_owned(),
            ListStyleType::Circle => "◦".to_owned(),
            ListStyleType::Square => "▪".to_owned(),
            ListStyleType::DisclosureOpen => "▾".to_owned(),
            ListStyleType::DisclosureClosed => "▸".to_owned(),
            kind => format!("{}.", ordinal_text(kind, self.ordinal(e))),
        })
    }

    /// The list item's number: `value`, else the previous item's number + 1, from `ol[start]`.
    fn ordinal(&self, e: BoxRef<'a>) -> i64 {
        let mut count = 0;
        let mut sibling = Some(e);
        while let Some(s) = sibling {
            if self.style(s).display == Display::ListItem {
                if let Some(v) = s.attr("value").and_then(|v| v.trim().parse::<i64>().ok()) {
                    return v + count;
                }
                count += 1;
            }
            sibling = s.prev_sibling_element();
        }
        let start = e
            .parent_element()
            .filter(|p| p.local_name() == "ol")
            .and_then(|p| p.attr("start").and_then(|v| v.trim().parse::<i64>().ok()))
            .unwrap_or(1);
        start + count - 1
    }

    // ---------------------------------------------------------------- inline layout

    fn inline(
        &mut self,
        container: &'a ComputedStyle,
        nodes: &[Flow<'a>],
        left: f32,
        width: f32,
        top: f32,
        depth: usize,
    ) -> anyhow::Result<InlineOut> {
        let mut f = InlineFormatter {
            items: Vec::new(),
            line: Vec::new(),
            container,
            floats: self.floats().to_vec(),
            base_left: left,
            base_right: left + width,
            left,
            right: left + width,
            x: left,
            y: top,
            pending_space: None,
            first_line: true,
            first_baseline: None,
            last_baseline: None,
            backgrounds: Vec::new(),
            geometry: InlineGeometry::default(),
            images: self.images,
            image_list: self.image_list.clone(),
            raise: 0.,
            soft_wrap: false,
            glued: false,
            quirks: self.doc.quirks != html5ever::interface::QuirksMode::NoQuirks,
            inline_depth: 0,
            relative: (0., 0.),
            caps_scale: 1.,
            clamp: container.line_clamp,
            lines: 0,
            discarding: false,
            ending: false,
            late: Vec::new(),
            late_placed: Vec::new(),
        };
        f.start_line();
        let link = self.link.clone();
        for &n in nodes {
            self.inline_node(&mut f, n, link.as_deref(), depth + 1)?;
        }
        f.ending = true;
        f.flush();
        self.take_late_floats(&mut f);
        let fragments = f.geometry.finish();
        f.items.extend(
            fragments
                .into_iter()
                .map(|metrics| DisplayItem::BoxFragment { metrics }),
        );
        let height = f.y - top;
        self.items.append(&mut f.items);
        Ok(InlineOut {
            height,
            first_baseline: f.first_baseline,
            last_baseline: f.last_baseline,
        })
    }

    fn inline_node(
        &mut self,
        f: &mut InlineFormatter<'a>,
        flow: Flow<'a>,
        href: Option<&str>,
        depth: usize,
    ) -> anyhow::Result<()> {
        stacker::maybe_grow(STACK_RED_ZONE, STACK_GROWTH, || {
            self.inline_node_impl(f, flow, href, depth)
        })
    }

    fn inline_node_impl(
        &mut self,
        f: &mut InlineFormatter<'a>,
        flow: Flow<'a>,
        href: Option<&str>,
        depth: usize,
    ) -> anyhow::Result<()> {
        if depth > MAX_DEPTH {
            return Ok(());
        }
        match flow {
            Flow::Text(id) => {
                if let (NodeKind::Text(text), Some(style)) =
                    (&self.doc.node(id).kind, self.text_style(id))
                {
                    f.text(id, text, style, href);
                }
            }
            Flow::Generated(b) => {
                let text = self.generated_text(b);
                f.text(b.id, &text, self.style(b), href);
            }
            Flow::Marker(b) => {
                let s = self.style(b);
                if let Some(text) = self.marker_text(b, s) {
                    f.text(b.id, &format!("{text} "), s, href);
                }
            }
            Flow::Box(e) => {
                let id = e.id;
                let s = self.style(e);
                if s.display == Display::None {
                    return Ok(());
                }
                if is_absolute(s) {
                    self.defer_absolute(e, f.x, f.y);
                    return Ok(());
                }
                if s.float != Float::None {
                    // A float that fits beside the line's content starts at the line's top
                    // and narrows it (CSS 2 §9.5.1); otherwise it goes below the line.
                    self.take_late_floats(f);
                    if !f.line.is_empty() {
                        let used = f.x - f.left;
                        let width = f.base_right - f.base_left;
                        // Floats keep their order: none goes beside the line
                        // once an earlier one waits for the line's end.
                        if f.late.is_empty()
                            && let Some(float) = self.place_float_beside(
                                e,
                                f.base_left,
                                width,
                                self.inline_cb_height,
                                f.y,
                                Some(used),
                                depth + 1,
                            )?
                        {
                            f.floats.push(float);
                            f.float_placed();
                            return Ok(());
                        }
                        // Otherwise it goes below the line, which goes on.
                        let late =
                            self.late_float(e, width, self.inline_cb_height, f.y, depth + 1)?;
                        f.late.push(late);
                        return Ok(());
                    }
                    let float = self.place_float(
                        e,
                        f.base_left,
                        f.base_right - f.base_left,
                        self.inline_cb_height,
                        f.y,
                        depth + 1,
                    )?;
                    f.floats.push(float);
                    f.start_line();
                    return Ok(());
                }
                if e.local_name() == "br" {
                    f.geometry.break_box(
                        id,
                        s,
                        f.base_right - f.base_left,
                        f.raise,
                        f.relative,
                        f.x,
                    );
                    f.force_break(s);
                    return Ok(());
                }
                // Block-level replaced elements and widgets are blocks here, not atoms.
                if !is_block_level(s.display)
                    && let Some(atom) = self.atomic_inline(e, f.base_right - f.base_left, depth)?
                {
                    f.atomic(id, s, atom);
                    return Ok(());
                }
                let link = if e.local_name() == "a" {
                    e.attr("href").or(href)
                } else {
                    href
                };
                if is_block_level(s.display) {
                    // Block-in-inline (CSS 2 §9.2.1.1): the block ends the current line
                    // and is laid out as a block box; inline content resumes below it.
                    if !f.line.is_empty() || f.geometry.has_empty() {
                        f.flush();
                    }
                    self.items.append(&mut f.items);
                    let cb_width = f.base_right - f.base_left;
                    let top = self.effective_top_margin(e, cb_width, depth + 1).value();
                    let y = self.clearance(s, f.y + top);
                    let saved = std::mem::replace(&mut self.link, link.map(str::to_owned));
                    let out = self.block(e, cb_width, f.base_left, y, Sizing::default(), depth + 1);
                    self.link = saved;
                    let out = out?;
                    f.first_baseline = f.first_baseline.or(out.first_baseline);
                    f.last_baseline = out.last_baseline.or(f.last_baseline);
                    f.y = y + out.height + out.margin_bottom.value();
                    f.first_line = false;
                    f.start_line();
                    return Ok(());
                }
                let basis = f.base_right - f.base_left;
                // Inline start edge: margin + border + padding.
                let lead = s.border_width[LEFT] + lp(s.padding[LEFT], basis);
                let start_edge = s.margin[LEFT].resolve(basis).unwrap_or(0.) + lead;
                f.geometry.edges(start_edge);
                f.x += start_edge;
                let has_background = s.visibility == Visibility::Visible
                    && (s.background_color.a > 0
                        || !s.background_image.is_empty()
                        || !s.box_shadow.is_empty()
                        || (0..4).any(|i| {
                            s.border_width[i] > 0.
                                && !matches!(
                                    s.border_style[i],
                                    BorderStyle::None | BorderStyle::Hidden
                                )
                        }));
                if has_background {
                    let background = InlineBackground {
                        style: s,
                        owner: (id, e.pseudo),
                        pad_top: lp(s.padding[TOP], basis) + s.border_width[TOP],
                        pad_bottom: lp(s.padding[BOTTOM], basis) + s.border_width[BOTTOM],
                        lead: 0.,
                        trail: 0.,
                        starts: true,
                        ends: false,
                    };
                    f.backgrounds.push((background, lead));
                }
                let saved_raise = f.raise;
                f.raise += text_raise(s, self.inline_parent_style(e, f.container));
                let geometry_box = f
                    .geometry
                    .begin(id, e.pseudo, s, basis, f.raise, f.relative, f.x);
                let mut children = Vec::new();
                self.flat_children(e, &mut children, depth);
                if children.is_empty()
                    && e.local_name() == "img"
                    && let Some(alt) = e.attr("alt").filter(|a| !a.trim().is_empty())
                {
                    f.text(id, alt, s, link);
                }
                // Relative positioning moves the box's fragments when painted.
                let saved_relative = f.relative;
                if s.position == Position::Relative {
                    let dx = s.inset[LEFT]
                        .resolve(basis)
                        .or_else(|| s.inset[RIGHT].resolve(basis).map(|r| -r))
                        .unwrap_or(0.);
                    let dy = resolve_vertical_inset(s.inset[TOP], self.inline_cb_height)
                        .or_else(|| {
                            resolve_vertical_inset(s.inset[BOTTOM], self.inline_cb_height)
                                .map(|b| -b)
                        })
                        .unwrap_or(0.);
                    f.relative = (f.relative.0 + dx, f.relative.1 + dy);
                }
                InlineGeometry::position(&geometry_box, f.relative);
                f.inline_depth += 1;
                for child in children {
                    self.inline_node(f, child, link, depth + 1)?;
                }
                f.inline_depth -= 1;
                let trail = s.border_width[RIGHT] + lp(s.padding[RIGHT], basis);
                f.geometry
                    .end(geometry_box, f.x, trail, f.pending_space.is_some());
                f.relative = saved_relative;
                f.raise = saved_raise;
                if has_background {
                    f.backgrounds.pop();
                    if let Some(last) = f.line.last_mut()
                        && let Some(bg) = last
                            .background
                            .as_mut()
                            .filter(|bg| bg.owner == (id, e.pseudo))
                    {
                        bg.trail = trail;
                        bg.ends = true;
                    }
                }
                let end_edge = s.margin[RIGHT].resolve(basis).unwrap_or(0.) + trail;
                f.geometry.edges(end_edge);
                f.x += end_edge;
                if let Some(last) = f.line.last_mut() {
                    last.after += end_edge;
                }
            }
        }
        Ok(())
    }
}

/// Accumulates min/max-content contributions of inline content.
#[derive(Default)]
struct InlineIntrinsic {
    min: f32,
    max: f32,
    /// Width of the current unbreakable run.
    word: f32,
    /// Width of the current line without soft wraps.
    line: f32,
    /// A collapsed space waiting for following content on the line (width, and
    /// whether it is a soft wrap opportunity). Leading and trailing spaces are dropped.
    pending_space: Option<(f32, bool)>,
}

impl InlineIntrinsic {
    /// Collapsible white space: at most one space between content on a line.
    fn space(&mut self, width: f32, breakable: bool) {
        if self.line > 0. && self.pending_space.is_none() {
            self.pending_space = Some((width, breakable));
        }
    }
    /// Emits the pending space before content.
    fn flush_space(&mut self) {
        if let Some((width, breakable)) = self.pending_space.take() {
            self.line += width;
            if breakable {
                self.word_break();
            } else {
                self.word += width;
            }
        }
    }
    fn word_break(&mut self) {
        self.min = self.min.max(self.word);
        self.word = 0.;
    }
    fn hard_break(&mut self) {
        self.pending_space = None;
        self.word_break();
        self.max = self.max.max(self.line);
        self.line = 0.;
    }
    fn finish(mut self) -> (f32, f32) {
        self.hard_break();
        (self.min, self.max)
    }
}

/// A child of a block container after classification.
enum Child<'a> {
    Block(BoxRef<'a>),
    /// A run of inline-level nodes wrapped in an anonymous block.
    Inline(Vec<Flow<'a>>),
    /// A run of table-internal boxes wrapped in an anonymous table (CSS 2 §17.2.1).
    AnonymousTable(Vec<Flow<'a>>),
}

#[derive(Clone, Copy)]
struct BlockOut {
    height: f32,
    /// Right edge of the margin box, for sizing floats.
    margin_right_edge: f32,
    margin_bottom: Collapse,
    first_baseline: Option<f32>,
    last_baseline: Option<f32>,
}

struct InlineOut {
    height: f32,
    first_baseline: Option<f32>,
    last_baseline: Option<f32>,
}

/// Unicode bidi rule L2 at fragment granularity: each fragment gets an embedding
/// level from its strong direction (numbers count as right-to-left context in RTL
/// runs, neutrals take their surroundings' direction, else the paragraph's), then
/// runs at or above each level, from the highest down to 1, are mirrored in place.
/// Glyph order inside a fragment comes from shaping.
fn reorder_bidi<'s>(line: &mut Vec<LineItem<'s>>, rtl: bool) {
    // Every R and AL character is at or above U+0590, whose UTF-8 lead byte is
    // 0xD6, so text with no such byte (all of Latin, Greek, Cyrillic) is skipped
    // without a table lookup per character.
    let has_rtl = |t: &str| {
        t.bytes().any(|b| b >= 0xD6)
            && t.chars().any(|c| {
                matches!(
                    unicode_bidi::bidi_class(c),
                    unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL
                )
            })
    };
    if !rtl && !line.iter().any(|i| has_rtl(&i.text)) {
        return;
    }
    split_neutral_edges(line);
    #[derive(Clone, Copy, PartialEq)]
    enum Class {
        Ltr,
        Rtl,
        Number,
        Neutral,
    }
    let class = |item: &LineItem<'_>| {
        if item.atomic.is_some() {
            return Class::Neutral;
        }
        let mut number = false;
        for c in item.text.chars() {
            match unicode_bidi::bidi_class(c) {
                unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL => return Class::Rtl,
                unicode_bidi::BidiClass::L => return Class::Ltr,
                unicode_bidi::BidiClass::EN | unicode_bidi::BidiClass::AN => number = true,
                _ => {}
            }
        }
        if number {
            Class::Number
        } else {
            Class::Neutral
        }
    };
    let classes: Vec<Class> = line.iter().map(class).collect();
    if !rtl && !classes.contains(&Class::Rtl) {
        return;
    }
    let base: u8 = if rtl { 1 } else { 0 };
    // Strong direction for neutral resolution: numbers act as right-to-left (N1).
    let strong = |c: Class| match c {
        Class::Ltr => Some(false),
        Class::Rtl | Class::Number => Some(true),
        Class::Neutral => None,
    };
    let mut levels = vec![base; line.len()];
    let mut previous_strong: Option<bool> = None;
    for (i, &c) in classes.iter().enumerate() {
        levels[i] = match c {
            Class::Rtl => 1,
            Class::Ltr => base + (base & 1),
            // European/Arabic numbers in a right-to-left context sit at level 2.
            Class::Number if rtl || previous_strong == Some(true) => 2,
            Class::Number => 0,
            Class::Neutral => {
                let next = classes[i + 1..].iter().find_map(|&c| strong(c));
                match (previous_strong, next) {
                    (Some(true), Some(true)) => 1,
                    (Some(false), Some(false)) => base + (base & 1),
                    _ => base,
                }
            }
        };
        if let Class::Rtl | Class::Ltr = c {
            previous_strong = strong(c);
        }
    }
    // Rule L4: neutral and number fragments shown right-to-left use mirrored glyphs
    // (shaping already mirrors inside fragments it detects as right-to-left).
    for (item, (&level, &c)) in line.iter_mut().zip(levels.iter().zip(&classes)) {
        if level % 2 == 1 && c != Class::Rtl && item.atomic.is_none() {
            // A neutral run shown right-to-left also reverses its characters.
            item.text = if c == Class::Neutral {
                item.text
                    .chars()
                    .rev()
                    .map(mirrored)
                    .collect::<String>()
                    .into()
            } else {
                item.text.chars().map(mirrored).collect::<String>().into()
            };
        }
    }
    let max = levels.iter().copied().max().unwrap_or(base);
    for level in (1..=max).rev() {
        let mut i = 0;
        while i < line.len() {
            if levels[i] < level {
                i += 1;
                continue;
            }
            let start = i;
            while i < line.len() && levels[i] >= level {
                i += 1;
            }
            let left = line[start].x;
            let right = line[i - 1].x + line[i - 1].width;
            for item in &mut line[start..i] {
                item.x = left + right - (item.x + item.width);
            }
            // Keep paint order left-to-right for decorations that join neighbours.
            line[start..i].reverse();
            levels[start..i].reverse();
        }
    }
}

/// Bidi_Mirroring_Glyph for the common paired punctuation.
fn mirrored(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        '⁅' => '⁆',
        '⁆' => '⁅',
        '⁽' => '⁾',
        '⁾' => '⁽',
        '₍' => '₎',
        '₎' => '₍',
        '≤' => '≥',
        '≥' => '≤',
        other => other,
    }
}

/// Splits leading and trailing neutral characters (brackets, quotes, punctuation)
/// off text fragments with a strong direction, so they can resolve to the
/// surrounding direction: in `(Microsoft` inside Arabic text the `(` is
/// right-to-left (rule N2) while the word is left-to-right.
fn split_neutral_edges<'s>(line: &mut Vec<LineItem<'s>>) {
    let neutral = |c: char| {
        !matches!(
            unicode_bidi::bidi_class(c),
            unicode_bidi::BidiClass::L
                | unicode_bidi::BidiClass::R
                | unicode_bidi::BidiClass::AL
                | unicode_bidi::BidiClass::EN
                | unicode_bidi::BidiClass::AN
        )
    };
    let mut out: Vec<LineItem<'s>> = Vec::with_capacity(line.len());
    for item in line.drain(..) {
        if item.atomic.is_some() {
            out.push(item);
            continue;
        }
        let mut core_start = item.text.find(|c| !neutral(c)).unwrap_or(item.text.len());
        let mut core_end = item.text.rfind(|c| !neutral(c)).map_or(core_start, |i| {
            i + item.text[i..].chars().next().map_or(1, char::len_utf8)
        });
        // UAX #9 W5: European number terminators (e.g. `%`, `$`) adjacent to EN
        // stay attached to the number rather than splitting off as neutrals.
        if core_start < core_end {
            if item.text[core_start..]
                .chars()
                .next()
                .is_some_and(|c| unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::EN)
            {
                while let Some((i, c)) = item.text[..core_start].char_indices().next_back() {
                    if unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::ET {
                        core_start = i;
                    } else {
                        break;
                    }
                }
            }
            if item.text[..core_end]
                .chars()
                .next_back()
                .is_some_and(|c| unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::EN)
            {
                while let Some(c) = item.text[core_end..].chars().next() {
                    if unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::ET {
                        core_end += c.len_utf8();
                    } else {
                        break;
                    }
                }
            }
        }
        if core_start >= core_end || (core_start == 0 && core_end == item.text.len()) {
            out.push(item);
            continue;
        }
        let parts: Vec<&str> = [
            &item.text[..core_start],
            &item.text[core_start..core_end],
            &item.text[core_end..],
        ]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect();
        let mut x = item.x;
        let count = parts.len();
        for (k, part) in parts.into_iter().enumerate() {
            let width = text_width(part, item.face, item.size)
                + item.letter_spacing * part.chars().count() as f32;
            let background = item.background.map(|bg| InlineBackground {
                lead: if k == 0 { bg.lead } else { 0. },
                trail: if k + 1 == count { bg.trail } else { 0. },
                starts: bg.starts && k == 0,
                ends: bg.ends && k + 1 == count,
                ..bg
            });
            out.push(LineItem {
                node: item.node,
                break_before: item.break_before && k == 0,
                space_before: if k == 0 { item.space_before } else { 0. },
                text: part.into(),
                x,
                width,
                face: item.face,
                size: item.size,
                color: item.color,
                href: item.href.clone(),
                line_height: item.line_height,
                decorations: item.decorations.clone(),
                shadows: item.shadows.clone(),
                visible: item.visible,
                hit: item.hit,
                direct: item.direct,
                offset: item.offset,
                after: if k + 1 == count { item.after } else { 0. },
                background,
                geometry: item.geometry.split(k, count),
                atomic: None,
                raise: item.raise,
                letter_spacing: item.letter_spacing,
            });
            x += width;
        }
    }
    *line = out;
}

/// Baseline shift (up) of an inline box's contents from its own `vertical-align`,
/// relative to its parent's baseline (CSS 2 §10.8.1; Blink's rounding). The box
/// aligned is the `line-height` box: the font's ascent and descent plus half-leading.
fn text_raise(s: &ComputedStyle, parent: &ComputedStyle) -> f32 {
    use aero_style::{ComputedVerticalAlign as V, VerticalAlignKeyword as K};
    let parent_metrics = || Face::for_style(parent).metrics(parent.font_size);
    let own = || Face::for_style(s).leaded_metrics(s.font_size, line_height(s));
    match s.vertical_align {
        V::Px(v) => v,
        V::Keyword(K::Sub) => -parent.font_size * 0.2,
        V::Keyword(K::Super) => parent.font_size * 0.33,
        // The box's midpoint on the parent's baseline plus half its x-height.
        V::Keyword(K::Middle) => {
            let (above, below) = own();
            half_x_height(parent) - (above - below) / 2.
        }
        // Top (or bottom) of the box at the parent's content-area top (bottom).
        // `top`/`bottom` align with the line box; they approximate as these.
        V::Keyword(K::TextTop | K::Top) => parent_metrics().0 - own().0,
        V::Keyword(K::TextBottom | K::Bottom) => own().1 - parent_metrics().1,
        _ => 0.,
    }
}

/// Half the x-height of `s`'s font, rounded to 1/64 px like Blink's layout units.
fn half_x_height(s: &ComputedStyle) -> f32 {
    (Face::for_style(s).x_height(s.font_size) / 2. * 64.).round() / 64.
}

/// Baseline shift of an atomic inline (inline-block, replaced element).
fn atomic_raise(s: &ComputedStyle, atom: &Atomic, container: &ComputedStyle) -> f32 {
    use aero_style::{ComputedVerticalAlign as V, VerticalAlignKeyword as K};
    let face = Face::for_style(container);
    let (ascent, descent) = face.metrics(container.font_size);
    match s.vertical_align {
        // Center on the parent's baseline plus half its x-height.
        V::Keyword(K::Middle) => half_x_height(container) + atom.height / 2. - atom.baseline,
        V::Keyword(K::TextTop | K::Top) => ascent - atom.baseline,
        V::Keyword(K::TextBottom | K::Bottom) => atom.height - atom.baseline - descent,
        _ => text_raise(s, container),
    }
}

/// The painted rectangle of replaced content under `object-fit`/`object-position`.
fn object_fit_rect(s: &ComputedStyle, content: Rect, iw: f32, ih: f32) -> Rect {
    use aero_style::ObjectFit;
    if iw <= 0. || ih <= 0. || s.object_fit == ObjectFit::Fill {
        return content;
    }
    let (kx, ky) = (content.width / iw, content.height / ih);
    let k = match s.object_fit {
        ObjectFit::Contain => kx.min(ky),
        ObjectFit::Cover => kx.max(ky),
        ObjectFit::None => 1.,
        ObjectFit::ScaleDown => kx.min(ky).min(1.),
        ObjectFit::Fill => unreachable!(),
    };
    let (w, h) = (iw * k, ih * k);
    Rect {
        x: content.x + s.object_position.0.resolve(content.width - w),
        y: content.y + s.object_position.1.resolve(content.height - h),
        width: w,
        height: h,
    }
}

fn filter_op(f: &aero_style::FilterFn<f32>) -> super::FilterOp {
    use super::FilterOp as F;
    use aero_style::FilterFn as S;
    match *f {
        S::Blur(r) => F::Blur(r),
        S::Brightness(v) => F::Brightness(v),
        S::Contrast(v) => F::Contrast(v),
        S::Grayscale(v) => F::Grayscale(v),
        S::HueRotate(v) => F::HueRotate(v),
        S::Invert(v) => F::Invert(v),
        S::Opacity(v) => F::Opacity(v),
        S::Saturate(v) => F::Saturate(v),
        S::Sepia(v) => F::Sepia(v),
        S::DropShadow(dx, dy, blur, color) => F::DropShadow {
            dx,
            dy,
            blur,
            color: match color {
                Some(aero_style::values::Color::Rgba(c)) => rgba(c),
                _ => [0, 0, 0, 255],
            },
        },
    }
}

/// The used line height; `normal` comes from the first available font's metrics.
fn line_height(s: &ComputedStyle) -> f32 {
    if s.line_height == aero_style::ComputedLineHeight::Normal {
        Face::for_style(s).normal_line_height(s.font_size)
    } else {
        s.used_line_height()
    }
}

/// Whether a box is a target for pointer hit testing (CSS UI 4 §8.1).
fn hit_testable(s: &ComputedStyle) -> bool {
    s.visibility == Visibility::Visible && s.pointer_events != aero_style::PointerEvents::None
}

fn has_transform(s: &ComputedStyle) -> bool {
    !(s.transform.is_empty() && s.translate.is_empty() && s.rotate.is_empty() && s.scale.is_empty())
}

/// The full transform of a box: individual properties, then `transform`, about `transform-origin`.
fn transform_matrix(s: &ComputedStyle, b: Rect) -> [f32; 6] {
    use aero_style::transform::{multiply, to_matrix};
    let mut m = [1., 0., 0., 1., 0., 0.];
    for list in [&s.translate, &s.rotate, &s.scale, &s.transform] {
        m = multiply(m, to_matrix(list, b.width, b.height));
    }
    let ox = b.x + s.transform_origin.0.resolve(b.width);
    let oy = b.y + s.transform_origin.1.resolve(b.height);
    multiply(
        multiply([1., 0., 0., 1., ox, oy], m),
        [1., 0., 0., 1., -ox, -oy],
    )
}

/// A `DisplayItem::Group` of `items` placed (`dx`, `dy`) away with anchor ids
/// shifted by `anchor_shift`.
fn group(items: std::sync::Arc<[DisplayItem]>, dx: f32, dy: f32, anchor_shift: u32) -> DisplayItem {
    image_group(items, dx, dy, anchor_shift, 0)
}

/// As `group`, for items whose image indices are `image_shift` lower than in
/// this layout's image list.
fn image_group(
    items: std::sync::Arc<[DisplayItem]>,
    dx: f32,
    dy: f32,
    anchor_shift: u32,
    image_shift: usize,
) -> DisplayItem {
    // A group of a single group composes with it instead of nesting: kept
    // layouts are recalled and replayed as groups on every layout, and nested
    // wrappers would deepen by a level each time.
    if let [
        DisplayItem::Group {
            items: inner,
            dx: gx,
            dy: gy,
            anchor_shift: shift,
            image_shift: images,
            open_sticky,
        },
    ] = &*items
    {
        return DisplayItem::Group {
            items: inner.clone(),
            dx: dx + gx,
            dy: dy + gy,
            anchor_shift: anchor_shift.wrapping_add(*shift),
            image_shift: image_shift + images,
            open_sticky: *open_sticky,
        };
    }
    let open_sticky = items.iter().any(|item| {
        matches!(
            item,
            DisplayItem::PushSticky {
                container: None,
                ..
            } | DisplayItem::Group {
                open_sticky: true,
                ..
            }
        )
    });
    DisplayItem::Group {
        items,
        dx,
        dy,
        anchor_shift,
        image_shift,
        open_sticky,
    }
}

/// The box fragments of a kept group (offset by `dx`, `dy`), with the
/// effects its items open and close; its paint items are not copied.
fn group_boxes(boxes: &mut super::geometry::BoxCollector, items: &[DisplayItem], dx: f32, dy: f32) {
    for item in items {
        match item {
            DisplayItem::Group {
                items,
                dx: gx,
                dy: gy,
                ..
            } => group_boxes(boxes, items, dx + gx, dy + gy),
            DisplayItem::BoxFragment { .. }
            | DisplayItem::PushTransform { .. }
            | DisplayItem::PushSticky { .. }
            | DisplayItem::PushFixed
            | DisplayItem::PopSticky
            | DisplayItem::PopTransform => {
                let mut item = item.clone();
                if dx != 0. || dy != 0. {
                    translate(&mut item, dx, dy);
                }
                boxes.keep(&item);
            }
            _ => {}
        }
    }
}

/// The paint items of a layout kept for the next one (see
/// `layout_document_memo`): its groups expanded, anchors and box fragments
/// dropped, without allocating a throwaway `BoxCollector`.
#[cfg(test)]
pub(crate) fn flatten_kept_items(items: &[DisplayItem]) -> Vec<DisplayItem> {
    let mut out = Vec::with_capacity(items.len());
    flatten_group_paint(&mut out, items, 0., 0., 0, None);
    out
}

/// Like `flatten_kept_items`, resolving text-node hit regions to their owning
/// element in the same pass.
#[cfg(feature = "script")]
pub(crate) fn flatten_kept_items_for_paint(
    doc: &Document,
    items: &[DisplayItem],
) -> Vec<DisplayItem> {
    let mut out = Vec::with_capacity(items.len());
    flatten_group_paint(&mut out, items, 0., 0., 0, Some(doc));
    out
}

fn flatten_group_paint(
    out: &mut Vec<DisplayItem>,
    items: &[DisplayItem],
    dx: f32,
    dy: f32,
    images: usize,
    doc: Option<&Document>,
) {
    for item in items {
        match item {
            DisplayItem::Group {
                items,
                dx: gx,
                dy: gy,
                image_shift,
                ..
            } => flatten_group_paint(out, items, dx + gx, dy + gy, images + image_shift, doc),
            DisplayItem::Anchor { .. } | DisplayItem::BoxFragment { .. } => {}
            item => {
                let mut item = item.clone();
                if dx != 0. || dy != 0. {
                    translate(&mut item, dx, dy);
                }
                match &mut item {
                    DisplayItem::Image { image, .. }
                    | DisplayItem::MaskedColor { image, .. }
                    | DisplayItem::BackgroundImage { image, .. }
                        if images != 0 =>
                    {
                        *image += images;
                    }
                    DisplayItem::HitRegion { node, .. } => {
                        if let Some(doc) = doc {
                            *node = super::resolve_hit_node(doc, *node);
                        }
                    }
                    _ => {}
                }
                out.push(item);
            }
        }
    }
}

/// The final items of a kept group: translated by its offset (and those of
/// the groups around it), image indices shifted, anchors dropped and box
/// fragments taken by `boxes`.
fn finish_group(
    out: &mut Vec<DisplayItem>,
    boxes: &mut super::geometry::BoxCollector,
    items: &[DisplayItem],
    dx: f32,
    dy: f32,
    images: usize,
) {
    for item in items {
        match item {
            DisplayItem::Group {
                items,
                dx: gx,
                dy: gy,
                image_shift,
                ..
            } => finish_group(out, boxes, items, dx + gx, dy + gy, images + image_shift),
            DisplayItem::Anchor { .. } => {}
            item => {
                let mut item = item.clone();
                if dx != 0. || dy != 0. {
                    translate(&mut item, dx, dy);
                }
                if let DisplayItem::Image { image, .. }
                | DisplayItem::MaskedColor { image, .. }
                | DisplayItem::BackgroundImage { image, .. } = &mut item
                {
                    *image += images;
                }
                if boxes.keep(&item) {
                    out.push(item);
                }
            }
        }
    }
}

/// Expands the groups in `items[start..]` that hold a sticky box still waiting
/// for its container, so `finish_sticky` can set it.
fn expand_open_sticky(items: &mut Vec<DisplayItem>, start: usize) {
    let open = |i: &DisplayItem| {
        matches!(
            i,
            DisplayItem::Group {
                open_sticky: true,
                ..
            }
        )
    };
    let start = start.min(items.len());
    if !items[start..].iter().any(open) {
        return;
    }
    // Open only the groups on the way to the waiting sticky boxes; the others
    // stay shared.
    let mut tail = items.split_off(start);
    while tail.iter().any(open) {
        let mut next = Vec::with_capacity(tail.len());
        for item in tail {
            match item {
                DisplayItem::Group {
                    items: inner,
                    dx,
                    dy,
                    anchor_shift,
                    image_shift,
                    open_sticky: true,
                } => next.extend(inner.iter().map(|item| {
                    let mut item = item.clone();
                    if dx != 0. || dy != 0. {
                        translate(&mut item, dx, dy);
                    }
                    match &mut item {
                        DisplayItem::Anchor { id, .. } => *id = id.wrapping_add(anchor_shift),
                        DisplayItem::Group {
                            anchor_shift: a,
                            image_shift: i,
                            ..
                        } => {
                            *a = a.wrapping_add(anchor_shift);
                            *i += image_shift;
                        }
                        DisplayItem::Image { image, .. }
                        | DisplayItem::MaskedColor { image, .. }
                        | DisplayItem::BackgroundImage { image, .. } => *image += image_shift,
                        _ => {}
                    }
                    item
                })),
                other => next.push(other),
            }
        }
        tail = next;
    }
    items.append(&mut tail);
}

/// Calls `visit(id, x, y)` for each anchor in `items` (groups included, placed
/// by `dx`, `dy` and `shift`) until it returns true; returns whether it did.
fn visit_anchors(
    items: &[DisplayItem],
    dx: f32,
    dy: f32,
    shift: u32,
    visit: &mut impl FnMut(u32, f32, f32) -> bool,
) -> bool {
    items.iter().any(|item| match *item {
        DisplayItem::Anchor { id, x, y } => visit(id.wrapping_add(shift), x + dx, y + dy),
        DisplayItem::Group {
            ref items,
            dx: gx,
            dy: gy,
            anchor_shift,
            ..
        } => visit_anchors(
            items,
            dx + gx,
            dy + gy,
            shift.wrapping_add(anchor_shift),
            visit,
        ),
        _ => false,
    })
}

fn translate(item: &mut DisplayItem, dx: f32, dy: f32) {
    let shift = |r: &mut Rect| {
        r.x += dx;
        r.y += dy;
    };
    match item {
        DisplayItem::Rect { rect, .. }
        | DisplayItem::Image { rect, .. }
        | DisplayItem::PushClip { rect, .. }
        | DisplayItem::RoundedRect { rect, .. }
        | DisplayItem::Quad { rect, .. }
        | DisplayItem::BoxShadow { rect, .. }
        | DisplayItem::LinearGradient { rect, .. } => shift(rect),
        DisplayItem::RoundedBorder { outer, inner, .. } => {
            shift(outer);
            shift(inner);
        }
        DisplayItem::BackgroundImage { rect, origin, .. }
        | DisplayItem::MaskedColor { rect, origin, .. } => {
            shift(rect);
            origin.0 += dx;
            origin.1 += dy;
        }
        DisplayItem::Text { x, baseline, .. } => {
            *x += dx;
            *baseline += dy;
        }
        DisplayItem::HitRegion { rect, .. } => shift(rect),
        DisplayItem::BoxFragment { metrics } => shift(&mut metrics.border_box),
        DisplayItem::Anchor { x, y, .. } => {
            *x += dx;
            *y += dy;
        }
        DisplayItem::PushSticky { sticky, container } => {
            // `min_x`/`max_x` are viewport bounds: they stay.
            shift(&mut sticky.rect);
            if let Some(c) = container {
                shift(c);
            }
        }
        DisplayItem::PushTransform { matrix } => {
            // Conjugate by the translation so the transform follows its content.
            let [a, b, c, d, e, f] = *matrix;
            *matrix = [
                a,
                b,
                c,
                d,
                e + dx - (a * dx + c * dy),
                f + dy - (b * dx + d * dy),
            ];
        }
        DisplayItem::Group { dx: gx, dy: gy, .. } => {
            *gx += dx;
            *gy += dy;
        }
        DisplayItem::PopClip
        | DisplayItem::PushOpacity { .. }
        | DisplayItem::PopOpacity
        | DisplayItem::PopTransform
        | DisplayItem::PushFilter { .. }
        | DisplayItem::PopFilter
        | DisplayItem::PopSticky
        | DisplayItem::PushFixed
        | DisplayItem::PushScroll { .. }
        | DisplayItem::PopScroll => {}
    }
}

/// The style that paints a text field or button whose border and
/// background are still the UA sheet's as Chrome's native look does: a 1px
/// #767676 line with 2px corners, the rest of the 2px inset/outset frame
/// showing the background. Author borders or backgrounds paint as CSS.
fn native_frame(s: &ComputedStyle, button: bool) -> Option<ComputedStyle> {
    let (style, background) = if button {
        (
            BorderStyle::Outset,
            aero_style::Rgba::new(239, 239, 239, 255),
        )
    } else {
        (
            BorderStyle::Inset,
            aero_style::Rgba::new(255, 255, 255, 255),
        )
    };
    let frame = aero_style::Rgba::new(118, 118, 118, 255);
    let default = s.border_style.iter().all(|b| *b == style)
        && s.border_width.iter().all(|w| *w == 2.)
        && s.border_color.iter().all(|c| *c == frame)
        && s.border_radius
            .iter()
            .all(|(h, v)| h.resolve(1.) == 0. && v.resolve(1.) == 0.)
        && s.background_color == background
        && s.background_image.is_empty();
    if !default {
        return None;
    }
    let mut native = s.clone();
    native.border_width = [1.; 4];
    native.border_style = [BorderStyle::Solid; 4];
    let corner = aero_style::ComputedLengthPercentage::Px(2.);
    native.border_radius = [(corner, corner); 4];
    Some(native)
}

/// Used corner radii of a border box.
fn corner_radii(s: &ComputedStyle, b: Rect) -> [(f32, f32); 4] {
    s.border_radius
        .map(|(h, v)| (h.resolve(b.width).max(0.), v.resolve(b.height).max(0.)))
}

/// Padding-box corner radii (border radii inset by the border widths, CSS Backgrounds §5.3).
fn padding_radii(s: &ComputedStyle, border_box: Rect, border: [f32; 4]) -> [(f32, f32); 4] {
    let radii = corner_radii(s, border_box);
    [
        (
            (radii[0].0 - border[LEFT]).max(0.),
            (radii[0].1 - border[TOP]).max(0.),
        ),
        (
            (radii[1].0 - border[RIGHT]).max(0.),
            (radii[1].1 - border[TOP]).max(0.),
        ),
        (
            (radii[2].0 - border[RIGHT]).max(0.),
            (radii[2].1 - border[BOTTOM]).max(0.),
        ),
        (
            (radii[3].0 - border[LEFT]).max(0.),
            (radii[3].1 - border[BOTTOM]).max(0.),
        ),
    ]
}

/// Resolves a vertical `top`/`bottom` inset on a relatively positioned box:
/// percentages resolve only against a definite containing block height (CSS 2.1 §9.3.2).
fn resolve_vertical_inset(size: ComputedSize, cb_height: Option<f32>) -> Option<f32> {
    match (size, cb_height) {
        (ComputedSize::LengthPercentage(ComputedLengthPercentage::Px(v)), _) => Some(v),
        (ComputedSize::LengthPercentage(lp), Some(cb)) => Some(lp.resolve(cb)),
        _ => None,
    }
}

/// Shadows, background color and images, and borders of a box (CSS Backgrounds §3, §7).
fn box_decorations(
    out: &mut Vec<DisplayItem>,
    b: Rect,
    s: &ComputedStyle,
    background: bool,
    images: &super::ImageCache,
    image_list: &mut ImageTable,
) {
    let radii = corner_radii(s, b);
    let rounded = radii.iter().any(|&(h, v)| h > 0. && v > 0.);
    if !s.mask_image.is_empty() {
        // Masked elements: only the background color through the first loaded mask image
        // (the common icon pattern); other masks are not supported, so nothing is painted.
        let w = s.border_width;
        let area = Rect {
            x: b.x + w[LEFT],
            y: b.y + w[TOP],
            width: (b.width - w[LEFT] - w[RIGHT]).max(0.),
            height: (b.height - w[TOP] - w[BOTTOM]).max(0.),
        };
        let mask = s.mask_image.iter().find_map(|m| match m {
            aero_style::ComputedImage::Url(url) => images.css(url),
            _ => None,
        });
        if let (true, Some(mask)) = (background && s.background_color.a > 0, mask) {
            let (iw, ih) = (mask.width() as f32, mask.height() as f32);
            let (tile, origin) = layer_tile(s.mask_size, s.mask_position, area, iw, ih);
            let image = image_list.push(mask.clone());
            out.push(DisplayItem::MaskedColor {
                rect: b,
                image,
                origin,
                tile,
                repeat: s.mask_repeat,
                color: rgba(s.background_color),
            });
        }
        return;
    }
    // Outer shadows paint beneath the background, last listed lowest.
    for shadow in s
        .box_shadow
        .iter()
        .rev()
        .filter(|sh| !sh.inset && sh.color.a > 0)
    {
        out.push(DisplayItem::BoxShadow {
            rect: b,
            radii,
            offset: (shadow.x, shadow.y),
            blur: shadow.blur,
            spread: shadow.spread,
            color: rgba(shadow.color),
            inset: false,
        });
    }
    // `background-clip: text` would need glyph masks; its text uses a fallback color
    // instead (`text_clip_fallback`) and no background box is painted.
    if background && s.background_clip != aero_style::BackgroundBox::Text {
        let w = s.border_width;
        let pad = s.padding.map(|p| lp(p, b.width));
        let boxes = |which: aero_style::BackgroundBox| -> (Rect, [f32; 4]) {
            let insets = match which {
                aero_style::BackgroundBox::PaddingBox => w,
                aero_style::BackgroundBox::ContentBox => {
                    [w[0] + pad[0], w[1] + pad[1], w[2] + pad[2], w[3] + pad[3]]
                }
                _ => [0.; 4],
            };
            let rect = Rect {
                x: b.x + insets[LEFT],
                y: b.y + insets[TOP],
                width: (b.width - insets[LEFT] - insets[RIGHT]).max(0.),
                height: (b.height - insets[TOP] - insets[BOTTOM]).max(0.),
            };
            (rect, insets)
        };
        let (clip, insets) = boxes(s.background_clip);
        let clip_radii = [
            (
                (radii[0].0 - insets[LEFT]).max(0.),
                (radii[0].1 - insets[TOP]).max(0.),
            ),
            (
                (radii[1].0 - insets[RIGHT]).max(0.),
                (radii[1].1 - insets[TOP]).max(0.),
            ),
            (
                (radii[2].0 - insets[RIGHT]).max(0.),
                (radii[2].1 - insets[BOTTOM]).max(0.),
            ),
            (
                (radii[3].0 - insets[LEFT]).max(0.),
                (radii[3].1 - insets[BOTTOM]).max(0.),
            ),
        ];
        let clip_rounded = clip_radii.iter().any(|&(h, v)| h > 0. && v > 0.);
        if s.background_color.a > 0 {
            out.push(if clip_rounded {
                DisplayItem::RoundedRect {
                    rect: clip,
                    radii: clip_radii,
                    color: rgba(s.background_color),
                }
            } else {
                DisplayItem::Rect {
                    rect: clip,
                    color: rgba(s.background_color),
                }
            });
        }
        let (origin_box, _) = boxes(s.background_origin);
        let (b, radii) = (clip, clip_radii);
        let padding_box = origin_box;
        for image in s.background_image.iter().rev() {
            match image {
                aero_style::ComputedImage::LinearGradient {
                    direction,
                    stops,
                    repeating,
                } => {
                    out.push(gradient_item(b, radii, *direction, stops, *repeating));
                }
                aero_style::ComputedImage::Url(url) => {
                    if let Some(decoded) = images.css(url) {
                        let (tile, origin) = background_tile(
                            s,
                            padding_box,
                            decoded.width() as f32,
                            decoded.height() as f32,
                        );
                        let image = image_list.push(decoded.clone());
                        out.push(DisplayItem::BackgroundImage {
                            rect: b,
                            radii,
                            image,
                            origin,
                            tile,
                            repeat: s.background_repeat,
                        });
                    }
                }
            }
        }
    }
    for shadow in s
        .box_shadow
        .iter()
        .rev()
        .filter(|sh| sh.inset && sh.color.a > 0)
    {
        let w = s.border_width;
        let padding_box = Rect {
            x: b.x + w[LEFT],
            y: b.y + w[TOP],
            width: (b.width - w[LEFT] - w[RIGHT]).max(0.),
            height: (b.height - w[TOP] - w[BOTTOM]).max(0.),
        };
        let inner_radii = [
            (
                (radii[0].0 - w[LEFT]).max(0.),
                (radii[0].1 - w[TOP]).max(0.),
            ),
            (
                (radii[1].0 - w[RIGHT]).max(0.),
                (radii[1].1 - w[TOP]).max(0.),
            ),
            (
                (radii[2].0 - w[RIGHT]).max(0.),
                (radii[2].1 - w[BOTTOM]).max(0.),
            ),
            (
                (radii[3].0 - w[LEFT]).max(0.),
                (radii[3].1 - w[BOTTOM]).max(0.),
            ),
        ];
        out.push(DisplayItem::BoxShadow {
            rect: padding_box,
            radii: inner_radii,
            offset: (shadow.x, shadow.y),
            blur: shadow.blur,
            spread: shadow.spread,
            color: rgba(shadow.color),
            inset: true,
        });
    }
    if rounded {
        let w = s.border_width;
        let visible = |i: usize| {
            w[i] > 0. && !matches!(s.border_style[i], BorderStyle::None | BorderStyle::Hidden)
        };
        if let Some(side) = (0..4).find(|&i| visible(i)) {
            let inner = Rect {
                x: b.x + w[LEFT],
                y: b.y + w[TOP],
                width: (b.width - w[LEFT] - w[RIGHT]).max(0.),
                height: (b.height - w[TOP] - w[BOTTOM]).max(0.),
            };
            let inner_radii = [
                (
                    (radii[0].0 - w[LEFT]).max(0.),
                    (radii[0].1 - w[TOP]).max(0.),
                ),
                (
                    (radii[1].0 - w[RIGHT]).max(0.),
                    (radii[1].1 - w[TOP]).max(0.),
                ),
                (
                    (radii[2].0 - w[RIGHT]).max(0.),
                    (radii[2].1 - w[BOTTOM]).max(0.),
                ),
                (
                    (radii[3].0 - w[LEFT]).max(0.),
                    (radii[3].1 - w[BOTTOM]).max(0.),
                ),
            ];
            // Rounded borders use one color (per-side colors are not split along corners yet).
            let color = s.border_color[side];
            if color.a > 0 {
                out.push(DisplayItem::RoundedBorder {
                    outer: b,
                    outer_radii: radii,
                    inner,
                    inner_radii,
                    color: rgba(color),
                });
            }
        }
    } else {
        push_borders(out, b, s);
    }
}

/// Tile size and first-tile origin of a background image in its positioning area (CSS Backgrounds §3.6, §3.9).
fn background_tile(s: &ComputedStyle, area: Rect, iw: f32, ih: f32) -> ((f32, f32), (f32, f32)) {
    layer_tile(s.background_size, s.background_position, area, iw, ih)
}

/// Tile size and origin for an image layer with the given size and position.
fn layer_tile(
    size: aero_style::ComputedBackgroundSize,
    position: (ComputedLengthPercentage, ComputedLengthPercentage),
    area: Rect,
    iw: f32,
    ih: f32,
) -> ((f32, f32), (f32, f32)) {
    let ratio = if ih > 0. { iw / ih } else { 1. };
    let (tw, th) = match size {
        aero_style::ComputedBackgroundSize::Cover | aero_style::ComputedBackgroundSize::Contain
            if iw > 0. && ih > 0. =>
        {
            let (kx, ky) = (area.width / iw, area.height / ih);
            let k = if matches!(size, aero_style::ComputedBackgroundSize::Cover) {
                kx.max(ky)
            } else {
                kx.min(ky)
            };
            (iw * k, ih * k)
        }
        aero_style::ComputedBackgroundSize::Explicit(w, h) => {
            match (
                w.map(|w| w.resolve(area.width)),
                h.map(|h| h.resolve(area.height)),
            ) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, w / ratio),
                (None, Some(h)) => (h * ratio, h),
                (None, None) => (iw, ih),
            }
        }
        _ => (iw, ih),
    };
    let x = area.x + position.0.resolve(area.width - tw);
    let y = area.y + position.1.resolve(area.height - th);
    ((tw.max(0.), th.max(0.)), (x, y))
}

/// Resolves a CSS linear gradient against its box (CSS Images §3.1).
fn gradient_item(
    b: Rect,
    radii: [(f32, f32); 4],
    direction: aero_style::GradientDirection,
    stops: &[(aero_style::Rgba, Option<ComputedLengthPercentage>)],
    repeating: bool,
) -> DisplayItem {
    let (dx, dy) = match direction {
        aero_style::GradientDirection::Angle(deg) => {
            let r = deg.to_radians();
            (r.sin(), -r.cos())
        }
        aero_style::GradientDirection::Corner(x, y) if x != 0 && y != 0 => {
            // Perpendicular to the diagonal joining the other two corners.
            let (vx, vy) = (f32::from(x) * b.height, f32::from(y) * b.width);
            let n = (vx * vx + vy * vy).sqrt().max(f32::EPSILON);
            (vx / n, vy / n)
        }
        aero_style::GradientDirection::Corner(x, y) => (f32::from(x), f32::from(y)),
    };
    let length = (b.width * dx).abs() + (b.height * dy).abs();
    let mut positions: Vec<Option<f32>> = stops
        .iter()
        .map(|(_, p)| {
            p.map(|p| {
                if length > 0. {
                    p.resolve(length) / length
                } else {
                    0.
                }
            })
        })
        .collect();
    let n = positions.len();
    if n > 0 {
        positions[0].get_or_insert(0.);
        positions[n - 1].get_or_insert(1.);
    }
    // Stops without positions are spaced evenly between their positioned neighbours.
    let mut i = 0;
    while i < n {
        if positions[i].is_none() {
            let start = i - 1;
            let end = (i..n).find(|&j| positions[j].is_some()).unwrap_or(n - 1);
            let (a, z) = (positions[start].unwrap_or(0.), positions[end].unwrap_or(1.));
            for (k, slot) in positions.iter_mut().enumerate().take(end).skip(i) {
                *slot = Some(a + (z - a) * (k - start) as f32 / (end - start) as f32);
            }
            i = end;
        }
        i += 1;
    }
    let mut last = f32::NEG_INFINITY;
    let stops = stops
        .iter()
        .zip(positions)
        .map(|((color, _), p)| {
            let p = p.unwrap_or(0.).max(last);
            last = p;
            (p, rgba(*color))
        })
        .collect();
    DisplayItem::LinearGradient {
        rect: b,
        radii,
        direction: (dx, dy),
        stops,
        repeating,
    }
}

fn push_borders(out: &mut Vec<DisplayItem>, b: Rect, s: &ComputedStyle) {
    let w = s.border_width;
    let sides = [
        Rect {
            x: b.x,
            y: b.y,
            width: b.width,
            height: w[TOP],
        },
        Rect {
            x: b.x + b.width - w[RIGHT],
            y: b.y,
            width: w[RIGHT],
            height: b.height,
        },
        Rect {
            x: b.x,
            y: b.y + b.height - w[BOTTOM],
            width: b.width,
            height: w[BOTTOM],
        },
        Rect {
            x: b.x,
            y: b.y,
            width: w[LEFT],
            height: b.height,
        },
    ];
    // Each side's painted color, or None when it paints nothing.
    let colors: [Option<[u8; 4]>; 4] = std::array::from_fn(|i| {
        if w[i] <= 0. || matches!(s.border_style[i], BorderStyle::None | BorderStyle::Hidden) {
            return None;
        }
        let mut color = s.border_color[i];
        // Approximate 3D styles with a darker/lighter shade of the border color.
        let dark = |c: aero_style::Rgba| aero_style::Rgba::new(c.r / 2, c.g / 2, c.b / 2, c.a);
        match (s.border_style[i], i) {
            (BorderStyle::Inset | BorderStyle::Groove, TOP | LEFT)
            | (BorderStyle::Outset | BorderStyle::Ridge, RIGHT | BOTTOM) => color = dark(color),
            _ => {}
        }
        (color.a > 0).then(|| rgba(color))
    });
    for (i, rect) in sides.into_iter().enumerate() {
        let Some(color) = colors[i] else {
            continue;
        };
        let patterned = matches!(
            s.border_style[i],
            BorderStyle::Dashed | BorderStyle::Dotted | BorderStyle::Double
        );
        // Where a side meets one of another color (or one that paints nothing
        // but has width), the corner is split along its diagonal (CSS
        // Backgrounds 3 §4.4); sides of one color join square, as before.
        let (before, after) = match i {
            TOP => (LEFT, RIGHT),
            RIGHT => (TOP, BOTTOM),
            BOTTOM => (LEFT, RIGHT),
            _ => (TOP, BOTTOM),
        };
        let miter = |j: usize| w[j] > 0. && colors[j] != Some(color);
        let (miter_start, miter_end) = (miter(before), miter(after));
        // Vertical sides yield shared corners to the horizontal ones.
        let horizontal = matches!(i, TOP | BOTTOM);
        let yield_start = !horizontal && !miter_start && colors[before].is_some();
        let yield_end = !horizontal && !miter_end && colors[after].is_some();
        if patterned || (!miter_start && !miter_end && !yield_start && !yield_end) {
            push_border_side(out, rect, i, w[i], s.border_style[i], color);
            continue;
        }
        // Outer and inner edges along the side, as (start, end) offsets from the
        // rect's start on its long axis.
        let length = if horizontal { rect.width } else { rect.height };
        let (outer_start, inner_start) = match (miter_start, yield_start) {
            (true, _) => (0., w[before]),
            (false, true) => (w[before], w[before]),
            _ => (0., 0.),
        };
        let (outer_end, inner_end) = match (miter_end, yield_end) {
            (true, _) => (length, length - w[after]),
            (false, true) => (length - w[after], length - w[after]),
            _ => (length, length),
        };
        if !miter_start && !miter_end {
            // Only yielding: still a rectangle.
            let r = if horizontal {
                Rect {
                    x: rect.x + outer_start,
                    width: outer_end - outer_start,
                    ..rect
                }
            } else {
                Rect {
                    y: rect.y + outer_start,
                    height: outer_end - outer_start,
                    ..rect
                }
            };
            push_border_side(out, r, i, w[i], s.border_style[i], color);
            continue;
        }
        let t = w[i];
        let points = match i {
            TOP => [
                (outer_start, 0.),
                (outer_end, 0.),
                (inner_end, t),
                (inner_start, t),
            ],
            BOTTOM => [
                (inner_start, 0.),
                (inner_end, 0.),
                (outer_end, t),
                (outer_start, t),
            ],
            LEFT => [
                (0., outer_start),
                (t, inner_start),
                (t, inner_end),
                (0., outer_end),
            ],
            _ => [
                (t, outer_start),
                (t, outer_end),
                (0., inner_end),
                (0., inner_start),
            ],
        };
        out.push(DisplayItem::Quad {
            rect,
            points,
            color,
        });
    }
}

/// Paints one side of a square-cornered border with its line pattern. Dashes and
/// dots are spread so the side starts and ends with a segment, as browsers do.
fn push_border_side(
    out: &mut Vec<DisplayItem>,
    rect: Rect,
    side: usize,
    width: f32,
    style: BorderStyle,
    color: [u8; 4],
) {
    let horizontal = matches!(side, TOP | BOTTOM);
    let length = if horizontal { rect.width } else { rect.height };
    let segment = |start: f32, len: f32| {
        if horizontal {
            Rect {
                x: rect.x + start,
                width: len,
                ..rect
            }
        } else {
            Rect {
                y: rect.y + start,
                height: len,
                ..rect
            }
        }
    };
    match style {
        BorderStyle::Dashed | BorderStyle::Dotted => {
            let dotted = style == BorderStyle::Dotted;
            let (dash, gap) = if dotted {
                (width, width)
            } else {
                (3. * width, 3. * width)
            };
            let count = ((length + gap) / (dash + gap)).floor();
            if count < 2. {
                out.push(DisplayItem::Rect { rect, color });
                return;
            }
            let gap = (length - count * dash) / (count - 1.);
            for k in 0..count as usize {
                let r = segment(k as f32 * (dash + gap), dash);
                if dotted && width >= 3. {
                    let radius = width / 2.;
                    out.push(DisplayItem::RoundedRect {
                        rect: r,
                        radii: [(radius, radius); 4],
                        color,
                    });
                } else {
                    out.push(DisplayItem::Rect { rect: r, color });
                }
            }
        }
        BorderStyle::Double if width >= 3. => {
            let stripe = (width / 3.).round().max(1.);
            let (a, b) = if horizontal {
                (
                    Rect {
                        height: stripe,
                        ..rect
                    },
                    Rect {
                        y: rect.y + rect.height - stripe,
                        height: stripe,
                        ..rect
                    },
                )
            } else {
                (
                    Rect {
                        width: stripe,
                        ..rect
                    },
                    Rect {
                        x: rect.x + rect.width - stripe,
                        width: stripe,
                        ..rect
                    },
                )
            };
            out.push(DisplayItem::Rect { rect: a, color });
            out.push(DisplayItem::Rect { rect: b, color });
        }
        _ => out.push(DisplayItem::Rect { rect, color }),
    }
}

/// The clip from `clip: rect()` (absolutely positioned boxes only, CSS 2 §11.1.2:
/// right and bottom are offsets from the left and top edges) and `clip-path: inset()`.
fn clip_rect(s: &ComputedStyle, b: Rect) -> Option<Rect> {
    let mut clip: Option<Rect> = None;
    if let (Some(sides), Position::Absolute | Position::Fixed) = (s.clip, s.position) {
        let x = b.x + sides[LEFT].unwrap_or(0.);
        let y = b.y + sides[TOP].unwrap_or(0.);
        let right = b.x + sides[RIGHT].unwrap_or(b.width);
        let bottom = b.y + sides[BOTTOM].unwrap_or(b.height);
        clip = Some(Rect {
            x,
            y,
            width: (right - x).max(0.),
            height: (bottom - y).max(0.),
        });
    }
    if let Some(inset) = s.clip_path {
        let (t, r) = (inset[TOP].resolve(b.height), inset[RIGHT].resolve(b.width));
        let (bo, l) = (
            inset[BOTTOM].resolve(b.height),
            inset[LEFT].resolve(b.width),
        );
        let rect = Rect {
            x: b.x + l,
            y: b.y + t,
            width: (b.width - l - r).max(0.),
            height: (b.height - t - bo).max(0.),
        };
        clip = Some(clip.map_or(rect, |c| c.intersect(rect)));
    }
    clip
}

/// The color text is painted with: `-webkit-text-fill-color`, else `color`; a
/// transparent fill inside a `background-clip: text` box uses its stand-in color.
fn text_fill(s: &ComputedStyle) -> aero_style::Rgba {
    let fill = s.text_fill_color.unwrap_or(s.color);
    match s.text_clip_fallback {
        Some(fallback) if fill.a == 0 => fallback,
        _ => fill,
    }
}

/// One text decoration line with its `text-decoration-style`. `rect` is the solid
/// line; patterns are phased from x = 0 so neighbouring fragments line up.
fn push_decoration_line(
    out: &mut Vec<DisplayItem>,
    rect: Rect,
    style: aero_style::TextDecorationStyle,
    color: [u8; 4],
) {
    use aero_style::TextDecorationStyle as S;
    let t = rect.height;
    let (start, end) = (rect.x, rect.x + rect.width);
    if !(start.is_finite() && end.is_finite() && t.is_finite()) {
        return;
    }
    // Patterns stop after this many pieces; a longer line (wider than any
    // screen even at 1 px dots) continues solid. Stepping an f32 position by
    // the period would also stall once it is too large for the step to register.
    const MAX_PIECES: f32 = 20_000.;
    let pattern_end = |period: f32| end.min(start + period * MAX_PIECES);
    let mut segments = |on: f32, period: f32, y: f32, height: f32| {
        let solid_from = if period.is_finite() && period > 0. {
            let stop = pattern_end(period);
            let first = (start / period).floor();
            for i in 0..MAX_PIECES as u32 + 1 {
                let x = (first + i as f32) * period;
                if x >= stop {
                    break;
                }
                let (a, b) = (x.max(start), (x + on).min(stop));
                if b > a {
                    out.push(DisplayItem::Rect {
                        rect: Rect {
                            x: a,
                            y,
                            width: b - a,
                            height,
                        },
                        color,
                    });
                }
            }
            stop
        } else {
            start
        };
        if solid_from < end {
            out.push(DisplayItem::Rect {
                rect: Rect {
                    x: solid_from,
                    y,
                    width: end - solid_from,
                    height,
                },
                color,
            });
        }
    };
    match style {
        S::Solid => segments(f32::INFINITY, f32::INFINITY, rect.y, t),
        S::Double => {
            segments(f32::INFINITY, f32::INFINITY, rect.y, t);
            segments(f32::INFINITY, f32::INFINITY, rect.y + 2. * t, t);
        }
        S::Dotted => segments(t, 2. * t, rect.y, t),
        S::Dashed => segments(3. * t, 5. * t, rect.y, t),
        S::Wavy => {
            // A sine wave sampled every pixel, amplitude and wavelength scaled by thickness.
            let (amplitude, wavelength) = (t, 6. * t.max(1.));
            let stop = pattern_end(1.);
            let first = start.floor();
            for i in 0..MAX_PIECES as u32 + 1 {
                let x = first + i as f32;
                if x >= stop {
                    break;
                }
                let phase = x / wavelength * std::f32::consts::TAU;
                out.push(DisplayItem::Rect {
                    rect: Rect {
                        x,
                        y: (rect.y + amplitude * phase.sin()).round(),
                        width: 1.,
                        height: t,
                    },
                    color,
                });
            }
            if stop < end {
                out.push(DisplayItem::Rect {
                    rect: Rect {
                        x: stop,
                        width: end - stop,
                        ..rect
                    },
                    color,
                });
            }
        }
    }
}

pub(super) fn ordinal_text(kind: ListStyleType, n: i64) -> String {
    if let Some(zero) = kind.zero_digit() {
        let sign = if n < 0 { "-" } else { "" };
        let digits: String = n
            .unsigned_abs()
            .to_string()
            .chars()
            .map(|d| char::from_u32(zero as u32 + d.to_digit(10).unwrap_or(0)).unwrap_or(d))
            .collect();
        return format!("{sign}{digits}");
    }
    if kind == ListStyleType::CjkDecimal {
        const CJK: [char; 10] = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
        let digits: String = n
            .unsigned_abs()
            .to_string()
            .chars()
            .map(|d| CJK[d.to_digit(10).unwrap_or(0) as usize])
            .collect();
        return if n < 0 { format!("-{digits}") } else { digits };
    }
    let alpha = |n: i64, upper: bool| {
        if n <= 0 {
            return n.to_string();
        }
        let mut n = n;
        let mut s = Vec::new();
        while n > 0 {
            n -= 1;
            s.push((if upper { b'A' } else { b'a' } + (n % 26) as u8) as char);
            n /= 26;
        }
        s.iter().rev().collect()
    };
    let roman = |n: i64, upper: bool| {
        if !(1..4000).contains(&n) {
            return n.to_string();
        }
        let table = [
            (1000, "m"),
            (900, "cm"),
            (500, "d"),
            (400, "cd"),
            (100, "c"),
            (90, "xc"),
            (50, "l"),
            (40, "xl"),
            (10, "x"),
            (9, "ix"),
            (5, "v"),
            (4, "iv"),
            (1, "i"),
        ];
        let mut n = n;
        let mut s = String::new();
        for (value, digits) in table {
            while n >= value {
                s.push_str(digits);
                n -= value;
            }
        }
        if upper { s.to_uppercase() } else { s }
    };
    match kind {
        ListStyleType::DecimalLeadingZero if (0..10).contains(&n) => format!("0{n}"),
        ListStyleType::LowerAlpha | ListStyleType::LowerLatin => alpha(n, false),
        ListStyleType::UpperAlpha | ListStyleType::UpperLatin => alpha(n, true),
        ListStyleType::LowerRoman => roman(n, false),
        ListStyleType::UpperRoman => roman(n, true),
        ListStyleType::LowerGreek if (1..=24).contains(&n) => {
            char::from_u32(0x3B1 + n as u32 - 1 + u32::from(n > 17))
                .map_or(n.to_string(), String::from)
        }
        _ => n.to_string(),
    }
}

struct LineItem<'s> {
    node: NodeId,
    /// A soft wrap opportunity precedes this item.
    break_before: bool,
    /// Width of the collapsed space preceding this item on its line.
    space_before: f32,
    text: std::sync::Arc<str>,
    x: f32,
    width: f32,
    face: Face,
    size: f32,
    color: [u8; 4],
    href: Option<std::sync::Arc<str>>,
    line_height: f32,
    decorations: std::sync::Arc<[aero_style::TextDecoration]>,
    shadows: std::sync::Arc<[aero_style::ComputedShadow]>,
    visible: bool,
    /// The fragment is a hit-testing target (visible, `pointer-events` not `none`).
    hit: bool,
    /// Text directly in the block container, outside any inline box.
    direct: bool,
    /// Paint offset from relatively positioned inline ancestors.
    offset: (f32, f32),
    /// End edges (padding, border, margin) of inline boxes closing after this fragment.
    after: f32,
    /// Background of the innermost inline ancestor that has one.
    background: Option<InlineBackground<'s>>,
    geometry: InlineItem<'s>,
    atomic: Option<Box<Atomic>>,
    /// Baseline shift upwards from `vertical-align`.
    raise: f32,
    letter_spacing: f32,
}

/// A laid-out atomic inline: display items relative to its margin-box origin.
struct Atomic {
    items: Vec<DisplayItem>,
    width: f32,
    height: f32,
    /// Distance from the margin-box top to the box's baseline.
    baseline: f32,
}

/// An inline box background, painted per text fragment.
#[derive(Clone, Copy, PartialEq)]
struct InlineBackground<'s> {
    /// The inline box's style, for its backgrounds, borders and shadows.
    style: &'s ComputedStyle,
    /// Identifies the inline box so adjacent fragments join across spaces.
    owner: (NodeId, Option<PseudoElement>),
    pad_top: f32,
    pad_bottom: f32,
    /// Extra width painted before (start edge) / after (end edge) this fragment.
    lead: f32,
    trail: f32,
    /// The fragment holds the inline box's start / end (for slicing decorations).
    starts: bool,
    ends: bool,
}

/// Size of synthesized small capitals relative to the font size (as in Blink).
const SMALL_CAPS_SCALE: f32 = 0.7;

/// Runs of `word` for synthesized `font-variant-caps` (fonts rarely have the `smcp` or
/// `pcap` features): characters the variant shrinks become uppercase runs marked small.
/// `None` when the variant changes nothing in this word.
fn synthetic_caps(word: &str, s: &ComputedStyle) -> Option<Vec<(String, bool)>> {
    use aero_style::FontVariantCaps as C;
    let all = match s.font_variant_caps {
        C::SmallCaps | C::PetiteCaps => false,
        C::AllSmallCaps | C::AllPetiteCaps => true,
        _ => return None,
    };
    // Fonts with real small capitals (`smcp`/`c2sc`) change only letters. Without them,
    // Blink synthesizes the all-* variants by rendering the whole text small.
    let letters_only = !all || {
        let id = Face::for_style(s).font_id();
        super::text::has_gsub_feature(id, b"smcp") || super::text::has_gsub_feature(id, b"c2sc")
    };
    let shrinks = |c: char| {
        if letters_only {
            c.is_lowercase() || (all && c.is_uppercase())
        } else {
            true
        }
    };
    if !word.chars().any(shrinks) {
        return None;
    }
    let mut runs: Vec<(String, bool)> = Vec::new();
    for c in word.chars() {
        let small = shrinks(c);
        match runs.last_mut() {
            Some((run, s)) if *s == small => run.extend(c.to_uppercase()),
            _ => runs.push((
                if small {
                    c.to_uppercase().collect()
                } else {
                    c.to_string()
                },
                small,
            )),
        }
    }
    Some(runs)
}

/// Content may exceed the line by this much and still fit: shrink-to-fit widths are
/// sums of the same fragment widths, so float rounding must not wrap them (browsers
/// lay out in 1/64 px units).
const FIT_TOLERANCE: f32 = 1. / 64.;

struct InlineFormatter<'s> {
    items: Vec<DisplayItem>,
    line: Vec<LineItem<'s>>,
    container: &'s ComputedStyle,
    /// Floats of the enclosing block formatting context (absolute coordinates).
    floats: Vec<FloatBox>,
    base_left: f32,
    base_right: f32,
    /// Current line's edges after float avoidance.
    left: f32,
    right: f32,
    x: f32,
    y: f32,
    /// A collapsed space precedes the next fragment, with the font, size and
    /// spacing of the text it came from.
    pending_space: Option<(Face, f32, f32, f32)>,
    first_line: bool,
    first_baseline: Option<f32>,
    last_baseline: Option<f32>,
    /// Open inline boxes with backgrounds; the start-edge width applies to the next fragment.
    backgrounds: Vec<(InlineBackground<'s>, f32)>,
    geometry: InlineGeometry<'s>,
    images: &'s super::ImageCache,
    image_list: ImageList,
    /// Accumulated `vertical-align` shift of the open inline boxes.
    raise: f32,
    /// The pending flush ends a line that wrapped (so `justify` applies to it).
    soft_wrap: bool,
    /// The next fragment continues the previous one with no soft wrap opportunity
    /// between them (e.g. `<b>word</b>,`).
    glued: bool,
    /// Quirks mode: the line height calculation quirk applies to the strut.
    quirks: bool,
    /// Number of open inline boxes around the current content.
    inline_depth: u32,
    /// Summed offsets of the open relatively positioned inline boxes.
    relative: (f32, f32),
    /// Font size factor of the fragment being placed (synthesized small caps).
    caps_scale: f32,
    /// `-webkit-line-clamp` of the container: lines kept before the rest is
    /// discarded, the last kept one ending in "…".
    clamp: Option<u32>,
    /// Lines placed so far.
    lines: u32,
    /// The clamp was reached: later content takes no space and paints nothing.
    discarding: bool,
    /// The flush in progress is the last one (no content follows).
    ending: bool,
    /// Floats that did not fit beside the current line, to place when the
    /// next line starts (CSS 2 §9.5.1).
    late: Vec<LateFloat>,
    /// Late floats placed since the layout last took them into its floats.
    late_placed: Vec<FloatBox>,
}

/// A float laid out at the origin, waiting for the line it follows to end.
struct LateFloat {
    items: Vec<DisplayItem>,
    width: f32,
    height: f32,
    margin_top: f32,
    left: bool,
    /// The highest its top may go (clearance).
    min_top: f32,
}

/// Where a float of `width` × `height` goes at or below `top` among
/// `floats` within `[cb_left, cb_right]`: its x and top.
fn position_float(
    floats: &[FloatBox],
    mut top: f32,
    width: f32,
    height: f32,
    cb_left: f32,
    cb_right: f32,
    left: bool,
) -> (f32, f32) {
    if let Some(last) = floats.last() {
        top = top.max(last.rect.y);
    }
    loop {
        let (l, r) = float_space(floats, top, height, cb_left, cb_right);
        if r - l >= width - 0.01 || (l <= cb_left && r >= cb_right) {
            return (if left { l } else { r - width }, top);
        }
        match next_float_bottom(floats, top) {
            Some(bottom) => top = bottom,
            None => return (if left { l } else { r - width }, top),
        }
    }
}

impl InlineFormatter<'_> {
    /// Narrows the current line around a float just placed beside its content: content
    /// moves right past a left float.
    fn float_placed(&mut self) {
        let height = line_height(self.container);
        let (l, r) = float_space(
            &self.floats,
            self.y,
            height,
            self.base_left,
            self.base_right,
        );
        let shift = (l - self.left).max(0.);
        if shift > 0. {
            for item in &mut self.line {
                item.x += shift;
            }
            self.geometry.shift_empty(shift);
            self.x += shift;
        }
        self.left = l;
        self.right = r.max(l);
    }

    /// Moves an empty line below floats until a word of `width` fits beside
    /// them (or no float is left).
    fn clear_floats_for(&mut self, width: f32, wrap: bool) {
        let mut guard = 0;
        while wrap
            && self.line.is_empty()
            && self.x + width > self.right + FIT_TOLERANCE
            && (self.left > self.base_left || self.right < self.base_right)
            && guard < 64
        {
            let Some(bottom) = next_float_bottom(&self.floats, self.y) else {
                break;
            };
            self.y = bottom;
            self.start_line();
            guard += 1;
        }
    }

    /// Places the floats deferred past the previous line, from `y` down.
    fn place_late_floats(&mut self) {
        for mut float in std::mem::take(&mut self.late) {
            let (x, top) = position_float(
                &self.floats,
                self.y.max(float.min_top),
                float.width,
                float.height,
                self.base_left,
                self.base_right,
                float.left,
            );
            for item in &mut float.items {
                translate(item, x, top + float.margin_top);
            }
            self.items.append(&mut float.items);
            let placed = FloatBox {
                rect: Rect {
                    x,
                    y: top,
                    width: float.width,
                    height: float.height,
                },
                left: float.left,
            };
            self.floats.push(placed);
            self.late_placed.push(placed);
        }
    }

    /// Computes the current line's edges at `y`, avoiding floats.
    fn start_line(&mut self) {
        self.place_late_floats();
        let height = line_height(self.container);
        let (l, r) = float_space(
            &self.floats,
            self.y,
            height,
            self.base_left,
            self.base_right,
        );
        self.left = l;
        self.right = r.max(l);
        let indent = if self.first_line {
            lp(self.container.text_indent, self.base_right - self.base_left)
        } else {
            0.
        };
        // Right-to-left lines start at the right edge; the indent narrows that side.
        if self.container.direction == aero_style::Direction::Rtl {
            self.right = (self.right - indent).max(self.left);
            self.x = self.left;
        } else {
            self.x = self.left + indent;
        }
        self.pending_space = None;
        self.geometry.clear_space();
        self.glued = false;
    }

    fn flush(&mut self) {
        let soft_wrap = std::mem::take(&mut self.soft_wrap);
        if self.discarding {
            self.line.clear();
            self.start_line();
            return;
        }
        if self.line.is_empty() {
            let edges = self.geometry.has_edges();
            let baseline = if edges {
                let (ascent, descent) =
                    Face::for_style(self.container).metrics(self.container.font_size);
                self.y + ascent + (line_height(self.container) - ascent - descent) / 2.
            } else {
                self.y
            };
            let fragments = self.geometry.fragments(&[], baseline, edges);
            self.geometry.retain(fragments, 0.);
            self.start_line();
            return;
        }
        // Line box from the container's strut plus each item's half-leading box.
        let strut_face = Face::for_style(self.container);
        let strut = (
            strut_face,
            self.container.font_size,
            line_height(self.container),
        );
        // A line-height below the font's height gives boxes a negative extent
        // on one side, so the extremes start unbounded, not at the baseline.
        let (mut above, mut below) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        // Quirks mode line height calculation quirk: the root inline box (the strut)
        // counts only when the line holds text directly in the block.
        let use_strut = !self.quirks || self.line.iter().any(|i| i.direct);
        let text_boxes = use_strut
            .then_some((strut.0, strut.1, strut.2, 0.))
            .into_iter()
            .chain(
                self.line
                    .iter()
                    .filter(|i| i.atomic.is_none())
                    .map(|i| (i.face, i.size, i.line_height, i.raise)),
            );
        for (face, size, line_height, raise) in text_boxes {
            let (ascent, descent) = face.leaded_metrics(size, line_height);
            above = above.max(ascent + raise);
            below = below.max(descent - raise);
        }
        for item in &self.line {
            if let Some(atom) = &item.atomic {
                above = above.max(atom.baseline + item.raise);
                below = below.max(atom.height - atom.baseline - item.raise);
            }
        }
        if above == f32::NEG_INFINITY {
            (above, below) = (0., 0.);
        }
        let baseline = self.y + above;
        self.first_baseline.get_or_insert(baseline);
        self.last_baseline = Some(baseline);
        reorder_bidi(
            &mut self.line,
            self.container.direction == aero_style::Direction::Rtl,
        );
        // Ellipsis changes only painted text; the DOM box retains its full extent.
        let c = self.container;
        let ellipsized = c.text_overflow == aero_style::TextOverflow::Ellipsis
            && c.overflow_x != Overflow::Visible
            && self
                .line
                .last()
                .is_some_and(|i| i.x + i.width > self.right + 0.5);
        // The clamp's last line, with content after it.
        let clamped = !self.ending && self.clamp.is_some_and(|n| self.lines + 1 >= n);
        let mut fragments =
            (ellipsized || clamped).then(|| self.geometry.fragments(&self.line, baseline, true));
        if clamped {
            self.ellipsize();
        } else {
            self.apply_ellipsis();
        }
        let line_end = self
            .line
            .last()
            .map_or(self.left, |i| i.x + i.width + i.after);
        let free = (self.right - line_end).max(0.);
        if soft_wrap && self.container.text_align == TextAlign::Justify {
            self.justify(free);
        }
        let rtl = self.container.direction == aero_style::Direction::Rtl;
        let shift = match self.container.text_align {
            TextAlign::Center | TextAlign::WebkitCenter => free / 2.,
            TextAlign::Right => free,
            TextAlign::Left => 0.,
            // start, end, justify (last lines) and match-parent follow the direction.
            TextAlign::End => {
                if rtl {
                    0.
                } else {
                    free
                }
            }
            _ => {
                if rtl {
                    free
                } else {
                    0.
                }
            }
        };
        let fragments = fragments
            .take()
            .unwrap_or_else(|| self.geometry.fragments(&self.line, baseline, true));
        self.geometry.retain(fragments, shift);
        // One painted box per run of adjacent fragments of the same inline box, so
        // images and borders are not repeated per word.
        let mut k = 0;
        while k < self.line.len() {
            let first = &self.line[k];
            let Some(bg) = first.background.filter(|_| first.visible) else {
                k += 1;
                continue;
            };
            let mut end = k + 1;
            while end < self.line.len()
                && self.line[end]
                    .background
                    .is_some_and(|b| b.owner == bg.owner)
            {
                end += 1;
            }
            let last = &self.line[end - 1];
            let last_bg = last.background.expect("same owner");
            let (ascent, descent) = first.face.metrics(first.size);
            let x = first.x + shift - bg.lead;
            let rect = Rect {
                x: x + first.offset.0,
                y: baseline - first.raise - ascent - bg.pad_top + first.offset.1,
                width: last.x + shift + last.width + last_bg.trail - x,
                height: ascent + descent + bg.pad_top + bg.pad_bottom,
            };
            // Background images go on the line holding the end of the box they are
            // positioned towards (an approximation of box-decoration-break: slice);
            // other lines get only the background color.
            let towards_end = bg.style.background_position.0.resolve(100.) >= 50.;
            let images_here = if towards_end { last_bg.ends } else { bg.starts };
            if !images_here && bg.style.background_color.a > 0 {
                self.items.push(DisplayItem::Rect {
                    rect,
                    color: rgba(bg.style.background_color),
                });
            }
            box_decorations(
                &mut self.items,
                rect,
                bg.style,
                images_here,
                self.images,
                &mut self.image_list.borrow_mut(),
            );
            if hit_testable(bg.style) {
                self.items.push(DisplayItem::HitRegion {
                    rect,
                    node: bg.owner.0,
                });
            }
            k = end;
        }
        // Hit targets: one region per run of adjacent text fragments of the same node,
        // spanning the line box.
        let line_height = above + below;
        let mut k = 0;
        while k < self.line.len() {
            let first = &self.line[k];
            let mut end = k + 1;
            if first.atomic.is_some() || !first.hit {
                k = end;
                continue;
            }
            while end < self.line.len()
                && self.line[end].node == first.node
                && self.line[end].hit
                && self.line[end].atomic.is_none()
            {
                end += 1;
            }
            let last = &self.line[end - 1];
            self.items.push(DisplayItem::HitRegion {
                rect: Rect {
                    x: first.x + shift + first.offset.0,
                    y: self.y + first.offset.1,
                    width: last.x + last.width - first.x,
                    height: line_height,
                },
                node: first.node,
            });
            k = end;
        }
        let mut previous_decorations: std::sync::Arc<[aero_style::TextDecoration]> =
            std::sync::Arc::new([]);
        for item in self.line.drain(..) {
            if let Some(atom) = item.atomic {
                let (dx, dy) = (
                    item.x + shift + item.offset.0,
                    baseline - item.raise - atom.baseline + item.offset.1,
                );
                for mut child in atom.items {
                    translate(&mut child, dx, dy);
                    self.items.push(child);
                }
                previous_decorations = std::sync::Arc::new([]);
                continue;
            }
            let inherited = std::mem::replace(&mut previous_decorations, item.decorations.clone());
            if !item.visible {
                previous_decorations = std::sync::Arc::new([]);
                continue;
            }
            let x = item.x + shift + item.offset.0;
            let baseline = baseline - item.raise + item.offset.1;
            let text =
                |x: f32, baseline: f32, color: [u8; 4], href: Option<std::sync::Arc<str>>| {
                    DisplayItem::Text {
                        node: item.node,
                        x,
                        baseline,
                        text: item.text.clone(),
                        size: item.size,
                        face: item.face,
                        color,
                        href,
                        letter_spacing: item.letter_spacing,
                    }
                };
            // The first shadow is painted on top (CSS Text Decoration §4).
            for shadow in item.shadows.iter().rev() {
                let color = rgba(shadow.color);
                let (sx, sy) = (x + shadow.x, baseline + shadow.y);
                if shadow.blur < 1. {
                    self.items.push(text(sx, sy, color, None));
                    continue;
                }
                // Blur approximated by faint copies on a ring around the offset.
                let faint = [
                    color[0],
                    color[1],
                    color[2],
                    (color[3] as f32 / 3.).ceil() as u8,
                ];
                let r = shadow.blur / 2.;
                self.items.push(text(sx, sy, faint, None));
                for k in 0..8 {
                    let angle = k as f32 * std::f32::consts::FRAC_PI_4;
                    self.items.push(text(
                        sx + r * angle.cos(),
                        sy + r * angle.sin(),
                        faint,
                        None,
                    ));
                }
            }
            // Underlines and overlines go below the text, line-throughs above it.
            let (ascent, _) = item.face.metrics(item.size);
            let mut through = Vec::new();
            for decoration in item.decorations.iter() {
                let thickness = decoration
                    .thickness
                    .unwrap_or(item.size / 16.)
                    .round()
                    .max(1.);
                let underline = baseline + decoration.underline_offset.unwrap_or(item.size * 0.1);
                for (flag, y) in [
                    (TextDecorationLine::UNDERLINE, underline),
                    (TextDecorationLine::OVERLINE, baseline - ascent),
                    (TextDecorationLine::LINE_THROUGH, baseline - ascent * 0.35),
                ] {
                    if !decoration.lines.contains(flag) {
                        continue;
                    }
                    // Decorations continue across the space shared with a decorated neighbour.
                    let lead = if inherited.contains(decoration) {
                        item.space_before
                    } else {
                        0.
                    };
                    let rect = Rect {
                        x: x - lead,
                        y: y.round(),
                        width: item.width + lead,
                        height: thickness,
                    };
                    let out = if flag == TextDecorationLine::LINE_THROUGH {
                        &mut through
                    } else {
                        &mut self.items
                    };
                    push_decoration_line(out, rect, decoration.style, rgba(decoration.color));
                }
            }
            self.items
                .push(text(x, baseline, item.color, item.href.clone()));
            self.items.append(&mut through);
        }
        self.y = baseline + below;
        self.first_line = false;
        self.lines += 1;
        self.discarding = clamped;
        self.start_line();
    }

    /// `text-align: justify`: spreads `free` over the word gaps of a wrapped line
    /// (CSS Text §6.4, inter-word justification).
    fn justify(&mut self, free: f32) {
        let gaps = self.line.iter().filter(|i| i.space_before > 0.).count();
        if gaps == 0 {
            return;
        }
        let per_gap = free / gaps as f32;
        let mut shift = 0.;
        for item in &mut self.line {
            if item.space_before > 0. {
                shift += per_gap;
                item.space_before += per_gap;
            }
            item.x += shift;
        }
    }

    /// `text-overflow: ellipsis` on a clipping container: truncate the overflowing line
    /// and end it with "…" (CSS Overflow §3.1). Applies to left-to-right text runs.
    fn apply_ellipsis(&mut self) {
        let c = self.container;
        if c.text_overflow != aero_style::TextOverflow::Ellipsis
            || c.overflow_x == Overflow::Visible
        {
            return;
        }
        let end = self.line.last().map_or(self.left, |i| i.x + i.width);
        if end <= self.right + 0.5 {
            return;
        }
        self.ellipsize();
    }

    /// Ends the line with "…", dropping the content that would not fit
    /// before it.
    fn ellipsize(&mut self) {
        let c = self.container;
        let face = Face::for_style(c);
        let ellipsis = text_width("…", face, c.font_size);
        let limit = self.right - ellipsis;
        while let Some(last) = self.line.last() {
            if last.x + last.width <= limit || last.atomic.is_some() && last.x < limit {
                break;
            }
            if last.atomic.is_none() && last.x < limit {
                // Keep as many characters of the last fragment as fit.
                let item = self.line.last_mut().expect("checked");
                let mut kept = String::new();
                for ch in item.text.chars() {
                    let candidate = format!("{kept}{ch}");
                    if item.x + text_width(&candidate, item.face, item.size) > limit {
                        break;
                    }
                    kept = candidate;
                }
                item.width = text_width(&kept, item.face, item.size);
                item.text = kept.into();
                break;
            }
            self.line.pop();
        }
        let x = self.line.last().map_or(self.left, |i| i.x + i.width);
        // Nothing left to attach the ellipsis to (the first fragment alone overflows).
        let Some(last) = self.line.last() else {
            return;
        };
        let template = (
            last.node,
            last.face,
            last.size,
            last.color,
            last.line_height,
        );
        self.line.push(LineItem {
            break_before: false,
            atomic: None,
            background: None,
            geometry: InlineItem::default(),
            node: template.0,
            space_before: 0.,
            text: "…".into(),
            x,
            width: ellipsis,
            face: template.1,
            size: template.2,
            color: template.3,
            href: None,
            line_height: template.4,
            decorations: std::sync::Arc::new([]),
            shadows: std::sync::Arc::new([]),
            visible: true,
            hit: false,
            direct: false,
            offset: (0., 0.),
            after: 0.,
            raise: 0.,
            letter_spacing: 0.,
        });
    }

    fn force_break(&mut self, s: &ComputedStyle) {
        if self.discarding {
            return;
        }
        if self.line.is_empty() {
            let height = line_height(s).max(line_height(self.container));
            let (ascent, descent) = Face::for_style(s).metrics(s.font_size);
            let baseline = self.y + ascent + (height - ascent - descent) / 2.;
            let fragments = self.geometry.fragments(&[], baseline, true);
            self.geometry.retain(fragments, 0.);
            self.y += height;
            self.first_line = false;
            self.start_line();
        } else {
            self.flush();
        }
    }

    fn word(
        &mut self,
        node: NodeId,
        word: &str,
        s: &ComputedStyle,
        href: Option<&str>,
        wrap: bool,
    ) {
        if let Some(runs) = synthetic_caps(word, s) {
            // Glued runs at full and small-caps sizes (no break opportunities between).
            let face = Face::for_style(s);
            for (run, small) in runs {
                self.caps_scale = if small { SMALL_CAPS_SCALE } else { 1. };
                let width = text_width(&run, face, s.font_size * self.caps_scale)
                    + s.letter_spacing * run.chars().count() as f32;
                self.fragment(node, &run, width, s, href, wrap, None);
            }
            self.caps_scale = 1.;
            return;
        }
        let width = text_width(word, Face::for_style(s), s.font_size)
            + s.letter_spacing * word.chars().count() as f32;
        let can_split = wrap
            && (s.overflow_wrap != aero_style::OverflowWrap::Normal
                || s.word_break == aero_style::WordBreak::BreakWord);
        let available = self.right - self.left;
        if can_split && width > available && available > 0. && word.chars().nth(1).is_some() {
            // overflow-wrap: break an unbreakable word that cannot fit on its own line.
            let mut start = 0;
            let mut fitted = 0;
            for (i, g) in unicode_segmentation::UnicodeSegmentation::grapheme_indices(word, true) {
                let end = i + g.len();
                let piece_width = text_width(&word[start..end], Face::for_style(s), s.font_size);
                if piece_width > available && fitted > start {
                    self.fragment_text(node, &word[start..fitted], s, href, wrap);
                    self.glued = false;
                    start = fitted;
                }
                fitted = end;
            }
            if start < word.len() {
                self.fragment_text(node, &word[start..], s, href, wrap);
            }
            return;
        }
        self.fragment(node, word, width, s, href, wrap, None);
    }

    fn fragment_text(
        &mut self,
        node: NodeId,
        text: &str,
        s: &ComputedStyle,
        href: Option<&str>,
        wrap: bool,
    ) {
        let width = text_width(text, Face::for_style(s), s.font_size)
            + s.letter_spacing * text.chars().count() as f32;
        self.fragment(node, text, width, s, href, wrap, None);
    }

    /// Places an atomic inline (inline-block, sized replaced element) on the line.
    /// Atomic inlines have soft wrap opportunities on both sides.
    fn atomic(&mut self, node: NodeId, s: &ComputedStyle, atom: Atomic) {
        self.glued = false;
        self.fragment(node, "", atom.width, s, None, true, Some(Box::new(atom)));
        self.glued = false;
    }

    #[allow(clippy::too_many_arguments)]
    fn fragment(
        &mut self,
        node: NodeId,
        word: &str,
        width: f32,
        s: &ComputedStyle,
        href: Option<&str>,
        wrap: bool,
        atomic: Option<Box<Atomic>>,
    ) {
        let face = Face::for_style(s);
        self.clear_floats_for(width, wrap);
        let space = match self.pending_space {
            Some((face, size, word_spacing, letter_spacing)) if !self.line.is_empty() => {
                text_width(" ", face, size) + word_spacing + letter_spacing
            }
            _ => 0.,
        };
        // Spaces inside `nowrap`/`pre` text are not opportunities, but a no-wrap run
        // that overflows still moves to the line's last earlier opportunity.
        let break_before = wrap && (self.pending_space.is_some() || !self.glued);
        if self.x + space + width > self.right + FIT_TOLERANCE && !self.line.is_empty() {
            if break_before {
                self.soft_wrap = true;
                self.flush();
                // The new line may start beside floats (some placed by the flush).
                self.clear_floats_for(width, wrap);
            } else if let Some(k) = self
                .line
                .iter()
                .rposition(|i| i.break_before)
                .filter(|&k| k > 0)
            {
                // No opportunity here: wrap at the last one, carrying the glued run along.
                let mut carried = self.line.split_off(k);
                self.soft_wrap = true;
                self.flush();
                let delta = self.x - carried[0].x;
                carried[0].space_before = 0.;
                for item in &mut carried {
                    item.x += delta;
                }
                self.x = carried.last().map_or(self.x, |i| i.x + i.width + i.after) + space;
                self.line = carried;
            } else {
                // No opportunity on the line: overflow it.
                self.x += space;
            }
        } else {
            self.x += space;
        }
        let space_before = if self.line.is_empty() { 0. } else { space };
        let raise = self.raise
            + match &atomic {
                Some(atom) => atomic_raise(s, atom, self.container),
                None => 0.,
            };
        let background = self.backgrounds.last_mut().map(|(bg, lead)| {
            let fragment = InlineBackground {
                lead: std::mem::take(lead),
                ..*bg
            };
            bg.starts = false;
            fragment
        });
        let direct = atomic.is_none() && self.inline_depth == 0;
        let geometry = self.geometry.word(self.x, space_before);
        self.line.push(LineItem {
            break_before,
            atomic,
            background,
            geometry,
            node,
            space_before,
            text: word.into(),
            x: self.x,
            width,
            face,
            size: s.font_size * self.caps_scale,
            color: rgba(text_fill(s)),
            href: href.map(Into::into),
            line_height: line_height(s),
            decorations: s.text_decorations_in_effect.clone(),
            shadows: s.text_shadow.clone(),
            visible: s.visibility == Visibility::Visible,
            hit: hit_testable(s),
            direct,
            offset: self.relative,
            after: 0.,
            raise,
            letter_spacing: s.letter_spacing,
        });
        self.x += width;
        self.pending_space = None;
        self.glued = true;
    }

    fn text(&mut self, node: NodeId, text: &str, s: &ComputedStyle, href: Option<&str>) {
        let transformed = transformed_text(text, s);
        let text = transformed.as_ref();
        let (preserve_spaces, preserve_newlines, wrap) = match s.white_space {
            WhiteSpace::Normal => (false, false, true),
            WhiteSpace::Nowrap => (false, false, false),
            WhiteSpace::Pre => (true, true, false),
            WhiteSpace::PreWrap | WhiteSpace::BreakSpaces => (true, true, true),
            WhiteSpace::PreLine => (false, true, true),
        };
        let wrap = wrap && s.text_wrap_mode == aero_style::TextWrapMode::Wrap;
        if preserve_spaces {
            for (i, line) in text.split('\n').enumerate() {
                if i > 0 {
                    self.force_break(s);
                }
                let expanded = preserved_line(line);
                if !expanded.is_empty() {
                    if wrap {
                        // pre-wrap: break opportunities after each space run; spaces stay visible.
                        for piece in expanded.split_inclusive(' ') {
                            self.word(node, piece, s, href, true);
                            self.glued = !piece.ends_with(' ');
                        }
                    } else {
                        self.word(node, &expanded, s, href, false);
                    }
                }
            }
            return;
        }
        let segments: Vec<&str> = if preserve_newlines {
            text.split('\n').collect()
        } else {
            vec![text]
        };
        for (i, segment) in segments.into_iter().enumerate() {
            if i > 0 {
                self.force_break(s);
            }
            let mut start = None;
            for (offset, c) in segment.char_indices() {
                // HTML/CSS collapsible whitespace, not all Unicode whitespace (NBSP stays visible).
                if matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{c}') {
                    if let Some(start) = start.take() {
                        self.breakable_word(node, &segment[start..offset], s, href, wrap);
                    }
                    self.geometry.whitespace(self.pending_space.is_none());
                    if self.pending_space.is_none() {
                        self.pending_space = Some((
                            Face::for_style(s),
                            s.font_size,
                            s.word_spacing,
                            s.letter_spacing,
                        ));
                    }
                } else if start.is_none() {
                    start = Some(offset);
                }
            }
            if let Some(start) = start {
                self.breakable_word(node, &segment[start..], s, href, wrap);
            }
        }
    }

    /// Emits a space-delimited word as pieces split at UAX #14 break opportunities
    /// (e.g. between ideographs, after hyphens), honoring `word-break`.
    fn breakable_word(
        &mut self,
        node: NodeId,
        word: &str,
        s: &ComputedStyle,
        href: Option<&str>,
        wrap: bool,
    ) {
        use aero_style::WordBreak;
        if !wrap
            || s.word_break == WordBreak::KeepAll
            || (word.is_ascii()
                && !word.contains(['-', '/', '?'])
                && s.word_break != WordBreak::BreakAll)
        {
            return self.word(node, word, s, href, wrap);
        }
        let mut cuts: Vec<usize> = if s.word_break == WordBreak::BreakAll {
            unicode_segmentation::UnicodeSegmentation::grapheme_indices(word, true)
                .map(|(i, _)| i)
                .filter(|&i| i > 0)
                .collect()
        } else {
            unicode_linebreak::linebreaks(word)
                .filter(|&(i, op)| {
                    op == unicode_linebreak::BreakOpportunity::Allowed && i < word.len()
                })
                .map(|(i, _)| i)
                .collect()
        };
        cuts.push(word.len());
        let mut start = 0;
        for end in cuts {
            if end > start {
                if start > 0 {
                    self.glued = false;
                }
                self.word(node, &word[start..end], s, href, wrap);
                start = end;
            }
        }
    }
}

pub fn layout(document: &Document, width: u32) -> anyhow::Result<DisplayList> {
    layout_viewport(document, width, 600)
}

/// Lays out `document` for a viewport; `height` only affects media queries and viewport units.
pub fn layout_viewport(
    document: &Document,
    width: u32,
    height: u32,
) -> anyhow::Result<DisplayList> {
    anyhow::ensure!(
        (64..=4096).contains(&width),
        "viewport width must be 64..4096"
    );
    let device = Device {
        viewport_width: width as f32,
        viewport_height: height as f32,
        ..Device::default()
    };
    // No resource channel here: documents laid out directly have no web fonts, and
    // only self-contained images (inline SVG, `data:` URLs) load.
    super::text::set_web_faces(Vec::new());
    let Some(styled) = style_document(document, device) else {
        return Ok(DisplayList {
            items: Vec::new(),
            boxes: Vec::new(),
            content_height: 0.,
            width,
            images: Vec::new(),
        });
    };
    let mut resources = crate::subresource::Subresources::none();
    let mut images = super::load_document_images_for(document, &mut resources, width as f32);
    super::load_css_images(&mut images, &styled, &mut resources);
    super::load_inline_svgs(&mut images, document, &styled);
    layout_document(document, &styled, width, height, &images)
}

pub fn layout_styled(
    document: &Document,
    styled: &StyledDocument<'_>,
    width: u32,
    height: u32,
) -> anyhow::Result<DisplayList> {
    layout_document(
        document,
        styled,
        width,
        height,
        &super::ImageCache::default(),
    )
}

/// Lays out a styled document with its decoded images.
pub fn layout_document(
    document: &Document,
    styled: &StyledDocument<'_>,
    width: u32,
    height: u32,
    images: &super::ImageCache,
) -> anyhow::Result<DisplayList> {
    layout_document_with_styles(document, styled, width, height, images).map(|(list, _)| list)
}

/// The bottom of the root's scrollable overflow (CSS Overflow 3 §2.2): the
/// border boxes in the document, except fixed-position subtrees and the
/// content of boxes that clip vertical overflow.
fn overflow_bottom(
    document: &Document,
    styled: &StyledDocument<'_>,
    root: NodeId,
    boxes: &[super::BoxFragment],
) -> f32 {
    let max_idx = boxes
        .iter()
        .map(|f| f.metrics.node.arena_index())
        .max()
        .unwrap_or(0);
    let mut bottoms = vec![f32::MIN; max_idx + 1];
    for fragment in boxes {
        let rect = fragment.metrics.border_box;
        let idx = fragment.metrics.node.arena_index();
        bottoms[idx] = bottoms[idx].max(rect.y + rect.height);
    }
    let root_overflow_visible = DomElement::new(document, root)
        .and_then(|e| styled.style_for(e))
        .is_some_and(|s| s.overflow_x == Overflow::Visible && s.overflow_y == Overflow::Visible);
    let mut extent: f32 = 0.;
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        let Some(el) = DomElement::new(document, id) else {
            continue;
        };
        let Some(style) = styled.style_for(el) else {
            continue;
        };
        if style.display == Display::None || style.position == Position::Fixed {
            continue;
        }
        let idx = id.arena_index();
        if idx < bottoms.len() && bottoms[idx] > f32::MIN {
            extent = extent.max(bottoms[idx]);
        }
        // CSS Overflow 3 §3.2: when the root has `overflow: visible` on both
        // axes, HTML `<body>`'s overflow propagates to the viewport — it only
        // suppresses vertical scrolling when `overflow-y` is `hidden` or `clip`.
        let is_propagated_body = root_overflow_visible
            && el.is_html()
            && el.local_name() == "body"
            && document.node(id).parent == Some(root);
        let clips_vertical = if is_propagated_body {
            matches!(style.overflow_y, Overflow::Hidden | Overflow::Clip)
        } else {
            style.overflow_y != Overflow::Visible
        };
        if id == root || !clips_vertical {
            pending.extend(document.children(id));
            if let Some(shadow) = document.shadow_root(id) {
                pending.extend(document.children(shadow));
            }
        }
    }
    extent
}

/// Also returns the final container-restyled tree when layout needed a second
/// cascade. CSSOM queries must use these styles rather than the first pass.
pub fn layout_document_with_styles<'a>(
    document: &'a Document,
    styled: &StyledDocument<'a>,
    width: u32,
    height: u32,
    images: &super::ImageCache,
) -> anyhow::Result<(DisplayList, Option<StyledDocument<'a>>)> {
    layout_document_memo(document, styled, width, height, images, None, false)
        .map(|(list, styles, _, _)| (list, styles))
}

/// A layout's display list, its final styles when a second cascade with
/// measured query container sizes was needed, its memo (when kept), and the
/// query container sizes it measured (documents with `@container` rules).
pub(crate) type LaidOut<'a> = (
    DisplayList,
    Option<StyledDocument<'a>>,
    Option<LayoutMemo>,
    Option<std::sync::Arc<crate::style::ContainerSizes>>,
);

fn same_counter_props(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    (a.display == Display::None) == (b.display == Display::None)
        && a.counter_reset == b.counter_reset
        && a.counter_increment == b.counter_increment
        && a.counter_set == b.counter_set
}

fn can_reuse_counters(styled: &StyledDocument<'_>, prior: &MemoStyles) -> bool {
    for (el, style) in &styled.tree.styles {
        let Some(prev) = prior.get(el.id, None) else {
            return false;
        };
        if !std::sync::Arc::ptr_eq(style, prev) && !same_counter_props(style, prev) {
            return false;
        }
        for pseudo in [PseudoElement::Before, PseudoElement::After] {
            match (styled.pseudo_for(*el, pseudo), prior.get(el.id, Some(pseudo))) {
                (None, None) => {}
                (Some(a), Some(b))
                    if std::sync::Arc::ptr_eq(a, b)
                        || (same_counter_props(a, b) && a.content == b.content) => {}
                _ => return false,
            }
        }
    }
    true
}

/// `layout_document_with_styles` that replays the unchanged parts of `memo`,
/// the same document's previous layout under the same viewport, resources and
/// fonts (the caller checks those), and returns this layout's memo if `keep`.
/// A layout that restyles for changed query container sizes keeps none.
pub(crate) fn layout_document_memo<'a>(
    document: &'a Document,
    styled: &StyledDocument<'a>,
    width: u32,
    height: u32,
    images: &super::ImageCache,
    memo: Option<std::sync::Arc<LayoutMemo>>,
    keep: bool,
) -> anyhow::Result<LaidOut<'a>> {
    let caching = LAYOUT_CACHING.with(std::cell::Cell::get);
    let memoize = caching;
    let memo = memo.filter(|m| memoize && document.flat_epoch() <= m.version);
    let root =
        BoxRef::new(document_element(document).expect("styled documents have a root element"));
    let viewport = Rect {
        x: 0.,
        y: 0.,
        width: width as f32,
        height: height as f32,
    };
    let (counter_texts, counters_unchanged) = if let Some(m) = memo.as_ref()
        && !styled.uses_counters
        && m.counters.is_empty()
    {
        (std::sync::Arc::clone(&m.counters), true)
    } else if let Some(m) = memo.as_ref()
        && document.version() == m.version
        && can_reuse_counters(styled, &m.styles)
    {
        (std::sync::Arc::clone(&m.counters), true)
    } else {
        let computed = std::sync::Arc::new(super::counters::compute(document, styled));
        let unchanged = memo.as_ref().is_some_and(|m| *computed == *m.counters);
        (computed, unchanged)
    };
    let image_list = std::rc::Rc::new(std::cell::RefCell::new(match memo.as_ref() {
        Some(m) if !m.images.is_empty() => ImageTable::from_memo(&m.images),
        _ => ImageTable::default(),
    }));
    let (canvas_nodes, canvas_ancestors) = compute_canvas_sets(document, memo.as_deref());
    let mut layout = Layout {
        doc: document,
        styled,
        items: Vec::new(),
        bfcs: Vec::new(),
        positioned: vec![Vec::new()],
        viewport,
        flex_cb_height: None,
        inline_cb_height: None,
        stacking: vec![Vec::new()],
        order: 0,
        images,
        intrinsic_cache: Default::default(),
        empty_cache: Default::default(),
        top_margin_cache: Default::default(),
        image_list,
        next_anchor: 0,
        link: None,
        counter_texts,
        counters_unchanged,
        abs_cb_order: None,
        abs_tree_order: None,
        container_sizes: Default::default(),
        flex_item_cache: Default::default(),
        caching,
        block_cache: Default::default(),
        skip_block_cache: false,
        item_z_index: false,
        memo,
        recalled_roots: Default::default(),
        covered_cache: Default::default(),
        canvas_nodes,
        canvas_ancestors,
        clean: Default::default(),
        light_clean: Default::default(),
    };
    let root_style = layout.style(root);
    let mut content_height = 0.;
    if root_style.display != Display::None {
        let top = layout.effective_top_margin(root, width as f32, 0).value();
        let out = layout.block(
            root,
            width as f32,
            0.,
            top,
            Sizing {
                cb_height: Some(height as f32),
                ..Sizing::default()
            },
            0,
        )?;
        content_height = top + out.height + out.margin_bottom.value();
        // Boxes whose containing block is the initial containing block. Laying
        // them out can defer more (fixed descendants of absolutely positioned
        // boxes go to this frame too), so repeat until none are left.
        loop {
            let deferred = std::mem::take(&mut layout.positioned[0]);
            if deferred.is_empty() {
                break;
            }
            for d in layout.place_deferred(deferred, 0) {
                layout.absolute(d, viewport, 0, 1)?;
            }
        }
        let mut chunks = layout.stacking.pop().unwrap_or_default();
        chunks.sort_by_key(|c| (c.z, c.order));
        for chunk in chunks {
            layout.items.extend(chunk.items);
        }
    }
    // `@container` rules need container sizes: the cascade used the sizes
    // the last layout measured; if this layout measured others, restyle with
    // them and lay out again. Containers in replayed subtrees were not laid
    // out again, so they kept their sizes.
    let measured = if styled.has_container_rules {
        let mut sizes = (*styled.container_sizes).clone();
        let changed = layout.container_sizes.iter().any(|(id, size)| {
            sizes
                .get(id)
                .is_none_or(|old| !crate::style::same_size(*old, *size))
        });
        sizes.extend(layout.container_sizes.iter().map(|(id, size)| (*id, *size)));
        if changed && let Some(restyled) = styled.restyle_with_container_sizes(document, &sizes) {
            let (list, final_styles, next_memo, _) =
                layout_document_memo(document, &restyled, width, height, images, None, keep)?;
            return Ok((
                list,
                Some(final_styles.unwrap_or(restyled)),
                next_memo,
                Some(std::sync::Arc::new(sizes)),
            ));
        }
        Some(std::sync::Arc::new(sizes))
    } else {
        None
    };
    let kept = (keep && memoize).then(|| layout.take_memo());
    // Canvas background: the root's, else the body's (HTML §15.3.2).
    let body_background = document
        .find_element("body")
        .and_then(|b| DomElement::new(document, b))
        .and_then(|b| styled.style_for(b))
        .map(|s| s.background_color);
    let canvas = if root_style.background_color.a > 0 {
        root_style.background_color
    } else {
        body_background
            .filter(|c| c.a > 0)
            .unwrap_or(aero_style::Rgba::WHITE)
    };
    let mut items = Vec::with_capacity(layout.items.len() + 1);
    if canvas != aero_style::Rgba::WHITE {
        items.push(DisplayItem::Rect {
            rect: Rect {
                x: 0.,
                y: 0.,
                width: width as f32,
                height: content_height.max(height as f32) + 4096.,
            },
            color: rgba(canvas),
        });
    }
    // One pass drops anchors and takes box fragments. Kept groups are
    // expanded, except for a layout kept for the next one (`keep`, script
    // observations): its groups stay, their boxes are taken without copying
    // their paint items, and `flatten_kept_items` expands them when painting
    // or hit testing needs them.
    let mut boxes = super::geometry::BoxCollector::new();
    for item in std::mem::take(&mut layout.items) {
        match item {
            DisplayItem::Group {
                items: inner,
                dx,
                dy,
                image_shift,
                anchor_shift,
                open_sticky,
            } => {
                if keep {
                    group_boxes(&mut boxes, &inner, dx, dy);
                    items.push(DisplayItem::Group {
                        items: inner,
                        dx,
                        dy,
                        image_shift,
                        anchor_shift,
                        open_sticky,
                    });
                } else {
                    finish_group(&mut items, &mut boxes, &inner, dx, dy, image_shift);
                }
            }
            DisplayItem::Anchor { .. } => {}
            item => {
                if boxes.keep(&item) {
                    items.push(item);
                }
            }
        }
    }
    layout.items = items;
    let boxes = boxes.boxes;
    // The document scrolls over its scrollable overflow, not only the root
    // box (pages often make html and body as tall as the viewport and let
    // their content overflow them).
    let content_height = if root_style.display == Display::None {
        content_height
    } else {
        content_height.max(overflow_bottom(document, styled, root.id, &boxes))
    };
    Ok((
        DisplayList {
            items: layout.items,
            boxes,
            content_height,
            width,
            images: layout.image_list.take().images,
        },
        None,
        kept,
        measured,
    ))
}

/// Bitmask of incremental frames in `history` covering `id` (bit `k` is set iff
/// `id` or an inclusive flat-tree ancestor of `id` was cleanly recalled on frame `k + 1`).
fn covered_mask_in(
    doc: &Document,
    history: &[std::sync::Arc<aero_style::FxHashSet<NodeId>>],
    cache: &mut aero_style::FxHashMap<NodeId, u8>,
    id: NodeId,
) -> u8 {
    if history.is_empty() {
        return 0;
    }
    if let Some(&mask) = cache.get(&id) {
        return mask;
    }
    let flat = doc.has_shadow_trees();
    let mut chain = Vec::new();
    let mut cur = Some(id);
    let mut parent_mask = 0u8;
    while let Some(node) = cur {
        if let Some(&cached) = cache.get(&node) {
            parent_mask = cached;
            break;
        }
        chain.push(node);
        cur = if flat {
            doc.flat_parent(node)
        } else {
            doc.get(node).and_then(|n| n.parent)
        };
    }
    let mut mask = parent_mask;
    for node in chain.into_iter().rev() {
        for (bit, set) in history.iter().enumerate() {
            if set.contains(&node) {
                mask |= 1u8 << bit;
            }
        }
        cache.insert(node, mask);
    }
    mask
}

/// True iff an entry for `id` written at `entry_epoch` remained inside cleanly
/// recalled subtrees across every subsequent frame in `history`.
fn is_entry_valid_at(
    doc: &Document,
    history: &[std::sync::Arc<aero_style::FxHashSet<NodeId>>],
    cache: &mut aero_style::FxHashMap<NodeId, u8>,
    id: NodeId,
    entry_epoch: u32,
) -> bool {
    let epoch = history.len() as u32;
    if entry_epoch >= epoch {
        return true;
    }
    let required = ((1u16 << epoch) - (1u16 << entry_epoch)) as u8;
    let mask = covered_mask_in(doc, history, cache, id);
    (mask & required) == required
}

fn compact_memo_store<T>(
    doc: &Document,
    base: &aero_style::FxHashMap<MemoKey, std::sync::Arc<T>>,
    delta: &aero_style::FxHashMap<MemoKey, (u32, std::sync::Arc<T>)>,
    history: &[std::sync::Arc<aero_style::FxHashSet<NodeId>>],
    cache: &mut aero_style::FxHashMap<NodeId, u8>,
) -> aero_style::FxHashMap<MemoKey, std::sync::Arc<T>> {
    let mut out = aero_style::FxHashMap::default();
    out.reserve(base.len().min(doc.len() * 2) + delta.len());
    for (key, (entry_epoch, val)) in delta {
        if doc.in_document(key.id)
            && is_entry_valid_at(doc, history, cache, key.id, *entry_epoch)
        {
            out.insert(*key, std::sync::Arc::clone(val));
        }
    }
    for (key, val) in base {
        if !delta.contains_key(key)
            && doc.in_document(key.id)
            && is_entry_valid_at(doc, history, cache, key.id, 0)
        {
            out.insert(*key, std::sync::Arc::clone(val));
        }
    }
    out
}

fn mark_used_images(
    items: &std::sync::Arc<[DisplayItem]>,
    shift: usize,
    used: &mut [bool],
    visited: &mut aero_style::FxHashSet<(usize, usize)>,
) {
    if items.is_empty() || !visited.insert((std::sync::Arc::as_ptr(items) as *const DisplayItem as usize, shift)) {
        return;
    }
    for item in items.iter() {
        match item {
            DisplayItem::Image { image, .. }
            | DisplayItem::MaskedColor { image, .. }
            | DisplayItem::BackgroundImage { image, .. } => {
                if let Some(slot) = used.get_mut(*image + shift) {
                    *slot = true;
                }
            }
            DisplayItem::Group {
                items: inner,
                image_shift,
                ..
            } => mark_used_images(inner, shift + *image_shift, used, visited),
            _ => {}
        }
    }
}

fn remap_image_slice(
    items: &std::sync::Arc<[DisplayItem]>,
    shift: usize,
    remap: &[Option<usize>],
    cache: &mut aero_style::FxHashMap<(usize, usize), std::sync::Arc<[DisplayItem]>>,
) -> std::sync::Arc<[DisplayItem]> {
    if items.is_empty() {
        return std::sync::Arc::clone(items);
    }
    let key = (std::sync::Arc::as_ptr(items) as *const DisplayItem as usize, shift);
    if let Some(cached) = cache.get(&key) {
        return std::sync::Arc::clone(cached);
    }
    let mut changed = false;
    let mut out: Option<Vec<DisplayItem>> = None;
    for (i, item) in items.iter().enumerate() {
        match item {
            DisplayItem::Image { image, .. }
            | DisplayItem::MaskedColor { image, .. }
            | DisplayItem::BackgroundImage { image, .. } => {
                let target = remap[*image + shift].expect("used image remapped");
                if target != *image {
                    let vec = out.get_or_insert_with(|| items[..i].to_vec());
                    let mut cloned = item.clone();
                    match &mut cloned {
                        DisplayItem::Image { image, .. }
                        | DisplayItem::MaskedColor { image, .. }
                        | DisplayItem::BackgroundImage { image, .. } => *image = target,
                        _ => unreachable!(),
                    }
                    vec.push(cloned);
                    changed = true;
                } else if let Some(vec) = out.as_mut() {
                    vec.push(item.clone());
                }
            }
            DisplayItem::Group {
                items: inner,
                dx,
                dy,
                anchor_shift,
                image_shift,
                open_sticky,
            } => {
                let next_inner = remap_image_slice(inner, shift + *image_shift, remap, cache);
                if *image_shift != 0 || !std::sync::Arc::ptr_eq(&next_inner, inner) {
                    let vec = out.get_or_insert_with(|| items[..i].to_vec());
                    vec.push(DisplayItem::Group {
                        items: next_inner,
                        dx: *dx,
                        dy: *dy,
                        anchor_shift: *anchor_shift,
                        image_shift: 0,
                        open_sticky: *open_sticky,
                    });
                    changed = true;
                } else if let Some(vec) = out.as_mut() {
                    vec.push(item.clone());
                }
            }
            _ => {
                if let Some(vec) = out.as_mut() {
                    vec.push(item.clone());
                }
            }
        }
    }
    let result = if changed {
        std::sync::Arc::from(out.expect("out populated when changed"))
    } else {
        std::sync::Arc::clone(items)
    };
    cache.insert(key, std::sync::Arc::clone(&result));
    result
}

/// Drops unreferenced images from `images` and remaps any `DisplayItem` image
/// indices inside `blocks` and `flex` so `LayoutMemo::images` stays bounded.
fn compact_memo_images(
    images: &mut Vec<std::sync::Arc<super::images::ImageData>>,
    blocks: &mut aero_style::FxHashMap<MemoKey, std::sync::Arc<MemoBlock>>,
    flex: &mut aero_style::FxHashMap<MemoKey, std::sync::Arc<MemoFlex>>,
) {
    if images.is_empty() {
        return;
    }
    let mut used = vec![false; images.len()];
    let mut visited = aero_style::FxHashSet::default();
    for entry in blocks.values() {
        mark_used_images(&entry.items, 0, &mut used, &mut visited);
        for (_, _, _, items) in &entry.chunks {
            mark_used_images(items, 0, &mut used, &mut visited);
        }
    }
    for entry in flex.values() {
        mark_used_images(&entry.items, 0, &mut used, &mut visited);
        for (_, _, _, items) in &entry.chunks {
            mark_used_images(items, 0, &mut used, &mut visited);
        }
    }
    let mut new_images: Vec<std::sync::Arc<super::images::ImageData>> = Vec::new();
    let mut by_ptr: aero_style::FxHashMap<usize, usize> = Default::default();
    let mut remap: Vec<Option<usize>> = vec![None; images.len()];
    for (old_idx, img) in images.iter().enumerate() {
        if !used[old_idx] {
            continue;
        }
        let ptr = std::sync::Arc::as_ptr(img) as usize;
        let new_idx = *by_ptr.entry(ptr).or_insert_with(|| {
            let idx = new_images.len();
            new_images.push(std::sync::Arc::clone(img));
            idx
        });
        remap[old_idx] = Some(new_idx);
    }
    if new_images.len() == images.len()
        && remap
            .iter()
            .enumerate()
            .all(|(i, mapped)| *mapped == Some(i))
    {
        return;
    }
    let mut remap_cache = aero_style::FxHashMap::default();
    for entry in blocks.values_mut() {
        let items = remap_image_slice(&entry.items, 0, &remap, &mut remap_cache);
        let mut changed = !std::sync::Arc::ptr_eq(&items, &entry.items);
        let mut chunks_out: Option<Vec<MemoChunk>> = None;
        for (i, (z, order, cb_order, chunk_items)) in entry.chunks.iter().enumerate() {
            let next = remap_image_slice(chunk_items, 0, &remap, &mut remap_cache);
            if !std::sync::Arc::ptr_eq(&next, chunk_items) {
                let vec = chunks_out.get_or_insert_with(|| entry.chunks[..i].to_vec());
                vec.push((*z, *order, *cb_order, next));
                changed = true;
            } else if let Some(vec) = chunks_out.as_mut() {
                vec.push((*z, *order, *cb_order, std::sync::Arc::clone(chunk_items)));
            }
        }
        if changed {
            *entry = std::sync::Arc::new(MemoBlock {
                items,
                out: entry.out,
                x: entry.x,
                y: entry.y,
                order: entry.order,
                anchor: entry.anchor,
                order_delta: entry.order_delta,
                anchor_delta: entry.anchor_delta,
                chunks: chunks_out.unwrap_or_else(|| entry.chunks.clone()),
            });
        }
    }
    for entry in flex.values_mut() {
        let items = remap_image_slice(&entry.items, 0, &remap, &mut remap_cache);
        let mut changed = !std::sync::Arc::ptr_eq(&items, &entry.items);
        let mut chunks_out: Option<Vec<MemoChunk>> = None;
        for (i, (z, order, cb_order, chunk_items)) in entry.chunks.iter().enumerate() {
            let next = remap_image_slice(chunk_items, 0, &remap, &mut remap_cache);
            if !std::sync::Arc::ptr_eq(&next, chunk_items) {
                let vec = chunks_out.get_or_insert_with(|| entry.chunks[..i].to_vec());
                vec.push((*z, *order, *cb_order, next));
                changed = true;
            } else if let Some(vec) = chunks_out.as_mut() {
                vec.push((*z, *order, *cb_order, std::sync::Arc::clone(chunk_items)));
            }
        }
        if changed {
            *entry = std::sync::Arc::new(MemoFlex {
                items,
                height: entry.height,
                baseline: entry.baseline,
                order_delta: entry.order_delta,
                anchor_delta: entry.anchor_delta,
                anchor: entry.anchor,
                order: entry.order,
                chunks: chunks_out.unwrap_or_else(|| entry.chunks.clone()),
            });
        }
    }
    *images = new_images;
}

/// Computes the connected `<canvas>` elements and their inclusive flat-tree and
/// DOM ancestors so `subtree_clean` only falls back to walking subtrees that
/// actually contain a `<canvas>`.
fn compute_canvas_sets(
    doc: &Document,
    memo: Option<&LayoutMemo>,
) -> (
    std::sync::Arc<aero_style::FxHashSet<NodeId>>,
    std::sync::Arc<aero_style::FxHashSet<NodeId>>,
) {
    if !doc.has_canvas_elements() {
        let empty = std::sync::Arc::new(aero_style::FxHashSet::default());
        return (std::sync::Arc::clone(&empty), empty);
    }
    if let Some(m) = memo
        && doc.version() == m.version
    {
        return (
            std::sync::Arc::clone(&m.canvas_nodes),
            std::sync::Arc::clone(&m.canvas_ancestors),
        );
    }
    let mut nodes = memo.map(|m| (*m.canvas_nodes).clone()).unwrap_or_default();
    nodes.retain(|&id| doc.in_document(id));
    let mut stack = vec![doc.root];
    while let Some(id) = stack.pop() {
        if let Some(e) = DomElement::new(doc, id) {
            if e.local_name() == "canvas" {
                nodes.insert(id);
            }
            if let Some(m) = memo
                && doc.subtree_generation(id) <= m.generation
                && m.styles.get(id, None).is_some()
            {
                continue;
            }
            if let Some(shadow) = doc.shadow_root(id) {
                stack.push(shadow);
            }
        }
        stack.extend(doc.children(id));
    }
    let mut ancestors = aero_style::FxHashSet::default();
    let flat = doc.has_shadow_trees();
    for &id in &nodes {
        let mut cur = Some(id);
        while let Some(n) = cur {
            if !ancestors.insert(n) {
                break;
            }
            cur = doc.shadow_including_parent(n);
        }
        if flat {
            let mut cur = Some(id);
            while let Some(n) = cur {
                ancestors.insert(n);
                cur = doc.flat_parent(n);
            }
        }
    }
    (std::sync::Arc::new(nodes), std::sync::Arc::new(ancestors))
}

/// A line of preserved white space as inline layout lays it out: without a
/// trailing carriage return, tabs expanded to the next multiple of 8 columns.
fn preserved_line(line: &str) -> std::borrow::Cow<'_, str> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if !line.contains('\t') {
        return line.into();
    }
    let mut expanded = String::new();
    let mut columns = 0;
    for c in line.chars() {
        if c == '\t' {
            let spaces = 8 - columns % 8;
            expanded.extend(std::iter::repeat_n(' ', spaces));
            columns += spaces;
        } else {
            expanded.push(c);
            columns += 1;
        }
    }
    expanded.into()
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    /// Layout caches must be invisible: nested flex/table/grid measuring passes,
    /// positioned descendants escaping to outer containing blocks and stacking
    /// contexts, and fixed boxes all give the same display list with and without them.
    #[test]
    fn cached_layout_matches_uncached() {
        let html = br#"<!doctype html><style>
            body { margin: 0; font: 14px/18px "DejaVu Sans" }
            .row { display: flex; gap: 4px } .col { display: flex; flex-direction: column }
            .grow { flex: 1 } .rel { position: relative } .z { position: relative; z-index: 2 }
            .abs { position: absolute; right: 0; top: 2px; width: 10px; height: 10px; background: red }
            .fix { position: fixed; left: 3px; bottom: 3px; width: 8px; height: 8px; background: blue }
            td { border: 1px solid; padding: 2px; vertical-align: middle }
            .grid { display: grid; grid-template-columns: 1fr auto }
            .t { transform: translateX(3px) }
        </style>
        <div class="row"><div class="col grow">
          <div class="row"><div class="grow rel">alpha <span class="abs"></span></div><div>beta beta</div></div>
          <table><tr><td><div class="z">one</div><span class="abs"></span></td><td>two words here</td></tr>
                 <tr><td colspan=2><div class="row"><div class="grow">x</div><div class="z t">y</div></div></td></tr></table>
          <div class="grid"><div class="rel">g1 <i class="abs"></i></div><div>g2</div><div class="fix"></div></div>
        </div><div class="col"><div class="z">side</div><div style="align-self: stretch" class="rel">s2<b class="abs"></b></div></div></div>
        <div class="row" style="align-items: stretch"><div class="col"><div class="row"><div class="z">deep</div><div class="grow">er</div></div></div></div>
        <div class="row"><div class="col" style="justify-content: flex-end">
            <table><tr><td><div class="z">moved</div><span class="abs"></span></td><td class="rel">cell<i class="abs"></i></td></tr></table>
          </div><div style="height: 120px; width: 30px">tall</div></div>
        <table><tr><td>first row</td></tr><tr><td class="rel">
          <table><tr><th class="rel">inner<b class="abs"></b></th><td><div class="z">z</div></td></tr></table>
        </td></tr></table>"#;
        let document = crate::parser::parse(html).unwrap();
        let run = |caching: bool| {
            LAYOUT_CACHING.with(|c| c.set(caching));
            let list = layout_viewport(&document, 400, 300).unwrap();
            LAYOUT_CACHING.with(|c| c.set(true));
            serde_json::to_string(&list.items).unwrap()
        };
        let (cached, uncached) = (run(true), run(false));
        assert!(cached.len() > 1000);
        assert_eq!(cached, uncached);
    }

    /// Positioned and z-indexed descendants of flex and grid items paint in the
    /// enclosing stacking context, not in the item's in-flow content: a later
    /// absolutely positioned sibling of the container (a hero image, say) must
    /// not cover them. `z-index` also applies to unpositioned flex and grid items.
    #[test]
    fn flex_and_grid_item_layers_paint_above_later_positioned_boxes() {
        let html = br#"<!doctype html><style>
            body { margin: 0; font: 14px/18px "DejaVu Sans" }
            .wrap { position: relative; height: 200px; overflow: hidden }
            .flex { display: flex; flex-direction: column; position: relative }
            .grid { display: grid; position: relative }
            .z { position: relative; z-index: 2 }
            .static-z { z-index: 3 }
            .cover { position: absolute; inset: 0; background: rgb(255, 0, 0) }
        </style>
        <div class="wrap"><div class="flex"><div class="z">flexpos</div><div class="static-z">flexstatic</div></div>
          <div class="cover"></div></div>
        <div class="wrap"><div class="grid"><div class="z">gridpos</div><div class="static-z">gridstatic</div></div>
          <div class="cover"></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        for caching in [true, false] {
            LAYOUT_CACHING.with(|c| c.set(caching));
            let list = layout_viewport(&document, 400, 500).unwrap();
            LAYOUT_CACHING.with(|c| c.set(true));
            let json = serde_json::to_string(&list.items).unwrap();
            let red = json.find("[255,0,0,255]").expect("cover painted");
            let red2 = json.rfind("[255,0,0,255]").unwrap();
            // Both covers are z-index auto, so every z-indexed layer paints after them.
            assert!(red < red2);
            for word in ["flexpos", "flexstatic", "gridpos", "gridstatic"] {
                let at = json.find(&format!("\"{word}\"")).expect(word);
                assert!(at > red2, "{word} paints above the covers");
            }
        }
    }

    #[test]
    fn fixed_boxes_inside_absolutely_positioned_boxes_are_laid_out() {
        // The absolutely positioned box is laid out when the initial
        // containing block's boxes are placed, and only then defers its fixed
        // descendant to that same frame (an app shell's fixed header).
        let html = br#"<!doctype html><style>
            body { margin: 0; font: 14px/18px "DejaVu Sans" }
            .app { position: absolute; inset: 0 }
            .bar { position: fixed; top: 10px; width: 100%; height: 20px; background: rgb(0, 0, 255) }
        </style>
        <div class="app"><div><div class="bar">fixedbar</div></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        for caching in [true, false] {
            LAYOUT_CACHING.with(|c| c.set(caching));
            let list = layout_viewport(&document, 400, 300).unwrap();
            LAYOUT_CACHING.with(|c| c.set(true));
            let json = serde_json::to_string(&list.items).unwrap();
            assert!(json.contains("[0,0,255,255]"), "bar painted");
            assert!(json.contains("\"fixedbar\""), "bar text painted");
        }
    }

    #[test]
    fn atomic_inline_percentage_heights_resolve_against_the_line_container() {
        // An inline-block (or image) inside an inline, in a block with a
        // definite height: height: 100% is that block's height (CSS 2 §10.5).
        let html = br#"<!doctype html><style>
            body { margin: 0 } .box { height: 160px; width: 300px }
            .fill { display: inline-block; width: 100%; height: 100%; background: rgb(0, 128, 0) }
        </style><div class="box"><span><span class="fill"></span></span></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 400, 300).unwrap();
        let json = serde_json::to_value(&list.items).unwrap();
        fn fill_height(value: &serde_json::Value) -> Option<f64> {
            match value {
                serde_json::Value::Object(map) => {
                    if map.get("color") == Some(&serde_json::json!([0, 128, 0, 255])) {
                        return map.get("rect")?.get("height")?.as_f64();
                    }
                    map.values().find_map(fill_height)
                }
                serde_json::Value::Array(items) => items.iter().find_map(fill_height),
                _ => None,
            }
        }
        assert_eq!(fill_height(&json), Some(160.));
    }

    #[test]
    fn spanning_items_size_flexible_tracks_under_max_content() {
        // A grid whose items span several fr columns has a max-content width
        // from those items (CSS Grid §11.7.1), so min-width: fit-content fills
        // the available width past a smaller max-width.
        let html = br#"<!doctype html><style>
            body { margin: 0 }
            .outer { display: grid; grid-template-columns: repeat(4, 1fr); width: 800px }
            .inner { grid-column: 1 / span 2; width: 100%; max-width: 300px; min-width: fit-content;
                     display: grid; grid-template-columns: repeat(4, 1fr); column-gap: 16px;
                     background: rgb(0, 128, 0) }
            .inner > div { grid-column: span 2 }
            .wide { display: inline-block; width: 500px; height: 10px }
        </style>
        <div class="outer"><div class="inner"><div><span class="wide"></span></div></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 1000, 300).unwrap();
        let json = serde_json::to_value(&list.items).unwrap();
        fn green_width(value: &serde_json::Value) -> Option<f64> {
            match value {
                serde_json::Value::Object(map) => {
                    if map.get("color") == Some(&serde_json::json!([0, 128, 0, 255])) {
                        return map.get("rect")?.get("width")?.as_f64();
                    }
                    map.values().find_map(green_width)
                }
                serde_json::Value::Array(items) => items.iter().find_map(green_width),
                _ => None,
            }
        }
        assert_eq!(green_width(&json), Some(400.));
    }

    #[test]
    fn replaced_elements_have_no_generated_content() {
        let html = br#"<!doctype html><style>body { margin: 0 }
            img { display: flex } img::after { content: "broken " attr(alt); background: rgb(0, 0, 255) }
            span::after { content: "x"; background: rgb(0, 128, 0) }</style>
            <img alt="A" width="20" height="10" src="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='20' height='10'/%3E"><span></span>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 400, 300).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(!json.contains("broken"), "{json}");
        assert!(json.contains(r#""color":[0,128,0,255]"#), "{json}");
    }

    #[test]
    fn grid_item_percentages_resolve_against_the_grid_area() {
        // A 600px column in an 800px grid: `margin: 0 10%` is 60px a side.
        let html = br#"<!doctype html><style>body { margin: 0 }
            .g { display: grid; width: 800px; grid-template-columns: 200px 600px }
            .i { grid-column: 2; margin: 0 10%; padding: 0 5%; height: 10px; background: rgb(0, 0, 255) }</style>
            <div class=g><div class=i></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 1000, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(
            json.contains(r#"{"Rect":{"rect":{"x":260.0,"y":0.0,"width":480.0,"height":10.0}"#),
            "{json}"
        );
    }

    #[test]
    fn inline_text_fields_sit_on_their_text_baseline() {
        // A tall field's baseline is its centered text's, so the line box
        // is no taller than the field (not its bottom edge plus the strut's descent).
        let html = br#"<!doctype html><style>body { margin: 0; font-size: 14px }
            input { height: 68px; font-size: 24px; padding: 0; border: 0 }</style>
            <div id=d><input></div><p style="margin: 0; height: 10px; background: rgb(0, 0, 255)"></p>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(
            json.contains(r#"{"Rect":{"rect":{"x":0.0,"y":68.0,"width":800.0,"height":10.0}"#),
            "{json}"
        );
    }

    #[test]
    fn range_inputs_paint_a_slider() {
        // Chrome's 129×16 slider: the thumb at the value's position, the
        // track filled in the accent color up to it; no text field.
        let html = br#"<!doctype html><body style="margin: 0"><input type=range value=0 min=0 max=10 style="margin: 0">"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(
            json.contains(r#"{"rect":{"x":0.0,"y":0.0,"width":16.0,"height":16.0},"radii":[[8.0,8.0],[8.0,8.0],[8.0,8.0],[8.0,8.0]],"color":[0,117,255,255]}"#),
            "{json}"
        );
        assert!(!json.contains(r#""color":[255,255,255,255]"#), "{json}");
    }

    #[test]
    fn progress_meter_and_color_controls_paint_their_values() {
        let html = br##"<!doctype html><body style="margin: 0; font-size: 16px">
            <progress value=30 max=100 style="display: block"></progress>
            <meter min=0 max=10 low=3 high=7 optimum=9 value=1 style="display: block">fallback</meter>
            <input type=color value="#00ff00" style="display: block">"##;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        // 30% of the 160px progress bar, in the accent color.
        assert!(
            json.contains(r#"{"x":0.0,"y":4.0,"width":48.0,"height":8.0}"#),
            "{json}"
        );
        // A low value with a high optimum is in the "even less good" (red) region.
        assert!(json.contains(r#""color":[216,59,1,255]"#), "{json}");
        assert!(!json.contains("fallback"), "{json}");
        // The color well's swatch.
        assert!(json.contains(r#""color":[0,255,0,255]"#), "{json}");
    }

    #[test]
    fn line_heights_below_the_font_size_shrink_the_line() {
        // An 80px font on a 19.6px line-height: the line is 19.6px (glyphs
        // overflow it), not the font's ascent.
        let html = br#"<!doctype html><body style="margin: 0"><div style="font: 80px/19.6px sans-serif">todos</div><p style="margin: 0; height: 10px; background: rgb(0, 0, 255)"></p>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(
            json.contains(
                r#"{"Rect":{"rect":{"x":0.0,"y":19.600000381469727,"width":800.0,"height":10.0}"#
            ),
            "{json}"
        );
    }

    #[test]
    fn margins_collapse_through_plain_inlines_around_blocks() {
        // A bare custom element around a block: the block's margins collapse
        // with its parent's and next sibling's (as in Chrome), not stack.
        let html = br#"<!doctype html><body style="margin: 0; font: 16px/20px sans-serif">
            <div style="background: rgb(0, 0, 255)"><x-root><section style="margin: 30px 0 40px">s</section></x-root>
            <footer style="margin-top: 65px">f</footer></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(
            json.contains(r#"{"Rect":{"rect":{"x":0.0,"y":30.0,"width":800.0,"height":105.0},"color":[0,0,255,255]}"#),
            "{json}"
        );
    }

    #[test]
    fn default_controls_paint_chromes_native_frame() {
        // The UA's 2px inset/outset frame takes layout room but paints as a
        // 1px rounded #767676 line; an author background paints the CSS border.
        let html = br#"<!doctype html><body style="margin: 0"><button>A</button> <button style="background: rgb(0, 0, 255)">B</button>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(
            json.contains(r#""outer_radii":[[2.0,2.0],[2.0,2.0],[2.0,2.0],[2.0,2.0]]"#),
            "{json}"
        );
        assert!(json.contains(r#""color":[118,118,118,255]"#), "{json}");
        // The styled button's outset border: lighter top, darker bottom.
        assert!(json.contains(r#""color":[59,59,59,255]"#), "{json}");
    }

    #[test]
    fn borders_of_different_colors_meet_at_mitered_corners() {
        // The classic CSS triangle: a colored top border between transparent
        // side borders narrows to a point.
        let html = br#"<!doctype html><body style="margin: 0"><div style="width: 0; height: 0;
            border-top: 20px solid rgb(0, 0, 0); border-left: 20px solid transparent; border-right: 20px solid transparent"></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 100, 50).unwrap();
        let image = super::super::raster::rasterize(&list, 50, 0.).unwrap();
        let dark = |x: u32, y: u32| image.get_pixel(x, y).0[0] < 64;
        assert!(
            dark(20, 1) && dark(2, 1) && dark(37, 1),
            "top row spans the width"
        );
        assert!(
            dark(20, 17) && !dark(10, 17) && !dark(30, 17),
            "it narrows to the middle"
        );
    }

    #[test]
    fn floats_that_do_not_fit_go_below_the_line_without_ending_it() {
        let html = br#"<!doctype html><body style="margin: 0; font: 16px sans-serif">
            <div style="width: 300px"><span style="display: inline-block; width: 200px; height: 10px"></span><div style="float: right; width: 120px; height: 30px; background: blue"></div> tail</div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let float = list
            .items
            .iter()
            .find_map(|i| match i {
                DisplayItem::Rect {
                    rect,
                    color: [0, 0, 255, 255],
                } => Some(*rect),
                _ => None,
            })
            .unwrap();
        let tail = list
            .items
            .iter()
            .find_map(|i| match i {
                DisplayItem::Text {
                    text, baseline, x, ..
                } if &**text == "tail" => Some((*x, *baseline)),
                _ => None,
            })
            .unwrap();
        // "tail" stays on the first line; the float starts below it, at the right.
        assert!(tail.0 > 200. && tail.1 < float.y, "{tail:?} {float:?}");
        assert_eq!(float.x, 180.);
    }

    #[test]
    fn floats_and_inline_abspos_stay_with_inline_content_before_blocks() {
        // With a block sibling after them, a float and an originally inline
        // absolutely positioned box still belong to the line before them.
        let html = br#"<!doctype html><body style="margin: 0; font: 16px sans-serif">
            <span style="display: inline-block; width: 100px; height: 20px"></span>
            <div id=f style="float: left; width: 50px; height: 20px; background: red"></div>
            <span style="position: absolute; top: 100px; display: inline-block; width: 10px; height: 10px; background: blue"></span>
            <div style="margin-top: 50px">block</div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let rect = |color: [u8; 4]| {
            list.items
                .iter()
                .find_map(|i| match i {
                    DisplayItem::Rect { rect, color: c } if *c == color => Some(*rect),
                    _ => None,
                })
                .unwrap()
        };
        let float = rect([255, 0, 0, 255]);
        assert_eq!(
            (float.x, float.y),
            (0., 0.),
            "float beside the line: {float:?}"
        );
        let abs = rect([0, 0, 255, 255]);
        assert!(
            abs.x > 100.,
            "static position after the line's content: {abs:?}"
        );
    }

    #[test]
    fn shrink_to_fit_widths_measure_transformed_text() {
        // Capitals are wider: measuring the untransformed text would make
        // the inline-block too narrow and wrap its last word.
        for transform in ["capitalize", "uppercase"] {
            let html = format!(
                r#"<!doctype html><a style="display: inline-block; text-transform: {transform}">add pane trend lines</a>"#
            );
            let document = crate::parser::parse(html.as_bytes()).unwrap();
            let list = layout_viewport(&document, 800, 600).unwrap();
            let baselines: Vec<f32> = list
                .items
                .iter()
                .filter_map(|i| match i {
                    DisplayItem::Text { baseline, .. } => Some(*baseline),
                    _ => None,
                })
                .collect();
            assert!(!baselines.is_empty());
            assert!(
                baselines.iter().all(|b| *b == baselines[0]),
                "{transform}: {baselines:?}"
            );
        }
    }

    #[test]
    fn transformed_content_is_clipped_in_viewport_space() {
        // A needle rotated about its foot, seen through an overflow: hidden
        // window: the part inside the window shows (including content at
        // negative local coordinates), nothing outside it.
        let html = br#"<!doctype html><body style="margin: 0"><div style="position: relative; width: 738px; height: 78px; margin: 40px 0 0 20px">
            <div style="position: absolute; left: 0; top: 33px; bottom: 0; right: 0; overflow: hidden">
            <div style="position: absolute; left: 363px; bottom: -88px; width: 4px; height: 400px; background: rgb(247, 148, 29);
            transform: rotate(-70deg); transform-origin: 2px 400px"></div></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 300).unwrap();
        let image = super::super::raster::rasterize(&list, 300, 0.).unwrap();
        let orange = |x: u32, y: u32| {
            let p = image.get_pixel(x, y).0;
            p[0] > 200 && p[1] > 100 && p[2] < 100
        };
        // On the needle's line inside the window (pivot 385,206; 70° left).
        assert!(orange(94, 100) || orange(93, 100) || orange(95, 100));
        // On the line but below the window.
        assert!(!orange(282, 168) && !orange(281, 168));
    }

    #[test]
    fn placeholders_take_their_placeholder_style() {
        // Page `::placeholder` rules color the text; without one the UA
        // gray applies, never the field's own color.
        let html = br#"<!doctype html><style>input { color: rgb(0, 0, 255) }
            .a::placeholder { color: rgb(0, 128, 0); font-size: 30px }
            .b::-webkit-input-placeholder { color: rgb(128, 0, 0) }</style>
            <input class=a placeholder=First><input placeholder=Second><input class=b placeholder=Third>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let items = serde_json::to_value(&list.items).unwrap();
        let text = |shown: &str| {
            items
                .as_array()
                .unwrap()
                .iter()
                .find_map(|item| {
                    let text = item.get("Text")?;
                    (text["text"] == shown).then(|| text.clone())
                })
                .unwrap()
        };
        let first = text("First");
        assert_eq!(first["color"], serde_json::json!([0, 128, 0, 255]));
        assert_eq!(first["size"], serde_json::json!(30.0));
        assert_eq!(
            text("Second")["color"],
            serde_json::json!([117, 117, 117, 255])
        );
        // Chrome's prefixed alias.
        assert_eq!(text("Third")["color"], serde_json::json!([128, 0, 0, 255]));
    }

    #[test]
    fn percentage_sized_replaced_elements_contribute_their_natural_width() {
        // `svg { width: 100% }` in a shrink-to-fit box: the percentage is
        // cyclic, so the box sizes to the natural width and the SVG fills it.
        let html = br#"<!doctype html><style>body { margin: 0 } svg { width: 100%; height: 100% }</style>
            <div style="display: inline-block"><svg viewBox="0 0 100 20" width="100" height="20"><rect width="100" height="20" fill="rgb(0, 0, 255)"/></svg></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(json.contains(r#""width":100.0,"height":20.0"#), "{json}");
    }

    #[test]
    fn button_text_collapses_white_space() {
        // Indented markup inside a button is one line (Chrome's UA sheet
        // gives buttons `white-space: normal`, unlike select and textarea).
        let html = b"<!doctype html><body style=margin:0><button>\n        Create\n      </button>";
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 800, 600).unwrap();
        let items = serde_json::to_value(&list.items).unwrap();
        let height = items
            .as_array()
            .unwrap()
            .iter()
            .find_map(|item| {
                let rect = item.get("RoundedRect")?;
                (rect["color"] == serde_json::json!([239, 239, 239, 255]))
                    .then(|| rect["rect"]["height"].as_f64().unwrap())
            })
            .unwrap_or_else(|| panic!("{items}"));
        assert!(height < 25., "{height}");
        assert!(items.to_string().contains(r#""text":"Create""#), "{items}");
    }

    #[test]
    fn absolute_boxes_with_auto_margins_center_between_their_insets() {
        let html = br#"<!doctype html><style>
            body { margin: 0 }
            .cb { position: relative; width: 600px; height: 400px }
            .h { position: absolute; left: 0; right: 0; top: 0; width: 200px; height: 10px;
                 margin: 0 auto; background: rgb(0, 128, 0) }
            .v { position: absolute; inset: 0; width: 100px; height: 100px; margin: auto;
                 background: rgb(0, 0, 255) }
        </style><div class="cb"><div class="h"></div><div class="v"></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 1000, 600).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        assert!(
            json.contains(
                r#"{"x":200.0,"y":0.0,"width":200.0,"height":10.0},"color":[0,128,0,255]"#
            ),
            "{json}"
        );
        assert!(
            json.contains(
                r#"{"x":250.0,"y":150.0,"width":100.0,"height":100.0},"color":[0,0,255,255]"#
            ),
            "{json}"
        );
    }

    #[test]
    fn line_clamp_keeps_lines_and_ends_the_last_in_an_ellipsis() {
        // `-webkit-line-clamp` on a vertical `-webkit-box` (YouTube's titles).
        let html = br#"<!doctype html><style>
            body { margin: 0; font: 16px/20px sans-serif }
            .t { display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2;
                 overflow: hidden; width: 200px }
            .after { height: 10px; background: rgb(0, 128, 0) }
        </style>
        <div class="t"><span>one two three four five six seven eight nine ten eleven twelve
        thirteen fourteen fifteen</span></div><div class="after"></div>
        <div class="t">short</div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 1000, 300).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        // Two 20px lines, then the next block.
        assert!(
            json.contains(r#""Rect":{"rect":{"x":0.0,"y":40.0"#),
            "{json}"
        );
        assert_eq!(json.matches(r#""text":"…""#).count(), 1);
        assert!(!json.contains("fifteen"));
        assert!(json.contains(r#""text":"short""#));
    }

    #[test]
    fn spanning_items_do_not_grow_fixed_tracks() {
        // Primer's `.Layout`: the main column spans a 0px track and a
        // minmax(0, fixed) track, neither intrinsic, so wide content overflows
        // the area instead of widening the tracks (CSS Grid §11.5.3).
        let html = br#"<!doctype html><style>
            body { margin: 0 }
            .layout { display: grid; grid-template-columns: auto 0 minmax(0, calc(100% - 216px));
                      gap: 16px; width: 800px }
            .side { grid-column: 1; width: 200px }
            .main { grid-column: 2 / span 2; min-width: 0; background: rgb(0, 128, 0) }
            .wide { display: inline-block; width: 2000px; height: 10px }
        </style>
        <div class="layout"><div class="side"></div><div class="main"><span class="wide"></span></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 1000, 300).unwrap();
        let json = serde_json::to_value(&list.items).unwrap();
        fn green_rect(value: &serde_json::Value) -> Option<(f64, f64)> {
            match value {
                serde_json::Value::Object(map) => {
                    if map.get("color") == Some(&serde_json::json!([0, 128, 0, 255])) {
                        let rect = map.get("rect")?;
                        return Some((rect.get("x")?.as_f64()?, rect.get("width")?.as_f64()?));
                    }
                    map.values().find_map(green_rect)
                }
                serde_json::Value::Array(items) => items.iter().find_map(green_rect),
                _ => None,
            }
        }
        // Column 1 is 200px; the last track grows from 0 into the free space
        // (800 - 200 - 2 * 16 = 568), and main covers it, a gap and the 0px track.
        assert_eq!(green_rect(&json), Some((216., 584.)));
    }

    #[test]
    fn the_document_scrolls_over_content_overflowing_the_root() {
        // html and body as tall as the viewport, content overflowing them:
        // the document still scrolls over all of it, except content that a
        // box clips and fixed boxes.
        let height = |css: &str| {
            let html = format!(
                "<!doctype html><style>html, body {{ height: 100%; margin: 0 }} {css}</style>\
                 <div style=\"height: 2000px\"></div><div id=fixed style=\"position: fixed; top: 0; height: 9000px\"></div>"
            );
            let document = crate::parser::parse(html.as_bytes()).unwrap();
            layout_viewport(&document, 400, 300).unwrap().content_height
        };
        assert_eq!(height(""), 2000.);
        assert_eq!(height("body { overflow: hidden }"), 300.);
    }

    #[test]
    fn column_flex_items_keep_their_content_height() {
        // `min-height: auto` is the content height for items that are not
        // scroll containers, so they overflow the fixed-height container
        // instead of shrinking; a scroll container item shrinks (Flexbox §4.5).
        let html = br#"<!doctype html><style>
            body { margin: 0 }
            .c { display: flex; flex-direction: column; height: 100px; overflow: auto }
            p { margin: 0; height: 60px }
        </style>
        <div class="c"><div><p></p></div><div style="overflow: hidden"><p></p></div>
        <div style="background: rgb(0, 128, 0); height: 10px"></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 400, 300).unwrap();
        let json = serde_json::to_value(&list.items).unwrap().to_string();
        // 60 (kept) + 30 (the scroll container takes the rest) + 10.
        assert!(
            json.contains(
                r#"{"x":0.0,"y":90.0,"width":400.0,"height":10.0},"color":[0,128,0,255]"#
            ),
            "{json}"
        );
    }

    #[test]
    fn column_flex_items_shrink_to_the_container_max_height() {
        // A dialog: max-height clamps the auto-height column container and its
        // scrolling body shrinks, keeping the footer inside (CSS Flexbox §9.2).
        let html = br#"<!doctype html><style>
            body { margin: 0 }
            .dialog { display: flex; flex-direction: column; max-height: 200px; width: 300px }
            .head, .foot { height: 40px; flex: none }
            .foot { background: rgb(0, 128, 0) }
            .body { overflow: auto }
            .tall { height: 400px }
        </style>
        <div class="dialog"><div class="head"></div><div class="body"><div class="tall"></div></div><div class="foot"></div></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 400, 300).unwrap();
        let json = serde_json::to_value(&list.items).unwrap();
        fn footer_y(value: &serde_json::Value) -> Option<f64> {
            match value {
                serde_json::Value::Object(map) => {
                    if map.get("color") == Some(&serde_json::json!([0, 128, 0, 255])) {
                        return map.get("rect")?.get("y")?.as_f64();
                    }
                    map.values().find_map(footer_y)
                }
                serde_json::Value::Array(items) => items.iter().find_map(footer_y),
                _ => None,
            }
        }
        assert_eq!(footer_y(&json), Some(160.));
    }

    /// Lays `document` out with `memo` and returns (items, boxes, recalls, memo).
    fn memo_layout(
        document: &Document,
        memo: Option<std::sync::Arc<LayoutMemo>>,
    ) -> (String, String, usize, std::sync::Arc<LayoutMemo>) {
        let device = Device {
            viewport_width: 400.,
            viewport_height: 300.,
            ..Device::default()
        };
        let styled = style_document(document, device).unwrap();
        let images = super::super::ImageCache::default();
        RECALLS.with(|r| r.set(0));
        let (list, _, kept, _) =
            layout_document_memo(document, &styled, 400, 300, &images, memo, true).unwrap();
        let boxes: Vec<String> = list
            .boxes
            .iter()
            .map(|b| format!("{:?}", b.metrics))
            .collect();
        (
            // A kept layout leaves its groups for observers to expand.
            serde_json::to_string(&flatten_kept_items(&list.items)).unwrap(),
            boxes.join("\n"),
            RECALLS.with(std::cell::Cell::get),
            std::sync::Arc::new(kept.expect("memo kept")),
        )
    }

    #[test]
    fn layout_memo_replays_unchanged_subtrees_and_matches_fresh_layout() {
        let html = r#"<style>
            body { margin: 0; font: 12px sans-serif }
            .row { display: flex; gap: 4px } .col { display: flex; flex-direction: column }
            .grow { flex: 1 } .rel { position: relative } .z { position: relative; z-index: 2 }
            .abs { position: absolute; right: 0; top: 2px; width: 10px; height: 10px; background: red }
            .grid { display: grid; grid-template-columns: 1fr auto }
            .big { font-size: 20px } .hide { display: none } .wide { width: 300px }
            li::before { content: counter(list-item) ". " }
        </style>
        <div class="row"><div class="col grow" id=a>
            <div class="row"><div class="grow rel" id=t>alpha <span class="abs"></span></div><div>beta beta</div></div>
            <p id=p>plain block <b>text</b> in flow</p>
            <div class="grid"><div class="rel" id=g>g1 <i class="abs"></i></div><div>g2</div></div>
          </div><div class="col" id=side><div class="z">side</div><ol id=list><li>one</li><li>two</li></ol></div></div>
        <section id=s><div>static one</div><div class="row"><div>static</div><div>two</div></div></section>"#;
        let mut document = crate::parser::parse(html.as_bytes()).unwrap();
        let fresh = |document: &Document| {
            let list = layout_viewport(document, 400, 300).unwrap();
            (
                serde_json::to_string(&list.items).unwrap(),
                list.boxes
                    .iter()
                    .map(|b| format!("{:?}", b.metrics))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        let (items, boxes, recalls, mut memo) = memo_layout(&document, None);
        assert_eq!(recalls, 0);
        assert_eq!((items, boxes), fresh(&document));
        // Nothing changed: the top-level results replay.
        let (items, boxes, recalls, next) = memo_layout(&document, Some(memo));
        assert!(recalls > 0);
        assert_eq!((items, boxes), fresh(&document));
        memo = next;
        let id = |document: &Document, name: &str| document.get_element_by_id(name).unwrap();
        type Mutation = fn(&mut Document, &dyn Fn(&Document, &str) -> NodeId);
        let mutations: [(&str, Mutation); 7] = [
            ("text", |d, id| {
                d.set_text_content(
                    id(d, "p"),
                    "changed text that wraps a lot more than before so the block grows taller",
                )
                .unwrap()
            }),
            ("class", |d, id| {
                d.set_attribute(id(d, "t"), "class", "grow rel big")
                    .unwrap()
            }),
            ("hide", |d, id| {
                d.set_attribute(id(d, "g"), "class", "rel hide").unwrap()
            }),
            ("width", |d, id| {
                d.set_attribute(id(d, "side"), "class", "col wide").unwrap()
            }),
            ("insert li", |d, id| {
                let list = id(d, "list");
                let li = d.create_element(html5ever::QualName::new(
                    None,
                    html5ever::ns!(html),
                    html5ever::local_name!("li"),
                ));
                let first = d.node(list).first_child;
                d.insert_before(list, li, first).unwrap();
            }),
            ("remove", |d, id| d.detach(id(d, "s")).unwrap()),
            ("style attr", |d, id| {
                d.set_attribute(id(d, "a"), "style", "padding: 7px")
                    .unwrap()
            }),
        ];
        for (name, mutate) in mutations {
            mutate(&mut document, &id);
            let (items, boxes, _, next) = memo_layout(&document, Some(memo));
            assert_eq!((items, boxes), fresh(&document), "after {name}");
            memo = next;
        }
    }

    #[test]
    fn grid_1fr_row_shrinks_overflow_auto_item_to_keep_footer_inside() {
        let html = br#"<!doctype html><style>
            body { margin: 0 }
            .grid { display: grid; width: 400px; height: 200px; grid-template-rows: auto 1fr auto; }
            .hdr { height: 40px; }
            .body { overflow-y: auto; }
            .tall { height: 600px; }
            .ftr { height: 50px; background: rgb(0, 128, 0); }
        </style><div class=grid>
            <div class=hdr></div>
            <div class=body><div class=tall></div></div>
            <div class=ftr></div>
        </div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 500, 500).unwrap();
        let body_id = document.get_element_by_id("body");
        let _ = body_id;
        let ftr = list
            .items
            .iter()
            .find_map(|item| match item {
                DisplayItem::Rect { rect, color } if *color == [0, 128, 0, 255] => Some(*rect),
                _ => None,
            })
            .expect("footer rect");
        assert_eq!(ftr.y, 150.0, "footer should sit at 200 - 50 = 150, got {ftr:?}");
        assert_eq!(ftr.height, 50.0);
    }

    #[test]
    fn blockified_table_wraps_table_internal_children_in_anonymous_table() {
        let html = br#"<!doctype html><style>
            body { margin: 0 }
            .grid { display: grid; grid-template-columns: 100px 1fr; width: 400px; }
            table.legend { display: inline; border-collapse: collapse; }
            table.legend td { padding: 0; }
        </style><div class=grid><div>plot</div><table class=legend><tr><td id=a>One</td><td id=b>Two</td></tr></table></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 500, 300).unwrap();
        let a_id = document.get_element_by_id("a").unwrap();
        let b_id = document.get_element_by_id("b").unwrap();
        let a = list.boxes.iter().find(|b| b.metrics.node == a_id).unwrap().metrics.border_box;
        let b = list.boxes.iter().find(|b| b.metrics.node == b_id).unwrap().metrics.border_box;
        assert!(
            (a.y - b.y).abs() < 0.5 && b.x > a.x + a.width - 0.5,
            "cells should lay out horizontally in one row: a={a:?}, b={b:?}"
        );
    }

    #[test]
    fn checkbox_with_appearance_none_renders_after_pseudo_element() {
        let html = r#"<!doctype html><style>
            body { margin: 0 }
            input { display: inline-block; appearance: none; width: 1em; height: 1em; border: none; background: none; }
            input::after { content: "▶"; display: inline-block; }
        </style><input type=checkbox>"#
            .as_bytes();
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 200, 100).unwrap();
        let has_arrow = list.items.iter().any(|item| match item {
            DisplayItem::Text { text, .. } => text.contains('▶'),
            _ => false,
        });
        assert!(has_arrow, "expected ::after arrow on appearance:none checkbox");
    }

    #[test]
    fn rtl_bidi_keeps_percent_attached_to_number() {
        let html = br#"<!doctype html><style>
            body { margin: 0 }
            .rtl { direction: rtl; text-align: left; }
        </style><div class=rtl>7.36 (4.6%)</div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = layout_viewport(&document, 300, 100).unwrap();
        let texts: Vec<&str> = list
            .items
            .iter()
            .filter_map(|item| match item {
                DisplayItem::Text { text, .. } => Some(&**text),
                _ => None,
            })
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("4.6%")),
            "expected '4.6%' to stay together in RTL, got {texts:?}"
        );
    }

    #[test]
    fn layout_memo_persists_descendants_across_sections_and_scopes_canvas() {
        let mut html = String::from(
            r#"<!doctype html><style>
                body { margin: 0; font: 12px sans-serif }
                .sec { padding: 4px }
                .item { padding: 2px; border: 1px solid #ccc }
                .hot { color: red }
            </style><section class=sec id=sec_a>"#,
        );
        for i in 0..20 {
            html.push_str(&format!("<div class=item id=a{i}>item a{i}</div>"));
        }
        html.push_str("</section><section class=sec id=sec_b>");
        for i in 0..20 {
            html.push_str(&format!("<div class=item id=b{i}>item b{i}</div>"));
        }
        html.push_str("</section><section class=sec id=sec_c><canvas width=40 height=20></canvas></section>");

        let mut document = crate::parser::parse(html.as_bytes()).unwrap();
        let fresh = |document: &Document| {
            let list = layout_viewport(document, 400, 300).unwrap();
            (
                serde_json::to_string(&list.items).unwrap(),
                list.boxes
                    .iter()
                    .map(|b| format!("{:?}", b.metrics))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };

        // Frame 1: initial layout populates memo for sec_a, a0..a19, sec_b, b0..b19.
        let (items, boxes, recalls, memo1) = memo_layout(&document, None);
        assert_eq!(recalls, 0);
        assert_eq!((items, boxes), fresh(&document));

        // Frame 2: mutate a0 inside sec_a. sec_b hits memo as a whole, while
        // sec_c contains a <canvas> and still does not prevent sec_b/a1..a19 from recalling.
        let a0 = document.get_element_by_id("a0").unwrap();
        document.set_attribute(a0, "class", "item hot").unwrap();
        let (items, boxes, recalls, memo2) = memo_layout(&document, Some(memo1));
        assert!(recalls >= 19, "expected sec_b and a1..a19 to recall, got {recalls}");
        assert_eq!((items, boxes), fresh(&document));

        // Frame 3: move edit to b0 inside sec_b. Because memo2 carried forward
        // b1..b19 from memo1 when sec_b was recalled on Frame 2, b1..b19 MUST hit!
        let b0 = document.get_element_by_id("b0").unwrap();
        document.set_attribute(b0, "class", "item hot").unwrap();
        let (items, boxes, recalls, _memo3) = memo_layout(&document, Some(memo2));
        assert!(
            recalls >= 19,
            "expected sec_a and carried-forward b1..b19 to recall, got {recalls}"
        );
        assert_eq!((items, boxes), fresh(&document));
    }
}
