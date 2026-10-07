//! Iterative HTML serialization using html5ever's escaping and raw-text rules.
use crate::dom::{Document, NodeId, NodeKind};
use html5ever::{
    QualName,
    serialize::{Serialize, SerializeOpts, Serializer, TraversalScope},
};
use std::io::{self, Write};

const MAX_SERIALIZED_BYTES: usize = 16 * 1024 * 1024;
struct BoundedOutput(Vec<u8>);
impl Write for BoundedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_SERIALIZED_BYTES.saturating_sub(self.0.len()) {
            return Err(io::Error::other("HTML serialization byte limit exceeded"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
struct HtmlTree<'a>(&'a Document, NodeId);
enum Step {
    Node(NodeId),
    End(QualName),
}
fn children_root(document: &Document, node: NodeId) -> NodeId {
    match &document.node(node).kind {
        NodeKind::Element(element) => element.template.unwrap_or(node),
        _ => node,
    }
}
impl Serialize for HtmlTree<'_> {
    fn serialize<S: Serializer>(
        &self,
        serializer: &mut S,
        scope: TraversalScope,
    ) -> io::Result<()> {
        let document = self.0;
        let mut pending = Vec::new();
        if scope == TraversalScope::IncludeNode {
            pending.push(Step::Node(self.1));
        } else {
            pending.extend(
                document
                    .children(children_root(document, self.1))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .map(Step::Node),
            );
        }
        while let Some(step) = pending.pop() {
            let node = match step {
                Step::End(name) => {
                    serializer.end_elem(name)?;
                    continue;
                }
                Step::Node(node) => node,
            };
            match &document.node(node).kind {
                NodeKind::Element(element) => {
                    serializer.start_elem(
                        element.name.clone(),
                        element.attrs.iter().map(|attr| (&attr.name, &*attr.value)),
                    )?;
                    pending.push(Step::End(element.name.clone()));
                }
                NodeKind::Text(text) => serializer.write_text(text)?,
                NodeKind::Comment(text) => serializer.write_comment(text)?,
                NodeKind::Doctype { name, .. } => serializer.write_doctype(name)?,
                NodeKind::ProcessingInstruction { target, data } => {
                    serializer.write_processing_instruction(target, data)?
                }
                NodeKind::Document | NodeKind::Fragment => {}
            }
            pending.extend(
                document
                    .children(children_root(document, node))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .map(Step::Node),
            );
        }
        Ok(())
    }
}
pub(super) fn inner(document: &Document, node: NodeId) -> anyhow::Result<String> {
    html(document, node, false)
}

pub(super) fn outer(document: &Document, node: NodeId) -> anyhow::Result<String> {
    html(document, node, true)
}

fn html(document: &Document, node: NodeId, outer: bool) -> anyhow::Result<String> {
    let context = match &document.node(node).kind {
        NodeKind::Element(element) => Some(element.name.clone()),
        _ if !outer && document.shadow_data(node).is_some() => None,
        _ => anyhow::bail!("not an element or shadow root"),
    };
    let mut output = BoundedOutput(Vec::new());
    html5ever::serialize(
        &mut output,
        &HtmlTree(document, node),
        SerializeOpts {
            traversal_scope: if outer {
                TraversalScope::IncludeNode
            } else {
                TraversalScope::ChildrenOnly(context)
            },
            ..Default::default()
        },
    )?;
    Ok(String::from_utf8(output.0)?)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn serialization_escapes_text_attributes_and_preserves_raw_text_and_templates() {
        let document = crate::parser::parse(br#"<div id=root><p title='a"&<>'>a&lt;&amp;&gt;&nbsp;</p><!--hello--><img src=x><template><b>Inert</b></template><script>const s = '<&>';</script></div>"#).unwrap();
        let root = document.get_element_by_id("root").unwrap();
        assert_eq!(
            inner(&document, root).unwrap(),
            "<p title=\"a&quot;&amp;&lt;&gt;\">a&lt;&amp;&gt;&nbsp;</p><!--hello--><img src=\"x\"><template><b>Inert</b></template><script>const s = '<&>';</script>"
        );
        let script = document.find_element("script").unwrap();
        assert_eq!(inner(&document, script).unwrap(), "const s = '<&>';");
        let template = document.find_element("template").unwrap();
        assert_eq!(inner(&document, template).unwrap(), "<b>Inert</b>");
    }
}
