//! HTML5 tree building directly into Aero's arena, with bounded input and diagnostics.
use crate::dom::{Document, Element, NodeId, NodeKind};
use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{Attribute, QualName, parse_document};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    rc::Rc,
};

#[cfg(feature = "script")]
mod fast;

/// Largest document (and script) accepted; the single-page HTML standard is
/// about 15 MB.
pub const MAX_HTML_BYTES: usize = 32 * 1024 * 1024;
/// Largest script resource (classic or module); a larger one fails to load
/// like a network error.
pub const MAX_SCRIPT_BYTES: usize = 24 * 1024 * 1024;
/// Live nodes of a document; a scripted document's parser stops (keeping
/// what it built) past them instead of failing.
pub const MAX_NODES: usize = 1_000_000;
#[cfg(feature = "script")]
const MAX_FRAGMENT_DEPTH: usize = 512;

#[cfg(feature = "script")]
fn check_fragment_tree(document: &Document) -> anyhow::Result<()> {
    anyhow::ensure!(
        document.len() < MAX_NODES,
        "HTML fragment exceeds node limit"
    );
    let mut pending = vec![(document.root, 0)];
    while let Some((node, depth)) = pending.pop() {
        anyhow::ensure!(
            depth <= MAX_FRAGMENT_DEPTH,
            "HTML fragment exceeds depth limit"
        );
        pending.extend(document.children(node).map(|child| (child, depth + 1)));
        if let NodeKind::Element(element) = &document.node(node).kind
            && let Some(fragment) = element.template
        {
            pending.push((fragment, depth + 1));
        }
    }
    Ok(())
}

pub fn parse(bytes: &[u8]) -> anyhow::Result<Document> {
    parse_chunked(bytes, 4096)
}

pub fn parse_chunked(bytes: &[u8], chunk_size: usize) -> anyhow::Result<Document> {
    parse_with(bytes, chunk_size, true, Default::default())
}

/// Parses a document created for script (DOMParser, createHTMLDocument):
/// scripting disabled, so `<noscript>` content is markup, and declarative
/// shadow roots not allowed, so their templates stay ordinary templates.
#[cfg(feature = "script")]
pub(crate) fn parse_inert(bytes: &[u8]) -> anyhow::Result<Document> {
    if bytes.len() <= MAX_HTML_BYTES
        && let Ok(text) = std::str::from_utf8(bytes)
        && let Some(document) = fast::parse_document(text)
    {
        return Ok(document);
    }
    parse_inert_html5ever(bytes)
}

#[cfg(feature = "script")]
fn parse_inert_html5ever(bytes: &[u8]) -> anyhow::Result<Document> {
    let mut options = html5ever::ParseOpts::default();
    options.tree_builder.scripting_enabled = false;
    parse_with(bytes, 4096, false, options)
}

fn parse_with(
    bytes: &[u8],
    chunk_size: usize,
    declarative_shadow: bool,
    options: html5ever::ParseOpts,
) -> anyhow::Result<Document> {
    anyhow::ensure!(
        bytes.len() <= MAX_HTML_BYTES,
        "HTML exceeds {MAX_HTML_BYTES} byte limit"
    );
    anyhow::ensure!(chunk_size > 0, "chunk size must be positive");
    let mut parser = parse_document(
        Sink(
            Rc::new(RefCell::new(Document::new())),
            declarative_shadow,
            Cell::new(1),
        ),
        options,
    )
    .from_utf8();
    for chunk in bytes.chunks(chunk_size.min(4096)) {
        parser.process(chunk.into());
        anyhow::ensure!(
            parser.inner_sink.tokenizer.sink.sink.0.borrow().len() <= MAX_NODES,
            "HTML exceeds {MAX_NODES} node limit"
        );
    }
    let document = Rc::try_unwrap(parser.finish())
        .unwrap_or_else(|_| panic!("sole parser document owner"))
        .into_inner();
    anyhow::ensure!(
        document.len() <= MAX_NODES,
        "HTML exceeds {MAX_NODES} node limit"
    );
    Ok(document)
}

/// Parse into a separate arena so rejected fragment mutations leave the live
/// document untouched. Context namespace, attributes, quirks and form ancestry
/// feed the HTML5 fragment algorithm; scripts are parsed without execution.
#[cfg(all(test, feature = "script"))]
pub(crate) fn parse_fragment(
    document: &Document,
    context: NodeId,
    text: &str,
) -> anyhow::Result<(Document, NodeId)> {
    parse_fragment_context(document, context, text, false)
}

#[cfg(feature = "script")]
pub(crate) fn parse_fragment_context(
    document: &Document,
    context: NodeId,
    text: &str,
    body_context: bool,
) -> anyhow::Result<(Document, NodeId)> {
    anyhow::ensure!(
        text.len() <= MAX_HTML_BYTES,
        "HTML fragment exceeds byte limit"
    );
    let context = document
        .shadow_data(context)
        .map_or(context, |data| data.host);
    if let Some(plan) = fast_fragment_plan(document, context, text, body_context) {
        let mut parsed = Document::new();
        parsed.quirks = document.quirks;
        let fragment = parsed.create(NodeKind::Fragment);
        fast::build(&mut parsed, fragment, plan).map_err(anyhow::Error::msg)?;
        return Ok((parsed, fragment));
    }
    html5ever_fragment(document, context, text, body_context)
}

/// The fast path's nodes for `parse_fragment_context` (see `fast`), or `None`
/// when only the full algorithm applies.
#[cfg(feature = "script")]
pub(crate) fn fast_fragment_plan(
    document: &Document,
    context: NodeId,
    text: &str,
    body_context: bool,
) -> Option<fast::Plan> {
    if text.len() > MAX_HTML_BYTES {
        return None;
    }
    let context = document
        .shadow_data(context)
        .map_or(context, |data| data.host);
    let allowed = match &document.node(context).kind {
        NodeKind::Element(element) if !body_context => {
            element.name.ns == html5ever::ns!(html) && fast::context_allowed(&element.name.local)
        }
        NodeKind::Element(_) | NodeKind::Fragment => true,
        _ => false,
    };
    // The fast path has no form element pointer.
    let in_form = || {
        std::iter::successors(Some(context), |&node| document.node(node).parent).any(|node| {
            matches!(&document.node(node).kind, NodeKind::Element(element)
                if element.name.ns == html5ever::ns!(html) && &*element.name.local == "form")
        })
    };
    if !allowed || in_form() {
        return None;
    }
    fast::fragment_plan(text)
}

/// The fast path's nodes for `parse_inert` of `text`: the children of the
/// `body` of [`fast_document_shell`].
#[cfg(feature = "script")]
pub(crate) fn fast_document_plan(text: &str) -> Option<fast::Plan> {
    (text.len() <= MAX_HTML_BYTES)
        .then(|| fast::document_plan(text))
        .flatten()
}

#[cfg(feature = "script")]
pub(crate) use fast::{
    build as fast_build, build_into as fast_build_into, document_shell as fast_document_shell,
};

/// `parse_fragment_context` through html5ever (`context` is not a shadow root).
#[cfg(feature = "script")]
fn html5ever_fragment(
    document: &Document,
    context: NodeId,
    text: &str,
    body_context: bool,
) -> anyhow::Result<(Document, NodeId)> {
    let (name, attrs) = match &document.node(context).kind {
        NodeKind::Element(element) if !body_context => {
            (element.name.clone(), element.attrs.clone())
        }
        NodeKind::Element(_) | NodeKind::Fragment => (
            QualName::new(None, html5ever::ns!(html), "body".into()),
            Vec::new(),
        ),
        _ => anyhow::bail!("invalid fragment context"),
    };
    let sink = Sink(Rc::new(RefCell::new(Document::new())), false, Cell::new(1));
    sink.0.borrow_mut().quirks = document.quirks;
    let context_element = html5ever::interface::create_element(&sink, name, attrs);
    let mut ancestor = Some(context);
    let mut form = None;
    while let Some(node) = ancestor {
        if let NodeKind::Element(element) = &document.node(node).kind
            && element.name.ns == html5ever::ns!(html)
            && &*element.name.local == "form"
        {
            form = Some(if node == context {
                context_element
            } else {
                html5ever::interface::create_element(
                    &sink,
                    element.name.clone(),
                    element.attrs.clone(),
                )
            });
            break;
        }
        ancestor = document.node(node).parent;
    }
    let mut options = html5ever::ParseOpts::default();
    options.tree_builder.quirks_mode = document.quirks;
    let mut parser =
        html5ever::driver::parse_fragment_for_element(sink, options, context_element, true, form);
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + 4096).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        parser.process(StrTendril::from(&text[start..end]));
        check_fragment_tree(&parser.tokenizer.sink.sink.0.borrow())?;
        start = end;
    }
    let mut parsed = Rc::try_unwrap(parser.finish())
        .unwrap_or_else(|_| panic!("sole fragment document owner"))
        .into_inner();
    check_fragment_tree(&parsed)?;
    let html = parsed
        .node(parsed.root)
        .first_child
        .expect("fragment parser HTML root");
    let fragment = parsed.create(NodeKind::Fragment);
    while let Some(child) = parsed.node(html).first_child {
        parsed.append(fragment, child).map_err(anyhow::Error::msg)?;
    }
    Ok((parsed, fragment))
}

/// Result of advancing a [`ScriptParser`].
#[cfg(feature = "script")]
pub(crate) enum NextScript {
    /// The parser reached a `</script>` end tag for this element.
    Script(NodeId),
    /// All currently-buffered HTML chunks were tokenized; wait for more chunks
    /// via [`ScriptParser::feed`].
    NeedMoreHtml,
    /// End of input reached and tokenizer finalized.
    Done,
}

/// A tokenizer driver that yields at script end tags, before consuming later HTML.
/// Only the script experiment uses this; normal parsing retains its byte decoder.
#[cfg(feature = "script")]
pub(crate) struct ScriptParser {
    parser: html5ever::driver::Parser<Sink>,
    chunks: std::collections::VecDeque<StrTendril>,
    /// Incomplete UTF-8 trailing bytes from the previous streaming chunk (0..=3 bytes).
    utf8_tail: Vec<u8>,
    bytes_fed: usize,
    eof: bool,
    ended: bool,
    max_nodes: usize,
}
#[cfg(feature = "script")]
impl ScriptParser {
    pub fn new(
        bytes: &[u8],
        document: Rc<RefCell<Document>>,
        max_nodes: usize,
    ) -> anyhow::Result<Self> {
        let mut parser = Self::new_streaming(document, max_nodes);
        parser.feed(bytes, true)?;
        Ok(parser)
    }

    /// Creates a streaming parser that yields [`NextScript::NeedMoreHtml`] once
    /// buffered chunks are consumed until [`Self::feed`] is called with `eof = true`.
    pub fn new_streaming(document: Rc<RefCell<Document>>, max_nodes: usize) -> Self {
        Self {
            parser: parse_document(Sink(document, true, Cell::new(1)), Default::default()),
            chunks: std::collections::VecDeque::new(),
            utf8_tail: Vec::new(),
            bytes_fed: 0,
            eof: false,
            ended: false,
            max_nodes,
        }
    }

    /// Appends raw UTF-8 HTML bytes to the parser queue, splitting into bounded
    /// 4 KiB tendrils so node-budget checks interleave cleanly.
    pub fn feed(&mut self, bytes: &[u8], eof: bool) -> anyhow::Result<()> {
        if self.ended {
            return Ok(());
        }
        self.bytes_fed = self.bytes_fed.saturating_add(bytes.len());
        anyhow::ensure!(self.bytes_fed <= MAX_HTML_BYTES, "HTML exceeds byte limit");
        let combined: std::borrow::Cow<'_, [u8]> = if self.utf8_tail.is_empty() {
            std::borrow::Cow::Borrowed(bytes)
        } else {
            let mut v = std::mem::take(&mut self.utf8_tail);
            v.extend_from_slice(bytes);
            std::borrow::Cow::Owned(v)
        };
        let slice = combined.as_ref();
        // Hold back an incomplete trailing UTF-8 sequence unless EOF has arrived.
        let valid_len = if eof {
            slice.len()
        } else {
            match std::str::from_utf8(slice) {
                Ok(_) => slice.len(),
                Err(err) => {
                    // Find the last incomplete sequence at the tail (if any).
                    let tail_start = slice.len().saturating_sub(3);
                    let mut cut = slice.len();
                    for i in (tail_start..slice.len()).rev() {
                        if let Err(e) = std::str::from_utf8(&slice[i..])
                            && e.error_len().is_none()
                        {
                            cut = i;
                            break;
                        }
                    }
                    let _ = err;
                    cut
                }
            }
        };
        if valid_len < slice.len() {
            self.utf8_tail.extend_from_slice(&slice[valid_len..]);
        }
        if valid_len > 0 {
            let text = String::from_utf8_lossy(&slice[..valid_len]);
            let mut start = 0;
            while start < text.len() {
                let mut end = (start + 4096).min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                self.chunks.push_back(StrTendril::from(&text[start..end]));
                start = end;
            }
        }
        if eof {
            self.eof = true;
        }
        Ok(())
    }

    pub fn next_script(&mut self) -> anyhow::Result<NextScript> {
        use html5ever::interface::TokenizerResult;
        if self.ended {
            return Ok(NextScript::Done);
        }
        loop {
            let result = self.parser.tokenizer.feed(&self.parser.input_buffer);
            if self.parser.tokenizer.sink.sink.0.borrow().live_len() > self.max_nodes {
                // Like a truncated download: the rest of the document is
                // dropped, and what was built stays.
                eprintln!(
                    "aero: document exceeds {} nodes; the rest is not parsed",
                    self.max_nodes
                );
                self.ended = true;
                return Ok(NextScript::Done);
            }
            match result {
                TokenizerResult::Script(node) => return Ok(NextScript::Script(node)),
                TokenizerResult::EncodingIndicator(_) => {}
                TokenizerResult::Done => {
                    if let Some(chunk) = self.chunks.pop_front() {
                        self.parser.input_buffer.push_back(chunk);
                    } else if !self.eof {
                        return Ok(NextScript::NeedMoreHtml);
                    } else {
                        self.parser.tokenizer.end();
                        self.ended = true;
                        return Ok(NextScript::Done);
                    }
                }
            }
        }
    }
}

#[cfg(feature = "script")]
fn parser_stylesheet(name: &QualName, attrs: &[Attribute]) -> bool {
    let attr = |name: &str| {
        attrs
            .iter()
            .find(|a| a.name.ns.is_empty() && &*a.name.local == name)
            .map(|a| a.value.as_ref())
    };
    if name.ns != html5ever::ns!(html) {
        return false;
    }
    match &*name.local {
        "style" => attr("type")
            .is_none_or(|value| value.trim().is_empty() || value.eq_ignore_ascii_case("text/css")),
        "link" => {
            attr("disabled").is_none()
                && attr("rel").is_some_and(|rel| {
                    let tokens: Vec<_> = rel.split_ascii_whitespace().collect();
                    tokens
                        .iter()
                        .any(|token| token.eq_ignore_ascii_case("stylesheet"))
                        && !tokens
                            .iter()
                            .any(|token| token.eq_ignore_ascii_case("alternate"))
                })
        }
        _ => false,
    }
}

/// Document arena, parser-stylesheet eligibility, and the tokenizer's current line.
struct Sink(Rc<RefCell<Document>>, bool, Cell<u64>);
#[derive(Debug)]
struct OwnedName(QualName);
impl html5ever::interface::ElemName for OwnedName {
    fn ns(&self) -> &html5ever::Namespace {
        &self.0.ns
    }
    fn local_name(&self) -> &html5ever::LocalName {
        &self.0.local
    }
}

impl Sink {
    fn insert(&self, parent: NodeId, before: Option<NodeId>, child: NodeOrText<NodeId>) {
        let mut doc = self.0.borrow_mut();
        let id = match child {
            NodeOrText::AppendNode(id) => id,
            NodeOrText::AppendText(text) => {
                let prev = before.map_or(doc.node(parent).last_child, |n| {
                    doc.node(n).previous_sibling
                });
                if let Some(prev) = prev
                    && matches!(doc.node(prev).kind, NodeKind::Text(_))
                {
                    doc.append_text(prev, &text).unwrap();
                    return;
                }
                doc.create(NodeKind::Text(text.to_string()))
            }
        };
        doc.insert_before(parent, id, before)
            .expect("parser tree insertion invariant");
    }
}

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Rc<RefCell<Document>>;
    type ElemName<'a> = OwnedName;
    fn finish(self) -> Self::Output {
        self.0
    }
    fn parse_error(&self, error: Cow<'static, str>) {
        let mut d = self.0.borrow_mut();
        if d.parse_errors.len() < 100 {
            d.parse_errors.push(error.into_owned());
        }
    }
    fn get_document(&self) -> NodeId {
        self.0.borrow().root
    }
    fn elem_name(&self, target: &NodeId) -> OwnedName {
        match &self.0.borrow().node(*target).kind {
            NodeKind::Element(e) => OwnedName(e.name.clone()),
            _ => panic!("parser requested name of non-element"),
        }
    }
    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }
    fn set_current_line(&self, line: u64) {
        self.2.set(line);
    }
    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.0.borrow_mut().quirks = mode;
    }
    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> NodeId {
        let mut doc = self.0.borrow_mut();
        let template = flags.template.then(|| doc.create(NodeKind::Fragment));
        doc.create(NodeKind::Element(Element {
            #[cfg(feature = "script")]
            inline_style: None,
            #[cfg(feature = "script")]
            script: crate::script::loading::ScriptFlags::parser(
                u32::try_from(self.2.get()).unwrap_or(u32::MAX),
            ),
            #[cfg(feature = "script")]
            parser_stylesheet: self.1 && parser_stylesheet(&name, &attrs),
            #[cfg(feature = "script")]
            stylesheet_disabled: false,
            name,
            attrs,
            template,
            mathml_integration: flags.mathml_annotation_xml_integration_point,
            control: None,
        }))
    }
    #[cfg(feature = "script")]
    fn mark_script_already_started(&self, node: &NodeId) {
        if let NodeKind::Element(element) = &mut self
            .0
            .borrow_mut()
            .get_mut(*node)
            .expect("parser script")
            .kind
        {
            element.script.started = true;
        }
    }
    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.0
            .borrow_mut()
            .create(NodeKind::Comment(text.to_string()))
    }
    fn create_pi(&self, target: StrTendril, data: StrTendril) -> NodeId {
        self.0.borrow_mut().create(NodeKind::ProcessingInstruction {
            target: target.to_string(),
            data: data.to_string(),
        })
    }
    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        self.insert(*parent, None, child);
    }
    fn append_before_sibling(&self, sibling: &NodeId, child: NodeOrText<NodeId>) {
        let parent = self
            .0
            .borrow()
            .node(*sibling)
            .parent
            .expect("sibling has parent");
        self.insert(parent, Some(*sibling), child);
    }
    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        previous: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        if self.0.borrow().node(*element).parent.is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(previous, child);
        }
    }
    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        let mut d = self.0.borrow_mut();
        let root = d.root;
        let id = d.create(NodeKind::Doctype {
            name: name.to_string(),
            public_id: public_id.to_string(),
            system_id: system_id.to_string(),
        });
        d.append(root, id).unwrap();
    }
    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        match &self.0.borrow().node(*target).kind {
            NodeKind::Element(e) => e.template.expect("template content exists"),
            _ => panic!("not a template"),
        }
    }
    fn allow_declarative_shadow_roots(&self, _parent: &NodeId) -> bool {
        self.1
    }
    fn attach_declarative_shadow(
        &self,
        host: &NodeId,
        template: &NodeId,
        attrs: &[Attribute],
    ) -> bool {
        use crate::dom::shadow::{ShadowMode, ShadowOptions};
        let attr = |name: &str| {
            attrs
                .iter()
                .find(|attr| attr.name.ns.is_empty() && &*attr.name.local == name)
        };
        let Some(mode) = attr("shadowrootmode") else {
            return false;
        };
        let mode = if mode.value.eq_ignore_ascii_case("open") {
            ShadowMode::Open
        } else if mode.value.eq_ignore_ascii_case("closed") {
            ShadowMode::Closed
        } else {
            return false;
        };
        let mut document = self.0.borrow_mut();
        let NodeKind::Element(element) = &document.node(*template).kind else {
            return false;
        };
        let Some(root) = element.template else {
            return false;
        };
        document
            .attach_shadow_fragment(
                *host,
                root,
                ShadowOptions {
                    mode,
                    delegates_focus: attr("shadowrootdelegatesfocus").is_some(),
                    clonable: attr("shadowrootclonable").is_some(),
                    serializable: attr("shadowrootserializable").is_some(),
                    ..Default::default()
                },
                true,
            )
            .is_ok()
    }
    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        self.0
            .borrow_mut()
            .add_attributes_if_missing(*target, attrs);
    }
    fn remove_from_parent(&self, target: &NodeId) {
        self.0.borrow_mut().detach(*target).unwrap();
    }
    fn reparent_children(&self, node: &NodeId, parent: &NodeId) {
        let mut d = self.0.borrow_mut();
        while let Some(child) = d.node(*node).first_child {
            d.append(*parent, child).unwrap();
        }
    }
    fn is_mathml_annotation_xml_integration_point(&self, target: &NodeId) -> bool {
        matches!(&self.0.borrow().node(*target).kind, NodeKind::Element(e) if e.mathml_integration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn streaming_handles_split_utf8_entities_and_malformed_tables() {
        for html in [
            "<p>héllo &amp; 🌍",
            "<table>before<tr><td>x</table>after",
            "<b><i>one</b>two</i>",
            "<template><p>inert</template><p>live",
            "<svg><foreignObject><p>x</p></foreignObject></svg>",
        ] {
            let expected = parse(html.as_bytes()).unwrap().dump();
            for size in [1, 2, 3, 7, 1024] {
                assert_eq!(
                    parse_chunked(html.as_bytes(), size).unwrap().dump(),
                    expected,
                    "chunk {size}: {html}"
                );
            }
        }
    }
    #[test]
    fn foster_parenting_and_template_content_are_real_trees() {
        let d = parse(b"<table>before<tr><td>x</table><template><p>hidden</template>").unwrap();
        let body = d.find_element("body").unwrap();
        let first = d.node(body).first_child.unwrap();
        assert!(matches!(&d.node(first).kind, NodeKind::Text(t) if t == "before"));
        assert!(!d.text_content(body).contains("hidden"));
        assert!(d.dump().contains("#fragment"));
    }
    #[test]
    fn oversized_input_is_rejected() {
        assert!(parse(&vec![b'a'; MAX_HTML_BYTES + 1]).is_err());
    }
    #[test]
    fn declarative_roots_are_chunk_equivalent_scoped_and_leave_invalid_templates_inert() {
        let html=br#"<!doctype html><div id=host><template shadowrootmode=OPEN shadowrootserializable>
        <span id=inside>shadow &amp; text</span><div id=nested><template shadowrootmode=closed>closed</template></div>
        <template><b>ordinary inert</b></template></template><p id=light>light</p>
        <template shadowrootmode=open><em>second inert</em></template></div>
        <div id=invalid><template shadowrootmode=invalid>inert invalid mode</template></div>
        <button id=unsupported><template shadowrootmode=open>invalid host</template></button>"#;
        let expected = parse(html).unwrap().dump();
        assert!(expected.contains("#shadow-root (open)"));
        assert!(expected.contains("#shadow-root (closed)"));
        for chunk in [1, 2, 7, 64, 4096] {
            let doc = parse_chunked(html, chunk).unwrap();
            assert_eq!(doc.dump(), expected);
            let host = doc.get_element_by_id("host").unwrap();
            let root = doc.shadow_root(host).unwrap();
            assert!(doc.shadow_data(root).unwrap().options.serializable);
            assert!(doc.get_element_by_id("inside").is_none());
            assert_eq!(
                doc.children(host)
                    .filter(|node| matches!(doc.node(*node).kind, NodeKind::Element(_)))
                    .count(),
                2
            );
            let unsupported = doc.get_element_by_id("unsupported").unwrap();
            assert!(doc.shadow_root(unsupported).is_none());
            assert_eq!(doc.children(unsupported).count(), 1);
        }
    }

    #[cfg(feature = "script")]
    #[test]
    fn ordinary_fragment_parsing_does_not_attach_declarative_roots() {
        let doc = parse(b"<div id=context></div>").unwrap();
        let context = doc.get_element_by_id("context").unwrap();
        let (fragment, root) = parse_fragment(
            &doc,
            context,
            "<div id=host><template shadowrootmode=open><b>inert</b></template></div>",
        )
        .unwrap();
        let host = fragment.node(root).first_child.unwrap();
        assert!(fragment.shadow_root(host).is_none());
        let template = fragment.node(host).first_child.unwrap();
        assert!(
            matches!(&fragment.node(template).kind,NodeKind::Element(e) if e.template.is_some())
        );
    }
}
