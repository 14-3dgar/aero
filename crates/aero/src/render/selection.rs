//! Text selection over painted text: the DOM caret position under a point,
//! the highlight of a selected range, and the selected text as shown.
//!
//! Text display items are fragments (words, runs) of their text node's
//! data after white-space collapsing and `text-transform`; each one is
//! matched back to the data in paint order to find the DOM offsets
//! (UTF-16 code units) of its characters.
use super::{DisplayItem, DisplayList, Face, Rect, ScrollOffsets, raster, text_width};
use crate::dom::{Document, NodeId, NodeKind};
use std::collections::HashMap;

/// Chrome's selection highlight (`::selection` default on Linux), drawn
/// under the text.
const HIGHLIGHT: [u8; 4] = [0x33, 0x90, 0xff, 0x66];

/// A selection as DOM boundary points, start before end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextRange {
    pub start: (NodeId, u32),
    pub end: (NodeId, u32),
}

/// A painted text fragment of a text node.
struct Run {
    item: usize,
    node: NodeId,
    x: f32,
    baseline: f32,
    size: f32,
    face: Face,
    letter_spacing: f32,
    /// The fragment's characters.
    chars: Vec<char>,
    /// DOM offset of each character boundary (`chars.len() + 1` entries).
    offsets: Vec<u32>,
    /// Viewport shift when painted (scroll containers, fixed boxes), and
    /// whether it is inside a transform (not hit by points).
    shift: (f32, f32),
    transformed: bool,
}

impl Run {
    /// Pen x of character boundary `k`.
    fn edge(&self, k: usize) -> f32 {
        if k == 0 {
            return self.x;
        }
        let prefix: String = self.chars[..k].iter().collect();
        self.x + text_width(&prefix, self.face, self.size) + self.letter_spacing * k as f32
    }
    fn right(&self) -> f32 {
        self.edge(self.chars.len())
    }
    /// Top and bottom of the fragment's line of text.
    fn band(&self) -> (f32, f32) {
        let (ascent, descent) = self.face.metrics(self.size);
        (self.baseline - ascent, self.baseline + descent)
    }
}

/// The text fragments of `list` with their DOM offsets, in paint order.
fn runs(list: &DisplayList, document: &Document, scroll: f32, offsets: &ScrollOffsets) -> Vec<Run> {
    let mut shifts = raster::Shifts::new(scroll);
    let mut transforms = 0usize;
    let mut found = Vec::new();
    for (index, item) in list.items.iter().enumerate() {
        match item {
            DisplayItem::PushFixed => shifts.push((0., scroll)),
            DisplayItem::PushScroll { node } => shifts.push_scroll(*node, offsets),
            // Sticky boxes paint where they would without sticking (close
            // enough for selecting their text).
            DisplayItem::PushSticky { .. } => shifts.push((0., 0.)),
            DisplayItem::PopSticky | DisplayItem::PopScroll => shifts.pop(),
            DisplayItem::PushTransform { .. } => transforms += 1,
            DisplayItem::PopTransform => transforms = transforms.saturating_sub(1),
            DisplayItem::Text {
                node,
                x,
                baseline,
                text,
                size,
                face,
                letter_spacing,
                ..
            } if matches!(
                document.get(*node).map(|n| &n.kind),
                Some(NodeKind::Text(_))
            ) =>
            {
                found.push(Run {
                    item: index,
                    node: *node,
                    x: *x,
                    baseline: *baseline,
                    size: *size,
                    face: *face,
                    letter_spacing: *letter_spacing,
                    chars: text.chars().collect(),
                    offsets: Vec::new(),
                    shift: shifts.scroll(),
                    transformed: transforms > 0,
                });
            }
            _ => {}
        }
    }
    // Text shadows repeat their fragment just before it, slightly offset:
    // those copies are not text of their own.
    let mut keep = vec![true; found.len()];
    for i in 0..found.len() {
        if let Some(next) = found[i + 1..].iter().find(|run| run.node == found[i].node) {
            let run = &found[i];
            let width = run.right() - run.x;
            if next.chars == run.chars
                && (next.x - run.x).abs() < width * 0.5
                && (next.baseline - run.baseline).abs() < run.size
                && (next.x, next.baseline) != (run.x, run.baseline)
            {
                keep[i] = false;
            }
        }
    }
    let mut kept = 0;
    found.retain(|_| {
        kept += 1;
        keep[kept - 1]
    });
    // Each node's fragments, matched against its data in paint order.
    let mut cursors: HashMap<NodeId, (Vec<char>, usize, u32)> = HashMap::new();
    for run in &mut found {
        let (data, at, unit) = cursors.entry(run.node).or_insert_with(|| {
            let data = match document.get(run.node).map(|n| &n.kind) {
                Some(NodeKind::Text(data)) => data.chars().collect(),
                _ => Vec::new(),
            };
            (data, 0, 0)
        });
        let space = |c: char| c.is_whitespace();
        let advance = |at: &mut usize, unit: &mut u32| {
            *unit += data[*at].len_utf16() as u32;
            *at += 1;
        };
        // White space the fragment does not show (collapsed, or the line
        // break it wrapped at) comes before it.
        if run.chars.first().is_none_or(|c| !space(*c)) {
            while *at < data.len() && space(data[*at]) {
                advance(at, unit);
            }
        }
        run.offsets.push(*unit);
        for c in &run.chars {
            if space(*c) {
                // A shown space stands for a run of collapsed white space.
                if *at < data.len() && space(data[*at]) {
                    advance(at, unit);
                    while *at < data.len() && space(data[*at]) && !matches!(c, '\n' | '\t') {
                        advance(at, unit);
                    }
                }
            } else if *at < data.len() {
                advance(at, unit);
            }
            run.offsets.push(*unit);
        }
    }
    found
}

/// The DOM caret position (text node, offset) nearest to viewport point
/// (`x`, `y`): on the line of text at that height, else on the nearest
/// line; None when the document shows no text.
pub fn caret_at(
    list: &DisplayList,
    document: &Document,
    x: f32,
    y: f32,
    scroll: f32,
    offsets: &ScrollOffsets,
) -> Option<(NodeId, u32)> {
    let runs = runs(list, document, scroll, offsets);
    let mut best: Option<(f32, f32, &Run)> = None;
    for run in runs
        .iter()
        .filter(|run| !run.transformed && !run.chars.is_empty())
    {
        let (px, py) = (x + run.shift.0, y + run.shift.1);
        let (top, bottom) = run.band();
        let dy = if py < top {
            top - py
        } else if py > bottom {
            py - bottom
        } else {
            0.
        };
        let (left, right) = (run.x, run.right());
        let dx = if px < left {
            left - px
        } else if px > right {
            px - right
        } else {
            0.
        };
        if best.is_none_or(|(by, bx, _)| (dy, dx) < (by, bx)) {
            best = Some((dy, dx, run));
        }
    }
    let (_, _, run) = best?;
    let px = x + run.shift.0;
    // The character boundary nearest to the point.
    let mut boundary = 0;
    let mut previous = run.edge(0);
    for k in 1..=run.chars.len() {
        let edge = run.edge(k);
        if px >= (previous + edge) / 2. {
            boundary = k;
        }
        previous = edge;
    }
    Some((run.node, run.offsets[boundary]))
}

/// Document-order keys of every node (pre-order index, and the index after
/// its subtree).
fn tree_order(document: &Document) -> HashMap<NodeId, (usize, usize)> {
    let mut order = HashMap::new();
    let mut index = 0;
    let mut stack = vec![(document.root, false)];
    let mut open: Vec<(NodeId, usize)> = Vec::new();
    while let Some((node, closing)) = stack.pop() {
        if closing {
            if let Some((id, start)) = open.pop() {
                order.insert(id, (start, index));
            }
            continue;
        }
        open.push((node, index));
        index += 1;
        stack.push((node, true));
        let children: Vec<NodeId> = document.children(node).collect();
        stack.extend(children.into_iter().rev().map(|child| (child, false)));
    }
    order
}

/// A boundary point as a comparable key: text positions by their node and
/// offset, element boundaries by the node they come before.
fn point_key(
    document: &Document,
    order: &HashMap<NodeId, (usize, usize)>,
    (node, offset): (NodeId, u32),
) -> Option<(usize, u32)> {
    let &(start, end) = order.get(&node)?;
    if matches!(document.get(node)?.kind, NodeKind::Text(_)) {
        return Some((start, offset));
    }
    Some(match document.children(node).nth(offset as usize) {
        Some(child) => (order.get(&child)?.0, 0),
        None => (end, 0),
    })
}

/// For each run, the selected part as character boundaries.
fn selected_parts(
    runs: &[Run],
    document: &Document,
    range: TextRange,
) -> Vec<(usize, std::ops::Range<usize>)> {
    let order = tree_order(document);
    let (Some(start), Some(end)) = (
        point_key(document, &order, range.start),
        point_key(document, &order, range.end),
    ) else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let Some(&(position, _)) = order.get(&run.node) else {
            continue;
        };
        let boundaries = run.offsets.len();
        let selected = |k: usize| {
            let key = (position, run.offsets[k]);
            key >= start && key <= end
        };
        let first = (0..boundaries).find(|&k| selected(k));
        let last = (0..boundaries).rev().find(|&k| selected(k));
        if let (Some(first), Some(last)) = (first, last)
            && last > first
        {
            parts.push((index, first..last));
        }
    }
    parts
}

/// Paints the highlight of `range` under its text in `list`.
pub fn highlight(list: &mut DisplayList, document: &Document, range: TextRange) {
    let runs = runs(list, document, 0., &ScrollOffsets::default());
    let parts = selected_parts(&runs, document, range);
    if parts.is_empty() {
        return;
    }
    let mut rects: HashMap<usize, Rect> = HashMap::new();
    let mut previous: Option<(f32, f32)> = None;
    for (index, part) in parts {
        let run = &runs[index];
        let (top, bottom) = run.band();
        let mut left = run.edge(part.start);
        let right = run.edge(part.end);
        // The space between selected words on a line is selected too.
        if part.start == 0
            && let Some((end, baseline)) = previous
            && (baseline - run.baseline).abs() < 0.5
            && end < left
            && left - end < run.size
        {
            left = end;
        }
        previous = (part.end == run.chars.len()).then_some((right, run.baseline));
        rects.insert(
            run.item,
            Rect {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
            },
        );
    }
    let items = std::mem::take(&mut list.items);
    list.items.reserve(items.len() + rects.len());
    for (index, item) in items.into_iter().enumerate() {
        if let Some(rect) = rects.remove(&index) {
            list.items.push(DisplayItem::Rect {
                rect,
                color: HIGHLIGHT,
            });
        }
        list.items.push(item);
    }
}

/// Find-in-page highlights: every match, and the active one.
const FOUND: [u8; 4] = [0xff, 0xef, 0x00, 0xb0];
const FOUND_ACTIVE: [u8; 4] = [0xff, 0x96, 0x32, 0xd0];

/// The matches of `query` (case-insensitive) in the shown text, as
/// (run, character range) parts per match.
fn find_parts(runs: &[Run], query: &str) -> Vec<Vec<(usize, std::ops::Range<usize>)>> {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let needle: Vec<char> = query.chars().map(fold).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    // The shown text, a space between fragments that do not touch, and
    // where each of its characters comes from.
    let mut text = Vec::new();
    let mut source: Vec<Option<(usize, usize)>> = Vec::new();
    let mut previous: Option<(f32, f32)> = None;
    for (index, run) in runs.iter().enumerate() {
        if let Some((right, baseline)) = previous
            && ((baseline - run.baseline).abs() > 0.5 || run.x - right > run.size * 0.2)
            && text.last() != Some(&' ')
        {
            text.push(' ');
            source.push(None);
        }
        for (k, c) in run.chars.iter().enumerate() {
            text.push(if c.is_whitespace() { ' ' } else { fold(*c) });
            source.push(Some((index, k)));
        }
        previous = Some((run.right(), run.baseline));
    }
    let mut matches = Vec::new();
    let mut at = 0;
    while at + needle.len() <= text.len() {
        if text[at..at + needle.len()] != needle[..] {
            at += 1;
            continue;
        }
        let mut parts: Vec<(usize, std::ops::Range<usize>)> = Vec::new();
        for (run, k) in source[at..at + needle.len()].iter().flatten() {
            match parts.last_mut() {
                Some((last, range)) if last == run && range.end == *k => range.end = k + 1,
                _ => parts.push((*run, *k..k + 1)),
            }
        }
        matches.push(parts);
        at += needle.len();
    }
    matches
}

/// The result of a search: how many matches, and where the active one is
/// (its top in document coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Found {
    pub count: usize,
    pub active_top: Option<f32>,
}

/// Counts the matches of `query` and locates match `active`.
pub fn find(list: &DisplayList, document: &Document, query: &str, active: usize) -> Found {
    let runs = runs(list, document, 0., &ScrollOffsets::default());
    let matches = find_parts(&runs, query);
    let active_top = matches
        .get(active)
        .and_then(|parts| parts.first())
        .map(|(run, _)| runs[*run].band().0);
    Found {
        count: matches.len(),
        active_top,
    }
}

/// Paints the find highlights of `query` under its matches.
pub fn highlight_found(list: &mut DisplayList, document: &Document, query: &str, active: usize) {
    let runs = runs(list, document, 0., &ScrollOffsets::default());
    let mut rects: HashMap<usize, Vec<DisplayItem>> = HashMap::new();
    for (index, parts) in find_parts(&runs, query).into_iter().enumerate() {
        let color = if index == active { FOUND_ACTIVE } else { FOUND };
        for (run, range) in parts {
            let run = &runs[run];
            let (top, bottom) = run.band();
            let left = run.edge(range.start);
            rects.entry(run.item).or_default().push(DisplayItem::Rect {
                rect: Rect {
                    x: left,
                    y: top,
                    width: run.edge(range.end) - left,
                    height: bottom - top,
                },
                color,
            });
        }
    }
    if rects.is_empty() {
        return;
    }
    let items = std::mem::take(&mut list.items);
    for (index, item) in items.into_iter().enumerate() {
        if let Some(found) = rects.remove(&index) {
            list.items.extend(found);
        }
        list.items.push(item);
    }
}

/// The nearest ancestor of `node` that is a block of text (by its HTML
/// element), and whether it keeps line breaks (`pre`).
fn paragraph(document: &Document, node: NodeId) -> (Option<NodeId>, bool) {
    const BLOCKS: &[&str] = &[
        "address",
        "article",
        "aside",
        "blockquote",
        "body",
        "caption",
        "dd",
        "details",
        "dialog",
        "div",
        "dl",
        "dt",
        "fieldset",
        "figcaption",
        "figure",
        "footer",
        "form",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hgroup",
        "html",
        "legend",
        "li",
        "main",
        "nav",
        "ol",
        "p",
        "pre",
        "section",
        "summary",
        "table",
        "td",
        "th",
        "tr",
        "ul",
    ];
    let mut current = document.get(node).and_then(|n| n.parent);
    while let Some(id) = current {
        let Some(item) = document.get(id) else {
            break;
        };
        if let NodeKind::Element(element) = &item.kind {
            let name = &*element.name.local;
            if BLOCKS.contains(&name) {
                return (Some(id), name == "pre");
            }
        }
        current = item.parent;
    }
    (None, false)
}

/// The text of `range` as it is shown: fragments in paint order, a space
/// between words and between the wrapped lines of a paragraph, a line
/// break between paragraphs.
pub fn selected_text(list: &DisplayList, document: &Document, range: TextRange) -> String {
    let runs = runs(list, document, 0., &ScrollOffsets::default());
    let mut text = String::new();
    let mut previous: Option<(f32, f32, f32, NodeId)> = None;
    for (index, part) in selected_parts(&runs, document, range) {
        let run = &runs[index];
        let left = run.edge(part.start);
        if let Some((right, baseline, size, node)) = previous {
            if (baseline - run.baseline).abs() > size * 0.5 {
                let (block, pre) = paragraph(document, run.node);
                if pre || block != paragraph(document, node).0 {
                    text.truncate(text.trim_end_matches(' ').len());
                    text.push('\n');
                } else if !text.ends_with(' ') {
                    text.push(' ');
                }
            } else if left - right > run.size * 0.2 && !text.ends_with(' ') {
                text.push(' ');
            }
        }
        text.extend(&run.chars[part.clone()]);
        previous = Some((run.edge(part.end), run.baseline, run.size, run.node));
    }
    text
}
