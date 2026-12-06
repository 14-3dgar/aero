//! A fast path for the HTML fragment parsing algorithm (innerHTML, DOMParser
//! bodies) on the simple markup that script generates: well-nested elements
//! from an allowlist whose tree construction in "in body" needs nothing beyond
//! inserting and popping, quoted or plain attributes, a few character
//! references and plain comments. Anything else (an end tag that does not close
//! the current element, implied end tags, raw text elements, tables, forms,
//! foreign content, carriage returns, unknown references, ...) returns `None`
//! and the caller runs html5ever, so the result is always what the full
//! algorithm builds. Blink has the same idea (HTMLDocumentParserFastPath).
use crate::dom::{Document, Element, NodeId, NodeKind};
use html5ever::{Attribute, LocalName, QualName, ns, tendril::StrTendril};

/// Context elements whose fragment parse starts "in body" with the data state.
pub(super) fn context_allowed(local: &str) -> bool {
    matches!(
        local,
        "body"
            | "div"
            | "span"
            | "p"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dd"
            | "dt"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "nav"
            | "main"
            | "label"
            | "a"
            | "b"
            | "i"
            | "em"
            | "strong"
            | "small"
            | "button"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "figure"
            | "figcaption"
            | "details"
            | "summary"
            | "address"
            | "center"
    ) || custom_name(local)
}

/// A valid custom element name made of lowercase ASCII (any other start tag).
fn custom_name(local: &str) -> bool {
    let b = local.as_bytes();
    b.first().is_some_and(u8::is_ascii_lowercase)
        && b.contains(&b'-')
        && b.iter().all(|&c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'.' | b'_')
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Any other start tag: insert, nothing else.
    Plain,
    /// Formatting elements: in the list of active formatting elements, which
    /// stays in step with the stack while every end tag closes the current node.
    Formatting,
    /// Closes a `p` in button scope first.
    Block,
    Heading,
    /// `li`, `dd`, `dt`: close an open item first.
    Item,
    Button,
    Void,
    /// `hr`: void that closes a `p`.
    VoidBlock,
}

fn kind(name: &str) -> Option<Kind> {
    use Kind::*;
    Some(match name {
        "span" | "abbr" | "bdi" | "bdo" | "cite" | "data" | "dfn" | "kbd" | "mark" | "q"
        | "samp" | "sub" | "sup" | "time" | "var" | "ins" | "del" | "label" => Plain,
        "a" | "b" | "big" | "code" | "em" | "font" | "i" | "nobr" | "s" | "small" | "strike"
        | "strong" | "tt" | "u" => Formatting,
        "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dir" | "div"
        | "dl" | "figcaption" | "figure" | "footer" | "header" | "hgroup" | "main" | "menu"
        | "nav" | "ol" | "p" | "section" | "summary" | "ul" => Block,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Heading,
        "li" | "dd" | "dt" => Item,
        "button" => Button,
        "br" | "img" | "wbr" | "input" | "area" => Void,
        "hr" => VoidBlock,
        _ if custom_name(name) => Plain,
        _ => return None,
    })
}

/// HTML's "special" category, among the names the fast path can have open
/// (the `li`/`dd`/`dt` start tag walk stops at them).
fn special(name: &str) -> bool {
    matches!(
        kind(name),
        Some(Kind::Block | Kind::Heading | Kind::Item | Kind::Button)
    )
}

struct Builder<'t> {
    text: &'t str,
    pos: usize,
    plan: Plan,
    /// Open elements by plan index (the fragment's own; the context element is
    /// not on the stack).
    stack: Vec<(u32, LocalName)>,
    line: u32,
    /// Pending text of the current run, with references decoded.
    pending: String,
}

/// Parsed nodes in tree order with the plan index of their parent
/// ([`CONTAINER`] for the fragment or body itself).
pub(crate) type Plan = Vec<(NodeKind, u32)>;
pub(crate) const CONTAINER: u32 = u32::MAX;

const MAX_DEPTH: usize = 500;

/// Parses `text` as the children of a fragment (the context element allowed by
/// [`context_allowed`], no form element pointer), or `None` to use html5ever.
pub(super) fn fragment_plan(text: &str) -> Option<Plan> {
    Builder::new(text).run()
}

/// Creates `plan`'s nodes in `doc` under `container`.
pub(crate) fn build(doc: &mut Document, container: NodeId, plan: Plan) -> Result<(), String> {
    build_into(doc, container, plan, false)
}

/// `build`; `new_document`: `container` belongs to a document the caller just
/// created (DOMParser), which nothing observes or connects yet.
pub(crate) fn build_into(
    doc: &mut Document,
    container: NodeId,
    plan: Plan,
    new_document: bool,
) -> Result<(), String> {
    let mut nodes = Vec::with_capacity(plan.len());
    // Below a parentless fragment (or in a new document) nothing is
    // connected, observed or in a shadow tree, so nested nodes skip the
    // general insertion steps.
    let fresh = new_document
        || (doc
            .get(container)
            .is_some_and(|node| matches!(node.kind, NodeKind::Fragment) && node.parent.is_none())
            && doc.shadow_data(container).is_none()
            && !doc.observers.observes(container));
    for (kind, parent) in plan {
        let id = doc.create(kind);
        if parent == CONTAINER {
            doc.append(container, id)?;
        } else if fresh {
            #[cfg(feature = "script")]
            doc.append_built(nodes[parent as usize], id);
            #[cfg(not(feature = "script"))]
            doc.append(nodes[parent as usize], id)?;
        } else {
            doc.append(nodes[parent as usize], id)?;
        }
        nodes.push(id);
    }
    Ok(())
}

/// [`fragment_plan`] built into a new arena.
#[cfg(test)]
fn parse_fragment(
    text: &str,
    quirks: html5ever::interface::QuirksMode,
) -> Option<(Document, NodeId)> {
    let plan = fragment_plan(text)?;
    let mut doc = Document::new();
    doc.quirks = quirks;
    let fragment = doc.create(NodeKind::Fragment);
    build(&mut doc, fragment, plan).ok()?;
    Some((doc, fragment))
}

/// Parses `text` as a whole document without a doctype (DOMParser,
/// createHTMLDocument): quirks mode, `html` with an empty `head` and a `body`
/// holding the content, which the plan holds. Leading whitespace is dropped (the
/// modes before "in body" ignore it); a leading comment or doctype declines.
pub(super) fn document_plan(text: &str) -> Option<Plan> {
    let content = text.trim_start_matches([' ', '\t', '\n', '\x0c']);
    if content.starts_with("<!") {
        return None;
    }
    let mut builder = Builder::new(content);
    builder.line = 1 + text[..text.len() - content.len()]
        .bytes()
        .filter(|&c| c == b'\n')
        .count() as u32;
    builder.run()
}

/// The arena [`document_plan`] stands for; returns it and its `body`.
pub(crate) fn document_shell() -> (Document, NodeId) {
    let mut doc = Document::new();
    doc.quirks = html5ever::interface::QuirksMode::Quirks;
    let html = doc.create(html_element(LocalName::from("html"), Vec::new(), 1));
    let head = doc.create(html_element(LocalName::from("head"), Vec::new(), 1));
    let body = doc.create(html_element(LocalName::from("body"), Vec::new(), 1));
    let root = doc.root;
    doc.append(root, html).expect("new arena");
    doc.append(html, head).expect("new arena");
    doc.append(html, body).expect("new arena");
    (doc, body)
}

/// [`document_plan`] built into a new arena.
pub(super) fn parse_document(text: &str) -> Option<Document> {
    let plan = document_plan(text)?;
    let (mut doc, body) = document_shell();
    build(&mut doc, body, plan).ok()?;
    Some(doc)
}

fn html_element(name: LocalName, attrs: Vec<Attribute>, line: u32) -> NodeKind {
    NodeKind::Element(Element {
        #[cfg(feature = "script")]
        inline_style: None,
        #[cfg(feature = "script")]
        script: crate::script::loading::ScriptFlags::parser(line),
        #[cfg(feature = "script")]
        parser_stylesheet: false,
        #[cfg(feature = "script")]
        stylesheet_disabled: false,
        name: QualName::new(None, ns!(html), name),
        attrs,
        template: None,
        mathml_integration: false,
        control: None,
    })
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\x0c')
}

impl<'t> Builder<'t> {
    fn new(text: &'t str) -> Self {
        Builder {
            text,
            pos: 0,
            plan: Vec::new(),
            stack: Vec::new(),
            line: 1,
            pending: String::new(),
        }
    }

    fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    fn run(mut self) -> Option<Plan> {
        while self.pos < self.text.len() {
            let b = self.bytes()[self.pos];
            match b {
                b'<' => {
                    self.flush_text()?;
                    match self.bytes().get(self.pos + 1).copied() {
                        Some(c) if c.is_ascii_alphabetic() => self.start_tag()?,
                        Some(b'/') => self.end_tag()?,
                        Some(b'!') => self.comment()?,
                        _ => return None,
                    }
                }
                _ => self.text_run()?,
            }
        }
        self.flush_text()?;
        Some(self.plan)
    }

    fn text_run(&mut self) -> Option<()> {
        let bytes = self.text.as_bytes();
        let mut run = self.pos;
        loop {
            // The run up to the next tag or character reference, searched
            // with SIMD; carriage returns and NULs decline the fast path.
            let end = memchr::memchr2(b'<', b'&', &bytes[run..]).map_or(bytes.len(), |n| run + n);
            let chunk = &bytes[run..end];
            if memchr::memchr2(b'\r', 0, chunk).is_some() {
                return None;
            }
            self.line += memchr::memchr_iter(b'\n', chunk).count() as u32;
            self.pending.push_str(&self.text[run..end]);
            if end < bytes.len() && bytes[end] == b'&' {
                let (ch, len) = reference(&self.text[end..])?;
                self.pending.push(ch);
                run = end + len;
                continue;
            }
            self.pos = end;
            return Some(());
        }
    }

    fn flush_text(&mut self) -> Option<()> {
        if self.pending.is_empty() {
            return Some(());
        }
        let text = std::mem::take(&mut self.pending);
        self.append(NodeKind::Text(text)).map(drop)
    }

    fn append(&mut self, kind: NodeKind) -> Option<u32> {
        if self.plan.len() + 1 >= super::MAX_NODES {
            return None;
        }
        let parent = self.stack.last().map_or(CONTAINER, |(index, _)| *index);
        self.plan.push((kind, parent));
        Some(self.plan.len() as u32 - 1)
    }

    fn open(&self, name: &str) -> bool {
        self.stack.iter().any(|(_, n)| &**n == name)
    }

    fn start_tag(&mut self) -> Option<()> {
        let bytes = self.text.as_bytes();
        let start = self.pos + 1;
        let mut i = start;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            i += 1;
        }
        let raw = &self.text[start..i];
        let lower;
        let name = if raw.bytes().any(|c| c.is_ascii_uppercase()) {
            lower = raw.to_ascii_lowercase();
            &*lower
        } else {
            raw
        };
        let kind = kind(name)?;
        self.pos = i;
        let (attrs, self_closing) = self.attributes()?;
        let void = matches!(kind, Kind::Void | Kind::VoidBlock);
        if self_closing && !void {
            return None;
        }
        // The tree construction steps the fast path relies on (see `Kind`).
        let p_open = self.open("p");
        match kind {
            Kind::Plain | Kind::Void => {}
            Kind::Formatting => {
                if matches!(name, "a" | "nobr") && self.open(name) {
                    return None;
                }
            }
            Kind::Block | Kind::VoidBlock => {
                if p_open {
                    return None;
                }
            }
            Kind::Heading => {
                if p_open
                    || self.stack.last().is_some_and(|(_, n)| {
                        matches!(&**n, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
                    })
                {
                    return None;
                }
            }
            Kind::Item => {
                if p_open {
                    return None;
                }
                let closes: &[&str] = if name == "li" { &["li"] } else { &["dd", "dt"] };
                for (_, open) in self.stack.iter().rev() {
                    if closes.contains(&&**open) {
                        return None;
                    }
                    if special(open) && !matches!(&**open, "address" | "div" | "p") {
                        break;
                    }
                }
            }
            Kind::Button => {
                if self.open("button") {
                    return None;
                }
            }
        }
        if self.stack.len() >= MAX_DEPTH {
            return None;
        }
        let local = LocalName::from(name);
        let id = self.append(html_element(local.clone(), attrs, self.line))?;
        if !void {
            self.stack.push((id, local));
        }
        Some(())
    }

    /// Attributes up to and including the tag's `>`; whether it ended in `/>`.
    fn attributes(&mut self) -> Option<(Vec<Attribute>, bool)> {
        let mut attrs: Vec<Attribute> = Vec::new();
        let mut after_quoted = false;
        loop {
            let bytes = self.text.as_bytes();
            let mut i = self.pos;
            let had_space = i < bytes.len() && is_space(bytes[i]);
            while i < bytes.len() && is_space(bytes[i]) {
                if bytes[i] == b'\n' {
                    self.line += 1;
                }
                i += 1;
            }
            match bytes.get(i).copied()? {
                b'>' => {
                    self.pos = i + 1;
                    return Some((attrs, false));
                }
                b'/' => {
                    if bytes.get(i + 1) != Some(&b'>') {
                        return None;
                    }
                    self.pos = i + 2;
                    return Some((attrs, true));
                }
                // HTML5 "after attribute value (quoted)" state reconsumes a
                // missing-whitespace attribute start directly.
                _ if !had_space && !after_quoted => return None,
                _ => {}
            }
            after_quoted = false;
            let name_start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'-' | b'_' | b':' | b'.'))
            {
                i += 1;
            }
            if i == name_start {
                return None;
            }
            let raw = &self.text[name_start..i];
            let name: std::borrow::Cow<'_, str> = if raw.bytes().any(|c| c.is_ascii_uppercase()) {
                raw.to_ascii_lowercase().into()
            } else {
                raw.into()
            };
            let mut value = StrTendril::new();
            if bytes.get(i) == Some(&b'=') {
                i += 1;
                match bytes.get(i).copied()? {
                    q @ (b'"' | b'\'') => {
                        i += 1;
                        let mut run = i;
                        // Owned only once a character reference is replaced.
                        let mut decoded: Option<String> = None;
                        loop {
                            let end = i + memchr::memchr2(q, b'&', &bytes[i..])?;
                            let chunk = &bytes[i..end];
                            if memchr::memchr2(b'\r', 0, chunk).is_some() {
                                return None;
                            }
                            self.line += memchr::memchr_iter(b'\n', chunk).count() as u32;
                            if bytes[end] == b'&' {
                                let text = decoded.get_or_insert_with(String::new);
                                text.push_str(&self.text[run..end]);
                                let (ch, len) = reference(&self.text[end..])?;
                                text.push(ch);
                                i = end + len;
                                run = i;
                                continue;
                            }
                            value = match decoded {
                                Some(mut text) => {
                                    text.push_str(&self.text[run..end]);
                                    StrTendril::from(text)
                                }
                                None => StrTendril::from_slice(&self.text[run..end]),
                            };
                            i = end + 1;
                            after_quoted = true;
                            break;
                        }
                    }
                    _ => {
                        let run = i;
                        while i < bytes.len()
                            && (bytes[i].is_ascii_alphanumeric()
                                || matches!(
                                    bytes[i],
                                    b'-' | b'_'
                                        | b'.'
                                        | b':'
                                        | b'/'
                                        | b'#'
                                        | b'%'
                                        | b','
                                        | b'+'
                                        | b'('
                                        | b')'
                                        | b';'
                                        | b'!'
                                        | b'?'
                                        | b'@'
                                        | b'$'
                                        | b'*'
                                        | b'~'
                                        | b'^'
                                        | b'|'
                                        | b'['
                                        | b']'
                                        | b'{'
                                        | b'}'
                                ))
                        {
                            i += 1;
                        }
                        if i == run {
                            return None;
                        }
                        value = StrTendril::from_slice(&self.text[run..i]);
                        // An unquoted value ends at whitespace or `>` only.
                        if !bytes.get(i).is_some_and(|&c| is_space(c) || c == b'>') {
                            return None;
                        }
                    }
                }
            } else if !bytes
                .get(i)
                .is_some_and(|&c| is_space(c) || matches!(c, b'>' | b'/'))
            {
                return None;
            }
            self.pos = i;
            // The first of duplicate attributes wins.
            let local = LocalName::from(&*name);
            if !attrs.iter().any(|a| a.name.local == local) {
                attrs.push(Attribute {
                    name: QualName::new(None, ns!(), local),
                    value,
                });
            }
        }
    }

    fn end_tag(&mut self) -> Option<()> {
        let bytes = self.text.as_bytes();
        let start = self.pos + 2;
        let mut i = start;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            i += 1;
        }
        let name = &self.text[start..i];
        while i < bytes.len() && is_space(bytes[i]) {
            if bytes[i] == b'\n' {
                self.line += 1;
            }
            i += 1;
        }
        if bytes.get(i) != Some(&b'>') {
            return None;
        }
        let (_, current) = self.stack.last()?;
        if !(**current).eq_ignore_ascii_case(name) {
            return None;
        }
        self.stack.pop();
        self.pos = i + 1;
        Some(())
    }

    fn comment(&mut self) -> Option<()> {
        let rest = &self.text[self.pos..];
        let body = rest.strip_prefix("<!--")?;
        let end = body.find("-->")?;
        let data = &body[..end];
        if data.starts_with('>')
            || data.starts_with("->")
            || data.ends_with('-')
            || data.contains("--")
            || data.contains("<!")
            || data.bytes().any(|c| matches!(c, b'\r' | 0))
        {
            return None;
        }
        self.line += data.bytes().filter(|&c| c == b'\n').count() as u32;
        self.append(NodeKind::Comment(data.to_owned()))?;
        self.pos += 4 + end + 3;
        Some(())
    }
}

/// A character reference at the start of `text` (which starts with `&`) that
/// decodes the same in text and in attribute values, or a lone `&`, with its
/// length.
fn reference(text: &str) -> Option<(char, usize)> {
    // Not a reference at all: the `&` stands for itself.
    if !text
        .as_bytes()
        .get(1)
        .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'#')
    {
        return Some(('&', 1));
    }
    let end = text.bytes().skip(1).take(10).position(|c| c == b';')? + 1;
    let body = &text[1..end];
    let ch = match body {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        _ => {
            let digits = body.strip_prefix('#')?;
            let value = match digits.strip_prefix(['x', 'X']) {
                Some(hex)
                    if !hex.is_empty()
                        && hex.len() <= 6
                        && hex.bytes().all(|c| c.is_ascii_hexdigit()) =>
                {
                    u32::from_str_radix(hex, 16).ok()?
                }
                None if !digits.is_empty()
                    && digits.len() <= 7
                    && digits.bytes().all(|c| c.is_ascii_digit()) =>
                {
                    digits.parse().ok()?
                }
                _ => return None,
            };
            // References the tokenizer replaces or reports (NUL, C0/C1 controls,
            // surrogates, out of range) take the full path.
            if value < 0x20 && !matches!(value, 0x09 | 0x0a | 0x0c) || (0x7f..0xa0).contains(&value)
            {
                return None;
            }
            char::from_u32(value)?
        }
    };
    Some((ch, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slow(text: &str) -> String {
        let mut doc = Document::new();
        let context = doc.create(NodeKind::Element(Element {
            #[cfg(feature = "script")]
            inline_style: None,
            #[cfg(feature = "script")]
            script: Default::default(),
            #[cfg(feature = "script")]
            parser_stylesheet: false,
            #[cfg(feature = "script")]
            stylesheet_disabled: false,
            name: QualName::new(None, ns!(html), LocalName::from("div")),
            attrs: Vec::new(),
            template: None,
            mathml_integration: false,
            control: None,
        }));
        let root = doc.root;
        doc.append(root, context).unwrap();
        let (parsed, fragment) =
            super::super::html5ever_fragment(&doc, context, text, false).unwrap();
        parsed.dump_from(fragment)
    }

    fn fast(text: &str) -> Option<String> {
        let (parsed, fragment) = parse_fragment(text, html5ever::interface::QuirksMode::NoQuirks)?;
        Some(parsed.dump_from(fragment))
    }

    #[test]
    fn fast_fragments_match_html5ever() {
        let cases = [
            "",
            "plain text",
            "<li class=\"todo\" data-id=\"3\"><div class=view><input class=\"toggle\" type=checkbox checked><label>Buy &amp; sell &lt;3&gt; &#169; &#x1F600;</label><button class=\"destroy\"></button></div><input class=edit value='a &quot;b&quot;'></li>",
            "<ul>\n  <li>one</li>\n  <li>two<ul><li>nested</li></ul></li>\n</ul>",
            "<p>para <b>bold <i>both</i></b> <a href=\"/x?a=1&amp;b=2\">link</a><br/>end</p>",
            "<!---->x<!--?lit$123$--><!-- note -->",
            "<DIV ID=Upper CLASS='a b'>x</DIV>",
            "<todo-item done>t</todo-item><my-el a=1 a=2></my-el>",
            "<h1>a</h1><h2>b</h2><hr><section><article><header>h</header></article></section>",
            "<dl><dt>t</dt><dd>d</dd></dl>",
            "a&nbsp;b &apos; &#10;",
            "<div>unclosed<span>open",
            "<img src=a.png alt=''><wbr>",
            // Fallbacks (the fast path declines); each must still parse.
            "<li>a<li>b",
            "<p><div>x</div></p>",
            "<b><i>x</b></i>",
            "<table><tr><td>x</td></tr></table>",
            "<a href=x><a href=y>y</a></a>",
            "x\r\ny",
            "&copy; &amp",
            "Tom & Jerry &; &<b>x</b>&",
            "<a title='a & b' href=\"?x=1&\">t</a>",
            "<script>1</script>",
            "<div/>",
            "<!-- a -- b -->",
            "<!--->",
            "<svg><path/></svg>",
            "<h1><h2>x</h2></h1>",
            "<button><button>x</button></button>",
            "<p>x</div>",
            "</p>",
            "<a b=\"c\"d>",
            "<x =y>",
            "&#0; &#128; &#xD800;",
        ];
        let mut fast_count = 0;
        for case in cases {
            let expected = slow(case);
            if let Some(got) = fast(case) {
                fast_count += 1;
                assert_eq!(got, expected, "{case:?}");
            }
        }
        assert!(fast_count >= 13, "{fast_count}");
    }

    #[test]
    fn fast_documents_match_html5ever() {
        let mut fast_count = 0;
        for case in [
            "",
            "  \n ",
            "<li data-id=\"1\" class=\"\"><div class=\"view\"><input class=\"toggle\" type=\"checkbox\"><label>a</label><button class=\"destroy\"></button></div></li><li>b</li>",
            "\n  text <b>x</b>\n",
            "<!-- c --><p>x</p>",
            "<!DOCTYPE html><p>x</p>",
            "<title>t</title><p>x</p>",
            "<p>x</p></body>",
        ] {
            let expected = super::super::parse_inert_html5ever(case.as_bytes()).unwrap();
            if let Some(got) = parse_document(case) {
                fast_count += 1;
                assert_eq!(got.dump(), expected.dump(), "{case:?}");
                assert_eq!(got.quirks, expected.quirks, "{case:?}");
            }
        }
        assert_eq!(fast_count, 4);
    }

    #[test]
    fn fast_fragments_match_html5ever_on_generated_markup() {
        // Deterministic random markup from the allowed and some declined pieces.
        let pieces = [
            "<div>",
            "</div>",
            "<span class=\"a\">",
            "</span>",
            "<li>",
            "</li>",
            "<ul>",
            "</ul>",
            "<p>",
            "</p>",
            "<b>",
            "</b>",
            "<a href='#'>",
            "</a>",
            "<br>",
            "<input type=text>",
            "text",
            " ",
            "\n",
            "&amp;",
            "&#65;",
            "& ",
            "&",
            "<!--c-->",
            "<h3>",
            "</h3>",
            "<button>",
            "</button>",
            "<dd>",
            "<dt>",
            "</dd>",
            "<x-y>",
            "</x-y>",
            "<hr>",
            "<em>",
            "</em>",
            "<label for=a>",
            "</label>",
            "<td>",
            "<i>",
            "</i>",
        ];
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut fast_count = 0;
        for _ in 0..4000 {
            let len = (next() % 12) as usize;
            let text: String = (0..len)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            if let Some(got) = fast(&text) {
                fast_count += 1;
                assert_eq!(got, slow(&text), "{text:?}");
            }
        }
        assert!(fast_count > 400, "{fast_count}");
    }
}
