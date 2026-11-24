//! Stylesheet and declaration-block parsing with CSS error recovery,
//! `@media`/`@supports` conditionals, and diagnostics for unsupported input.
use crate::properties::{Declaration, DeclarationError, parse_declaration};
use crate::selector::{Selector, parse_nested_selector_list, parse_selector_list};
use crate::values::{LengthContext, ParseResult, invalid, parse_length};
use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser, RuleBodyParser, SourceLocation, StyleSheetParser, Token,
    match_ignore_ascii_case,
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    UserAgent,
    User,
    Author,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StyleRule {
    /// Shared with the cascade's rule index, which holds every selector and
    /// declaration block without copying them.
    pub selectors: Vec<Arc<Selector>>,
    pub declarations: Arc<[Declaration]>,
    /// Source line (1-based) for diagnostics.
    pub line: u32,
    /// Full name of the cascade layer (`a.b`), or `None` for unlayered rules.
    pub layer: Option<Arc<str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CssRule {
    Style(StyleRule),
    Media {
        query: MediaQueryList,
        rules: Vec<CssRule>,
    },
    /// `@supports` is evaluated at parse time; only matching rule lists are kept.
    /// Also groups the rules a style rule with nested rules expands to.
    Supports {
        rules: Vec<CssRule>,
    },
    /// `@container`: rules that apply where the query container matches.
    Container {
        condition: Arc<ContainerCondition>,
        rules: Vec<CssRule>,
    },
}

/// A container query: an optional container name and a size condition, evaluated
/// like a media query with the container's content box as the viewport.
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerCondition {
    pub name: Option<String>,
    pub query: MediaQueryList,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: u32,
    pub column: u32,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stylesheet {
    pub rules: Vec<CssRule>,
    /// `@import` rules, in order; the host fetches the sheets whose media match.
    pub imports: Vec<Import>,
    /// `@font-face` rules (top level and inside matching conditional groups are not distinguished).
    pub font_faces: Vec<FontFaceRule>,
    /// `@keyframes` rules, in source order (conditional groups are not distinguished).
    pub keyframes: Vec<Keyframes>,
    /// Cascade layer names (full, dotted) in order of first declaration; parents come
    /// before their sublayers.
    pub layer_order: Vec<Arc<str>>,
    pub diagnostics: Vec<Diagnostic>,
}

/// An `@import` rule. A failing `supports()` condition drops the rule at parse time;
/// `layer()` is accepted but the imported rules stay unlayered.
#[derive(Clone, Debug, PartialEq)]
pub struct Import {
    pub url: String,
    pub media: MediaQueryList,
}

/// A `@keyframes` rule: declarations at offsets in 0..=1 (`from` is 0, `to` is 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Keyframes {
    pub name: String,
    pub frames: Vec<(f32, Vec<Declaration>)>,
}

/// A `@font-face` rule (CSS Fonts §4).
#[derive(Clone, Debug, PartialEq)]
pub struct FontFaceRule {
    pub family: String,
    /// `url()` sources with their optional `format()` hint, in preference order.
    pub sources: Vec<(String, Option<String>)>,
    /// Weight range (a single weight is `(w, w)`).
    pub weight: (u16, u16),
    pub italic: bool,
    /// Inclusive code point ranges; empty means all characters.
    pub unicode_range: Vec<(u32, u32)>,
}

fn parse_font_face(input: &mut Parser<'_>) -> Option<FontFaceRule> {
    let mut rule = FontFaceRule {
        family: String::new(),
        sources: Vec::new(),
        weight: (400, 400),
        italic: false,
        unicode_range: Vec::new(),
    };
    while !input.is_exhausted() {
        let name = match input.next() {
            Ok(Token::Ident(name)) => name.to_ascii_lowercase(),
            Ok(_) => continue,
            Err(_) => break,
        };
        if input.expect_colon().is_err() {
            continue;
        }
        let _ = input.parse_until_after(cssparser::Delimiter::Semicolon, |i| -> ParseResult<()> {
            match name.as_str() {
                "font-family" => {
                    rule.family = match i.next()?.clone() {
                        Token::QuotedString(s) => s.to_string(),
                        Token::Ident(first) => {
                            let mut words = vec![first.to_string()];
                            while let Ok(w) = i.try_parse(|i| i.expect_ident_cloned()) {
                                words.push(w.to_string());
                            }
                            words.join(" ")
                        }
                        _ => return Err(crate::values::err()),
                    };
                }
                "src" => {
                    rule.sources = i.parse_comma_separated_ignoring_errors(|i| {
                        let url = match i.next()?.clone() {
                            Token::UnquotedUrl(u) => u.to_string(),
                            Token::Function(f) if f.eq_ignore_ascii_case("url") => i
                                .parse_nested_block(|i| {
                                    Ok::<_, cssparser::ParseError<()>>(
                                        i.expect_string()?.to_string(),
                                    )
                                })?,
                            // local() fonts are not looked up.
                            _ => return Err(crate::values::err()),
                        };
                        let mut format = None;
                        while let Ok(name) = i.try_parse(|i| i.expect_function().cloned()) {
                            let value = i.parse_nested_block(|i| {
                                let v = match i.next()?.clone() {
                                    Token::QuotedString(s) | Token::Ident(s) => s.to_string(),
                                    _ => String::new(),
                                };
                                while i.next().is_ok() {}
                                Ok::<_, cssparser::ParseError<()>>(v)
                            })?;
                            if name.eq_ignore_ascii_case("format") {
                                format = Some(value.to_ascii_lowercase());
                            }
                        }
                        Ok::<_, cssparser::ParseError<()>>((url, format))
                    });
                }
                "font-weight" => {
                    let one = |i: &mut Parser<'_>| -> ParseResult<u16> {
                        if let Ok(n) = i.try_parse(|i| i.expect_number()) {
                            return Ok(n.clamp(1.0, 1000.0) as u16);
                        }
                        let id = i.expect_ident()?;
                        Ok(if id.eq_ignore_ascii_case("bold") {
                            700
                        } else {
                            400
                        })
                    };
                    let low = one(i)?;
                    let high = i.try_parse(one).unwrap_or(low);
                    rule.weight = (low.min(high), low.max(high));
                }
                "font-style" => {
                    rule.italic = !i.expect_ident()?.eq_ignore_ascii_case("normal");
                }
                "unicode-range" => {
                    rule.unicode_range = i.parse_comma_separated_ignoring_errors(|i| {
                        cssparser::UnicodeRange::parse(i)
                            .map(|r| (r.start, r.end))
                            .map_err(cssparser::ParseError::<()>::from)
                    });
                }
                _ => {}
            }
            while i.next().is_ok() {}
            Ok(())
        });
    }
    (!rule.family.is_empty() && !rule.sources.is_empty()).then_some(rule)
}

impl Stylesheet {
    pub fn parse(css: &str) -> Self {
        if css.len() >= PARALLEL_PARSE_MIN_BYTES {
            return Self::parse_split(css, rayon::current_num_threads());
        }
        Self::merge(vec![SheetPart::parse(css, false)])
    }

    /// Parses `css` in about `parts` parallel parts where that gives the same result.
    fn parse_split(css: &str, parts: usize) -> Self {
        if let Some(starts) = split_top_level(css, parts) {
            use rayon::prelude::*;
            let parts: Vec<SheetPart> = starts
                .par_iter()
                .enumerate()
                .map(|(i, &start)| {
                    let end = starts.get(i + 1).copied().unwrap_or(css.len());
                    let mut part = SheetPart::parse(&css[start..end], i > 0);
                    part.shift(css, start);
                    part
                })
                .collect();
            return Self::merge(parts);
        }
        Self::merge(vec![SheetPart::parse(css, false)])
    }

    /// Joins consecutive parts of one sheet, ordering diagnostics as a single parse
    /// would: declaration-level ones first, then dropped rules.
    fn merge(parts: Vec<SheetPart>) -> Self {
        let mut sheet = Stylesheet::default();
        let mut state = SheetState::default();
        let mut errors = Vec::new();
        for part in parts {
            sheet.rules.extend(part.rules);
            for d in part.state.diagnostics {
                state.diag(d.line, d.column, d.message);
            }
            sheet.imports.extend(part.state.imports);
            sheet.font_faces.extend(part.state.font_faces);
            sheet.keyframes.extend(part.state.keyframes);
            for layer in part.state.layer_order {
                if !sheet.layer_order.contains(&layer) {
                    sheet.layer_order.push(layer);
                }
            }
            errors.extend(part.errors);
        }
        for (location, slice) in errors {
            state.diag(
                location.line + 1,
                location.column,
                format!("dropped invalid rule: {}", slice.trim()),
            );
        }
        sheet.diagnostics = state.diagnostics;
        sheet
    }

    /// Visits style rules whose conditions match `device`, in source order.
    pub fn for_each_rule(&self, device: &Device, mut f: impl FnMut(&StyleRule)) {
        self.for_each_rule_in_containers(device, |rule, _| f(rule));
    }

    /// Like `for_each_rule`, also passing the innermost `@container` condition
    /// that a rule depends on.
    pub fn for_each_rule_in_containers(
        &self,
        device: &Device,
        mut f: impl FnMut(&StyleRule, Option<&Arc<ContainerCondition>>),
    ) {
        type Visit<'v> = dyn FnMut(&StyleRule, Option<&Arc<ContainerCondition>>) + 'v;
        fn walk(
            rules: &[CssRule],
            device: &Device,
            container: Option<&Arc<ContainerCondition>>,
            f: &mut Visit<'_>,
        ) {
            for rule in rules {
                match rule {
                    CssRule::Style(r) => f(r, container),
                    CssRule::Media { query, rules } => {
                        if query.matches(device) {
                            walk(rules, device, container, f);
                        }
                    }
                    CssRule::Supports { rules } => walk(rules, device, container, f),
                    CssRule::Container { condition, rules } => {
                        walk(rules, device, Some(condition), f)
                    }
                }
            }
        }
        walk(&self.rules, device, None, &mut f);
    }

    /// Whether any rule depends on a container query.
    pub fn has_container_rules(&self) -> bool {
        fn any(rules: &[CssRule]) -> bool {
            rules.iter().any(|r| match r {
                CssRule::Style(_) => false,
                CssRule::Container { .. } => true,
                CssRule::Media { rules, .. } | CssRule::Supports { rules } => any(rules),
            })
        }
        any(&self.rules)
    }
}

/// Evaluates a media query list such as an HTML `media` attribute.
pub fn media_matches(query: &str, device: &Device) -> bool {
    let mut parser = Parser::new(query);
    MediaQueryList::parse(&mut parser).matches(device)
}

/// Parses the contents of a `style` attribute.
pub fn parse_style_attribute(text: &str) -> (Vec<Declaration>, Vec<Diagnostic>) {
    let mut parser = Parser::new(text);
    let mut state = SheetState::default();
    let declarations = parse_declaration_block(&mut parser, &mut state);
    (declarations, state.diagnostics)
}

/// Sheets at least this large are split at top-level rule boundaries and the parts
/// parsed in parallel (sites ship single sheets of hundreds of kilobytes).
const PARALLEL_PARSE_MIN_BYTES: usize = 64 * 1024;

/// A run of whole top-level rules of a sheet, parsed on its own.
struct SheetPart {
    rules: Vec<CssRule>,
    state: SheetState,
    /// Top-level rules that failed to parse, with the start of their text.
    errors: Vec<(SourceLocation, String)>,
}

impl SheetPart {
    fn parse(css: &str, past_imports: bool) -> Self {
        let mut parser = Parser::new(css);
        let mut state = SheetState {
            past_imports,
            ..SheetState::default()
        };
        let mut rules = Vec::new();
        let mut top = TopLevel {
            state: &mut state,
            nested: false,
        };
        let iter = StyleSheetParser::new(&mut parser, &mut top);
        let mut errors = Vec::new();
        for result in iter {
            match result {
                Ok(Some(rule)) => rules.push(rule),
                Ok(None) => {}
                Err((_, slice, location)) => {
                    errors.push((location, slice.chars().take(60).collect::<String>()))
                }
            }
        }
        Self {
            rules,
            state,
            errors,
        }
    }

    /// Moves source positions from the part's own text to the whole `css`, where the
    /// part starts at byte `start`: lines count as cssparser counts them (`\n`,
    /// `\r\n`, `\r`, `\x0C`), and columns on the part's first line (UTF-16 units)
    /// are offset by the text before it on that line.
    fn shift(&mut self, css: &str, start: usize) {
        let before = &css.as_bytes()[..start];
        let mut lines = 0u32;
        let mut line_start = 0;
        let mut i = 0;
        while i < before.len() {
            match before[i] {
                b'\r' if before.get(i + 1) == Some(&b'\n') => {
                    i += 1;
                    lines += 1;
                    line_start = i + 1;
                }
                b'\n' | b'\r' | b'\x0C' => {
                    lines += 1;
                    line_start = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        if lines == 0 && start == 0 {
            return;
        }
        let columns = css[line_start..start].encode_utf16().count() as u32;
        fn shift_rules(rules: &mut [CssRule], lines: u32) {
            for rule in rules {
                match rule {
                    CssRule::Style(r) => r.line += lines,
                    CssRule::Media { rules, .. }
                    | CssRule::Supports { rules }
                    | CssRule::Container { rules, .. } => shift_rules(rules, lines),
                }
            }
        }
        shift_rules(&mut self.rules, lines);
        for d in &mut self.state.diagnostics {
            if d.line == 1 {
                d.column += columns;
            }
            d.line += lines;
        }
        for (location, _) in &mut self.errors {
            if location.line == 0 {
                location.column += columns;
            }
            location.line += lines;
        }
    }
}

/// Byte offsets (the first is 0) splitting `css` into about `parts` runs of whole
/// top-level rules, each ending where a top-level block closes. Tokenizes just enough
/// to find those blocks: comments, strings, escapes and unquoted `url()`s. `None` when
/// splitting could change the result: a part after the first holds an `@import` or an
/// anonymous `@layer` (their validity and names depend on earlier rules), or the sheet
/// closes a top-level block it never opened.
fn split_top_level(css: &str, parts: usize) -> Option<Vec<usize>> {
    let bytes = css.as_bytes();
    if parts < 2 {
        return None;
    }
    let target = css.len() / parts;
    let mut starts = vec![0];
    // Open `(`, `[` and `{` (function tokens open `(`).
    let mut open: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                // An unterminated comment runs to the end: no boundary after it.
                i = find(bytes, i + 2, b"*/").map_or(bytes.len(), |end| end + 2);
                continue;
            }
            quote @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 1,
                        // An unescaped newline ends a (bad) string.
                        b'\n' | b'\r' | b'\x0C' => break,
                        b if b == quote => break,
                        _ => {}
                    }
                    i += 1;
                }
            }
            b'\\' => i += 1,
            b'@' if starts.len() > 1 => {
                // Later parts may hold named layers (merged in order of first
                // declaration), but not `@import`, anonymous layers (numbered in sheet
                // order) or escaped at-keywords that could spell either.
                let rest = &bytes[i + 1..];
                let starts_with = |word: &[u8]| {
                    rest.len() >= word.len() && rest[..word.len()].eq_ignore_ascii_case(word)
                };
                if rest.first() == Some(&b'\\') || starts_with(b"import") {
                    return None;
                }
                if starts_with(b"layer") {
                    let name = rest[5..]
                        .iter()
                        .find(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C'));
                    if !name.is_some_and(|&b| {
                        b.is_ascii_alphabetic() || b == b'-' || b == b'_' || b >= 0x80
                    }) {
                        return None;
                    }
                }
            }
            b'u' | b'U'
                if bytes.len() >= i + 4
                    && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
                    && !i.checked_sub(1).is_some_and(|p| is_ident_byte(bytes[p])) =>
            {
                let mut j = i + 4;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
                {
                    j += 1;
                }
                if matches!(bytes.get(j), Some(b'"' | b'\'')) {
                    // A function with a string argument.
                    open.push(b'(');
                    i += 4;
                    continue;
                }
                // An unquoted URL (or a bad URL) runs to `)`, honoring escapes.
                while j < bytes.len() && bytes[j] != b')' {
                    if bytes[j] == b'\\' {
                        j += 1;
                    }
                    j += 1;
                }
                i = j + 1;
                continue;
            }
            b @ (b'(' | b'[' | b'{') => open.push(b),
            b')' if open.last() == Some(&b'(') => {
                open.pop();
            }
            b']' if open.last() == Some(&b'[') => {
                open.pop();
            }
            b'}' => match open.last() {
                Some(b'{') => {
                    open.pop();
                    if open.is_empty() && i + 1 - starts.last().expect("starts with 0") >= target {
                        starts.push(i + 1);
                    }
                }
                None => return None,
                // A `}` inside `(…)` or `[…]` is an ordinary token there.
                Some(_) => {}
            },
            _ => {}
        }
        i += 1;
    }
    // A final part with nothing left in it.
    if starts.last() == Some(&css.len()) {
        starts.pop();
    }
    (starts.len() > 1).then_some(starts)
}

fn find(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80 || b == b'\\'
}

#[derive(Default)]
struct SheetState {
    imports: Vec<Import>,
    font_faces: Vec<FontFaceRule>,
    keyframes: Vec<Keyframes>,
    /// Set once any rule other than @charset/@import is seen; later @imports are invalid.
    past_imports: bool,
    diagnostics: Vec<Diagnostic>,
    /// Style rules currently open around the block being parsed.
    nesting_depth: usize,
    /// Full name of the `@layer` block being parsed.
    layer: Option<Arc<str>>,
    layer_order: Vec<Arc<str>>,
    anonymous_layers: u32,
}

impl SheetState {
    /// Declares layer `name` (relative to the current layer) and returns its full name.
    fn declare_layer(&mut self, name: Option<&str>) -> Arc<str> {
        let local = match name {
            Some(name) => name.to_owned(),
            None => {
                // Anonymous layers are unique and cannot be referenced again.
                self.anonymous_layers += 1;
                format!("\u{0}anonymous{}", self.anonymous_layers)
            }
        };
        let full = match &self.layer {
            Some(parent) => format!("{parent}.{local}"),
            None => local,
        };
        // Parents are declared before their sublayers.
        let mut prefix = String::new();
        for part in full.split('.') {
            if !prefix.is_empty() {
                prefix.push('.');
            }
            prefix.push_str(part);
            if !self.layer_order.iter().any(|l| **l == *prefix) {
                self.layer_order.push(prefix.as_str().into());
            }
        }
        full.into()
    }
}

/// `<layer-name>`: identifiers joined by `.` with no white space.
fn parse_layer_name<'i>(input: &mut Parser<'i>) -> ParseResult<String> {
    let mut name = input.expect_ident()?.to_string();
    loop {
        let state = input.state();
        match input.next_including_whitespace() {
            Ok(Token::Delim('.')) => match input.next_including_whitespace() {
                Ok(Token::Ident(part)) => {
                    name.push('.');
                    name.push_str(part);
                }
                _ => return invalid(input),
            },
            _ => {
                input.reset(&state);
                return Ok(name);
            }
        }
    }
}

/// Deeper nested style rules are dropped (each level copies its parent's selectors).
const MAX_NESTING_DEPTH: usize = 32;

impl SheetState {
    fn diag(&mut self, line: u32, column: u32, message: String) {
        // Bounded so hostile input cannot grow diagnostics without limit.
        if self.diagnostics.len() < 1000 {
            self.diagnostics.push(Diagnostic {
                line,
                column,
                message,
            });
        }
    }
}

fn parse_declaration_block<'i>(input: &mut Parser<'i>, state: &mut SheetState) -> Vec<Declaration> {
    let mut parser = DeclList {
        state,
        out: Vec::new(),
    };
    let iter = RuleBodyParser::new(input, &mut parser);
    let errors: Vec<_> = iter
        .filter_map(|r| r.err())
        .map(|(_, slice, location)| (location, slice.trim().chars().take(60).collect::<String>()))
        .collect();
    for (location, slice) in errors {
        parser.state.diag(
            location.line + 1,
            location.column,
            format!("dropped: {slice}"),
        );
    }
    parser.out
}

struct DeclList<'s> {
    state: &'s mut SheetState,
    out: Vec<Declaration>,
}

impl<'i> DeclarationParser<'i> for DeclList<'_> {
    type Declaration = ();
    type Error = ();
    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> ParseResult<()> {
        declare(self.state, &mut self.out, &name, input);
        Ok(()) // Errors are already recorded; do not report twice.
    }
}

/// Parses one declaration into `out`, recording a diagnostic when it is dropped.
fn declare<'i>(
    state: &mut SheetState,
    out: &mut Vec<Declaration>,
    name: &CowRcStr<'i>,
    input: &mut Parser<'i>,
) -> bool {
    let location = input.current_source_location();
    match parse_declaration(name, input) {
        Ok(decls) => {
            out.extend(decls);
            true
        }
        Err(kind) => {
            let message = match kind {
                DeclarationError::UnsupportedProperty => format!("unsupported property `{name}`"),
                DeclarationError::UnsupportedValue => format!("unsupported value for `{name}`"),
                DeclarationError::UnknownProperty => format!("unknown property `{name}`"),
                DeclarationError::InvalidValue => format!("invalid value for `{name}`"),
            };
            state.diag(location.line + 1, location.column, message);
            false
        }
    }
}

/// Parses a style rule's block, which may nest style rules and conditional group
/// rules (CSS Nesting). Returns the rule followed by its desugared nested rules;
/// declarations that follow a nested rule form their own rule, keeping source order.
fn parse_style_block<'i>(
    input: &mut Parser<'i>,
    state: &mut SheetState,
    selectors: Vec<Selector>,
    line: u32,
) -> Vec<CssRule> {
    if state.nesting_depth >= MAX_NESTING_DEPTH {
        let location = input.current_source_location();
        while input.next().is_ok() {}
        state.diag(
            location.line + 1,
            location.column,
            "style rules nested too deeply".into(),
        );
        return Vec::new();
    }
    state.nesting_depth += 1;
    let mut body = StyleBody {
        state,
        selectors,
        line,
        declarations: Vec::new(),
        rules: Vec::new(),
        flushed: false,
        failed_declarations: Vec::new(),
    };
    let errors: Vec<_> = RuleBodyParser::new(input, &mut body)
        .filter_map(|r| r.err())
        .map(|(_, slice, location)| (location, slice.trim().chars().take(60).collect::<String>()))
        .collect();
    for (location, slice) in errors {
        if body
            .failed_declarations
            .iter()
            .any(|(start, _)| *start == location)
        {
            continue; // Already reported by `declare`.
        }
        body.state.diag(
            location.line + 1,
            location.column,
            format!("dropped: {slice}"),
        );
    }
    body.flush();
    body.state.nesting_depth -= 1;
    body.rules
}

struct StyleBody<'s> {
    state: &'s mut SheetState,
    selectors: Vec<Selector>,
    line: u32,
    declarations: Vec<Declaration>,
    rules: Vec<CssRule>,
    /// The leading rule has been emitted.
    flushed: bool,
    /// Start and diagnostic count before each declaration that failed to parse.
    /// cssparser then retries it as a nested rule (`a:hover { … }` starts like a
    /// declaration); when that succeeds, its diagnostic is withdrawn.
    failed_declarations: Vec<(SourceLocation, usize)>,
}

impl StyleBody<'_> {
    /// Emits the pending declarations as a rule (the leading rule always, even if empty).
    fn flush(&mut self) {
        if !self.declarations.is_empty() || !self.flushed {
            self.rules.push(CssRule::Style(StyleRule {
                selectors: self.selectors.iter().cloned().map(Arc::new).collect(),
                declarations: std::mem::take(&mut self.declarations).into(),
                line: self.line,
                layer: self.state.layer.clone(),
            }));
        }
        self.flushed = true;
    }
}

impl<'i> DeclarationParser<'i> for StyleBody<'_> {
    type Declaration = ();
    type Error = ();
    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        start: &ParserState,
    ) -> ParseResult<()> {
        let diagnostics = self.state.diagnostics.len();
        if declare(self.state, &mut self.declarations, &name, input) {
            Ok(())
        } else {
            self.failed_declarations
                .push((start.source_location(), diagnostics));
            Err(crate::values::err())
        }
    }
}

impl<'i> QualifiedRuleParser<'i> for StyleBody<'_> {
    type Prelude = Vec<Selector>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> ParseResult<Vec<Selector>> {
        let location = input.current_source_location();
        let selectors = parse_nested_selector_list(input, &self.selectors)?;
        if let Some(&(_, count)) = self
            .failed_declarations
            .iter()
            .find(|(start, _)| *start == location)
        {
            self.state.diagnostics.truncate(count);
        }
        Ok(selectors)
    }

    fn parse_block(
        &mut self,
        selectors: Vec<Selector>,
        start: &ParserState,
        input: &mut Parser<'i>,
    ) -> ParseResult<()> {
        self.flush();
        let line = start.source_location().line + 1;
        let rules = parse_style_block(input, self.state, selectors, line);
        self.rules.extend(rules);
        Ok(())
    }
}

/// Conditional group rules nested in a style rule; their declarations apply to the
/// enclosing rule's selectors.
enum NestedAt {
    Media(MediaQueryList),
    Supports(bool),
    Ignored,
}

impl<'i> AtRuleParser<'i> for StyleBody<'_> {
    type Prelude = NestedAt;
    type AtRule = ();
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> ParseResult<NestedAt> {
        let location = input.current_source_location();
        Ok(match_ignore_ascii_case! { &name,
            "media" => NestedAt::Media(MediaQueryList::parse(input)),
            "supports" => NestedAt::Supports(parse_supports_condition(input)?),
            _ => {
                while input.next().is_ok() {}
                self.state.diag(location.line + 1, location.column, format!("unsupported at-rule @{name}"));
                NestedAt::Ignored
            },
        })
    }

    fn rule_without_block(&mut self, prelude: NestedAt, _start: &ParserState) -> Result<(), ()> {
        match prelude {
            NestedAt::Ignored => Ok(()),
            _ => Err(()),
        }
    }

    fn parse_block(
        &mut self,
        prelude: NestedAt,
        start: &ParserState,
        input: &mut Parser<'i>,
    ) -> ParseResult<()> {
        let line = start.source_location().line + 1;
        let rule = match prelude {
            NestedAt::Media(query) => Some(CssRule::Media {
                query,
                rules: parse_style_block(input, self.state, self.selectors.clone(), line),
            }),
            NestedAt::Supports(matches) => {
                let rules = parse_style_block(input, self.state, self.selectors.clone(), line);
                matches.then_some(CssRule::Supports { rules })
            }
            NestedAt::Ignored => {
                while input.next().is_ok() {}
                None
            }
        };
        self.flush();
        self.rules.extend(rule);
        Ok(())
    }
}

impl<'i> RuleBodyItemParser<'i, (), ()> for StyleBody<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        true
    }
}

impl<'i> AtRuleParser<'i> for DeclList<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}
impl<'i> QualifiedRuleParser<'i> for DeclList<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}
impl<'i> RuleBodyItemParser<'i, (), ()> for DeclList<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

struct TopLevel<'s> {
    state: &'s mut SheetState,
    /// Inside a conditional group rule (where `@import` is invalid).
    nested: bool,
}

enum AtPrelude {
    Container(Arc<ContainerCondition>),
    Import(Import),
    FontFace,
    Keyframes(String),
    Media(MediaQueryList),
    Supports(bool),
    /// `@layer` names (none for an anonymous layer block).
    Layer(Vec<String>),
    Ignored,
}

impl<'i> AtRuleParser<'i> for TopLevel<'_> {
    type Prelude = AtPrelude;
    type AtRule = Option<CssRule>;
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> ParseResult<AtPrelude> {
        let location = input.current_source_location();
        if !name.eq_ignore_ascii_case("import") {
            self.state.past_imports = true;
        }
        Ok(match_ignore_ascii_case! { &name,
            "import" if !self.nested && !self.state.past_imports => {
                let url = input.expect_url_or_string()?.to_string();
                let _ = input.try_parse(|i| i.expect_ident_matching("layer"));
                let _ = input.try_parse(|i| {
                    i.expect_function_matching("layer")?;
                    i.parse_nested_block(|i| -> ParseResult<()> {
                        while i.next().is_ok() {}
                        Ok(())
                    })
                });
                let supported = input
                    .try_parse(|i| {
                        i.expect_function_matching("supports")?;
                        i.parse_nested_block(|i| {
                            // `supports(display: grid)` takes a bare declaration too.
                            i.try_parse(parse_supports_condition)
                                .or_else(|_| parse_supports_declaration(i))
                        })
                    })
                    .unwrap_or(true);
                let media = MediaQueryList::parse(input);
                if supported {
                    AtPrelude::Import(Import { url, media })
                } else {
                    AtPrelude::Ignored
                }
            },
            "media" => AtPrelude::Media(MediaQueryList::parse(input)),
            "container" => {
                // An optional name precedes the condition (`not`/`and`/`or` are not names).
                let name = input
                    .try_parse(|i| {
                        let n = i.expect_ident()?.to_string();
                        if ["not", "and", "or", "none"].iter().any(|k| n.eq_ignore_ascii_case(k)) {
                            Err(crate::values::err())
                        } else {
                            Ok(n)
                        }
                    })
                    .ok();
                AtPrelude::Container(Arc::new(ContainerCondition {
                    name,
                    query: MediaQueryList::parse(input),
                }))
            },
            "font-face" => AtPrelude::FontFace,
            "keyframes" | "-webkit-keyframes" | "-moz-keyframes" => {
                let name = match input.next()? {
                    Token::Ident(n) | Token::QuotedString(n) => n.to_string(),
                    _ => return invalid(input),
                };
                AtPrelude::Keyframes(name)
            },
            "supports" => AtPrelude::Supports(parse_supports_condition(input)?),
            "layer" => {
                let names = if input.is_exhausted() {
                    Vec::new()
                } else {
                    input.parse_comma_separated(parse_layer_name)?
                };
                AtPrelude::Layer(names)
            },
            _ => {
                while input.next().is_ok() {}
                self.state.diag(location.line + 1, location.column, format!("unsupported at-rule @{name}"));
                AtPrelude::Ignored
            },
        })
    }

    fn rule_without_block(
        &mut self,
        prelude: AtPrelude,
        _start: &ParserState,
    ) -> Result<Option<CssRule>, ()> {
        match prelude {
            AtPrelude::Import(import) => {
                self.state.imports.push(import);
                Ok(None)
            }
            AtPrelude::Ignored => Ok(None),
            // `@layer a, b;` fixes the order of layers before their rules appear.
            AtPrelude::Layer(names) if !names.is_empty() => {
                for name in &names {
                    self.state.declare_layer(Some(name));
                }
                Ok(None)
            }
            _ => Err(()),
        }
    }

    fn parse_block(
        &mut self,
        prelude: AtPrelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> ParseResult<Option<CssRule>> {
        match prelude {
            AtPrelude::Media(query) => Ok(Some(CssRule::Media {
                query,
                rules: self.parse_nested_rules(input),
            })),
            AtPrelude::Supports(matches) => {
                let rules = self.parse_nested_rules(input);
                Ok(matches.then_some(CssRule::Supports { rules }))
            }
            AtPrelude::Container(condition) => Ok(Some(CssRule::Container {
                condition,
                rules: self.parse_nested_rules(input),
            })),
            AtPrelude::Layer(names) => {
                if names.len() > 1 {
                    return invalid(input);
                }
                let full = self.state.declare_layer(names.first().map(String::as_str));
                let outer = self.state.layer.replace(full);
                let rules = self.parse_nested_rules(input);
                self.state.layer = outer;
                Ok(Some(CssRule::Supports { rules }))
            }
            AtPrelude::Ignored => {
                while input.next().is_ok() {}
                Ok(None)
            }
            AtPrelude::Keyframes(name) => {
                let frames = parse_keyframe_blocks(input, self.state);
                self.state.keyframes.push(Keyframes { name, frames });
                Ok(None)
            }
            AtPrelude::FontFace => {
                if let Some(rule) = parse_font_face(input) {
                    self.state.font_faces.push(rule);
                }
                while input.next().is_ok() {}
                Ok(None)
            }
            AtPrelude::Import(_) => invalid(input),
        }
    }
}

impl TopLevel<'_> {
    fn parse_nested_rules<'i>(&mut self, input: &mut Parser<'i>) -> Vec<CssRule> {
        let mut nested = TopLevel {
            state: self.state,
            nested: true,
        };
        let mut rules = Vec::new();
        let mut errors = Vec::new();
        for result in StyleSheetParser::new(input, &mut nested) {
            match result {
                Ok(Some(rule)) => rules.push(rule),
                Ok(None) => {}
                Err((_, slice, location)) => {
                    errors.push((location, slice.chars().take(60).collect::<String>()))
                }
            }
        }
        for (location, slice) in errors {
            self.state.diag(
                location.line + 1,
                location.column,
                format!("dropped invalid rule: {}", slice.trim()),
            );
        }
        rules
    }
}

impl<'i> QualifiedRuleParser<'i> for TopLevel<'_> {
    type Prelude = Vec<Selector>;
    type QualifiedRule = Option<CssRule>;
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> ParseResult<Vec<Selector>> {
        self.state.past_imports = true;
        parse_selector_list(input)
    }

    fn parse_block(
        &mut self,
        selectors: Vec<Selector>,
        start: &ParserState,
        input: &mut Parser<'i>,
    ) -> ParseResult<Option<CssRule>> {
        let line = start.source_location().line + 1;
        let mut rules = parse_style_block(input, self.state, selectors, line);
        Ok(Some(if rules.len() == 1 {
            rules.pop().expect("one rule")
        } else {
            CssRule::Supports { rules }
        }))
    }
}

// ---------------------------------------------------------------------------
// @keyframes

/// The keyframe blocks of a `@keyframes` rule; invalid blocks are dropped.
fn parse_keyframe_blocks<'i>(
    input: &mut Parser<'i>,
    state: &mut SheetState,
) -> Vec<(f32, Vec<Declaration>)> {
    struct Frames<'s> {
        state: &'s mut SheetState,
    }
    impl<'i> AtRuleParser<'i> for Frames<'_> {
        type Prelude = ();
        type AtRule = Vec<(f32, Vec<Declaration>)>;
        type Error = ();
    }
    impl<'i> QualifiedRuleParser<'i> for Frames<'_> {
        type Prelude = Vec<f32>;
        type QualifiedRule = Vec<(f32, Vec<Declaration>)>;
        type Error = ();
        fn parse_prelude(&mut self, input: &mut Parser<'i>) -> ParseResult<Vec<f32>> {
            input.parse_comma_separated(|i| match i.next()? {
                Token::Ident(n) if n.eq_ignore_ascii_case("from") => Ok(0.),
                Token::Ident(n) if n.eq_ignore_ascii_case("to") => Ok(1.),
                Token::Percentage { unit_value, .. } if (0. ..=1.).contains(unit_value) => {
                    Ok(*unit_value)
                }
                _ => Err(crate::values::err()),
            })
        }
        fn parse_block(
            &mut self,
            offsets: Vec<f32>,
            _start: &ParserState,
            input: &mut Parser<'i>,
        ) -> ParseResult<Vec<(f32, Vec<Declaration>)>> {
            let declarations = parse_declaration_block(input, self.state);
            Ok(offsets
                .into_iter()
                .map(|o| (o, declarations.clone()))
                .collect())
        }
    }
    let mut frames = Vec::new();
    let mut parser = Frames { state };
    frames.extend(
        StyleSheetParser::new(input, &mut parser)
            .filter_map(Result::ok)
            .flatten(),
    );
    frames
}

// ---------------------------------------------------------------------------
// @supports

/// `CSS.supports(property, value)`: whether `value` is a valid value of
/// `property` (without `!important`).
pub fn supports_declaration(property: &str, value: &str) -> bool {
    let mut parser = Parser::new(value);
    let name = if property.starts_with("--") {
        property.to_owned()
    } else {
        property.to_ascii_lowercase()
    };
    parser
        .parse_entirely(|i| parse_declaration(&name, i).map_err(|_| crate::values::err()))
        .is_ok_and(|declarations| {
            !declarations.is_empty() && !declarations.iter().any(|d| d.important)
        })
}

/// `CSS.supports(conditionText)`: a supports condition, or a bare
/// declaration (as if it were in parentheses).
pub fn supports_condition(text: &str) -> bool {
    if let Ok(result) = Parser::new(text).parse_entirely(parse_supports_condition) {
        return result;
    }
    Parser::new(text)
        .parse_entirely(parse_supports_declaration)
        .unwrap_or(false)
}

fn parse_supports_condition<'i>(input: &mut Parser<'i>) -> ParseResult<bool> {
    if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
        return Ok(!parse_supports_in_parens(input)?);
    }
    let first = parse_supports_in_parens(input)?;
    let mut result = first;
    let mut op: Option<bool> = None; // Some(true) = and, Some(false) = or
    loop {
        let Ok(word) = input.try_parse(|i| i.expect_ident().cloned()) else {
            break;
        };
        let is_and = match_ignore_ascii_case! { &word, "and" => true, "or" => false, _ => return Err(crate::values::err()) };
        if op.is_some_and(|o| o != is_and) {
            return Err(crate::values::err());
        }
        op = Some(is_and);
        let next = parse_supports_in_parens(input)?;
        result = if is_and {
            result && next
        } else {
            result || next
        };
    }
    input.expect_exhausted()?;
    Ok(result)
}

/// A bare `property: value` supports test (as inside `@import … supports()`).
fn parse_supports_declaration<'i>(input: &mut Parser<'i>) -> ParseResult<bool> {
    let name = input.expect_ident()?.clone();
    input.expect_colon()?;
    Ok(parse_declaration(&name, input).is_ok())
}

fn parse_supports_in_parens<'i>(input: &mut Parser<'i>) -> ParseResult<bool> {
    match input.next()?.clone() {
        Token::ParenthesisBlock => input.parse_nested_block(|i| {
            if let Ok(r) = i.try_parse(parse_supports_condition) {
                return Ok(r);
            }
            let name = i.expect_ident()?.clone();
            i.expect_colon()?;
            Ok(parse_declaration(&name, i).is_ok())
        }),
        // selector(), font-tech() and unknown functions evaluate to false.
        Token::Function(name) if name.eq_ignore_ascii_case("selector") => {
            input.parse_nested_block(|i| Ok(crate::selector::parse_selector_list(i).is_ok()))
        }
        Token::Function(_) => input.parse_nested_block(|i| {
            while i.next().is_ok() {}
            Ok(false)
        }),
        _ => Err(crate::values::err()),
    }
}

// ---------------------------------------------------------------------------
// Media queries

/// The environment that media queries and viewport units evaluate against.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Device {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub device_pixel_ratio: f32,
    pub print: bool,
    pub prefers_dark: bool,
    pub prefers_reduced_motion: bool,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            viewport_width: 800.0,
            viewport_height: 600.0,
            device_pixel_ratio: 1.0,
            print: false,
            prefers_dark: false,
            prefers_reduced_motion: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaQueryList(pub Vec<MediaQuery>);

#[derive(Clone, Debug, PartialEq)]
pub struct MediaQuery {
    pub negated: bool,
    /// None means `all`.
    pub media_type: Option<MediaType>,
    pub conditions: Vec<MediaFeature>,
    /// Unparseable queries never match (`not all`).
    pub never: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaType {
    Screen,
    Print,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Range {
    Min,
    Max,
    Exact,
    /// Strict range-syntax comparisons (`>` and `<`).
    Greater,
    Less,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MediaFeature {
    /// Lengths may be `calc()` expressions (without percentages).
    Width(Range, crate::values::LengthPercentage),
    Height(Range, crate::values::LengthPercentage),
    AspectRatio(Range, f32),
    Resolution(Range, f32),
    Orientation(bool),        // true = portrait
    PrefersColorScheme(bool), // true = dark
    PrefersReducedMotion(bool),
    Hover(bool),
    Pointer(bool), // true = fine
    Color,
    Unknown,
    Not(Box<MediaFeature>),
    /// Both hold (a double-ended range such as `(400px <= width < 700px)`).
    Both(Box<MediaFeature>, Box<MediaFeature>),
}

impl MediaQueryList {
    pub fn parse(input: &mut Parser<'_>) -> Self {
        if input.is_exhausted() {
            return Self(Vec::new());
        }
        let list = input.parse_comma_separated_ignoring_errors(|i| {
            Ok::<_, cssparser::ParseError<()>>(i.try_parse(MediaQuery::parse).unwrap_or_else(
                |_| {
                    while i.next().is_ok() {}
                    MediaQuery {
                        negated: false,
                        media_type: None,
                        conditions: Vec::new(),
                        never: true,
                    }
                },
            ))
        });
        Self(list)
    }

    pub fn matches(&self, device: &Device) -> bool {
        self.0.is_empty() || self.0.iter().any(|q| q.matches(device))
    }
}

impl MediaQuery {
    fn parse<'i>(input: &mut Parser<'i>) -> ParseResult<Self> {
        let mut negated = false;
        let mut media_type = None;
        let mut conditions = Vec::new();
        let ident = input.try_parse(|i| i.expect_ident().cloned());
        if let Ok(word) = ident {
            let mut word = word;
            if word.eq_ignore_ascii_case("not") || word.eq_ignore_ascii_case("only") {
                negated = word.eq_ignore_ascii_case("not");
                // `not (feature)` without a type is a condition negation.
                if negated && input.try_parse(|i| i.expect_parenthesis_block()).is_ok() {
                    let feature = input.parse_nested_block(parse_media_feature)?;
                    conditions.push(MediaFeature::Not(Box::new(feature)));
                    negated = false;
                    return Self::finish_conditions(input, negated, media_type, conditions);
                }
                word = input.expect_ident()?.clone();
            }
            media_type = match_ignore_ascii_case! { &word,
                "all" => None,
                "screen" => Some(MediaType::Screen),
                "print" => Some(MediaType::Print),
                "tv" | "projection" | "handheld" | "speech" | "aural" | "braille" | "embossed" | "tty" => Some(MediaType::Other),
                _ => return invalid(input),
            };
            if input.is_exhausted() {
                return Ok(Self {
                    negated,
                    media_type,
                    conditions,
                    never: false,
                });
            }
            input.expect_ident_matching("and")?;
        }
        input.expect_parenthesis_block()?;
        conditions.push(input.parse_nested_block(parse_media_condition_in_parens)?);
        Self::finish_conditions(input, negated, media_type, conditions)
    }

    fn finish_conditions<'i>(
        input: &mut Parser<'i>,
        negated: bool,
        media_type: Option<MediaType>,
        mut conditions: Vec<MediaFeature>,
    ) -> ParseResult<Self> {
        while input.try_parse(|i| i.expect_ident_matching("and")).is_ok() {
            input.expect_parenthesis_block()?;
            conditions.push(input.parse_nested_block(parse_media_condition_in_parens)?);
        }
        input.expect_exhausted()?;
        Ok(Self {
            negated,
            media_type,
            conditions,
            never: false,
        })
    }

    pub fn matches(&self, device: &Device) -> bool {
        if self.never {
            return false;
        }
        let type_ok = match self.media_type {
            None => true,
            Some(MediaType::Screen) => !device.print,
            Some(MediaType::Print) => device.print,
            Some(MediaType::Other) => false,
        };
        let result = type_ok && self.conditions.iter().all(|c| c.matches(device));
        result != self.negated
    }
}

/// Inside `( … )`: either a nested `not (…)` or a feature.
fn parse_media_condition_in_parens<'i>(input: &mut Parser<'i>) -> ParseResult<MediaFeature> {
    if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
        input.expect_parenthesis_block()?;
        let inner = input.parse_nested_block(parse_media_condition_in_parens)?;
        return Ok(MediaFeature::Not(Box::new(inner)));
    }
    parse_media_feature(input)
}

/// A `<length>` or length `calc()` in a media feature.
fn parse_media_length<'i>(input: &mut Parser<'i>) -> ParseResult<crate::values::LengthPercentage> {
    use crate::values::LengthPercentage;
    if let Ok(l) = input.try_parse(|i| parse_length(i, true)) {
        return Ok(LengthPercentage::Length(l));
    }
    match LengthPercentage::parse(input, true)? {
        LengthPercentage::Percent(_) => Err(crate::values::err()),
        other => Ok(other),
    }
}

/// A range-syntax operator: `<`, `<=`, `>`, `>=` or `=`.
fn parse_range_operator<'i>(input: &mut Parser<'i>) -> ParseResult<Range> {
    let range = match input.next()? {
        Token::Delim('=') => return Ok(Range::Exact),
        Token::Delim('>') => Range::Greater,
        Token::Delim('<') => Range::Less,
        _ => return Err(crate::values::err()),
    };
    // `>=` and `<=` are two delimiters with no white space between them.
    let state = input.state();
    if let Ok(Token::Delim('=')) = input.next_including_whitespace() {
        return Ok(if range == Range::Greater {
            Range::Min
        } else {
            Range::Max
        });
    }
    input.reset(&state);
    Ok(range)
}

/// The comparison seen from the feature's side: `600px < width` is `width > 600px`.
fn flip_range(range: Range) -> Range {
    match range {
        Range::Min => Range::Max,
        Range::Max => Range::Min,
        Range::Greater => Range::Less,
        Range::Less => Range::Greater,
        Range::Exact => Range::Exact,
    }
}

fn range_feature(
    name: &str,
    range: Range,
    length: crate::values::LengthPercentage,
) -> MediaFeature {
    match name {
        // Container queries use the logical names too.
        "width" | "inline-size" => MediaFeature::Width(range, length),
        "height" | "block-size" => MediaFeature::Height(range, length),
        _ => MediaFeature::Unknown,
    }
}

fn parse_media_feature<'i>(input: &mut Parser<'i>) -> ParseResult<MediaFeature> {
    // Range syntax with the value first: `(600px < width)`, `(400px <= width < 700px)`.
    if let Ok(feature) = input.try_parse(|i| -> ParseResult<MediaFeature> {
        let low = parse_media_length(i)?;
        let first = flip_range(parse_range_operator(i)?);
        let name = i.expect_ident()?.to_ascii_lowercase();
        let feature = range_feature(&name, first, low);
        if i.is_exhausted() {
            return Ok(feature);
        }
        let second = parse_range_operator(i)?;
        let high = parse_media_length(i)?;
        Ok(MediaFeature::Both(
            Box::new(feature),
            Box::new(range_feature(&name, second, high)),
        ))
    }) {
        return Ok(feature);
    }
    let name = input.expect_ident()?.to_ascii_lowercase();
    if input.is_exhausted() {
        return Ok(match name.as_str() {
            "color" => MediaFeature::Color,
            "hover" => MediaFeature::Hover(true),
            "pointer" => MediaFeature::Pointer(true),
            _ => MediaFeature::Unknown,
        });
    }
    // Range syntax `(width >= 600px)`, for width/height.
    if let Ok(range) = input.try_parse(parse_range_operator) {
        let length = parse_media_length(input)?;
        return Ok(range_feature(&name, range, length));
    }
    input.expect_colon()?;
    let (range, base) = if let Some(b) = name.strip_prefix("min-") {
        (Range::Min, b.to_string())
    } else if let Some(b) = name.strip_prefix("max-") {
        (Range::Max, b.to_string())
    } else {
        (Range::Exact, name.clone())
    };
    let feature = match base.as_str() {
        "width" | "device-width" | "inline-size" => {
            MediaFeature::Width(range, parse_media_length(input)?)
        }
        "height" | "device-height" | "block-size" => {
            MediaFeature::Height(range, parse_media_length(input)?)
        }
        "aspect-ratio" => {
            let w = input.expect_number()?;
            input.expect_delim('/')?;
            let h = input.expect_number()?;
            MediaFeature::AspectRatio(range, if h == 0.0 { f32::INFINITY } else { w / h })
        }
        "resolution" | "-webkit-device-pixel-ratio" => {
            let dppx = match input.next()? {
                Token::Number { value, .. } => *value,
                Token::Dimension { value, unit, .. } => match_ignore_ascii_case! { unit,
                    "dppx" | "x" => *value,
                    "dpi" => *value / 96.0,
                    "dpcm" => *value * 2.54 / 96.0,
                    _ => return Err(crate::values::err()),
                },
                _ => return Err(crate::values::err()),
            };
            MediaFeature::Resolution(range, dppx)
        }
        "orientation" => {
            MediaFeature::Orientation(input.expect_ident()?.eq_ignore_ascii_case("portrait"))
        }
        "prefers-color-scheme" => {
            MediaFeature::PrefersColorScheme(input.expect_ident()?.eq_ignore_ascii_case("dark"))
        }
        "prefers-reduced-motion" => {
            MediaFeature::PrefersReducedMotion(input.expect_ident()?.eq_ignore_ascii_case("reduce"))
        }
        "hover" | "any-hover" => {
            MediaFeature::Hover(input.expect_ident()?.eq_ignore_ascii_case("hover"))
        }
        "pointer" | "any-pointer" => {
            MediaFeature::Pointer(input.expect_ident()?.eq_ignore_ascii_case("fine"))
        }
        _ => {
            while input.next().is_ok() {}
            MediaFeature::Unknown
        }
    };
    input.expect_exhausted()?;
    Ok(feature)
}

impl MediaFeature {
    fn matches(&self, d: &Device) -> bool {
        let lcx = LengthContext {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: d.viewport_width,
            viewport_height: d.viewport_height,
        };
        let cmp = |range: Range, actual: f32, wanted: f32| match range {
            Range::Min => actual >= wanted,
            Range::Max => actual <= wanted,
            Range::Exact => (actual - wanted).abs() < 0.01,
            Range::Greater => actual > wanted,
            Range::Less => actual < wanted,
        };
        match self {
            Self::Width(r, l) => cmp(*r, d.viewport_width, l.compute(&lcx).resolve(0.)),
            Self::Height(r, l) => cmp(*r, d.viewport_height, l.compute(&lcx).resolve(0.)),
            // A NaN height (an inline-size query container) makes these unknown.
            Self::AspectRatio(_, _) | Self::Orientation(_) if d.viewport_height.is_nan() => false,
            Self::AspectRatio(r, v) => cmp(*r, d.viewport_width / d.viewport_height.max(1.0), *v),
            Self::Resolution(r, v) => cmp(*r, d.device_pixel_ratio, *v),
            Self::Orientation(portrait) => (d.viewport_height >= d.viewport_width) == *portrait,
            Self::PrefersColorScheme(dark) => d.prefers_dark == *dark,
            Self::PrefersReducedMotion(reduce) => d.prefers_reduced_motion == *reduce,
            Self::Hover(h) => *h,
            Self::Pointer(fine) => *fine,
            Self::Color => true,
            Self::Unknown => false,
            Self::Not(inner) => !inner.matches(d),
            Self::Both(a, b) => a.matches(d) && b.matches(d),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `split_parse_matches_single_parse` over real sheets: every `.css` file under
    /// `$AERO_CSS_CORPUS` (recursively).
    #[test]
    #[ignore = "needs AERO_CSS_CORPUS"]
    fn split_parse_matches_single_parse_on_corpus() {
        let root = std::env::var_os("AERO_CSS_CORPUS").expect("AERO_CSS_CORPUS");
        let mut dirs = vec![std::path::PathBuf::from(root)];
        let mut checked = 0;
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "css") {
                    let css = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
                    let single = Stylesheet::merge(vec![SheetPart::parse(&css, false)]);
                    for parts in [2, 3, 6, 16] {
                        assert!(
                            Stylesheet::parse_split(&css, parts) == single,
                            "{path:?} {parts}"
                        );
                    }
                    checked += 1;
                }
            }
        }
        assert!(checked > 0);
        eprintln!("{checked} sheets");
    }

    /// Splitting a sheet at top-level rules and parsing the parts in parallel gives the
    /// single parse's rules, lines, columns and diagnostics (in the same order).
    #[test]
    fn split_parse_matches_single_parse() {
        let segments = [
            "a{color:red}\n",
            "/* } { comment */ .b { margin: 1px }\r\n",
            ".c::after { content: \"} {\" ; color: blue }",
            ".d { background: url(x{y}.png) } .e { background: url( 'q}.png' ) }\n",
            "é.f { width: 1px; bogus: 1 }  ",
            "@media (min-width: 10px) { .g { color: green } .h { nope } }\n",
            ".i:is(.j, .k) { x: (}) }\n",
            "]] { } .l { color: red }\n",
            "@font-face { font-family: F; src: url(f.woff2) }\n",
            "@keyframes k { from { opacity: 0 } to { opacity: 1 } }\x0C",
            ".m\\{ { color: red } .n { color: \"bad\n; color: red }\n",
            "@supports (display: grid) { .o { display: grid } }",
            "@unknown foo { } .p { color: rgb(1 2 3) }\r",
            "#q > r ~ s + t { padding: 1px 2px }\n",
            ".u { & .v { color: red } }\n",
            "@container (min-width: 1px) { .w { color: red } }\n",
            "@layer top { .x { color: red } @layer inner { .y { color: blue } } }\n",
            "@layer base, top.inner, third;\n@layer third { .z { margin: 0 } }\n",
        ];
        let mut css = String::from("@import url(a.css);\n@layer base, top;\n");
        for i in 0..40 {
            css.push_str(segments[i % segments.len()]);
            css.push_str(segments[(i * 7) % segments.len()]);
        }
        let single = Stylesheet::merge(vec![SheetPart::parse(&css, false)]);
        assert!(!single.diagnostics.is_empty() && !single.imports.is_empty());
        for parts in 2..=9 {
            let starts = split_top_level(&css, parts).expect("splittable");
            assert!(starts.len() > 1);
            let split = Stylesheet::parse_split(&css, parts);
            assert_eq!(split, single, "{parts} parts");
        }
        // A later `@import`/`@layer` or an unmatched `}` keeps the sheet whole.
        for tail in [
            "@import url(b.css);",
            "@layer { }",
            "@layer /* anonymous */ { }",
            "@\\69mport 'c.css';",
            "}",
        ] {
            let css = format!("{css}{tail}");
            assert!(split_top_level(&css, 4).is_none(), "{tail}");
        }
    }

    fn media(q: &str, device: &Device) -> bool {
        let mut p = Parser::new(q);
        MediaQueryList::parse(&mut p).matches(device)
    }

    #[test]
    fn media_queries() {
        let d = Device {
            viewport_width: 1024.0,
            viewport_height: 768.0,
            ..Device::default()
        };
        assert!(media("", &d));
        assert!(media("screen", &d));
        assert!(!media("print", &d));
        assert!(media("not print", &d));
        assert!(media("screen and (min-width: 1000px)", &d));
        assert!(!media("screen and (max-width: 600px)", &d));
        assert!(media("(max-width: 600px), (orientation: landscape)", &d));
        assert!(media("(width >= 64em)", &d));
        assert!(!media("(width < 600px)", &d));
        assert!(media("not (max-width: 600px)", &d));
        assert!(!media("(prefers-color-scheme: dark)", &d));
        assert!(!media("garbage!!", &d));
        assert!(!media("(unknown-feature: 1)", &d));
    }

    #[test]
    fn error_recovery_and_diagnostics() {
        let sheet = Stylesheet::parse(
            "@charset \"utf-8\";\n@import url(a.css);\np { color: red; colr: blue; width: attr(x px); }\n\
             p:bogus { color: red }\n@font-face { font-family: x }\nh1 { margin: 0 }\n} h2 { margin: 0 }\n@import 'late.css';",
        );
        let styles: Vec<_> = sheet
            .rules
            .iter()
            .filter_map(|r| {
                if let CssRule::Style(s) = r {
                    Some(s)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(styles.len(), 2, "{:?}", sheet.diagnostics);
        assert_eq!(styles[0].declarations.len(), 1);
        assert_eq!(styles[1].declarations.len(), 4);
        let urls: Vec<&str> = sheet.imports.iter().map(|i| i.url.as_str()).collect();
        assert_eq!(urls, ["a.css"]);
        let imports = Stylesheet::parse(
            "@import url(light.css); @import url(dark.css) (prefers-color-scheme: dark); \
             @import 'x.css' layer(base) supports(display: grid) screen; @import 'y.css' supports(foo: bar);",
        );
        let urls: Vec<&str> = imports.imports.iter().map(|i| i.url.as_str()).collect();
        assert_eq!(urls, ["light.css", "dark.css", "x.css"]);
        let device = Device::default();
        let matching: Vec<bool> = imports
            .imports
            .iter()
            .map(|i| i.media.matches(&device))
            .collect();
        assert_eq!(matching, [true, false, true]);
        let messages: Vec<_> = sheet
            .diagnostics
            .iter()
            .map(|d| d.message.as_str())
            .collect();
        assert!(
            messages
                .iter()
                .any(|m| m.contains("unknown property `colr`")),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("unsupported value for `width`"))
        );
        assert_eq!(
            sheet.font_faces.len(),
            0,
            "a @font-face without src is dropped"
        );
        // A stray `}` becomes part of the next prelude and drops that rule, as in browsers.
        assert!(messages.iter().any(|m| m.contains("} h2")));
        assert!(
            !messages.iter().any(|m| m.starts_with("dropped: ")),
            "{messages:?}"
        );
    }

    #[test]
    fn font_face_rules() {
        let sheet = Stylesheet::parse(
            "@font-face { font-family: 'Brand Sans'; src: local(x), url(a.woff2) format('woff2'), url(\"b.ttf\") format(truetype); font-weight: 300 700; font-style: italic; font-display: swap }\n\
             @font-face { font-family: Icons; src: url(icons.woff) }",
        );
        assert_eq!(sheet.font_faces.len(), 2);
        let f = &sheet.font_faces[0];
        assert_eq!(f.family, "Brand Sans");
        assert_eq!(
            f.sources,
            [
                ("a.woff2".to_owned(), Some("woff2".to_owned())),
                ("b.ttf".to_owned(), Some("truetype".to_owned()))
            ]
        );
        assert_eq!(f.weight, (300, 700));
        assert!(f.italic);
        assert_eq!(sheet.font_faces[1].sources[0].0, "icons.woff");
        let sheet = Stylesheet::parse(
            "@font-face { font-family: X; src: url(x.woff2); unicode-range: U+0000-00FF, U+0131, U+4??; }",
        );
        assert_eq!(
            sheet.font_faces[0].unicode_range,
            [(0, 0xFF), (0x131, 0x131), (0x400, 0x4FF)]
        );
    }

    #[test]
    fn supports() {
        let sheet = Stylesheet::parse(
            "@supports (color: red) { a { color: red } }\n\
             @supports not (display: grid) { b { color: red } }\n\
             @supports (display: flex) and (colr: x) { c { color: red } }\n\
             @supports (transform: none) or (color: blue) { d { color: red } }",
        );
        let mut seen = Vec::new();
        sheet.for_each_rule(&Device::default(), |r| seen.push(r.line));
        assert_eq!(seen, [1, 4]);
    }

    #[test]
    fn supports_api() {
        assert!(supports_declaration("display", "grid"));
        assert!(supports_declaration("DISPLAY", "flex"));
        assert!(supports_declaration("--anything", "1px solid"));
        assert!(!supports_declaration("display", "grid !important"));
        assert!(!supports_declaration("colr", "red"));
        assert!(supports_condition(
            "(display: grid) and (not (display: inline-grid-x))"
        ));
        assert!(supports_condition("display: flex"));
        assert!(supports_condition("selector(a > b)"));
        assert!(!supports_condition("(colr: red)"));
        assert!(!supports_condition("display"));
    }

    #[test]
    fn style_attribute() {
        let (decls, diags) =
            parse_style_attribute("color: red; ; bogus; margin: 1px 2px; {x} width: 3px");
        assert_eq!(decls.len(), 5, "{diags:?}");
    }
}
