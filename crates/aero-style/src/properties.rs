//! Longhand property ids, specified values, and declaration parsing including shorthands.
use crate::values::{
    Color, Length, LengthPercentage, LengthPercentageAuto, ParseResult, invalid, parse_length,
};
use cssparser::{Delimiter, Parser, Token, match_ignore_ascii_case};
use std::sync::Arc;

macro_rules! keyword_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $css:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }
        impl $name {
            pub fn from_ident(ident: &str) -> Option<Self> {
                match_ignore_ascii_case! { ident, $($css => Some(Self::$variant),)+ _ => None }
            }
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $css),+ }
            }
            pub fn parse<'i>(input: &mut Parser<'i>) -> ParseResult<Self> {
                let ident = input.expect_ident()?;
                Self::from_ident(ident).ok_or_else(|| crate::values::err())
            }
        }
    };
}

keyword_enum!(Display {
    None = "none", Inline = "inline", Block = "block", InlineBlock = "inline-block",
    ListItem = "list-item", FlowRoot = "flow-root", Contents = "contents",
    Flex = "flex", InlineFlex = "inline-flex", Grid = "grid", InlineGrid = "inline-grid",
    Table = "table", InlineTable = "inline-table", TableRowGroup = "table-row-group",
    TableHeaderGroup = "table-header-group", TableFooterGroup = "table-footer-group",
    TableRow = "table-row", TableCell = "table-cell", TableColumnGroup = "table-column-group",
    TableColumn = "table-column", TableCaption = "table-caption",
    WebkitBox = "-webkit-box", WebkitInlineBox = "-webkit-inline-box",
});

impl Display {
    pub fn is_inline_level(self) -> bool {
        matches!(
            self,
            Self::Inline
                | Self::InlineBlock
                | Self::InlineFlex
                | Self::InlineGrid
                | Self::InlineTable
                | Self::WebkitInlineBox
        )
    }
    /// CSS Display §2.7 blockification.
    pub fn blockify(self) -> Self {
        match self {
            Self::Inline | Self::InlineBlock => Self::Block,
            Self::InlineFlex => Self::Flex,
            Self::InlineGrid => Self::Grid,
            Self::InlineTable => Self::Table,
            Self::WebkitInlineBox => Self::WebkitBox,
            Self::TableRowGroup
            | Self::TableHeaderGroup
            | Self::TableFooterGroup
            | Self::TableRow
            | Self::TableCell
            | Self::TableColumnGroup
            | Self::TableColumn
            | Self::TableCaption => Self::Block,
            other => other,
        }
    }
}

keyword_enum!(Position { Static = "static", Relative = "relative", Absolute = "absolute", Fixed = "fixed", Sticky = "sticky" });
keyword_enum!(Float { None = "none", Left = "left", Right = "right", InlineStart = "inline-start", InlineEnd = "inline-end" });
keyword_enum!(Clear { None = "none", Left = "left", Right = "right", Both = "both", InlineStart = "inline-start", InlineEnd = "inline-end" });
keyword_enum!(FontStyle { Normal = "normal", Italic = "italic", Oblique = "oblique" });
keyword_enum!(TextAlign {
    Start = "start", End = "end", Left = "left", Right = "right", Center = "center",
    Justify = "justify", MatchParent = "match-parent", WebkitCenter = "-webkit-center",
});
keyword_enum!(WhiteSpace {
    Normal = "normal", Pre = "pre", Nowrap = "nowrap", PreWrap = "pre-wrap",
    PreLine = "pre-line", BreakSpaces = "break-spaces",
});
keyword_enum!(Visibility { Visible = "visible", Hidden = "hidden", Collapse = "collapse" });
keyword_enum!(
    /// `pointer-events`; the SVG values only differ from `auto` for SVG content.
    PointerEvents {
        Auto = "auto", None = "none", VisiblePainted = "visiblepainted", VisibleFill = "visiblefill",
        VisibleStroke = "visiblestroke", Visible = "visible", Painted = "painted", Fill = "fill",
        Stroke = "stroke", All = "all", BoundingBox = "bounding-box",
    }
);
keyword_enum!(ListStyleType {
    None = "none", Disc = "disc", Circle = "circle", Square = "square", Decimal = "decimal",
    DecimalLeadingZero = "decimal-leading-zero", LowerAlpha = "lower-alpha", UpperAlpha = "upper-alpha",
    LowerLatin = "lower-latin", UpperLatin = "upper-latin", LowerRoman = "lower-roman",
    UpperRoman = "upper-roman", LowerGreek = "lower-greek", DisclosureOpen = "disclosure-open",
    DisclosureClosed = "disclosure-closed", ArabicIndic = "arabic-indic", Persian = "persian",
    Devanagari = "devanagari", Bengali = "bengali", Gurmukhi = "gurmukhi", Gujarati = "gujarati",
    Oriya = "oriya", Tamil = "tamil", Telugu = "telugu", Kannada = "kannada",
    Malayalam = "malayalam", Thai = "thai", Lao = "lao", Tibetan = "tibetan", Myanmar = "myanmar",
    Khmer = "khmer", Mongolian = "mongolian", Meetei = "meetei", OlChiki = "ol-chiki",
    Santali = "santali", CjkDecimal = "cjk-decimal",
});

impl ListStyleType {
    /// The zero digit of a decimal numeric counter style (CSS Counter Styles 3 §7.1.2).
    pub fn zero_digit(self) -> Option<char> {
        use ListStyleType::*;
        Some(match self {
            ArabicIndic => '\u{0660}',
            Persian => '\u{06F0}',
            Devanagari => '\u{0966}',
            Bengali => '\u{09E6}',
            Gurmukhi => '\u{0A66}',
            Gujarati => '\u{0AE6}',
            Oriya => '\u{0B66}',
            Tamil => '\u{0BE6}',
            Telugu => '\u{0C66}',
            Kannada => '\u{0CE6}',
            Malayalam => '\u{0D66}',
            Thai => '\u{0E50}',
            Lao => '\u{0ED0}',
            Tibetan => '\u{0F20}',
            Myanmar => '\u{1040}',
            Khmer => '\u{17E0}',
            Mongolian => '\u{1810}',
            Meetei => '\u{ABF0}',
            OlChiki | Santali => '\u{1C50}',
            _ => return Option::None,
        })
    }
}
keyword_enum!(BoxSizing { ContentBox = "content-box", BorderBox = "border-box" });
keyword_enum!(Direction { Ltr = "ltr", Rtl = "rtl" });
keyword_enum!(TextWrapMode { Wrap = "wrap", Nowrap = "nowrap" });
keyword_enum!(ListStylePosition { Outside = "outside", Inside = "inside" });
keyword_enum!(ContainerType { Normal = "normal", Size = "size", InlineSize = "inline-size" });
keyword_enum!(BackgroundBox {
    BorderBox = "border-box", PaddingBox = "padding-box", ContentBox = "content-box", Text = "text",
});
keyword_enum!(AnimationFillMode {
    None = "none", Forwards = "forwards", Backwards = "backwards", Both = "both",
});
keyword_enum!(AnimationDirection {
    Normal = "normal", Reverse = "reverse", Alternate = "alternate",
    AlternateReverse = "alternate-reverse",
});
keyword_enum!(UnicodeBidi {
    Normal = "normal", Embed = "embed", Isolate = "isolate", BidiOverride = "bidi-override",
    IsolateOverride = "isolate-override", Plaintext = "plaintext",
});
keyword_enum!(TextDecorationStyle {
    Solid = "solid", Double = "double", Dotted = "dotted", Dashed = "dashed", Wavy = "wavy",
});
keyword_enum!(BorderStyle {
    None = "none", Hidden = "hidden", Dotted = "dotted", Dashed = "dashed", Solid = "solid",
    Double = "double", Groove = "groove", Ridge = "ridge", Inset = "inset", Outset = "outset",
});
keyword_enum!(Overflow { Visible = "visible", Hidden = "hidden", Clip = "clip", Scroll = "scroll", Auto = "auto" });
keyword_enum!(FlexDirection { Row = "row", RowReverse = "row-reverse", Column = "column", ColumnReverse = "column-reverse" });
keyword_enum!(FlexWrap { Nowrap = "nowrap", Wrap = "wrap", WrapReverse = "wrap-reverse" });
keyword_enum!(
    /// Box Alignment keywords shared by justify-content, align-items/self/content.
    Alignment {
    Normal = "normal", Stretch = "stretch", FlexStart = "flex-start", FlexEnd = "flex-end",
    Start = "start", End = "end", Center = "center", SpaceBetween = "space-between",
    SpaceAround = "space-around", SpaceEvenly = "space-evenly", Baseline = "baseline",
    Auto = "auto", Left = "left", Right = "right", SelfStart = "self-start", SelfEnd = "self-end",
});

impl Alignment {
    /// Parses an alignment value, accepting `safe`/`unsafe` and `first`/`last` prefixes.
    pub fn parse_value<'i>(input: &mut Parser<'i>) -> ParseResult<Self> {
        let _ = input.try_parse(|i| {
            let ident = i.expect_ident()?;
            match_ignore_ascii_case! { ident, "safe" | "unsafe" | "first" | "last" => Ok(()), _ => Err(crate::values::err()) }
        });
        Self::parse(input)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FlexBasis {
    Auto,
    Content,
    LengthPercentage(LengthPercentage),
}

keyword_enum!(OverflowWrap { Normal = "normal", BreakWord = "break-word", Anywhere = "anywhere" });
keyword_enum!(WordBreak { Normal = "normal", BreakAll = "break-all", KeepAll = "keep-all", BreakWord = "break-word" });
keyword_enum!(Cursor {
    Auto = "auto", Default = "default", None = "none", ContextMenu = "context-menu", Help = "help",
    Pointer = "pointer", Progress = "progress", Wait = "wait", Cell = "cell", Crosshair = "crosshair",
    Text = "text", VerticalText = "vertical-text", Alias = "alias", Copy = "copy", Move = "move",
    NoDrop = "no-drop", NotAllowed = "not-allowed", Grab = "grab", Grabbing = "grabbing",
    EResize = "e-resize", NResize = "n-resize", NeResize = "ne-resize", NwResize = "nw-resize",
    SResize = "s-resize", SeResize = "se-resize", SwResize = "sw-resize", WResize = "w-resize",
    EwResize = "ew-resize", NsResize = "ns-resize", NeswResize = "nesw-resize", NwseResize = "nwse-resize",
    ColResize = "col-resize", RowResize = "row-resize", AllScroll = "all-scroll", ZoomIn = "zoom-in",
    ZoomOut = "zoom-out",
});
keyword_enum!(ObjectFit { Fill = "fill", Contain = "contain", Cover = "cover", None = "none", ScaleDown = "scale-down" });
keyword_enum!(TextOverflow { Clip = "clip", Ellipsis = "ellipsis" });
keyword_enum!(BoxOrient {
    Horizontal = "horizontal", Vertical = "vertical", InlineAxis = "inline-axis", BlockAxis = "block-axis",
});
keyword_enum!(BorderCollapse { Separate = "separate", Collapse = "collapse" });
keyword_enum!(CaptionSide { Top = "top", Bottom = "bottom" });
keyword_enum!(TableLayout { Auto = "auto", Fixed = "fixed" });
keyword_enum!(Appearance { Auto = "auto", None = "none" });
keyword_enum!(DominantBaseline {
    Auto = "auto",
    Ideographic = "ideographic",
    Alphabetic = "alphabetic",
    Hanging = "hanging",
    Mathematical = "mathematical",
    Central = "central",
    Middle = "middle",
    TextAfterEdge = "text-after-edge",
    TextBeforeEdge = "text-before-edge",
    TextTop = "text-top",
    TextBottom = "text-bottom",
});
keyword_enum!(FontVariantCaps {
    Normal = "normal", SmallCaps = "small-caps", AllSmallCaps = "all-small-caps",
    PetiteCaps = "petite-caps", AllPetiteCaps = "all-petite-caps", Unicase = "unicase",
    TitlingCaps = "titling-caps",
});
keyword_enum!(TextTransform { None = "none", Capitalize = "capitalize", Uppercase = "uppercase", Lowercase = "lowercase", FullWidth = "full-width" });
keyword_enum!(VerticalAlignKeyword {
    Baseline = "baseline", Sub = "sub", Super = "super", TextTop = "text-top",
    TextBottom = "text-bottom", Middle = "middle", Top = "top", Bottom = "bottom",
});

fn parse_content<'i>(input: &mut Parser<'i>) -> ParseResult<Content> {
    if input
        .try_parse(|i| i.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(Content::Normal);
    }
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Content::None);
    }
    let mut items = Vec::new();
    while !input.is_exhausted() {
        // Alternative text after `/` is accepted and ignored.
        if input.try_parse(|i| i.expect_delim('/')).is_ok() {
            while input.next().is_ok() {}
            break;
        }
        let item = match input.next()?.clone() {
            Token::QuotedString(s) => ContentItem::String(s.to_string()),
            Token::Ident(ident) => match_ignore_ascii_case! { &ident,
                "open-quote" => ContentItem::OpenQuote,
                "close-quote" => ContentItem::CloseQuote,
                "no-open-quote" | "no-close-quote" => ContentItem::String(String::new()),
                _ => return invalid(input),
            },
            Token::Function(name) if name.eq_ignore_ascii_case("attr") => {
                let attr = input.parse_nested_block(|i| {
                    let name = i.expect_ident()?.to_ascii_lowercase();
                    while i.next().is_ok() {}
                    Ok(name)
                })?;
                ContentItem::Attr(attr)
            }
            Token::Function(name)
                if name.eq_ignore_ascii_case("counter")
                    || name.eq_ignore_ascii_case("counters") =>
            {
                let nested = name.eq_ignore_ascii_case("counters");
                input.parse_nested_block(|i| {
                    let name = i.expect_ident()?.to_string();
                    let separator = if nested {
                        i.expect_comma()?;
                        i.expect_string()?.to_string()
                    } else {
                        String::new()
                    };
                    let style = if i.try_parse(|i| i.expect_comma()).is_ok() {
                        ListStyleType::parse(i)?
                    } else {
                        ListStyleType::Decimal
                    };
                    Ok(if nested {
                        ContentItem::Counters {
                            name,
                            separator,
                            style,
                        }
                    } else {
                        ContentItem::Counter { name, style }
                    })
                })?
            }
            Token::Function(_) => {
                input.parse_nested_block(|i| -> ParseResult<()> {
                    while i.next().is_ok() {}
                    Ok(())
                })?;
                ContentItem::Unsupported
            }
            Token::UnquotedUrl(_) => ContentItem::Unsupported,
            _ => return invalid(input),
        };
        items.push(item);
    }
    if items.is_empty() {
        return invalid(input);
    }
    Ok(Content::Items(items))
}

keyword_enum!(CssWide { Inherit = "inherit", Initial = "initial", Unset = "unset", Revert = "revert", RevertLayer = "revert-layer" });

/// Bit set of `text-decoration-line` values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextDecorationLine(pub u8);
impl TextDecorationLine {
    pub const NONE: Self = Self(0);
    pub const UNDERLINE: Self = Self(1);
    pub const OVERLINE: Self = Self(2);
    pub const LINE_THROUGH: Self = Self(4);
    pub fn contains(self, o: Self) -> bool {
        self.0 & o.0 == o.0 && o.0 != 0
    }
    fn from_ident(ident: &str) -> Option<Self> {
        Some(match_ignore_ascii_case! { ident,
            "underline" => Self::UNDERLINE,
            "overline" => Self::OVERLINE,
            "line-through" => Self::LINE_THROUGH,
            "blink" => Self::NONE,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FontFamily {
    Named(String),
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
    SystemUi,
}

impl FontFamily {
    pub fn name(&self) -> &str {
        match self {
            Self::Named(n) => n,
            Self::Serif => "serif",
            Self::SansSerif => "sans-serif",
            Self::Monospace => "monospace",
            Self::Cursive => "cursive",
            Self::Fantasy => "fantasy",
            Self::SystemUi => "system-ui",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontSize {
    /// Index into the absolute-size table (xx-small = 0 … xxx-large = 7).
    Absolute(u8),
    Larger,
    Smaller,
    LengthPercentage(LengthPercentage),
}

pub const ABSOLUTE_FONT_SIZES: [f32; 8] = [9.0, 10.0, 13.0, 16.0, 18.0, 24.0, 32.0, 48.0];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontWeight {
    Absolute(u16),
    Bolder,
    Lighter,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    Number(f32),
    LengthPercentage(LengthPercentage),
}

macro_rules! longhands {
    ($($id:ident = $name:literal, inherited: $inh:literal;)+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum LonghandId { $($id),+ }
        impl LonghandId {
            pub const ALL: &'static [LonghandId] = &[$(LonghandId::$id),+];
            pub const COUNT: usize = Self::ALL.len();
            pub fn name(self) -> &'static str {
                match self { $(Self::$id => $name),+ }
            }
            pub fn from_name(name: &str) -> Option<Self> {
                match_ignore_ascii_case! { name, $($name => Some(Self::$id),)+ _ => None }
            }
            pub fn inherited(self) -> bool {
                match self { $(Self::$id => $inh),+ }
            }
        }
    };
}

longhands! {
    Display = "display", inherited: false;
    Position = "position", inherited: false;
    Float = "float", inherited: false;
    Clear = "clear", inherited: false;
    Color = "color", inherited: true;
    BackgroundColor = "background-color", inherited: false;
    FontFamily = "font-family", inherited: true;
    FontSize = "font-size", inherited: true;
    FontWeight = "font-weight", inherited: true;
    FontStyle = "font-style", inherited: true;
    LineHeight = "line-height", inherited: true;
    TextAlign = "text-align", inherited: true;
    TextIndent = "text-indent", inherited: true;
    TextDecorationLine = "text-decoration-line", inherited: false;
    TextDecorationColor = "text-decoration-color", inherited: false;
    TextDecorationStyle = "text-decoration-style", inherited: false;
    TextDecorationThickness = "text-decoration-thickness", inherited: false;
    TextUnderlineOffset = "text-underline-offset", inherited: true;
    TextShadow = "text-shadow", inherited: true;
    CounterReset = "counter-reset", inherited: false;
    CounterIncrement = "counter-increment", inherited: false;
    CounterSet = "counter-set", inherited: false;
    Direction = "direction", inherited: true;
    TextWrapMode = "text-wrap-mode", inherited: true;
    ListStylePosition = "list-style-position", inherited: true;
    ListStyleImage = "list-style-image", inherited: true;
    BackgroundClip = "background-clip", inherited: false;
    BackgroundOrigin = "background-origin", inherited: false;
    // `-webkit-text-fill-color` (reached through the vendor-prefix alias).
    TextFillColor = "text-fill-color", inherited: true;
    ContainerType = "container-type", inherited: false;
    ContainerName = "container-name", inherited: false;
    AnimationName = "animation-name", inherited: false;
    AnimationFillMode = "animation-fill-mode", inherited: false;
    AnimationIterationCount = "animation-iteration-count", inherited: false;
    AnimationDirection = "animation-direction", inherited: false;
    UnicodeBidi = "unicode-bidi", inherited: false;
    WhiteSpace = "white-space", inherited: true;
    Visibility = "visibility", inherited: true;
    PointerEvents = "pointer-events", inherited: true;
    ListStyleType = "list-style-type", inherited: true;
    BoxSizing = "box-sizing", inherited: false;
    Width = "width", inherited: false;
    Height = "height", inherited: false;
    MinWidth = "min-width", inherited: false;
    MinHeight = "min-height", inherited: false;
    MaxWidth = "max-width", inherited: false;
    MaxHeight = "max-height", inherited: false;
    MarginTop = "margin-top", inherited: false;
    MarginRight = "margin-right", inherited: false;
    MarginBottom = "margin-bottom", inherited: false;
    MarginLeft = "margin-left", inherited: false;
    PaddingTop = "padding-top", inherited: false;
    PaddingRight = "padding-right", inherited: false;
    PaddingBottom = "padding-bottom", inherited: false;
    PaddingLeft = "padding-left", inherited: false;
    BorderTopWidth = "border-top-width", inherited: false;
    BorderRightWidth = "border-right-width", inherited: false;
    BorderBottomWidth = "border-bottom-width", inherited: false;
    BorderLeftWidth = "border-left-width", inherited: false;
    BorderTopStyle = "border-top-style", inherited: false;
    BorderRightStyle = "border-right-style", inherited: false;
    BorderBottomStyle = "border-bottom-style", inherited: false;
    BorderLeftStyle = "border-left-style", inherited: false;
    BorderTopColor = "border-top-color", inherited: false;
    BorderRightColor = "border-right-color", inherited: false;
    BorderBottomColor = "border-bottom-color", inherited: false;
    BorderLeftColor = "border-left-color", inherited: false;
    OverflowX = "overflow-x", inherited: false;
    OverflowY = "overflow-y", inherited: false;
    Top = "top", inherited: false;
    Right = "right", inherited: false;
    Bottom = "bottom", inherited: false;
    Left = "left", inherited: false;
    ZIndex = "z-index", inherited: false;
    Opacity = "opacity", inherited: false;
    FlexDirection = "flex-direction", inherited: false;
    FlexWrap = "flex-wrap", inherited: false;
    JustifyContent = "justify-content", inherited: false;
    AlignItems = "align-items", inherited: false;
    AlignSelf = "align-self", inherited: false;
    AlignContent = "align-content", inherited: false;
    FlexGrow = "flex-grow", inherited: false;
    FlexShrink = "flex-shrink", inherited: false;
    FlexBasis = "flex-basis", inherited: false;
    Order = "order", inherited: false;
    RowGap = "row-gap", inherited: false;
    ColumnGap = "column-gap", inherited: false;
    TextTransform = "text-transform", inherited: true;
    FontVariantCaps = "font-variant-caps", inherited: true;
    LetterSpacing = "letter-spacing", inherited: true;
    WordSpacing = "word-spacing", inherited: true;
    VerticalAlign = "vertical-align", inherited: false;
    Content = "content", inherited: false;
    BorderCollapse = "border-collapse", inherited: true;
    BorderSpacing = "border-spacing", inherited: true;
    CaptionSide = "caption-side", inherited: true;
    TableLayout = "table-layout", inherited: false;
    Appearance = "appearance", inherited: false;
    DominantBaseline = "dominant-baseline", inherited: true;
    BorderTopLeftRadius = "border-top-left-radius", inherited: false;
    BorderTopRightRadius = "border-top-right-radius", inherited: false;
    BorderBottomRightRadius = "border-bottom-right-radius", inherited: false;
    BorderBottomLeftRadius = "border-bottom-left-radius", inherited: false;
    BoxShadow = "box-shadow", inherited: false;
    BackgroundImage = "background-image", inherited: false;
    BackgroundRepeat = "background-repeat", inherited: false;
    BackgroundPosition = "background-position", inherited: false;
    BackgroundSize = "background-size", inherited: false;
    OverflowWrap = "overflow-wrap", inherited: true;
    GridTemplateColumns = "grid-template-columns", inherited: false;
    GridTemplateRows = "grid-template-rows", inherited: false;
    GridTemplateAreas = "grid-template-areas", inherited: false;
    GridAutoColumns = "grid-auto-columns", inherited: false;
    GridAutoRows = "grid-auto-rows", inherited: false;
    GridAutoFlow = "grid-auto-flow", inherited: false;
    GridRowStart = "grid-row-start", inherited: false;
    GridRowEnd = "grid-row-end", inherited: false;
    GridColumnStart = "grid-column-start", inherited: false;
    GridColumnEnd = "grid-column-end", inherited: false;
    JustifyItems = "justify-items", inherited: false;
    JustifySelf = "justify-self", inherited: false;
    MaskImage = "mask-image", inherited: false;
    MaskRepeat = "mask-repeat", inherited: false;
    MaskPosition = "mask-position", inherited: false;
    MaskSize = "mask-size", inherited: false;
    Transform = "transform", inherited: false;
    AspectRatio = "aspect-ratio", inherited: false;
    ObjectFit = "object-fit", inherited: false;
    ObjectPosition = "object-position", inherited: false;
    OutlineWidth = "outline-width", inherited: false;
    OutlineStyle = "outline-style", inherited: false;
    OutlineColor = "outline-color", inherited: false;
    OutlineOffset = "outline-offset", inherited: false;
    TextOverflow = "text-overflow", inherited: false;
    WebkitLineClamp = "-webkit-line-clamp", inherited: false;
    WebkitBoxOrient = "-webkit-box-orient", inherited: false;
    Filter = "filter", inherited: false;
    Clip = "clip", inherited: false;
    ClipPath = "clip-path", inherited: false;
    TransformOrigin = "transform-origin", inherited: false;
    TranslateProperty = "translate", inherited: false;
    RotateProperty = "rotate", inherited: false;
    ScaleProperty = "scale", inherited: false;
    WordBreak = "word-break", inherited: true;
    Cursor = "cursor", inherited: true;
    Fill = "fill", inherited: true;
    Stroke = "stroke", inherited: true;
    StrokeWidth = "stroke-width", inherited: true;
    FillOpacity = "fill-opacity", inherited: true;
    StrokeOpacity = "stroke-opacity", inherited: true;
    // All custom properties (`--*`); values live in `DeclValue::Custom`.
    Custom = "--*", inherited: true;
}

/// A typed specified value for one longhand.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Display(Display),
    Position(Position),
    Float(Float),
    Clear(Clear),
    Color(Color),
    FontFamily(Arc<[FontFamily]>),
    FontSize(FontSize),
    FontWeight(FontWeight),
    FontStyle(FontStyle),
    LineHeight(LineHeight),
    TextAlign(TextAlign),
    TextDecorationLine(TextDecorationLine),
    TextDecorationStyle(TextDecorationStyle),
    Direction(Direction),
    UnicodeBidi(UnicodeBidi),
    TextWrapMode(TextWrapMode),
    ListStylePosition(ListStylePosition),
    BackgroundBox(BackgroundBox),
    ContainerType(ContainerType),
    /// `container-name` idents (empty for `none`).
    Names(Vec<String>),
    AnimationNames(Vec<String>),
    FillModes(Vec<AnimationFillMode>),
    /// `None` is `infinite`.
    IterationCounts(Vec<Option<f32>>),
    AnimationDirections(Vec<AnimationDirection>),
    WhiteSpace(WhiteSpace),
    Visibility(Visibility),
    PointerEvents(PointerEvents),
    ListStyleType(ListStyleType),
    BoxSizing(BoxSizing),
    BorderStyle(BorderStyle),
    Overflow(Overflow),
    /// width/height/min-*/max-*/margins/insets. For max-* `Auto` means `none`.
    Size(LengthPercentageAuto),
    /// padding, text-indent
    LengthPercentage(LengthPercentage),
    /// Border widths, already in a length (thin/medium/thick mapped to px).
    BorderWidth(Length),
    ZIndex(Option<i32>),
    Opacity(f32),
    FlexDirection(FlexDirection),
    FlexWrap(FlexWrap),
    Alignment(Alignment),
    Number(f32),
    FlexBasis(FlexBasis),
    Integer(i32),
    /// row-gap/column-gap; `None` is `normal`.
    Gap(Option<LengthPercentage>),
    TextTransform(TextTransform),
    FontVariantCaps(FontVariantCaps),
    /// letter-spacing/word-spacing; `None` is `normal`.
    Spacing(Option<LengthPercentage>),
    VerticalAlign(VerticalAlign),
    Content(Content),
    BorderCollapse(BorderCollapse),
    /// Horizontal and vertical spacing.
    BorderSpacing(Length, Length),
    CaptionSide(CaptionSide),
    TableLayout(TableLayout),
    Appearance(Appearance),
    DominantBaseline(DominantBaseline),
    /// Horizontal and vertical corner radii.
    Radius(LengthPercentage, LengthPercentage),
    Shadows(Vec<Shadow>),
    /// `counter-reset`/`-increment`/`-set`: (name, value) pairs.
    Counters(Vec<(String, i32)>),
    Images(Vec<Image>),
    /// Repeat on the x and y axes (first background layer).
    BackgroundRepeat(bool, bool),
    BackgroundPosition(LengthPercentage, LengthPercentage),
    BackgroundSize(BackgroundSize),
    OverflowWrap(OverflowWrap),
    WordBreak(WordBreak),
    Cursor(Cursor),
    Paint(Paint),
    TrackList(Box<crate::grid::SpecifiedTrackList>),
    AutoTracks(Vec<crate::grid::TrackSize<LengthPercentage>>),
    TemplateAreas(Box<crate::grid::TemplateAreas>),
    AutoFlow(crate::grid::AutoFlow),
    GridLine(crate::grid::GridLine),
    Transform(crate::transform::SpecifiedTransform),
    /// `aspect-ratio`: `auto` flag and ratio (width / height).
    AspectRatio(bool, Option<f32>),
    ObjectFit(ObjectFit),
    TextOverflow(TextOverflow),
    /// `-webkit-line-clamp`: `None` for `none`.
    LineClamp(Option<u32>),
    BoxOrient(BoxOrient),
    /// Outline style keywords plus `auto`.
    OutlineStyle(Option<BorderStyle>),
    Filter(Vec<FilterFn<Length>>),
    /// `clip: rect(top, right, bottom, left)` (`None` sides are `auto`), or `None` for `auto`.
    ClipRect(Option<[Option<Length>; 4]>),
    /// `clip-path: inset(top right bottom left)`, or `None` for `none`.
    ClipInset(Option<Box<[LengthPercentage; 4]>>),
}

/// A CSS filter function (Filter Effects §6). Amounts are fractions (1.0 = 100%).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilterFn<L> {
    Blur(L),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    /// Offset x, y, blur radius, color (None = currentcolor).
    DropShadow(L, L, L, Option<Color>),
}

fn parse_filter<'i>(input: &mut Parser<'i>) -> ParseResult<Vec<FilterFn<Length>>> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let mut list = Vec::new();
    while let Ok(name) = input.try_parse(|i| i.expect_function().cloned()) {
        let f = input.parse_nested_block(|i| -> ParseResult<FilterFn<Length>> {
            let amount = |i: &mut Parser<'i>, default: f32| -> ParseResult<f32> {
                if i.is_exhausted() {
                    return Ok(default);
                }
                if let Ok(p) = i.try_parse(|i| i.expect_percentage()) {
                    return Ok(p.max(0.0));
                }
                Ok(i.expect_number()?.max(0.0))
            };
            Ok(match_ignore_ascii_case! { &name,
                "blur" => FilterFn::Blur(if i.is_exhausted() { Length::ZERO } else { parse_length(i, false)? }),
                "brightness" => FilterFn::Brightness(amount(i, 1.0)?),
                "contrast" => FilterFn::Contrast(amount(i, 1.0)?),
                "grayscale" => FilterFn::Grayscale(amount(i, 1.0)?.min(1.0)),
                "invert" => FilterFn::Invert(amount(i, 1.0)?.min(1.0)),
                "opacity" => FilterFn::Opacity(amount(i, 1.0)?.min(1.0)),
                "saturate" => FilterFn::Saturate(amount(i, 1.0)?),
                "sepia" => FilterFn::Sepia(amount(i, 1.0)?.min(1.0)),
                "hue-rotate" => {
                    let deg = if i.is_exhausted() {
                        0.0
                    } else {
                        match i.next()?.clone() {
                            Token::Dimension { value, unit, .. } => match_ignore_ascii_case! { &unit,
                                "deg" => value, "rad" => value.to_degrees(), "turn" => value * 360.0, "grad" => value * 0.9,
                                _ => return invalid(i),
                            },
                            Token::Number { value: 0.0, .. } => 0.0,
                            _ => return invalid(i),
                        }
                    };
                    FilterFn::HueRotate(deg)
                },
                "drop-shadow" => {
                    let color = i.try_parse(Color::parse).ok();
                    let x = parse_length(i, true)?;
                    let y = parse_length(i, true)?;
                    let blur = i.try_parse(|i| parse_length(i, false)).unwrap_or(Length::ZERO);
                    let color = color.or_else(|| i.try_parse(Color::parse).ok());
                    FilterFn::DropShadow(x, y, blur, color)
                },
                _ => return invalid(i),
            })
        })?;
        list.push(f);
    }
    // url() references to SVG filters are not supported.
    if list.is_empty() || !input.is_exhausted() {
        return invalid(input);
    }
    Ok(list)
}

// Large only because inline calc() storage is; specified values are boxed in `DeclValue`.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BackgroundSize {
    Cover,
    Contain,
    /// Width and height; `None` is `auto`.
    Explicit(Option<LengthPercentage>, Option<LengthPercentage>),
}

fn parse_repeat<'i>(input: &mut Parser<'i>) -> ParseResult<(bool, bool)> {
    let one = |i: &mut Parser<'i>| -> ParseResult<bool> {
        let ident = i.expect_ident()?;
        Ok(match_ignore_ascii_case! { ident,
            "repeat" | "space" | "round" => true,
            "no-repeat" => false,
            _ => return Err(crate::values::err()),
        })
    };
    if input
        .try_parse(|i| i.expect_ident_matching("repeat-x"))
        .is_ok()
    {
        return Ok((true, false));
    }
    if input
        .try_parse(|i| i.expect_ident_matching("repeat-y"))
        .is_ok()
    {
        return Ok((false, true));
    }
    let x = one(input)?;
    let y = input.try_parse(one).unwrap_or(x);
    Ok((x, y))
}

/// `<bg-position>` (1–4 value syntax) as x and y length-percentages.
fn parse_position<'i>(input: &mut Parser<'i>) -> ParseResult<(LengthPercentage, LengthPercentage)> {
    use crate::values::LengthPercentage as LP;
    #[derive(Clone, Copy, PartialEq)]
    enum Part {
        Left,
        Right,
        Top,
        Bottom,
        Center,
        Value(LP),
    }
    let part = |i: &mut Parser<'i>| -> ParseResult<Part> {
        if let Ok(lp) = i.try_parse(|i| LP::parse(i, true)) {
            return Ok(Part::Value(lp));
        }
        let ident = i.expect_ident()?;
        Ok(match_ignore_ascii_case! { ident,
            "left" => Part::Left, "right" => Part::Right, "top" => Part::Top,
            "bottom" => Part::Bottom, "center" => Part::Center,
            _ => return Err(crate::values::err()),
        })
    };
    let mut parts = vec![part(input)?];
    while parts.len() < 4 {
        match input.try_parse(part) {
            Ok(p) => parts.push(p),
            Err(_) => break,
        }
    }
    let pct = LP::Percent;
    let keyword = |p: Part| match p {
        Part::Left | Part::Top => Some(pct(0.0)),
        Part::Right | Part::Bottom => Some(pct(100.0)),
        Part::Center => Some(pct(50.0)),
        Part::Value(v) => Some(v),
    };
    // An edge followed by an offset: `right 10px` is calc(100% - 10px).
    let offset = |edge: Part, v: LP| -> LP {
        match (edge, v) {
            (Part::Right | Part::Bottom, LP::Length(l)) => {
                let c = crate::values::SpecifiedCalc::from_percent_minus(100.0, l);
                LP::Calc(c)
            }
            (Part::Right | Part::Bottom, LP::Percent(p)) => pct(100.0 - p),
            (_, v) => v,
        }
    };
    let vertical = |p: Part| matches!(p, Part::Top | Part::Bottom);
    let horizontal = |p: Part| matches!(p, Part::Left | Part::Right);
    let (x, y) = match parts.as_slice() {
        [a] => {
            if vertical(*a) {
                (pct(50.0), keyword(*a).unwrap())
            } else {
                (keyword(*a).unwrap(), pct(50.0))
            }
        }
        [a, b] => {
            if vertical(*a) || horizontal(*b) {
                (keyword(*b).unwrap(), keyword(*a).unwrap())
            } else {
                (keyword(*a).unwrap(), keyword(*b).unwrap())
            }
        }
        [a, Part::Value(v), b] => {
            // e.g. `right 10px top`
            if vertical(*a) {
                (keyword(*b).unwrap(), offset(*a, *v))
            } else {
                (offset(*a, *v), keyword(*b).unwrap())
            }
        }
        [a, b, Part::Value(v)] => {
            if vertical(*a) {
                (offset(*b, *v), keyword(*a).unwrap())
            } else {
                (keyword(*a).unwrap(), offset(*b, *v))
            }
        }
        [a, Part::Value(v), b, Part::Value(w)] => {
            if vertical(*a) {
                (offset(*b, *w), offset(*a, *v))
            } else {
                (offset(*a, *v), offset(*b, *w))
            }
        }
        _ => return invalid(input),
    };
    Ok((x, y))
}

fn parse_background_size<'i>(input: &mut Parser<'i>) -> ParseResult<BackgroundSize> {
    if input
        .try_parse(|i| i.expect_ident_matching("cover"))
        .is_ok()
    {
        return Ok(BackgroundSize::Cover);
    }
    if input
        .try_parse(|i| i.expect_ident_matching("contain"))
        .is_ok()
    {
        return Ok(BackgroundSize::Contain);
    }
    let one = |i: &mut Parser<'i>| -> ParseResult<Option<LengthPercentage>> {
        if i.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
            Ok(None)
        } else {
            Ok(Some(LengthPercentage::parse(i, false)?))
        }
    };
    let w = one(input)?;
    let h = input.try_parse(one).unwrap_or(None);
    Ok(BackgroundSize::Explicit(w, h))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shadow {
    pub inset: bool,
    pub x: Length,
    pub y: Length,
    pub blur: Length,
    pub spread: Length,
    /// `None` is currentcolor.
    pub color: Option<Color>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Image {
    None,
    Url(String),
    LinearGradient(Gradient),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientDirection {
    /// CSS angle in degrees (0deg points up, 90deg right).
    Angle(f32),
    /// `to <side-or-corner>`: horizontal (-1 left, 1 right, 0 none) and vertical (-1 top, 1 bottom).
    Corner(i8, i8),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub direction: GradientDirection,
    pub stops: Vec<(Color, Option<LengthPercentage>)>,
    pub repeating: bool,
}

fn parse_angle<'i>(input: &mut Parser<'i>) -> ParseResult<f32> {
    match input.next()?.clone() {
        Token::Dimension { value, unit, .. } => Ok(match_ignore_ascii_case! { &unit,
            "deg" => value,
            "rad" => value.to_degrees(),
            "grad" => value * 0.9,
            "turn" => value * 360.0,
            _ => return invalid(input),
        }),
        Token::Number { value: 0.0, .. } => Ok(0.0),
        _ => invalid(input),
    }
}

/// The contents of `image-set()` (CSS Images 4 §2.2): the option for a 1x
/// display, the lowest resolution of at least 1x (else the highest), among
/// options of types Aero decodes.
fn parse_image_set<'i>(input: &mut Parser<'i>) -> ParseResult<Image> {
    let options = input.parse_comma_separated(|i| {
        let image = match i.try_parse(|i| i.expect_string().map(|s| s.to_string())) {
            Ok(url) => Image::Url(url),
            Err(_) => parse_image(i)?,
        };
        let mut resolution = 1.0;
        let mut supported = true;
        for _ in 0..2 {
            if let Ok(x) = i.try_parse(|i| match i.next()?.clone() {
                Token::Dimension { value, unit, .. } => Ok(match_ignore_ascii_case! { &unit,
                    "x" | "dppx" => value,
                    "dpi" => value / 96.0,
                    "dpcm" => value * 2.54 / 96.0,
                    _ => return invalid(i),
                }),
                _ => invalid(i),
            }) {
                resolution = x;
            } else if let Ok(kind) = i.try_parse(|i| {
                i.expect_function_matching("type")?;
                i.parse_nested_block(|i| -> ParseResult<String> {
                    Ok(i.expect_string()?.to_ascii_lowercase())
                })
            }) {
                supported = matches!(
                    kind.as_str(),
                    "image/png"
                        | "image/jpeg"
                        | "image/gif"
                        | "image/webp"
                        | "image/svg+xml"
                        | "image/avif"
                        | "image/bmp"
                );
            }
        }
        Ok((image, resolution, supported))
    })?;
    let usable = || {
        options
            .iter()
            .filter(|(_, resolution, supported)| *supported && *resolution > 0.0)
    };
    let chosen = usable()
        .filter(|(_, resolution, _)| *resolution >= 1.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .or_else(|| usable().max_by(|a, b| a.1.total_cmp(&b.1)));
    match chosen {
        Some((image, _, _)) => Ok(image.clone()),
        None => invalid(input),
    }
}

fn parse_image<'i>(input: &mut Parser<'i>) -> ParseResult<Image> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Image::None);
    }
    if let Ok(url) = input.try_parse(|i| i.expect_url().map(|u| u.to_string())) {
        return Ok(Image::Url(url));
    }
    let name = input.expect_function()?.clone();
    let lower = name.to_ascii_lowercase();
    let (repeating, legacy) = match lower.as_str() {
        "linear-gradient" => (false, false),
        "repeating-linear-gradient" => (true, false),
        "-webkit-linear-gradient" => (false, true),
        "url" => {
            let url = input.parse_nested_block(|i| Ok(i.expect_string()?.to_string()))?;
            return Ok(Image::Url(url));
        }
        "image-set" | "-webkit-image-set" => return input.parse_nested_block(parse_image_set),
        _ => return invalid(input),
    };
    input.parse_nested_block(|i| {
        let mut direction = GradientDirection::Corner(0, 1);
        if let Ok(angle) = i.try_parse(parse_angle) {
            // Legacy -webkit- angles start at "east" and run counter-clockwise.
            direction = GradientDirection::Angle(if legacy { 90.0 - angle } else { angle });
            i.expect_comma()?;
        } else if let Ok(corner) = i.try_parse(|i| {
            if !legacy {
                i.expect_ident_matching("to")?;
            }
            let (mut x, mut y) = (0i8, 0i8);
            for _ in 0..2 {
                let Ok(side) = i.try_parse(|i| i.expect_ident_cloned()) else {
                    break;
                };
                match_ignore_ascii_case! { &side,
                    "left" => x = -1,
                    "right" => x = 1,
                    "top" => y = -1,
                    "bottom" => y = 1,
                    _ => return invalid(i),
                }
            }
            if x == 0 && y == 0 {
                return invalid(i);
            }
            // Legacy syntax names the starting side instead of the ending one.
            Ok(if legacy { (-x, -y) } else { (x, y) })
        }) {
            direction = GradientDirection::Corner(corner.0, corner.1);
            i.expect_comma()?;
        }
        let stops = i.parse_comma_separated(|i| {
            // A bare length-percentage is a transition hint; treat it as a stop position only.
            let color = Color::parse(i)?;
            let position = i.try_parse(|i| LengthPercentage::parse(i, true)).ok();
            let _second = i.try_parse(|i| LengthPercentage::parse(i, true));
            Ok((color, position))
        })?;
        if stops.len() < 2 {
            return invalid(i);
        }
        Ok(Image::LinearGradient(Gradient {
            direction,
            stops,
            repeating,
        }))
    })
}

fn parse_shadow<'i>(input: &mut Parser<'i>) -> ParseResult<Shadow> {
    let mut inset = false;
    let mut color = None;
    let mut lengths = Vec::new();
    for _ in 0..7 {
        if !inset
            && input
                .try_parse(|i| i.expect_ident_matching("inset"))
                .is_ok()
        {
            inset = true;
            continue;
        }
        if color.is_none()
            && let Ok(c) = input.try_parse(Color::parse)
        {
            color = Some(c);
            continue;
        }
        if lengths.is_empty() {
            while lengths.len() < 4 {
                match input.try_parse(|i| parse_length(i, true)) {
                    Ok(l) => lengths.push(l),
                    Err(_) => break,
                }
            }
            if !lengths.is_empty() {
                continue;
            }
        }
        break;
    }
    if lengths.len() < 2 || lengths.get(2).is_some_and(|b| b.value < 0.0) {
        return invalid(input);
    }
    Ok(Shadow {
        inset,
        x: lengths[0],
        y: lengths[1],
        blur: lengths.get(2).copied().unwrap_or(Length::ZERO),
        spread: lengths.get(3).copied().unwrap_or(Length::ZERO),
        color,
    })
}

/// `text-decoration-thickness` (`auto`, `from-font`, or a length-percentage) and
/// `text-underline-offset` (`auto` or a length-percentage, which may be negative).
fn parse_decoration_length<'i>(
    input: &mut Parser<'i>,
    allow_negative: bool,
) -> ParseResult<LengthPercentageAuto> {
    if input
        .try_parse(|i| i.expect_ident_matching("from-font"))
        .is_ok()
    {
        return Ok(LengthPercentageAuto::Auto);
    }
    LengthPercentageAuto::parse(input, allow_negative, "auto")
}

/// `container-name`: `none` or a list of idents.
fn parse_container_names<'i>(input: &mut Parser<'i>) -> ParseResult<Vec<String>> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let mut names = vec![input.expect_ident()?.to_string()];
    while let Ok(n) = input.try_parse(|i| i.expect_ident().map(|n| n.to_string())) {
        names.push(n);
    }
    Ok(names)
}

/// `animation-iteration-count`: a non-negative number or `infinite` (`None`).
fn parse_iteration_count<'i>(input: &mut Parser<'i>) -> ParseResult<Option<f32>> {
    if input
        .try_parse(|i| i.expect_ident_matching("infinite"))
        .is_ok()
    {
        return Ok(None);
    }
    let n = input.expect_number()?;
    if n < 0. {
        return invalid(input);
    }
    Ok(Some(n))
}

/// One layer of the `animation` shorthand: (name, fill mode, iteration count, direction).
/// Durations, delays, easing functions and play states are accepted and ignored.
fn parse_animation_layer<'i>(
    input: &mut Parser<'i>,
) -> ParseResult<(String, AnimationFillMode, Option<f32>, AnimationDirection)> {
    let (mut name, mut fill, mut count, mut direction) = (None, None, None, None);
    while !input.is_exhausted() {
        if let Ok(t) = input.try_parse(|i| i.next().cloned()) {
            match t {
                Token::Dimension { .. } => continue, // duration / delay
                Token::Number { value, .. } if count.is_none() && value >= 0. => {
                    count = Some(Some(value));
                    continue;
                }
                Token::Function(_) => {
                    // cubic-bezier(), steps(), linear()
                    input.parse_nested_block(|i| -> ParseResult<()> {
                        while i.next().is_ok() {}
                        Ok(())
                    })?;
                    continue;
                }
                Token::QuotedString(n) if name.is_none() => {
                    name = Some(n.to_string());
                    continue;
                }
                Token::Ident(ident) => {
                    let lower = ident.to_ascii_lowercase();
                    match lower.as_str() {
                        "infinite" if count.is_none() => count = Some(None),
                        "linear" | "ease" | "ease-in" | "ease-out" | "ease-in-out"
                        | "step-start" | "step-end" | "running" | "paused" => {}
                        "forwards" | "backwards" | "both" if fill.is_none() => {
                            fill = AnimationFillMode::from_ident(&lower);
                        }
                        "normal" | "reverse" | "alternate" | "alternate-reverse"
                            if direction.is_none() =>
                        {
                            direction = AnimationDirection::from_ident(&lower);
                        }
                        "none" if fill.is_none() && name.is_some() => {
                            fill = Some(AnimationFillMode::None);
                        }
                        _ if name.is_none() => name = Some(ident.to_string()),
                        _ => return invalid(input),
                    }
                    continue;
                }
                _ => return invalid(input),
            }
        }
        break;
    }
    Ok((
        name.unwrap_or_else(|| "none".into()),
        fill.unwrap_or(AnimationFillMode::None),
        count.unwrap_or(Some(1.)),
        direction.unwrap_or(AnimationDirection::Normal),
    ))
}

/// `vertical-align` (CSS 2.1 subset).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VerticalAlign {
    Keyword(VerticalAlignKeyword),
    LengthPercentage(LengthPercentage),
}

/// Generated content for `::before`/`::after`.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Normal,
    None,
    Items(Vec<ContentItem>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContentItem {
    String(String),
    Attr(String),
    OpenQuote,
    CloseQuote,
    /// `counter(name, style)`: the innermost counter's value.
    Counter {
        name: String,
        style: ListStyleType,
    },
    /// `counters(name, separator, style)`: all nested counters' values, outermost first.
    Counters {
        name: String,
        separator: String,
        style: ListStyleType,
    },
    /// url() and other unsupported items render nothing.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeclValue {
    /// Boxed: specified values are large and most declarations are stored long-term.
    Value(Box<Value>),
    Wide(CssWide),
    /// A value containing `var()`, parsed after substitution at computed-value time.
    Unparsed(Arc<UnparsedValue>),
    /// A custom property declaration.
    Custom {
        name: Arc<str>,
        value: CustomValue,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct UnparsedValue {
    /// The declared property (possibly a shorthand) to parse the substituted text as.
    pub property: String,
    pub css: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CustomValue {
    Tokens(Arc<str>),
    Wide(CssWide),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub id: LonghandId,
    pub value: DeclValue,
    pub important: bool,
    /// From an inline-axis logical property (`margin-inline-start`…): `id` is its
    /// left-to-right side, and right-to-left elements use the mirrored side.
    pub flip_in_rtl: bool,
}

impl LonghandId {
    /// The longhand for the opposite horizontal side (`margin-left` ↔ `margin-right`).
    pub fn mirrored(self) -> Self {
        let name = self.name();
        let swapped = if name.contains("left") {
            name.replace("left", "right")
        } else if name.contains("right") {
            name.replace("right", "left")
        } else {
            return self;
        };
        LonghandId::from_name(&swapped).unwrap_or(self)
    }
}

/// The four physical sides, in CSS shorthand order.
const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

fn side_ids(prefix: &str, suffix: &str) -> [LonghandId; 4] {
    SIDES.map(|side| {
        let name = if suffix.is_empty() {
            format!("{prefix}-{side}")
        } else {
            format!("{prefix}-{side}-{suffix}")
        };
        LonghandId::from_name(&name).expect("side longhand exists")
    })
}

fn parse_border_width<'i>(input: &mut Parser<'i>) -> ParseResult<Length> {
    if let Ok(px) = input.try_parse(|i| {
        let ident = i.expect_ident()?;
        Ok(match_ignore_ascii_case! { ident,
            "thin" => 1.0, "medium" => 3.0, "thick" => 5.0,
            _ => return Err(crate::values::err()),
        })
    }) {
        return Ok(Length::px(px));
    }
    parse_length(input, false)
}

fn parse_font_family<'i>(input: &mut Parser<'i>) -> ParseResult<Vec<FontFamily>> {
    input.parse_comma_separated(|i| {
        if let Ok(s) = i.try_parse(|i| i.expect_string().map(|s| s.to_string())) {
            return Ok(FontFamily::Named(s));
        }
        let first = i.expect_ident()?.clone();
        let mut words = vec![first.to_string()];
        while let Ok(w) = i.try_parse(|i| i.expect_ident().map(|s| s.to_string())) {
            words.push(w);
        }
        if words.len() == 1 {
            let generic = match_ignore_ascii_case! { &first,
                "serif" => Some(FontFamily::Serif),
                "sans-serif" => Some(FontFamily::SansSerif),
                "monospace" => Some(FontFamily::Monospace),
                "cursive" => Some(FontFamily::Cursive),
                "fantasy" => Some(FontFamily::Fantasy),
                // `-apple-system`/`BlinkMacSystemFont` are macOS-only aliases; elsewhere
                // browsers treat them as unknown family names and move on.
                "system-ui" => Some(FontFamily::SystemUi),
                "inherit" | "initial" | "unset" | "default" | "revert" => return invalid(i),
                _ => None,
            };
            if let Some(g) = generic {
                return Ok(g);
            }
        }
        Ok(FontFamily::Named(words.join(" ")))
    })
}

fn parse_font_size<'i>(input: &mut Parser<'i>) -> ParseResult<FontSize> {
    if let Ok(size) = input.try_parse(|i| {
        let ident = i.expect_ident()?;
        Ok(match_ignore_ascii_case! { ident,
            "xx-small" => FontSize::Absolute(0), "x-small" => FontSize::Absolute(1),
            "small" => FontSize::Absolute(2), "medium" => FontSize::Absolute(3),
            "large" => FontSize::Absolute(4), "x-large" => FontSize::Absolute(5),
            "xx-large" => FontSize::Absolute(6), "xxx-large" => FontSize::Absolute(7),
            "larger" => FontSize::Larger, "smaller" => FontSize::Smaller,
            _ => return Err(crate::values::err()),
        })
    }) {
        return Ok(size);
    }
    LengthPercentage::parse(input, false).map(FontSize::LengthPercentage)
}

fn parse_font_weight<'i>(input: &mut Parser<'i>) -> ParseResult<FontWeight> {
    match input.next()?.clone() {
        Token::Ident(ident) => Ok(match_ignore_ascii_case! { &ident,
            "normal" => FontWeight::Absolute(400),
            "bold" => FontWeight::Absolute(700),
            "bolder" => FontWeight::Bolder,
            "lighter" => FontWeight::Lighter,
            _ => return Err(crate::values::err()),
        }),
        Token::Number { value, .. } if (1.0..=1000.0).contains(&value) => {
            Ok(FontWeight::Absolute(value.round() as u16))
        }
        _ => Err(crate::values::err()),
    }
}

fn parse_line_height<'i>(input: &mut Parser<'i>) -> ParseResult<LineHeight> {
    if input
        .try_parse(|i| i.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(LineHeight::Normal);
    }
    if let Ok(n) = input.try_parse(|i| i.expect_number()) {
        if n < 0.0 {
            return invalid(input);
        }
        return Ok(LineHeight::Number(n));
    }
    LengthPercentage::parse(input, false).map(LineHeight::LengthPercentage)
}

fn parse_text_decoration_line<'i>(input: &mut Parser<'i>) -> ParseResult<TextDecorationLine> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(TextDecorationLine::NONE);
    }
    let mut lines = 0u8;
    let mut any = false;
    while let Ok(line) = input.try_parse(|i| {
        let ident = i.expect_ident()?;
        TextDecorationLine::from_ident(ident).ok_or_else(crate::values::err)
    }) {
        if any && line.0 & lines != 0 {
            return invalid(input);
        }
        lines |= line.0;
        any = true;
    }
    if any {
        Ok(TextDecorationLine(lines))
    } else {
        invalid(input)
    }
}

/// An SVG paint (`fill`, `stroke`); `currentcolor` stays a keyword, resolved at use.
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    None,
    Color(Color),
    /// A paint server reference (`url(#gradient)`); the fallback color is dropped.
    Url(Arc<str>),
}

impl Paint {
    pub fn parse<'i>(input: &mut Parser<'i>) -> ParseResult<Self> {
        if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
            return Ok(Self::None);
        }
        if let Ok(url) = input.try_parse(|i| i.expect_url().map(|u| u.to_string())) {
            let _ = input.try_parse(|i| {
                i.expect_ident_matching("none")
                    .map(|_| ())
                    .or_else(|_| Color::parse(i).map(|_| ()))
            });
            return Ok(Self::Url(url.into()));
        }
        Ok(Self::Color(Color::parse(input)?))
    }
}

impl std::fmt::Display for Paint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Color(Color::CurrentColor) => f.write_str("currentcolor"),
            Self::Color(Color::Rgba(c)) => write!(f, "{c}"),
            Self::Url(u) => write!(f, "url(\"{u}\")"),
        }
    }
}

fn parse_opacity<'i>(input: &mut Parser<'i>) -> ParseResult<f32> {
    if let Ok(p) = input.try_parse(|i| i.expect_percentage()) {
        return Ok(p.clamp(0.0, 1.0));
    }
    Ok(input.expect_number()?.clamp(0.0, 1.0))
}

/// Parses the value of one longhand (no CSS-wide keywords, no `!important`).
pub fn parse_longhand<'i>(id: LonghandId, input: &mut Parser<'i>) -> ParseResult<Value> {
    use LonghandId as L;
    Ok(match id {
        L::Display => Value::Display(Display::parse(input)?),
        L::Position => Value::Position(Position::parse(input)?),
        L::Float => Value::Float(Float::parse(input)?),
        L::Clear => Value::Clear(Clear::parse(input)?),
        L::Color
        | L::BackgroundColor
        | L::BorderTopColor
        | L::BorderRightColor
        | L::BorderBottomColor
        | L::BorderLeftColor => Value::Color(Color::parse(input)?),
        L::FontFamily => Value::FontFamily(parse_font_family(input)?.into()),
        L::FontSize => Value::FontSize(parse_font_size(input)?),
        L::FontWeight => Value::FontWeight(parse_font_weight(input)?),
        L::FontStyle => {
            let style = FontStyle::parse(input)?;
            if style == FontStyle::Oblique {
                // An optional angle is accepted and ignored.
                let _ = input.try_parse(|i| match i.next()? {
                    Token::Dimension { .. } => Ok(()),
                    _ => invalid(i),
                });
            }
            Value::FontStyle(style)
        }
        L::LineHeight => Value::LineHeight(parse_line_height(input)?),
        L::TextAlign => Value::TextAlign(TextAlign::parse(input)?),
        L::TextIndent => Value::LengthPercentage(LengthPercentage::parse(input, true)?),
        L::TextDecorationLine => Value::TextDecorationLine(parse_text_decoration_line(input)?),
        L::TextDecorationColor => Value::Color(Color::parse(input)?),
        L::TextDecorationStyle => Value::TextDecorationStyle(TextDecorationStyle::parse(input)?),
        L::TextDecorationThickness | L::TextUnderlineOffset => Value::Size(
            parse_decoration_length(input, id == L::TextUnderlineOffset)?,
        ),
        L::Direction => Value::Direction(Direction::parse(input)?),
        L::TextWrapMode => Value::TextWrapMode(TextWrapMode::parse(input)?),
        L::ListStylePosition => Value::ListStylePosition(ListStylePosition::parse(input)?),
        // Only the first layer of multi-layer values is used.
        L::BackgroundClip | L::BackgroundOrigin => {
            let first = BackgroundBox::parse(input)?;
            if id == L::BackgroundOrigin && first == BackgroundBox::Text {
                return invalid(input);
            }
            while input.next().is_ok() {}
            Value::BackgroundBox(first)
        }
        L::TextFillColor => Value::Color(Color::parse(input)?),
        L::ContainerType => Value::ContainerType(ContainerType::parse(input)?),
        L::ContainerName => Value::Names(parse_container_names(input)?),
        L::ListStyleImage => Value::Images(vec![parse_image(input)?]),
        L::AnimationName => {
            Value::AnimationNames(input.parse_comma_separated(|i| match i.next()? {
                Token::Ident(n) | Token::QuotedString(n) => Ok(n.to_string()),
                _ => Err(crate::values::err()),
            })?)
        }
        L::AnimationFillMode => {
            Value::FillModes(input.parse_comma_separated(AnimationFillMode::parse)?)
        }
        L::AnimationIterationCount => {
            Value::IterationCounts(input.parse_comma_separated(parse_iteration_count)?)
        }
        L::AnimationDirection => {
            Value::AnimationDirections(input.parse_comma_separated(AnimationDirection::parse)?)
        }
        L::UnicodeBidi => Value::UnicodeBidi(UnicodeBidi::parse(input)?),
        L::CounterReset | L::CounterIncrement | L::CounterSet => {
            if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                Value::Counters(Vec::new())
            } else {
                let default = if id == L::CounterIncrement { 1 } else { 0 };
                let mut list = Vec::new();
                while !input.is_exhausted() {
                    let name = input.expect_ident()?.to_string();
                    if ["none", "initial", "inherit", "unset", "default"]
                        .iter()
                        .any(|k| name.eq_ignore_ascii_case(k))
                    {
                        return invalid(input);
                    }
                    let value = input.try_parse(|i| i.expect_integer()).unwrap_or(default);
                    list.push((name, value));
                }
                Value::Counters(list)
            }
        }
        L::TextShadow => {
            if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                Value::Shadows(Vec::new())
            } else {
                let shadows = input.parse_comma_separated(parse_shadow)?;
                // Text shadows have no `inset` or spread.
                if shadows.iter().any(|s| s.inset || s.spread != Length::ZERO) {
                    return invalid(input);
                }
                Value::Shadows(shadows)
            }
        }
        L::WhiteSpace => Value::WhiteSpace(WhiteSpace::parse(input)?),
        L::Visibility => Value::Visibility(Visibility::parse(input)?),
        L::PointerEvents => Value::PointerEvents(PointerEvents::parse(input)?),
        L::ListStyleType => Value::ListStyleType(ListStyleType::parse(input)?),
        L::BoxSizing => Value::BoxSizing(BoxSizing::parse(input)?),
        L::Width | L::Height | L::MinWidth | L::MinHeight => {
            Value::Size(LengthPercentageAuto::parse_size(input, "auto")?)
        }
        L::MaxWidth | L::MaxHeight => Value::Size(LengthPercentageAuto::parse_size(input, "none")?),
        L::MarginTop
        | L::MarginRight
        | L::MarginBottom
        | L::MarginLeft
        | L::Top
        | L::Right
        | L::Bottom
        | L::Left => Value::Size(LengthPercentageAuto::parse(input, true, "auto")?),
        L::PaddingTop | L::PaddingRight | L::PaddingBottom | L::PaddingLeft => {
            Value::LengthPercentage(LengthPercentage::parse(input, false)?)
        }
        L::BorderTopWidth | L::BorderRightWidth | L::BorderBottomWidth | L::BorderLeftWidth => {
            Value::BorderWidth(parse_border_width(input)?)
        }
        L::BorderTopStyle | L::BorderRightStyle | L::BorderBottomStyle | L::BorderLeftStyle => {
            Value::BorderStyle(BorderStyle::parse(input)?)
        }
        L::OverflowX | L::OverflowY => Value::Overflow(Overflow::parse(input)?),
        L::ZIndex => {
            if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                Value::ZIndex(None)
            } else {
                Value::ZIndex(Some(input.expect_integer()?))
            }
        }
        L::Opacity => Value::Opacity(parse_opacity(input)?),
        L::TextTransform => Value::TextTransform(TextTransform::parse(input)?),
        L::FontVariantCaps => Value::FontVariantCaps(FontVariantCaps::parse(input)?),
        L::LetterSpacing | L::WordSpacing => {
            if input
                .try_parse(|i| i.expect_ident_matching("normal"))
                .is_ok()
            {
                Value::Spacing(None)
            } else {
                Value::Spacing(Some(LengthPercentage::parse(input, true)?))
            }
        }
        L::VerticalAlign => match input.try_parse(VerticalAlignKeyword::parse) {
            Ok(k) => Value::VerticalAlign(VerticalAlign::Keyword(k)),
            Err(_) => Value::VerticalAlign(VerticalAlign::LengthPercentage(
                LengthPercentage::parse(input, true)?,
            )),
        },
        L::Content => Value::Content(parse_content(input)?),
        L::BorderCollapse => Value::BorderCollapse(BorderCollapse::parse(input)?),
        L::BorderSpacing => {
            let h = parse_length(input, false)?;
            let v = input.try_parse(|i| parse_length(i, false)).unwrap_or(h);
            Value::BorderSpacing(h, v)
        }
        L::CaptionSide => Value::CaptionSide(CaptionSide::parse(input)?),
        L::TableLayout => Value::TableLayout(TableLayout::parse(input)?),
        L::Appearance => {
            let ident = input.expect_ident()?;
            let v = match ident.to_ascii_lowercase().as_str() {
                "none" => Appearance::None,
                "auto" | "button" | "checkbox" | "listbox" | "menulist" | "menulist-button"
                | "meter" | "progress-bar" | "push-button" | "radio" | "searchfield"
                | "slider-horizontal" | "square-button" | "textarea" | "textfield" => {
                    Appearance::Auto
                }
                _ => return Err(crate::values::err()),
            };
            Value::Appearance(v)
        }
        L::DominantBaseline => Value::DominantBaseline(DominantBaseline::parse(input)?),
        L::BorderTopLeftRadius
        | L::BorderTopRightRadius
        | L::BorderBottomRightRadius
        | L::BorderBottomLeftRadius => {
            let h = LengthPercentage::parse(input, false)?;
            let v = input
                .try_parse(|i| LengthPercentage::parse(i, false))
                .unwrap_or(h);
            Value::Radius(h, v)
        }
        L::BoxShadow => {
            if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                Value::Shadows(Vec::new())
            } else {
                Value::Shadows(input.parse_comma_separated(parse_shadow)?)
            }
        }
        L::BackgroundImage | L::MaskImage => {
            Value::Images(input.parse_comma_separated(parse_image)?)
        }
        // Only the first layer of multi-layer values is used.
        L::BackgroundRepeat | L::MaskRepeat => {
            let (x, y) = parse_repeat(input)?;
            while input.next().is_ok() {}
            Value::BackgroundRepeat(x, y)
        }
        L::BackgroundPosition | L::MaskPosition => {
            let (x, y) = parse_position(input)?;
            while input.next().is_ok() {}
            Value::BackgroundPosition(x, y)
        }
        L::OverflowWrap => Value::OverflowWrap(OverflowWrap::parse(input)?),
        L::AspectRatio => {
            let auto = input.try_parse(|i| i.expect_ident_matching("auto")).is_ok();
            let ratio = input
                .try_parse(|i| -> ParseResult<f32> {
                    let w = i.expect_number()?;
                    let h = if i.try_parse(|i| i.expect_delim('/')).is_ok() {
                        i.expect_number()?
                    } else {
                        1.0
                    };
                    if w <= 0.0 || h <= 0.0 {
                        return invalid(i);
                    }
                    Ok(w / h)
                })
                .ok();
            let auto = auto || input.try_parse(|i| i.expect_ident_matching("auto")).is_ok();
            if !auto && ratio.is_none() {
                return invalid(input);
            }
            Value::AspectRatio(auto, ratio)
        }
        L::ObjectFit => Value::ObjectFit(ObjectFit::parse(input)?),
        L::ObjectPosition => {
            let (x, y) = parse_position(input)?;
            Value::BackgroundPosition(x, y)
        }
        L::OutlineWidth => Value::BorderWidth(parse_border_width(input)?),
        L::OutlineStyle => {
            if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                Value::OutlineStyle(None)
            } else {
                Value::OutlineStyle(Some(BorderStyle::parse(input)?))
            }
        }
        L::OutlineColor => {
            if input
                .try_parse(|i| i.expect_ident_matching("invert"))
                .is_ok()
            {
                Value::Color(Color::CurrentColor)
            } else {
                Value::Color(Color::parse(input)?)
            }
        }
        L::OutlineOffset => Value::BorderWidth(parse_length(input, true)?),
        L::Filter => Value::Filter(parse_filter(input)?),
        L::Clip => {
            if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                Value::ClipRect(None)
            } else {
                input.expect_function_matching("rect")?;
                let sides = input.parse_nested_block(|i| {
                    let mut sides = [None; 4];
                    for (k, side) in sides.iter_mut().enumerate() {
                        if k > 0 {
                            // Legacy syntax separates the offsets with spaces.
                            let _ = i.try_parse(|i| i.expect_comma());
                        }
                        if i.try_parse(|i| i.expect_ident_matching("auto")).is_err() {
                            *side = Some(parse_length(i, true)?);
                        }
                    }
                    Ok(sides)
                })?;
                Value::ClipRect(Some(sides))
            }
        }
        L::ClipPath => {
            if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                Value::ClipInset(None)
            } else {
                // `inset()` (its `round` radii ignored) and `polygon()`,
                // which clips to its bounding box: exact for the empty
                // polygons that hide content, a rectangle around others.
                let function = input.expect_function()?.clone();
                let sides = if function.eq_ignore_ascii_case("polygon") {
                    input.parse_nested_block(polygon_bounds)?
                } else if function.eq_ignore_ascii_case("inset") {
                    input.parse_nested_block(|i| {
                        let sides = parse_four(i, |i| LengthPercentage::parse(i, true))?;
                        if i.try_parse(|i| i.expect_ident_matching("round")).is_ok() {
                            while i.next().is_ok() {}
                        }
                        Ok(sides)
                    })?
                } else {
                    return Err(crate::values::err());
                };
                Value::ClipInset(Some(Box::new(sides)))
            }
        }
        L::TextOverflow => {
            let v = TextOverflow::parse(input)?;
            let _ = input.try_parse(TextOverflow::parse);
            Value::TextOverflow(v)
        }
        L::WebkitLineClamp => {
            if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                Value::LineClamp(None)
            } else {
                let lines = input.expect_integer()?;
                Value::LineClamp(Some(
                    u32::try_from(lines)
                        .ok()
                        .filter(|&n| n > 0)
                        .ok_or_else(crate::values::err)?,
                ))
            }
        }
        L::WebkitBoxOrient => Value::BoxOrient(BoxOrient::parse(input)?),
        L::Transform => Value::Transform(crate::transform::parse_transform(input)?),
        L::TranslateProperty => {
            Value::Transform(crate::transform::parse_translate_property(input)?)
        }
        L::RotateProperty => Value::Transform(crate::transform::parse_rotate_property(input)?),
        L::ScaleProperty => Value::Transform(crate::transform::parse_scale_property(input)?),
        L::TransformOrigin => {
            let (x, y) = parse_position(input)?;
            let _ = input.try_parse(|i| parse_length(i, true));
            Value::BackgroundPosition(x, y)
        }
        L::GridTemplateColumns | L::GridTemplateRows => {
            Value::TrackList(Box::new(crate::grid::parse_track_list(input)?))
        }
        L::GridTemplateAreas => {
            Value::TemplateAreas(Box::new(crate::grid::parse_template_areas(input)?))
        }
        L::GridAutoColumns | L::GridAutoRows => {
            Value::AutoTracks(crate::grid::parse_auto_tracks(input)?)
        }
        L::GridAutoFlow => Value::AutoFlow(crate::grid::parse_auto_flow(input)?),
        L::GridRowStart | L::GridRowEnd | L::GridColumnStart | L::GridColumnEnd => {
            Value::GridLine(crate::grid::parse_grid_line(input)?)
        }
        L::JustifyItems | L::JustifySelf => {
            // `legacy` keywords map to their plain alignment.
            let _ = input.try_parse(|i| i.expect_ident_matching("legacy"));
            let value = input
                .try_parse(Alignment::parse_value)
                .unwrap_or(Alignment::Normal);
            Value::Alignment(value)
        }
        L::WordBreak => Value::WordBreak(WordBreak::parse(input)?),
        L::Cursor => {
            // `[<url> [<x> <y>]?,]* <keyword>`: custom images are not drawn, so
            // the keyword fallback is the cursor.
            while input
                .try_parse(|i| {
                    i.expect_url_or_string()?;
                    let _ = i.try_parse(|i| -> ParseResult<()> {
                        i.expect_number()?;
                        i.expect_number()?;
                        Ok(())
                    });
                    i.expect_comma()
                })
                .is_ok()
            {}
            Value::Cursor(Cursor::parse(input)?)
        }
        L::Fill | L::Stroke => Value::Paint(Paint::parse(input)?),
        L::StrokeWidth => Value::LengthPercentage(LengthPercentage::parse(input, false)?),
        L::FillOpacity | L::StrokeOpacity => Value::Opacity(parse_opacity(input)?),
        L::BackgroundSize | L::MaskSize => {
            let size = parse_background_size(input)?;
            while input.next().is_ok() {}
            Value::BackgroundSize(size)
        }
        L::Custom => return invalid(input),
        L::FlexDirection => Value::FlexDirection(FlexDirection::parse(input)?),
        L::FlexWrap => Value::FlexWrap(FlexWrap::parse(input)?),
        L::JustifyContent | L::AlignItems | L::AlignSelf | L::AlignContent => {
            Value::Alignment(Alignment::parse_value(input)?)
        }
        L::FlexGrow | L::FlexShrink => {
            let n = input.expect_number()?;
            if n < 0.0 {
                return invalid(input);
            }
            Value::Number(n)
        }
        L::FlexBasis => Value::FlexBasis(parse_flex_basis(input)?),
        L::Order => Value::Integer(input.expect_integer()?),
        L::RowGap | L::ColumnGap => {
            if input
                .try_parse(|i| i.expect_ident_matching("normal"))
                .is_ok()
            {
                Value::Gap(None)
            } else {
                Value::Gap(Some(LengthPercentage::parse(input, false)?))
            }
        }
    })
}

fn parse_flex_basis<'i>(input: &mut Parser<'i>) -> ParseResult<FlexBasis> {
    if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
        return Ok(FlexBasis::Auto);
    }
    if input
        .try_parse(|i| i.expect_ident_matching("content"))
        .is_ok()
    {
        return Ok(FlexBasis::Content);
    }
    LengthPercentage::parse(input, false).map(FlexBasis::LengthPercentage)
}

/// Why a declaration was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclarationError {
    /// The property is valid CSS that Aero does not implement yet.
    UnsupportedProperty,
    /// The value uses a feature Aero does not implement yet (e.g. `var()`, `calc()`).
    UnsupportedValue,
    UnknownProperty,
    InvalidValue,
}

const KNOWN_UNSUPPORTED: &[&str] = &[
    "animation-duration",
    "animation-delay",
    "animation-timing-function",
    "animation-play-state",
    "animation-composition",
    "animation-timeline",
    "background-attachment",
    "font-stretch",
    "quotes",
    "resize",
    "transition",
    "user-select",
    "will-change",
    "writing-mode",
];

fn value_uses_unsupported_function(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "attr(", "anchor(", "round(", "mod(", "rem(", "circle(", "ellipse(", "polygon(", "path(",
        "url(",
    ]
    .iter()
    .any(|f| lower.contains(f))
}

/// Parses one declaration (`name: value [!important]`) into longhand declarations.
pub fn parse_declaration<'i>(
    name: &str,
    input: &mut Parser<'i>,
) -> Result<Vec<Declaration>, DeclarationError> {
    let start = input.position();
    // Vendor-prefixed aliases of standard properties (e.g. `-webkit-mask-image`).
    let name = match name
        .strip_prefix("-webkit-")
        .or_else(|| name.strip_prefix("-moz-"))
    {
        Some(standard)
            if shorthand_longhands(name).is_none() && shorthand_longhands(standard).is_some() =>
        {
            standard
        }
        _ => name,
    };
    let physical = physical_name(name);
    let flip_in_rtl = is_inline_axis_logical(name);
    let name = physical.as_deref().unwrap_or(name);
    let result = parse_declaration_inner(name, input).map(|decls| {
        decls.map(|mut decls| {
            for d in &mut decls {
                d.flip_in_rtl = flip_in_rtl;
            }
            decls
        })
    });
    if !matches!(result, Ok(Some(_))) {
        // Consume the rest so callers see a fully parsed declaration.
        while input.next().is_ok() {}
    }
    match result {
        Ok(Some(decls)) => Ok(decls),
        Ok(None) => {
            if name.starts_with("--")
                || name.starts_with('-')
                || KNOWN_UNSUPPORTED
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(name))
            {
                Err(DeclarationError::UnsupportedProperty)
            } else {
                Err(DeclarationError::UnknownProperty)
            }
        }
        Err(()) => {
            if value_uses_unsupported_function(input.slice_from(start)) {
                Err(DeclarationError::UnsupportedValue)
            } else {
                Err(DeclarationError::InvalidValue)
            }
        }
    }
}

/// Consumes the value up to an optional trailing `!important`; returns (text, important).
fn value_and_importance<'i>(input: &mut Parser<'i>) -> Result<(String, bool), ()> {
    let start = input.position();
    let _ = input.parse_until_before(Delimiter::Bang, |i| {
        while i.next().is_ok() {}
        Ok::<_, cssparser::ParseError<()>>(())
    });
    let text = input.slice_from(start).trim().to_owned();
    let important = input.try_parse(cssparser::parse_important).is_ok();
    input.expect_exhausted().map_err(|_| ())?;
    Ok((text, important))
}

/// `Ok(None)` for an unknown property, `Err` for an invalid value.
fn parse_declaration_inner<'i>(
    name: &str,
    input: &mut Parser<'i>,
) -> Result<Option<Vec<Declaration>>, ()> {
    if name.starts_with("--") {
        let (text, important) = value_and_importance(input)?;
        let value = match CssWide::from_ident(&text) {
            Some(wide) => CustomValue::Wide(wide),
            None => CustomValue::Tokens(text.into()),
        };
        return Ok(Some(vec![Declaration {
            id: LonghandId::Custom,
            value: DeclValue::Custom {
                name: name.into(),
                value,
            },
            important,
            flip_in_rtl: false,
        }]));
    }
    let Some(longhands) = shorthand_longhands(name) else {
        return Ok(None);
    };
    let state = input.state();
    if crate::variables::contains_var(input) {
        input.reset(&state);
        let (css, important) = value_and_importance(input)?;
        let unparsed = Arc::new(UnparsedValue {
            property: name.to_ascii_lowercase(),
            css,
        });
        return Ok(Some(
            longhands
                .into_iter()
                .map(|id| Declaration {
                    id,
                    value: DeclValue::Unparsed(unparsed.clone()),
                    important,
                    flip_in_rtl: false,
                })
                .collect(),
        ));
    }
    input.reset(&state);
    let important = |input: &mut Parser<'i>| -> Result<bool, ()> {
        let important = input.try_parse(cssparser::parse_important).is_ok();
        input.expect_exhausted().map_err(|_| ())?;
        Ok(important)
    };
    // CSS-wide keywords apply to every longhand of a shorthand.
    if let Ok(wide) = input.try_parse(|i| {
        let w = CssWide::parse(i)?;
        if i.is_exhausted() || i.try_parse(|i| i.expect_delim('!')).is_ok() {
            Ok(w)
        } else {
            invalid(i)
        }
    }) {
        // Re-parse the `!important` tail if present.
        let important = input
            .try_parse(|i| i.expect_ident_matching("important"))
            .is_ok();
        input.expect_exhausted().map_err(|_| ())?;
        return Ok(Some(
            longhands
                .iter()
                .map(|&id| Declaration {
                    id,
                    value: DeclValue::Wide(wide),
                    important,
                    flip_in_rtl: false,
                })
                .collect(),
        ));
    }
    // The value ends before `!important`, so list-valued properties (whose last item
    // would otherwise run into it) parse the same with and without it.
    let values: Vec<(LonghandId, Value)> = input
        .parse_until_before(Delimiter::Bang, |input| {
            if let Some(id) = LonghandId::from_name(name) {
                Ok(vec![(id, parse_longhand(id, input)?)])
            } else {
                parse_shorthand(name, input)
            }
        })
        .map_err(|_| ())?;
    let important = important(input)?;
    Ok(Some(
        values
            .into_iter()
            .map(|(id, value)| Declaration {
                id,
                value: DeclValue::Value(Box::new(value)),
                important,
                flip_in_rtl: false,
            })
            .collect(),
    ))
}

/// Flow-relative sides in horizontal-tb, left-to-right writing (CSS Logical §4).
const LOGICAL_SIDES: [(&str, &str); 4] = [
    ("inline-start", "left"),
    ("inline-end", "right"),
    ("block-start", "top"),
    ("block-end", "bottom"),
];

/// The physical property a logical longhand maps to (`margin-inline-start` is
/// `margin-left`, `inline-size` is `width`). Writing modes and `direction` are not
/// supported, so the horizontal-tb left-to-right mapping always applies.
fn physical_name(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let fixed = match lower.as_str() {
        "inline-size" => "width",
        "block-size" => "height",
        "min-inline-size" => "min-width",
        "min-block-size" => "min-height",
        "max-inline-size" => "max-width",
        "max-block-size" => "max-height",
        "border-start-start-radius" => "border-top-left-radius",
        "border-start-end-radius" => "border-top-right-radius",
        "border-end-start-radius" => "border-bottom-left-radius",
        "border-end-end-radius" => "border-bottom-right-radius",
        _ => "",
    };
    if !fixed.is_empty() {
        return Some(fixed.into());
    }
    for prefix in ["margin", "padding", "border", "inset"] {
        let Some(rest) = lower.strip_prefix(prefix).and_then(|r| r.strip_prefix('-')) else {
            continue;
        };
        for (logical, physical) in LOGICAL_SIDES {
            let Some(suffix) = rest.strip_prefix(logical) else {
                continue;
            };
            let valid = match prefix {
                "border" => matches!(suffix, "" | "-width" | "-style" | "-color"),
                _ => suffix.is_empty(),
            };
            if !valid {
                return None;
            }
            return Some(match prefix {
                "inset" => physical.into(),
                _ => format!("{prefix}-{physical}{suffix}"),
            });
        }
    }
    None
}

/// Logical properties whose physical side depends on the inline direction:
/// `*-inline-*` (except `inline-size` and its min/max) and the corner radii.
fn is_inline_axis_logical(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.contains("-inline") && !lower.ends_with("inline-size"))
        || matches!(
            lower.as_str(),
            "border-start-start-radius"
                | "border-start-end-radius"
                | "border-end-start-radius"
                | "border-end-end-radius"
        )
}

/// The two physical properties of a flow-relative pair shorthand (`margin-inline`
/// sets `margin-left` and `margin-right`).
fn logical_pair(lower: &str) -> Option<(String, String)> {
    let (prefix, rest) = ["margin", "padding", "border", "inset"]
        .iter()
        .find_map(|p| {
            lower
                .strip_prefix(p)
                .and_then(|r| r.strip_prefix('-'))
                .map(|r| (*p, r))
        })?;
    let (axis, suffix) = if let Some(s) = rest.strip_prefix("inline") {
        (("left", "right"), s)
    } else {
        (("top", "bottom"), rest.strip_prefix("block")?)
    };
    let valid = match prefix {
        "border" => matches!(suffix, "" | "-width" | "-style" | "-color"),
        _ => suffix.is_empty(),
    };
    if !valid {
        return None;
    }
    let side = |s: &str| match prefix {
        "inset" => s.to_owned(),
        _ => format!("{prefix}-{s}{suffix}"),
    };
    Some((side(axis.0), side(axis.1)))
}

/// The longhands a property name sets, or `None` if Aero does not know the property.
pub fn shorthand_longhands(name: &str) -> Option<Vec<LonghandId>> {
    use LonghandId as L;
    if let Some(id) = LonghandId::from_name(name) {
        return Some(vec![id]);
    }
    let lower = name.to_ascii_lowercase();
    if let Some(physical) = physical_name(&lower) {
        return shorthand_longhands(&physical);
    }
    if let Some((a, b)) = logical_pair(&lower) {
        let mut ids = shorthand_longhands(&a)?;
        ids.extend(shorthand_longhands(&b)?);
        return Some(ids);
    }
    Some(match lower.as_str() {
        "margin" => side_ids("margin", "").to_vec(),
        "padding" => side_ids("padding", "").to_vec(),
        "inset" => vec![L::Top, L::Right, L::Bottom, L::Left],
        "border-width" => side_ids("border", "width").to_vec(),
        "border-style" => side_ids("border", "style").to_vec(),
        "border-color" => side_ids("border", "color").to_vec(),
        "border" => [
            side_ids("border", "width"),
            side_ids("border", "style"),
            side_ids("border", "color"),
        ]
        .concat(),
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            ["width", "style", "color"]
                .iter()
                .map(|s| L::from_name(&format!("{lower}-{s}")).expect("border side longhand"))
                .collect()
        }
        "mask" => vec![L::MaskImage, L::MaskRepeat, L::MaskPosition, L::MaskSize],
        "background" => vec![
            L::BackgroundColor,
            L::BackgroundImage,
            L::BackgroundRepeat,
            L::BackgroundPosition,
            L::BackgroundSize,
        ],
        "border-radius" => vec![
            L::BorderTopLeftRadius,
            L::BorderTopRightRadius,
            L::BorderBottomRightRadius,
            L::BorderBottomLeftRadius,
        ],
        "font-variant" => vec![L::FontVariantCaps],
        "font" => vec![
            L::FontStyle,
            L::FontVariantCaps,
            L::FontWeight,
            L::FontSize,
            L::LineHeight,
            L::FontFamily,
        ],
        "overflow" => vec![L::OverflowX, L::OverflowY],
        "text-wrap" => vec![L::TextWrapMode],
        "container" => vec![L::ContainerName, L::ContainerType],
        "animation" => vec![
            L::AnimationName,
            L::AnimationFillMode,
            L::AnimationIterationCount,
            L::AnimationDirection,
        ],
        "text-decoration" => vec![
            L::TextDecorationLine,
            L::TextDecorationStyle,
            L::TextDecorationColor,
            L::TextDecorationThickness,
        ],
        "list-style" => vec![L::ListStyleType, L::ListStylePosition, L::ListStyleImage],
        "flex" => vec![L::FlexGrow, L::FlexShrink, L::FlexBasis],
        "word-wrap" => vec![L::OverflowWrap],
        "outline" => vec![L::OutlineWidth, L::OutlineStyle, L::OutlineColor],
        "grid-row" => vec![L::GridRowStart, L::GridRowEnd],
        "grid-column" => vec![L::GridColumnStart, L::GridColumnEnd],
        "grid-area" => vec![
            L::GridRowStart,
            L::GridColumnStart,
            L::GridRowEnd,
            L::GridColumnEnd,
        ],
        "grid-template" => vec![
            L::GridTemplateRows,
            L::GridTemplateColumns,
            L::GridTemplateAreas,
        ],
        "place-items" => vec![L::AlignItems, L::JustifyItems],
        "place-self" => vec![L::AlignSelf, L::JustifySelf],
        "place-content" => vec![L::AlignContent, L::JustifyContent],
        "flex-flow" => vec![L::FlexDirection, L::FlexWrap],
        "gap" | "grid-gap" => vec![L::RowGap, L::ColumnGap],
        _ => return None,
    })
}

/// 1–4 values expanded to top/right/bottom/left.
fn parse_four<'i, T: Clone>(
    input: &mut Parser<'i>,
    mut parse: impl FnMut(&mut Parser<'i>) -> ParseResult<T>,
) -> ParseResult<[T; 4]> {
    let first = parse(input)?;
    let mut rest = Vec::new();
    while rest.len() < 3 {
        match input.try_parse(&mut parse) {
            Ok(v) => rest.push(v),
            Err(_) => break,
        }
    }
    let [t, r, b, l] = match rest.len() {
        0 => [first.clone(), first.clone(), first.clone(), first],
        1 => [first.clone(), rest[0].clone(), first, rest[0].clone()],
        2 => [first, rest[0].clone(), rest[1].clone(), rest[0].clone()],
        _ => [first, rest[0].clone(), rest[1].clone(), rest[2].clone()],
    };
    Ok([t, r, b, l])
}

fn sides(ids: [LonghandId; 4], values: [Value; 4]) -> Vec<(LonghandId, Value)> {
    ids.into_iter().zip(values).collect()
}

/// Skips one component value (used for unsupported parts of `background`).
fn skip_component<'i>(input: &mut Parser<'i>) -> ParseResult<()> {
    match input.next()? {
        Token::Function(_)
        | Token::ParenthesisBlock
        | Token::SquareBracketBlock
        | Token::CurlyBracketBlock => input.parse_nested_block(|i| -> ParseResult<()> {
            while i.next().is_ok() {}
            Ok(())
        }),
        Token::Delim('!') => invalid(input),
        _ => Ok(()),
    }
}

fn parse_shorthand<'i>(
    name: &str,
    input: &mut Parser<'i>,
) -> ParseResult<Vec<(LonghandId, Value)>> {
    use LonghandId as L;
    let lower = name.to_ascii_lowercase();
    if let Some((a, b)) = logical_pair(&lower) {
        if let (Some(a), Some(b)) = (LonghandId::from_name(&a), LonghandId::from_name(&b)) {
            // One or two values: start then end (the end defaults to the start).
            let start = parse_longhand(a, input)?;
            let end = input
                .try_parse(|i| parse_longhand(b, i))
                .unwrap_or_else(|_| start.clone());
            return Ok(vec![(a, start), (b, end)]);
        }
        // `border-inline`/`border-block`: one border-side value for both sides.
        let start = parse_shorthand(&a, input)?;
        let end: Vec<_> = start
            .iter()
            .map(|(id, value)| {
                let name = id.name().replacen(&a, &b, 1);
                (
                    LonghandId::from_name(&name).expect("border side longhand"),
                    value.clone(),
                )
            })
            .collect();
        return Ok(start.into_iter().chain(end).collect());
    }
    Ok(match lower.as_str() {
        "margin" => sides(
            side_ids("margin", ""),
            parse_four(input, |i| {
                LengthPercentageAuto::parse(i, true, "auto").map(Value::Size)
            })?,
        ),
        "inset" => sides(
            [L::Top, L::Right, L::Bottom, L::Left],
            parse_four(input, |i| {
                LengthPercentageAuto::parse(i, true, "auto").map(Value::Size)
            })?,
        ),
        "padding" => sides(
            side_ids("padding", ""),
            parse_four(input, |i| {
                LengthPercentage::parse(i, false).map(Value::LengthPercentage)
            })?,
        ),
        "border-width" => sides(
            side_ids("border", "width"),
            parse_four(input, |i| parse_border_width(i).map(Value::BorderWidth))?,
        ),
        "border-style" => sides(
            side_ids("border", "style"),
            parse_four(input, |i| BorderStyle::parse(i).map(Value::BorderStyle))?,
        ),
        "border-color" => sides(
            side_ids("border", "color"),
            parse_four(input, |i| Color::parse(i).map(Value::Color))?,
        ),
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let (mut width, mut style, mut color) = (None, None, None);
            loop {
                if width.is_none()
                    && let Ok(w) = input.try_parse(parse_border_width)
                {
                    width = Some(w);
                    continue;
                }
                if style.is_none()
                    && let Ok(s) = input.try_parse(BorderStyle::parse)
                {
                    style = Some(s);
                    continue;
                }
                if color.is_none()
                    && let Ok(c) = input.try_parse(Color::parse)
                {
                    color = Some(c);
                    continue;
                }
                break;
            }
            if width.is_none() && style.is_none() && color.is_none() {
                return invalid(input);
            }
            let width = Value::BorderWidth(width.unwrap_or(Length::px(3.0)));
            let style = Value::BorderStyle(style.unwrap_or(BorderStyle::None));
            let color = Value::Color(color.unwrap_or(Color::CurrentColor));
            let side_list: Vec<&str> = if lower == "border" {
                SIDES.to_vec()
            } else {
                vec![&lower["border-".len()..]]
            };
            let mut out = Vec::new();
            for side in side_list {
                let id =
                    |s: &str| L::from_name(&format!("border-{side}-{s}")).expect("border longhand");
                out.push((id("width"), width.clone()));
                out.push((id("style"), style.clone()));
                out.push((id("color"), color.clone()));
            }
            out
        }
        "mask" => parse_shorthand("background", input)?
            .into_iter()
            .filter_map(|(id, value)| {
                let id = match id {
                    L::BackgroundImage => L::MaskImage,
                    L::BackgroundRepeat => L::MaskRepeat,
                    L::BackgroundPosition => L::MaskPosition,
                    L::BackgroundSize => L::MaskSize,
                    _ => return None,
                };
                Some((id, value))
            })
            .collect(),
        "background" => {
            // Color plus the first layer's image, position/size and repeat.
            let mut color = None;
            let mut images = Vec::new();
            let (mut repeat, mut position, mut size) = (None, None, None);
            let mut layer = 0;
            loop {
                while !input.is_exhausted() {
                    if layer == 0
                        && position.is_none()
                        && let Ok(p) = input.try_parse(parse_position)
                    {
                        position = Some(p);
                        if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                            size = Some(parse_background_size(input)?);
                        }
                        continue;
                    }
                    if layer == 0
                        && repeat.is_none()
                        && let Ok(r) = input.try_parse(parse_repeat)
                    {
                        repeat = Some(r);
                        continue;
                    }
                    if input.try_parse(|i| i.expect_delim('!')).is_ok() {
                        return invalid(input);
                    }
                    if color.is_none()
                        && let Ok(c) = input.try_parse(Color::parse)
                    {
                        color = Some(c);
                        continue;
                    }
                    if let Ok(image) = input.try_parse(parse_image) {
                        images.push(image);
                        continue;
                    }
                    if input.try_parse(|i| i.expect_comma()).is_ok() {
                        layer += 1;
                        break;
                    }
                    skip_component(input)?;
                }
                if input.is_exhausted() {
                    break;
                }
            }
            let (rx, ry) = repeat.unwrap_or((true, true));
            let (px, py) = position.unwrap_or((
                LengthPercentage::Percent(0.0),
                LengthPercentage::Percent(0.0),
            ));
            vec![
                (
                    L::BackgroundColor,
                    Value::Color(color.unwrap_or(Color::Rgba(crate::values::Rgba::TRANSPARENT))),
                ),
                (
                    L::BackgroundImage,
                    Value::Images(if images.is_empty() {
                        vec![Image::None]
                    } else {
                        images
                    }),
                ),
                (L::BackgroundRepeat, Value::BackgroundRepeat(rx, ry)),
                (L::BackgroundPosition, Value::BackgroundPosition(px, py)),
                (
                    L::BackgroundSize,
                    Value::BackgroundSize(size.unwrap_or(BackgroundSize::Explicit(None, None))),
                ),
            ]
        }
        "border-radius" => {
            let horizontal = parse_four(input, |i| LengthPercentage::parse(i, false))?;
            let vertical = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                parse_four(input, |i| LengthPercentage::parse(i, false))?
            } else {
                horizontal
            };
            // parse_four yields top/right/bottom/left order; corners are TL, TR, BR, BL.
            [
                L::BorderTopLeftRadius,
                L::BorderTopRightRadius,
                L::BorderBottomRightRadius,
                L::BorderBottomLeftRadius,
            ]
            .into_iter()
            .zip(horizontal.into_iter().zip(vertical))
            .map(|(id, (h, v))| (id, Value::Radius(h, v)))
            .collect()
        }
        "overflow" => {
            let x = Overflow::parse(input)?;
            let y = input.try_parse(Overflow::parse).unwrap_or(x);
            vec![
                (L::OverflowX, Value::Overflow(x)),
                (L::OverflowY, Value::Overflow(y)),
            ]
        }
        "container" => {
            // `<name>+ [ / <type> ]`
            let names = parse_container_names(input)?;
            let kind = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                ContainerType::parse(input)?
            } else {
                ContainerType::Normal
            };
            vec![
                (L::ContainerName, Value::Names(names)),
                (L::ContainerType, Value::ContainerType(kind)),
            ]
        }
        "font-variant" => {
            // Only the caps keywords take effect; ligature, numeric, east-asian and
            // position values are accepted and ignored.
            let mut caps = FontVariantCaps::Normal;
            while let Ok(token) = input.next() {
                match token.clone() {
                    Token::Ident(ident) => {
                        if let Some(c) = FontVariantCaps::from_ident(&ident) {
                            caps = c;
                        }
                    }
                    Token::Function(_) => {
                        input.parse_nested_block(|i| -> ParseResult<()> {
                            while i.next().is_ok() {}
                            Ok(())
                        })?;
                    }
                    _ => return invalid(input),
                }
            }
            vec![(L::FontVariantCaps, Value::FontVariantCaps(caps))]
        }
        "text-wrap" => {
            // `balance`, `pretty` and `stable` wrap like `wrap` (text-wrap-style is not
            // supported).
            let mode = match input.expect_ident()?.to_ascii_lowercase().as_str() {
                "nowrap" => TextWrapMode::Nowrap,
                "wrap" | "auto" | "balance" | "pretty" | "stable" => TextWrapMode::Wrap,
                _ => return invalid(input),
            };
            vec![(L::TextWrapMode, Value::TextWrapMode(mode))]
        }
        "animation" => {
            let layers = input.parse_comma_separated(parse_animation_layer)?;
            vec![
                (
                    L::AnimationName,
                    Value::AnimationNames(layers.iter().map(|l| l.0.clone()).collect()),
                ),
                (
                    L::AnimationFillMode,
                    Value::FillModes(layers.iter().map(|l| l.1).collect()),
                ),
                (
                    L::AnimationIterationCount,
                    Value::IterationCounts(layers.iter().map(|l| l.2).collect()),
                ),
                (
                    L::AnimationDirection,
                    Value::AnimationDirections(layers.iter().map(|l| l.3).collect()),
                ),
            ]
        }
        "text-decoration" => {
            let (mut line, mut style, mut color, mut thickness) = (None, None, None, None);
            while !input.is_exhausted() {
                if line.is_none()
                    && let Ok(l) = input.try_parse(parse_text_decoration_line)
                {
                    line = Some(l);
                    continue;
                }
                if style.is_none()
                    && let Ok(s) = input.try_parse(TextDecorationStyle::parse)
                {
                    style = Some(s);
                    continue;
                }
                if color.is_none()
                    && let Ok(c) = input.try_parse(Color::parse)
                {
                    color = Some(c);
                    continue;
                }
                if thickness.is_none()
                    && let Ok(t) = input.try_parse(|i| parse_decoration_length(i, false))
                {
                    thickness = Some(t);
                    continue;
                }
                // Anything else (such as `!important`) is left for the caller to check.
                break;
            }
            vec![
                (
                    L::TextDecorationLine,
                    Value::TextDecorationLine(line.unwrap_or(TextDecorationLine::NONE)),
                ),
                (
                    L::TextDecorationStyle,
                    Value::TextDecorationStyle(style.unwrap_or(TextDecorationStyle::Solid)),
                ),
                (
                    L::TextDecorationColor,
                    Value::Color(color.unwrap_or(Color::CurrentColor)),
                ),
                (
                    L::TextDecorationThickness,
                    Value::Size(thickness.unwrap_or(LengthPercentageAuto::Auto)),
                ),
            ]
        }
        "list-style" => {
            let (mut kind, mut position, mut image) = (None, None, None);
            let mut nones = 0;
            while !input.is_exhausted() {
                if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                    nones += 1;
                    continue;
                }
                if position.is_none()
                    && let Ok(p) = input.try_parse(ListStylePosition::parse)
                {
                    position = Some(p);
                    continue;
                }
                if kind.is_none()
                    && let Ok(t) = input.try_parse(ListStyleType::parse)
                {
                    kind = Some(t);
                    continue;
                }
                if image.is_none()
                    && let Ok(i) = input.try_parse(parse_image)
                {
                    image = Some(i);
                    continue;
                }
                break;
            }
            // `none` sets whichever of the type and image is not given otherwise.
            let kind = match (kind, image.is_some(), nones) {
                (Some(k), _, _) => k,
                (None, true, n) if n > 0 => ListStyleType::None,
                (None, false, n) if n > 0 => ListStyleType::None,
                _ => ListStyleType::Disc,
            };
            vec![
                (L::ListStyleType, Value::ListStyleType(kind)),
                (
                    L::ListStylePosition,
                    Value::ListStylePosition(position.unwrap_or(ListStylePosition::Outside)),
                ),
                (
                    L::ListStyleImage,
                    Value::Images(vec![image.unwrap_or(Image::None)]),
                ),
            ]
        }
        "font" => parse_font_shorthand(input)?,
        "flex" => {
            let (grow, shrink, basis) =
                if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                    (0.0, 0.0, FlexBasis::Auto)
                } else if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                    (1.0, 1.0, FlexBasis::Auto)
                } else {
                    // [ <grow> <shrink>? || <basis> ]; an omitted basis is 0.
                    let mut grow = None;
                    let mut shrink = None;
                    let mut basis = None;
                    for _ in 0..3 {
                        if grow.is_none()
                            && let Ok(g) = input.try_parse(|i| i.expect_number())
                        {
                            if g < 0.0 {
                                return invalid(input);
                            }
                            grow = Some(g);
                            if let Ok(sh) = input.try_parse(|i| i.expect_number()) {
                                if sh < 0.0 {
                                    return invalid(input);
                                }
                                shrink = Some(sh);
                            }
                            continue;
                        }
                        if basis.is_none()
                            && let Ok(b) = input.try_parse(parse_flex_basis)
                        {
                            basis = Some(b);
                            continue;
                        }
                        break;
                    }
                    if grow.is_none() && basis.is_none() {
                        return invalid(input);
                    }
                    (
                        grow.unwrap_or(1.0),
                        shrink.unwrap_or(1.0),
                        basis
                            .unwrap_or(FlexBasis::LengthPercentage(LengthPercentage::Percent(0.0))),
                    )
                };
            vec![
                (L::FlexGrow, Value::Number(grow)),
                (L::FlexShrink, Value::Number(shrink)),
                (L::FlexBasis, Value::FlexBasis(basis)),
            ]
        }
        "word-wrap" => vec![(
            L::OverflowWrap,
            Value::OverflowWrap(OverflowWrap::parse(input)?),
        )],
        "outline" => {
            let (mut width, mut style, mut color) = (None, None, None);
            for _ in 0..3 {
                if width.is_none()
                    && let Ok(w) = input.try_parse(parse_border_width)
                {
                    width = Some(w);
                    continue;
                }
                if style.is_none() {
                    if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                        style = Some(None);
                        continue;
                    }
                    if let Ok(s) = input.try_parse(BorderStyle::parse) {
                        style = Some(Some(s));
                        continue;
                    }
                }
                if color.is_none()
                    && let Ok(c) = input.try_parse(Color::parse)
                {
                    color = Some(c);
                    continue;
                }
                break;
            }
            if width.is_none() && style.is_none() && color.is_none() {
                return invalid(input);
            }
            vec![
                (
                    L::OutlineWidth,
                    Value::BorderWidth(width.unwrap_or(Length::px(3.0))),
                ),
                (
                    L::OutlineStyle,
                    Value::OutlineStyle(style.unwrap_or(Some(BorderStyle::None))),
                ),
                (
                    L::OutlineColor,
                    Value::Color(color.unwrap_or(Color::CurrentColor)),
                ),
            ]
        }
        "grid-row" | "grid-column" | "grid-area" => {
            use crate::grid::{GridLine, parse_grid_line};
            let mut lines = vec![parse_grid_line(input)?];
            while lines.len() < 4 && input.try_parse(|i| i.expect_delim('/')).is_ok() {
                lines.push(parse_grid_line(input)?);
            }
            let ids: &[LonghandId] = match lower.as_str() {
                "grid-row" => &[L::GridRowStart, L::GridRowEnd],
                "grid-column" => &[L::GridColumnStart, L::GridColumnEnd],
                _ => &[
                    L::GridRowStart,
                    L::GridColumnStart,
                    L::GridRowEnd,
                    L::GridColumnEnd,
                ],
            };
            if lines.len() > ids.len() {
                return invalid(input);
            }
            // Omitted values copy their named counterpart (CSS Grid §8.4), otherwise `auto`.
            let mut out: Vec<GridLine> = Vec::with_capacity(ids.len());
            for i in 0..ids.len() {
                let value = lines.get(i).cloned().unwrap_or_else(|| {
                    let source = if ids.len() == 4 {
                        if i == 3 { 1 } else { 0 }
                    } else {
                        0
                    };
                    match &out[source] {
                        GridLine::Ident(name) => GridLine::Ident(name.clone()),
                        _ => GridLine::Auto,
                    }
                });
                out.push(value);
            }
            ids.iter()
                .copied()
                .zip(out.into_iter().map(Value::GridLine))
                .collect()
        }
        "grid-template" => {
            use crate::grid::{
                Breadth, SpecifiedTrackList, TrackSize, parse_auto_tracks, parse_template_areas,
                parse_track_list,
            };
            if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                vec![
                    (L::GridTemplateRows, Value::TrackList(Box::default())),
                    (L::GridTemplateColumns, Value::TrackList(Box::default())),
                    (L::GridTemplateAreas, Value::TemplateAreas(Box::default())),
                ]
            } else if let Ok(rows) = input.try_parse(|i| {
                let rows = parse_track_list(i)?;
                i.expect_delim('/')?;
                Ok::<_, cssparser::ParseError<()>>(rows)
            }) {
                let columns = parse_track_list(input)?;
                vec![
                    (L::GridTemplateRows, Value::TrackList(Box::new(rows))),
                    (L::GridTemplateColumns, Value::TrackList(Box::new(columns))),
                    (L::GridTemplateAreas, Value::TemplateAreas(Box::default())),
                ]
            } else {
                // `"a b" 100px "c d" / 1fr 2fr`: area strings with optional row sizes.
                let mut rows = SpecifiedTrackList {
                    tracks: Vec::new(),
                    names: Vec::new(),
                    auto_repeat: None,
                };
                let mut strings = String::new();
                while let Ok(row) = input.try_parse(|i| i.expect_string().map(|s| s.to_string())) {
                    strings.push_str(&format!("\"{row}\" "));
                    rows.names.push(Vec::new());
                    let auto = TrackSize {
                        min: Breadth::Auto,
                        max: Breadth::Auto,
                        fit_content: None,
                    };
                    rows.tracks.push(
                        input
                            .try_parse(|i| parse_auto_tracks(i).map(|t| t[0]))
                            .unwrap_or(auto),
                    );
                }
                rows.names.push(Vec::new());
                let mut areas_parser = Parser::new(&strings);
                let areas =
                    parse_template_areas(&mut areas_parser).map_err(|_| crate::values::err())?;
                let columns = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                    parse_track_list(input)?
                } else {
                    SpecifiedTrackList::default()
                };
                vec![
                    (L::GridTemplateRows, Value::TrackList(Box::new(rows))),
                    (L::GridTemplateColumns, Value::TrackList(Box::new(columns))),
                    (L::GridTemplateAreas, Value::TemplateAreas(Box::new(areas))),
                ]
            }
        }
        "place-items" | "place-self" | "place-content" => {
            let align = Alignment::parse_value(input)?;
            let justify = input.try_parse(Alignment::parse_value).unwrap_or(align);
            let (a, j) = match lower.as_str() {
                "place-items" => (L::AlignItems, L::JustifyItems),
                "place-self" => (L::AlignSelf, L::JustifySelf),
                _ => (L::AlignContent, L::JustifyContent),
            };
            vec![(a, Value::Alignment(align)), (j, Value::Alignment(justify))]
        }
        "flex-flow" => {
            let (mut direction, mut wrap) = (None, None);
            for _ in 0..2 {
                if direction.is_none()
                    && let Ok(d) = input.try_parse(FlexDirection::parse)
                {
                    direction = Some(d);
                    continue;
                }
                if wrap.is_none()
                    && let Ok(w) = input.try_parse(FlexWrap::parse)
                {
                    wrap = Some(w);
                    continue;
                }
                break;
            }
            if direction.is_none() && wrap.is_none() {
                return invalid(input);
            }
            vec![
                (
                    L::FlexDirection,
                    Value::FlexDirection(direction.unwrap_or(FlexDirection::Row)),
                ),
                (
                    L::FlexWrap,
                    Value::FlexWrap(wrap.unwrap_or(FlexWrap::Nowrap)),
                ),
            ]
        }
        "gap" | "grid-gap" => {
            let gap = |i: &mut Parser<'i>| -> ParseResult<Option<LengthPercentage>> {
                if i.try_parse(|i| i.expect_ident_matching("normal")).is_ok() {
                    Ok(None)
                } else {
                    Ok(Some(LengthPercentage::parse(i, false)?))
                }
            };
            let row = gap(input)?;
            let column = input.try_parse(gap).unwrap_or(row);
            vec![
                (L::RowGap, Value::Gap(row)),
                (L::ColumnGap, Value::Gap(column)),
            ]
        }
        _ => return invalid(input),
    })
}

fn parse_font_shorthand<'i>(input: &mut Parser<'i>) -> ParseResult<Vec<(LonghandId, Value)>> {
    use LonghandId as L;
    // System font keywords map to the UA defaults.
    if let Ok(()) = input.try_parse(|i| {
        let ident = i.expect_ident()?;
        match_ignore_ascii_case! { ident,
            "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar" => Ok(()),
            _ => Err(crate::values::err()),
        }
    }) {
        return Ok(vec![
            (L::FontStyle, Value::FontStyle(FontStyle::Normal)),
            (
                L::FontVariantCaps,
                Value::FontVariantCaps(FontVariantCaps::Normal),
            ),
            (L::FontWeight, Value::FontWeight(FontWeight::Absolute(400))),
            (L::FontSize, Value::FontSize(FontSize::Absolute(2))),
            (L::LineHeight, Value::LineHeight(LineHeight::Normal)),
            (
                L::FontFamily,
                Value::FontFamily(Arc::from([FontFamily::SystemUi])),
            ),
        ]);
    }
    let (mut style, mut weight, mut caps) = (None, None, None);
    for _ in 0..4 {
        if input
            .try_parse(|i| i.expect_ident_matching("normal"))
            .is_ok()
        {
            continue;
        }
        if style.is_none()
            && let Ok(s) = input.try_parse(FontStyle::parse)
        {
            style = Some(s);
            continue;
        }
        if weight.is_none()
            && let Ok(w) = input.try_parse(parse_font_weight)
        {
            weight = Some(w);
            continue;
        }
        if caps.is_none()
            && input
                .try_parse(|i| i.expect_ident_matching("small-caps"))
                .is_ok()
        {
            caps = Some(FontVariantCaps::SmallCaps);
            continue;
        }
        // font-stretch keywords are accepted and ignored.
        if input
            .try_parse(|i| {
                let ident = i.expect_ident()?;
                match_ignore_ascii_case! { ident,
                    "ultra-condensed" | "extra-condensed" | "condensed" | "semi-condensed"
                    | "semi-expanded" | "expanded" | "extra-expanded" | "ultra-expanded" => Ok(()),
                    _ => Err(crate::values::err()),
                }
            })
            .is_ok()
        {
            continue;
        }
        break;
    }
    let size = parse_font_size(input)?;
    let line_height = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
        parse_line_height(input)?
    } else {
        LineHeight::Normal
    };
    let family = parse_font_family(input)?;
    Ok(vec![
        (
            L::FontStyle,
            Value::FontStyle(style.unwrap_or(FontStyle::Normal)),
        ),
        (
            L::FontVariantCaps,
            Value::FontVariantCaps(caps.unwrap_or(FontVariantCaps::Normal)),
        ),
        (
            L::FontWeight,
            Value::FontWeight(weight.unwrap_or(FontWeight::Absolute(400))),
        ),
        (L::FontSize, Value::FontSize(size)),
        (L::LineHeight, Value::LineHeight(line_height)),
        (L::FontFamily, Value::FontFamily(family.into())),
    ])
}

/// Parses `name: value` text, for tests and diagnostics.
pub fn parse_declaration_str(
    name: &str,
    value: &str,
) -> Result<Vec<Declaration>, DeclarationError> {
    let mut parser = Parser::new(value);
    parse_declaration(name, &mut parser)
}

/// The bounding box of a `polygon()`'s points as `inset()` sides (top,
/// right, bottom, left). Each axis's coordinates must be all percentages or
/// all lengths in one unit (zeros fit either) to be compared here.
fn polygon_bounds<'i>(i: &mut Parser<'i>) -> ParseResult<[LengthPercentage; 4]> {
    let rule = i.try_parse(|i| {
        let name = i.expect_ident()?.clone();
        if name.eq_ignore_ascii_case("nonzero") || name.eq_ignore_ascii_case("evenodd") {
            Ok(())
        } else {
            Err(crate::values::err())
        }
    });
    if rule.is_ok() {
        i.expect_comma()?;
    }
    let (mut xs, mut ys) = (Vec::new(), Vec::new());
    loop {
        xs.push(LengthPercentage::parse(i, true)?);
        ys.push(LengthPercentage::parse(i, true)?);
        if i.try_parse(|i| i.expect_comma()).is_err() {
            break;
        }
    }
    let (left, right) = polygon_span(&xs).ok_or_else(crate::values::err)?;
    let (top, bottom) = polygon_span(&ys).ok_or_else(crate::values::err)?;
    Ok([top, right, bottom, left])
}

/// The insets from the start and from the end of the box that bound
/// `values` on one axis.
fn polygon_span(values: &[LengthPercentage]) -> Option<(LengthPercentage, LengthPercentage)> {
    let mut unit = None;
    let mut percent = false;
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    for value in values {
        let v = match value {
            LengthPercentage::Percent(p) => {
                percent = true;
                *p
            }
            LengthPercentage::Length(l) if l.value == 0. => 0.,
            LengthPercentage::Length(l) => {
                if unit.is_some_and(|u| u != l.unit) {
                    return None;
                }
                unit = Some(l.unit);
                l.value
            }
            LengthPercentage::Calc(_) => return None,
        };
        low = low.min(v);
        high = high.max(v);
    }
    match (percent, unit) {
        (true, Some(_)) => None,
        (true, None) => Some((
            LengthPercentage::Percent(low),
            LengthPercentage::Percent(100. - high),
        )),
        (false, unit) => {
            let unit = unit.unwrap_or(crate::values::LengthUnit::Px);
            let length = |value| crate::values::Length { value, unit };
            Some((
                LengthPercentage::Length(length(low)),
                LengthPercentage::Calc(crate::values::SpecifiedCalc::from_percent_minus(
                    100.,
                    length(high),
                )),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values::LengthUnit;

    fn values(name: &str, value: &str) -> Vec<(LonghandId, Value)> {
        parse_declaration_str(name, value)
            .unwrap_or_else(|e| panic!("{name}: {value} -> {e:?}"))
            .into_iter()
            .map(|d| match d.value {
                DeclValue::Value(v) => (d.id, *v),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    #[test]
    fn margin_expansion() {
        let v = values("margin", "1px 2em");
        let px = |v: f32, unit| {
            Value::Size(LengthPercentageAuto::LengthPercentage(
                LengthPercentage::Length(Length { value: v, unit }),
            ))
        };
        assert_eq!(v[0], (LonghandId::MarginTop, px(1.0, LengthUnit::Px)));
        assert_eq!(v[1], (LonghandId::MarginRight, px(2.0, LengthUnit::Em)));
        assert_eq!(v[2], (LonghandId::MarginBottom, px(1.0, LengthUnit::Px)));
        assert_eq!(v[3], (LonghandId::MarginLeft, px(2.0, LengthUnit::Em)));
        assert_eq!(values("margin", "0 auto 3px").len(), 4);
        for (name, value) in [
            ("background", "none !important"),
            ("background", "#fff !important"),
            ("background-image", "none !important"),
            ("box-shadow", "0 0 1px red, 1px 1px blue !important"),
            ("font-family", "a, b !important"),
        ] {
            let decls = parse_declaration_str(name, value)
                .unwrap_or_else(|e| panic!("{name}: {value}: {e:?}"));
            assert!(decls.iter().all(|d| d.important), "{name}: {value}");
        }
        let ids = |name: &str, value: &str| -> Vec<&str> {
            values(name, value)
                .into_iter()
                .map(|(id, _)| id.name())
                .collect()
        };
        assert_eq!(ids("margin-inline-start", "1px"), ["margin-left"]);
        assert_eq!(ids("inset-block-end", "0"), ["bottom"]);
        assert_eq!(ids("max-inline-size", "10px"), ["max-width"]);
        assert_eq!(
            ids("border-inline-end-color", "red"),
            ["border-right-color"]
        );
        assert_eq!(
            ids("padding-inline", "1px 2px"),
            ["padding-left", "padding-right"]
        );
        assert_eq!(
            values("margin-block", "auto")[1].1,
            values("margin-top", "auto")[0].1
        );
        assert_eq!(ids("border-block", "1px solid").len(), 6);
        assert_eq!(
            ids("border-inline-width", "thin"),
            ["border-left-width", "border-right-width"]
        );
        assert!(parse_declaration_str("margin-inline", "1px 2px 3px").is_err());
        assert!(parse_declaration_str("padding-inline-middle", "1px").is_err());
        assert!(parse_declaration_str("margin", "1px 2px 3px 4px 5px").is_err());
        assert!(parse_declaration_str("padding", "-1px").is_err());
    }

    #[test]
    fn important_and_wide_keywords() {
        let d = parse_declaration_str("color", "red !important").unwrap();
        assert!(d[0].important);
        let d = parse_declaration_str("border", "inherit").unwrap();
        assert_eq!(d.len(), 12);
        assert!(
            d.iter()
                .all(|d| d.value == DeclValue::Wide(CssWide::Inherit))
        );
        let d = parse_declaration_str("margin", "initial ! important").unwrap();
        assert!(d[0].important);
        assert!(parse_declaration_str("color", "inherit red").is_err());
    }

    #[test]
    fn errors_are_classified() {
        assert_eq!(
            parse_declaration_str("colr", "red"),
            Err(DeclarationError::UnknownProperty)
        );
        assert_eq!(
            parse_declaration_str("color", "12px"),
            Err(DeclarationError::InvalidValue)
        );
        assert_eq!(
            parse_declaration_str("width", "attr(data-width px)"),
            Err(DeclarationError::UnsupportedValue)
        );
        assert_eq!(
            parse_declaration_str("box-decoration-break", "clone"),
            Err(DeclarationError::UnknownProperty)
        );
        assert!(matches!(
            parse_declaration_str("--x", " 1 2 !important").unwrap()[0].value,
            DeclValue::Custom { ref value, .. } if *value == CustomValue::Tokens("1 2".into())
        ));
        assert!(matches!(
            parse_declaration_str("margin", "var(--m) 0").unwrap()[3].value,
            DeclValue::Unparsed(_)
        ));
    }

    #[test]
    fn font_shorthand() {
        let v = values(
            "font",
            "italic bold 12px/30px Georgia, \"Times New Roman\", serif",
        );
        assert_eq!(v[0].1, Value::FontStyle(FontStyle::Italic));
        assert_eq!(v[1].1, Value::FontVariantCaps(FontVariantCaps::Normal));
        assert_eq!(v[2].1, Value::FontWeight(FontWeight::Absolute(700)));
        assert_eq!(
            v[5].1,
            Value::FontFamily(Arc::from([
                FontFamily::Named("Georgia".into()),
                FontFamily::Named("Times New Roman".into()),
                FontFamily::Serif
            ]))
        );
        assert!(parse_declaration_str("font", "bold").is_err());
        let v = values("font", "small-caps 700 12px serif");
        assert_eq!(v[1].1, Value::FontVariantCaps(FontVariantCaps::SmallCaps));
        let v = values("font-variant", "common-ligatures all-petite-caps");
        assert_eq!(
            v[0].1,
            Value::FontVariantCaps(FontVariantCaps::AllPetiteCaps)
        );
    }

    #[test]
    fn flex_shorthands() {
        let v = values("flex", "1");
        assert_eq!(v[0].1, Value::Number(1.0));
        assert_eq!(v[1].1, Value::Number(1.0));
        assert_eq!(
            v[2].1,
            Value::FlexBasis(FlexBasis::LengthPercentage(LengthPercentage::Percent(0.0)))
        );
        let v = values("flex", "none");
        assert_eq!(
            (v[0].1.clone(), v[1].1.clone()),
            (Value::Number(0.0), Value::Number(0.0))
        );
        let v = values("flex", "2 3 10px");
        assert_eq!(v[1].1, Value::Number(3.0));
        let v = values("flex", "auto");
        assert_eq!(v[2].1, Value::FlexBasis(FlexBasis::Auto));
        let v = values("flex", "200px");
        assert_eq!(v[0].1, Value::Number(1.0));
        assert!(parse_declaration_str("flex", "-1").is_err());
        let v = values("flex-flow", "column wrap");
        assert_eq!(v[0].1, Value::FlexDirection(FlexDirection::Column));
        assert_eq!(v[1].1, Value::FlexWrap(FlexWrap::Wrap));
        let v = values("gap", "10px 5%");
        assert_eq!(v[1].1, Value::Gap(Some(LengthPercentage::Percent(5.0))));
        let v = values("justify-content", "safe center");
        assert_eq!(v[0].1, Value::Alignment(Alignment::Center));
    }

    #[test]
    fn radius_shadow_gradient() {
        let v = values("border-radius", "10px 5% / 20px");
        assert_eq!(v.len(), 4);
        let px = |n: f32| LengthPercentage::Length(Length::px(n));
        assert_eq!(v[0].1, Value::Radius(px(10.0), px(20.0)));
        assert_eq!(
            v[1].1,
            Value::Radius(LengthPercentage::Percent(5.0), px(20.0))
        );
        let v = values(
            "box-shadow",
            "0 1px 6px rgba(32,33,36,.28), inset 2px 2px red",
        );
        let Value::Shadows(list) = &v[0].1 else {
            panic!()
        };
        assert_eq!(list.len(), 2);
        assert!(!list[0].inset && list[1].inset);
        assert_eq!(list[0].blur, Length::px(6.0));
        assert!(parse_declaration_str("box-shadow", "1px").is_err());
        let v = values(
            "background",
            "linear-gradient(to right, red, blue 80%) no-repeat #eee",
        );
        assert_eq!(
            v[0].1,
            Value::Color(Color::Rgba(crate::values::Rgba::new(0xee, 0xee, 0xee, 255)))
        );
        let Value::Images(images) = &v[1].1 else {
            panic!()
        };
        let Image::LinearGradient(g) = &images[0] else {
            panic!()
        };
        assert_eq!(g.direction, GradientDirection::Corner(1, 0));
        assert_eq!(g.stops.len(), 2);
        let v = values(
            "background-image",
            "linear-gradient(45deg, #fff 0, #000), url(a.png)",
        );
        let Value::Images(images) = &v[0].1 else {
            panic!()
        };
        assert_eq!(images[1], Image::Url("a.png".into()));
    }

    #[test]
    fn image_sets_pick_the_1x_option() {
        let image = |css: &str| match &values("background-image", css)[0].1 {
            Value::Images(images) => images[0].clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            image(r#"image-set(url("gauge@2x.png") 2x, url("gauge.png") 1x)"#),
            Image::Url("gauge.png".into())
        );
        assert_eq!(
            image(r#"-webkit-image-set("a.png" 1.5x, "b.png" 3x)"#),
            Image::Url("a.png".into())
        );
        // Only higher resolutions: the closest; unknown types are skipped.
        assert_eq!(
            image(r#"image-set("a.jxl" type("image/jxl") 1x, "b.png" 0.5x)"#),
            Image::Url("b.png".into())
        );
    }

    #[test]
    fn background_layers() {
        let pos = |v: &str| match &values("background-position", v)[0].1 {
            Value::BackgroundPosition(x, y) => (*x, *y),
            other => panic!("{other:?}"),
        };
        let pct = LengthPercentage::Percent;
        assert_eq!(pos("center"), (pct(50.0), pct(50.0)));
        assert_eq!(pos("top"), (pct(50.0), pct(0.0)));
        assert_eq!(pos("bottom left"), (pct(0.0), pct(100.0)));
        assert_eq!(
            pos("10px 20%"),
            (LengthPercentage::Length(Length::px(10.0)), pct(20.0))
        );
        assert!(matches!(pos("right 10px top").0, LengthPercentage::Calc(_)));
        let v = values(
            "background",
            "#fff url(icon.png) no-repeat right 8px center / 16px auto",
        );
        assert!(
            v.iter()
                .any(|(_, v)| *v == Value::BackgroundRepeat(false, false))
        );
        assert!(v.iter().any(|(_, v)| matches!(
            v,
            Value::BackgroundSize(BackgroundSize::Explicit(Some(_), None))
        )));
        let v = values("background-size", "cover");
        assert_eq!(v[0].1, Value::BackgroundSize(BackgroundSize::Cover));
        let v = values("background-repeat", "repeat-x");
        assert_eq!(v[0].1, Value::BackgroundRepeat(true, false));
    }

    #[test]
    fn grid_shorthands() {
        use crate::grid::GridLine;
        let v = values("grid-column", "span 2");
        assert_eq!(v[0].1, Value::GridLine(GridLine::Span(2, None)));
        assert_eq!(v[1].1, Value::GridLine(GridLine::Auto));
        let v = values("grid-area", "head");
        assert!(
            v.iter()
                .all(|(_, l)| *l == Value::GridLine(GridLine::Ident("head".into())))
        );
        let v = values("grid-row", "1 / -1");
        assert_eq!(v[1].1, Value::GridLine(GridLine::Line(-1, None)));
        let v = values("place-items", "center");
        assert_eq!(v[1].1, Value::Alignment(Alignment::Center));
        let v = values("grid-template", "\"a b\" 40px \"c d\" / 1fr 2fr");
        assert!(matches!(&v[2].1, Value::TemplateAreas(a) if a.areas.len() == 4));
        let v = values("grid-template", "100px auto / repeat(3, 1fr)");
        assert!(matches!(&v[1].1, Value::TrackList(t) if t.tracks.len() == 3));
    }

    #[test]
    fn border_and_background() {
        let v = values("border-left", "red 2px dashed");
        assert_eq!(v.len(), 3);
        assert_eq!(v[1].1, Value::BorderStyle(BorderStyle::Dashed));
        let v = values("background", "url(x.png) no-repeat #fff center / cover");
        assert_eq!(
            v[0].1,
            Value::Color(Color::Rgba(crate::values::Rgba::WHITE))
        );
        let v = values("text-decoration", "underline dotted red");
        assert_eq!(
            v[0].1,
            Value::TextDecorationLine(TextDecorationLine::UNDERLINE)
        );
    }
}
