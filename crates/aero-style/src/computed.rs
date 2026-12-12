//! Computed values and the per-element value computation step of the cascade.
use crate::grid::{AutoFlow, Breadth, ComputedTrackList, GridLine, TemplateAreas, TrackSize};
use crate::properties::*;
use crate::values::{Color, ComputedLengthPercentage, ComputedSize, LengthContext, Rgba, fmt_num};
use crate::variables::{CustomMap, apply_custom_declarations, substitute};

const AUTO_TRACK: TrackSize<ComputedLengthPercentage> = TrackSize {
    min: Breadth::Auto,
    max: Breadth::Auto,
    fit_content: None,
};
use std::fmt::Write as _;
use std::sync::Arc;

/// An element's custom properties. Most elements share their parent's map, and
/// pages declare hundreds of variables on the root, so equality first compares
/// pointers and remembers the result for each pair of distinct maps it compared
/// in full (comparing two cascades of a page then compares each map once).
#[derive(Clone, Debug, Default)]
pub struct CustomProperties(pub Option<Arc<CustomMap>>);

impl std::ops::Deref for CustomProperties {
    type Target = Option<Arc<CustomMap>>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PartialEq for CustomProperties {
    fn eq(&self, other: &Self) -> bool {
        type Seen = crate::FxHashMap<(usize, usize), (Arc<CustomMap>, Arc<CustomMap>, bool)>;
        thread_local! {
            /// Results by map addresses; entries hold both maps, so neither
            /// address can be reused while it is cached.
            static SEEN: std::cell::RefCell<Seen> = Default::default();
        }
        let (a, b) = match (&self.0, &other.0) {
            (None, None) => return true,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => return true,
            (Some(a), Some(b)) => (a, b),
            _ => return false,
        };
        let key = (Arc::as_ptr(a) as usize, Arc::as_ptr(b) as usize);
        if let Some(equal) = SEEN.with(|s| s.borrow().get(&key).map(|e| e.2)) {
            return equal;
        }
        let equal = **a == **b;
        SEEN.with(|s| {
            let mut s = s.borrow_mut();
            if s.len() >= 4096 {
                s.clear();
            }
            s.insert(key, (a.clone(), b.clone(), equal));
        });
        equal
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ComputedLineHeight {
    Normal,
    Number(f32),
    Px(f32),
}

impl ComputedLineHeight {
    /// Used line height in px; `normal` uses 1.2 until font metrics are available here.
    pub fn resolve(self, font_size: f32) -> f32 {
        match self {
            Self::Normal => crate::values::finite_px(font_size * 1.2),
            Self::Number(n) => crate::values::finite_px(font_size * n),
            Self::Px(px) => px,
        }
    }
}

/// Index order for per-side arrays.
pub const TOP: usize = 0;
pub const RIGHT: usize = 1;
pub const BOTTOM: usize = 2;
pub const LEFT: usize = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    pub display: Display,
    /// Whether the box was inline-level before blockification: an
    /// absolutely positioned one takes its static position from the line.
    pub inline_static: bool,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub color: Rgba,
    pub background_color: Rgba,
    pub font_family: Arc<[FontFamily]>,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_style: FontStyle,
    pub line_height: ComputedLineHeight,
    pub text_align: TextAlign,
    pub text_indent: ComputedLengthPercentage,
    pub text_decoration_line: TextDecorationLine,
    /// `None` is currentcolor.
    pub text_decoration_color: Option<Rgba>,
    pub text_decoration_style: TextDecorationStyle,
    pub text_decoration_thickness: ComputedSize,
    pub text_underline_offset: ComputedSize,
    pub text_shadow: Arc<[ComputedShadow]>,
    /// `counter-reset`, `counter-increment` and `counter-set` (name, value) lists.
    pub counter_reset: Arc<[(Arc<str>, i32)]>,
    pub counter_increment: Arc<[(Arc<str>, i32)]>,
    pub counter_set: Arc<[(Arc<str>, i32)]>,
    pub direction: Direction,
    pub unicode_bidi: UnicodeBidi,
    /// CSS Text 4 `text-wrap-mode`; `nowrap` stops wrapping whatever `white-space` says.
    pub text_wrap_mode: TextWrapMode,
    pub list_style_position: ListStylePosition,
    /// `list-style-image`, if any (the first image of the value).
    pub list_style_image: Option<ComputedImage>,
    pub background_clip: BackgroundBox,
    pub background_origin: BackgroundBox,
    /// `-webkit-text-fill-color`; `None` is currentcolor.
    pub text_fill_color: Option<Rgba>,
    /// Inside a `background-clip: text` box: a color standing in for the clipped
    /// background (its color or first gradient stop), used when the text fill is
    /// transparent, since glyph-masked backgrounds are not painted.
    pub text_clip_fallback: Option<Rgba>,
    pub container_type: ContainerType,
    pub container_name: Arc<[Arc<str>]>,
    /// `animation-*` lists (names define the layers; the others repeat cyclically).
    pub animation_name: Arc<[Arc<str>]>,
    pub animation_fill_mode: Arc<[AnimationFillMode]>,
    /// `None` is `infinite`.
    pub animation_iteration_count: Arc<[Option<f32>]>,
    pub animation_direction: Arc<[AnimationDirection]>,
    /// Decorations propagated from ancestors plus this element's own, outermost first
    /// (CSS Text Decoration §2: each keeps its decorating box's color and style).
    pub text_decorations_in_effect: Arc<[TextDecoration]>,
    pub white_space: WhiteSpace,
    pub visibility: Visibility,
    pub pointer_events: PointerEvents,
    pub font_variant_caps: FontVariantCaps,
    pub list_style_type: ListStyleType,
    pub box_sizing: BoxSizing,
    pub width: ComputedSize,
    pub height: ComputedSize,
    pub min_width: ComputedSize,
    pub min_height: ComputedSize,
    /// `Auto` represents `none`.
    pub max_width: ComputedSize,
    pub max_height: ComputedSize,
    pub margin: [ComputedSize; 4],
    pub padding: [ComputedLengthPercentage; 4],
    /// Zero when the corresponding border style is `none` or `hidden`.
    pub border_width: [f32; 4],
    pub border_style: [BorderStyle; 4],
    pub border_color: [Rgba; 4],
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    /// top, right, bottom, left
    pub inset: [ComputedSize; 4],
    pub z_index: Option<i32>,
    pub opacity: f32,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub justify_content: Alignment,
    pub align_items: Alignment,
    pub align_self: Alignment,
    pub align_content: Alignment,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: ComputedFlexBasis,
    pub order: i32,
    /// `None` is `normal` (zero for flex layout).
    pub row_gap: Option<ComputedLengthPercentage>,
    pub column_gap: Option<ComputedLengthPercentage>,
    /// Inherited custom properties with `var()` resolved.
    pub custom_properties: CustomProperties,
    pub text_transform: TextTransform,
    /// Extra px after each character; `normal` is 0.
    pub letter_spacing: f32,
    /// Extra px per word separator; `normal` is 0.
    pub word_spacing: f32,
    pub vertical_align: ComputedVerticalAlign,
    pub content: Arc<Content>,
    pub border_collapse: BorderCollapse,
    /// Horizontal and vertical `border-spacing` in px.
    pub border_spacing: (f32, f32),
    pub caption_side: CaptionSide,
    pub table_layout: TableLayout,
    pub appearance: Appearance,
    pub dominant_baseline: DominantBaseline,
    /// Corner radii (horizontal, vertical) in TL, TR, BR, BL order.
    pub border_radius: [(ComputedLengthPercentage, ComputedLengthPercentage); 4],
    pub box_shadow: Arc<[ComputedShadow]>,
    pub background_image: Arc<[ComputedImage]>,
    /// Repeat on x and y.
    pub background_repeat: (bool, bool),
    pub background_position: (ComputedLengthPercentage, ComputedLengthPercentage),
    pub background_size: ComputedBackgroundSize,
    pub overflow_wrap: OverflowWrap,
    pub word_break: WordBreak,
    pub cursor: Cursor,
    /// SVG painting (only used by inline SVG content).
    pub fill: Paint,
    pub stroke: Paint,
    pub stroke_width: ComputedLengthPercentage,
    pub fill_opacity: f32,
    pub stroke_opacity: f32,
    pub grid_template_columns: Arc<ComputedTrackList>,
    pub grid_template_rows: Arc<ComputedTrackList>,
    pub grid_template_areas: Arc<TemplateAreas>,
    pub grid_auto_columns: Arc<[TrackSize<ComputedLengthPercentage>]>,
    pub grid_auto_rows: Arc<[TrackSize<ComputedLengthPercentage>]>,
    pub grid_auto_flow: AutoFlow,
    pub grid_row_start: GridLine,
    pub grid_row_end: GridLine,
    pub grid_column_start: GridLine,
    pub grid_column_end: GridLine,
    pub justify_items: Alignment,
    pub justify_self: Alignment,
    pub mask_image: Arc<[ComputedImage]>,
    pub mask_repeat: (bool, bool),
    pub mask_position: (ComputedLengthPercentage, ComputedLengthPercentage),
    pub mask_size: ComputedBackgroundSize,
    pub transform: Arc<crate::transform::ComputedTransform>,
    pub transform_origin: (ComputedLengthPercentage, ComputedLengthPercentage),
    /// The individual `translate`/`rotate`/`scale` properties (applied before `transform`).
    pub translate: Arc<crate::transform::ComputedTransform>,
    pub rotate: Arc<crate::transform::ComputedTransform>,
    pub scale: Arc<crate::transform::ComputedTransform>,
    /// `aspect-ratio`: preferred ratio (width / height) and whether `auto` defers to replaced content.
    pub aspect_ratio: (bool, Option<f32>),
    pub object_fit: ObjectFit,
    pub object_position: (ComputedLengthPercentage, ComputedLengthPercentage),
    /// Zero unless the outline style is visible.
    pub outline_width: f32,
    /// `None` is `auto` (painted solid).
    pub outline_style: Option<BorderStyle>,
    pub outline_color: Rgba,
    pub outline_offset: f32,
    pub text_overflow: TextOverflow,
    /// `-webkit-line-clamp`, kept only on a vertical `-webkit-box` (which
    /// computes to `flow-root` or `inline-block`): its lines past this
    /// many are not shown and the last one ends in "…".
    pub line_clamp: Option<u32>,
    pub box_orient: BoxOrient,
    /// Filters with lengths in px and colors resolved.
    pub filter: Arc<[FilterFn<f32>]>,
    /// `clip: rect()` offsets in px from the border box's top/left edges (top, right,
    /// bottom, left; `None` is `auto`), for absolutely positioned boxes.
    pub clip: Option<[Option<f32>; 4]>,
    /// `clip-path: inset()` insets (top, right, bottom, left).
    pub clip_path: Option<[ComputedLengthPercentage; 4]>,
    /// Whether any declaration applied to this style resolved a viewport unit
    /// (`vw`/`vh`/`vmin`/`vmax`), so the style must be recomputed on resize.
    pub uses_viewport_units: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ComputedBackgroundSize {
    Cover,
    Contain,
    Explicit(
        Option<ComputedLengthPercentage>,
        Option<ComputedLengthPercentage>,
    ),
}

/// A text decoration in effect, as specified on its decorating box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextDecoration {
    pub lines: TextDecorationLine,
    pub color: Rgba,
    pub style: TextDecorationStyle,
    /// Line thickness in px; `None` derives it from the font.
    pub thickness: Option<f32>,
    /// Underline offset below the baseline in px; `None` uses the font's default.
    pub underline_offset: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComputedShadow {
    pub inset: bool,
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Rgba,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ComputedImage {
    /// Not loaded yet; painting skips it.
    Url(Arc<str>),
    LinearGradient {
        direction: GradientDirection,
        stops: Vec<(Rgba, Option<ComputedLengthPercentage>)>,
        repeating: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ComputedVerticalAlign {
    Keyword(VerticalAlignKeyword),
    /// Raise (positive) by px; percentages are resolved against line-height here.
    Px(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ComputedFlexBasis {
    Auto,
    Content,
    LengthPercentage(ComputedLengthPercentage),
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self::initial()
    }
}

impl ComputedStyle {
    /// Initial values for every property (the root's parent style).
    /// The initial style (shared: its `Arc` fields are only reference-counted).
    pub fn initial() -> Self {
        Self::initial_ref().clone()
    }

    /// The shared initial style, without cloning it.
    pub fn initial_ref() -> &'static Self {
        static INITIAL: std::sync::LazyLock<ComputedStyle> =
            std::sync::LazyLock::new(ComputedStyle::initial_uncached);
        &INITIAL
    }

    fn initial_uncached() -> Self {
        let zero = ComputedLengthPercentage::Px(0.0);
        Self {
            display: Display::Inline,
            position: Position::Static,
            inline_static: false,
            float: Float::None,
            clear: Clear::None,
            color: Rgba::BLACK,
            background_color: Rgba::TRANSPARENT,
            font_family: Arc::from([FontFamily::Serif]),
            font_size: 16.0,
            font_weight: 400,
            font_style: FontStyle::Normal,
            line_height: ComputedLineHeight::Normal,
            text_align: TextAlign::Start,
            text_indent: zero,
            text_decoration_line: TextDecorationLine::NONE,
            text_decoration_color: None,
            text_decoration_style: TextDecorationStyle::Solid,
            text_decoration_thickness: ComputedSize::Auto,
            text_underline_offset: ComputedSize::Auto,
            text_shadow: Arc::new([]),
            counter_reset: Arc::new([]),
            counter_increment: Arc::new([]),
            counter_set: Arc::new([]),
            direction: Direction::Ltr,
            unicode_bidi: UnicodeBidi::Normal,
            text_wrap_mode: TextWrapMode::Wrap,
            list_style_position: ListStylePosition::Outside,
            list_style_image: None,
            background_clip: BackgroundBox::BorderBox,
            background_origin: BackgroundBox::PaddingBox,
            text_fill_color: None,
            text_clip_fallback: None,
            container_type: ContainerType::Normal,
            container_name: Arc::new([]),
            animation_name: Arc::new([]),
            animation_fill_mode: Arc::new([AnimationFillMode::None]),
            animation_iteration_count: Arc::new([Some(1.)]),
            animation_direction: Arc::new([AnimationDirection::Normal]),
            text_decorations_in_effect: Arc::new([]),
            white_space: WhiteSpace::Normal,
            visibility: Visibility::Visible,
            pointer_events: PointerEvents::Auto,
            font_variant_caps: FontVariantCaps::Normal,
            list_style_type: ListStyleType::Disc,
            box_sizing: BoxSizing::ContentBox,
            width: ComputedSize::Auto,
            height: ComputedSize::Auto,
            min_width: ComputedSize::Auto,
            min_height: ComputedSize::Auto,
            max_width: ComputedSize::Auto,
            max_height: ComputedSize::Auto,
            margin: [ComputedSize::ZERO; 4],
            padding: [zero; 4],
            border_width: [3.0; 4],
            border_style: [BorderStyle::None; 4],
            border_color: [Rgba::BLACK; 4],
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            inset: [ComputedSize::Auto; 4],
            z_index: None,
            opacity: 1.0,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Nowrap,
            justify_content: Alignment::Normal,
            align_items: Alignment::Normal,
            align_self: Alignment::Auto,
            align_content: Alignment::Normal,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: ComputedFlexBasis::Auto,
            order: 0,
            row_gap: None,
            column_gap: None,
            custom_properties: CustomProperties(None),
            text_transform: TextTransform::None,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            vertical_align: ComputedVerticalAlign::Keyword(VerticalAlignKeyword::Baseline),
            content: Arc::new(Content::Normal),
            border_collapse: BorderCollapse::Separate,
            border_spacing: (0.0, 0.0),
            caption_side: CaptionSide::Top,
            table_layout: TableLayout::Auto,
            appearance: Appearance::Auto,
            dominant_baseline: DominantBaseline::Auto,
            border_radius: [(
                ComputedLengthPercentage::Px(0.0),
                ComputedLengthPercentage::Px(0.0),
            ); 4],
            box_shadow: Arc::from([]),
            background_image: Arc::from([]),
            background_repeat: (true, true),
            background_position: (
                ComputedLengthPercentage::Percent(0.0),
                ComputedLengthPercentage::Percent(0.0),
            ),
            background_size: ComputedBackgroundSize::Explicit(None, None),
            overflow_wrap: OverflowWrap::Normal,
            word_break: WordBreak::Normal,
            cursor: Cursor::Auto,
            fill: Paint::Color(Color::Rgba(Rgba::BLACK)),
            stroke: Paint::None,
            stroke_width: ComputedLengthPercentage::Px(1.0),
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            grid_template_columns: Arc::default(),
            grid_template_rows: Arc::default(),
            grid_template_areas: Arc::default(),
            grid_auto_columns: Arc::from([AUTO_TRACK]),
            grid_auto_rows: Arc::from([AUTO_TRACK]),
            grid_auto_flow: AutoFlow {
                column: false,
                dense: false,
            },
            grid_row_start: GridLine::Auto,
            grid_row_end: GridLine::Auto,
            grid_column_start: GridLine::Auto,
            grid_column_end: GridLine::Auto,
            justify_items: Alignment::Normal,
            justify_self: Alignment::Auto,
            mask_image: Arc::from([]),
            mask_repeat: (true, true),
            mask_position: (
                ComputedLengthPercentage::Percent(0.0),
                ComputedLengthPercentage::Percent(0.0),
            ),
            mask_size: ComputedBackgroundSize::Explicit(None, None),
            transform: Arc::default(),
            transform_origin: (
                ComputedLengthPercentage::Percent(50.0),
                ComputedLengthPercentage::Percent(50.0),
            ),
            translate: Arc::default(),
            rotate: Arc::default(),
            scale: Arc::default(),
            aspect_ratio: (true, None),
            object_fit: ObjectFit::Fill,
            object_position: (
                ComputedLengthPercentage::Percent(50.0),
                ComputedLengthPercentage::Percent(50.0),
            ),
            outline_width: 3.0,
            outline_style: Some(BorderStyle::None),
            outline_color: Rgba::BLACK,
            outline_offset: 0.0,
            text_overflow: TextOverflow::Clip,
            line_clamp: None,
            box_orient: BoxOrient::Horizontal,
            filter: Arc::from([]),
            clip: None,
            clip_path: None,
            uses_viewport_units: false,
        }
    }

    /// Style for a child before its own declarations apply: inherited properties
    /// come from `self`, the rest are initial.
    pub fn inherit_from(&self) -> Self {
        Self {
            color: self.color,
            font_family: self.font_family.clone(),
            font_size: self.font_size,
            font_weight: self.font_weight,
            font_style: self.font_style,
            line_height: self.line_height,
            text_align: self.text_align,
            text_indent: self.text_indent,
            white_space: self.white_space,
            visibility: self.visibility,
            pointer_events: self.pointer_events,
            font_variant_caps: self.font_variant_caps,
            list_style_type: self.list_style_type,
            text_decorations_in_effect: self.text_decorations_in_effect.clone(),
            text_underline_offset: self.text_underline_offset,
            text_shadow: self.text_shadow.clone(),
            direction: self.direction,
            text_wrap_mode: self.text_wrap_mode,
            list_style_position: self.list_style_position,
            list_style_image: self.list_style_image.clone(),
            text_fill_color: self.text_fill_color,
            text_clip_fallback: self.text_clip_fallback,
            custom_properties: self.custom_properties.clone(),
            text_transform: self.text_transform,
            letter_spacing: self.letter_spacing,
            word_spacing: self.word_spacing,
            border_collapse: self.border_collapse,
            border_spacing: self.border_spacing,
            caption_side: self.caption_side,
            overflow_wrap: self.overflow_wrap,
            word_break: self.word_break,
            cursor: self.cursor,
            fill: self.fill.clone(),
            stroke: self.stroke.clone(),
            stroke_width: self.stroke_width,
            fill_opacity: self.fill_opacity,
            stroke_opacity: self.stroke_opacity,
            ..Self::initial()
        }
    }

    pub fn is_display_none(&self) -> bool {
        self.display == Display::None
    }

    pub fn is_bold(&self) -> bool {
        self.font_weight >= 600
    }

    pub fn used_line_height(&self) -> f32 {
        self.line_height.resolve(self.font_size)
    }

    /// Stable one-line-per-property dump for diagnostics and tests.
    /// Only properties that differ from `ComputedStyle::initial()` are listed.
    pub fn dump_non_initial(&self) -> String {
        // Compare against initial values as computed: border-style none zeroes widths.
        static INITIAL: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let initial = INITIAL.get_or_init(|| {
            let initial = Self {
                border_width: [0.0; 4],
                ..Self::initial()
            };
            LonghandId::ALL
                .iter()
                .map(|&id| initial.serialize(id))
                .collect()
        });
        let mut out = String::new();
        for (&id, initial) in LonghandId::ALL.iter().zip(initial) {
            if id == LonghandId::Custom {
                continue; // Large and inherited; see `custom_property_changes`.
            }
            let v = self.serialize(id);
            if v != *initial {
                let _ = writeln!(out, "{}: {v}", id.name());
            }
        }
        out
    }

    /// Custom properties that differ from `parent`'s, as `--name: value` lines
    /// (`--name: <removed>` when the parent had a value and this style does not).
    pub fn custom_property_changes(&self, parent: Option<&ComputedStyle>) -> String {
        let empty = CustomMap::new();
        let own = self.custom_properties.as_deref().unwrap_or(&empty);
        let inherited = parent
            .and_then(|p| p.custom_properties.as_deref())
            .unwrap_or(&empty);
        if std::ptr::eq(own, inherited) {
            return String::new();
        }
        let mut out = String::new();
        for (name, value) in own.iter() {
            if inherited.get(name) != Some(value) {
                let _ = writeln!(out, "{name}: {value}");
            }
        }
        for name in inherited.keys().filter(|n| !own.contains_key(n)) {
            let _ = writeln!(out, "{name}: <removed>");
        }
        out
    }

    /// Serializes one computed value.
    pub fn serialize(&self, id: LonghandId) -> String {
        use LonghandId as L;
        let side = |i: usize| i;
        match id {
            L::Display => self.display.as_str().into(),
            L::Position => self.position.as_str().into(),
            L::Float => self.float.as_str().into(),
            L::Clear => self.clear.as_str().into(),
            L::Color => self.color.to_string(),
            L::BackgroundColor => self.background_color.to_string(),
            L::FontFamily => self
                .font_family
                .iter()
                .map(|f| match f {
                    FontFamily::Named(n) => format!("\"{n}\""),
                    other => other.name().to_string(),
                })
                .collect::<Vec<_>>()
                .join(", "),
            L::FontSize => format!("{}px", fmt_num(self.font_size)),
            L::FontWeight => self.font_weight.to_string(),
            L::FontStyle => self.font_style.as_str().into(),
            L::LineHeight => match self.line_height {
                ComputedLineHeight::Normal => "normal".into(),
                ComputedLineHeight::Number(n) => fmt_num(n),
                ComputedLineHeight::Px(px) => format!("{}px", fmt_num(px)),
            },
            L::TextAlign => self.text_align.as_str().into(),
            L::TextDecorationColor => self
                .text_decoration_color
                .map_or("currentcolor".into(), |c| c.to_string()),
            L::TextDecorationStyle => self.text_decoration_style.as_str().into(),
            L::TextDecorationThickness => {
                none_if_auto(self.text_decoration_thickness).replace("none", "auto")
            }
            L::TextUnderlineOffset => {
                none_if_auto(self.text_underline_offset).replace("none", "auto")
            }
            L::Direction => self.direction.as_str().into(),
            L::TextWrapMode => self.text_wrap_mode.as_str().into(),
            L::ListStylePosition => self.list_style_position.as_str().into(),
            L::BackgroundClip => self.background_clip.as_str().into(),
            L::ContainerType => self.container_type.as_str().into(),
            L::ContainerName => {
                if self.container_name.is_empty() {
                    "none".into()
                } else {
                    self.container_name.join(" ")
                }
            }
            L::BackgroundOrigin => self.background_origin.as_str().into(),
            L::TextFillColor => self
                .text_fill_color
                .map_or("currentcolor".into(), |c| c.to_string()),
            L::ListStyleImage => format!("{:?}", self.list_style_image),
            L::AnimationName => {
                if self.animation_name.is_empty() {
                    "none".into()
                } else {
                    self.animation_name.join(", ")
                }
            }
            L::AnimationFillMode => self
                .animation_fill_mode
                .iter()
                .map(|f| f.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            L::AnimationIterationCount => self
                .animation_iteration_count
                .iter()
                .map(|c| c.map_or("infinite".into(), fmt_num))
                .collect::<Vec<_>>()
                .join(", "),
            L::AnimationDirection => self
                .animation_direction
                .iter()
                .map(|d| d.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            L::UnicodeBidi => self.unicode_bidi.as_str().into(),
            L::CounterReset | L::CounterIncrement | L::CounterSet => {
                let list = match id {
                    L::CounterReset => &self.counter_reset,
                    L::CounterIncrement => &self.counter_increment,
                    _ => &self.counter_set,
                };
                if list.is_empty() {
                    "none".into()
                } else {
                    list.iter()
                        .map(|(n, v)| format!("{n} {v}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            }
            L::TextShadow => {
                if self.text_shadow.is_empty() {
                    "none".into()
                } else {
                    format!("{:?}", self.text_shadow)
                }
            }
            L::TextIndent => self.text_indent.to_string(),
            L::TextDecorationLine => {
                let t = self.text_decoration_line;
                let mut parts = Vec::new();
                for (flag, name) in [
                    (TextDecorationLine::UNDERLINE, "underline"),
                    (TextDecorationLine::OVERLINE, "overline"),
                    (TextDecorationLine::LINE_THROUGH, "line-through"),
                ] {
                    if t.contains(flag) {
                        parts.push(name);
                    }
                }
                if parts.is_empty() {
                    "none".into()
                } else {
                    parts.join(" ")
                }
            }
            L::WhiteSpace => self.white_space.as_str().into(),
            L::Visibility => self.visibility.as_str().into(),
            L::PointerEvents => self.pointer_events.as_str().into(),
            L::FontVariantCaps => self.font_variant_caps.as_str().into(),
            L::ListStyleType => self.list_style_type.as_str().into(),
            L::BoxSizing => self.box_sizing.as_str().into(),
            L::Width => self.width.to_string(),
            L::Height => self.height.to_string(),
            L::MinWidth => self.min_width.to_string(),
            L::MinHeight => self.min_height.to_string(),
            L::MaxWidth => none_if_auto(self.max_width),
            L::MaxHeight => none_if_auto(self.max_height),
            L::MarginTop => self.margin[side(TOP)].to_string(),
            L::MarginRight => self.margin[RIGHT].to_string(),
            L::MarginBottom => self.margin[BOTTOM].to_string(),
            L::MarginLeft => self.margin[LEFT].to_string(),
            L::PaddingTop => self.padding[TOP].to_string(),
            L::PaddingRight => self.padding[RIGHT].to_string(),
            L::PaddingBottom => self.padding[BOTTOM].to_string(),
            L::PaddingLeft => self.padding[LEFT].to_string(),
            L::BorderTopWidth => format!("{}px", fmt_num(self.border_width[TOP])),
            L::BorderRightWidth => format!("{}px", fmt_num(self.border_width[RIGHT])),
            L::BorderBottomWidth => format!("{}px", fmt_num(self.border_width[BOTTOM])),
            L::BorderLeftWidth => format!("{}px", fmt_num(self.border_width[LEFT])),
            L::BorderTopStyle => self.border_style[TOP].as_str().into(),
            L::BorderRightStyle => self.border_style[RIGHT].as_str().into(),
            L::BorderBottomStyle => self.border_style[BOTTOM].as_str().into(),
            L::BorderLeftStyle => self.border_style[LEFT].as_str().into(),
            L::BorderTopColor => self.border_color[TOP].to_string(),
            L::BorderRightColor => self.border_color[RIGHT].to_string(),
            L::BorderBottomColor => self.border_color[BOTTOM].to_string(),
            L::BorderLeftColor => self.border_color[LEFT].to_string(),
            L::OverflowX => self.overflow_x.as_str().into(),
            L::OverflowY => self.overflow_y.as_str().into(),
            L::Top => self.inset[TOP].to_string(),
            L::Right => self.inset[RIGHT].to_string(),
            L::Bottom => self.inset[BOTTOM].to_string(),
            L::Left => self.inset[LEFT].to_string(),
            L::ZIndex => self.z_index.map_or("auto".into(), |z| z.to_string()),
            L::Opacity => fmt_num(self.opacity),
            L::FlexDirection => self.flex_direction.as_str().into(),
            L::FlexWrap => self.flex_wrap.as_str().into(),
            L::JustifyContent => self.justify_content.as_str().into(),
            L::AlignItems => self.align_items.as_str().into(),
            L::AlignSelf => self.align_self.as_str().into(),
            L::AlignContent => self.align_content.as_str().into(),
            L::FlexGrow => fmt_num(self.flex_grow),
            L::FlexShrink => fmt_num(self.flex_shrink),
            L::FlexBasis => match self.flex_basis {
                ComputedFlexBasis::Auto => "auto".into(),
                ComputedFlexBasis::Content => "content".into(),
                ComputedFlexBasis::LengthPercentage(lp) => lp.to_string(),
            },
            L::Order => self.order.to_string(),
            L::RowGap => self.row_gap.map_or("normal".into(), |g| g.to_string()),
            L::ColumnGap => self.column_gap.map_or("normal".into(), |g| g.to_string()),
            L::TextTransform => self.text_transform.as_str().into(),
            L::LetterSpacing => format!("{}px", fmt_num(self.letter_spacing)),
            L::WordSpacing => format!("{}px", fmt_num(self.word_spacing)),
            L::VerticalAlign => match self.vertical_align {
                ComputedVerticalAlign::Keyword(k) => k.as_str().into(),
                ComputedVerticalAlign::Px(v) => format!("{}px", fmt_num(v)),
            },
            L::Content => format!("{:?}", self.content),
            L::BorderCollapse => self.border_collapse.as_str().into(),
            L::BorderSpacing => format!(
                "{}px {}px",
                fmt_num(self.border_spacing.0),
                fmt_num(self.border_spacing.1)
            ),
            L::CaptionSide => self.caption_side.as_str().into(),
            L::TableLayout => self.table_layout.as_str().into(),
            L::Appearance => self.appearance.as_str().into(),
            L::DominantBaseline => self.dominant_baseline.as_str().into(),
            L::BorderTopLeftRadius
            | L::BorderTopRightRadius
            | L::BorderBottomRightRadius
            | L::BorderBottomLeftRadius => {
                let (h, v) = self.border_radius[corner_index(id)];
                if h == v {
                    h.to_string()
                } else {
                    format!("{h} {v}")
                }
            }
            L::BoxShadow => {
                if self.box_shadow.is_empty() {
                    "none".into()
                } else {
                    format!("{:?}", self.box_shadow)
                }
            }
            L::BackgroundRepeat => format!("{:?}", self.background_repeat),
            L::BackgroundPosition => format!(
                "{} {}",
                self.background_position.0, self.background_position.1
            ),
            L::BackgroundSize => format!("{:?}", self.background_size),
            L::OverflowWrap => self.overflow_wrap.as_str().into(),
            L::GridTemplateColumns => format!("{:?}", self.grid_template_columns.tracks),
            L::GridTemplateRows => format!("{:?}", self.grid_template_rows.tracks),
            L::GridTemplateAreas => format!("{:?}", self.grid_template_areas.areas),
            L::GridAutoColumns => format!("{:?}", self.grid_auto_columns),
            L::GridAutoRows => format!("{:?}", self.grid_auto_rows),
            L::GridAutoFlow => format!("{:?}", self.grid_auto_flow),
            L::GridRowStart => format!("{:?}", self.grid_row_start),
            L::GridRowEnd => format!("{:?}", self.grid_row_end),
            L::GridColumnStart => format!("{:?}", self.grid_column_start),
            L::GridColumnEnd => format!("{:?}", self.grid_column_end),
            L::JustifyItems => self.justify_items.as_str().into(),
            L::JustifySelf => self.justify_self.as_str().into(),
            L::MaskImage => format!("{:?}", self.mask_image),
            L::Transform => format!("{:?}", self.transform),
            L::AspectRatio => format!("{:?}", self.aspect_ratio),
            L::ObjectFit => self.object_fit.as_str().into(),
            L::ObjectPosition => format!("{} {}", self.object_position.0, self.object_position.1),
            L::OutlineWidth => format!("{}px", fmt_num(self.outline_width)),
            L::OutlineStyle => self.outline_style.map_or("auto", |s| s.as_str()).into(),
            L::OutlineColor => self.outline_color.to_string(),
            L::OutlineOffset => format!("{}px", fmt_num(self.outline_offset)),
            L::TextOverflow => self.text_overflow.as_str().into(),
            L::WebkitLineClamp => self.line_clamp.map_or("none".into(), |n| n.to_string()),
            L::WebkitBoxOrient => self.box_orient.as_str().into(),
            L::Filter => format!("{:?}", self.filter),
            L::Clip => format!("{:?}", self.clip),
            L::ClipPath => format!("{:?}", self.clip_path),
            L::TransformOrigin => {
                format!("{} {}", self.transform_origin.0, self.transform_origin.1)
            }
            L::TranslateProperty => format!("{:?}", self.translate),
            L::RotateProperty => format!("{:?}", self.rotate),
            L::ScaleProperty => format!("{:?}", self.scale),
            L::MaskRepeat => format!("{:?}", self.mask_repeat),
            L::MaskPosition => format!("{} {}", self.mask_position.0, self.mask_position.1),
            L::MaskSize => format!("{:?}", self.mask_size),
            L::WordBreak => self.word_break.as_str().into(),
            L::Cursor => self.cursor.as_str().into(),
            L::Fill => self.fill.to_string(),
            L::Stroke => self.stroke.to_string(),
            L::StrokeWidth => self.stroke_width.to_string(),
            L::FillOpacity => fmt_num(self.fill_opacity),
            L::StrokeOpacity => fmt_num(self.stroke_opacity),
            L::BackgroundImage => {
                if self.background_image.is_empty() {
                    "none".into()
                } else {
                    format!("{:?}", self.background_image)
                }
            }
            L::Custom => self
                .custom_properties
                .iter()
                .flat_map(|m| m.iter())
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        }
    }
}

fn none_if_auto(size: ComputedSize) -> String {
    if size.is_auto() {
        "none".into()
    } else {
        size.to_string()
    }
}

/// Inputs to value computation that do not come from declarations.
#[derive(Clone, Copy, Debug)]
pub struct ComputeContext {
    pub root_font_size: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub is_root: bool,
}

fn bolder(w: u16) -> u16 {
    match w {
        0..350 => 400,
        350..550 => 700,
        _ => 900,
    }
}

fn lighter(w: u16) -> u16 {
    match w {
        0..550 => 100,
        550..750 => 400,
        _ => 700,
    }
}

/// The value of longhand `id` from a declaration with `var()` references, given the
/// element's custom properties. Most elements inherit the same custom property map,
/// so results are cached by the identity of the declaration and the map (the entry
/// holds both, so the pointers cannot be reused while it lives).
fn substituted_value(
    id: LonghandId,
    u: &Arc<UnparsedValue>,
    customs: &Option<Arc<CustomMap>>,
) -> DeclValue {
    type Key = (usize, usize, LonghandId);
    type Entry = (Arc<UnparsedValue>, Option<Arc<CustomMap>>, DeclValue);
    thread_local! {
        static CACHE: std::cell::RefCell<crate::FxHashMap<Key, Entry>> = Default::default();
    }
    let key = (
        Arc::as_ptr(u) as usize,
        customs.as_ref().map_or(0, |m| Arc::as_ptr(m) as usize),
        id,
    );
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).map(|e| e.2.clone())) {
        return hit;
    }
    let value = substitute(&u.css, &mut |name| {
        customs.as_deref().and_then(|m| m.get(name).cloned())
    })
    .and_then(|css| parse_declaration_str(&u.property, &css).ok())
    .and_then(|decls| {
        // A logical declaration re-parses as its left-to-right side, which a
        // right-to-left element applied to the mirrored longhand.
        let exact = decls.iter().position(|d| d.id == id);
        let index = exact.or_else(|| decls.iter().position(|d| d.id.mirrored() == id))?;
        decls.into_iter().nth(index).map(|d| d.value)
    })
    .filter(|v| matches!(v, DeclValue::Value(_) | DeclValue::Wide(_)))
    // Invalid at computed-value time: behaves as `unset`.
    .unwrap_or(DeclValue::Wide(CssWide::Unset));
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= 20_000 {
            c.clear();
        }
        c.insert(key, (u.clone(), customs.clone(), value.clone()));
    });
    value
}

/// Applies winning declarations (one per longhand, already cascaded) on top of
/// the inherited/initial starting style.
pub fn compute(
    winners: &[Option<&DeclValue>; LonghandId::COUNT],
    customs: &[&DeclValue],
    parent: &ComputedStyle,
    cx: ComputeContext,
) -> ComputedStyle {
    crate::values::reset_viewport_units_used();
    let mut style = parent.inherit_from();
    if !customs.is_empty() {
        let inherited = parent.custom_properties.as_ref();
        let mut declared: std::collections::BTreeMap<Arc<str>, Option<Arc<str>>> =
            std::collections::BTreeMap::new();
        for decl in customs {
            let DeclValue::Custom { name, value } = decl else {
                continue;
            };
            let value = match value {
                CustomValue::Tokens(v) => Some(v.clone()),
                // Custom properties inherit, so unset/revert/inherit keep the parent's value.
                CustomValue::Wide(CssWide::Initial) => None,
                CustomValue::Wide(_) => inherited.and_then(|m| m.get(name).cloned()),
            };
            declared.insert(name.clone(), value);
        }
        style.custom_properties = CustomProperties(apply_custom_declarations(inherited, &declared));
    }
    // Values with var(): substitute, then parse as the declared property.
    let mut substituted: Vec<(LonghandId, DeclValue)> = Vec::new();
    for &id in LonghandId::ALL {
        if let Some(DeclValue::Unparsed(u)) = winners[id as usize] {
            let value = substituted_value(id, u, &style.custom_properties);
            substituted.push((id, value));
        }
    }
    let initial = ComputedStyle::initial_ref();

    // Resolve CSS-wide keywords to "inherit" or "initial" for a longhand.
    #[derive(PartialEq)]
    enum Action<'a> {
        Skip,
        Inherit,
        Initial,
        Value(&'a Value),
    }
    let action = |id: LonghandId| -> Action<'_> {
        let declared = match winners[id as usize] {
            Some(DeclValue::Unparsed(_)) => {
                substituted.iter().find(|(i, _)| *i == id).map(|(_, v)| v)
            }
            other => other,
        };
        match declared {
            None | Some(DeclValue::Unparsed(_)) | Some(DeclValue::Custom { .. }) => Action::Skip,
            Some(DeclValue::Value(v)) => Action::Value(v.as_ref()),
            Some(DeclValue::Wide(CssWide::Inherit)) => Action::Inherit,
            Some(DeclValue::Wide(CssWide::Initial)) => Action::Initial,
            // `revert` is approximated as `unset` until per-origin rollback lands.
            Some(DeclValue::Wide(_)) => {
                if id.inherited() {
                    Action::Inherit
                } else {
                    Action::Initial
                }
            }
        }
    };

    // font-size first: em units in other properties depend on it.
    match action(LonghandId::FontSize) {
        Action::Skip | Action::Inherit => {}
        Action::Initial => style.font_size = initial.font_size,
        Action::Value(Value::FontSize(size)) => {
            let parent_size = parent.font_size;
            style.font_size = match *size {
                FontSize::Absolute(i) => ABSOLUTE_FONT_SIZES[i as usize],
                FontSize::Larger => parent_size * 1.2,
                FontSize::Smaller => parent_size / 1.2,
                // Percentages and em in font-size are relative to the parent's font size.
                FontSize::LengthPercentage(lp) => lp
                    .compute(&LengthContext {
                        font_size: parent_size,
                        root_font_size: if cx.is_root {
                            initial.font_size
                        } else {
                            cx.root_font_size
                        },
                        viewport_width: cx.viewport_width,
                        viewport_height: cx.viewport_height,
                    })
                    .resolve(parent_size),
            }
            .max(0.0);
        }
        Action::Value(_) => {}
    }
    let lcx = LengthContext {
        font_size: style.font_size,
        root_font_size: if cx.is_root {
            style.font_size
        } else {
            cx.root_font_size
        },
        viewport_width: cx.viewport_width,
        viewport_height: cx.viewport_height,
    };

    // color next: currentcolor in other properties depends on it.
    match action(LonghandId::Color) {
        Action::Skip | Action::Inherit => {}
        Action::Initial => style.color = initial.color,
        Action::Value(Value::Color(c)) => style.color = c.resolve(parent.color),
        Action::Value(_) => {}
    }

    // Initial border and outline colors are currentcolor.
    style.border_color = [style.color; 4];
    style.outline_color = style.color;

    for &id in LonghandId::ALL {
        if matches!(
            id,
            LonghandId::FontSize | LonghandId::Color | LonghandId::Custom
        ) {
            continue;
        }
        match action(id) {
            Action::Skip => {}
            Action::Inherit => copy_property(&mut style, parent, id),
            Action::Initial => {
                let mut init = initial.clone();
                if is_border_color(id) {
                    init.border_color = [style.color; 4];
                }
                copy_property(&mut style, &init, id);
            }
            Action::Value(v) => apply_value(&mut style, id, v, &lcx, parent),
        }
    }

    fixup(&mut style, parent, cx);
    style.uses_viewport_units = crate::values::take_viewport_units_used();
    style
}

fn is_border_color(id: LonghandId) -> bool {
    matches!(
        id,
        LonghandId::BorderTopColor
            | LonghandId::BorderRightColor
            | LonghandId::BorderBottomColor
            | LonghandId::BorderLeftColor
    )
}

fn compute_background_size(size: &BackgroundSize, cx: &LengthContext) -> ComputedBackgroundSize {
    match size {
        BackgroundSize::Cover => ComputedBackgroundSize::Cover,
        BackgroundSize::Contain => ComputedBackgroundSize::Contain,
        BackgroundSize::Explicit(w, h) => {
            ComputedBackgroundSize::Explicit(w.map(|w| w.compute(cx)), h.map(|h| h.compute(cx)))
        }
    }
}

fn compute_images(list: &[Image], current_color: Rgba, cx: &LengthContext) -> Arc<[ComputedImage]> {
    list.iter()
        .filter_map(|image| match image {
            Image::None => None,
            Image::Url(url) => Some(ComputedImage::Url(url.as_str().into())),
            Image::LinearGradient(g) => Some(ComputedImage::LinearGradient {
                direction: g.direction,
                stops: g
                    .stops
                    .iter()
                    .map(|(c, p)| (c.resolve(current_color), p.map(|p| p.compute(cx))))
                    .collect(),
                repeating: g.repeating,
            }),
        })
        .collect()
}

fn corner_index(id: LonghandId) -> usize {
    match id {
        LonghandId::BorderTopLeftRadius => 0,
        LonghandId::BorderTopRightRadius => 1,
        LonghandId::BorderBottomRightRadius => 2,
        _ => 3,
    }
}

fn side_index(id: LonghandId) -> usize {
    use LonghandId as L;
    match id {
        L::MarginTop
        | L::PaddingTop
        | L::BorderTopWidth
        | L::BorderTopStyle
        | L::BorderTopColor
        | L::Top => TOP,
        L::MarginRight
        | L::PaddingRight
        | L::BorderRightWidth
        | L::BorderRightStyle
        | L::BorderRightColor
        | L::Right => RIGHT,
        L::MarginBottom
        | L::PaddingBottom
        | L::BorderBottomWidth
        | L::BorderBottomStyle
        | L::BorderBottomColor
        | L::Bottom => BOTTOM,
        _ => LEFT,
    }
}

/// Copies one property's computed value from `from` (used for inherit/initial).
fn copy_property(style: &mut ComputedStyle, from: &ComputedStyle, id: LonghandId) {
    use LonghandId as L;
    let s = side_index(id);
    match id {
        L::Display => style.display = from.display,
        L::Position => style.position = from.position,
        L::Float => style.float = from.float,
        L::Clear => style.clear = from.clear,
        L::Color => style.color = from.color,
        L::BackgroundColor => style.background_color = from.background_color,
        L::FontFamily => style.font_family = from.font_family.clone(),
        L::FontSize => style.font_size = from.font_size,
        L::FontWeight => style.font_weight = from.font_weight,
        L::FontStyle => style.font_style = from.font_style,
        L::LineHeight => style.line_height = from.line_height,
        L::TextAlign => style.text_align = from.text_align,
        L::TextIndent => style.text_indent = from.text_indent,
        L::TextDecorationLine => style.text_decoration_line = from.text_decoration_line,
        L::TextDecorationColor => style.text_decoration_color = from.text_decoration_color,
        L::TextDecorationStyle => style.text_decoration_style = from.text_decoration_style,
        L::TextDecorationThickness => {
            style.text_decoration_thickness = from.text_decoration_thickness
        }
        L::TextUnderlineOffset => style.text_underline_offset = from.text_underline_offset,
        L::TextShadow => style.text_shadow = from.text_shadow.clone(),
        L::CounterReset => style.counter_reset = from.counter_reset.clone(),
        L::CounterIncrement => style.counter_increment = from.counter_increment.clone(),
        L::CounterSet => style.counter_set = from.counter_set.clone(),
        L::Direction => style.direction = from.direction,
        L::TextWrapMode => style.text_wrap_mode = from.text_wrap_mode,
        L::ListStylePosition => style.list_style_position = from.list_style_position,
        L::BackgroundClip => style.background_clip = from.background_clip,
        L::ContainerType => style.container_type = from.container_type,
        L::ContainerName => style.container_name = from.container_name.clone(),
        L::BackgroundOrigin => style.background_origin = from.background_origin,
        L::TextFillColor => style.text_fill_color = from.text_fill_color,
        L::ListStyleImage => style.list_style_image = from.list_style_image.clone(),
        L::AnimationName => style.animation_name = from.animation_name.clone(),
        L::AnimationFillMode => style.animation_fill_mode = from.animation_fill_mode.clone(),
        L::AnimationIterationCount => {
            style.animation_iteration_count = from.animation_iteration_count.clone()
        }
        L::AnimationDirection => style.animation_direction = from.animation_direction.clone(),
        L::UnicodeBidi => style.unicode_bidi = from.unicode_bidi,
        L::WhiteSpace => style.white_space = from.white_space,
        L::Visibility => style.visibility = from.visibility,
        L::PointerEvents => style.pointer_events = from.pointer_events,
        L::FontVariantCaps => style.font_variant_caps = from.font_variant_caps,
        L::ListStyleType => style.list_style_type = from.list_style_type,
        L::BoxSizing => style.box_sizing = from.box_sizing,
        L::Width => style.width = from.width,
        L::Height => style.height = from.height,
        L::MinWidth => style.min_width = from.min_width,
        L::MinHeight => style.min_height = from.min_height,
        L::MaxWidth => style.max_width = from.max_width,
        L::MaxHeight => style.max_height = from.max_height,
        L::MarginTop | L::MarginRight | L::MarginBottom | L::MarginLeft => {
            style.margin[s] = from.margin[s]
        }
        L::PaddingTop | L::PaddingRight | L::PaddingBottom | L::PaddingLeft => {
            style.padding[s] = from.padding[s]
        }
        L::BorderTopWidth | L::BorderRightWidth | L::BorderBottomWidth | L::BorderLeftWidth => {
            style.border_width[s] = from.border_width[s]
        }
        L::BorderTopStyle | L::BorderRightStyle | L::BorderBottomStyle | L::BorderLeftStyle => {
            style.border_style[s] = from.border_style[s]
        }
        L::BorderTopColor | L::BorderRightColor | L::BorderBottomColor | L::BorderLeftColor => {
            style.border_color[s] = from.border_color[s]
        }
        L::OverflowX => style.overflow_x = from.overflow_x,
        L::OverflowY => style.overflow_y = from.overflow_y,
        L::Top | L::Right | L::Bottom | L::Left => style.inset[s] = from.inset[s],
        L::ZIndex => style.z_index = from.z_index,
        L::Opacity => style.opacity = from.opacity,
        L::FlexDirection => style.flex_direction = from.flex_direction,
        L::FlexWrap => style.flex_wrap = from.flex_wrap,
        L::JustifyContent => style.justify_content = from.justify_content,
        L::AlignItems => style.align_items = from.align_items,
        L::AlignSelf => style.align_self = from.align_self,
        L::AlignContent => style.align_content = from.align_content,
        L::FlexGrow => style.flex_grow = from.flex_grow,
        L::FlexShrink => style.flex_shrink = from.flex_shrink,
        L::FlexBasis => style.flex_basis = from.flex_basis,
        L::Order => style.order = from.order,
        L::RowGap => style.row_gap = from.row_gap,
        L::ColumnGap => style.column_gap = from.column_gap,
        L::TextTransform => style.text_transform = from.text_transform,
        L::LetterSpacing => style.letter_spacing = from.letter_spacing,
        L::WordSpacing => style.word_spacing = from.word_spacing,
        L::VerticalAlign => style.vertical_align = from.vertical_align,
        L::Content => style.content = from.content.clone(),
        L::BorderCollapse => style.border_collapse = from.border_collapse,
        L::BorderSpacing => style.border_spacing = from.border_spacing,
        L::CaptionSide => style.caption_side = from.caption_side,
        L::TableLayout => style.table_layout = from.table_layout,
        L::Appearance => style.appearance = from.appearance,
        L::DominantBaseline => style.dominant_baseline = from.dominant_baseline,
        L::BorderTopLeftRadius
        | L::BorderTopRightRadius
        | L::BorderBottomRightRadius
        | L::BorderBottomLeftRadius => {
            style.border_radius[corner_index(id)] = from.border_radius[corner_index(id)]
        }
        L::BoxShadow => style.box_shadow = from.box_shadow.clone(),
        L::BackgroundImage => style.background_image = from.background_image.clone(),
        L::BackgroundRepeat => style.background_repeat = from.background_repeat,
        L::BackgroundPosition => style.background_position = from.background_position,
        L::BackgroundSize => style.background_size = from.background_size,
        L::OverflowWrap => style.overflow_wrap = from.overflow_wrap,
        L::GridTemplateColumns => style.grid_template_columns = from.grid_template_columns.clone(),
        L::GridTemplateRows => style.grid_template_rows = from.grid_template_rows.clone(),
        L::GridTemplateAreas => style.grid_template_areas = from.grid_template_areas.clone(),
        L::GridAutoColumns => style.grid_auto_columns = from.grid_auto_columns.clone(),
        L::GridAutoRows => style.grid_auto_rows = from.grid_auto_rows.clone(),
        L::GridAutoFlow => style.grid_auto_flow = from.grid_auto_flow,
        L::GridRowStart => style.grid_row_start = from.grid_row_start.clone(),
        L::GridRowEnd => style.grid_row_end = from.grid_row_end.clone(),
        L::GridColumnStart => style.grid_column_start = from.grid_column_start.clone(),
        L::GridColumnEnd => style.grid_column_end = from.grid_column_end.clone(),
        L::JustifyItems => style.justify_items = from.justify_items,
        L::JustifySelf => style.justify_self = from.justify_self,
        L::MaskImage => style.mask_image = from.mask_image.clone(),
        L::Transform => style.transform = from.transform.clone(),
        L::AspectRatio => style.aspect_ratio = from.aspect_ratio,
        L::ObjectFit => style.object_fit = from.object_fit,
        L::ObjectPosition => style.object_position = from.object_position,
        L::OutlineWidth => style.outline_width = from.outline_width,
        L::OutlineStyle => style.outline_style = from.outline_style,
        L::OutlineColor => style.outline_color = from.outline_color,
        L::OutlineOffset => style.outline_offset = from.outline_offset,
        L::TextOverflow => style.text_overflow = from.text_overflow,
        L::WebkitLineClamp => style.line_clamp = from.line_clamp,
        L::WebkitBoxOrient => style.box_orient = from.box_orient,
        L::Filter => style.filter = from.filter.clone(),
        L::Clip => style.clip = from.clip,
        L::ClipPath => style.clip_path = from.clip_path,
        L::TransformOrigin => style.transform_origin = from.transform_origin,
        L::TranslateProperty => style.translate = from.translate.clone(),
        L::RotateProperty => style.rotate = from.rotate.clone(),
        L::ScaleProperty => style.scale = from.scale.clone(),
        L::MaskRepeat => style.mask_repeat = from.mask_repeat,
        L::MaskPosition => style.mask_position = from.mask_position,
        L::MaskSize => style.mask_size = from.mask_size,
        L::WordBreak => style.word_break = from.word_break,
        L::Cursor => style.cursor = from.cursor,
        L::Fill => style.fill = from.fill.clone(),
        L::Stroke => style.stroke = from.stroke.clone(),
        L::StrokeWidth => style.stroke_width = from.stroke_width,
        L::FillOpacity => style.fill_opacity = from.fill_opacity,
        L::StrokeOpacity => style.stroke_opacity = from.stroke_opacity,
        L::Custom => style.custom_properties = from.custom_properties.clone(),
    }
}

fn apply_value(
    style: &mut ComputedStyle,
    id: LonghandId,
    value: &Value,
    cx: &LengthContext,
    parent: &ComputedStyle,
) {
    use LonghandId as L;
    let s = side_index(id);
    match (id, value) {
        (L::Display, Value::Display(v)) => style.display = *v,
        (L::Position, Value::Position(v)) => style.position = *v,
        (L::Float, Value::Float(v)) => style.float = *v,
        (L::Clear, Value::Clear(v)) => style.clear = *v,
        (L::BackgroundColor, Value::Color(c)) => style.background_color = c.resolve(style.color),
        (
            L::BorderTopColor | L::BorderRightColor | L::BorderBottomColor | L::BorderLeftColor,
            Value::Color(c),
        ) => style.border_color[s] = c.resolve(style.color),
        (L::FontFamily, Value::FontFamily(f)) => style.font_family = f.clone(),
        (L::FontWeight, Value::FontWeight(w)) => {
            style.font_weight = match *w {
                FontWeight::Absolute(w) => w,
                FontWeight::Bolder => bolder(parent.font_weight),
                FontWeight::Lighter => lighter(parent.font_weight),
            }
        }
        (L::FontStyle, Value::FontStyle(v)) => style.font_style = *v,
        (L::LineHeight, Value::LineHeight(v)) => {
            style.line_height = match *v {
                LineHeight::Normal => ComputedLineHeight::Normal,
                LineHeight::Number(n) => {
                    ComputedLineHeight::Number(crate::values::finite_number(n))
                }
                LineHeight::LengthPercentage(lp) => {
                    ComputedLineHeight::Px(lp.compute(cx).resolve(style.font_size))
                }
            }
        }
        (L::TextAlign, Value::TextAlign(v)) => {
            style.text_align = match v {
                // match-parent resolves start/end against the parent's direction (always ltr for now).
                TextAlign::MatchParent => match parent.text_align {
                    TextAlign::Start => TextAlign::Left,
                    TextAlign::End => TextAlign::Right,
                    other => other,
                },
                other => *other,
            }
        }
        (L::TextIndent, Value::LengthPercentage(lp)) => style.text_indent = lp.compute(cx),
        (L::TextDecorationLine, Value::TextDecorationLine(v)) => style.text_decoration_line = *v,
        (L::WhiteSpace, Value::WhiteSpace(v)) => style.white_space = *v,
        (L::Visibility, Value::Visibility(v)) => style.visibility = *v,
        (L::PointerEvents, Value::PointerEvents(v)) => style.pointer_events = *v,
        (L::FontVariantCaps, Value::FontVariantCaps(v)) => style.font_variant_caps = *v,
        (L::ListStyleType, Value::ListStyleType(v)) => style.list_style_type = *v,
        (L::BoxSizing, Value::BoxSizing(v)) => style.box_sizing = *v,
        (L::Width, Value::Size(v)) => style.width = v.compute(cx),
        (L::Height, Value::Size(v)) => style.height = v.compute(cx),
        (L::MinWidth, Value::Size(v)) => style.min_width = v.compute(cx),
        (L::MinHeight, Value::Size(v)) => style.min_height = v.compute(cx),
        (L::MaxWidth, Value::Size(v)) => style.max_width = v.compute(cx),
        (L::MaxHeight, Value::Size(v)) => style.max_height = v.compute(cx),
        (L::MarginTop | L::MarginRight | L::MarginBottom | L::MarginLeft, Value::Size(v)) => {
            style.margin[s] = v.compute(cx)
        }
        (L::Top | L::Right | L::Bottom | L::Left, Value::Size(v)) => style.inset[s] = v.compute(cx),
        (
            L::PaddingTop | L::PaddingRight | L::PaddingBottom | L::PaddingLeft,
            Value::LengthPercentage(v),
        ) => style.padding[s] = v.compute(cx),
        (
            L::BorderTopWidth | L::BorderRightWidth | L::BorderBottomWidth | L::BorderLeftWidth,
            Value::BorderWidth(l),
        ) => {
            // Snap to device pixels as browsers do for borders at 1x.
            let px = l.to_px(cx);
            style.border_width[s] = if px > 0.0 && px < 1.0 {
                1.0
            } else {
                px.floor()
            };
        }
        (
            L::BorderTopStyle | L::BorderRightStyle | L::BorderBottomStyle | L::BorderLeftStyle,
            Value::BorderStyle(v),
        ) => style.border_style[s] = *v,
        (L::OverflowX, Value::Overflow(v)) => style.overflow_x = *v,
        (L::OverflowY, Value::Overflow(v)) => style.overflow_y = *v,
        (L::ZIndex, Value::ZIndex(v)) => style.z_index = *v,
        (L::Opacity, Value::Opacity(v)) => style.opacity = *v,
        (L::FlexDirection, Value::FlexDirection(v)) => style.flex_direction = *v,
        (L::FlexWrap, Value::FlexWrap(v)) => style.flex_wrap = *v,
        (L::JustifyContent, Value::Alignment(v)) => style.justify_content = *v,
        (L::AlignItems, Value::Alignment(v)) => style.align_items = *v,
        (L::AlignSelf, Value::Alignment(v)) => style.align_self = *v,
        (L::AlignContent, Value::Alignment(v)) => style.align_content = *v,
        (L::FlexGrow, Value::Number(v)) => style.flex_grow = crate::values::finite_number(*v),
        (L::FlexShrink, Value::Number(v)) => style.flex_shrink = crate::values::finite_number(*v),
        (L::FlexBasis, Value::FlexBasis(v)) => {
            style.flex_basis = match v {
                FlexBasis::Auto => ComputedFlexBasis::Auto,
                FlexBasis::Content => ComputedFlexBasis::Content,
                FlexBasis::LengthPercentage(lp) => {
                    ComputedFlexBasis::LengthPercentage(lp.compute(cx))
                }
            }
        }
        (L::Order, Value::Integer(v)) => style.order = *v,
        (L::TextTransform, Value::TextTransform(v)) => style.text_transform = *v,
        (L::LetterSpacing, Value::Spacing(v)) => {
            style.letter_spacing = v.map_or(0.0, |l| l.compute(cx).resolve(style.font_size))
        }
        (L::WordSpacing, Value::Spacing(v)) => {
            style.word_spacing = v.map_or(0.0, |l| l.compute(cx).resolve(style.font_size))
        }
        (L::VerticalAlign, Value::VerticalAlign(v)) => {
            style.vertical_align = match v {
                VerticalAlign::Keyword(k) => ComputedVerticalAlign::Keyword(*k),
                // Percentages refer to the element's own line-height.
                VerticalAlign::LengthPercentage(lp) => ComputedVerticalAlign::Px(
                    lp.compute(cx)
                        .resolve(style.line_height.resolve(style.font_size)),
                ),
            }
        }
        (L::Content, Value::Content(c)) => style.content = Arc::new(c.clone()),
        (L::BorderCollapse, Value::BorderCollapse(v)) => style.border_collapse = *v,
        (L::BorderSpacing, Value::BorderSpacing(h, v)) => {
            style.border_spacing = (h.to_px(cx), v.to_px(cx))
        }
        (L::CaptionSide, Value::CaptionSide(v)) => style.caption_side = *v,
        (L::TableLayout, Value::TableLayout(v)) => style.table_layout = *v,
        (L::Appearance, Value::Appearance(v)) => style.appearance = *v,
        (L::DominantBaseline, Value::DominantBaseline(v)) => style.dominant_baseline = *v,
        (
            L::BorderTopLeftRadius
            | L::BorderTopRightRadius
            | L::BorderBottomRightRadius
            | L::BorderBottomLeftRadius,
            Value::Radius(h, v),
        ) => style.border_radius[corner_index(id)] = (h.compute(cx), v.compute(cx)),
        (L::TextDecorationColor, Value::Color(c)) => {
            style.text_decoration_color = match c {
                Color::CurrentColor => None,
                c => Some(c.resolve(style.color)),
            }
        }
        (L::TextDecorationStyle, Value::TextDecorationStyle(v)) => style.text_decoration_style = *v,
        (L::TextDecorationThickness, Value::Size(v)) => {
            style.text_decoration_thickness = v.compute(cx)
        }
        (L::TextUnderlineOffset, Value::Size(v)) => style.text_underline_offset = v.compute(cx),
        (L::Direction, Value::Direction(v)) => style.direction = *v,
        (L::TextWrapMode, Value::TextWrapMode(v)) => style.text_wrap_mode = *v,
        (L::ListStylePosition, Value::ListStylePosition(v)) => style.list_style_position = *v,
        (L::BackgroundClip, Value::BackgroundBox(v)) => style.background_clip = *v,
        (L::ContainerType, Value::ContainerType(v)) => style.container_type = *v,
        (L::ContainerName, Value::Names(v)) => {
            style.container_name = v.iter().map(|n| Arc::from(n.as_str())).collect()
        }
        (L::BackgroundOrigin, Value::BackgroundBox(v)) => style.background_origin = *v,
        (L::TextFillColor, Value::Color(c)) => {
            style.text_fill_color = match c {
                Color::CurrentColor => None,
                c => Some(c.resolve(style.color)),
            }
        }
        (L::ListStyleImage, Value::Images(list)) => {
            style.list_style_image = compute_images(list, style.color, cx).first().cloned()
        }
        (L::AnimationName, Value::AnimationNames(names)) => {
            // A single `none` means no animations; `none` among several is a placeholder.
            style.animation_name = if names.len() == 1 && names[0].eq_ignore_ascii_case("none") {
                Arc::new([])
            } else {
                names.iter().map(|n| Arc::from(n.as_str())).collect()
            }
        }
        (L::AnimationFillMode, Value::FillModes(v)) => {
            style.animation_fill_mode = v.as_slice().into()
        }
        (L::AnimationIterationCount, Value::IterationCounts(v)) => {
            style.animation_iteration_count = v.as_slice().into()
        }
        (L::AnimationDirection, Value::AnimationDirections(v)) => {
            style.animation_direction = v.as_slice().into()
        }
        (L::UnicodeBidi, Value::UnicodeBidi(v)) => style.unicode_bidi = *v,
        (L::CounterReset | L::CounterIncrement | L::CounterSet, Value::Counters(list)) => {
            let list: Arc<[(Arc<str>, i32)]> = list
                .iter()
                .map(|(n, v)| (Arc::from(n.as_str()), *v))
                .collect();
            match id {
                L::CounterReset => style.counter_reset = list,
                L::CounterIncrement => style.counter_increment = list,
                _ => style.counter_set = list,
            }
        }
        (L::TextShadow, Value::Shadows(list)) => {
            style.text_shadow = list
                .iter()
                .map(|sh| ComputedShadow {
                    inset: false,
                    x: sh.x.to_px(cx),
                    y: sh.y.to_px(cx),
                    blur: sh.blur.to_px(cx).max(0.0),
                    spread: 0.,
                    color: sh.color.unwrap_or(Color::CurrentColor).resolve(style.color),
                })
                .collect()
        }
        (L::BoxShadow, Value::Shadows(list)) => {
            style.box_shadow = list
                .iter()
                .map(|sh| ComputedShadow {
                    inset: sh.inset,
                    x: sh.x.to_px(cx),
                    y: sh.y.to_px(cx),
                    blur: sh.blur.to_px(cx).max(0.0),
                    spread: sh.spread.to_px(cx),
                    color: sh.color.unwrap_or(Color::CurrentColor).resolve(style.color),
                })
                .collect()
        }
        (L::BackgroundRepeat, Value::BackgroundRepeat(x, y)) => style.background_repeat = (*x, *y),
        (L::MaskRepeat, Value::BackgroundRepeat(x, y)) => style.mask_repeat = (*x, *y),
        (L::Transform, Value::Transform(t)) => {
            style.transform = Arc::new(crate::transform::compute(t, cx))
        }
        (L::AspectRatio, Value::AspectRatio(auto, ratio)) => {
            // `1e30 / 1e-30` is infinite in f32; keep ratios within the length range.
            let max = crate::values::MAX_PX;
            let ratio = ratio.filter(|r| *r > 0.0).map(|r| r.clamp(1.0 / max, max));
            style.aspect_ratio = (*auto, ratio)
        }
        (L::ObjectFit, Value::ObjectFit(v)) => style.object_fit = *v,
        (L::ObjectPosition, Value::BackgroundPosition(x, y)) => {
            style.object_position = (x.compute(cx), y.compute(cx))
        }
        (L::OutlineWidth, Value::BorderWidth(l)) => style.outline_width = l.to_px(cx).max(0.0),
        (L::OutlineStyle, Value::OutlineStyle(v)) => style.outline_style = *v,
        (L::OutlineColor, Value::Color(c)) => style.outline_color = c.resolve(style.color),
        (L::OutlineOffset, Value::BorderWidth(l)) => style.outline_offset = l.to_px(cx),
        (L::TextOverflow, Value::TextOverflow(v)) => style.text_overflow = *v,
        (L::WebkitLineClamp, Value::LineClamp(v)) => style.line_clamp = *v,
        (L::WebkitBoxOrient, Value::BoxOrient(v)) => style.box_orient = *v,
        (L::Clip, Value::ClipRect(sides)) => {
            style.clip = sides.map(|sides| sides.map(|s| s.map(|l| l.to_px(cx))))
        }
        (L::ClipPath, Value::ClipInset(sides)) => {
            style.clip_path = sides.as_ref().map(|sides| sides.map(|s| s.compute(cx)))
        }
        (L::Filter, Value::Filter(list)) => {
            style.filter = list
                .iter()
                .map(|f| match *f {
                    FilterFn::Blur(l) => FilterFn::Blur(l.to_px(cx)),
                    FilterFn::Brightness(v) => FilterFn::Brightness(v),
                    FilterFn::Contrast(v) => FilterFn::Contrast(v),
                    FilterFn::Grayscale(v) => FilterFn::Grayscale(v),
                    FilterFn::HueRotate(v) => FilterFn::HueRotate(v),
                    FilterFn::Invert(v) => FilterFn::Invert(v),
                    FilterFn::Opacity(v) => FilterFn::Opacity(v),
                    FilterFn::Saturate(v) => FilterFn::Saturate(v),
                    FilterFn::Sepia(v) => FilterFn::Sepia(v),
                    FilterFn::DropShadow(x, y, b, c) => FilterFn::DropShadow(
                        x.to_px(cx),
                        y.to_px(cx),
                        b.to_px(cx),
                        Some(Color::Rgba(
                            c.unwrap_or(Color::CurrentColor).resolve(style.color),
                        )),
                    ),
                })
                .collect()
        }
        (L::TranslateProperty, Value::Transform(t)) => {
            style.translate = Arc::new(crate::transform::compute(t, cx))
        }
        (L::RotateProperty, Value::Transform(t)) => {
            style.rotate = Arc::new(crate::transform::compute(t, cx))
        }
        (L::ScaleProperty, Value::Transform(t)) => {
            style.scale = Arc::new(crate::transform::compute(t, cx))
        }
        (L::TransformOrigin, Value::BackgroundPosition(x, y)) => {
            style.transform_origin = (x.compute(cx), y.compute(cx))
        }
        (L::MaskPosition, Value::BackgroundPosition(x, y)) => {
            style.mask_position = (x.compute(cx), y.compute(cx))
        }
        (L::MaskSize, Value::BackgroundSize(size)) => {
            style.mask_size = compute_background_size(size, cx)
        }
        (L::MaskImage, Value::Images(list)) => {
            style.mask_image = compute_images(list, style.color, cx)
        }
        (L::BackgroundPosition, Value::BackgroundPosition(x, y)) => {
            style.background_position = (x.compute(cx), y.compute(cx))
        }
        (L::OverflowWrap, Value::OverflowWrap(v)) => style.overflow_wrap = *v,
        (L::GridTemplateColumns, Value::TrackList(t)) => {
            style.grid_template_columns = Arc::new(crate::grid::compute_track_list(t, cx))
        }
        (L::GridTemplateRows, Value::TrackList(t)) => {
            style.grid_template_rows = Arc::new(crate::grid::compute_track_list(t, cx))
        }
        (L::GridTemplateAreas, Value::TemplateAreas(a)) => {
            style.grid_template_areas = Arc::new((**a).clone())
        }
        (L::GridAutoColumns, Value::AutoTracks(t)) => {
            style.grid_auto_columns = t
                .iter()
                .map(|t| crate::grid::compute_track(t, cx))
                .collect()
        }
        (L::GridAutoRows, Value::AutoTracks(t)) => {
            style.grid_auto_rows = t
                .iter()
                .map(|t| crate::grid::compute_track(t, cx))
                .collect()
        }
        (L::GridAutoFlow, Value::AutoFlow(f)) => style.grid_auto_flow = *f,
        (L::GridRowStart, Value::GridLine(l)) => style.grid_row_start = l.clone(),
        (L::GridRowEnd, Value::GridLine(l)) => style.grid_row_end = l.clone(),
        (L::GridColumnStart, Value::GridLine(l)) => style.grid_column_start = l.clone(),
        (L::GridColumnEnd, Value::GridLine(l)) => style.grid_column_end = l.clone(),
        (L::JustifyItems, Value::Alignment(v)) => style.justify_items = *v,
        (L::JustifySelf, Value::Alignment(v)) => style.justify_self = *v,
        (L::WordBreak, Value::WordBreak(v)) => style.word_break = *v,
        (L::Cursor, Value::Cursor(v)) => style.cursor = *v,
        (L::Fill, Value::Paint(p)) => style.fill = p.clone(),
        (L::Stroke, Value::Paint(p)) => style.stroke = p.clone(),
        (L::StrokeWidth, Value::LengthPercentage(lp)) => style.stroke_width = lp.compute(cx),
        (L::FillOpacity, Value::Opacity(v)) => style.fill_opacity = *v,
        (L::StrokeOpacity, Value::Opacity(v)) => style.stroke_opacity = *v,
        (L::BackgroundSize, Value::BackgroundSize(size)) => {
            style.background_size = compute_background_size(size, cx)
        }
        (L::BackgroundImage, Value::Images(list)) => {
            style.background_image = compute_images(list, style.color, cx)
        }
        (L::RowGap, Value::Gap(v)) => style.row_gap = v.map(|g| g.compute(cx)),
        (L::ColumnGap, Value::Gap(v)) => style.column_gap = v.map(|g| g.compute(cx)),
        (id, value) => debug_assert!(false, "mismatched value {value:?} for {id:?}"),
    }
}

/// Cross-property adjustments that happen at computed-value time.
fn fixup(style: &mut ComputedStyle, parent: &ComputedStyle, cx: ComputeContext) {
    for i in 0..4 {
        if matches!(
            style.border_style[i],
            BorderStyle::None | BorderStyle::Hidden
        ) {
            style.border_width[i] = 0.0;
        }
    }
    if matches!(
        style.outline_style,
        Some(BorderStyle::None | BorderStyle::Hidden)
    ) {
        style.outline_width = 0.0;
    }
    // Legacy `-webkit-box`: a vertical one is a block container, where
    // `-webkit-line-clamp` applies; a horizontal one is a flex row.
    let vertical = matches!(style.box_orient, BoxOrient::Vertical | BoxOrient::BlockAxis);
    style.display = match (style.display, vertical) {
        (Display::WebkitBox, true) => Display::FlowRoot,
        (Display::WebkitBox, false) => Display::Flex,
        (Display::WebkitInlineBox, true) => Display::InlineBlock,
        (Display::WebkitInlineBox, false) => Display::InlineFlex,
        (display, _) => {
            style.line_clamp = None;
            display
        }
    };
    if !vertical {
        style.line_clamp = None;
    }
    // Blockification: root element, floats, absolutely positioned boxes and
    // flex and grid items (CSS Display 3 §2.7).
    let item = matches!(
        parent.display,
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
    ) && !cx.is_root;
    if cx.is_root
        || item
        || style.float != Float::None
        || matches!(style.position, Position::Absolute | Position::Fixed)
    {
        style.inline_static = style.display.is_inline_level();
        style.display = style.display.blockify();
    }
    if matches!(style.position, Position::Absolute | Position::Fixed) {
        style.float = Float::None;
    }
    // overflow: visible/clip pair with a scrollable axis.
    let scrollable =
        |o: Overflow| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
    let adjust = |o: Overflow| match o {
        Overflow::Visible => Overflow::Auto,
        Overflow::Clip => Overflow::Hidden,
        other => other,
    };
    if scrollable(style.overflow_x) && !scrollable(style.overflow_y) {
        style.overflow_y = adjust(style.overflow_y);
    } else if scrollable(style.overflow_y) && !scrollable(style.overflow_x) {
        style.overflow_x = adjust(style.overflow_x);
    }
    // text-align start/end map to physical sides for horizontal ltr text.
    if style.background_clip == BackgroundBox::Text {
        let first_stop = style.background_image.iter().find_map(|image| match image {
            ComputedImage::LinearGradient { stops, .. } => stops.first().map(|s| s.0),
            _ => None,
        });
        let color = (style.background_color.a > 0).then_some(style.background_color);
        style.text_clip_fallback = first_stop.or(color).or(style.text_clip_fallback);
    }
    style.text_decorations_in_effect = if style.display == Display::None {
        Arc::new([])
    } else if style.text_decoration_line == TextDecorationLine::NONE {
        parent.text_decorations_in_effect.clone()
    } else {
        // Percentages are of 1em (CSS Text Decoration 4 §3.3).
        let em = style.font_size;
        let own = TextDecoration {
            lines: style.text_decoration_line,
            color: style.text_decoration_color.unwrap_or(style.color),
            style: style.text_decoration_style,
            thickness: style.text_decoration_thickness.resolve(em),
            underline_offset: style.text_underline_offset.resolve(em),
        };
        parent
            .text_decorations_in_effect
            .iter()
            .copied()
            .chain(std::iter::once(own))
            .collect()
    };
}
