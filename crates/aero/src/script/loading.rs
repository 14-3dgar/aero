//! Classic script preparation. Resource I/O belongs to the browser host.
use crate::dom::{Document, NodeId, NodeKind};
use anyhow::Result;

pub type ScriptLoader<'a> = dyn FnMut(&str) -> Result<Option<Vec<u8>>> + 'a;
/// Transport-level request bound; per-document limits live in `ScriptLimits`.
pub(super) const MAX_SCRIPT_RESOURCES: usize = 16_384;

pub(super) struct Source {
    pub code: String,
    pub node: Option<NodeId>,
    pub event: Option<(NodeId, &'static str)>,
    pub error: Option<String>,
    /// Compile-time source name: the resource URL for external scripts. Inline
    /// element scripts are named `inline:<document URL>:<line>` at evaluation.
    pub name: Option<String>,
    /// Document line of the first source line: 1 for whole files, 0 for
    /// script-created inline elements without a parser position.
    pub line: u32,
    /// A module script: the fetched graph (`modules.rs`) to link and
    /// evaluate instead of `code`.
    pub module: Option<usize>,
    /// The realm that evaluates the source. None: the realm of the
    /// element's document (`node`, else `event`), or the top-level realm.
    pub realm: Option<usize>,
}
impl Source {
    /// The name and first line given to the compiler.
    pub fn origin(&self, document_url: impl FnOnce() -> String) -> (String, u32) {
        match (&self.name, self.node) {
            (Some(name), _) => (name.clone(), self.line.max(1)),
            (None, Some(_)) if self.line > 0 => (
                format!("inline:{}:{}", document_url(), self.line),
                self.line,
            ),
            (None, Some(_)) => (format!("inline:{}:dynamic", document_url()), 1),
            (None, None) => ("aero-document.js".into(), 1),
        }
    }
    pub fn unavailable(node: NodeId) -> Self {
        Self {
            code: String::new(),
            node: None,
            event: Some((node, "error")),
            error: Some("dynamic external script resource loader unavailable".into()),
            name: None,
            line: 1,
            module: None,
            realm: None,
        }
    }
    pub fn inline(code: String) -> Self {
        Self {
            code,
            node: None,
            event: None,
            error: None,
            name: None,
            line: 1,
            module: None,
            realm: None,
        }
    }
}

pub(super) fn document_base(
    doc: &Document,
    url: Option<&str>,
) -> crate::subresource::Subresources<'static> {
    document_base_from(doc, doc.root, url)
}

/// As `document_base`, for the Document node `document` of the arena (a
/// document made by script).
pub(super) fn document_base_from(
    doc: &Document,
    document: NodeId,
    url: Option<&str>,
) -> crate::subresource::Subresources<'static> {
    let mut resources = crate::subresource::Subresources::new(url, &[]);
    if let Some(href) = doc.base_href(document) {
        resources.set_base(href);
    }
    resources
}

/// Fetch metadata of an external classic script, from its element at
/// preparation time.
#[derive(Clone, Default)]
pub(super) struct Fetch {
    /// The `integrity` attribute (subresource integrity metadata).
    pub integrity: Option<String>,
    /// The `charset` attribute: the encoding used when the bytes have no BOM.
    pub charset: Option<String>,
}

pub(super) fn decoded_external(
    node: NodeId,
    url: Option<String>,
    bytes: Option<Vec<u8>>,
    fetch: &Fetch,
    total: &mut usize,
) -> Result<Source> {
    let unavailable = |error: String| Source {
        code: String::new(),
        node: None,
        event: Some((node, "error")),
        error: Some(error),
        name: None,
        line: 1,
        module: None,
        realm: None,
    };
    let Some(bytes) = bytes else {
        return Ok(unavailable(format!(
            "script resource unavailable: {}",
            url.as_deref().unwrap_or("invalid URL")
        )));
    };
    let limits = super::host::limits();
    // An oversized script fails like a network error (its element fires
    // `error`); the page goes on.
    if bytes.len() > limits.script_bytes {
        return Ok(unavailable(format!(
            "external script exceeds byte limit: {}",
            url.as_deref().unwrap_or("invalid URL")
        )));
    }
    // A response failing its integrity metadata is a network error.
    if let Some(metadata) = &fetch.integrity
        && !integrity_matches(metadata, &bytes)
    {
        return Ok(unavailable(format!(
            "script integrity check failed: {}",
            url.as_deref().unwrap_or("invalid URL")
        )));
    }
    let next_total = total.saturating_add(bytes.len());
    if next_total > limits.total_script_bytes {
        return Ok(unavailable(format!(
            "external scripts exceed cumulative byte limit: {}",
            url.as_deref().unwrap_or("invalid URL")
        )));
    }
    *total = next_total;
    let code = decode_script(&bytes, fetch.charset.as_deref());
    Ok(Source {
        code,
        node: Some(node),
        event: Some((node, "load")),
        error: None,
        name: url,
        line: 1,
        module: None,
        realm: None,
    })
}

/// Decodes a classic script: the byte order mark wins, then the declared
/// charset (HTTP or the element's `charset` attribute), then UTF-8.
/// Malformed sequences become U+FFFD. Module scripts use `decode_module`.
/// https://html.spec.whatwg.org/#fetch-a-classic-script
pub(super) fn decode_script(bytes: &[u8], charset: Option<&str>) -> String {
    let (encoding, bom) = encoding_rs::Encoding::for_bom(bytes).unwrap_or_else(|| {
        (
            charset
                .and_then(|label| encoding_rs::Encoding::for_label(label.trim().as_bytes()))
                .unwrap_or(encoding_rs::UTF_8),
            0,
        )
    });
    encoding
        .decode_without_bom_handling(&bytes[bom..])
        .0
        .into_owned()
}

/// Decodes a module script: always UTF-8 ("UTF-8 decode" strips a UTF-8
/// BOM; a UTF-16 BOM does not switch the encoding).
/// https://html.spec.whatwg.org/#fetch-a-single-module-script
pub(super) fn decode_module(bytes: &[u8]) -> String {
    encoding_rs::UTF_8
        .decode_with_bom_removal(bytes)
        .0
        .into_owned()
}

/// Subresource integrity: true when `metadata` has no usable hash (unknown
/// algorithms and malformed tokens are ignored) or when one hash of the
/// strongest algorithm present matches `bytes`.
/// https://w3c.github.io/webappsec-subresource-integrity/#does-response-match-metadatalist
pub(super) fn integrity_matches(metadata: &str, bytes: &[u8]) -> bool {
    use base64::Engine;
    use sha2::Digest;
    let hashes: Vec<(u8, Vec<u8>)> = metadata
        .split_ascii_whitespace()
        .filter_map(|token| {
            // Options after `?` are reserved and ignored.
            let token = token.split('?').next()?;
            let (algorithm, digest) = token.split_once('-')?;
            let strength = match algorithm.to_ascii_lowercase().as_str() {
                "sha256" => 1,
                "sha384" => 2,
                "sha512" => 3,
                _ => return None,
            };
            // Base64, padded or not, in the standard or URL-safe alphabet.
            let digest = digest
                .trim_end_matches('=')
                .replace('-', "+")
                .replace('_', "/");
            let digest = base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(digest)
                .ok()?;
            Some((strength, digest))
        })
        .collect();
    let Some(strongest) = hashes.iter().map(|(strength, _)| *strength).max() else {
        return true;
    };
    let actual = match strongest {
        1 => sha2::Sha256::digest(bytes).to_vec(),
        2 => sha2::Sha384::digest(bytes).to_vec(),
        _ => sha2::Sha512::digest(bytes).to_vec(),
    };
    hashes
        .iter()
        .any(|(strength, digest)| *strength == strongest && *digest == actual)
}

/// An immutable preparation snapshot; subsequent src/base/async mutations and
/// detachment do not cancel or change an already-started external script.
pub(super) struct ExternalRequest {
    pub node: NodeId,
    pub url: Option<String>,
    pub asynchronous: bool,
    pub fetch: Fetch,
    /// A module script element, with the realm of its document.
    pub module: Option<(usize, ModuleRoot)>,
}

/// The root of a module script element's graph.
pub(super) enum ModuleRoot {
    /// An external module (`None` for an unresolvable `src`).
    Url(Option<String>),
    /// An inline module: its text, document line and base URL.
    Inline {
        code: String,
        line: u32,
        base: String,
    },
}

/// Lifecycle metadata belongs to the native element, including detached clones.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScriptFlags {
    pub parser_inserted: bool,
    pub started: bool,
    pub force_async: bool,
    /// Source line of a parser-created element's start tag; 0 when unknown.
    pub line: u32,
}
impl Default for ScriptFlags {
    fn default() -> Self {
        Self {
            parser_inserted: false,
            started: false,
            force_async: true,
            line: 0,
        }
    }
}
impl ScriptFlags {
    pub fn parser(line: u32) -> Self {
        Self {
            parser_inserted: true,
            force_async: false,
            line,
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
        fetch: Fetch,
    },
    /// `type=module`: deferred unless `async` (or inserted by script);
    /// `src` is None for an inline module.
    Module {
        src: Option<String>,
        code: String,
        line: u32,
        asynchronous: bool,
        integrity: Option<String>,
    },
    /// `type=importmap`: inline JSON, or an unsupported external map.
    ImportMap {
        code: String,
        external: bool,
    },
}

pub(super) fn is_script(document: &Document, node: NodeId) -> bool {
    matches!(document.get(node).map(|n| &n.kind), Some(NodeKind::Element(element))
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
    // Speculation rules are prefetch and prerender hints, which a user agent
    // may ignore: the script starts and does nothing.
    let speculation = kind == "speculationrules";
    let module = kind == "module";
    let import_map = kind == "importmap";
    if !speculation
        && !module
        && !import_map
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
    if speculation {
        return None;
    }
    let asynchronous = element.script.force_async || element.attr("async").is_some();
    let line = element.script.line;
    if module {
        // `nomodule` and `defer` do not apply to module scripts.
        return Some(Prepared::Module {
            src: element.attr("src").map(str::to_owned),
            code: text,
            line,
            asynchronous,
            integrity: element.attr("integrity").map(str::to_owned),
        });
    }
    if import_map {
        return Some(Prepared::ImportMap {
            external: element.attr("src").is_some(),
            code: text,
        });
    }
    if element.attr("nomodule").is_some() {
        return None;
    }
    if let Some(src) = element.attr("src") {
        return Some(Prepared::External {
            src: src.to_owned(),
            defer: element.attr("defer").is_some(),
            asynchronous,
            fetch: Fetch {
                integrity: element.attr("integrity").map(str::to_owned),
                charset: element.attr("charset").map(str::to_owned),
            },
        });
    }
    Some(Prepared::Inline(Source {
        code: text,
        node: Some(node),
        event: None,
        error: None,
        name: None,
        line,
        module: None,
        realm: None,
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
