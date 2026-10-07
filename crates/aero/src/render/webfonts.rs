//! `@font-face` loading: fetches the faces a document uses through the resource
//! channel, decodes them and makes them available to `Face::for_style`.
use crate::style::StyledDocument;
use crate::subresource::Subresources;
use aero_style::FontFamily;
use std::collections::HashSet;

/// Loads web fonts for families used by computed styles; others are never fetched.
pub fn load_web_fonts(
    doc: &crate::dom::Document,
    styled: &StyledDocument<'_>,
    resources: &mut Subresources<'_>,
) {
    // Characters present in the document decide which unicode-range subsets are needed.
    let mut chars: HashSet<char> = HashSet::new();
    let mut pending = vec![doc.root];
    while let Some(id) = pending.pop() {
        if let crate::dom::NodeKind::Text(t) = &doc.node(id).kind {
            chars.extend(t.chars());
        }
        let mut child = doc.node(id).last_child;
        while let Some(c) = child {
            pending.push(c);
            child = doc.node(c).previous_sibling;
        }
    }
    // (family, weight, italic) combinations in use; only their best-matching faces are fetched.
    let mut used: HashSet<(String, u16, bool)> = HashSet::new();
    for style in styled
        .tree
        .styles
        .values()
        .chain(styled.tree.pseudo_styles.values())
    {
        for family in style.font_family.iter() {
            if let FontFamily::Named(name) = family {
                used.insert((
                    name.to_ascii_lowercase(),
                    style.font_weight,
                    style.font_style != aero_style::FontStyle::Normal,
                ));
            }
        }
    }
    let score = |rule: &aero_style::stylesheet::FontFaceRule, weight: u16, italic: bool| -> u32 {
        let distance = if weight < rule.weight.0 {
            rule.weight.0 - weight
        } else {
            weight.saturating_sub(rule.weight.1)
        };
        (if rule.italic == italic { 0 } else { 10_000 }) + u32::from(distance)
    };
    let mut wanted: HashSet<usize> = HashSet::new();
    for (family, weight, italic) in &used {
        let candidates: Vec<usize> = (0..styled.font_faces.len())
            .filter(|&i| styled.font_faces[i].family.eq_ignore_ascii_case(family))
            .collect();
        if let Some(best) = candidates
            .iter()
            .map(|&i| score(&styled.font_faces[i], *weight, *italic))
            .min()
        {
            wanted.extend(
                candidates
                    .into_iter()
                    .filter(|&i| score(&styled.font_faces[i], *weight, *italic) == best),
            );
        }
    }
    let supported = |format: &Option<String>| {
        format.as_deref().is_none_or(|f| {
            matches!(
                f,
                "woff2"
                    | "woff"
                    | "truetype"
                    | "opentype"
                    | "woff2-variations"
                    | "truetype-variations"
            )
        })
    };
    // Each needed rule's sources in order: the first in a supported format that loads
    // wins (CSS Fonts §4.3). First sources decode together; a rule whose first
    // available source fails to decode then tries its later sources in turn.
    let mut rules = Vec::new();
    let mut first = Vec::new();
    for (index, rule) in styled.font_faces.iter().enumerate() {
        if !wanted.contains(&index) {
            continue;
        }
        let needed = rule.unicode_range.is_empty()
            || chars.iter().any(|c| {
                rule.unicode_range
                    .iter()
                    .any(|(a, b)| (*a..=*b).contains(&(*c as u32)))
            });
        if !needed {
            continue;
        }
        let urls: Vec<url::Url> = rule
            .sources
            .iter()
            .filter(|(_, format)| supported(format))
            .filter_map(|(source, _)| resources.resolve(source, None))
            .collect();
        if let Some((url, rest)) = urls.split_first()
            && let Some(bytes) = resources.get(url)
        {
            first.push(bytes);
            rules.push((rule, rest.to_vec()));
        }
    }
    let inputs: Vec<&[u8]> = first.iter().map(|b| &**b).collect();
    let ids = super::text::register_fonts_data(&inputs);
    let mut faces = Vec::new();
    for ((rule, rest), mut id) in rules.into_iter().zip(ids) {
        for url in rest {
            if id.is_some() {
                break;
            }
            let Some(bytes) = resources.get(&url) else {
                break;
            };
            id = super::text::register_font_data(&bytes);
        }
        if let Some(id) = id {
            faces.push(super::text::WebFace {
                family: rule.family.clone(),
                weight: rule.weight,
                italic: rule.italic,
                unicode_range: rule.unicode_range.clone(),
                id,
            });
        }
    }
    super::text::set_web_faces(faces);
}
