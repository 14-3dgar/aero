//! Custom properties and `var()` substitution (CSS Variables 1).
use cssparser::{ParseError, Parser, Token};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// Computed custom properties of an element (inherited), with `var()` already substituted.
pub type CustomMap = BTreeMap<Arc<str>, Arc<str>>;

/// Whether the remaining tokens contain a `var()` or `env()` function at any nesting
/// depth (both are substituted at computed-value time).
pub fn contains_var(input: &mut Parser<'_>) -> bool {
    while let Ok(token) = input.next() {
        match token.clone() {
            Token::Function(name)
                if name.eq_ignore_ascii_case("var") || name.eq_ignore_ascii_case("env") =>
            {
                return true;
            }
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock => {
                // Nested blocks must be fully consumed or cssparser reports an error.
                let found = input
                    .parse_nested_block(|i| {
                        let found = contains_var(i);
                        while i.next().is_ok() {}
                        Ok::<_, ParseError<()>>(found)
                    })
                    .unwrap_or(false);
                if found {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Replaces every `var(--name[, fallback])` in `css`. Returns `None` when a
/// reference is invalid and has no fallback (invalid at computed-value time).
pub fn substitute(css: &str, lookup: &mut dyn FnMut(&str) -> Option<Arc<str>>) -> Option<String> {
    let mut parser = Parser::new(css);
    let mut out = String::with_capacity(css.len());
    substitute_block(&mut parser, lookup, &mut out, 0).ok()?;
    Some(out)
}

const MAX_DEPTH: usize = 32;

/// Values of the environment variables a desktop window defines (CSS Environment
/// Variables 1): no display cutouts or on-screen keyboard, so every inset is zero.
/// Others (`titlebar-area-*` outside installed web apps) are undefined, so
/// `env()` uses its fallback.
fn environment_variable(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    let inset = ["safe-area-inset-", "safe-area-max-inset-", "keyboard-inset-"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))?;
    matches!(
        inset,
        "top" | "right" | "bottom" | "left" | "width" | "height"
    )
    .then_some("0px")
}

/// Longest value `var()` substitution may produce. References can multiply
/// (ten variables that each use the previous one ten times expand to 10^10
/// bytes), so a longer result is invalid at computed-value time, as in Chrome.
pub const MAX_SUBSTITUTED_BYTES: usize = 2 << 20;

/// Appends `text` to a substitution result unless that makes it too long.
fn push_bounded(out: &mut String, text: &str) -> Result<(), ParseError<()>> {
    if out.len() + text.len() > MAX_SUBSTITUTED_BYTES {
        return Err(crate::values::err());
    }
    out.push_str(text);
    Ok(())
}

fn substitute_block<'i>(
    input: &mut Parser<'i>,
    lookup: &mut dyn FnMut(&str) -> Option<Arc<str>>,
    out: &mut String,
    depth: usize,
) -> Result<(), ParseError<()>> {
    if depth > MAX_DEPTH {
        return Err(crate::values::err());
    }
    loop {
        let start = input.position();
        let token = match input.next_including_whitespace_and_comments() {
            Ok(t) => t.clone(),
            Err(_) => return Ok(()),
        };
        match token {
            Token::Function(ref name) if name.eq_ignore_ascii_case("var") => {
                let value = input.parse_nested_block(|i| -> Result<String, ParseError<()>> {
                    i.skip_whitespace();
                    let name = i.expect_ident_cloned()?;
                    if !name.starts_with("--") {
                        return Err(crate::values::err());
                    }
                    let found = lookup(&name);
                    i.skip_whitespace();
                    let fallback = if i.try_parse(|i| i.expect_comma()).is_ok() {
                        let fallback_start = i.position();
                        while i.next_including_whitespace_and_comments().is_ok() {}
                        Some(i.slice_from(fallback_start).to_owned())
                    } else {
                        i.expect_exhausted()?;
                        None
                    };
                    match (found, fallback) {
                        (Some(v), _) if v.len() > MAX_SUBSTITUTED_BYTES => {
                            Err(crate::values::err())
                        }
                        (Some(v), _) => Ok(v.to_string()),
                        (None, Some(f)) => {
                            let mut nested = Parser::new(&f);
                            let mut text = String::new();
                            substitute_block(&mut nested, lookup, &mut text, depth + 1)?;
                            Ok(text)
                        }
                        (None, None) => Err(crate::values::err()),
                    }
                })?;
                // Comments keep substituted tokens from merging with their neighbours.
                push_bounded(out, "/**/")?;
                push_bounded(out, value.trim())?;
                push_bounded(out, "/**/")?;
            }
            Token::Function(ref name) if name.eq_ignore_ascii_case("env") => {
                let value = input.parse_nested_block(|i| -> Result<String, ParseError<()>> {
                    i.skip_whitespace();
                    let name = i.expect_ident_cloned()?;
                    // Optional integer indices (for multi-segment displays).
                    while i.try_parse(|i| i.expect_integer()).is_ok() {}
                    i.skip_whitespace();
                    let fallback = if i.try_parse(|i| i.expect_comma()).is_ok() {
                        let fallback_start = i.position();
                        while i.next_including_whitespace_and_comments().is_ok() {}
                        Some(i.slice_from(fallback_start).to_owned())
                    } else {
                        i.expect_exhausted()?;
                        None
                    };
                    match (environment_variable(&name), fallback) {
                        (Some(v), _) => Ok(v.to_owned()),
                        (None, Some(f)) => {
                            let mut nested = Parser::new(&f);
                            let mut text = String::new();
                            substitute_block(&mut nested, lookup, &mut text, depth + 1)?;
                            Ok(text)
                        }
                        (None, None) => Err(crate::values::err()),
                    }
                })?;
                push_bounded(out, "/**/")?;
                push_bounded(out, value.trim())?;
                push_bounded(out, "/**/")?;
            }
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock => {
                push_bounded(out, input.slice_from(start))?;
                let closing = match token {
                    Token::SquareBracketBlock => ']',
                    Token::CurlyBracketBlock => '}',
                    _ => ')',
                };
                input.parse_nested_block(|i| substitute_block(i, lookup, out, depth + 1))?;
                out.push(closing);
            }
            _ => push_bounded(out, input.slice_from(start))?,
        }
    }
}

/// Substitutes `var()` references between custom properties; cycles become invalid.
/// Applies an element's custom property declarations (`None` removes a property)
/// on top of the inherited, already resolved map. Only the declared properties are
/// resolved; inherited values never need re-resolution, since custom properties
/// inherit as computed (substituted) values. Returns the parent map itself when the
/// declarations change nothing.
pub fn apply_custom_declarations(
    parent: Option<&Arc<CustomMap>>,
    declared: &BTreeMap<Arc<str>, Option<Arc<str>>>,
) -> Option<Arc<CustomMap>> {
    // Rules such as `:root * { --a: var(--b) }` declare the same values on every
    // element, usually leaving the inherited map (and so its pointer) unchanged.
    // Memoize on the parent map's identity and the declared values' identities.
    // Entries keep their parent map and declared values alive, so those addresses
    // cannot be reused for other values while the entry exists.
    type Declared = BTreeMap<Arc<str>, Option<Arc<str>>>;
    type Key = (usize, Vec<(usize, usize)>);
    type Memo = crate::FxHashMap<Key, (Option<Arc<CustomMap>>, Declared, Option<Arc<CustomMap>>)>;
    thread_local! {
        static MEMO: std::cell::RefCell<Memo> = std::cell::RefCell::new(Memo::default());
    }
    let address = |s: &Arc<str>| Arc::as_ptr(s) as *const u8 as usize;
    let key: Key = (
        parent.map_or(0, |p| Arc::as_ptr(p) as usize),
        declared
            .iter()
            .map(|(k, v)| (address(k), v.as_ref().map_or(0, address)))
            .collect(),
    );
    if let Some(result) = MEMO.with_borrow(|m| m.get(&key).map(|(_, _, r)| r.clone())) {
        return result;
    }
    let result = apply_uncached(parent, declared);
    MEMO.with_borrow_mut(|m| {
        if m.len() >= 256 {
            m.clear();
        }
        m.insert(key, (parent.cloned(), declared.clone(), result.clone()));
    });
    result
}

fn apply_uncached(
    parent: Option<&Arc<CustomMap>>,
    declared: &BTreeMap<Arc<str>, Option<Arc<str>>>,
) -> Option<Arc<CustomMap>> {
    fn resolve(
        name: &str,
        parent: Option<&CustomMap>,
        declared: &BTreeMap<Arc<str>, Option<Arc<str>>>,
        done: &mut HashMap<Arc<str>, Option<Arc<str>>>,
        visiting: &mut HashSet<Arc<str>>,
    ) -> Option<Arc<str>> {
        let Some((key, value)) = declared.get_key_value(name) else {
            return parent.and_then(|p| p.get(name).cloned());
        };
        let value = value.as_ref()?;
        if !value.contains("var(") && !value.contains("env(") {
            return Some(value.clone());
        }
        if let Some(result) = done.get(name) {
            return result.clone();
        }
        if !visiting.insert(key.clone()) {
            return None;
        }
        let result =
            substitute(value, &mut |n| resolve(n, parent, declared, done, visiting)).map(Arc::from);
        visiting.remove(key);
        done.insert(key.clone(), result.clone());
        result
    }
    let parent_map = parent.map(|p| p.as_ref());
    let mut done = HashMap::new();
    let mut visiting = HashSet::new();
    let resolved: Vec<(Arc<str>, Option<Arc<str>>)> = declared
        .keys()
        .map(|name| {
            let value = resolve(name, parent_map, declared, &mut done, &mut visiting);
            (name.clone(), value)
        })
        .filter(|(name, value)| parent_map.and_then(|p| p.get(name)) != value.as_ref())
        .collect();
    if resolved.is_empty() {
        return parent.cloned();
    }
    let mut map = parent_map.cloned().unwrap_or_default();
    for (name, value) in resolved {
        match value {
            Some(v) => map.insert(name, v),
            None => map.remove(&name),
        };
    }
    (!map.is_empty()).then(|| Arc::new(map))
}

pub fn resolve_custom_properties(raw: &CustomMap) -> CustomMap {
    fn resolve(
        name: &str,
        raw: &CustomMap,
        done: &mut HashMap<Arc<str>, Option<Arc<str>>>,
        visiting: &mut HashSet<Arc<str>>,
    ) -> Option<Arc<str>> {
        if let Some(result) = done.get(name) {
            return result.clone();
        }
        let (key, value) = raw.get_key_value(name)?;
        if !value.contains("var(") && !value.contains("env(") {
            return Some(value.clone());
        }
        if !visiting.insert(key.clone()) {
            return None;
        }
        let result = substitute(value, &mut |n| resolve(n, raw, done, visiting)).map(Arc::from);
        visiting.remove(key);
        done.insert(key.clone(), result.clone());
        result
    }
    let mut done = HashMap::new();
    let mut visiting = HashSet::new();
    raw.keys()
        .filter_map(|name| resolve(name, raw, &mut done, &mut visiting).map(|v| (name.clone(), v)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> CustomMap {
        pairs
            .iter()
            .map(|(k, v)| (Arc::from(*k), Arc::from(*v)))
            .collect()
    }

    #[test]
    fn declarations_resolve_against_inherited_values() {
        let parent = Arc::new(map(&[("--b", "1"), ("--c", "x")]));
        let declared = |pairs: &[(&str, Option<&str>)]| -> BTreeMap<Arc<str>, Option<Arc<str>>> {
            pairs
                .iter()
                .map(|(k, v)| (Arc::from(*k), v.map(Arc::from)))
                .collect()
        };
        // `--a` sees the local `--b`; `--c` is removed; cycles are invalid.
        let d = declared(&[
            ("--a", Some("var(--b) var(--c, 0)")),
            ("--b", Some("2")),
            ("--c", None),
            ("--x", Some("var(--y)")),
            ("--y", Some("var(--x)")),
        ]);
        let out = apply_custom_declarations(Some(&parent), &d).unwrap();
        assert_eq!(
            out.get("--a").map(|v| v.replace("/**/", "")),
            Some("2 0".into())
        );
        assert_eq!(out.get("--b").map(|v| &**v), Some("2"));
        assert!(!out.contains_key("--c") && !out.contains_key("--x"));
        // Unchanged values return the parent map itself, also when memoized.
        let same = declared(&[("--b", Some("1"))]);
        for _ in 0..2 {
            let out = apply_custom_declarations(Some(&parent), &same).unwrap();
            assert!(Arc::ptr_eq(&out, &parent));
        }
    }

    #[test]
    fn env_substitutes_insets_and_falls_back_for_unknown_names() {
        let mut none = |_: &str| None;
        let out = substitute("max(22px, env(safe-area-inset-left))", &mut none).unwrap();
        assert!(out.contains("0px"), "{out}");
        let out = substitute("env(titlebar-area-x, 7px)", &mut none).unwrap();
        assert!(out.contains("7px"), "{out}");
        assert!(substitute("env(titlebar-area-x)", &mut none).is_none());
        let mut inner = |n: &str| (n == "--pad").then(|| Arc::from("env(safe-area-inset-top)"));
        let out = substitute("var(--missing, env(SAFE-AREA-INSET-RIGHT, 9px))", &mut inner).unwrap();
        assert!(out.contains("0px"), "{out}");
        assert!(contains_var(&mut Parser::new("calc(1px + env(safe-area-inset-top))")));
    }

    #[test]
    fn detects_nested_var() {
        assert!(contains_var(&mut Parser::new(
            "calc(var(--unit) * 10 + 50px)"
        )));
        assert!(contains_var(&mut Parser::new(
            "1px solid rgb(0 0 var(--b))"
        )));
        assert!(!contains_var(&mut Parser::new("calc(1px + 2px) varx(--a)")));
    }

    #[test]
    fn substitution_and_fallbacks() {
        let m = map(&[("--a", "10px"), ("--color", "red")]);
        let mut lookup = |n: &str| m.get(n).cloned();
        assert_eq!(substitute("var(--a)", &mut lookup).unwrap(), "/**/10px/**/");
        assert_eq!(
            substitute(
                "calc(var(--a) * 2) var(--missing, var(--color))",
                &mut lookup
            )
            .unwrap(),
            "calc(/**/10px/**/ * 2) /**//**/red/**//**/"
        );
        assert!(substitute("var(--missing)", &mut lookup).is_none());
        assert_eq!(
            substitute("var(--missing,)", &mut lookup).unwrap(),
            "/**//**/"
        );
    }

    #[test]
    fn custom_property_references_and_cycles() {
        let m = map(&[
            ("--a", "var(--b) 1px"),
            ("--b", "2px"),
            ("--x", "var(--y)"),
            ("--y", "var(--x)"),
        ]);
        let r = resolve_custom_properties(&m);
        assert_eq!(&*r["--a"], "/**/2px/**/ 1px");
        assert!(!r.contains_key("--x") && !r.contains_key("--y"));
    }
}
