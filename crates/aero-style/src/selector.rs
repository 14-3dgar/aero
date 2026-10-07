//! Selector parsing, specificity and right-to-left matching.
//!
//! Supported: type/universal, `#id`, `.class`, attribute selectors with all
//! operators and the `i`/`s` flags, the descendant/child/sibling combinators,
//! structural and state pseudo-classes, `:not()`, `:is()`, `:where()`, and
//! `::before`/`::after` (recorded, matched only when styling pseudo-elements).
//! Anything else makes the whole selector list invalid, as CSS requires.
use crate::element::{Element, ElementState};
use crate::values::{ParseResult, invalid};
use cssparser::{CowRcStr, Parser, Token, match_ignore_ascii_case};
use std::cell::{Cell, RefCell};

thread_local! {
    /// Selector lists of the enclosing style rules while nested rules parse; `&`
    /// resolves to the innermost (CSS Nesting §3).
    static NESTING: RefCell<Vec<Vec<Selector>>> = const { RefCell::new(Vec::new()) };
    /// Set when the complex selector being parsed contains `&`.
    static SAW_NESTING: Cell<bool> = const { Cell::new(false) };
}

/// `&`: the parent rule's selector list as `:is()`, or `:root` (`:scope`) at top level.
fn nesting_selector() -> Simple {
    SAW_NESTING.set(true);
    NESTING.with_borrow(|stack| match stack.last() {
        Some(parent) => Simple::Is(parent.clone()),
        None => Simple::Root,
    })
}

/// Parses the selector list of a rule nested in a style rule with `parent` selectors.
/// Selectors without `&` are relative to the parent (`> a` is `& > a`, `a` is `& a`).
pub fn parse_nested_selector_list<'i>(
    input: &mut Parser<'i>,
    parent: &[Selector],
) -> ParseResult<Vec<Selector>> {
    NESTING.with_borrow_mut(|stack| stack.push(parent.to_vec()));
    let result = input.parse_comma_separated(|input| {
        input.skip_whitespace();
        let leading = input.try_parse(parse_leading_combinator).ok();
        SAW_NESTING.set(false);
        let mut selector = parse_complex(input, true)?;
        if leading.is_some() || !SAW_NESTING.get() {
            let leftmost = selector
                .compounds
                .last_mut()
                .expect("selectors are non-empty");
            leftmost.combinator = Some(leading.unwrap_or(Combinator::Descendant));
            selector.compounds.push(Compound {
                simples: vec![Simple::Is(parent.to_vec())],
                combinator: None,
            });
            selector.specificity = selector.specificity.add(max_specificity(parent));
        }
        Ok(selector)
    });
    NESTING.with_borrow_mut(|stack| stack.pop());
    result
}

fn parse_leading_combinator<'i>(input: &mut Parser<'i>) -> ParseResult<Combinator> {
    match input.next()? {
        Token::Delim('>') => Ok(Combinator::Child),
        Token::Delim('+') => Ok(Combinator::NextSibling),
        Token::Delim('~') => Ok(Combinator::SubsequentSibling),
        _ => Err(crate::values::err()),
    }
}

/// Packed (a, b, c) specificity: ids, classes/attributes/pseudo-classes, types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Specificity(pub u32);

impl Specificity {
    pub fn new(a: u32, b: u32, c: u32) -> Self {
        Self(a.min(1023) << 20 | b.min(1023) << 10 | c.min(1023))
    }
    pub fn parts(self) -> (u32, u32, u32) {
        (self.0 >> 20, (self.0 >> 10) & 1023, self.0 & 1023)
    }
    fn add(self, o: Self) -> Self {
        let (a, b, c) = self.parts();
        let (x, y, z) = o.parts();
        Self::new(a + x, b + y, c + z)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    /// Standard pseudo-elements Aero does not render (`::placeholder`, `::selection`,
    /// `::first-line`, `::part()`…). Parsing them keeps the rest of a selector list
    /// valid, as in browsers; rules for them never apply.
    Unrendered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttrOp {
    Exists,
    Equals(String),
    Includes(String),
    DashMatch(String),
    Prefix(String),
    Suffix(String),
    Substring(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Simple {
    Type(String),
    Universal,
    Id(String),
    Class(String),
    Attr {
        name: String,
        op: AttrOp,
        case_insensitive: bool,
    },
    Root,
    Empty,
    /// `:nth-child(an+b)` and friends: (a, b, of_type, from_end)
    Nth {
        a: i32,
        b: i32,
        of_type: bool,
        from_end: bool,
    },
    AnyLink,
    Link,
    Visited,
    State(ElementState),
    Not(Vec<Selector>),
    /// `:is()`; `:where()` is the same with zero specificity.
    Is(Vec<Selector>),
    Where(Vec<Selector>),
    /// `:has()`: relative selectors, each with the combinator that relates its
    /// leftmost compound to the anchor element.
    Has(Vec<(Combinator, Selector)>),
    /// `:lang()` ranges, lowercase (`*` and `*-` ranges are not supported).
    Lang(Vec<String>),
    /// `:read-write` (true) or `:read-only` (false).
    ReadWrite(bool),
    PlaceholderShown,
    /// `:required` (true) or `:optional` (false) form controls.
    Required(bool),
    /// `:defined`: custom elements are never upgraded, so only built-in elements match.
    Defined,
}

/// One compound selector and the combinator that links it to the compound on its left.
#[derive(Clone, Debug, PartialEq)]
pub struct Compound {
    pub simples: Vec<Simple>,
    pub combinator: Option<Combinator>,
}

/// A complex selector stored right-to-left: `compounds[0]` is the subject.
#[derive(Clone, Debug, PartialEq)]
pub struct Selector {
    pub compounds: Vec<Compound>,
    pub pseudo_element: Option<PseudoElement>,
    pub specificity: Specificity,
}

impl Selector {
    /// Whether two elements with the same parent, tag, id and classes can still differ
    /// in matching this selector: its subject tests something else (attributes,
    /// position, state, `:is()`…) or it involves siblings. Style sharing re-checks these.
    pub fn needs_revalidation(&self) -> bool {
        self.compounds.iter().any(|c| {
            matches!(
                c.combinator,
                Some(Combinator::NextSibling | Combinator::SubsequentSibling)
            )
        }) || self.compounds.first().is_some_and(|subject| {
            subject.simples.iter().any(|s| {
                !matches!(
                    s,
                    Simple::Type(_) | Simple::Universal | Simple::Id(_) | Simple::Class(_)
                )
            })
        })
    }
}

pub fn parse_selector_list_str(text: &str) -> Option<Vec<Selector>> {
    let mut parser = Parser::new(text);
    parse_selector_list(&mut parser).ok()
}

pub fn parse_selector_list<'i>(input: &mut Parser<'i>) -> ParseResult<Vec<Selector>> {
    let list = input.parse_comma_separated(|i| parse_complex(i, true))?;
    Ok(list)
}

/// Forgiving selector list for `:is()`/`:where()`: invalid entries are dropped.
fn parse_forgiving_list<'i>(input: &mut Parser<'i>) -> ParseResult<Vec<Selector>> {
    let list = input.parse_comma_separated_ignoring_errors(|i| parse_complex(i, false));
    Ok(list)
}

fn parse_complex<'i>(input: &mut Parser<'i>, allow_pseudo_element: bool) -> ParseResult<Selector> {
    let mut left_to_right: Vec<(Vec<Simple>, Option<Combinator>)> = Vec::new();
    let mut pseudo_element = None;
    let mut pending: Option<Combinator> = None;
    loop {
        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }
        if pseudo_element.is_some() {
            return invalid(input);
        }
        let (simples, pe) = parse_compound(input, allow_pseudo_element)?;
        if simples.is_empty() && pe.is_none() {
            return invalid(input);
        }
        pseudo_element = pe;
        left_to_right.push((simples, pending.take()));
        // Combinator detection: whitespace is significant.
        let state = input.state();
        let mut saw_space = false;
        loop {
            match input.next_including_whitespace() {
                Ok(Token::WhiteSpace(_)) => saw_space = true,
                Ok(Token::Delim('>')) => {
                    pending = Some(Combinator::Child);
                    break;
                }
                Ok(Token::Delim('+')) => {
                    pending = Some(Combinator::NextSibling);
                    break;
                }
                Ok(Token::Delim('~')) => {
                    pending = Some(Combinator::SubsequentSibling);
                    break;
                }
                Ok(_) => {
                    input.reset(&state);
                    if saw_space {
                        pending = Some(Combinator::Descendant);
                    }
                    break;
                }
                Err(_) => break,
            }
        }
        if pending.is_none() && !input.is_exhausted() {
            // Two compounds with nothing between them cannot happen; treat as error.
            return invalid(input);
        }
    }
    if left_to_right.is_empty() || pending.is_some() {
        return invalid(input);
    }
    // Right-to-left: each compound keeps the combinator linking it to its left neighbour.
    let compounds: Vec<Compound> = left_to_right
        .into_iter()
        .rev()
        .map(|(simples, combinator)| Compound {
            simples,
            combinator,
        })
        .collect();
    let mut specificity = compounds
        .iter()
        .flat_map(|c| &c.simples)
        .fold(Specificity::default(), |s, simple| {
            s.add(simple_specificity(simple))
        });
    if pseudo_element.is_some() {
        specificity = specificity.add(Specificity::new(0, 0, 1));
    }
    Ok(Selector {
        compounds,
        pseudo_element,
        specificity,
    })
}

fn max_specificity(list: &[Selector]) -> Specificity {
    list.iter().map(|s| s.specificity).max().unwrap_or_default()
}

fn simple_specificity(simple: &Simple) -> Specificity {
    match simple {
        Simple::Universal | Simple::Where(_) => Specificity::default(),
        Simple::Type(_) => Specificity::new(0, 0, 1),
        Simple::Id(_) => Specificity::new(1, 0, 0),
        Simple::Not(list) | Simple::Is(list) => max_specificity(list),
        Simple::Has(list) => list
            .iter()
            .map(|(_, s)| s.specificity)
            .max()
            .unwrap_or_default(),
        _ => Specificity::new(0, 1, 0),
    }
}

fn parse_compound<'i>(
    input: &mut Parser<'i>,
    allow_pseudo_element: bool,
) -> ParseResult<(Vec<Simple>, Option<PseudoElement>)> {
    let mut simples = Vec::new();
    let mut pseudo_element = None;
    let mut first = true;
    loop {
        let state = input.state();
        let token = match input.next_including_whitespace() {
            Ok(t) => t.clone(),
            Err(_) => break,
        };
        if pseudo_element.is_some() && !matches!(token, Token::Colon) {
            input.reset(&state);
            break;
        }
        match token {
            Token::Ident(ref name) if first => {
                simples.push(Simple::Type(name.to_ascii_lowercase()))
            }
            Token::Delim('*') if first => simples.push(Simple::Universal),
            Token::Delim('&') => simples.push(nesting_selector()),
            Token::IDHash(ref id) => simples.push(Simple::Id(id.to_string())),
            Token::Delim('.') => match input.next_including_whitespace()? {
                Token::Ident(class) => simples.push(Simple::Class(class.to_string())),
                _ => return Err(crate::values::err()),
            },
            Token::SquareBracketBlock => {
                simples.push(input.parse_nested_block(parse_attribute)?);
            }
            Token::Colon => {
                match input.next_including_whitespace()?.clone() {
                    Token::Colon => {
                        let pe = match input.next_including_whitespace()?.clone() {
                            Token::Ident(name) => parse_pseudo_element(&name),
                            Token::Function(name) if is_functional_pseudo_element(&name) => {
                                input.parse_nested_block(|i| -> ParseResult<()> {
                                    while i.next().is_ok() {}
                                    Ok(())
                                })?;
                                Some(PseudoElement::Unrendered)
                            }
                            _ => None,
                        };
                        pseudo_element = Some(pe.ok_or_else(crate::values::err)?);
                        if !allow_pseudo_element {
                            return Err(crate::values::err());
                        }
                    }
                    Token::Ident(name) => {
                        // Legacy single-colon pseudo-elements.
                        if let Some(pe) = match_ignore_ascii_case! { &name,
                            "before" => Some(PseudoElement::Before),
                            "after" => Some(PseudoElement::After),
                            "first-line" | "first-letter" => Some(PseudoElement::Unrendered),
                            _ => None,
                        } {
                            if !allow_pseudo_element {
                                return Err(crate::values::err());
                            }
                            pseudo_element = Some(pe);
                        } else {
                            simples.push(parse_pseudo_class(&name).ok_or_else(crate::values::err)?);
                        }
                    }
                    Token::Function(name) => {
                        let simple =
                            input.parse_nested_block(|i| parse_functional_pseudo(&name, i))?;
                        simples.push(simple);
                    }
                    _ => return Err(crate::values::err()),
                }
            }
            _ => {
                input.reset(&state);
                break;
            }
        }
        first = false;
    }
    Ok((simples, pseudo_element))
}

fn parse_pseudo_element(name: &str) -> Option<PseudoElement> {
    Some(match_ignore_ascii_case! { name,
        "before" => PseudoElement::Before,
        "after" => PseudoElement::After,
        "marker" => PseudoElement::Marker,
        "placeholder" | "selection" | "first-line" | "first-letter" | "backdrop"
        | "file-selector-button" | "target-text" | "spelling-error" | "grammar-error"
        | "details-content" | "cue" | "view-transition" | "search-text" => PseudoElement::Unrendered,
        _ => return None,
    })
}

/// Functional pseudo-elements, which Aero does not render.
fn is_functional_pseudo_element(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "part"
            | "slotted"
            | "highlight"
            | "cue"
            | "view-transition-group"
            | "view-transition-image-pair"
            | "view-transition-old"
            | "view-transition-new"
    )
}

fn parse_pseudo_class(name: &str) -> Option<Simple> {
    let nth = |of_type, from_end| Simple::Nth {
        a: 0,
        b: 1,
        of_type,
        from_end,
    };
    Some(match_ignore_ascii_case! { name,
        "root" => Simple::Root,
        "empty" => Simple::Empty,
        "first-child" => nth(false, false),
        "last-child" => nth(false, true),
        "only-child" => only(false),
        "first-of-type" => nth(true, false),
        "last-of-type" => nth(true, true),
        "only-of-type" => only(true),
        "link" => Simple::Link,
        "any-link" => Simple::AnyLink,
        "visited" => Simple::Visited,
        "hover" => Simple::State(ElementState::HOVER),
        "active" => Simple::State(ElementState::ACTIVE),
        "focus" => Simple::State(ElementState::FOCUS),
        "focus-visible" => Simple::State(ElementState::FOCUS_VISIBLE),
        "focus-within" => Simple::State(ElementState::FOCUS_WITHIN),
        "checked" => Simple::State(ElementState::CHECKED),
        "disabled" => Simple::State(ElementState::DISABLED),
        "enabled" => Simple::State(ElementState::ENABLED),
        "target" => Simple::State(ElementState::TARGET),
        "scope" => Simple::Root,
        "read-write" | "-moz-read-write" => Simple::ReadWrite(true),
        "read-only" | "-moz-read-only" => Simple::ReadWrite(false),
        "placeholder-shown" | "-moz-placeholder-shown" => Simple::PlaceholderShown,
        "required" => Simple::Required(true),
        "optional" => Simple::Required(false),
        "defined" => Simple::Defined,
        "open" => Simple::Attr {
            name: "open".into(),
            op: AttrOp::Exists,
            case_insensitive: false,
        },
        // Form values are not validated and media, popovers and dialogs do not change
        // state, so these have constant answers.
        "valid" | "user-valid" | "in-range" => Simple::Not(Vec::new()),
        "invalid" | "user-invalid" | "out-of-range" | "indeterminate" | "autofill"
        | "-webkit-autofill" | "popover-open" | "modal" | "fullscreen" | "picture-in-picture"
        | "playing" | "paused" | "default" | "blank" => Simple::Is(Vec::new()),
        _ => return None,
    })
}

/// Text controls whose value the user can edit.
fn is_text_control<E: Element>(e: E) -> bool {
    match e.local_name() {
        "textarea" => true,
        "input" => !matches!(
            e.attr("type").map(str::to_ascii_lowercase).as_deref(),
            Some(
                "hidden"
                    | "checkbox"
                    | "radio"
                    | "button"
                    | "submit"
                    | "reset"
                    | "image"
                    | "file"
                    | "color"
                    | "range"
            )
        ),
        _ => false,
    }
}

/// `:only-child` is `:first-child:last-child`, expressed as a nested `:is()` with one compound.
fn only(of_type: bool) -> Simple {
    let compound = Compound {
        simples: vec![
            Simple::Nth {
                a: 0,
                b: 1,
                of_type,
                from_end: false,
            },
            Simple::Nth {
                a: 0,
                b: 1,
                of_type,
                from_end: true,
            },
        ],
        combinator: None,
    };
    Simple::Is(vec![Selector {
        compounds: vec![compound],
        pseudo_element: None,
        specificity: Specificity::new(0, 1, 0),
    }])
}

fn parse_functional_pseudo<'i>(name: &CowRcStr<'i>, input: &mut Parser<'i>) -> ParseResult<Simple> {
    let nth = |input: &mut Parser<'i>, of_type, from_end| -> ParseResult<Simple> {
        let (a, b) = cssparser::parse_nth(input)?;
        Ok(Simple::Nth {
            a,
            b,
            of_type,
            from_end,
        })
    };
    match_ignore_ascii_case! { name,
        "not" => Ok(Simple::Not(input.parse_comma_separated(|i| parse_complex(i, false))?)),
        "is" | "matches" | "-webkit-any" => Ok(Simple::Is(parse_forgiving_list(input)?)),
        "where" => Ok(Simple::Where(parse_forgiving_list(input)?)),
        "has" => Ok(Simple::Has(input.parse_comma_separated(parse_relative)?)),
        "lang" => Ok(Simple::Lang(input.parse_comma_separated(|i| {
            let token = i.next()?.clone();
            match token {
                Token::Ident(v) | Token::QuotedString(v) if !v.is_empty() => {
                    Ok(v.to_ascii_lowercase())
                }
                _ => invalid(i),
            }
        })?)),
        "nth-child" => nth(input, false, false),
        "nth-last-child" => nth(input, false, true),
        "nth-of-type" => nth(input, true, false),
        "nth-last-of-type" => nth(input, true, true),
        _ => invalid(input),
    }
}

/// A relative selector (`> .a`, `+ b`, `.c`) inside `:has()`.
fn parse_relative<'i>(input: &mut Parser<'i>) -> ParseResult<(Combinator, Selector)> {
    input.skip_whitespace();
    let combinator = input
        .try_parse(parse_leading_combinator)
        .unwrap_or(Combinator::Descendant);
    let selector = parse_complex(input, false)?;
    if selector
        .compounds
        .iter()
        .flat_map(|c| &c.simples)
        .any(|s| matches!(s, Simple::Has(_)))
    {
        // `:has()` does not nest.
        return invalid(input);
    }
    Ok((combinator, selector))
}

fn parse_attribute<'i>(input: &mut Parser<'i>) -> ParseResult<Simple> {
    let name = input.expect_ident()?.to_ascii_lowercase();
    let op_token = match input.next() {
        Err(_) => {
            return Ok(Simple::Attr {
                name,
                op: AttrOp::Exists,
                case_insensitive: false,
            });
        }
        Ok(t) => t.clone(),
    };
    let make: fn(String) -> AttrOp = match op_token {
        Token::Delim('=') => AttrOp::Equals,
        Token::IncludeMatch => AttrOp::Includes,
        Token::DashMatch => AttrOp::DashMatch,
        Token::PrefixMatch => AttrOp::Prefix,
        Token::SuffixMatch => AttrOp::Suffix,
        Token::SubstringMatch => AttrOp::Substring,
        _ => return Err(crate::values::err()),
    };
    let value = match input.next()? {
        Token::Ident(v) | Token::QuotedString(v) => v.to_string(),
        _ => return Err(crate::values::err()),
    };
    let case_insensitive = match input.try_parse(|i| i.expect_ident().cloned()) {
        Ok(flag) if flag.eq_ignore_ascii_case("i") => true,
        Ok(flag) if flag.eq_ignore_ascii_case("s") => false,
        Ok(_) => return Err(crate::values::err()),
        Err(_) => false,
    };
    input.expect_exhausted()?;
    Ok(Simple::Attr {
        name,
        op: make(value),
        case_insensitive,
    })
}

/// Context threaded through matching.
#[derive(Clone, Copy, Debug, Default)]
pub struct MatchContext {
    /// Quirks mode makes class and id matching ASCII case-insensitive.
    pub quirks: bool,
}

impl Selector {
    pub fn matches<E: Element>(&self, element: E, cx: &MatchContext) -> bool {
        match_from(&self.compounds, 0, element, None, cx)
    }

    /// The rightmost compound, used for rule indexing.
    pub fn subject(&self) -> &Compound {
        &self.compounds[0]
    }
}

/// Why a complex selector failed to match, which bounds the backtracking of the
/// combinators to its right (the `SelectorMatchingResult` scheme of Servo/Gecko).
/// Without it `.a .b .c` retries every ancestor pairing: quadratic or worse in depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchResult {
    Matched,
    /// The compound failed here; another sibling or ancestor may still match.
    RestartFromClosestLaterSibling,
    /// No element in the current sibling run can match; retry from the closest
    /// descendant combinator's next ancestor.
    RestartFromClosestDescendant,
    /// The walk ran out of elements: no other candidate can succeed either.
    NotMatchedGlobally,
}

/// Matches `compounds[index..]` with `element` as the subject of `compounds[index]`.
/// For a relative selector, `anchor` is the `:has()` element and the combinator
/// that must relate the leftmost compound to it.
fn match_from<E: Element>(
    compounds: &[Compound],
    index: usize,
    element: E,
    anchor: Option<(E, Combinator)>,
    cx: &MatchContext,
) -> bool {
    match_complex(compounds, index, element, anchor, cx) == MatchResult::Matched
}

fn match_complex<E: Element>(
    compounds: &[Compound],
    index: usize,
    element: E,
    anchor: Option<(E, Combinator)>,
    cx: &MatchContext,
) -> MatchResult {
    let compound = &compounds[index];
    if !compound
        .simples
        .iter()
        .all(|s| matches_simple(s, element, cx))
    {
        return MatchResult::RestartFromClosestLaterSibling;
    }
    let Some(combinator) = compound.combinator else {
        return if anchor.is_none_or(|(a, c)| related(element, a, c)) {
            MatchResult::Matched
        } else {
            MatchResult::RestartFromClosestLaterSibling
        };
    };
    let siblings = matches!(
        combinator,
        Combinator::NextSibling | Combinator::SubsequentSibling
    );
    let step = |e: &E| {
        if siblings {
            e.prev_sibling_element()
        } else {
            e.parent_element()
        }
    };
    let mut candidate = step(&element);
    loop {
        let Some(next) = candidate else {
            // Out of siblings, an outer descendant combinator may still find another
            // ancestor; out of ancestors, nothing can.
            return if siblings {
                MatchResult::RestartFromClosestDescendant
            } else {
                MatchResult::NotMatchedGlobally
            };
        };
        let result = match_complex(compounds, index + 1, next, anchor, cx);
        match (result, combinator) {
            (MatchResult::Matched, _) | (MatchResult::NotMatchedGlobally, _) => return result,
            (_, Combinator::NextSibling) => return result,
            (_, Combinator::Child) => return MatchResult::RestartFromClosestDescendant,
            (MatchResult::RestartFromClosestDescendant, Combinator::SubsequentSibling) => {
                return result;
            }
            // Descendant after any local failure, or a later-sibling failure: try the
            // next candidate.
            _ => {}
        }
        candidate = step(&next);
    }
}

/// Whether `element` stands in `combinator` relation to `anchor` (anchor on the left).
fn related<E: Element>(element: E, anchor: E, combinator: Combinator) -> bool {
    let walk = |step: fn(&E) -> Option<E>, once: bool| {
        let mut current = step(&element);
        while let Some(e) = current {
            if e == anchor {
                return true;
            }
            if once {
                return false;
            }
            current = step(&e);
        }
        false
    };
    match combinator {
        Combinator::Child => walk(E::parent_element, true),
        Combinator::Descendant => walk(E::parent_element, false),
        Combinator::NextSibling => walk(E::prev_sibling_element, true),
        Combinator::SubsequentSibling => walk(E::prev_sibling_element, false),
    }
}

/// `:has()`: some element in the anchor's scope matches the relative selector.
fn has_match<E: Element>(
    anchor: E,
    combinator: Combinator,
    selector: &Selector,
    cx: &MatchContext,
) -> bool {
    let test = |e: E| match_from(&selector.compounds, 0, e, Some((anchor, combinator)), cx);
    // Descendants of `root` in tree order, `root` included when `inclusive`.
    fn subtree<E: Element>(root: E, inclusive: bool, test: &impl Fn(E) -> bool) -> bool {
        if inclusive && test(root) {
            return true;
        }
        let mut child = root.first_child_element();
        while let Some(c) = child {
            if subtree(c, true, test) {
                return true;
            }
            child = c.next_sibling_element();
        }
        false
    }
    match combinator {
        Combinator::Child | Combinator::Descendant => subtree(anchor, false, &test),
        Combinator::NextSibling | Combinator::SubsequentSibling => {
            // Later compounds may descend into the siblings (`:has(+ a b)`).
            let descend = selector.compounds.len() > 1;
            let mut sibling = anchor.next_sibling_element();
            while let Some(s) = sibling {
                if if descend {
                    subtree(s, true, &test)
                } else {
                    test(s)
                } {
                    return true;
                }
                if combinator == Combinator::NextSibling && !descend {
                    return false;
                }
                sibling = s.next_sibling_element();
            }
            false
        }
    }
}

fn eq(a: &str, b: &str, ci: bool) -> bool {
    if ci {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn matches_simple<E: Element>(simple: &Simple, e: E, cx: &MatchContext) -> bool {
    match simple {
        Simple::Universal => true,
        Simple::Type(name) => e.local_name().eq_ignore_ascii_case(name),
        Simple::Id(id) => e.id().is_some_and(|v| eq(v, id, cx.quirks)),
        Simple::Class(class) => e.has_class(class, cx.quirks),
        Simple::Attr {
            name,
            op,
            case_insensitive,
        } => {
            let Some(value) = e.attr(name) else {
                return false;
            };
            let ci = *case_insensitive;
            let lower = |s: &str| {
                if ci {
                    s.to_ascii_lowercase()
                } else {
                    s.to_owned()
                }
            };
            match op {
                AttrOp::Exists => true,
                AttrOp::Equals(v) => eq(value, v, ci),
                AttrOp::Includes(v) => {
                    !v.is_empty()
                        && !v.contains(char::is_whitespace)
                        && value.split_ascii_whitespace().any(|w| eq(w, v, ci))
                }
                AttrOp::DashMatch(v) => {
                    eq(value, v, ci)
                        || (value.len() > v.len()
                            && value.as_bytes()[v.len()] == b'-'
                            && eq(&value[..v.len()], v, ci))
                }
                AttrOp::Prefix(v) => !v.is_empty() && lower(value).starts_with(&lower(v)),
                AttrOp::Suffix(v) => !v.is_empty() && lower(value).ends_with(&lower(v)),
                AttrOp::Substring(v) => !v.is_empty() && lower(value).contains(&lower(v)),
            }
        }
        Simple::Root => e.parent_element().is_none() && e.is_document_element(),
        Simple::Empty => e.is_empty(),
        Simple::Nth {
            a,
            b,
            of_type,
            from_end,
        } => {
            let name = e.local_name();
            let mut index = 1i32;
            let mut sibling = if *from_end {
                e.next_sibling_element()
            } else {
                e.prev_sibling_element()
            };
            while let Some(s) = sibling {
                if !*of_type || s.local_name() == name {
                    index += 1;
                }
                sibling = if *from_end {
                    s.next_sibling_element()
                } else {
                    s.prev_sibling_element()
                };
            }
            nth_matches(*a, *b, index)
        }
        Simple::AnyLink | Simple::Link => e.is_link(),
        Simple::Visited => false,
        Simple::State(state) => e.state().contains(*state),
        Simple::Not(list) => !list.iter().any(|s| s.matches(e, cx)),
        Simple::Is(list) | Simple::Where(list) => list.iter().any(|s| s.matches(e, cx)),
        Simple::Has(list) => list.iter().any(|(c, s)| has_match(e, *c, s, cx)),
        Simple::ReadWrite(writable) => {
            let editable = (is_text_control(e)
                && e.attr("readonly").is_none()
                && e.attr("disabled").is_none())
                || e.attr("contenteditable")
                    .is_some_and(|v| v.is_empty() || v.eq_ignore_ascii_case("true"));
            editable == *writable
        }
        Simple::PlaceholderShown => {
            is_text_control(e)
                && e.attr("placeholder").is_some()
                && e.attr("value").is_none_or(str::is_empty)
                && (e.local_name() != "textarea" || e.is_empty())
        }
        Simple::Required(required) => {
            matches!(e.local_name(), "input" | "select" | "textarea")
                && e.attr("required").is_some() == *required
        }
        Simple::Defined => !e.local_name().contains('-'),
        Simple::Lang(ranges) => {
            // The element's language comes from the nearest `lang` attribute.
            let mut current = Some(e);
            let lang = loop {
                let Some(el) = current else { break None };
                if let Some(lang) = el.attr("lang").or_else(|| el.attr("xml:lang")) {
                    break Some(lang.to_ascii_lowercase());
                }
                current = el.parent_element();
            };
            lang.is_some_and(|lang| {
                ranges.iter().any(|range| {
                    lang == *range
                        || (lang.starts_with(range.as_str())
                            && lang.as_bytes().get(range.len()) == Some(&b'-'))
                })
            })
        }
    }
}

fn nth_matches(a: i32, b: i32, index: i32) -> bool {
    if a == 0 {
        index == b
    } else {
        let diff = index - b;
        diff % a == 0 && diff / a >= 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exhaustive backtracking: the reference for [`match_complex`]'s pruning.
    fn naive<E: Element>(compounds: &[Compound], index: usize, e: E, cx: &MatchContext) -> bool {
        let c = &compounds[index];
        if !c.simples.iter().all(|s| matches_simple(s, e, cx)) {
            return false;
        }
        let Some(combinator) = c.combinator else {
            return true;
        };
        let (step, once): (fn(&E) -> Option<E>, bool) = match combinator {
            Combinator::Child => (E::parent_element, true),
            Combinator::Descendant => (E::parent_element, false),
            Combinator::NextSibling => (E::prev_sibling_element, true),
            Combinator::SubsequentSibling => (E::prev_sibling_element, false),
        };
        let mut next = step(&e);
        while let Some(n) = next {
            if naive(compounds, index + 1, n, cx) {
                return true;
            }
            if once {
                break;
            }
            next = step(&n);
        }
        false
    }

    #[test]
    fn pruned_matching_agrees_with_backtracking() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rand = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let cx = MatchContext { quirks: false };
        let classes = [
            ("class", "a"),
            ("class", "b"),
            ("class", "a b"),
            ("class", "c"),
        ];
        let mut checked = 0;
        for _ in 0..60 {
            let mut tree = crate::tests::Tree::new();
            let root = tree.add(None, "html", &[]);
            let mut nodes = vec![root];
            for _ in 0..40 {
                let parent = nodes[rand(nodes.len() as u64) as usize];
                let tag = if rand(2) == 0 { "div" } else { "p" };
                let attrs = [classes[rand(4) as usize]];
                nodes.push(tree.add(Some(parent), tag, &attrs));
            }
            for _ in 0..40 {
                let parts = 2 + rand(4);
                let mut text = String::new();
                for i in 0..parts {
                    if i > 0 {
                        text.push_str([" ", " > ", " + ", " ~ "][rand(4) as usize]);
                    }
                    text.push_str([".a", ".b", ".c", "div", "p", "*"][rand(6) as usize]);
                }
                let selector = &parse_selector_list_str(&text).unwrap()[0];
                for &n in &nodes {
                    let e = tree.el(n);
                    assert_eq!(
                        match_from(&selector.compounds, 0, e, None, &cx),
                        naive(&selector.compounds, 0, e, &cx),
                        "{text} on node {n}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 90_000);
    }

    fn spec(s: &str) -> (u32, u32, u32) {
        parse_selector_list_str(s).unwrap()[0].specificity.parts()
    }

    #[test]
    fn specificity() {
        assert_eq!(spec("*"), (0, 0, 0));
        assert_eq!(spec("li"), (0, 0, 1));
        assert_eq!(spec("ul li"), (0, 0, 2));
        assert_eq!(spec("ul ol+li"), (0, 0, 3));
        assert_eq!(spec("h1 + *[rel=up]"), (0, 1, 1));
        assert_eq!(spec("ul ol li.red"), (0, 1, 3));
        assert_eq!(spec("li.red.level"), (0, 2, 1));
        assert_eq!(spec("#x34y"), (1, 0, 0));
        assert_eq!(spec("#s12:not(FOO)"), (1, 0, 1));
        assert_eq!(spec(":is(#a, .b) p"), (1, 0, 1));
        assert_eq!(spec(":where(#a, .b) p"), (0, 0, 1));
        assert_eq!(spec("p::before"), (0, 0, 2));
        assert_eq!(spec("a:hover"), (0, 1, 1));
    }

    #[test]
    fn invalid_selectors_reject_whole_list() {
        for s in [
            "",
            "a >",
            "> a",
            "a,",
            ".",
            "#",
            "a:unknown",
            "a::foo",
            "a::before b",
            "[x=]",
            "p:not(::before)",
        ] {
            assert!(
                parse_selector_list_str(s).is_none(),
                "{s:?} should be invalid"
            );
        }
        assert!(parse_selector_list_str("a, b:bogus").is_none());
        // Forgiving lists keep valid entries.
        assert!(parse_selector_list_str(":is(a, b:bogus)").is_some());
    }

    #[test]
    fn combinator_structure() {
        let s = &parse_selector_list_str("div > p   span ~ em").unwrap()[0];
        let shape: Vec<_> = s.compounds.iter().map(|c| c.combinator).collect();
        assert_eq!(
            shape,
            [
                Some(Combinator::SubsequentSibling),
                Some(Combinator::Descendant),
                Some(Combinator::Child),
                None
            ]
        );
        let s = &parse_selector_list_str("a>b").unwrap()[0];
        assert_eq!(s.compounds.len(), 2);
    }

    #[test]
    fn nth() {
        assert!(nth_matches(2, 1, 1) && nth_matches(2, 1, 3) && !nth_matches(2, 1, 2));
        assert!(nth_matches(-1, 3, 1) && nth_matches(-1, 3, 3) && !nth_matches(-1, 3, 4));
        assert!(nth_matches(0, 2, 2) && !nth_matches(0, 2, 1));
    }
}
