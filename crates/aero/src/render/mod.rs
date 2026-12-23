//! HTML-to-pixels path driven by computed CSS styles. Layout and display
//! commands are independent of GPUI.
//!
//! Supported (M2): block flow with the CSS 2 box model (margins incl. auto
//! centering and vertical collapsing, borders, padding, width/height with
//! min/max and box-sizing), inline text with wrapping, white-space,
//! text-align/indent, line-height, font family/size/weight/style, colors,
//! backgrounds, text decorations, list markers, relative positioning,
//! overflow clipping and visibility. Floats, absolute positioning, tables,
//! flex and grid currently lay out as ordinary blocks.
use crate::dom::NodeId;
pub use crate::dom::ScrollOffsets;
use aero_style::{ComputedStyle, FontFamily, FontStyle};
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// A `position: sticky` box and what constrains its shift (CSS Position §3.4).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StickyBox {
    /// Border box.
    pub rect: Rect,
    /// Margins (top, right, bottom, left), kept inside the containing block.
    pub margin: [f32; 4],
    /// `top` and `bottom` insets: distances from the viewport edges.
    pub top: Option<f32>,
    pub bottom: Option<f32>,
    /// `left` and `right` as viewport x bounds of the border box. The page
    /// never scrolls horizontally, so layout resolves them against its
    /// viewport width.
    pub min_x: Option<f32>,
    pub max_x: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    fn intersect(self, o: Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let right = (self.x + self.width).min(o.x + o.width);
        let bottom = (self.y + self.height).min(o.y + o.height);
        Rect {
            x,
            y,
            width: (right - x).max(0.),
            height: (bottom - y).max(0.),
        }
    }
}

/// Font faces: the bundled DejaVu faces (see assets/fonts/LICENSE-DejaVu.txt) or a
/// web font registered for the current document (`@font-face`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Face {
    Sans,
    SansBold,
    SansItalic,
    SansBoldItalic,
    Serif,
    SerifBold,
    SerifItalic,
    SerifBoldItalic,
    Mono,
    MonoBold,
    MonoItalic,
    MonoBoldItalic,
    /// A registered web font (font registry id).
    Web(u16),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Sans,
    Serif,
    Mono,
}

impl Face {
    fn new(family: Family, bold: bool, italic: bool) -> Self {
        use Face::*;
        match (family, bold, italic) {
            (Family::Sans, false, false) => Sans,
            (Family::Sans, true, false) => SansBold,
            (Family::Sans, false, true) => SansItalic,
            (Family::Sans, true, true) => SansBoldItalic,
            (Family::Serif, false, false) => Serif,
            (Family::Serif, true, false) => SerifBold,
            (Family::Serif, false, true) => SerifItalic,
            (Family::Serif, true, true) => SerifBoldItalic,
            (Family::Mono, false, false) => Mono,
            (Family::Mono, true, false) => MonoBold,
            (Family::Mono, false, true) => MonoItalic,
            (Family::Mono, true, true) => MonoBoldItalic,
        }
    }

    /// Picks the first family in the list that maps to a bundled face.
    /// The font registry id of this face.
    pub fn font_id(self) -> text::FontId {
        match self {
            Face::Sans => 0,
            Face::SansBold => 1,
            Face::SansItalic => 2,
            Face::SansBoldItalic => 3,
            Face::Serif => 4,
            Face::SerifBold => 5,
            Face::SerifItalic => 6,
            Face::SerifBoldItalic => 7,
            Face::Mono => 8,
            Face::MonoBold => 9,
            Face::MonoItalic => 10,
            Face::MonoBoldItalic => 11,
            Face::Web(id) => id,
        }
    }

    pub fn is_serif(self) -> bool {
        matches!(
            self,
            Face::Serif | Face::SerifBold | Face::SerifItalic | Face::SerifBoldItalic
        )
    }

    pub fn for_style(style: &ComputedStyle) -> Self {
        type Key = (usize, u16, bool, u64);
        type Cache = aero_style::FxHashMap<Key, (Arc<[FontFamily]>, Face)>;
        thread_local! {
            /// Faces by (family list, weight, italic, web font generation). Values keep the
            /// family list alive so its address cannot be reused by another list.
            static CACHE: std::cell::RefCell<Cache> = std::cell::RefCell::new(Cache::default());
            /// The last lookup: consecutive words of a run share their style. The key's
            /// family list is alive in `CACHE` while it is set (cleared with it).
            static LAST: std::cell::Cell<Option<(Key, Face)>> = const { std::cell::Cell::new(None) };
        }
        let italic = style.font_style != FontStyle::Normal;
        let key = (
            Arc::as_ptr(&style.font_family) as *const FontFamily as usize,
            style.font_weight,
            italic,
            text::web_faces_generation(),
        );
        if let Some((last, face)) = LAST.get()
            && last == key
        {
            return face;
        }
        if let Some(face) = CACHE.with(|c| c.borrow().get(&key).map(|v| v.1)) {
            LAST.set(Some((key, face)));
            return face;
        }
        let face = Self::resolve(style);
        CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() > 4096 {
                c.clear();
            }
            c.insert(key, (style.font_family.clone(), face));
        });
        LAST.set(Some((key, face)));
        face
    }

    fn resolve(style: &ComputedStyle) -> Self {
        // The first family in list order with a web font or an installed font
        // (CSS Fonts §5); generic families use their default installed fonts.
        let italic = style.font_style != FontStyle::Normal;
        let weight = style.font_weight;
        let installed = |names: &[&str]| {
            names
                .iter()
                .find_map(|name| text::system_face(name, weight, italic))
        };
        for family in style.font_family.iter() {
            let generic = match family {
                FontFamily::Named(name) => {
                    if let Some(id) = text::web_face(name, weight, italic)
                        .or_else(|| text::system_face(name, weight, italic))
                        .or_else(|| installed(metric_aliases(name)))
                    {
                        return Face::Web(id);
                    }
                    continue;
                }
                FontFamily::Serif | FontFamily::Cursive | FontFamily::Fantasy => "serif",
                FontFamily::SansSerif => "sans-serif",
                FontFamily::SystemUi => "system-ui",
                FontFamily::Monospace => "monospace",
            };
            if let Some(id) = installed(text::generic_families(generic)) {
                return Face::Web(id);
            }
            break;
        }
        // No installed match before the first generic family (or system fonts are off):
        // the bundled face for the family list, or the default (serif) font.
        if !style
            .font_family
            .iter()
            .any(|f| !matches!(f, FontFamily::Named(_)))
            && let Some(id) = installed(text::generic_families("serif"))
        {
            return Face::Web(id);
        }
        let family = style
            .font_family
            .iter()
            .find_map(|f| match f {
                FontFamily::Serif => Some(Family::Serif),
                FontFamily::SansSerif | FontFamily::SystemUi => Some(Family::Sans),
                FontFamily::Monospace => Some(Family::Mono),
                FontFamily::Cursive | FontFamily::Fantasy => Some(Family::Serif),
                FontFamily::Named(name) => {
                    let n = name.to_ascii_lowercase();
                    if n.contains("mono") || n.contains("courier") || n.contains("consolas") {
                        Some(Family::Mono)
                    } else if n.contains("sans")
                        || [
                            "arial",
                            "helvetica",
                            "verdana",
                            "roboto",
                            "segoe ui",
                            "tahoma",
                        ]
                        .iter()
                        .any(|s| n.contains(s))
                    {
                        Some(Family::Sans)
                    } else if n.contains("serif")
                        || ["times", "georgia", "garamond", "cambria"]
                            .iter()
                            .any(|s| n.contains(s))
                    {
                        Some(Family::Serif)
                    } else {
                        None
                    }
                }
            })
            .unwrap_or(Family::Serif);
        Face::new(
            family,
            style.is_bold(),
            style.font_style != FontStyle::Normal,
        )
    }

    /// (ascent, descent) in px, both positive.
    fn metrics(self, size: f32) -> (f32, f32) {
        text::font(self.font_id()).line_metrics(size)
    }

    fn normal_line_height(self, size: f32) -> f32 {
        text::font(self.font_id()).normal_line_height(size)
    }

    fn x_height(self, size: f32) -> f32 {
        text::font(self.font_id()).x_height(size)
    }

    /// The (ascent, descent) of an inline box whose text has `line_height`: the font's
    /// ascent and descent plus half-leading, split as Blink splits it (the ascent side
    /// takes the floor of the half-leading, the descent side the rest), so line boxes
    /// and `vertical-align` round like Chrome's.
    fn leaded_metrics(self, size: f32, line_height: f32) -> (f32, f32) {
        let (ascent, descent) = self.metrics(size);
        let above = ascent + ((line_height - (ascent + descent)) / 2.).floor();
        (above, line_height - above)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DisplayItem {
    /// Layout-internal CSSOM record, stripped before painting or IPC.
    BoxFragment {
        metrics: BoxMetrics,
    },
    Rect {
        rect: Rect,
        color: [u8; 4],
    },
    Text {
        node: NodeId,
        x: f32,
        baseline: f32,
        text: std::sync::Arc<str>,
        size: f32,
        face: Face,
        color: [u8; 4],
        href: Option<std::sync::Arc<str>>,
        /// Extra advance after each character (`letter-spacing`).
        #[serde(default)]
        letter_spacing: f32,
    },
    /// Intersects the clip with `rect` (and optional corner `radii` for TL, TR, BR, BL)
    /// until the matching `PopClip`.
    PushClip {
        rect: Rect,
        #[serde(default)]
        radii: [(f32, f32); 4],
    },
    PopClip,
    /// Paints following items into a group composited with `opacity` at `PopOpacity`.
    PushOpacity {
        opacity: f32,
    },
    PopOpacity,
    /// Paints following items into a layer composited through the 2D affine `matrix`
    /// (`[a, b, c, d, e, f]`, document coordinates) at `PopTransform`.
    PushTransform {
        matrix: [f32; 6],
    },
    PopTransform,
    /// Paints following items into a layer that `filters` process at `PopFilter`.
    PushFilter {
        filters: Vec<FilterOp>,
    },
    PopFilter,
    /// Radii are (horizontal, vertical) for the TL, TR, BR, BL corners.
    /// A convex quadrilateral filled with `color` (a mitered border side):
    /// `points` are relative to `rect`'s origin, and `rect` bounds them.
    Quad {
        rect: Rect,
        points: [(f32, f32); 4],
        color: [u8; 4],
    },
    RoundedRect {
        rect: Rect,
        radii: [(f32, f32); 4],
        color: [u8; 4],
    },
    /// The area between two rounded rectangles (a border with radii).
    RoundedBorder {
        outer: Rect,
        outer_radii: [(f32, f32); 4],
        inner: Rect,
        inner_radii: [(f32, f32); 4],
        color: [u8; 4],
    },
    BoxShadow {
        /// The border box casting the shadow.
        rect: Rect,
        radii: [(f32, f32); 4],
        offset: (f32, f32),
        blur: f32,
        spread: f32,
        color: [u8; 4],
        inset: bool,
    },
    /// Following items belong to the `position: sticky` box `sticky`; at
    /// raster time they shift with the scroll offset so the box keeps its inset
    /// distances from the viewport edges while staying inside `container` (the
    /// containing block's content box).
    PushSticky {
        sticky: StickyBox,
        container: Option<Rect>,
    },
    PopSticky,
    /// Following items belong to a `position: fixed` box: they stay put in the viewport
    /// as the page scrolls. Closed by `PopSticky`.
    PushFixed,
    /// Following items are the content of the scroll container `node`: they
    /// paint moved up and left by its scroll position (`ScrollOffsets`) until
    /// the matching `PopScroll`.
    PushScroll {
        node: NodeId,
    },
    PopScroll,
    /// Layout-internal marker of an absolutely positioned box's static position;
    /// it moves with its surrounding items and is removed before the list is returned.
    Anchor {
        id: u32,
        x: f32,
        y: f32,
    },
    /// An invisible pointer target: `node` (an element, or a text node for text
    /// fragments) occupies `rect`. Later regions are on top; see `DisplayList::node_at`.
    HitRegion {
        rect: Rect,
        node: NodeId,
    },
    /// A decoded image (index into `DisplayList::images`) scaled into `rect`.
    Image {
        rect: Rect,
        image: usize,
    },
    /// `color` painted through the alpha of a tiled mask image (CSS `mask-image`).
    MaskedColor {
        rect: Rect,
        image: usize,
        origin: (f32, f32),
        tile: (f32, f32),
        repeat: (bool, bool),
        color: [u8; 4],
    },
    /// A CSS background image: tiles of `tile` size starting at `origin`, painted inside `rect`.
    BackgroundImage {
        rect: Rect,
        radii: [(f32, f32); 4],
        image: usize,
        origin: (f32, f32),
        tile: (f32, f32),
        repeat: (bool, bool),
    },
    LinearGradient {
        rect: Rect,
        radii: [(f32, f32); 4],
        /// Unit vector of the gradient line.
        direction: (f32, f32),
        /// Stop offsets along the gradient line in 0..1 (may exceed for repeating).
        stops: Vec<(f32, [u8; 4])>,
        repeating: bool,
    },
    /// Layout-internal: a shared run of items (a cached formatting root's layout)
    /// placed `dx`, `dy` from where it was laid out, with its anchor ids shifted by
    /// `anchor_shift` and its image indices by `image_shift` (items kept from an
    /// earlier layout index that layout's image list). Layout flattens groups
    /// before it returns a display list, so painting, hit testing and IPC never
    /// see one.
    #[doc(hidden)]
    #[serde(skip)]
    Group {
        items: std::sync::Arc<[DisplayItem]>,
        dx: f32,
        dy: f32,
        anchor_shift: u32,
        image_shift: usize,
        /// Some item inside is a `PushSticky` that has no container yet.
        open_sticky: bool,
    },
}

/// A CSS filter operation with resolved values (Filter Effects §6).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum FilterOp {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    DropShadow {
        dx: f32,
        dy: f32,
        blur: f32,
        color: [u8; 4],
    },
}

/// Resolves a text-node hit target to its nearest owning element, if any.
#[inline]
pub(crate) fn resolve_hit_node(doc: &crate::dom::Document, node: NodeId) -> NodeId {
    let mut current = node;
    while let Some(entry) = doc.get(current) {
        if matches!(entry.kind, crate::dom::NodeKind::Element(_)) {
            return current;
        }
        let Some(parent) = entry.parent else {
            break;
        };
        current = parent;
    }
    node
}

/// Native input targets elements: each hit region of a text fragment names
/// its element instead, so replacing a button's text does not invalidate
/// queued input against the same still-connected element.
pub(crate) fn resolve_hit_regions(doc: &crate::dom::Document, items: &mut [DisplayItem]) {
    for item in items {
        if let DisplayItem::HitRegion { node, .. } = item {
            *node = resolve_hit_node(doc, *node);
        }
    }
}

/// The paintable list of a layout kept for the next one (whose items still
/// hold kept groups, see `layout_document_memo`), for `doc` as laid out.
#[cfg(feature = "script")]
pub(crate) fn flatten_kept_list(doc: &crate::dom::Document, list: &DisplayList) -> DisplayList {
    let items = layout::flatten_kept_items_for_paint(doc, &list.items);
    DisplayList {
        items,
        boxes: Vec::new(),
        content_height: list.content_height,
        width: list.width,
        images: list.images.clone(),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DisplayList {
    pub items: Vec<DisplayItem>,
    /// Renderer-local used box metrics, excluded from display-list transport.
    #[serde(skip)]
    pub boxes: Vec<BoxFragment>,
    pub content_height: f32,
    pub width: u32,
    /// Pixel data for `DisplayItem::Image`; stays in the renderer process.
    #[serde(skip)]
    pub images: Vec<std::sync::Arc<images::ImageData>>,
}

impl DisplayList {
    /// The content box of `node`'s first box fragment, in document
    /// coordinates (lists that kept their box metrics).
    pub fn content_box(&self, node: NodeId) -> Option<Rect> {
        self.boxes
            .iter()
            .find(|fragment| fragment.metrics.node == node && fragment.metrics.pseudo.is_none())
            .map(|fragment| fragment.metrics.content_box())
    }

    /// A paint-only copy drawn `scale` times larger (page zoom and device
    /// pixels): every length, font size and offset is multiplied, so the
    /// rasterizer draws text and edges sharply at the larger size.
    pub fn scaled(&self, scale: f32) -> DisplayList {
        let s = scale;
        let rect = |r: Rect| Rect {
            x: r.x * s,
            y: r.y * s,
            width: r.width * s,
            height: r.height * s,
        };
        let radii = |r: [(f32, f32); 4]| r.map(|(x, y)| (x * s, y * s));
        let pair = |(x, y): (f32, f32)| (x * s, y * s);
        let items = self
            .items
            .iter()
            .map(|item| match item.clone() {
                DisplayItem::Rect { rect: r, color } => DisplayItem::Rect {
                    rect: rect(r),
                    color,
                },
                DisplayItem::Text {
                    node,
                    x,
                    baseline,
                    text,
                    size,
                    face,
                    color,
                    href,
                    letter_spacing,
                } => DisplayItem::Text {
                    node,
                    x: x * s,
                    baseline: baseline * s,
                    text,
                    size: size * s,
                    face,
                    color,
                    href,
                    letter_spacing: letter_spacing * s,
                },
                DisplayItem::PushClip { rect: r, radii: rr } => DisplayItem::PushClip {
                    rect: rect(r),
                    radii: radii(rr),
                },
                DisplayItem::PushTransform {
                    matrix: [a, b, c, d, e, f],
                } => {
                    // S · M · S⁻¹: the linear part is unchanged.
                    DisplayItem::PushTransform {
                        matrix: [a, b, c, d, e * s, f * s],
                    }
                }
                DisplayItem::PushFilter { filters } => DisplayItem::PushFilter {
                    filters: filters
                        .into_iter()
                        .map(|filter| match filter {
                            FilterOp::Blur(radius) => FilterOp::Blur(radius * s),
                            FilterOp::DropShadow {
                                dx,
                                dy,
                                blur,
                                color,
                            } => FilterOp::DropShadow {
                                dx: dx * s,
                                dy: dy * s,
                                blur: blur * s,
                                color,
                            },
                            other => other,
                        })
                        .collect(),
                },
                DisplayItem::Quad {
                    rect: r,
                    points,
                    color,
                } => DisplayItem::Quad {
                    rect: rect(r),
                    points: points.map(pair),
                    color,
                },
                DisplayItem::RoundedRect {
                    rect: r,
                    radii: corners,
                    color,
                } => DisplayItem::RoundedRect {
                    rect: rect(r),
                    radii: radii(corners),
                    color,
                },
                DisplayItem::RoundedBorder {
                    outer,
                    outer_radii,
                    inner,
                    inner_radii,
                    color,
                } => DisplayItem::RoundedBorder {
                    outer: rect(outer),
                    outer_radii: radii(outer_radii),
                    inner: rect(inner),
                    inner_radii: radii(inner_radii),
                    color,
                },
                DisplayItem::BoxShadow {
                    rect: r,
                    radii: corners,
                    offset,
                    blur,
                    spread,
                    color,
                    inset,
                } => DisplayItem::BoxShadow {
                    rect: rect(r),
                    radii: radii(corners),
                    offset: pair(offset),
                    blur: blur * s,
                    spread: spread * s,
                    color,
                    inset,
                },
                DisplayItem::PushSticky { sticky, container } => DisplayItem::PushSticky {
                    sticky: StickyBox {
                        rect: rect(sticky.rect),
                        margin: sticky.margin.map(|m| m * s),
                        top: sticky.top.map(|v| v * s),
                        bottom: sticky.bottom.map(|v| v * s),
                        min_x: sticky.min_x.map(|v| v * s),
                        max_x: sticky.max_x.map(|v| v * s),
                    },
                    container: container.map(rect),
                },
                DisplayItem::Anchor { id, x, y } => DisplayItem::Anchor {
                    id,
                    x: x * s,
                    y: y * s,
                },
                DisplayItem::HitRegion { rect: r, node } => DisplayItem::HitRegion {
                    rect: rect(r),
                    node,
                },
                DisplayItem::Image { rect: r, image } => DisplayItem::Image {
                    rect: rect(r),
                    image,
                },
                DisplayItem::MaskedColor {
                    rect: r,
                    image,
                    origin,
                    tile,
                    repeat,
                    color,
                } => DisplayItem::MaskedColor {
                    rect: rect(r),
                    image,
                    origin: pair(origin),
                    tile: pair(tile),
                    repeat,
                    color,
                },
                DisplayItem::BackgroundImage {
                    rect: r,
                    radii: corners,
                    image,
                    origin,
                    tile,
                    repeat,
                } => DisplayItem::BackgroundImage {
                    rect: rect(r),
                    radii: radii(corners),
                    image,
                    origin: pair(origin),
                    tile: pair(tile),
                    repeat,
                },
                DisplayItem::LinearGradient {
                    rect: r,
                    radii: corners,
                    direction,
                    stops,
                    repeating,
                } => DisplayItem::LinearGradient {
                    rect: rect(r),
                    radii: corners.map(|(x, y)| (x * s, y * s)),
                    direction,
                    stops,
                    repeating,
                },
                other @ (DisplayItem::BoxFragment { .. }
                | DisplayItem::PopClip
                | DisplayItem::PushOpacity { .. }
                | DisplayItem::PopOpacity
                | DisplayItem::PopTransform
                | DisplayItem::PopFilter
                | DisplayItem::PopSticky
                | DisplayItem::PushFixed
                | DisplayItem::PushScroll { .. }
                | DisplayItem::PopScroll
                | DisplayItem::Group { .. }) => other,
            })
            .collect();
        DisplayList {
            items,
            boxes: Vec::new(),
            content_height: self.content_height * s,
            width: (self.width as f32 * s).round() as u32,
            images: self.images.clone(),
        }
    }

    /// A paint-only copy (no box metrics), sharing the decoded images.
    pub fn paint_copy(&self) -> DisplayList {
        DisplayList {
            items: self.items.clone(),
            boxes: Vec::new(),
            content_height: self.content_height,
            width: self.width,
            images: self.images.clone(),
        }
    }

    /// Paints `child`, another document's list (the document of the iframe
    /// `frame`), into the box `content` of this list's document: translated
    /// to its origin and clipped to its size, right after the iframe's own
    /// paint (inside its transforms, clips and opacity; on top when the
    /// iframe has no hit region). The child's hit regions are left out,
    /// since its nodes belong to another document.
    pub fn embed(&mut self, frame: NodeId, child: &DisplayList, content: Rect) {
        let base = self.images.len();
        self.images.extend(child.images.iter().cloned());
        let mut items = Vec::with_capacity(child.items.len() + 4);
        items.push(DisplayItem::PushTransform {
            matrix: [1., 0., 0., 1., content.x, content.y],
        });
        items.push(DisplayItem::PushClip {
            rect: Rect {
                x: 0.,
                y: 0.,
                width: content.width,
                height: content.height,
            },
            radii: [(0., 0.); 4],
        });
        for item in &child.items {
            let mut item = item.clone();
            match &mut item {
                // Scroll positions are keyed by node, and these nodes belong to
                // another document: frames paint unscrolled for now.
                DisplayItem::HitRegion { .. }
                | DisplayItem::BoxFragment { .. }
                | DisplayItem::PushScroll { .. }
                | DisplayItem::PopScroll => continue,
                DisplayItem::Image { image, .. }
                | DisplayItem::MaskedColor { image, .. }
                | DisplayItem::BackgroundImage { image, .. } => *image += base,
                _ => {}
            }
            items.push(item);
        }
        items.push(DisplayItem::PopClip);
        items.push(DisplayItem::PopTransform);
        let at = self
            .items
            .iter()
            .position(|item| matches!(item, DisplayItem::HitRegion { node, .. } if *node == frame))
            .map_or(self.items.len(), |index| index + 1);
        self.items.splice(at..at, items);
    }

    /// Paints the overlay scrollbar thumbs `thumbs` gives for each scroll
    /// container (rects in document coordinates) over its content: inside its
    /// clip, but not moved by its own scroll position.
    pub fn add_scrollbars(&mut self, mut thumbs: impl FnMut(NodeId) -> Vec<Rect>) {
        const THUMB: [u8; 4] = [128, 128, 128, 170];
        if !self
            .items
            .iter()
            .any(|item| matches!(item, DisplayItem::PushScroll { .. }))
        {
            return;
        }
        let mut items = Vec::with_capacity(self.items.len() + 8);
        let mut open = Vec::new();
        // Positioned descendants repeat their container's scroll group; its
        // thumbs paint once, after its in-flow content.
        let mut painted = aero_style::FxHashSet::default();
        for item in std::mem::take(&mut self.items) {
            let closed = match item {
                DisplayItem::PushScroll { node } => {
                    open.push(node);
                    None
                }
                DisplayItem::PopScroll => open.pop(),
                _ => None,
            };
            items.push(item);
            if let Some(node) = closed.filter(|&node| painted.insert(node)) {
                items.extend(
                    thumbs(node)
                        .into_iter()
                        .map(|rect| DisplayItem::RoundedRect {
                            rect,
                            radii: [(3., 3.); 4],
                            color: THUMB,
                        }),
                );
            }
        }
        self.items = items;
    }

    pub fn link_at(&self, x: f32, y: f32) -> Option<&str> {
        self.items.iter().rev().find_map(|item| {
            if let DisplayItem::Text {
                x: left,
                baseline,
                text,
                size,
                face,
                href: Some(href),
                letter_spacing,
                ..
            } = item
            {
                let width =
                    text_width(text, *face, *size) + letter_spacing * text.chars().count() as f32;
                if x >= *left
                    && x <= left + width
                    && y >= baseline - size
                    && y <= baseline + size * 0.25
                {
                    return Some(&**href);
                }
            }
            None
        })
    }
}

impl DisplayList {
    /// The topmost hit target at viewport point (`x`, `viewport_y`) when the page is
    /// scrolled by `scroll`, its scroll containers by `offsets`, and the viewport is
    /// `viewport_height` tall. It follows paint order and applies the same clips,
    /// transforms, scroll positions and fixed/sticky shifts as `rasterize`. Text
    /// fragments report their text node; boxes report their element
    /// (pseudo-elements report their owner).
    pub fn node_at(
        &self,
        x: f32,
        viewport_y: f32,
        scroll: f32,
        offsets: &ScrollOffsets,
        viewport_height: f32,
    ) -> Option<NodeId> {
        let inside = |r: &Rect, (px, py): (f32, f32)| {
            px >= r.x && px < r.x + r.width && py >= r.y && py < r.y + r.height
        };
        // The point in the coordinates of each open transform layer (viewport space,
        // like raster), whether every open clip contains it, and the content shifts.
        let mut points = vec![Some((x, viewport_y))];
        let mut clips = vec![true];
        let mut shifts = raster::Shifts::new(scroll);
        let mut hit = None;
        for item in &self.items {
            let point = *points.last().expect("point stack never empties");
            let clipped_in = *clips.last().expect("clip stack never empties");
            let (scroll_x, scroll_y) = shifts.scroll();
            let scrolled = |r: &Rect| Rect {
                x: r.x - scroll_x,
                y: r.y - scroll_y,
                ..*r
            };
            match item {
                DisplayItem::PushSticky { sticky, container } => shifts.push(raster::sticky_shift(
                    sticky,
                    *container,
                    scroll,
                    viewport_height,
                )),
                DisplayItem::PushFixed => shifts.push((0., scroll)),
                DisplayItem::PushScroll { node } => shifts.push_scroll(*node, offsets),
                DisplayItem::PopSticky | DisplayItem::PopScroll => shifts.pop(),
                DisplayItem::PushClip { rect, .. } => {
                    clips.push(clipped_in && point.is_some_and(|p| inside(&scrolled(rect), p)))
                }
                DisplayItem::PopClip => {
                    if clips.len() > 1 {
                        clips.pop();
                    }
                }
                DisplayItem::PushTransform { matrix } => {
                    let [a, b, c, d, e, f] = raster::to_viewport(*matrix, scroll_x, scroll_y);
                    let det = a * d - b * c;
                    points.push(point.filter(|_| det.abs() > 1e-6).map(|(px, py)| {
                        let (px, py) = (px - e, py - f);
                        ((d * px - c * py) / det, (a * py - b * px) / det)
                    }));
                }
                DisplayItem::PopTransform => {
                    if points.len() > 1 {
                        points.pop();
                    }
                }
                DisplayItem::HitRegion { rect, node }
                    if clipped_in && point.is_some_and(|p| inside(&scrolled(rect), p)) =>
                {
                    hit = Some(*node);
                }
                _ => {}
            }
        }
        hit
    }
}

/// Installed fonts that fontconfig's metric aliases substitute for common proprietary
/// families, which browsers on Linux accept in their place.
fn metric_aliases(name: &str) -> &'static [&'static str] {
    match name.to_ascii_lowercase().as_str() {
        "helvetica" | "arial" => &["Arial", "Liberation Sans", "Arimo"],
        "times" | "times new roman" => &["Times New Roman", "Liberation Serif", "Tinos"],
        "courier" | "courier new" => &["Courier New", "Liberation Mono", "Cousine"],
        _ => &[],
    }
}

fn text_width(text: &str, face: Face, size: f32) -> f32 {
    text::shape(text, face, size).width
}

fn rgba(c: aero_style::Rgba) -> [u8; 4] {
    c.to_array()
}

/// The number of cores, read once (`available_parallelism` reads cgroup files).
pub(crate) fn cores() -> usize {
    static CORES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// `f` over `items` on all cores (scoped threads taking the next item in turn, so one
/// slow item does not hold up a fixed share of the others); results keep input order.
/// Runs inline for a single item or when threads are unavailable.
pub(crate) fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    if items.len() <= 1 {
        return items.iter().map(f).collect();
    }
    let threads = cores().min(items.len());
    if threads <= 1 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let work = || {
        let mut out = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(i) else {
                return out;
            };
            out.push((i, f(item)));
        }
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (1..threads)
            .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        // This thread works too, and finishes whatever failed spawns leave.
        let mut done = work();
        for worker in workers {
            match worker.join() {
                Ok(part) => done.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        done
    });
    done.sort_unstable_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}

/// Collapsible vertical margins: the maximum positive plus the most negative.
pub(crate) mod canvas;
mod counters;

/// `AERO_VERIFY_MEMO` bookkeeping: how many kept results (layout memo, kept
/// styles, kept inline SVGs) were checked against a fresh computation, and
/// how many differed. Tests run with verification on and require zero
/// mismatches.
pub mod memo_check {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static CHECKS: AtomicUsize = AtomicUsize::new(0);
    static MISMATCHES: AtomicUsize = AtomicUsize::new(0);
    pub fn checked() {
        CHECKS.fetch_add(1, Relaxed);
    }
    pub fn mismatch() {
        MISMATCHES.fetch_add(1, Relaxed);
    }
    /// (checks, mismatches) so far in this process.
    pub fn counts() -> (usize, usize) {
        (CHECKS.load(Relaxed), MISMATCHES.load(Relaxed))
    }
}
mod font_cache;
mod images;
mod layout;
pub mod text;
mod webfonts;
pub(crate) use images::load_css_images_kept;
pub(crate) use images::{
    DocImagesMemo, ImageData, SvgMemo, load_document_images_kept, load_inline_svg_sizes,
    load_inline_svgs_kept,
};
pub use images::{
    ImageCache, ImageLoad, decode as decode_image, image_load, load_css_images,
    load_document_images, load_document_images_for, load_inline_svgs,
};
mod geometry;
pub use geometry::{BoxFragment, BoxMetrics, BoxPseudo};
pub(crate) use layout::{LayoutMemo, layout_document_memo};
pub use layout::{
    layout, layout_document, layout_document_with_styles, layout_styled, layout_viewport,
};
pub use webfonts::load_web_fonts;
pub(crate) use webfonts::{WebFontsMemo, load_web_fonts_kept};

pub fn layout_block_calls() -> usize {
    layout::BLOCK_CALLS.load(std::sync::atomic::Ordering::Relaxed)
}

mod raster;
pub mod selection;
pub use raster::{
    image_rows, rasterize, rasterize_scrolled, rerasterize_diff, rerasterize_images,
    rerasterize_rows, scroll_image,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    #[test]
    fn scaled_lists_paint_the_same_page_larger() {
        let html = br#"<body style="margin:0"><div style="margin:10px;width:40px;height:20px;background:#f00;border-radius:4px"></div><p style="font-size:16px;margin:0 10px">Hi</p>"#;
        let list = layout(&parse(html).unwrap(), 200).unwrap();
        let scaled = list.scaled(2.);
        assert_eq!(scaled.width, 400);
        assert_eq!(scaled.content_height, list.content_height * 2.);
        let rounded = |list: &DisplayList| {
            list.items.iter().find_map(|item| match item {
                DisplayItem::RoundedRect { rect, radii, .. } => Some((*rect, radii[0])),
                _ => None,
            })
        };
        let ((rect, radius), (big, big_radius)) =
            (rounded(&list).unwrap(), rounded(&scaled).unwrap());
        assert_eq!(
            (big.x, big.y, big.width, big.height, big_radius),
            (
                rect.x * 2.,
                rect.y * 2.,
                rect.width * 2.,
                rect.height * 2.,
                (radius.0 * 2., radius.1 * 2.)
            )
        );
        let (one, two) = (texts(&list), texts(&scaled));
        assert_eq!(two[0].0, "Hi");
        assert_eq!(
            (two[0].1, two[0].2, two[0].3),
            (one[0].1 * 2., one[0].2 * 2., one[0].3 * 2.)
        );
        // The red box covers four times the pixels.
        let red = |image: &image::RgbaImage| {
            image
                .pixels()
                .filter(|p| p.0[0] > 200 && p.0[1] < 50)
                .count()
        };
        let small = red(&rasterize(&list, 60, 0.).unwrap());
        let large = red(&rasterize(&scaled, 120, 0.).unwrap());
        assert!(
            (large as f32 / small as f32 - 4.).abs() < 0.2,
            "{small} {large}"
        );
    }
    fn strings(list: &DisplayList) -> Vec<&str> {
        list.items
            .iter()
            .filter_map(|i| {
                if let DisplayItem::Text { text, .. } = i {
                    Some(&**text)
                } else {
                    None
                }
            })
            .collect()
    }
    fn texts(list: &DisplayList) -> Vec<(String, f32, f32, f32, Face, [u8; 4])> {
        list.items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Text {
                    text,
                    x,
                    baseline,
                    size,
                    face,
                    color,
                    ..
                } => Some((text.to_string(), *x, *baseline, *size, *face, *color)),
                _ => None,
            })
            .collect()
    }
    fn rects(list: &DisplayList) -> Vec<(Rect, [u8; 4])> {
        list.items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect { rect, color } => Some((*rect, *color)),
                _ => None,
            })
            .collect()
    }
    #[test]
    fn head_script_and_template_are_not_painted() {
        let d = parse(b"<title>title</title><p>Hello <b>world</b><script>code</script><template>inert</template>").unwrap();
        let list = layout(&d, 400).unwrap();
        assert_eq!(strings(&list), ["Hello", "world"]);
        let image = rasterize(&list, 200, 0.).unwrap();
        assert!(image.pixels().any(|p| p.0 != [255, 255, 255, 255]));
    }
    #[test]
    fn wrapping_increases_height_and_nbsp_does_not_collapse() {
        let d = parse(
            "<p>one two three four five six seven eight nine ten</p><p>a\u{a0}b</p>".as_bytes(),
        )
        .unwrap();
        let narrow = layout(&d, 100).unwrap();
        let wide = layout(&d, 800).unwrap();
        assert!(narrow.content_height > wide.content_height);
        assert!(strings(&wide).contains(&"a\u{a0}b"));
    }
    #[test]
    fn extreme_depth_skips_the_deepest_content_without_stack_exhaustion() {
        let html = format!("{}<p>deep</p>", "<div>".repeat(2000));
        let d = parse(html.as_bytes()).unwrap();
        let list = layout(&d, 400).unwrap();
        assert!(
            texts(&list).is_empty(),
            "content past the depth limit is not laid out"
        );
        let html = format!("{}<p>shallow</p>", "<div>".repeat(400));
        let d = parse(html.as_bytes()).unwrap();
        assert_eq!(texts(&layout(&d, 400).unwrap()).len(), 1);
    }
    #[test]
    fn margins_collapse_through_body_and_between_siblings() {
        // body margin 8px collapses with h1's 0.67em (21.44px); p margins collapse to 16px.
        let d = parse(b"<!doctype html><h1>A</h1><p>B</p><p>C</p>").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let (ascent_h1, _) = Face::SerifBold.metrics(32.);
        let lh = 32. * 1.2;
        let (a, d1) = Face::SerifBold.metrics(32.);
        let expected = 21.44 + (lh - (a + d1)) / 2. + ascent_h1;
        assert!((t[0].2 - expected).abs() < 0.5, "{} vs {expected}", t[0].2);
        let p_gap = t[2].2 - t[1].2;
        assert!((p_gap - (16. * 1.2 + 16.)).abs() < 0.5, "{p_gap}");
        assert_eq!(t[0].1, 8.);
    }
    #[test]
    fn author_css_controls_box_model_and_text() {
        let d = parse(
            b"<!doctype html><style>\
              body { margin: 0; background: #102030 }\
              .card { width: 200px; margin: 10px auto; padding: 5px; border: 2px solid red; background-color: white; text-align: right }\
              .card span { color: rgb(0 128 0); font: italic bold 20px monospace }\
              </style><div class=card><span>hi</span></div>",
        )
        .unwrap();
        let list = layout(&d, 400).unwrap();
        let r = rects(&list);
        // Canvas takes the body's background.
        assert_eq!(r[0].1, [16, 32, 48, 255]);
        // Card border box: centered 214px wide at y=10.
        let card = r
            .iter()
            .find(|(_, c)| *c == [255, 255, 255, 255])
            .unwrap()
            .0;
        assert_eq!((card.x, card.y, card.width), (93., 10., 214.));
        assert!(
            r.iter()
                .any(|(rect, c)| *c == [255, 0, 0, 255] && rect.height == 2.)
        );
        let t = texts(&list);
        assert_eq!(t[0].4, Face::MonoBoldItalic);
        assert_eq!(t[0].5, [0, 128, 0, 255]);
        let width = text_width("hi", Face::MonoBoldItalic, 20.);
        assert!(
            (t[0].1 + width - (93. + 2. + 5. + 200.)).abs() < 0.01,
            "right aligned"
        );
    }
    #[test]
    fn list_markers_and_links() {
        let d = parse(b"<ol start=3><li>a<li>b</ol><ul><li><a href=x.html>c</a></ul>").unwrap();
        let list = layout(&d, 400).unwrap();
        let s = strings(&list);
        assert_eq!(s, ["3.", "a", "4.", "b", "\u{2022}", "c"]);
        let link = texts(&list).into_iter().find(|t| t.0 == "c").unwrap();
        assert_eq!(link.5, [0, 0, 0xEE, 255]);
        assert_eq!(list.link_at(link.1 + 1., link.2 - 2.), Some("x.html"));
        // :link is underlined.
        assert!(
            rects(&list)
                .iter()
                .any(|(r, c)| *c == [0, 0, 0xEE, 255] && r.y > link.2)
        );
    }
    #[test]
    fn display_none_visibility_and_overflow_clip() {
        let d = parse(
            b"<style>.n{display:none}.h{visibility:hidden}.c{height:10px;overflow:hidden}</style>\
              <p class=n>gone</p><p class=h>hidden</p><div class=c>x<br>y<br>z</div>",
        )
        .unwrap();
        let list = layout(&d, 400).unwrap();
        assert_eq!(strings(&list), ["x", "y", "z"]);
        assert!(
            list.items
                .iter()
                .any(|i| matches!(i, DisplayItem::PushClip { rect, .. } if rect.height == 10.))
        );
        let image = rasterize(&list, 300, 0.).unwrap();
        assert!(image.pixels().any(|p| p.0 != [255, 255, 255, 255]));
    }
    #[test]
    fn inline_blocks_are_atomic_and_baseline_aligned() {
        let d = parse(
            b"<style>body{margin:0;font:16px/20px sans-serif} b{display:inline-block;width:50px;height:30px;background:green;margin-right:10px} i{display:inline-block;padding:5px;background:navy;color:white}</style>\
              <div>x<b></b><b></b><i>label</i></div>",
        )
        .unwrap();
        let list = layout(&d, 400).unwrap();
        let r = rects(&list);
        let greens: Vec<Rect> = r
            .iter()
            .filter(|(_, c)| *c == [0, 128, 0, 255])
            .map(|(r, _)| *r)
            .collect();
        assert_eq!(greens.len(), 2);
        assert_eq!(greens[1].x - greens[0].x, 60.);
        let x_width = text_width("x", Face::Sans, 16.);
        assert!((greens[0].x - x_width).abs() < 0.01);
        // Empty inline-blocks sit on the baseline: their bottom edge is the text baseline.
        let t = texts(&list);
        let x = t.iter().find(|t| t.0 == "x").unwrap();
        assert!((greens[0].y + greens[0].height - x.2).abs() < 0.01);
        // The labelled box's text shares the line's baseline.
        let label = t.iter().find(|t| t.0 == "label").unwrap();
        assert!((label.2 - x.2).abs() < 0.01);
        let navy = r.iter().find(|(_, c)| *c == [0, 0, 128, 255]).unwrap().0;
        assert!((navy.width - (text_width("label", Face::Sans, 16.) + 10.)).abs() < 0.01);
    }

    #[test]
    fn floats_shorten_lines() {
        let d = parse(
            b"<style>body{margin:0;font:16px/20px sans-serif} .f{float:left;width:100px;height:30px;background:green}</style>\
              <div class=f></div><p style=margin:0>aaa bbb ccc ddd eee fff ggg hhh iii jjj</p>",
        )
        .unwrap();
        let list = layout(&d, 200).unwrap();
        let t = texts(&list);
        // The first two lines start right of the float; later lines use the full width.
        assert_eq!(t[0].1, 100.);
        let third_line = t.iter().find(|t| t.2 > 40.).unwrap();
        assert_eq!(third_line.1, 0.);
    }

    #[test]
    fn generated_text_transform_and_spacing() {
        let d = parse(
            b"<style>body{margin:0;font:16px/20px sans-serif} q::before{content:'[' attr(data-x) open-quote} .u{text-transform:uppercase;letter-spacing:2px} .c{text-transform:capitalize} sub{font-size:12px}</style>\
              <p><q data-x=a>hi</q> <span class=u>ab</span> <span class=c>hello world</span> x<sub>2</sub></p>",
        )
        .unwrap();
        let list = layout(&d, 600).unwrap();
        let t = texts(&list);
        let s: Vec<&str> = t.iter().map(|t| t.0.as_str()).collect();
        assert_eq!(
            s,
            [
                "[a\u{201C}",
                "hi",
                "\u{201D}",
                "AB",
                "Hello",
                "World",
                "x",
                "2"
            ]
        );
        let ab = list.items.iter().find_map(|i| match i {
            DisplayItem::Text {
                text,
                letter_spacing,
                ..
            } if &**text == "AB" => Some(*letter_spacing),
            _ => None,
        });
        assert_eq!(ab, Some(2.));
        let x = t.iter().find(|t| t.0 == "x").unwrap();
        let two = t.iter().find(|t| t.0 == "2").unwrap();
        assert!(two.2 > x.2 + 2., "subscript is lowered");
    }

    #[test]
    fn form_controls_have_intrinsic_sizes_and_contents() {
        let d = parse(b"<p><input placeholder=Search><input type=checkbox checked><select><option>Alpha<option selected>Beta</select><input type=submit value=Go><input type=hidden value=x>").unwrap();
        let list = layout(&d, 600).unwrap();
        let s = strings(&list);
        assert!(
            s.contains(&"Search")
                && s.contains(&"Beta")
                && s.contains(&"Go")
                && s.contains(&"\u{2713}")
        );
        assert!(!s.contains(&"x") && !s.contains(&"Alpha"));
        let placeholder = texts(&list).into_iter().find(|t| t.0 == "Search").unwrap();
        assert_eq!(placeholder.5, [117, 117, 117, 255]);
        // size=20 text field: 20 average characters wide plus 2px borders
        // (Chrome's inset frame) and 2px padding.
        let field = list
            .items
            .iter()
            .find_map(|i| match i {
                DisplayItem::RoundedRect {
                    rect,
                    color: [255, 255, 255, 255],
                    ..
                } => Some(*rect),
                _ => None,
            })
            .unwrap();
        let expected = 20. * text_width("0", Face::Sans, 13.333) + 8.;
        assert!(
            (field.width - expected).abs() < 0.5,
            "{} vs {expected}",
            field.width
        );
    }

    #[test]
    fn line_breaking_follows_uax14_and_overflow_wrap() {
        let lines = |html: &str, width: u32| {
            let d = parse(html.as_bytes()).unwrap();
            let list = layout(&d, width).unwrap();
            let mut baselines: Vec<i32> = texts(&list).iter().map(|t| t.2 as i32).collect();
            baselines.dedup();
            (
                baselines.len(),
                texts(&list).iter().map(|t| t.0.clone()).collect::<Vec<_>>(),
            )
        };
        // Ideographs break between characters without spaces.
        let (n, _) = lines(
            "<style>body{margin:0;font-size:20px}</style><p>漢字漢字漢字漢字漢字漢字漢字漢字漢字漢字",
            120,
        );
        assert!(n > 1, "CJK wraps: {n}");
        // Hyphenated words may break after the hyphen.
        let (n, words) = lines(
            "<style>body{margin:0;font:16px sans-serif}</style><p>state-of-the-art-engineering",
            100,
        );
        assert!(n > 1 && words[0].ends_with('-'), "{words:?}");
        // A long URL only breaks with overflow-wrap.
        let url = "<p style='overflow-wrap:anywhere;margin:0'>https://example.com/averyveryverylongpathsegmentwithoutbreaks";
        let (n, _) = lines(
            &format!("<style>body{{margin:0;font:16px sans-serif}}</style>{url}"),
            120,
        );
        assert!(n > 2, "{n}");
        let (n, _) = lines(
            "<style>body{margin:0;font:16px sans-serif}</style><p>averyveryverylongwordwithoutanybreaks",
            120,
        );
        assert_eq!(n, 1, "normal wrapping overflows instead");
    }

    #[test]
    fn text_overflow_ellipsis_truncates_clipped_lines() {
        let d = parse(b"<style>body{margin:0;font:16px sans-serif} p{width:120px;margin:0;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}</style><p>one two three four five six").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let last = t.last().unwrap();
        assert_eq!(last.0, "\u{2026}");
        assert!(last.1 + text_width("\u{2026}", Face::Sans, 16.) <= 120.01);
    }

    #[test]
    fn text_align_justify_fills_wrapped_lines_only() {
        let d = parse(b"<style>body{margin:0;font:16px sans-serif} p{width:200px;margin:0;text-align:justify}</style><p>one two three four five six seven eight nine ten").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let end = |w: &(String, f32, f32, f32, Face, [u8; 4])| w.1 + text_width(&w.0, w.4, w.3);
        let lines: Vec<Vec<_>> = t.chunk_by(|a, b| a.2 == b.2).map(|l| l.to_vec()).collect();
        assert!(lines.len() >= 2);
        for line in &lines[..lines.len() - 1] {
            assert_eq!(line[0].1, 0.);
            assert!((end(line.last().unwrap()) - 200.).abs() < 0.01, "{line:?}");
        }
        assert!(
            end(lines.last().unwrap().last().unwrap()) < 199.,
            "last line stays start-aligned"
        );
    }

    #[test]
    fn no_wrap_between_glued_inline_fragments() {
        // "aaaa bbbb" fits in 90px but the comma does not; there is no break
        // before the comma, so "bbbb" moves down with it.
        let d = parse(b"<style>body{margin:0;font:16px monospace}</style><div style=width:90px>aaaa <b>bbbb</b>, cc</div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let line_of = |word: &str| t.iter().find(|w| w.0 == word).unwrap().2;
        assert!(line_of("bbbb") > t[0].2, "{t:?}");
        assert_eq!(line_of("bbbb"), line_of(","));
        let b = t.iter().find(|w| w.0 == "bbbb").unwrap();
        assert_eq!(b.1, 0.);

        // A nowrap run that overflows moves back to the last opportunity before it.
        let d = parse(b"<style>body{margin:0;font:16px monospace} sup{white-space:nowrap}</style><div style=width:90px>aaaa bbbb<sup>[1]</sup><sup>[2]</sup> c d</div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let b = t.iter().find(|w| w.0 == "bbbb").unwrap();
        assert_eq!((b.1, b.2 > t[0].2), (0., true), "{t:?}");
        assert!(
            t.iter().all(|w| w.1 + text_width(&w.0, w.4, w.3) <= 90.01),
            "{t:?}"
        );
    }

    #[test]
    fn intrinsic_widths_collapse_white_space() {
        // Indentation around and inside shrink-to-fit boxes does not widen them:
        // the float's width is just "a b" and the flex items sit side by side.
        let d = parse(b"<style>body{margin:0;font:16px monospace} .f{float:left;background:red} .x{display:flex} .x>span{display:flex}</style>\
            <div class=f>\n    a \n\n   b\n  </div><div style=clear:both></div>\
            <div class=x>\n  <span>\n   c\n  </span>\n  <span> d </span>\n</div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let float = list.items.iter().find_map(|i| match i {
            DisplayItem::Rect {
                rect,
                color: [255, 0, 0, 255],
            } => Some(*rect),
            _ => None,
        });
        let char_width = text_width("a", Face::Mono, 16.);
        assert!(
            (float.unwrap().width - 3. * char_width).abs() < 0.01,
            "{float:?}"
        );
        let t = texts(&list);
        let d_x = t.iter().find(|w| w.0 == "d").unwrap().1;
        assert!((d_x - char_width).abs() < 0.01, "{t:?}");
    }

    #[test]
    fn noscript_stays_hidden_whatever_author_styles_say() {
        let d = parse(b"<style>noscript{display:block;background:#0f0;height:50px}</style><noscript>enable JS</noscript>").unwrap();
        let list = layout(&d, 400).unwrap();
        assert!(
            !list.items.iter().any(
                |i| matches!(i, DisplayItem::Rect { color, .. } if *color == [0, 255, 0, 255])
            ),
            "{:?}",
            list.items
        );
    }

    #[test]
    fn intrinsic_sizes_of_positioned_boxes_center_between_insets() {
        // A closed dialog has no box; an open one is centered at its
        // content's size (the UA dialog rules: fit-content, auto margins).
        let d = parse(b"<style>body{margin:0} p{margin:0;width:100px;height:40px;background:#0f0}</style>\
            <dialog id=closed><p>x</p></dialog>\
            <div style='position:fixed;inset:0;width:fit-content;height:fit-content;margin:auto'><p>y</p></div>\
            <dialog open style='position:fixed;inset:0;padding:0;border:0'><p>z</p></dialog>").unwrap();
        let list = layout(&d, 400).unwrap();
        let boxes: Vec<Rect> = list
            .items
            .iter()
            .filter_map(|item| match item {
                DisplayItem::Rect { rect, color } if *color == [0, 255, 0, 255] => Some(*rect),
                _ => None,
            })
            .collect();
        // Two shown `p`s; each container centered too.
        assert_eq!(boxes.len(), 2, "{boxes:?}");
        for b in boxes {
            assert_eq!((b.x, b.width), (150., 100.), "{b:?}");
        }
    }

    #[test]
    fn out_of_flow_layers_paint_in_tree_order_among_equal_z_indexes() {
        // The overlay comes first in the tree, so the dialog (same z-index,
        // inside a relative box without one) paints above it, even though
        // the overlay's containing block (the initial one) is laid out last.
        let d = parse(b"<style>body{margin:0}</style>\
            <div style='position:absolute;width:400px;height:300px;background:#000;z-index:10'></div>\
            <div><div style=position:relative><div style='position:absolute;left:50px;top:50px;width:200px;height:100px;background:#fff;z-index:10'></div></div></div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let index = |color: [u8; 4]| {
            list.items
                .iter()
                .position(|i| matches!(i, DisplayItem::Rect { color: c, .. } if *c == color))
                .unwrap()
        };
        assert!(
            index([0, 0, 0, 255]) < index([255, 255, 255, 255]),
            "{:?}",
            list.items
        );
    }

    #[test]
    fn pre_wrap_text_wraps_at_spaces_in_shrink_to_fit_boxes() {
        // A centered column flex item shrinks to its container: its
        // pre-wrap text breaks at preserved spaces instead of setting a
        // min-content of the whole line.
        let d = parse(b"<style>body{margin:0;font:16px monospace} .o{display:flex;flex-direction:column;align-items:center;width:100px} .i{background:red;white-space:pre-wrap}</style>\
            <div class=o><div class=i>aaaa bbbb cccc dddd</div></div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let item = list.items.iter().find_map(|i| match i {
            DisplayItem::Rect {
                rect,
                color: [255, 0, 0, 255],
            } => Some(*rect),
            _ => None,
        });
        // fit-content: the available width (less than max-content).
        let item = item.unwrap();
        assert!((item.width - 100.).abs() < 0.01, "{item:?}");
        let lines: std::collections::BTreeSet<i32> =
            texts(&list).iter().map(|t| t.2 as i32).collect();
        assert_eq!(lines.len(), 2, "{:?}", texts(&list));
    }

    #[test]
    fn blocks_inside_inlines_are_laid_out_as_blocks() {
        let d = parse(b"<style>body{margin:0;font:16px sans-serif}</style>a<a href=/x><div style=width:10px;height:10px;margin-top:5px;background:red></div><div>in</div></a>b").unwrap();
        let list = layout(&d, 400).unwrap();
        let red = list.items.iter().find_map(|i| match i {
            DisplayItem::Rect {
                rect,
                color: [255, 0, 0, 255],
            } => Some(*rect),
            _ => None,
        });
        let t = texts(&list);
        let red = red.expect("the block's background is painted");
        assert_eq!((red.x, red.width, red.height), (0., 10., 10.));
        assert!(red.y >= t[0].2 + 5., "below the first line: {red:?} {t:?}");
        let inside = list.items.iter().find_map(|i| match i {
            DisplayItem::Text {
                text,
                href,
                baseline,
                ..
            } if &**text == "in" => Some((href.clone(), *baseline)),
            _ => None,
        });
        let (href, baseline) = inside.unwrap();
        assert_eq!(href.as_deref(), Some("/x"), "links reach text in the block");
        assert!(baseline > red.y + red.height);
        assert!(
            t.last().unwrap().2 > baseline,
            "inline content resumes below"
        );
    }

    #[test]
    fn sticky_boxes_follow_the_scroll_within_their_container() {
        let d = parse(b"<style>body{margin:0} .c{height:1000px} .s{position:sticky;top:10px;height:20px;background:red} .after{height:3000px}</style>\
            <div class=c><div style=height:50px></div><div class=s></div></div><div class=after></div>").unwrap();
        let list = layout_viewport(&d, 200, 100).unwrap();
        let red_rows = |scroll: f32| -> Vec<u32> {
            let image = rasterize(&list, 100, scroll).unwrap();
            (0..100)
                .filter(|&y| image.get_pixel(5, y).0 == [255, 0, 0, 255])
                .collect()
        };
        assert_eq!(
            red_rows(0.),
            (50..70).collect::<Vec<_>>(),
            "in flow before it sticks"
        );
        assert_eq!(
            red_rows(400.),
            (10..30).collect::<Vec<_>>(),
            "stuck 10px from the top"
        );
        // The container ends at 1000: the box leaves with it.
        assert_eq!(red_rows(975.), (5..25).collect::<Vec<_>>());
    }

    #[test]
    fn text_decorations_keep_their_box_color_and_style() {
        let d = parse(b"<style>body{margin:0;font:16px sans-serif} p{margin:0;color:blue;text-decoration:underline red 2px;text-underline-offset:4px} i{color:green;text-decoration:line-through dotted;text-shadow:1px 1px rgb(0 0 255)}</style><p>ab <i>cd</i></p>").unwrap();
        let list = layout(&d, 400).unwrap();
        let rects: Vec<(Rect, [u8; 4])> = list
            .items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect { rect, color } => Some((*rect, *color)),
                _ => None,
            })
            .collect();
        let t = texts(&list);
        let baseline = t[0].2;
        // The paragraph's red 2px underline runs under both words, 4px below the baseline.
        let underline: Vec<_> = rects
            .iter()
            .filter(|(_, c)| *c == [255, 0, 0, 255])
            .collect();
        assert!(!underline.is_empty());
        assert!(
            underline
                .iter()
                .all(|(r, _)| r.height == 2. && r.y == (baseline + 4.).round())
        );
        let end = t.last().unwrap().1 + text_width("cd", Face::SansItalic, 16.);
        assert!(
            (underline
                .iter()
                .map(|(r, _)| r.x + r.width)
                .fold(0., f32::max)
                - end)
                .abs()
                < 0.01
        );
        // The italic's own dotted line-through is green, in 1px dots, after its text.
        let dots: Vec<_> = rects
            .iter()
            .filter(|(_, c)| *c == [0, 128, 0, 255])
            .collect();
        assert!(dots.len() > 3 && dots.iter().all(|(r, _)| r.width <= 1.));
        let cd = list.items.iter().rposition(|i| matches!(i, DisplayItem::Text { text, color: [0, 128, 0, 255], .. } if &**text == "cd")).unwrap();
        let first_dot = list
            .items
            .iter()
            .position(|i| {
                matches!(
                    i,
                    DisplayItem::Rect {
                        color: [0, 128, 0, 255],
                        ..
                    }
                )
            })
            .unwrap();
        assert!(first_dot > cd);
        // Its shadow is a blue copy offset by (1, 1) painted before the text.
        let shadow = list.items.iter().position(|i| matches!(i, DisplayItem::Text { text, color: [0, 0, 255, 255], .. } if &**text == "cd")).unwrap();
        assert!(shadow < cd);
    }

    #[test]
    fn css_counters_number_generated_content() {
        let d = parse(b"<style>\
            ol { list-style: none; counter-reset: item } li { counter-increment: item }\
            li::before { content: counters(item, \".\") \") \" }\
            body { counter-reset: h } h2 { counter-increment: h } h2::before { content: counter(h, upper-roman) \". \" }\
            .skip { counter-set: h 9 }\
            </style>\
            <h2>A</h2><ol><li>x<ol><li>y</li><li>z</li></ol></li><li>w</li></ol><h2 class=skip>B</h2><h2>C</h2>").unwrap();
        let list = layout(&d, 400).unwrap();
        let words: Vec<String> = texts(&list).into_iter().map(|t| t.0).collect();
        let joined = words.join(" ");
        for expected in ["I. A", "1) x", "1.1) y", "1.2) z", "2) w", "IX. B", "X. C"] {
            assert!(joined.contains(expected), "{expected:?} in {joined:?}");
        }
    }

    #[test]
    fn intrinsic_width_keywords_size_blocks() {
        let d = parse(b"<style>body{margin:0;font:16px monospace} div{background:red;margin:0 auto 4px;height:4px} .max{width:max-content} .min{width:min-content} .fit{width:fit-content}</style>\
            <div class=max>aa bb</div><div class=min>aa bb</div><div class=fit>aa bb</div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let red: Vec<Rect> = list
            .items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect {
                    rect,
                    color: [255, 0, 0, 255],
                } => Some(*rect),
                _ => None,
            })
            .collect();
        let c = text_width("a", Face::Mono, 16.);
        let widths: Vec<f32> = red
            .iter()
            .map(|r| (r.width / c * 100.).round() / 100.)
            .collect();
        assert_eq!(widths, [5., 2., 5.]);
        // Auto margins center the box like a specified width.
        assert!((red[0].x - (400. - 5. * c) / 2.).abs() < 0.01);
    }

    #[test]
    fn numeric_counter_styles_use_their_digits() {
        assert_eq!(
            layout::ordinal_text(aero_style::ListStyleType::Persian, 120),
            "\u{06F1}\u{06F2}\u{06F0}"
        );
        assert_eq!(
            layout::ordinal_text(aero_style::ListStyleType::Devanagari, -7),
            "-\u{096D}"
        );
        assert_eq!(
            layout::ordinal_text(aero_style::ListStyleType::CjkDecimal, 2026),
            "二〇二六"
        );
    }

    #[test]
    fn fixed_boxes_stay_in_the_viewport() {
        let d = parse(b"<style>body{margin:0} .f{position:fixed;top:10px;left:0;width:20px;height:20px;background:red} .tall{height:3000px}</style><div class=f></div><div class=tall></div>").unwrap();
        let list = layout_viewport(&d, 200, 100).unwrap();
        for scroll in [0., 500., 2000.] {
            let image = rasterize(&list, 100, scroll).unwrap();
            let red: Vec<u32> = (0..100)
                .filter(|&y| image.get_pixel(5, y).0 == [255, 0, 0, 255])
                .collect();
            assert_eq!(red, (10..30).collect::<Vec<_>>(), "scroll {scroll}");
        }
    }

    #[test]
    fn clip_and_clip_path_inset_clip_painting() {
        let d = parse(b"<style>body{margin:0} div{width:40px;height:40px;background:red}\
            .a{position:absolute;top:0;left:0;clip:rect(10px,30px,30px,10px)} .b{position:absolute;top:0;left:50px;clip-path:inset(50%)}\
            .c{position:absolute;top:0;left:100px;clip-path:inset(0 10px)}</style><div class=a></div><div class=b></div><div class=c></div>").unwrap();
        let list = layout_viewport(&d, 200, 60).unwrap();
        let image = rasterize(&list, 60, 0.).unwrap();
        let red = |x: u32, y: u32| image.get_pixel(x, y).0 == [255, 0, 0, 255];
        assert!(!red(5, 5) && red(15, 15) && !red(35, 35));
        assert!(
            (50..90).all(|x| (0..40).all(|y| !red(x, y))),
            "inset(50%) hides everything"
        );
        assert!(!red(105, 20) && red(115, 20) && !red(135, 20));
        // polygon() clips to its points' bounding box; an empty one hides all.
        let d = parse(b"<style>body{margin:0} div{position:absolute;top:0;width:40px;height:40px;background:red}\
            .a{left:0;clip-path:polygon(0 0,0 0,0 0)} .b{left:50px;clip-path:polygon(evenodd, 25% 0%, 75% 50%, 25% 100%)}\
            .c{left:100px;clip-path:polygon(10px 10px, 30px 10px, 20px 30px)}</style><div class=a></div><div class=b></div><div class=c></div>").unwrap();
        let list = layout_viewport(&d, 200, 60).unwrap();
        let image = rasterize(&list, 60, 0.).unwrap();
        let red = |x: u32, y: u32| image.get_pixel(x, y).0 == [255, 0, 0, 255];
        assert!(
            (0..40).all(|x| (0..40).all(|y| !red(x, y))),
            "empty polygon"
        );
        assert!(!red(55, 20) && red(65, 20) && red(78, 20) && !red(85, 20));
        assert!(!red(105, 5) && red(115, 15) && !red(135, 15) && !red(115, 35));
    }

    #[test]
    fn ancestor_clips_apply_to_positioned_descendants() {
        let d = parse(b"<style>body{margin:0} .clip{width:20px;height:20px;overflow:hidden} i{display:block;width:60px;height:10px;background:red}\
            .rel{position:relative} .abs{position:absolute;top:30px;left:0} .pos{position:relative}</style>\
            <div class=clip><i class=rel></i></div>\
            <div class=clip><i class=abs></i></div>\
            <div class='clip pos'><i class=abs style=top:0></i></div>").unwrap();
        let list = layout_viewport(&d, 200, 80).unwrap();
        let image = rasterize(&list, 80, 0.).unwrap();
        let red = |x: u32, y: u32| image.get_pixel(x, y).0 == [255, 0, 0, 255];
        assert!(
            red(5, 5) && !red(30, 5),
            "relative child is clipped to its overflow parent"
        );
        assert!(
            red(50, 35),
            "absolute child with an outer containing block escapes"
        );
        assert!(
            red(5, 45) && !red(30, 45),
            "absolute child of a positioned clipper is clipped"
        );
    }

    #[test]
    fn inline_boxes_paint_borders_once_per_line() {
        let d = parse(b"<style>body{margin:0;font:16px monospace} span{border:2px solid red;background:blue;padding:0 3px}</style>a <span>bb cc</span> d").unwrap();
        let list = layout(&d, 400).unwrap();
        let rects = |color: [u8; 4]| -> Vec<Rect> {
            list.items
                .iter()
                .filter_map(|i| match i {
                    DisplayItem::Rect { rect, color: c } if *c == color => Some(*rect),
                    _ => None,
                })
                .collect()
        };
        let blue = rects([0, 0, 255, 255]);
        assert_eq!(blue.len(), 1, "{blue:?}");
        let c = text_width("a", Face::Mono, 16.);
        // Border box: "bb cc" plus 3px padding and 2px borders on each side.
        assert!((blue[0].width - (5. * c + 10.)).abs() < 0.01, "{blue:?}");
        assert_eq!(rects([255, 0, 0, 255]).len(), 4, "one border per side");
    }

    #[test]
    fn shrink_to_fit_width_adds_up_floats() {
        let d = parse(b"<style>body{margin:0} ul{float:right;margin:0;padding:0;list-style:none} li{float:left;width:30px;height:10px;background:red}</style><ul><li></li><li></li><li></li></ul>").unwrap();
        let list = layout(&d, 400).unwrap();
        let ys: Vec<(f32, f32)> = list
            .items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect {
                    rect,
                    color: [255, 0, 0, 255],
                } => Some((rect.x, rect.y)),
                _ => None,
            })
            .collect();
        assert_eq!(ys, [(310., 0.), (340., 0.), (370., 0.)]);
    }

    #[test]
    fn overflowing_nowrap_text_keeps_its_spaces() {
        let d = parse(b"<style>body{margin:0;font:16px monospace}</style><div style=width:20px;white-space:nowrap>ab cd</div><div style=float:left;letter-spacing:3px;background:red>xy z</div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let c = text_width("a", Face::Mono, 16.);
        assert!((t[1].1 - 3. * c).abs() < 0.01, "{t:?}");
        // Shrink-to-fit widths count letter-spacing, so the float holds its text on one line.
        assert_eq!(t[2].2, t[3].2, "{t:?}");
    }

    #[test]
    fn rtl_paragraphs_order_and_align_from_the_right() {
        let d = parse("<style>body{margin:0;font:16px sans-serif} p{margin:0;width:300px}</style><p dir=rtl>\u{5d0}\u{5d1}\u{5d2} \u{5d3}\u{5d4}\u{5d5} abc def 42</p><p>abc \u{5d0}\u{5d1} \u{5d2}\u{5d3} def</p>".as_bytes()).unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let x = |w: &str| t.iter().find(|i| i.0 == w).unwrap().1;
        let end = |w: &str| {
            let i = t.iter().find(|i| i.0 == w).unwrap();
            i.1 + text_width(&i.0, i.4, i.3)
        };
        // RTL paragraph: first word at the right edge; "abc def 42" is one
        // left-to-right run (the number takes the preceding strong L, rule W7).
        assert!((end("\u{5d0}\u{5d1}\u{5d2}") - 300.).abs() < 0.01, "{t:?}");
        assert!(x("\u{5d3}\u{5d4}\u{5d5}") < x("\u{5d0}\u{5d1}\u{5d2}"));
        assert!(x("abc") < x("def") && x("def") < x("\u{5d3}\u{5d4}\u{5d5}"));
        assert!(
            x("def") < x("42") && x("42") < x("\u{5d3}\u{5d4}\u{5d5}"),
            "{t:?}"
        );
        // LTR paragraph: the Hebrew run is mirrored in place.
        let last_x = |w: &str| t.iter().rev().find(|i| i.0 == w).unwrap().1;
        // Brackets around a left-to-right word in right-to-left text take the outer
        // direction and are mirrored: visually "\u{5d1} (abc) \u{5d0}".
        let d = parse("<p dir=rtl style=margin:0>\u{5d0} (abc) \u{5d1}</p>".as_bytes()).unwrap();
        let list = layout(&d, 400).unwrap();
        let t2 = texts(&list);
        let x2 = |w: &str| t2.iter().find(|i| i.0 == w).unwrap().1;
        assert!(x2("\u{5d1}") < x2("(") && x2("(") < x2("abc"), "{t2:?}");
        assert!(x2("abc") < x2(")") && x2(")") < x2("\u{5d0}"), "{t2:?}");
        let d =
            parse("<p dir=rtl style=margin:0>\u{5d0} (abc)\u{60c} \u{5d1}</p>".as_bytes()).unwrap();
        let list = layout(&d, 400).unwrap();
        let t3 = texts(&list);
        assert!(t3.iter().any(|i| i.0 == "\u{60c}("), "{t3:?}");
        assert!(last_x("abc") < last_x("\u{5d2}\u{5d3}"));
        assert!(last_x("\u{5d2}\u{5d3}") < last_x("\u{5d0}\u{5d1}"));
        assert!(last_x("\u{5d0}\u{5d1}") < last_x("def"));
    }

    #[test]
    fn rtl_flex_rows_and_list_markers_start_on_the_right() {
        let d = parse(b"<style>body{margin:0} .f{display:flex;width:100px} .f i{display:block;width:20px;height:5px} .a{background:red} .b{background:blue}</style>\
            <div dir=rtl><div class=f><i class=a></i><i class=b></i></div><ul style=margin:0><li>x</li></ul></div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let rect = |color: [u8; 4]| {
            list.items.iter().find_map(|i| match i {
                DisplayItem::Rect { rect, color: c } if *c == color => Some(*rect),
                _ => None,
            })
        };
        // The 100px flex container hugs the right edge; its first item is rightmost.
        assert_eq!(rect([255, 0, 0, 255]).unwrap().x, 380.);
        assert_eq!(rect([0, 0, 255, 255]).unwrap().x, 360.);
        let t = texts(&list);
        let marker = t.iter().find(|w| w.0 == "\u{2022}").unwrap();
        let x = t.iter().find(|w| w.0 == "x").unwrap();
        // The list indent is on the right and the marker beyond the text's right edge.
        assert!(marker.1 > x.1 + text_width("x", x.4, x.3), "{t:?}");
        assert!(marker.1 < 400. && marker.1 > 360., "{t:?}");
    }

    #[test]
    fn rtl_grids_start_columns_on_the_right() {
        let d = parse(b"<style>body{margin:0} .g{display:grid;grid-template-columns:30px 50px;width:100px} i{display:block;height:5px}</style>\
            <div class=g dir=rtl><i style=background:red></i><i style=background:blue></i></div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let rect = |color: [u8; 4]| {
            list.items.iter().find_map(|i| match i {
                DisplayItem::Rect { rect, color: c } if *c == color => Some((rect.x, rect.width)),
                _ => None,
            })
        };
        // The grid sits in left-to-right flow; its own columns run right to left.
        assert_eq!(rect([255, 0, 0, 255]), Some((70., 30.)));
        assert_eq!(rect([0, 0, 255, 255]), Some((20., 50.)));
    }

    #[test]
    fn rtl_tables_put_the_first_column_on_the_right() {
        let d = parse(b"<style>body{margin:0} table{border-spacing:0} td{padding:0;height:5px}</style>\
            <table dir=rtl><tr><td style=width:30px;background:red></td><td style=width:50px;background:blue></td></tr></table>").unwrap();
        let list = layout(&d, 400).unwrap();
        let rect = |color: [u8; 4]| {
            list.items.iter().find_map(|i| match i {
                DisplayItem::Rect { rect, color: c } if *c == color => Some(rect.x),
                _ => None,
            })
        };
        assert_eq!(
            (rect([255, 0, 0, 255]), rect([0, 0, 255, 255])),
            (Some(50.), Some(0.))
        );
        // Fixed-width blocks in right-to-left flow hug the right edge.
        let d = parse(b"<style>body{margin:0}</style><div dir=rtl><p style=width:100px;height:5px;margin:0;background:red></p></div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let x = list.items.iter().find_map(|i| match i {
            DisplayItem::Rect {
                rect,
                color: [255, 0, 0, 255],
            } => Some(rect.x),
            _ => None,
        });
        assert_eq!(x, Some(300.));
    }

    #[test]
    fn text_wrap_nowrap_keeps_one_line() {
        let d = parse(b"<div style='width:30px;text-wrap:nowrap'>aaa bbb ccc</div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        assert!(t.iter().all(|w| w.2 == t[0].2), "{t:?}");
    }

    #[test]
    fn inside_list_markers_flow_with_the_text() {
        let d = parse(b"<style>body{margin:0;font:16px monospace} ol{margin:0;padding:0;list-style:decimal inside}</style><ol><li>one</li><li>two</li></ol>").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let c = text_width("a", Face::Mono, 16.);
        assert_eq!(t[0].0, "1.");
        assert_eq!(t[0].1, 0.);
        assert!((t[1].1 - 3. * c).abs() < 0.01, "{t:?}");
        assert_eq!((t[2].0.as_str(), t[2].2 > t[0].2), ("2.", true));
    }

    #[test]
    fn background_clip_boxes_and_gradient_text() {
        let d = parse(b"<style>body{margin:0} div{width:20px;height:20px;padding:5px;border:2px solid transparent;background:red;background-clip:content-box}\
            h1{margin:0;font-size:16px;background:linear-gradient(90deg,#00ff00,blue);-webkit-background-clip:text;-webkit-text-fill-color:transparent}</style><div></div><h1>Hi</h1>").unwrap();
        let list = layout(&d, 400).unwrap();
        let red = list.items.iter().find_map(|i| match i {
            DisplayItem::Rect {
                rect,
                color: [255, 0, 0, 255],
            } => Some(*rect),
            _ => None,
        });
        assert_eq!(
            red,
            Some(Rect {
                x: 7.,
                y: 7.,
                width: 20.,
                height: 20.
            })
        );
        assert!(
            !list
                .items
                .iter()
                .any(|i| matches!(i, DisplayItem::LinearGradient { .. }))
        );
        let t = texts(&list);
        assert_eq!(
            t[0].5,
            [0, 255, 0, 255],
            "transparent text uses the gradient's first stop"
        );
    }

    #[test]
    fn container_queries_restyle_against_measured_containers() {
        let d = parse(b"<style>.card{container-type:inline-size} @container (min-width: 200px) { p { color: red } }</style>\
            <div style=width:300px><div class=card><p>wide</p></div></div><div style=width:150px><div class=card><p>narrow</p></div></div>").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let color = |w: &str| t.iter().find(|i| i.0 == w).unwrap().5;
        assert_eq!(color("wide"), [255, 0, 0, 255]);
        assert_eq!(color("narrow"), [0, 0, 0, 255]);
    }

    #[test]
    fn pre_preserves_whitespace() {
        let d = parse(b"<pre>a  b\n\tc</pre>").unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        assert_eq!(t[0].0, "a  b");
        assert_eq!(t[1].0, "        c");
        assert_eq!(t[0].4, Face::Mono);
        assert!(t[1].2 > t[0].2);
    }
    #[test]
    fn node_at_follows_paint_order_clips_and_scroll() {
        let d = parse(
            br#"<style>body{margin:0} div{height:100px}
            #fixed{position:fixed;top:0;left:0;width:50px;height:20px}
            #clip{overflow:hidden;width:100px} #wide{width:300px;height:50px}
            #ghost{position:absolute;top:0;left:0;width:400px;height:40px;pointer-events:none}
            #moved{transform:translateX(200px);width:50px}</style>
            <div id=a><span id=s>wordwordword</span></div><div id=clip><div id=wide></div></div>
            <div id=moved></div><div id=fixed></div><div id=ghost></div>"#,
        )
        .unwrap();
        let list = layout_viewport(&d, 400, 300).unwrap();
        let id = |name| d.get_element_by_id(name);
        let at = |x, y, scroll| list.node_at(x, y, scroll, &ScrollOffsets::default(), 300.);
        // Text hits its text node; the fixed box covers the page's top-left corner,
        // and `pointer-events: none` lets clicks through.
        let text = at(60., 8., 0.).expect("text");
        assert_eq!(d.node(text).parent, id("s"));
        assert_eq!(at(10., 10., 0.), id("fixed"));
        assert_eq!(at(300., 30., 0.), id("a"));
        // Overflow clips the wide child; outside it the clipper's parent is hit.
        assert_eq!(at(50., 120., 0.), id("wide"));
        assert_ne!(at(150., 120., 0.), id("wide"));
        // Transformed boxes are hit where they are painted.
        assert_eq!(at(220., 250., 0.), id("moved"));
        assert_ne!(at(20., 250., 0.), id("moved"));
        // Scrolling moves in-flow content but not the fixed box.
        assert_eq!(at(220., 150., 100.), id("moved"));
        assert_eq!(at(10., 10., 100.), id("fixed"));
    }
    #[test]
    fn scroll_containers_move_their_content_only() {
        let d = parse(
            br#"<style>body{margin:0} #box{overflow:auto;width:100px;height:100px;background:rgb(0,0,255)}
            #wide{width:300px;height:300px} #mark{margin-left:150px;width:20px;height:20px;
            transform:rotate(90deg);background:rgb(255,0,0)}</style>
            <div id=box><div id=wide><div id=mark></div></div></div>"#,
        )
        .unwrap();
        let list = layout_viewport(&d, 400, 300).unwrap();
        let (bx, mark) = (
            d.get_element_by_id("box").unwrap(),
            d.get_element_by_id("mark"),
        );
        let offsets: ScrollOffsets = [(bx, (140., 0.))].into_iter().collect();
        // The rotated mark (150..170) is out of the box until it scrolls 140px left.
        assert_ne!(
            list.node_at(15., 5., 0., &ScrollOffsets::default(), 300.),
            mark
        );
        assert_eq!(list.node_at(15., 5., 0., &offsets, 300.), mark);
        let pixel = |offsets: &ScrollOffsets| {
            rasterize_scrolled(&list, 300, 0., offsets)
                .unwrap()
                .get_pixel(15, 5)
                .0
        };
        assert_eq!(pixel(&ScrollOffsets::default()), [0, 0, 255, 255]);
        assert_eq!(pixel(&offsets), [255, 0, 0, 255]);
        // The box itself (its background and hit region) does not move, and
        // content never paints outside it.
        assert_eq!(
            list.node_at(90., 90., 0., &offsets, 300.),
            d.get_element_by_id("wide")
        );
        let image = rasterize_scrolled(&list, 300, 0., &offsets).unwrap();
        assert_eq!(image.get_pixel(150, 5).0, [255, 255, 255, 255]);
    }
    #[test]
    fn intrinsic_min_width_keywords_stop_shrinking() {
        // A flex item with `min-width: max-content` keeps its text on one line, and so
        // does the block wrapping it (the Smashing Magazine tag strip).
        let d = parse(
            br#"<style>body{margin:0} ul{display:flex;width:100px;margin:0;padding:0}
            li{display:block} a{display:block;min-width:max-content}</style>
            <ul><li><a>one two three</a></li><li><a>four five six</a></li></ul>
            <div style="width:50px"><p style="min-width:max-content;margin:0">seven eight</p></div>"#,
        )
        .unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let baseline = |word: &str| t.iter().find(|x| x.0 == word).unwrap().2;
        assert_eq!(baseline("one"), baseline("three"));
        assert_eq!(baseline("four"), baseline("six"));
        assert_eq!(baseline("seven"), baseline("eight"));
    }
    #[test]
    fn consecutive_cells_share_an_anonymous_row() {
        // `display: table` with `table-cell` children and no rows (GNU's header).
        let d = parse(
            br#"<style>body{margin:0} .t{display:table;width:300px} .c{display:table-cell}</style>
            <div class=t><p class=c id=a>left</p> <div class=c id=b>right</div></div>"#,
        )
        .unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let at = |word: &str| t.iter().find(|x| x.0 == word).map(|x| (x.1, x.2)).unwrap();
        assert_eq!(at("left").1, at("right").1, "same row");
        assert!(at("right").0 > at("left").0);
    }
    #[test]
    fn margins_collapse_once_through_empty_first_children() {
        // An empty first child's margins join the parent's top margin; the next sibling
        // must not add them again (Wikipedia/Arch wiki `#siteNotice`).
        let d = parse(
            br#"<!doctype html><style>body{margin:0} .n{margin:24px 0} p{margin:0}</style>
            <div style="border-top:1px solid"></div>
            <div><div><div class=n></div></div><p>text</p></div>"#,
        )
        .unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let (ascent, _) = Face::Serif.metrics(16.);
        let top = t.iter().find(|x| x.0 == "text").unwrap().2 - ascent;
        // 1px border + 24px collapsed margin + half-leading.
        assert!((25. ..28.).contains(&top), "text top at {top}");
    }
    #[test]
    fn small_caps_are_synthesized() {
        let d = parse(br#"<p style="font: small-caps 20px sans-serif">Sep 30</p>"#).unwrap();
        let list = layout(&d, 400).unwrap();
        let runs: Vec<(String, f32)> = texts(&list).into_iter().map(|t| (t.0, t.3)).collect();
        assert_eq!(
            runs,
            [("S".into(), 20.), ("EP".into(), 14.), ("30".into(), 20.)]
        );
    }
    #[test]
    fn button_content_is_centered_vertically() {
        let d = parse(
            br#"<!doctype html><style>body{margin:0} button{height:40px;padding:0;border:0;line-height:20px}
            span{position:relative;z-index:1}</style>
            <button>a</button><button><span>b</span></button>"#,
        )
        .unwrap();
        let list = layout(&d, 400).unwrap();
        let t = texts(&list);
        let (ascent, _) = t
            .iter()
            .find(|x| x.0 == "a")
            .map(|x| x.4.metrics(x.3))
            .unwrap();
        for word in ["a", "b"] {
            let top = t.iter().find(|x| x.0 == word).unwrap().2 - ascent;
            // 10px free space above the 20px line, plus the line's half-leading.
            assert!((10. ..16.).contains(&top), "{word} at {top}");
        }
    }

    /// Lays out and paints `html` at 800×600, checking that every position in the
    /// display list is finite (the renderer process sends it as JSON, which has no
    /// infinities) and that it took well under the time a hang would.
    fn render_hostile(html: &str) -> DisplayList {
        let started = std::time::Instant::now();
        let d = parse(html.as_bytes()).unwrap();
        let list = layout_viewport(&d, 800, 600).unwrap();
        let json = serde_json::to_string(&list).unwrap();
        let back: Result<DisplayList, _> = serde_json::from_str(&json);
        assert!(back.is_ok(), "non-finite value in display list: {back:?}");
        rasterize(&list, 600, 0.).unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < std::time::Duration::from_secs(10), "{elapsed:?}");
        list
    }
    #[test]
    fn huge_and_infinite_lengths_render_finitely() {
        let cases = [
            ".a{width:1e39px;height:1e39px;margin-left:-1e39px;padding:1e39px}",
            ".a{font-size:1e39px}",
            ".a{font-size:1e7px;line-height:1e38}",
            ".a{transform:matrix(1e39,0,0,1e39,0,0)}",
            ".a{transform:scale(1e30) rotate(1e30deg)}",
            ".f{display:flex}.f>div{flex:1e39 1e39 0}",
            ".a{border:1e9px solid red;outline:1e9px solid red;border-radius:1e38px}",
            ".a{box-shadow:0 0 1e9px 1e9px red;text-shadow:0 0 1e9px red}",
            ".a{filter:blur(1e9px) drop-shadow(1e9px 1e9px 1e9px red)}",
            ".a{letter-spacing:1e30px;word-spacing:1e30px;text-indent:1e38px}",
            ".a{aspect-ratio:1e30/1e-30;width:100px}",
            ".a{position:absolute;top:1e38px;left:-1e38px;width:calc(1e39px - 1e39px)}",
            ".a{-webkit-text-stroke:1e9px red;text-decoration:underline;\
               text-decoration-thickness:1e9px;text-underline-offset:1e9px}",
            ".a{white-space:pre;tab-size:2000000000}",
            ".a{column-count:2000000000;column-width:1px;column-gap:1e39px}",
            ".a{background:linear-gradient(red,blue);background-size:1e-30px 1e-30px;\
               background-position:1e39px 1e39px}",
            ".a{background:repeating-linear-gradient(red 0,blue 1e-30px);height:100px}",
        ];
        for css in cases {
            render_hostile(&format!(
                "<style>{css}</style><div class=f><div class=a>Hello\tworld <u>under</u></div><div>b</div></div>"
            ));
        }
    }
    #[test]
    fn dotted_and_wavy_lines_far_out_end() {
        for style in ["dotted", "dashed", "wavy"] {
            let list = render_hostile(&format!(
                "<style>u{{text-decoration:underline {style};letter-spacing:2e7px}}</style><u>Hello world</u>"
            ));
            assert!(list.items.len() < 200_000, "{style}: {}", list.items.len());
        }
    }
    #[test]
    fn huge_grid_lines_and_spans_place_quickly() {
        render_hostile(
            "<style>.g{display:grid;grid-template-columns:repeat(2000000000,1px)}\
             .s{grid-row:span 2000000000;grid-column:span 2000000000}\
             .l{grid-row:2000000000;grid-column:-2000000000 / 2000000000}</style>\
             <div class=g><div class=s>a</div><div class=l>b</div><div class=s>c</div><div>d</div></div>",
        );
        let items = "<div class=s>x</div>".repeat(200);
        render_hostile(&format!(
            "<style>.g{{display:grid;grid-auto-flow:dense}} .s{{grid-row:span 1000;grid-column:span 1000}}</style>\
             <div class=g>{items}</div>"
        ));
    }
    #[test]
    fn deeply_nested_effects_render() {
        for css in [
            "div{opacity:.9}",
            "div{transform:translateX(1px)}",
            "div{filter:blur(1px)}",
        ] {
            let html = format!(
                "<style>{css}</style>{}x{}",
                "<div>".repeat(200),
                "</div>".repeat(200)
            );
            render_hostile(&html);
        }
    }

    #[test]
    fn floated_percentage_height_resolves_against_definite_containing_block() {
        let html = "<!doctype html><style>
            body { margin: 0; }
            .bar { width: 200px; height: 10px; }
            .seg { float: left; width: 80px; height: 100%; background: #ff0000; }
        </style><div class=bar><div class=seg></div></div>";
        let doc = crate::parser::parse(html.as_bytes()).unwrap();
        let list = layout(&doc, 300).unwrap();
        let red = list.items.iter().find_map(|item| match *item {
            DisplayItem::Rect {
                rect,
                color: [255, 0, 0, 255],
            } => Some(rect),
            _ => None,
        });
        let rect = red.expect("floated segment should paint");
        assert_eq!(rect.width, 80.);
        assert_eq!(rect.height, 10.);
    }

    #[test]
    fn relative_vertical_percentage_inset_resolves_against_definite_cb_height() {
        let html = "<!doctype html><style>
            body { margin: 0; }
            .outer { width: 100px; height: 40px; }
            .wrap { display: inline-block; width: 100%; height: 100%; }
            .knob { position: relative; top: 50%; width: 30px; height: 18px;
                    transform: translateY(-50%); background: #00aa00; }
            .auto-parent { width: 100px; }
            .auto-knob { position: relative; top: 50%; width: 30px; height: 10px;
                         background: #0000ff; }
        </style>
        <div class=outer><div class=wrap><div class=knob></div></div></div>
        <div class=auto-parent><div class=auto-knob></div></div>";
        let doc = crate::parser::parse(html.as_bytes()).unwrap();
        let list = layout(&doc, 300).unwrap();
        let green = list.items.iter().find_map(|item| match *item {
            DisplayItem::Rect {
                rect,
                color: [0, 170, 0, 255],
            } => Some(rect),
            _ => None,
        });
        // top: 50% of 40px = +20px, translateY(-50% of 18px) = -9px -> y = 11px.
        let green = green.expect("knob should paint");
        assert!(
            (green.y - 11.).abs() < 0.01,
            "expected y=11, got {}",
            green.y
        );

        // Indefinite containing block height: top: 50% computes to 0 -> y = 40px.
        let blue = list.items.iter().find_map(|item| match *item {
            DisplayItem::Rect {
                rect,
                color: [0, 0, 255, 255],
            } => Some(rect),
            _ => None,
        });
        let blue = blue.expect("auto-knob should paint");
        assert!((blue.y - 40.).abs() < 0.01, "expected y=40, got {}", blue.y);
    }
}
