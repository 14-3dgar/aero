//! CSSOM values from final native styles and untransformed used box metrics.
use super::cssom;
use crate::render::BoxMetrics;
use aero_style::{grid::*, transform::*, values::*, *};

fn fmt_num(value: f32) -> String {
    if value == 0. {
        "0".into()
    } else {
        value.to_string()
    }
}

fn quoted(value: &str) -> String {
    let mut output = String::new();
    cssparser::serialize_string(value, &mut output).unwrap();
    output
}
fn ident(value: &str) -> String {
    let mut output = String::new();
    cssparser::serialize_identifier(value, &mut output).unwrap();
    output
}
fn px(value: f32) -> String {
    format!("{}px", fmt_num(value))
}
fn linear(value: Linear) -> String {
    if value.percent == 0. {
        return px(value.px);
    }
    if value.px == 0. {
        return format!("{}%", fmt_num(value.percent));
    }
    format!(
        "calc({}% {} {})",
        fmt_num(value.percent),
        if value.px < 0. { "-" } else { "+" },
        px(value.px.abs())
    )
}
fn lp(value: ComputedLengthPercentage) -> String {
    match value {
        ComputedLengthPercentage::Px(v) => px(v),
        ComputedLengthPercentage::Percent(v) => format!("{}%", fmt_num(v)),
        ComputedLengthPercentage::Calc(v) => match (v.min, v.max) {
            (None, None) => linear(v.value),
            (Some(min), None) => format!("max({}, {})", linear(min), linear(v.value)),
            (None, Some(max)) => format!("min({}, {})", linear(v.value), linear(max)),
            (Some(min), Some(max)) => format!(
                "clamp({}, {}, {})",
                linear(min),
                linear(v.value),
                linear(max)
            ),
        },
    }
}
fn size(v: ComputedSize, maximum: bool) -> String {
    match v {
        ComputedSize::Auto => if maximum { "none" } else { "auto" }.into(),
        ComputedSize::Intrinsic(v) => match v {
            IntrinsicSize::MinContent => "min-content",
            IntrinsicSize::MaxContent => "max-content",
            IntrinsicSize::FitContent => "fit-content",
        }
        .into(),
        ComputedSize::LengthPercentage(v) => lp(v),
    }
}
fn image(v: &ComputedImage) -> String {
    match v {
        ComputedImage::Url(v) => format!("url({})", quoted(v)),
        ComputedImage::LinearGradient {
            direction,
            stops,
            repeating,
        } => {
            let direction = match direction {
                GradientDirection::Angle(v) => format!("{}deg", fmt_num(*v)),
                GradientDirection::Corner(x, y) => [
                    "to",
                    if *x < 0 {
                        "left"
                    } else if *x > 0 {
                        "right"
                    } else {
                        ""
                    },
                    if *y < 0 {
                        "top"
                    } else if *y > 0 {
                        "bottom"
                    } else {
                        ""
                    },
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
            };
            let stops = stops
                .iter()
                .map(|(color, at)| {
                    format!(
                        "{color}{}",
                        at.map_or(String::new(), |at| format!(" {}", lp(at)))
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{}linear-gradient({direction}, {stops})",
                if *repeating { "repeating-" } else { "" }
            )
        }
    }
}
fn images(v: &[ComputedImage]) -> String {
    if v.is_empty() {
        "none".into()
    } else {
        v.iter().map(image).collect::<Vec<_>>().join(", ")
    }
}
fn shadows(v: &[ComputedShadow], text: bool) -> String {
    if v.is_empty() {
        return "none".into();
    }
    v.iter()
        .map(|s| {
            format!(
                "{} {} {} {}{}{}",
                s.color,
                px(s.x),
                px(s.y),
                px(s.blur),
                if text {
                    String::new()
                } else {
                    format!(" {}", px(s.spread))
                },
                if s.inset { " inset" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}
fn background_size(v: ComputedBackgroundSize) -> String {
    match v {
        ComputedBackgroundSize::Cover => "cover".into(),
        ComputedBackgroundSize::Contain => "contain".into(),
        ComputedBackgroundSize::Explicit(x, y) => format!(
            "{} {}",
            x.map_or("auto".into(), lp),
            y.map_or("auto".into(), lp)
        ),
    }
}
fn repeat((x, y): (bool, bool)) -> String {
    let name = |v| if v { "repeat" } else { "no-repeat" };
    if x == y {
        name(x).into()
    } else {
        format!("{} {}", name(x), name(y))
    }
}
fn breadth(v: Breadth<ComputedLengthPercentage>) -> String {
    match v {
        Breadth::Length(v) => lp(v),
        Breadth::Fr(v) => format!("{}fr", fmt_num(v)),
        Breadth::Auto => "auto".into(),
        Breadth::MinContent => "min-content".into(),
        Breadth::MaxContent => "max-content".into(),
    }
}
fn track(v: &TrackSize<ComputedLengthPercentage>) -> String {
    if let Some(limit) = v.fit_content {
        return format!("fit-content({})", lp(limit));
    }
    if v.min == v.max || matches!((v.min, v.max), (Breadth::Auto, Breadth::Fr(_))) {
        return breadth(v.max);
    }
    format!("minmax({}, {})", breadth(v.min), breadth(v.max))
}
fn tracks(v: &ComputedTrackList) -> String {
    let mut output = Vec::new();
    for i in 0..=v.tracks.len() {
        if let Some(names) = v.names.get(i)
            && !names.is_empty()
        {
            output.push(format!(
                "[{}]",
                names.iter().map(|s| ident(s)).collect::<Vec<_>>().join(" ")
            ));
        }
        if let Some((kind, at, tracks)) = &v.auto_repeat
            && *at == i
        {
            output.push(format!(
                "repeat({}, {})",
                if *kind == AutoRepeat::Fill {
                    "auto-fill"
                } else {
                    "auto-fit"
                },
                tracks.iter().map(track).collect::<Vec<_>>().join(" ")
            ));
        }
        if let Some(v) = v.tracks.get(i) {
            output.push(track(v));
        }
    }
    if output.is_empty() {
        "none".into()
    } else {
        output.join(" ")
    }
}
fn filters(v: &[FilterFn<f32>], color: Rgba) -> String {
    if v.is_empty() {
        return "none".into();
    }
    v.iter()
        .map(|v| match v {
            FilterFn::Blur(v) => format!("blur({})", px(*v)),
            FilterFn::Brightness(v) => format!("brightness({})", fmt_num(*v)),
            FilterFn::Contrast(v) => format!("contrast({})", fmt_num(*v)),
            FilterFn::Grayscale(v) => format!("grayscale({})", fmt_num(*v)),
            FilterFn::HueRotate(v) => format!("hue-rotate({}deg)", fmt_num(*v)),
            FilterFn::Invert(v) => format!("invert({})", fmt_num(*v)),
            FilterFn::Opacity(v) => format!("opacity({})", fmt_num(*v)),
            FilterFn::Saturate(v) => format!("saturate({})", fmt_num(*v)),
            FilterFn::Sepia(v) => format!("sepia({})", fmt_num(*v)),
            FilterFn::DropShadow(x, y, b, c) => format!(
                "drop-shadow({} {} {} {})",
                c.map_or(color, |c| c.resolve(color)),
                px(*x),
                px(*y),
                px(*b)
            ),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The longhands whose resolved value `value` takes from box metrics (used
/// sizes, margins and paddings; transforms resolved against the border box).
/// Every other longhand resolves from the computed style alone.
pub(super) fn uses_metrics(id: LonghandId) -> bool {
    use LonghandId as L;
    matches!(
        id,
        L::Width
            | L::Height
            | L::MarginTop
            | L::MarginRight
            | L::MarginBottom
            | L::MarginLeft
            | L::PaddingTop
            | L::PaddingRight
            | L::PaddingBottom
            | L::PaddingLeft
            | L::TransformOrigin
            | L::Transform
    )
}

/// Resolved sizes consume native used metrics, never transformed client rects.
pub(super) fn value(s: &ComputedStyle, metrics: Option<&BoxMetrics>, id: LonghandId) -> String {
    use LonghandId as L;
    if let Some(m) = metrics {
        let side = match id {
            L::MarginTop | L::PaddingTop => Some(0),
            L::MarginRight | L::PaddingRight => Some(1),
            L::MarginBottom | L::PaddingBottom => Some(2),
            L::MarginLeft | L::PaddingLeft => Some(3),
            _ => None,
        };
        if let Some(side) = side {
            return px(if id.name().starts_with("margin") {
                m.margin[side]
            } else {
                m.padding[side]
            });
        }
        if !m.inline && matches!(id, L::Width | L::Height) {
            return px(match (id, s.box_sizing) {
                (L::Width, BoxSizing::BorderBox) => m.border_box.width,
                (L::Height, BoxSizing::BorderBox) => m.border_box.height,
                (L::Width, _) => m.content_size.0,
                _ => m.content_size.1,
            });
        }
    }
    match id {
        L::Width => size(s.width, false),
        L::Height => size(s.height, false),
        L::MinWidth => size(s.min_width, false),
        L::MinHeight => size(s.min_height, false),
        L::MaxWidth => size(s.max_width, true),
        L::MaxHeight => size(s.max_height, true),
        L::Top | L::Right | L::Bottom | L::Left => size(
            s.inset[match id {
                L::Top => 0,
                L::Right => 1,
                L::Bottom => 2,
                _ => 3,
            }],
            false,
        ),
        L::MarginTop | L::MarginRight | L::MarginBottom | L::MarginLeft => size(
            s.margin[match id {
                L::MarginTop => 0,
                L::MarginRight => 1,
                L::MarginBottom => 2,
                _ => 3,
            }],
            false,
        ),
        L::PaddingTop | L::PaddingRight | L::PaddingBottom | L::PaddingLeft => {
            lp(s.padding[match id {
                L::PaddingTop => 0,
                L::PaddingRight => 1,
                L::PaddingBottom => 2,
                _ => 3,
            }])
        }
        L::LineHeight => match s.line_height {
            ComputedLineHeight::Normal => "normal".into(),
            ComputedLineHeight::Px(v) => px(v),
            ComputedLineHeight::Number(v) => px(v * s.font_size),
        },
        L::TextIndent => lp(s.text_indent),
        L::FontFamily => cssom::specified(&Value::FontFamily(s.font_family.clone()), id),
        L::TextDecorationColor => s.text_decoration_color.unwrap_or(s.color).to_string(),
        L::TextFillColor => s.text_fill_color.unwrap_or(s.color).to_string(),
        L::LetterSpacing | L::WordSpacing => {
            let v = if id == L::LetterSpacing {
                s.letter_spacing
            } else {
                s.word_spacing
            };
            if v == 0. { "normal".into() } else { px(v) }
        }
        L::Content => cssom::specified(&Value::Content((*s.content).clone()), id),
        L::TextShadow => shadows(&s.text_shadow, true),
        L::BoxShadow => shadows(&s.box_shadow, false),
        L::ListStyleImage => s.list_style_image.as_ref().map_or("none".into(), image),
        L::BackgroundImage => images(&s.background_image),
        L::MaskImage => images(&s.mask_image),
        L::BackgroundRepeat => repeat(s.background_repeat),
        L::MaskRepeat => repeat(s.mask_repeat),
        L::BackgroundSize => background_size(s.background_size),
        L::MaskSize => background_size(s.mask_size),
        L::BackgroundPosition => format!(
            "{} {}",
            lp(s.background_position.0),
            lp(s.background_position.1)
        ),
        L::MaskPosition => format!("{} {}", lp(s.mask_position.0), lp(s.mask_position.1)),
        L::ObjectPosition => format!("{} {}", lp(s.object_position.0), lp(s.object_position.1)),
        L::TransformOrigin => metrics.map_or_else(
            || format!("{} {}", lp(s.transform_origin.0), lp(s.transform_origin.1)),
            |m| {
                format!(
                    "{} {}",
                    px(s.transform_origin.0.resolve(m.border_box.width)),
                    px(s.transform_origin.1.resolve(m.border_box.height))
                )
            },
        ),
        L::BorderTopLeftRadius
        | L::BorderTopRightRadius
        | L::BorderBottomRightRadius
        | L::BorderBottomLeftRadius => {
            let (x, y) = s.border_radius[match id {
                L::BorderTopLeftRadius => 0,
                L::BorderTopRightRadius => 1,
                L::BorderBottomRightRadius => 2,
                _ => 3,
            }];
            if x == y {
                lp(x)
            } else {
                format!("{} {}", lp(x), lp(y))
            }
        }
        L::Transform => {
            if s.transform.is_empty() {
                return "none".into();
            }
            let (w, h) = metrics.map_or((0., 0.), |m| (m.border_box.width, m.border_box.height));
            format!(
                "matrix({})",
                to_matrix(&s.transform, w, h)
                    .iter()
                    .map(|v| fmt_num(*v))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        L::TranslateProperty => match s.translate.first() {
            Some(TransformFn::Translate(x, y)) => format!("{} {}", lp(*x), lp(*y)),
            _ => "none".into(),
        },
        L::RotateProperty => match s.rotate.first() {
            Some(TransformFn::Rotate(v)) => format!("{}deg", fmt_num(v.to_degrees())),
            _ => "none".into(),
        },
        L::ScaleProperty => match s.scale.first() {
            Some(TransformFn::Scale(x, y)) => {
                if x == y {
                    fmt_num(*x)
                } else {
                    format!("{} {}", fmt_num(*x), fmt_num(*y))
                }
            }
            _ => "none".into(),
        },
        L::AspectRatio => {
            cssom::specified(&Value::AspectRatio(s.aspect_ratio.0, s.aspect_ratio.1), id)
        }
        L::GridTemplateColumns => tracks(&s.grid_template_columns),
        L::GridTemplateRows => tracks(&s.grid_template_rows),
        L::GridAutoColumns => s
            .grid_auto_columns
            .iter()
            .map(track)
            .collect::<Vec<_>>()
            .join(" "),
        L::GridAutoRows => s
            .grid_auto_rows
            .iter()
            .map(track)
            .collect::<Vec<_>>()
            .join(" "),
        L::GridTemplateAreas => cssom::specified(
            &Value::TemplateAreas(Box::new((*s.grid_template_areas).clone())),
            id,
        ),
        L::GridAutoFlow => cssom::specified(&Value::AutoFlow(s.grid_auto_flow), id),
        L::GridRowStart | L::GridRowEnd | L::GridColumnStart | L::GridColumnEnd => {
            cssom::specified(
                &Value::GridLine(match id {
                    L::GridRowStart => s.grid_row_start.clone(),
                    L::GridRowEnd => s.grid_row_end.clone(),
                    L::GridColumnStart => s.grid_column_start.clone(),
                    _ => s.grid_column_end.clone(),
                }),
                id,
            )
        }
        L::Filter => filters(&s.filter, s.color),
        L::Clip => s.clip.map_or("auto".into(), |v| {
            format!(
                "rect({})",
                v.iter()
                    .map(|v| v.map_or("auto".into(), px))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }),
        L::ClipPath => s.clip_path.map_or("none".into(), |v| {
            format!(
                "inset({})",
                v.into_iter().map(lp).collect::<Vec<_>>().join(" ")
            )
        }),
        L::StrokeWidth => lp(s.stroke_width),
        L::Fill | L::Stroke => {
            let paint = if id == L::Fill { &s.fill } else { &s.stroke };
            match paint {
                Paint::Color(Color::CurrentColor) => s.color.to_string(),
                _ => cssom::specified(&Value::Paint(paint.clone()), id),
            }
        }
        // Other fields already serialize as CSS keywords, numbers and colors.
        // Used positioned insets/grid tracks and URL absolutization are open.
        _ => s.serialize(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_public_computed_values_are_css_syntax_not_debug_strings() {
        let style = ComputedStyle::initial();
        for id in LonghandId::ALL
            .iter()
            .copied()
            .filter(|id| *id != LonghandId::Custom)
        {
            let css = value(&style, None, id);
            assert!(
                parse_declaration_str(id.name(), &css).is_ok(),
                "{}: {css}",
                id.name()
            );
        }
    }

    #[test]
    fn typed_complex_computed_values_remain_css_after_relative_unit_resolution() {
        let document = crate::parser::parse(
            br#"<!doctype html><style>#box{
            font-family:'quote\"font',serif;font-size:20px;line-height:1.2;
            content:'hello';text-shadow:1em 2px 3px currentcolor;
            box-shadow:inset 1px 2px 3px 4px rgba(10,20,30,.5);
            background-image:linear-gradient(to right,red 10%,blue calc(50% - 5px));
            background-size:contain;mask-image:url('mask.png');list-style-image:url('list.png');
            grid-template-columns:[a] 2em minmax(10px,1fr) [b];grid-template-areas:'a b';
            grid-auto-columns:minmax(2em,1fr);grid-auto-flow:column dense;grid-row:span 2 / 4;
            filter:blur(1em) contrast(150%) drop-shadow(1px 2px 3px currentcolor);
            clip:rect(auto,1em,2em,0px);clip-path:inset(1em 10%);
            transform:translate(50%,5px) scale(2);translate:10% 2em;rotate:30deg;scale:2 3;
            aspect-ratio:auto 3 / 2;min-width:calc(50% - 5px);
        }</style><div id=box></div>"#,
        )
        .unwrap();
        let styled = crate::style::style_document(
            &document,
            Device {
                viewport_width: 640.,
                viewport_height: 320.,
                ..Default::default()
            },
        )
        .unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let style = &styled.tree.styles[&crate::style::DomElement::new(&document, node).unwrap()];
        for id in LonghandId::ALL
            .iter()
            .copied()
            .filter(|id| *id != LonghandId::Custom)
        {
            let css = value(style, None, id);
            assert!(
                parse_declaration_str(id.name(), &css).is_ok(),
                "{}: {css}",
                id.name()
            );
        }
        assert_eq!(value(style, None, LonghandId::LineHeight), "24px");
        assert_eq!(value(style, None, LonghandId::MinWidth), "calc(50% - 5px)");
        assert_eq!(value(style, None, LonghandId::Content), "\"hello\"");
        assert_eq!(
            value(style, None, LonghandId::Filter),
            "blur(20px) contrast(1.5) drop-shadow(rgb(0, 0, 0) 1px 2px 3px)"
        );
    }

    #[test]
    fn mixed_percentage_calculations_remain_valid_css_without_infinite_debug_bounds() {
        let calc = ComputedLengthPercentage::Calc(
            ComputedCalc {
                min: None,
                value: Linear {
                    px: -5.,
                    percent: 50.,
                },
                max: None,
            }
            .into(),
        );
        assert_eq!(lp(calc), "calc(50% - 5px)");
        assert!(parse_declaration_str("width", &lp(calc)).is_ok());
        let bounded = ComputedLengthPercentage::Calc(
            ComputedCalc {
                min: Some(Linear {
                    px: 20.,
                    percent: 0.,
                }),
                value: Linear {
                    px: 5.,
                    percent: 50.,
                },
                max: None,
            }
            .into(),
        );
        assert_eq!(lp(bounded), "max(20px, calc(50% + 5px))");
        assert!(parse_declaration_str("width", &lp(bounded)).is_ok());
    }

    /// `uses_metrics` is the fast path's contract (observation.rs
    /// `layout_independent`): every other longhand must resolve identically
    /// with and without box metrics.
    #[test]
    fn longhands_outside_uses_metrics_ignore_box_metrics() {
        let document = crate::parser::parse(
            br#"<!doctype html><style>#box{
            position:absolute;top:10%;left:calc(20% + 3px);right:1em;bottom:auto;
            width:50%;height:30%;min-width:10%;max-height:calc(80% - 2px);
            margin:5% 1em;padding:2% 3px;border:3px solid red;border-radius:10% 20px;
            inset-inline-start:4%;transform:translate(50%,5px) rotate(10deg);
            transform-origin:30% 70%;translate:10% 2em;rotate:30deg;scale:2 3;
            background-position:25% 75%;object-position:40% 60%;
            clip-path:inset(1em 10%);flex-basis:30%;text-indent:5%;
            line-height:1.5;font-size:20px;vertical-align:10%;
        }</style><div id=box></div><span id=inline style="padding:1%;width:40%"></span>"#,
        )
        .unwrap();
        let styled = crate::style::style_document(
            &document,
            Device {
                viewport_width: 640.,
                viewport_height: 320.,
                ..Default::default()
            },
        )
        .unwrap();
        for (name, inline) in [("box", false), ("inline", true)] {
            let node = document.get_element_by_id(name).unwrap();
            let style =
                &styled.tree.styles[&crate::style::DomElement::new(&document, node).unwrap()];
            let metrics = BoxMetrics {
                node,
                pseudo: None,
                border_box: crate::render::Rect {
                    x: 13.,
                    y: 17.,
                    width: 123.,
                    height: 77.,
                },
                content_size: (101., 59.),
                padding: [2., 4., 6., 8.],
                border: [3., 3., 3., 3.],
                margin: [9., 11., 13., 15.],
                inline,
            };
            for id in LonghandId::ALL
                .iter()
                .copied()
                .filter(|id| *id != LonghandId::Custom && !uses_metrics(*id))
            {
                assert_eq!(
                    value(style, None, id),
                    value(style, Some(&metrics), id),
                    "{name}: {}",
                    id.name()
                );
            }
        }
    }
}
