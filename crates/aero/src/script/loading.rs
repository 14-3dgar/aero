//! Classic script preparation. Resource I/O belongs to the browser host.
use crate::dom::{Document, NodeId, NodeKind};
use anyhow::Result;

pub type ScriptLoader<'a> = dyn FnMut(&str) -> Result<Option<Vec<u8>>> + 'a;
pub(super) const MAX_SCRIPT_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_SCRIPT_RESOURCES: usize = 512;

pub(super) struct Source {
    pub code: String,
    pub node: Option<NodeId>,
    pub event: Option<(NodeId, &'static str)>,
    pub error: Option<String>,
}
impl Source {
    pub fn unavailable(node: NodeId) -> Self {
        Self {
            code: String::new(),
            node: None,
            event: Some((node, "error")),
            error: Some("dynamic external script resource loader unavailable".into()),
        }
    }
    pub fn inline(code: String) -> Self {
        Self {
            code,
            node: None,
            event: None,
            error: None,
        }
    }
}

pub(super) fn document_base(
    doc: &Document,
    url: Option<&str>,
) -> crate::subresource::Subresources<'static> {
    let mut resources = crate::subresource::Subresources::new(url, &[]);
    let mut nodes = vec![doc.root];
    while let Some(node) = nodes.pop() {
        if let NodeKind::Element(element) = &doc.node(node).kind
            && &*element.name.local == "base"
            && let Some(href) = element.attr("href")
        {
            resources.set_base(href);
            break;
        }
        nodes.extend(doc.children(node).collect::<Vec<_>>().into_iter().rev());
    }
    resources
}

pub(super) fn decoded_external(
    node: NodeId,
    url: Option<String>,
    bytes: Option<Vec<u8>>,
    total: &mut usize,
) -> Result<Source> {
    let Some(bytes) = bytes else {
        return Ok(Source {
            code: String::new(),
            node: None,
            event: Some((node, "error")),
            error: Some(format!(
                "script resource unavailable: {}",
                url.as_deref().unwrap_or("invalid URL")
            )),
        });
    };
    anyhow::ensure!(
        bytes.len() <= crate::parser::MAX_HTML_BYTES,
        "external script exceeds byte limit"
    );
    let next_total = total
        .checked_add(bytes.len())
        .ok_or_else(|| anyhow::anyhow!("script byte budget exhausted"))?;
    anyhow::ensure!(
        next_total <= MAX_SCRIPT_BYTES,
        "external scripts exceed cumulative byte limit"
    );
    *total = next_total;
    // Initial external support uses UTF-8 replacement decoding; legacy encodings
    // and response headers are part of the later network/script-loading gate.
    let code =
        String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).into_owned();
    Ok(Source {
        code,
        node: Some(node),
        event: Some((node, "load")),
        error: None,
    })
}

/// An immutable preparation snapshot; subsequent src/base/async mutations and
/// detachment do not cancel or change an already-started external script.
pub(super) struct ExternalRequest {
    pub node: NodeId,
    pub url: Option<String>,
    pub asynchronous: bool,
}

/// Lifecycle metadata belongs to the native element, including detached clones.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScriptFlags {
    pub parser_inserted: bool,
    pub started: bool,
    pub force_async: bool,
}
impl Default for ScriptFlags {
    fn default() -> Self {
        Self {
            parser_inserted: false,
            started: false,
            force_async: true,
        }
    }
}
impl ScriptFlags {
    pub fn parser() -> Self {
        Self {
            parser_inserted: true,
            force_async: false,
            ..Self::default()
        }
    }
    pub fn cloned(self) -> Self {
        Self {
            started: self.started,
            ..Self::default()
        }
    }
}

pub(super) enum Prepared {
    Inline(Source),
    External {
        src: String,
        defer: bool,
        asynchronous: bool,
        integrity: bool,
    },
    Unsupported(&'static str),
}

pub(super) fn is_script(document: &Document, node: NodeId) -> bool {
    matches!(&document.node(node).kind, NodeKind::Element(element)
        if element.name.ns == html5ever::ns!(html) && &*element.name.local == "script")
}

pub(super) fn child_text(document: &Document, node: NodeId) -> String {
    document
        .children(node)
        .filter_map(|child| match &document.node(child).kind {
            NodeKind::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// HTML preparation clears parser ownership on unsuccessful attempts; supported
/// nonempty scripts become started before nomodule or loading failures are checked.
pub(super) fn prepare(document: &mut Document, node: NodeId, parser: bool) -> Option<Prepared> {
    if !is_script(document, node) {
        return None;
    }
    let connected = document.is_connected(node);
    let text = child_text(document, node);
    let NodeKind::Element(element) = &mut document.get_mut(node).expect("known script").kind else {
        unreachable!()
    };
    if element.script.started || (!parser && element.script.parser_inserted) {
        return None;
    }
    let was_parser = element.script.parser_inserted;
    element.script.parser_inserted = false;
    if was_parser && element.attr("async").is_none() {
        element.script.force_async = true;
    }
    if (element.attr("src").is_none() && text.is_empty()) || !connected {
        return None;
    }
    let kind = if let Some(kind) = element.attr("type") {
        if kind
            .trim_matches(|c: char| c.is_ascii_whitespace())
            .is_empty()
        {
            "text/javascript".into()
        } else {
            kind.trim_matches(|c: char| c.is_ascii_whitespace())
                .to_ascii_lowercase()
        }
    } else if let Some(language) = element
        .attr("language")
        .filter(|language| !language.is_empty())
    {
        format!("text/{language}").to_ascii_lowercase()
    } else {
        "text/javascript".into()
    };
    let unsupported = match kind.as_str() {
        "module" => Some("module script elements are not implemented"),
        "importmap" => Some("import maps are not implemented"),
        "speculationrules" => Some("speculation rule scripts are not implemented"),
        _ => None,
    };
    if unsupported.is_none()
        && !matches!(
            kind.as_str(),
            "application/ecmascript"
                | "application/javascript"
                | "application/x-ecmascript"
                | "application/x-javascript"
                | "text/ecmascript"
                | "text/javascript"
                | "text/javascript1.0"
                | "text/javascript1.1"
                | "text/javascript1.2"
                | "text/javascript1.3"
                | "text/javascript1.4"
                | "text/javascript1.5"
                | "text/jscript"
                | "text/livescript"
                | "text/x-ecmascript"
                | "text/x-javascript"
        )
    {
        return None;
    }
    if was_parser {
        element.script.parser_inserted = true;
        element.script.force_async = false;
    }
    element.script.started = true;
    if let Some(error) = unsupported {
        return Some(Prepared::Unsupported(error));
    }
    if element.attr("nomodule").is_some() {
        return None;
    }
    if let Some(src) = element.attr("src") {
        return Some(Prepared::External {
            src: src.to_owned(),
            defer: element.attr("defer").is_some(),
            asynchronous: element.script.force_async || element.attr("async").is_some(),
            integrity: element.attr("integrity").is_some(),
        });
    }
    Some(Prepared::Inline(Source {
        code: text,
        node: Some(node),
        event: None,
        error: None,
    }))
}

/// Post-connection snapshots use shadow-including preorder, but not template
/// content. Preparation is delayed until each candidate is actually processed.
pub(super) fn inserted_scripts(document: &Document, roots: &[NodeId]) -> Vec<NodeId> {
    let mut pending = roots.iter().copied().rev().collect::<Vec<_>>();
    let mut scripts = Vec::new();
    while let Some(node) = pending.pop() {
        if is_script(document, node) {
            scripts.push(node);
        }
        pending.extend(
            document
                .children(node)
                .collect::<Vec<_>>()
                .into_iter()
                .rev(),
        );
        if let Some(root) = document.shadow_root(node) {
            pending.push(root);
        }
    }
    scripts
}
