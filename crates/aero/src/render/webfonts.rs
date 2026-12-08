//! `@font-face` loading: fetches the faces a document uses through the resource
//! channel, decodes them and makes them available to `Face::for_style`.
use crate::style::StyledDocument;
use crate::subresource::Subresources;
use aero_style::FontFamily;
use std::collections::HashSet;

/// Kept web font loading state for incremental layouts.
#[derive(Clone)]
pub(crate) struct WebFontsMemo {
    sheet_epoch: u64,
    res_gen: u64,
    web_faces_gen: u64,
    missing_urls: std::sync::Arc<[url::Url]>,
    chars_gen: u32,
    chars: Option<std::sync::Arc<DocumentChars>>,
    wanted_rules: std::sync::Arc<[bool]>,
    needed_rules: std::sync::Arc<[bool]>,
    used: std::sync::Arc<HashSet<(String, u16, bool)>>,
}

/// Loads web fonts for families used by computed styles; others are never fetched.
pub fn load_web_fonts(
    doc: &crate::dom::Document,
    styled: &StyledDocument<'_>,
    resources: &mut Subresources<'_>,
) {
    load_web_fonts_kept(doc, styled, resources, 0, None);
}

/// Incremental `load_web_fonts` reusing `prior`'s character set and loaded face
/// state when stylesheets, resources, and needed `@font-face` rules are unchanged.
pub(crate) fn load_web_fonts_kept(
    doc: &crate::dom::Document,
    styled: &StyledDocument<'_>,
    resources: &mut Subresources<'_>,
    res_gen: u64,
    prior: Option<&WebFontsMemo>,
) -> WebFontsMemo {
    let sheet_epoch = doc.sheet_epoch();
    let web_faces_gen = crate::render::text::web_faces_generation();
    // Fast path: when sheets, resources, and loaded faces are unchanged and
    // `styled` is incremental, check only the newly-styled elements. If none
    // introduces a new (family, weight, italic) tuple, reuse `prior` in O(dirty).
    if let Some(prior) = prior
        && prior.sheet_epoch == sheet_epoch
        && prior.web_faces_gen == web_faces_gen
        && styled.has_table()
    {
        let res_changed = prior.res_gen != res_gen;
        let missing_arrived =
            res_changed && prior.missing_urls.iter().any(|u| resources.get(u).is_some());
        if !missing_arrived {
            let mut seen_font: aero_style::FxHashSet<(usize, u16, bool)> = Default::default();
            let mut all_known = true;
            for style in styled
                .tree
                .styles
                .values()
                .chain(styled.tree.pseudo_styles.values())
            {
                let italic = style.font_style != aero_style::FontStyle::Normal;
                let ptr = style.font_family.as_ptr() as usize;
                if !seen_font.insert((ptr, style.font_weight, italic)) {
                    continue;
                }
                for family in style.font_family.iter() {
                    if let FontFamily::Named(name) = family {
                        if !styled
                            .font_faces
                            .iter()
                            .any(|r| r.family.eq_ignore_ascii_case(name))
                        {
                            continue;
                        }
                        let lower = name.to_ascii_lowercase();
                        if !prior.used.contains(&(lower, style.font_weight, italic)) {
                            all_known = false;
                            break;
                        }
                    }
                }
                if !all_known {
                    break;
                }
            }
            if all_known {
                let has_unloaded_unicode_rule = styled
                    .font_faces
                    .iter()
                    .enumerate()
                    .any(|(i, rule)| {
                        prior.wanted_rules.get(i).copied().unwrap_or(false)
                            && !prior.needed_rules.get(i).copied().unwrap_or(false)
                            && !rule.unicode_range.is_empty()
                    });
                if !has_unloaded_unicode_rule
                    || prior.chars.is_none()
                    || doc.subtree_generation(doc.root) <= prior.chars_gen
                {
                    if !res_changed {
                        for url in prior.missing_urls.iter() {
                            let _ = resources.get(url);
                        }
                    }
                    let mut next = prior.clone();
                    next.res_gen = res_gen;
                    return next;
                }
                // Only update `chars` incrementally over dirty subtrees and check
                // whether any newly-added character activates an unloaded wanted
                // `unicode-range` face — never re-scan all document styles!
                if let Some(prev) = &prior.chars {
                    let mut chars = (**prev).clone();
                    chars.update_incremental(doc, prior.chars_gen);
                    let any_new_rule = styled
                        .font_faces
                        .iter()
                        .enumerate()
                        .any(|(i, rule)| {
                            prior.wanted_rules.get(i).copied().unwrap_or(false)
                                && !prior.needed_rules.get(i).copied().unwrap_or(false)
                                && !rule.unicode_range.is_empty()
                                && rule
                                    .unicode_range
                                    .iter()
                                    .any(|&(a, b)| chars.any_in(a, b))
                        });
                    if !any_new_rule {
                        if !res_changed {
                            for url in prior.missing_urls.iter() {
                                let _ = resources.get(url);
                            }
                        }
                        let mut next = prior.clone();
                        next.res_gen = res_gen;
                        next.chars_gen = styled.generation;
                        next.chars = Some(std::sync::Arc::new(chars));
                        return next;
                    }
                }
            }
        }
    }
    // (family, weight, italic) combinations in use; only their best-matching faces are fetched.
    // Deduplicate by (font_family Arc ptr, weight, italic) first so shared styles avoid
    // hashing font family strings for every element on large documents.
    let mut seen_font: aero_style::FxHashSet<(usize, u16, bool)> = Default::default();
    let mut raw_used: aero_style::FxHashSet<(String, u16, bool)> = Default::default();
    styled.for_each_style(doc, |style| {
        let italic = style.font_style != aero_style::FontStyle::Normal;
        let ptr = style.font_family.as_ptr() as usize;
        if !seen_font.insert((ptr, style.font_weight, italic)) {
            return;
        }
        for family in style.font_family.iter() {
            if let FontFamily::Named(name) = family {
                raw_used.insert((name.to_ascii_lowercase(), style.font_weight, italic));
            }
        }
    });
    let used: HashSet<(String, u16, bool)> = raw_used.into_iter().collect();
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
    // Characters present in the document decide which unicode-range subsets
    // are needed (collected only when a wanted face has a range).
    let needs_chars = wanted
        .iter()
        .any(|&i| !styled.font_faces[i].unicode_range.is_empty());
    let chars = if needs_chars {
        let mut c = if let Some(prior) = prior
            && let Some(prev) = &prior.chars
        {
            let mut cloned = (**prev).clone();
            cloned.update_incremental(doc, prior.chars_gen);
            cloned
        } else {
            DocumentChars::collect(doc)
        };
        let _ = &mut c;
        Some(c)
    } else {
        None
    };
    let wanted_rules: Vec<bool> = (0..styled.font_faces.len())
        .map(|index| wanted.contains(&index))
        .collect();
    let needed_rules: Vec<bool> = styled
        .font_faces
        .iter()
        .enumerate()
        .map(|(index, rule)| {
            wanted_rules[index]
                && (rule.unicode_range.is_empty()
                    || chars.as_ref().is_some_and(|chars| {
                        rule.unicode_range
                            .iter()
                            .any(|&(a, b)| chars.any_in(a, b))
                    }))
        })
        .collect();

    let current_gen = super::text::web_faces_generation();
    if let Some(prior) = prior
        && prior.sheet_epoch == sheet_epoch
        && prior.web_faces_gen == current_gen
        && prior.needed_rules.as_ref() == needed_rules.as_slice()
    {
        let res_changed = prior.res_gen != res_gen;
        let missing_arrived =
            res_changed && prior.missing_urls.iter().any(|u| resources.get(u).is_some());
        if !missing_arrived {
            if !res_changed {
                for url in prior.missing_urls.iter() {
                    let _ = resources.get(url);
                }
            }
            return WebFontsMemo {
                sheet_epoch,
                res_gen,
                web_faces_gen: current_gen,
                missing_urls: std::sync::Arc::clone(&prior.missing_urls),
                chars_gen: styled.generation,
                chars: chars.map(std::sync::Arc::new),
                wanted_rules: std::sync::Arc::from(wanted_rules),
                needed_rules: std::sync::Arc::from(needed_rules),
                used: std::sync::Arc::new(used),
            };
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
    let mut missing_urls = Vec::new();
    for (index, rule) in styled.font_faces.iter().enumerate() {
        if !needed_rules[index] {
            continue;
        }
        let urls: Vec<url::Url> = rule
            .sources
            .iter()
            .filter(|(_, format)| supported(format))
            .filter_map(|(source, _)| resources.resolve(source, None))
            .collect();
        if let Some((url, rest)) = urls.split_first() {
            if let Some(bytes) = resources.get(url) {
                first.push(bytes);
                rules.push((rule, rest.to_vec()));
            } else {
                missing_urls.push(url.clone());
            }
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
                missing_urls.push(url);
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
    WebFontsMemo {
        sheet_epoch,
        res_gen,
        web_faces_gen: super::text::web_faces_generation(),
        missing_urls: std::sync::Arc::from(missing_urls),
        chars_gen: styled.generation,
        chars: chars.map(std::sync::Arc::new),
        wanted_rules: std::sync::Arc::from(wanted_rules),
        needed_rules: std::sync::Arc::from(needed_rules),
        used: std::sync::Arc::new(used),
    }
}

/// The characters of a document's rendered text: a bitset over the Basic
/// Multilingual Plane and a set for the rest.
#[derive(Clone)]
struct DocumentChars {
    bmp: Vec<u64>,
    astral: HashSet<u32>,
}

impl DocumentChars {
    fn collect(doc: &crate::dom::Document) -> Self {
        let mut chars = Self {
            bmp: vec![0; 0x10000 / 64],
            astral: HashSet::new(),
        };
        chars.scan_from(doc, 0);
        chars
    }

    fn update_incremental(&mut self, doc: &crate::dom::Document, since_gen: u32) {
        self.scan_from(doc, since_gen);
    }

    fn scan_from(&mut self, doc: &crate::dom::Document, since_gen: u32) {
        let mut pending = vec![doc.root];
        while let Some(id) = pending.pop() {
            if since_gen > 0 && doc.subtree_generation(id) <= since_gen {
                continue;
            }
            match &doc.node(id).kind {
                crate::dom::NodeKind::Text(t) => {
                    for c in t.chars() {
                        let c = c as u32;
                        if c < 0x10000 {
                            self.bmp[(c / 64) as usize] |= 1 << (c % 64);
                        } else {
                            self.astral.insert(c);
                        }
                    }
                }
                // Text that never renders (scripts can be megabytes).
                crate::dom::NodeKind::Element(e)
                    if matches!(&*e.name.local, "script" | "style" | "noscript" | "template") =>
                {
                    continue;
                }
                _ => {}
            }
            let mut child = doc.node(id).last_child;
            while let Some(c) = child {
                pending.push(c);
                child = doc.node(c).previous_sibling;
            }
        }
    }

    /// Whether a character in `[start, end]` occurs.
    fn any_in(&self, start: u32, end: u32) -> bool {
        if start < 0x10000 {
            let last = end.min(0xffff);
            let mut c = start;
            while c <= last {
                let word = self.bmp[(c / 64) as usize];
                if word == 0 {
                    c = (c / 64 + 1) * 64;
                    continue;
                }
                if word & (1 << (c % 64)) != 0 {
                    return true;
                }
                c += 1;
            }
        }
        end >= 0x10000 && self.astral.iter().any(|&c| (start..=end).contains(&c))
    }
}
