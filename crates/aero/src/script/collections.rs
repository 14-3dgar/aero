//! Live collection filters over the current ordinary DOM tree.
use crate::dom::{Document, NodeId, NodeKind};
use anyhow::Result;
use std::collections::HashSet;

fn tokens(value: &str) -> impl Iterator<Item = &str> {
    value
        .split([' ', '\t', '\n', '\r', '\u{c}'])
        .filter(|s| !s.is_empty())
}

pub(super) fn members(
    document: &Document,
    root: NodeId,
    mode: &str,
    query: &str,
) -> Result<Vec<NodeId>> {
    anyhow::ensure!(
        matches!(mode, "children" | "tag" | "class" | "name"),
        "unknown collection filter"
    );
    let classes: Vec<_> = tokens(query).collect();
    let quirks = matches!(document.quirks, html5ever::interface::QuirksMode::Quirks);
    let mut pending: Vec<_> = document.children(root).collect();
    pending.reverse();
    let mut matches = Vec::new();
    while let Some(node) = pending.pop() {
        if let NodeKind::Element(element) = &document.node(node).kind {
            let html = element.name.ns == html5ever::ns!(html);
            let matched = match mode {
                "children" => true,
                "tag" => {
                    query == "*"
                        || if html {
                            str::eq_ignore_ascii_case(&element.name.local, query)
                        } else if let Some(prefix) = &element.name.prefix {
                            query.strip_prefix(&**prefix).is_some_and(|suffix| {
                                suffix.strip_prefix(':') == Some(&*element.name.local)
                            })
                        } else {
                            &*element.name.local == query
                        }
                }
                "class" => {
                    !classes.is_empty()
                        && classes.iter().all(|class| {
                            tokens(element.attr("class").unwrap_or("")).any(|token| {
                                if quirks {
                                    token.eq_ignore_ascii_case(class)
                                } else {
                                    token == *class
                                }
                            })
                        })
                }
                "name" => html && element.attr("name") == Some(query),
                _ => unreachable!(),
            };
            if matched {
                matches.push(node);
            }
        }
        if mode != "children" {
            let mut child = document.node(node).last_child;
            while let Some(node) = child {
                pending.push(node);
                child = document.node(node).previous_sibling;
            }
        }
    }
    Ok(matches)
}

pub(super) fn names<'a>(document: &'a Document, members: &[NodeId]) -> Vec<(&'a str, NodeId)> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for &node in members {
        let NodeKind::Element(element) = &document.node(node).kind else {
            continue;
        };
        let html_name = (element.name.ns == html5ever::ns!(html))
            .then(|| element.attr("name"))
            .flatten();
        for name in element.attr("id").into_iter().chain(html_name) {
            if !name.is_empty() && seen.insert(name) {
                names.push((name, node));
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_preserve_tree_order_names_and_foreign_case() {
        assert_eq!(tokens("x\u{b}Y").collect::<Vec<_>>(), ["x\u{b}Y"]);
        let document = crate::parser::parse(br#"<!doctype html><div id=root class=x>
            <p id=first name=alias class="x Y"></p><svg><linearGradient id=foreign name=svgAlias class="x Y"></linearGradient></svg>
            <template><p id=inert class=x></p></template><p id=last name=first class="x\u{b}Y"></p></div>"#).unwrap();
        let root = document.get_element_by_id("root").unwrap();
        let items = members(&document, root, "class", "x Y").unwrap();
        assert_eq!(
            items,
            [
                document.get_element_by_id("first").unwrap(),
                document.get_element_by_id("foreign").unwrap()
            ]
        );
        assert!(members(&document, root, "class", "x y").unwrap().is_empty());
        assert!(members(&document, root, "class", " ").unwrap().is_empty());
        assert_eq!(members(&document, root, "tag", "P").unwrap().len(), 2);
        assert_eq!(
            members(&document, root, "tag", "linearGradient")
                .unwrap()
                .len(),
            1
        );
        assert!(
            members(&document, root, "tag", "lineargradient")
                .unwrap()
                .is_empty()
        );
        let all = members(&document, root, "tag", "*").unwrap();
        let names = names(&document, &all);
        assert_eq!(
            names.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["first", "alias", "foreign", "last"]
        );
        assert!(
            members(&document, root, "name", "svgAlias")
                .unwrap()
                .is_empty()
        );
        assert_eq!(members(&document, root, "children", "").unwrap().len(), 4);
    }
}
