//! Native specified declaration blocks; rendering consumes the same typed values.
use aero_style::{grid::*, transform::TransformFn, values::*, *};
use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser, RuleBodyParser,
};

const MAX_DECLARATIONS: usize = 4096;
const SHORTHANDS: &[&str] = &[
    "margin",
    "padding",
    "inset",
    "border-width",
    "border-style",
    "border-color",
    "border",
    "border-top",
    "border-right",
    "border-bottom",
    "border-left",
    "mask",
    "background",
    "border-radius",
    "font",
    "font-variant",
    "overflow",
    "text-wrap",
    "container",
    "animation",
    "text-decoration",
    "list-style",
    "flex",
    "word-wrap",
    "outline",
    "grid-row",
    "grid-column",
    "grid-area",
    "grid-template",
    "place-items",
    "place-self",
    "place-content",
    "flex-flow",
    "gap",
    "grid-gap",
];

/// SHORTHANDS (in order) grouped by their first longhand, computed once.
fn shorthands_starting_with(longhand: &str) -> &'static [&'static str] {
    static FIRST: std::sync::OnceLock<std::collections::HashMap<String, Vec<&'static str>>> =
        std::sync::OnceLock::new();
    FIRST
        .get_or_init(|| {
            let mut first = std::collections::HashMap::<_, Vec<_>>::new();
            for shorthand in SHORTHANDS {
                if let Some(name) = longhands(shorthand).and_then(|names| names.into_iter().next())
                {
                    first.entry(name).or_default().push(*shorthand);
                }
            }
            first
        })
        .get(longhand)
        .map_or(&[], Vec::as_slice)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DeclarationBlock {
    pub names: Vec<String>,
    pub declarations: Vec<Declaration>,
}
fn normalize(name: &str) -> String {
    if name.starts_with("--") {
        name.to_owned()
    } else {
        name.to_ascii_lowercase()
    }
}
// Groups include every side/axis, because writing mode and direction can change
// which physical longhand a logical declaration affects after it was set.
fn logical_group(id: LonghandId) -> Option<&'static str> {
    use LonghandId::*;
    Some(match id {
        MarginTop | MarginRight | MarginBottom | MarginLeft => "margin",
        PaddingTop | PaddingRight | PaddingBottom | PaddingLeft => "padding",
        Top | Right | Bottom | Left => "inset",
        BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth => "border-width",
        BorderTopStyle | BorderRightStyle | BorderBottomStyle | BorderLeftStyle => "border-style",
        BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor => "border-color",
        Width | Height => "size",
        MinWidth | MinHeight => "min-size",
        MaxWidth | MaxHeight => "max-size",
        BorderTopLeftRadius
        | BorderTopRightRadius
        | BorderBottomLeftRadius
        | BorderBottomRightRadius => "border-radius",
        _ => return None,
    })
}

fn flow_relative(name: &str) -> bool {
    name.contains("-inline")
        || name.contains("-block")
        || name.starts_with("inline-")
        || name.starts_with("block-")
        || name.starts_with("border-start-")
        || name.starts_with("border-end-")
}
fn longhands(name: &str) -> Option<Vec<String>> {
    if name.starts_with("--") {
        let mut parser = Parser::new(name);
        if name.len() > 2
            && parser.expect_ident().is_ok_and(|ident| &**ident == name)
            && parser.is_exhausted()
        {
            return Some(vec![name.to_owned()]);
        }
        return None;
    }
    let name = name
        .strip_prefix("-webkit-")
        .or_else(|| name.strip_prefix("-moz-"))
        .unwrap_or(name);
    let ids = shorthand_longhands(name)?;
    if ids.len() == 1 && LonghandId::from_name(name).is_none() && flow_relative(name) {
        return Some(vec![name.to_owned()]); // Logical longhand: preserve its mapping.
    }
    let axis = if name.contains("-inline") {
        Some(("left", "right", "inline"))
    } else if name.contains("-block") {
        Some(("top", "bottom", "block"))
    } else {
        None
    };
    Some(
        ids.into_iter()
            .map(|id| {
                let physical = id.name();
                if let Some((start, end, axis)) = axis {
                    if physical == start {
                        return format!("inset-{axis}-start");
                    }
                    if physical == end {
                        return format!("inset-{axis}-end");
                    }
                    physical
                        .replace(&format!("-{start}"), &format!("-{axis}-start"))
                        .replace(&format!("-{end}"), &format!("-{axis}-end"))
                } else {
                    physical.to_owned()
                }
            })
            .collect(),
    )
}
pub fn properties() -> Vec<String> {
    let mut names: Vec<_> = LonghandId::ALL
        .iter()
        .filter(|id| **id != LonghandId::Custom)
        .map(|id| id.name().to_owned())
        .collect();
    names.extend(SHORTHANDS.iter().map(|s| (*s).to_owned()));
    names.extend(
        [
            "border-start-start-radius",
            "border-start-end-radius",
            "border-end-start-radius",
            "border-end-end-radius",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    for axis in ["inline", "block"] {
        for prefix in ["", "min-", "max-"] {
            names.push(format!("{prefix}{axis}-size"));
        }
        for prefix in ["margin", "padding", "inset", "border"] {
            for suffix in ["", "-width", "-style", "-color"] {
                for side in ["", "-start", "-end"] {
                    let name = format!("{prefix}-{axis}{side}{suffix}");
                    if shorthand_longhands(&name).is_some() {
                        names.push(name);
                    }
                }
            }
        }
    }
    let vendors: Vec<_> = names
        .iter()
        .filter(|n| shorthand_longhands(&format!("-webkit-{n}")).is_none())
        .map(|n| format!("-webkit-{n}"))
        .collect();
    names.extend(vendors);
    names.sort();
    names.dedup();
    names
}
impl DeclarationBlock {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut parser = Parser::new(text);
        let mut block = BlockParser(Self::default());
        for result in RuleBodyParser::new(&mut parser, &mut block) {
            if let Ok(false) = result {
                anyhow::bail!("CSS declaration count limit exceeded");
            }
        }
        Ok(block.0)
    }
    fn assign(
        &mut self,
        names: Vec<String>,
        declarations: Vec<Declaration>,
        cascade: bool,
    ) -> bool {
        for (name, declaration) in names.into_iter().zip(declarations) {
            if let Some(index) = self.names.iter().position(|n| *n == name) {
                if cascade && self.declarations[index].important && !declaration.important {
                    continue;
                }
                // Crossing physical/logical mapping groups moves the updated entry
                // after the conflicting entries, preserving direction-dependent order.
                let move_after = self.declarations[index + 1..]
                    .iter()
                    .zip(&self.names[index + 1..])
                    .any(|(d, n)| {
                        logical_group(declaration.id).is_some()
                            && logical_group(d.id) == logical_group(declaration.id)
                            && flow_relative(n) != flow_relative(&name)
                    });
                if move_after {
                    self.names.remove(index);
                    self.declarations.remove(index);
                } else {
                    self.declarations[index] = declaration;
                    continue;
                }
            }
            if self.names.len() >= MAX_DECLARATIONS {
                return false;
            }
            self.names.push(name);
            self.declarations.push(declaration);
        }
        true
    }
    fn indices(&self, property: &str) -> Option<Vec<usize>> {
        longhands(&normalize(property))?
            .iter()
            .map(|name| self.names.iter().position(|n| n == name))
            .collect()
    }
    pub fn priority(&self, property: &str) -> &'static str {
        if self
            .indices(property)
            .is_some_and(|indices| indices.iter().all(|i| self.declarations[*i].important))
        {
            "important"
        } else {
            ""
        }
    }
    pub fn value(&self, property: &str) -> String {
        let property = normalize(property);
        let Some(indices) = self.indices(&property) else {
            return String::new();
        };
        let declarations: Vec<_> = indices.iter().map(|i| &self.declarations[*i]).collect();
        if indices.len() == 1 {
            return declaration_value(declarations[0], &self.names[indices[0]]);
        }
        if declarations
            .iter()
            .any(|d| d.important != declarations[0].important)
        {
            return String::new();
        }
        if let DeclValue::Unparsed(value) = &declarations[0].value {
            if value.property == property
                && declarations
                    .iter()
                    .all(|d| d.value == declarations[0].value)
            {
                return value.css.clone();
            }
            return String::new();
        }
        let values: Vec<_> = indices
            .iter()
            .map(|i| declaration_value(&self.declarations[*i], &self.names[*i]))
            .collect();
        if values.iter().any(String::is_empty) {
            return String::new();
        }
        if values.iter().all(|v| v == &values[0]) && CssWide::from_ident(&values[0]).is_some() {
            return values[0].clone();
        }
        let candidates = match property.as_str() {
            "margin" | "padding" | "inset" | "border-width" | "border-style" | "border-color" => {
                vec![compress(&values)]
            }
            "border"
                if values[0..4].iter().all(|v| v == &values[0])
                    && values[4..8].iter().all(|v| v == &values[4])
                    && values[8..12].iter().all(|v| v == &values[8]) =>
            {
                vec![format!("{} {} {}", values[0], values[4], values[8])]
            }
            "font" => vec![format!(
                "{} {} {} {} / {} {}",
                self.value("font-style"),
                self.value("font-variant-caps"),
                self.value("font-weight"),
                self.value("font-size"),
                self.value("line-height"),
                self.value("font-family")
            )],
            "border-radius" => {
                let radii: Vec<_> = declarations
                    .iter()
                    .filter_map(|d| match &d.value {
                        DeclValue::Value(v) => match &**v {
                            Value::Radius(x, y) => Some((x.to_string(), y.to_string())),
                            _ => None,
                        },
                        _ => None,
                    })
                    .collect();
                if radii.len() == 4 {
                    vec![format!(
                        "{} / {}",
                        compress(&radii.iter().map(|r| r.0.clone()).collect::<Vec<_>>()),
                        compress(&radii.iter().map(|r| r.1.clone()).collect::<Vec<_>>())
                    )]
                } else {
                    Vec::new()
                }
            }
            "grid-template" if values[2] == "none" => {
                vec![format!("{} / {}", values[0], values[1])]
            }
            "background" => vec![format!(
                "{} {} {} / {} {}",
                values[1], values[2], values[3], values[4], values[0]
            )],
            "mask" => vec![format!(
                "{} {} {} / {}",
                values[0], values[1], values[2], values[3]
            )],
            _ => vec![compress(&values), values.join(" "), values.join(" / ")],
        };
        candidates
            .into_iter()
            .find(|candidate| {
                parse_declaration_str(&property, candidate).is_ok_and(|parsed| {
                    parsed.len() == declarations.len()
                        && parsed
                            .iter()
                            .zip(&declarations)
                            .all(|(a, b)| a.value == b.value)
                })
            })
            .unwrap_or_default()
    }
    pub fn serialize(&self) -> String {
        let mut output = Vec::new();
        let mut used = vec![false; self.names.len()];
        for index in 0..self.names.len() {
            if used[index] {
                continue;
            }
            let mut property = self.names[index].clone();
            let mut value = declaration_value(&self.declarations[index], &property);
            let pending = match &self.declarations[index].value {
                DeclValue::Unparsed(v) => Some(v.property.as_str()),
                _ => None,
            };
            // A shorthand can only start at a declaration of its first longhand.
            let candidates: Vec<_> = pending
                .into_iter()
                .chain(shorthands_starting_with(&self.names[index]).iter().copied())
                .collect();
            for shorthand in candidates {
                let Some(indices) = self.indices(shorthand) else {
                    continue;
                };
                if indices.len() < 2 || indices[0] != index || indices.iter().any(|i| used[*i]) {
                    continue;
                }
                // Compress only adjacent declarations: moving them across another
                // physical/logical declaration could change the rendered result.
                if indices
                    .iter()
                    .enumerate()
                    .any(|(offset, i)| *i != index + offset)
                {
                    continue;
                }
                let shorthand_value = self.value(shorthand);
                if !shorthand_value.is_empty() {
                    property = shorthand.to_owned();
                    value = shorthand_value;
                    for i in indices {
                        used[i] = true;
                    }
                    break;
                }
            }
            used[index] = true;
            let important = if self.declarations[index].important {
                " !important"
            } else {
                ""
            };
            output.push(format!("{}: {value}{important};", ident(&property)));
        }
        output.join(" ")
    }
    pub fn remove(&mut self, property: &str) -> String {
        let old = self.value(property);
        let names = longhands(&normalize(property)).unwrap_or_default();
        for index in (0..self.names.len()).rev() {
            if names.contains(&self.names[index]) {
                self.names.remove(index);
                self.declarations.remove(index);
            }
        }
        old
    }
    pub fn set(&mut self, property: &str, value: &str, priority: &str) -> anyhow::Result<()> {
        let property = normalize(property);
        let Some(names) = longhands(&property) else {
            return Ok(());
        };
        if value.is_empty() {
            self.remove(&property);
            return Ok(());
        }
        if !priority.is_empty() && !priority.eq_ignore_ascii_case("important") {
            return Ok(());
        }
        if !valid_components(&mut Parser::new(value), true) {
            return Ok(());
        }
        let Ok(mut declarations) = parse_declaration_str(&property, value) else {
            return Ok(());
        };
        if declarations.iter().any(|d| d.important) {
            return Ok(());
        }
        for d in &mut declarations {
            d.important = !priority.is_empty();
        }
        anyhow::ensure!(
            self.assign(names, declarations, false),
            "CSS declaration count limit exceeded"
        );
        Ok(())
    }
}
/// Splits a style sheet (or a grouping rule's body) into the source text of
/// its top-level rules: at-rules end at their `;` or their block, other rules
/// at their block. Comments, strings and escapes never end a rule; `<!--` and
/// `-->` at the top level are dropped; an unterminated block runs to the end.
/// The CSSOM (`cssRules`, `insertRule`) keeps rules as this text.
pub(crate) fn split_rules(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut rules = Vec::new();
    let (mut start, mut depth, mut i) = (None::<usize>, 0usize, 0);
    let mut at_rule = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = text[i + 2..]
                .find("*/")
                .map_or(bytes.len(), |end| i + 2 + end + 2);
            continue;
        }
        if start.is_none() {
            if byte.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if text[i..].starts_with("<!--") {
                i += 4;
                continue;
            }
            if text[i..].starts_with("-->") {
                i += 3;
                continue;
            }
            start = Some(i);
            at_rule = byte == b'@';
        }
        match byte {
            b'\\' => i += 1,
            b'"' | b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != byte && bytes[i] != b'\n' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'{' | b'[' | b'(' => depth += 1,
            b']' | b')' => depth = depth.saturating_sub(1),
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    rules.push(text[start.take().unwrap_or(i)..=i].trim().to_owned());
                }
            }
            b';' if depth == 0 => {
                // A stray declaration at the top level is not a rule.
                let rule = &text[start.take().unwrap_or(i)..=i];
                if at_rule {
                    rules.push(rule.trim().to_owned());
                }
            }
            _ => {}
        }
        i += 1;
    }
    if let Some(start) = start {
        let mut rule = text[start..].trim().to_owned();
        if !rule.is_empty() {
            for _ in 0..depth {
                rule.push('}');
            }
            if depth > 0 || at_rule {
                rules.push(rule);
            }
        }
    }
    rules
}

fn valid_components(parser: &mut Parser<'_>, top: bool) -> bool {
    while let Ok(token) = parser.next_including_whitespace_and_comments().cloned() {
        match token {
            cssparser::Token::BadString(_)
            | cssparser::Token::BadUrl(_)
            | cssparser::Token::CloseParenthesis
            | cssparser::Token::CloseSquareBracket
            | cssparser::Token::CloseCurlyBracket => return false,
            cssparser::Token::Semicolon | cssparser::Token::Delim('!') if top => return false,
            cssparser::Token::Function(_)
            | cssparser::Token::ParenthesisBlock
            | cssparser::Token::SquareBracketBlock
            | cssparser::Token::CurlyBracketBlock
                if parser
                    .parse_nested_block(|p| {
                        if valid_components(p, false) {
                            Ok(())
                        } else {
                            Err(cssparser::ParseError::<()>::custom(()))
                        }
                    })
                    .is_err() =>
            {
                return false;
            }
            _ => {}
        }
    }
    true
}
struct BlockParser(DeclarationBlock);
impl<'i> DeclarationParser<'i> for BlockParser {
    type Declaration = bool;
    type Error = ();
    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _: &ParserState,
    ) -> aero_style::values::ParseResult<bool> {
        let property = normalize(&name);
        let Some(names) = longhands(&property) else {
            return Err(cssparser::ParseError::custom(()));
        };
        let declarations =
            parse_declaration(&property, input).map_err(|_| cssparser::ParseError::custom(()))?;
        Ok(self.0.assign(names, declarations, true))
    }
}
impl<'i> AtRuleParser<'i> for BlockParser {
    type Prelude = ();
    type AtRule = bool;
    type Error = ();
}
impl<'i> QualifiedRuleParser<'i> for BlockParser {
    type Prelude = ();
    type QualifiedRule = bool;
    type Error = ();
}
impl<'i> RuleBodyItemParser<'i, bool, ()> for BlockParser {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}
fn compress(values: &[String]) -> String {
    let mut end = values.len();
    if end == 4 && values[3] == values[1] {
        end -= 1;
    }
    if end == 3 && values[2] == values[0] {
        end -= 1;
    }
    if end == 2 && values[1] == values[0] {
        end -= 1;
    }
    values[..end].join(" ")
}
fn ident(value: &str) -> String {
    let mut text = String::new();
    cssparser::serialize_identifier(value, &mut text).unwrap();
    text
}
fn quoted(value: &str) -> String {
    let mut text = String::new();
    cssparser::serialize_string(value, &mut text).unwrap();
    text
}
fn color(value: Color) -> String {
    match value {
        Color::CurrentColor => "currentcolor".into(),
        Color::Rgba(c) => c.to_string(),
    }
}
fn declaration_value(declaration: &Declaration, name: &str) -> String {
    match &declaration.value {
        DeclValue::Value(value) => specified(value, declaration.id),
        DeclValue::Wide(wide) => wide.as_str().into(),
        DeclValue::Unparsed(value) => {
            if longhands(&value.property).is_some_and(|names| names.len() == 1 && names[0] == name)
            {
                value.css.clone()
            } else {
                String::new()
            }
        }
        DeclValue::Custom { value, .. } => match value {
            CustomValue::Tokens(css) => css.to_string(),
            CustomValue::Wide(w) => w.as_str().into(),
        },
    }
}
fn breadth(b: &Breadth<LengthPercentage>) -> String {
    match b {
        Breadth::Length(l) => l.to_string(),
        Breadth::Fr(n) => format!("{n}fr"),
        Breadth::Auto => "auto".into(),
        Breadth::MinContent => "min-content".into(),
        Breadth::MaxContent => "max-content".into(),
    }
}
fn track(t: &TrackSize<LengthPercentage>) -> String {
    if let Some(limit) = t.fit_content {
        return format!("fit-content({limit})");
    }
    if t.min == t.max || matches!(t.min, Breadth::Auto) && matches!(t.max, Breadth::Fr(_)) {
        breadth(&t.max)
    } else {
        format!("minmax({}, {})", breadth(&t.min), breadth(&t.max))
    }
}
fn image(value: &Image) -> String {
    match value {
        Image::None => "none".into(),
        Image::Url(url) => format!("url({})", quoted(url)),
        Image::LinearGradient(g) => {
            let direction = match g.direction {
                GradientDirection::Angle(d) => format!("{d}deg"),
                GradientDirection::Corner(x, y) => [
                    "to",
                    if x < 0 {
                        "left"
                    } else if x > 0 {
                        "right"
                    } else {
                        ""
                    },
                    if y < 0 {
                        "top"
                    } else if y > 0 {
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
            let stops = g
                .stops
                .iter()
                .map(|(c, p)| {
                    format!(
                        "{}{}",
                        color(*c),
                        p.map_or(String::new(), |p| format!(" {p}"))
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{}linear-gradient({direction}, {stops})",
                if g.repeating { "repeating-" } else { "" }
            )
        }
    }
}
pub(super) fn specified(value: &Value, id: LonghandId) -> String {
    macro_rules! keyword {($($variant:ident),*) => {match value {$(Value::$variant(v) => return v.as_str().into(),)* _ => {}}};}
    keyword!(
        Display,
        Position,
        Float,
        Clear,
        FontStyle,
        FontVariantCaps,
        TextAlign,
        TextDecorationStyle,
        Direction,
        UnicodeBidi,
        TextWrapMode,
        ListStylePosition,
        BackgroundBox,
        ContainerType,
        WhiteSpace,
        Visibility,
        PointerEvents,
        ListStyleType,
        BoxSizing,
        BorderStyle,
        Overflow,
        FlexDirection,
        FlexWrap,
        Alignment,
        TextTransform,
        BorderCollapse,
        CaptionSide,
        TableLayout,
        OverflowWrap,
        WordBreak,
        Cursor,
        ObjectFit,
        TextOverflow,
        BoxOrient
    );
    match value {
        Value::Color(c) => color(*c),
        Value::Paint(p) => match p {
            Paint::None => "none".into(),
            Paint::Color(c) => color(*c),
            Paint::Url(url) => format!("url({})", quoted(url)),
        },
        Value::FontFamily(f) => f
            .iter()
            .map(|f| {
                if matches!(f, FontFamily::Named(_)) {
                    quoted(f.name())
                } else {
                    f.name().into()
                }
            })
            .collect::<Vec<_>>()
            .join(", "),
        Value::FontSize(f) => match f {
            FontSize::Absolute(n) => [
                "xx-small",
                "x-small",
                "small",
                "medium",
                "large",
                "x-large",
                "xx-large",
                "xxx-large",
            ][*n as usize]
                .into(),
            FontSize::Larger => "larger".into(),
            FontSize::Smaller => "smaller".into(),
            FontSize::LengthPercentage(l) => l.to_string(),
        },
        Value::FontWeight(f) => match f {
            FontWeight::Absolute(n) => n.to_string(),
            FontWeight::Bolder => "bolder".into(),
            FontWeight::Lighter => "lighter".into(),
        },
        Value::LineHeight(f) => match f {
            LineHeight::Normal => "normal".into(),
            LineHeight::Number(n) => n.to_string(),
            LineHeight::LengthPercentage(l) => l.to_string(),
        },
        Value::TextDecorationLine(v) => {
            let names: Vec<_> = [(1, "underline"), (2, "overline"), (4, "line-through")]
                .into_iter()
                .filter(|(bit, _)| v.0 & bit != 0)
                .map(|(_, name)| name)
                .collect();
            if names.is_empty() {
                "none".into()
            } else {
                names.join(" ")
            }
        }
        Value::Names(v) => {
            if v.is_empty() {
                "none".into()
            } else {
                v.iter().map(|s| ident(s)).collect::<Vec<_>>().join(" ")
            }
        }
        Value::AnimationNames(v) => v.iter().map(|s| ident(s)).collect::<Vec<_>>().join(", "),
        Value::FillModes(v) => v.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", "),
        Value::AnimationDirections(v) => {
            v.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ")
        }
        Value::IterationCounts(v) => v
            .iter()
            .map(|n| n.map_or("infinite".into(), |n| n.to_string()))
            .collect::<Vec<_>>()
            .join(", "),
        Value::Size(s) => match s {
            LengthPercentageAuto::Auto => {
                if matches!(id, LonghandId::MaxWidth | LonghandId::MaxHeight) {
                    "none"
                } else {
                    "auto"
                }
                .into()
            }
            LengthPercentageAuto::Intrinsic(i) => match i {
                IntrinsicSize::MinContent => "min-content",
                IntrinsicSize::MaxContent => "max-content",
                IntrinsicSize::FitContent => "fit-content",
            }
            .into(),
            LengthPercentageAuto::LengthPercentage(l) => l.to_string(),
        },
        Value::LengthPercentage(l) => l.to_string(),
        Value::BorderWidth(l) => l.to_string(),
        Value::ZIndex(n) => n.map_or("auto".into(), |n| n.to_string()),
        Value::LineClamp(n) => n.map_or("none".into(), |n| n.to_string()),
        Value::Opacity(n) | Value::Number(n) => n.to_string(),
        Value::Integer(n) => n.to_string(),
        Value::FlexBasis(b) => match b {
            FlexBasis::Auto => "auto".into(),
            FlexBasis::Content => "content".into(),
            FlexBasis::LengthPercentage(l) => l.to_string(),
        },
        Value::Gap(n) | Value::Spacing(n) => n.map_or("normal".into(), |n| n.to_string()),
        Value::VerticalAlign(v) => match v {
            VerticalAlign::Keyword(k) => k.as_str().into(),
            VerticalAlign::LengthPercentage(l) => l.to_string(),
        },
        Value::Content(c) => match c {
            Content::Normal => "normal".into(),
            Content::None => "none".into(),
            Content::Items(items) => items
                .iter()
                .map(|i| match i {
                    ContentItem::String(s) => quoted(s),
                    ContentItem::Attr(s) => format!("attr({})", ident(s)),
                    ContentItem::OpenQuote => "open-quote".into(),
                    ContentItem::CloseQuote => "close-quote".into(),
                    ContentItem::Counter { name, style } => {
                        format!("counter({}, {})", ident(name), style.as_str())
                    }
                    ContentItem::Counters {
                        name,
                        separator,
                        style,
                    } => format!(
                        "counters({}, {}, {})",
                        ident(name),
                        quoted(separator),
                        style.as_str()
                    ),
                    ContentItem::Unsupported => quoted(""),
                })
                .collect::<Vec<_>>()
                .join(" "),
        },
        Value::BorderSpacing(a, b) => compress(&[a.to_string(), b.to_string()]),
        Value::Radius(a, b) => compress(&[a.to_string(), b.to_string()]),
        Value::Shadows(v) => {
            if v.is_empty() {
                "none".into()
            } else {
                v.iter()
                    .map(|s| {
                        format!(
                            "{}{} {} {}{} {}",
                            if s.inset { "inset " } else { "" },
                            s.x,
                            s.y,
                            s.blur,
                            if id == LonghandId::TextShadow {
                                String::new()
                            } else {
                                format!(" {}", s.spread)
                            },
                            color(s.color.unwrap_or(Color::CurrentColor))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        Value::Counters(v) => {
            if v.is_empty() {
                "none".into()
            } else {
                v.iter()
                    .map(|(n, v)| format!("{} {v}", ident(n)))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        }
        Value::Images(v) => v.iter().map(image).collect::<Vec<_>>().join(", "),
        Value::BackgroundRepeat(x, y) => format!(
            "{} {}",
            if *x { "repeat" } else { "no-repeat" },
            if *y { "repeat" } else { "no-repeat" }
        ),
        Value::BackgroundPosition(x, y) => format!("{x} {y}"),
        Value::BackgroundSize(s) => match s {
            BackgroundSize::Cover => "cover".into(),
            BackgroundSize::Contain => "contain".into(),
            BackgroundSize::Explicit(x, y) => format!(
                "{} {}",
                x.map_or("auto".into(), |x| x.to_string()),
                y.map_or("auto".into(), |y| y.to_string())
            ),
        },
        Value::TrackList(list) => {
            let mut values = Vec::new();
            for index in 0..=list.tracks.len() {
                if !list.names[index].is_empty() {
                    values.push(format!(
                        "[{}]",
                        list.names[index]
                            .iter()
                            .map(|s| ident(s))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                }
                if let Some((repeat, at, tracks)) = &list.auto_repeat
                    && *at == index
                {
                    values.push(format!(
                        "repeat({}, {})",
                        if *repeat == AutoRepeat::Fill {
                            "auto-fill"
                        } else {
                            "auto-fit"
                        },
                        tracks.iter().map(track).collect::<Vec<_>>().join(" ")
                    ));
                }
                if index < list.tracks.len() {
                    values.push(track(&list.tracks[index]));
                }
            }
            if values.is_empty() {
                "none".into()
            } else {
                values.join(" ")
            }
        }
        Value::AutoTracks(v) => v.iter().map(track).collect::<Vec<_>>().join(" "),
        Value::TemplateAreas(t) => {
            if t.rows == 0 {
                return "none".into();
            }
            (0..t.rows)
                .map(|r| {
                    quoted(
                        &(0..t.columns)
                            .map(|c| {
                                t.areas
                                    .iter()
                                    .find(|a| {
                                        r >= a.rows.0
                                            && r < a.rows.1
                                            && c >= a.columns.0
                                            && c < a.columns.1
                                    })
                                    .map_or(".", |a| a.name.as_str())
                            })
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
        Value::AutoFlow(f) => format!(
            "{}{}",
            if f.column { "column" } else { "row" },
            if f.dense { " dense" } else { "" }
        ),
        Value::GridLine(l) => match l {
            GridLine::Auto => "auto".into(),
            GridLine::Line(n, name) => format!(
                "{n}{}",
                name.as_ref()
                    .map_or(String::new(), |s| format!(" {}", ident(s)))
            ),
            GridLine::Span(n, name) => format!(
                "span {n}{}",
                name.as_ref()
                    .map_or(String::new(), |s| format!(" {}", ident(s)))
            ),
            GridLine::Ident(n) => ident(n),
        },
        Value::Transform(v) => {
            if v.is_empty() {
                return "none".into();
            }
            v.iter()
                .map(|t| match t {
                    TransformFn::Translate(x, y) => format!("translate({x}, {y})"),
                    TransformFn::Scale(x, y) => format!("scale({x}, {y})"),
                    TransformFn::Rotate(r) => format!("rotate({r}rad)"),
                    TransformFn::Skew(x, y) => format!("skew({x}rad, {y}rad)"),
                    TransformFn::Matrix(m) => format!(
                        "matrix({})",
                        m.iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
        Value::AspectRatio(auto, ratio) => format!(
            "{}{}",
            if *auto { "auto" } else { "" },
            ratio.map_or(String::new(), |r| format!(
                "{}{r} / 1",
                if *auto { " " } else { "" }
            ))
        ),
        Value::OutlineStyle(v) => v.map_or("auto", |v| v.as_str()).into(),
        Value::Filter(v) => {
            if v.is_empty() {
                return "none".into();
            }
            v.iter()
                .map(|v| match v {
                    FilterFn::Blur(l) => format!("blur({l})"),
                    FilterFn::Brightness(n) => format!("brightness({n})"),
                    FilterFn::Contrast(n) => format!("contrast({n})"),
                    FilterFn::Grayscale(n) => format!("grayscale({n})"),
                    FilterFn::HueRotate(n) => format!("hue-rotate({n}deg)"),
                    FilterFn::Invert(n) => format!("invert({n})"),
                    FilterFn::Opacity(n) => format!("opacity({n})"),
                    FilterFn::Saturate(n) => format!("saturate({n})"),
                    FilterFn::Sepia(n) => format!("sepia({n})"),
                    FilterFn::DropShadow(x, y, b, c) => format!(
                        "drop-shadow({x} {y} {b} {})",
                        color(c.unwrap_or(Color::CurrentColor))
                    ),
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
        Value::ClipRect(v) => v.map_or("auto".into(), |v| {
            format!(
                "rect({})",
                v.iter()
                    .map(|l| l.map_or("auto".into(), |l| l.to_string()))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }),
        Value::ClipInset(v) => v.as_ref().map_or("none".into(), |v| {
            format!(
                "inset({})",
                compress(&v.iter().map(ToString::to_string).collect::<Vec<_>>())
            )
        }),
        _ => unreachable!("keyword value handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_serialization_roundtrips_the_supported_value_families() {
        for (property, value) in [
            ("display", "inline-flex"),
            ("padding", "1px 2em 3% 4rem"),
            ("width", "min(30px, 10vw)"),
            ("height", "clamp(2em, 50% - 3px, 90vh)"),
            ("margin", "calc(30% - 10px) 2px"),
            ("font", "italic bold 18px/1.4 'A B', serif"),
            ("font", "italic small-caps bold 18px/1.4 serif"),
            ("font-variant", "small-caps"),
            ("text-decoration", "underline wavy red 2px"),
            (
                "content",
                "'a\\22 b' attr(title) counter(chapter, decimal) counters(n, '/', lower-roman)",
            ),
            ("border-radius", "1px 2px / 3px 4px"),
            ("box-shadow", "inset 1px 2px 3px 4px red, 2px 3px blue"),
            ("text-shadow", "1px 2px 3px blue"),
            (
                "background-image",
                "url('a\\22 b.png'), linear-gradient(to right, red 20%, blue 80%)",
            ),
            ("background-position", "right 10px bottom 2px"),
            ("background-size", "auto 20%"),
            (
                "grid-template-columns",
                "[start] 1fr minmax(20px, 2fr) [last] fit-content(50%)",
            ),
            (
                "grid-template-columns",
                "10px repeat(auto-fit, minmax(40px, 1fr)) 20px",
            ),
            ("grid-auto-rows", "20px 1fr"),
            ("grid-template-areas", "'a a b' 'c c b'"),
            ("grid-row", "span 2 named / -1"),
            ("grid-auto-flow", "column dense"),
            (
                "transform",
                "translate(20%, 2px) rotate(1rad) skew(0.2rad, 0.4rad) scale(2,3)",
            ),
            ("aspect-ratio", "auto 3 / 2"),
            (
                "filter",
                "blur(2px) brightness(0.3) drop-shadow(2px 3px 4px red)",
            ),
            ("clip", "rect(1px, auto, 3px, 4px)"),
            ("clip-path", "inset(1px 2px)"),
            ("fill", "url('a\\22 b')"),
            ("counter-reset", "a 3 b 4"),
            ("animation", "spin 2s alternate both 3"),
            ("margin-inline", "1px 2px"),
            ("--Gap", "var(--other, red)"),
        ] {
            let first = DeclarationBlock::parse(&format!("{property}: {value}")).unwrap();
            assert!(
                !first.names.is_empty(),
                "invalid test input {property}: {value}"
            );
            let serialized = first.serialize();
            let second = DeclarationBlock::parse(&serialized).unwrap();
            assert_eq!(second, first, "{property}: {value} -> {serialized}");
        }
    }

    #[test]
    fn duplicates_preserve_priority_and_logical_mapping_order() {
        let mut block = DeclarationBlock::parse(
            "margin-inline:1px 2px; margin-left:4px; width:2px!important; width:3px",
        )
        .unwrap();
        assert_eq!(block.value("width"), "2px");
        block.set("width", "5px", "").unwrap();
        assert_eq!(block.value("width"), "5px");
        assert_eq!(block.priority("width"), "");
        block.set("margin-inline-start", "9px", "").unwrap();
        assert_eq!(
            &block.names[..3],
            ["margin-inline-end", "margin-left", "width"]
        );
        assert_eq!(block.names.last().unwrap(), "margin-inline-start");
        assert_eq!(block.value("margin-inline"), "9px 2px");
        let before = block.clone();
        block.set("margin", "x", "important").unwrap();
        block.set("width", "2px !important", "").unwrap();
        block.set("--bad", "x; width:10px", "").unwrap();
        assert_eq!(block, before);
        for (source, property, value, expected) in [
            (
                "margin-inline-start:1px; margin-right:2px",
                "margin-inline-start",
                "9px",
                "margin-right,margin-inline-start",
            ),
            (
                "padding-block-start:1px; padding-left:2px",
                "padding-block-start",
                "3px",
                "padding-left,padding-block-start",
            ),
            (
                "inline-size:1px; height:2px",
                "inline-size",
                "3px",
                "height,inline-size",
            ),
            (
                "border-inline-start-width:1px; border-bottom-width:2px",
                "border-inline-start-width",
                "3px",
                "border-bottom-width,border-inline-start-width",
            ),
            (
                "inset-inline:1px 2px; right:3px",
                "inset-inline-start",
                "4px",
                "inset-inline-end,right,inset-inline-start",
            ),
            (
                "border-start-start-radius:1px; border-bottom-left-radius:2px",
                "border-start-start-radius",
                "3px",
                "border-bottom-left-radius,border-start-start-radius",
            ),
        ] {
            let mut block = DeclarationBlock::parse(source).unwrap();
            block.set(property, value, "").unwrap();
            assert_eq!(block.names.join(","), expected);
        }
    }

    #[test]
    fn pending_values_survive_partial_css_text_serialization_and_removal() {
        let mut block = DeclarationBlock::parse("margin:var(--gap)!important; --gap:3px").unwrap();
        assert_eq!(block.value("margin"), "var(--gap)");
        assert_eq!(block.value("margin-top"), "");
        block.set("margin-left", "20px", "").unwrap();
        assert!(block.serialize().contains("margin-top:  !important;"));
        assert_eq!(block.declarations.len(), 5);
        block.remove("margin-top");
        assert_eq!(block.declarations.len(), 4);
        assert!(matches!(
            block.declarations[0].value,
            DeclValue::Unparsed(_)
        ));
    }

    #[test]
    fn declaration_limit_does_not_turn_partial_parsing_into_success() {
        let source = (0..MAX_DECLARATIONS + 1)
            .map(|i| format!("--v{i}:x;"))
            .collect::<String>();
        assert!(
            DeclarationBlock::parse(&source)
                .unwrap_err()
                .to_string()
                .contains("count limit")
        );
    }
}
