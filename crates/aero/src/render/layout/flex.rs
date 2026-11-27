//! Flex layout (CSS Flexbox §9, simplified).
use super::*;

// ---------------------------------------------------------------- flex layout

enum FlexSource<'a> {
    Element(BoxRef<'a>),
    /// Contiguous non-whitespace text wrapped in an anonymous flex item.
    Anonymous(Vec<Flow<'a>>),
}

struct FlexItem<'a> {
    source: FlexSource<'a>,
    style: &'a ComputedStyle,
    /// Resolved margins; `None` is `auto`.
    margin: [Option<f32>; 4],
    /// Padding + border along the main and cross axes.
    frame_main: f32,
    frame_cross: f32,
    base: f32,
    min_main: f32,
    max_main: f32,
    hypothetical: f32,
    target: f32,
    frozen: bool,
    /// Content-box cross size.
    cross: f32,
    first_baseline: Option<f32>,
    /// Display items laid out with the border box at the origin (shared with
    /// the flex item cache).
    items: std::sync::Arc<[DisplayItem]>,
    /// Positioned descendants for the enclosing stacking context, at the item's origin.
    chunks: Vec<super::Chunk>,
}

/// A laid-out flex item: display items and positioned descendants at the item's
/// origin, border-box height and first baseline.
type FlexItemOut = (
    std::sync::Arc<[DisplayItem]>,
    f32,
    Option<f32>,
    Vec<super::Chunk>,
);

impl FlexItem<'_> {
    fn margin_main(&self, row: bool) -> f32 {
        let m = |i: usize| self.margin[i].unwrap_or(0.);
        if row {
            m(LEFT) + m(RIGHT)
        } else {
            m(TOP) + m(BOTTOM)
        }
    }
    fn margin_cross(&self, row: bool) -> f32 {
        self.margin_main(!row)
    }
    fn outer_target(&self, row: bool) -> f32 {
        self.target + self.frame_main + self.margin_main(row)
    }
    fn outer_hypothetical(&self, row: bool) -> f32 {
        self.hypothetical + self.frame_main + self.margin_main(row)
    }
    fn outer_cross(&self, row: bool) -> f32 {
        self.cross + self.frame_cross + self.margin_cross(row)
    }
}

/// Whether a box is a scroll container (it has no content-based minimum).
fn scroll_container(s: &ComputedStyle) -> bool {
    let scrollable = |o| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
    scrollable(s.overflow_x) || scrollable(s.overflow_y)
}

fn content_size(s: &ComputedStyle, border_box: f32, frame: f32) -> f32 {
    match s.box_sizing {
        aero_style::BoxSizing::BorderBox => (border_box - frame).max(0.),
        aero_style::BoxSizing::ContentBox => border_box,
    }
}

/// A content width clamped by the box's `min-width`/`max-width` (lengths and percentages).
fn clamp_width(s: &ComputedStyle, width: f32, frame: f32, basis: f32) -> f32 {
    let mut w = width;
    if let Some(max) = s.max_width.resolve(basis) {
        w = w.min(content_size(s, max, frame));
    }
    if let Some(min) = s.min_width.resolve(basis) {
        w = w.max(content_size(s, min, frame));
    }
    w
}

impl<'a> Layout<'a> {
    fn flex_items(
        &mut self,
        e: BoxRef<'a>,
        container: &'a ComputedStyle,
        content_x: f32,
        content_top: f32,
    ) -> Vec<FlexSource<'a>> {
        let mut nodes = Vec::new();
        self.flat_children(e, &mut nodes, 0);
        let mut sources: Vec<(i32, FlexSource<'a>)> = Vec::new();
        let mut run: Vec<Flow<'a>> = Vec::new();
        let flush = |run: &mut Vec<Flow<'a>>, sources: &mut Vec<(i32, FlexSource<'a>)>| {
            let meaningful = run.iter().any(|&n| match n {
                Flow::Text(id) => {
                    matches!(&self.doc.node(id).kind, NodeKind::Text(t) if !is_collapsible_space(t))
                }
                _ => true,
            });
            if meaningful {
                sources.push((0, FlexSource::Anonymous(std::mem::take(run))));
            }
            run.clear();
        };
        for n in nodes {
            match n {
                Flow::Box(c) => {
                    flush(&mut run, &mut sources);
                    let cs = self.style(c);
                    if is_absolute(cs) {
                        self.defer_absolute(c, content_x, content_top);
                    } else {
                        sources.push((cs.order, FlexSource::Element(c)));
                    }
                }
                other => run.push(other),
            }
        }
        flush(&mut run, &mut sources);
        let _ = container;
        sources.sort_by_key(|(order, _)| *order);
        sources.into_iter().map(|(_, s)| s).collect()
    }

    /// Lays out an item with its border box at the origin; returns (border-box height, first baseline).
    fn flex_layout_item(
        &mut self,
        item: &FlexItem<'a>,
        container: &'a ComputedStyle,
        cb_width: f32,
        width: f32,
        height: Option<f32>,
        depth: usize,
    ) -> anyhow::Result<FlexItemOut> {
        // Flex layout measures items before the final pass (content-based basis, then
        // stretch), so nested flex containers would lay out each subtree 2^depth times.
        // A box laid out again with the same constraints replays its earlier result.
        let key = match item.source {
            FlexSource::Element(c)
                if self.caching && self.link.is_none() && self.abs_cb_order.is_none() =>
            {
                Some(super::FlexItemKey {
                    item: c,
                    cb_width: cb_width.to_bits(),
                    width: width.to_bits(),
                    height: height.map(f32::to_bits),
                    flex_cb_height: self.flex_cb_height.map(f32::to_bits),
                })
            }
            _ => None,
        };
        let cached = key
            .and_then(|k| self.flex_item_cache.get(&k))
            .cloned()
            .or_else(|| key.and_then(|k| self.recall_flex(k)));
        if let Some(cached) = cached {
            // Renumber anchors and tree order to what a fresh layout here would assign.
            let shift = self.next_anchor.wrapping_sub(cached.anchor);
            let order_shift = self.order.wrapping_sub(cached.order);
            let chunks = cached
                .chunks
                .iter()
                .map(|chunk| {
                    let mut chunk = chunk.clone();
                    chunk.order = chunk.order.wrapping_add(order_shift);
                    if chunk.cb_order != 0 {
                        chunk.cb_order = chunk.cb_order.wrapping_add(order_shift);
                    }
                    if shift != 0 && !chunk.items.is_empty() {
                        let items: std::sync::Arc<[DisplayItem]> =
                            std::mem::take(&mut chunk.items).into();
                        chunk.items.push(super::group(items, 0., 0., shift));
                    }
                    chunk
                })
                .collect();
            self.order += cached.order_delta;
            self.next_anchor += cached.anchor_delta;
            let items = if shift == 0 || cached.items.is_empty() {
                cached.items.clone()
            } else {
                std::sync::Arc::new([super::group(cached.items.clone(), 0., 0., shift)])
            };
            return Ok((items, cached.height, cached.baseline, chunks));
        }
        let (order, anchor) = (self.order, self.next_anchor);
        let deferred: usize = self.positioned.iter().map(Vec::len).sum();
        let start = self.items.len();
        self.bfcs.push(Vec::new());
        let (result, chunks) = self.scoped_chunks(|l| match &item.source {
            FlexSource::Element(c) => {
                let ml = item.margin[LEFT].unwrap_or(0.);
                // This cache holds the item's layout; the block cache would keep a
                // second copy under the same constraints.
                l.skip_block_cache = key.is_some();
                l.item_z_index = true;
                let out = l.block(
                    *c,
                    cb_width,
                    -ml,
                    0.,
                    Sizing {
                        width: Some(width),
                        height,
                        formatting_root: true,
                        cb_height: l.flex_cb_height,
                        content_offset: 0.,
                    },
                    depth,
                );
                l.item_z_index = false;
                out.map(|out| (out.height, out.first_baseline))
            }
            FlexSource::Anonymous(nodes) => l
                .inline(container, nodes, 0., width, 0., depth)
                .map(|out| (height.unwrap_or(out.height), out.first_baseline)),
        });
        self.bfcs.pop();
        let (height, baseline) = result?;
        let items: std::sync::Arc<[DisplayItem]> = self.items.drain(start..).collect();
        // Absolutely positioned descendants handed to an outer containing block are a
        // side effect a replay would lose; such items are not cached.
        let escaped = self.positioned.iter().map(Vec::len).sum::<usize>() != deferred;
        if let Some(key) = key
            && !escaped
            && self.abs_cb_order.is_none()
        {
            self.flex_item_cache.insert(
                key,
                std::rc::Rc::new(super::FlexItemLayout {
                    items: items.clone(),
                    height,
                    baseline,
                    order_delta: self.order - order,
                    anchor_delta: self.next_anchor - anchor,
                    anchor,
                    order,
                    chunks: chunks.clone(),
                }),
            );
        }
        Ok((items, height, baseline, chunks))
    }

    /// CSS Flexbox §9 (simplified). Returns (content height, first baseline) of the container.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flex(
        &mut self,
        e: BoxRef<'a>,
        s: &'a ComputedStyle,
        content_x: f32,
        content_top: f32,
        content_width: f32,
        definite_height: Option<f32>,
        height_limits: (f32, f32),
        depth: usize,
    ) -> anyhow::Result<(f32, Option<f32>)> {
        let saved_cb_height = std::mem::replace(&mut self.flex_cb_height, definite_height);
        let result = self.flex_inner(
            e,
            s,
            content_x,
            content_top,
            content_width,
            definite_height,
            height_limits,
            depth,
        );
        self.flex_cb_height = saved_cb_height;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn flex_inner(
        &mut self,
        e: BoxRef<'a>,
        s: &'a ComputedStyle,
        content_x: f32,
        content_top: f32,
        content_width: f32,
        definite_height: Option<f32>,
        height_limits: (f32, f32),
        depth: usize,
    ) -> anyhow::Result<(f32, Option<f32>)> {
        use aero_style::{Alignment as A, FlexDirection, FlexWrap};
        let row = matches!(
            s.flex_direction,
            FlexDirection::Row | FlexDirection::RowReverse
        );
        // In right-to-left text a row's main-start is the right edge.
        let rtl_row = row && s.direction == aero_style::Direction::Rtl;
        let reverse = matches!(
            s.flex_direction,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse
        ) != rtl_row;
        let mut main_size = if row {
            Some(content_width)
        } else {
            definite_height
        };
        let cross_size = if row {
            definite_height
        } else {
            Some(content_width)
        };
        let gap =
            |g: Option<ComputedLengthPercentage>, basis: f32| g.map_or(0., |g| g.resolve(basis));
        let gap_main = if row {
            gap(s.column_gap, content_width)
        } else {
            gap(s.row_gap, definite_height.unwrap_or(0.))
        };
        let gap_cross = if row {
            gap(s.row_gap, definite_height.unwrap_or(0.))
        } else {
            gap(s.column_gap, content_width)
        };

        // 1. Items with flex base and hypothetical main sizes.
        let mut items = Vec::new();
        for source in self.flex_items(e, s, content_x, content_top) {
            let es = match &source {
                FlexSource::Element(c) => self.style(*c),
                FlexSource::Anonymous(_) => s,
            };
            let anonymous = matches!(source, FlexSource::Anonymous(_));
            let margin = if anonymous {
                [Some(0.); 4]
            } else {
                es.margin.map(|m| m.resolve(content_width))
            };
            let (fh, fv) = if anonymous {
                (0., 0.)
            } else {
                let fv = es.border_width[TOP]
                    + es.border_width[BOTTOM]
                    + lp(es.padding[TOP], content_width)
                    + lp(es.padding[BOTTOM], content_width);
                (frame_h(es, content_width), fv)
            };
            let (frame_main, frame_cross) = if row { (fh, fv) } else { (fv, fh) };
            let main_prop = if row { es.width } else { es.height };
            // Intrinsic keywords give content sizes directly (row direction only).
            let element = match &source {
                FlexSource::Element(c) => Some(*c),
                FlexSource::Anonymous(_) => None,
            };
            let keyword = |layout: &Self, size: ComputedSize| match (element, size) {
                (Some(c), ComputedSize::Intrinsic(k)) if row => {
                    let available = (content_width - frame_main).max(0.);
                    Some(layout.keyword_width(c, k, available, depth + 1))
                }
                _ => None,
            };
            let specified_main = if anonymous {
                None
            } else if row {
                main_prop
                    .resolve(content_width)
                    .map(|w| content_size(es, w, frame_main))
                    .or_else(|| keyword(self, main_prop))
            } else {
                definite_px(main_prop).map(|h| content_size(es, h, frame_main))
            };
            let mut item = FlexItem {
                source,
                style: es,
                margin,
                frame_main,
                frame_cross,
                base: 0.,
                min_main: 0.,
                max_main: f32::INFINITY,
                hypothetical: 0.,
                target: 0.,
                frozen: false,
                cross: 0.,
                first_baseline: None,
                items: std::sync::Arc::new([]),
                chunks: Vec::new(),
            };
            let intrinsic = |layout: &Self, item: &FlexItem<'a>| match &item.source {
                // Replaced items: a percentage height of a definite container sets the
                // width through the aspect ratio.
                FlexSource::Element(c) => layout
                    .replaced_size(*c, 0., definite_height, None)
                    .map(|(w, _)| (w, w))
                    .unwrap_or_else(|| layout.intrinsic(*c, depth + 1)),
                FlexSource::Anonymous(nodes) => {
                    let mut acc = InlineIntrinsic::default();
                    for &n in nodes {
                        layout.inline_intrinsic(n, &mut acc, depth + 1);
                    }
                    acc.finish()
                }
            };
            // Column items need a width before their height can be measured.
            let column_width = |layout: &Self, item: &FlexItem<'a>| -> f32 {
                let available =
                    (content_width - item.margin_cross(false) - item.frame_cross).max(0.);
                let align = if item.style.align_self == A::Auto {
                    s.align_items
                } else {
                    item.style.align_self
                };
                let auto_width = anonymous || item.style.width.is_auto();
                let width = if let (false, Some(w)) =
                    (anonymous, item.style.width.resolve(content_width))
                {
                    content_size(item.style, w, item.frame_cross)
                } else if auto_width
                    && matches!(align, A::Normal | A::Stretch)
                    && item.margin[LEFT].is_some()
                    && item.margin[RIGHT].is_some()
                {
                    available
                } else {
                    let (min, max) = intrinsic(layout, item);
                    min.max(available).min(max)
                };
                if anonymous {
                    width
                } else {
                    clamp_width(item.style, width, item.frame_cross, content_width)
                }
            };
            let content_main = |layout: &mut Self, item: &FlexItem<'a>| -> anyhow::Result<f32> {
                if row {
                    Ok(intrinsic(layout, item).1)
                } else {
                    let width = column_width(layout, item);
                    let (_, height, _, _) =
                        layout.flex_layout_item(item, s, content_width, width, None, depth + 1)?;
                    Ok((height - item.frame_main).max(0.))
                }
            };
            let basis = match es.flex_basis {
                aero_style::ComputedFlexBasis::LengthPercentage(lp) if !anonymous => {
                    match (lp, main_size) {
                        (ComputedLengthPercentage::Px(v), _) => {
                            Some(content_size(es, v, frame_main))
                        }
                        (ComputedLengthPercentage::Percent(p), Some(m)) => {
                            Some(content_size(es, m * p / 100., frame_main))
                        }
                        _ => None,
                    }
                }
                aero_style::ComputedFlexBasis::Content => None,
                _ => specified_main,
            };
            item.base = match basis {
                Some(b) => b,
                None => content_main(self, &item)?,
            };
            // Min/max main sizes; `min-*: auto` is the content-based minimum for visible overflow.
            let (min_prop, max_prop) = if row {
                (es.min_width, es.max_width)
            } else {
                (es.min_height, es.max_height)
            };
            let resolve_px = |size: ComputedSize| {
                if row {
                    size.resolve(content_width)
                } else {
                    definite_px(size)
                }
            };
            item.max_main = if anonymous {
                f32::INFINITY
            } else {
                resolve_px(max_prop)
                    .map(|v| content_size(es, v, frame_main))
                    .or_else(|| keyword(self, max_prop))
                    .unwrap_or(f32::INFINITY)
            };
            item.min_main = if anonymous {
                0.
            } else if let Some(v) = resolve_px(min_prop) {
                content_size(es, v, frame_main)
            } else if let Some(v) = keyword(self, min_prop) {
                v
            } else if row && es.overflow_x == Overflow::Visible {
                let min_content = match &item.source {
                    FlexSource::Element(c) => {
                        match self.replaced_size(*c, 0., definite_height, None) {
                            Some((w, _)) => w,
                            None => self.content_intrinsic(*c, depth + 1).0,
                        }
                    }
                    FlexSource::Anonymous(_) => intrinsic(self, &item).0,
                };
                specified_main
                    .map_or(min_content, |sm| sm.min(min_content))
                    .min(item.max_main)
            } else if !row && !scroll_container(es) {
                // A column item's content size suggestion is its content
                // height at its width (CSS Flexbox §4.5); with no explicit
                // basis that is the base size just measured.
                let content = match basis {
                    None => item.base,
                    Some(_) => content_main(self, &item)?,
                };
                specified_main
                    .map_or(content, |sm| sm.min(content))
                    .min(item.max_main)
            } else {
                0.
            };
            item.hypothetical = item.base.min(item.max_main).max(item.min_main);
            item.target = item.hypothetical;
            items.push(item);
        }

        // An indefinite column container is sized by its content, clamped by
        // min/max-height (§9.2), and its items flex within that size: a
        // max-height shrinks them (a dialog's scrolling body), a min-height
        // grows them.
        if !row && main_size.is_none() && (height_limits.0 > 0. || height_limits.1.is_finite()) {
            let content: f32 = items.iter().map(|i| i.outer_hypothetical(row)).sum::<f32>()
                + gap_main * items.len().saturating_sub(1) as f32;
            let clamped = content.min(height_limits.1).max(height_limits.0);
            if clamped != content {
                main_size = Some(clamped);
            }
        }
        // 2. Lines.
        let wrap = s.flex_wrap != FlexWrap::Nowrap;
        let mut lines: Vec<std::ops::Range<usize>> = Vec::new();
        let mut start = 0;
        let mut used = 0.;
        for (i, item) in items.iter().enumerate() {
            let outer = item.outer_hypothetical(row);
            if wrap && i > start && main_size.is_some_and(|m| used + gap_main + outer > m + 0.01) {
                lines.push(start..i);
                start = i;
                used = 0.;
            }
            used += if i > start { gap_main } else { 0. } + outer;
        }
        if start < items.len() {
            lines.push(start..items.len());
        }

        // 3. Resolve flexible lengths.
        if let Some(main) = main_size {
            for line in &lines {
                resolve_flexible_lengths(&mut items[line.clone()], main, gap_main, row);
            }
        }

        // 4. Hypothetical cross sizes.
        for item in items.iter_mut() {
            let (width, height) = if row {
                (item.target, None)
            } else {
                let width = {
                    let es = item.style;
                    let available =
                        (content_width - item.margin_cross(false) - item.frame_cross).max(0.);
                    let align = if es.align_self == A::Auto {
                        s.align_items
                    } else {
                        es.align_self
                    };
                    let anonymous = matches!(item.source, FlexSource::Anonymous(_));
                    let width =
                        if let (false, Some(w)) = (anonymous, es.width.resolve(content_width)) {
                            content_size(es, w, item.frame_cross)
                        } else if (anonymous || es.width.is_auto())
                            && matches!(align, A::Normal | A::Stretch)
                            && item.margin[LEFT].is_some()
                            && item.margin[RIGHT].is_some()
                        {
                            available
                        } else {
                            let (min, max) = match &item.source {
                                FlexSource::Element(c) => self.intrinsic(*c, depth + 1),
                                FlexSource::Anonymous(_) => (available, available),
                            };
                            min.max(available).min(max)
                        };
                    if anonymous {
                        width
                    } else {
                        clamp_width(es, width, item.frame_cross, content_width)
                    }
                };
                (width, Some(item.target))
            };
            let (buffer, border_height, baseline, chunks) =
                self.flex_layout_item(item, s, content_width, width, height, depth + 1)?;
            item.items = buffer;
            item.chunks = chunks;
            item.first_baseline = baseline;
            item.cross = if row {
                (border_height - item.frame_cross).max(0.)
            } else {
                width
            };
            if !row {
                item.target = (border_height - item.frame_main).max(0.);
            }
        }

        // 5. Line cross sizes, align-content, stretch.
        let mut line_cross: Vec<f32> = lines
            .iter()
            .map(|line| {
                items[line.clone()]
                    .iter()
                    .map(|i| i.outer_cross(row))
                    .fold(0., f32::max)
            })
            .collect();
        if let (Some(cross), 1, false) = (cross_size, lines.len(), wrap) {
            line_cross[0] = cross;
        } else if row && !wrap && lines.len() == 1 {
            // A single line fills the container's cross size, which min/max-height clamp
            // even when the height is auto (CSS Flexbox §9.4 steps 8 and 15).
            let frame_v = s.border_width[TOP]
                + s.border_width[BOTTOM]
                + lp(s.padding[TOP], content_width)
                + lp(s.padding[BOTTOM], content_width);
            let content = |v: f32| content_size(s, v, frame_v);
            if let Some(max) = definite_px(s.max_height) {
                line_cross[0] = line_cross[0].min(content(max));
            }
            if let Some(min) = definite_px(s.min_height) {
                line_cross[0] = line_cross[0].max(content(min));
            }
        }
        let total_cross: f32 =
            line_cross.iter().sum::<f32>() + gap_cross * lines.len().saturating_sub(1) as f32;
        let mut line_offsets = Vec::with_capacity(lines.len());
        let free_cross = cross_size.map_or(0., |c| c - total_cross);
        let (mut offset, mut between) = (0., gap_cross);
        if wrap && free_cross > 0. && !lines.is_empty() {
            let n = lines.len() as f32;
            match s.align_content {
                A::Normal | A::Stretch => {
                    for c in &mut line_cross {
                        *c += free_cross / n;
                    }
                }
                A::Center => offset = free_cross / 2.,
                A::FlexEnd | A::End => offset = free_cross,
                A::SpaceBetween if n > 1. => between += free_cross / (n - 1.),
                A::SpaceAround => {
                    offset = free_cross / n / 2.;
                    between += free_cross / n;
                }
                A::SpaceEvenly => {
                    offset = free_cross / (n + 1.);
                    between += free_cross / (n + 1.);
                }
                _ => {}
            }
        }
        for c in &line_cross {
            line_offsets.push(offset);
            offset += c + between;
        }
        let used_cross = cross_size.unwrap_or(total_cross);
        if s.flex_wrap == FlexWrap::WrapReverse {
            for (o, c) in line_offsets.iter_mut().zip(&line_cross) {
                *o = used_cross - *o - c;
            }
        }

        // Stretch row items whose height is auto (column items were sized to the container width).
        if row {
            for (line, &cross) in lines.iter().zip(&line_cross) {
                for item in &mut items[line.clone()] {
                    let align = if item.style.align_self == A::Auto {
                        s.align_items
                    } else {
                        item.style.align_self
                    };
                    let auto_height = matches!(item.source, FlexSource::Anonymous(_))
                        || item.style.height.is_auto();
                    if matches!(align, A::Normal | A::Stretch)
                        && auto_height
                        && item.margin[TOP].is_some()
                        && item.margin[BOTTOM].is_some()
                    {
                        let mut stretched =
                            (cross - item.margin_cross(row) - item.frame_cross).max(0.);
                        if let Some(max) = definite_px(item.style.max_height) {
                            stretched =
                                stretched.min(content_size(item.style, max, item.frame_cross));
                        }
                        if (stretched - item.cross).abs() > 0.01 {
                            let height = stretched;
                            let (buffer, _, baseline, chunks) = self.flex_layout_item(
                                item,
                                s,
                                content_width,
                                item.target,
                                Some(height),
                                depth + 1,
                            )?;
                            item.items = buffer;
                            item.chunks = chunks;
                            item.first_baseline = baseline;
                            item.cross = height;
                        }
                    }
                }
            }
        }

        // 6. Main-axis and cross-axis positions.
        let mut container_main: f32 = 0.;
        let mut first_baseline = None;
        for ((line, &cross), &line_offset) in lines.iter().zip(&line_cross).zip(&line_offsets) {
            let line_items = &mut items[line.clone()];
            let n = line_items.len();
            let used: f32 = line_items.iter().map(|i| i.outer_target(row)).sum::<f32>()
                + gap_main * n.saturating_sub(1) as f32;
            let main = main_size.unwrap_or(used);
            let mut free = main - used;
            let (start_side, end_side) = match (row, rtl_row) {
                (true, false) => (LEFT, RIGHT),
                (true, true) => (RIGHT, LEFT),
                _ => (TOP, BOTTOM),
            };
            let autos = line_items
                .iter()
                .map(|i| {
                    i.margin[start_side].is_none() as usize + i.margin[end_side].is_none() as usize
                })
                .sum::<usize>();
            let auto_margin = if free > 0. && autos > 0 {
                let m = free / autos as f32;
                free = 0.;
                m
            } else {
                0.
            };
            let (mut pos, mut spacing) = (0., gap_main);
            if free > 0. {
                match s.justify_content {
                    A::FlexEnd | A::End | A::Right => pos = free,
                    A::Center => pos = free / 2.,
                    A::SpaceBetween if n > 1 => spacing += free / (n - 1) as f32,
                    A::SpaceAround => {
                        pos = free / n as f32 / 2.;
                        spacing += free / n as f32;
                    }
                    A::SpaceEvenly => {
                        pos = free / (n + 1) as f32;
                        spacing += free / (n + 1) as f32;
                    }
                    _ => {}
                }
            } else if free < 0. && matches!(s.justify_content, A::Center) {
                pos = free / 2.;
            }
            for item in line_items.iter_mut() {
                let m_start = item.margin[start_side].unwrap_or(auto_margin);
                let m_end = item.margin[end_side].unwrap_or(auto_margin);
                let size = item.target + item.frame_main;
                let mut border_main = pos + m_start;
                if reverse {
                    border_main = main - border_main - size;
                }
                pos += m_start + size + m_end + spacing;
                // Cross axis.
                let align = if item.style.align_self == A::Auto {
                    s.align_items
                } else {
                    item.style.align_self
                };
                let (c_start, c_end) = if row { (TOP, BOTTOM) } else { (LEFT, RIGHT) };
                let outer_cross = item.outer_cross(row);
                let free_c = cross - outer_cross;
                let c_autos =
                    item.margin[c_start].is_none() as u8 + item.margin[c_end].is_none() as u8;
                let cross_offset = if c_autos > 0 && free_c > 0. {
                    if item.margin[c_start].is_none() {
                        free_c / c_autos as f32
                    } else {
                        0.
                    }
                } else {
                    match align {
                        A::FlexEnd | A::End | A::SelfEnd => free_c,
                        A::Center => free_c / 2.,
                        _ => 0.,
                    }
                };
                let border_cross = line_offset + cross_offset + item.margin[c_start].unwrap_or(0.);
                let (dx, dy) = if row {
                    (content_x + border_main, content_top + border_cross)
                } else {
                    (content_x + border_cross, content_top + border_main)
                };
                if first_baseline.is_none() {
                    // The first item's baseline, or one synthesized from the bottom of
                    // its border box when it has none (CSS Flexbox §8.5, CSS Align §9.1).
                    let border_height = if row {
                        item.cross + item.frame_cross
                    } else {
                        item.target + item.frame_main
                    };
                    first_baseline = Some(item.first_baseline.unwrap_or(border_height) + dy);
                }
                if !item.items.is_empty() {
                    self.items
                        .push(super::group(std::mem::take(&mut item.items), dx, dy, 0));
                }
                self.place_chunks(std::mem::take(&mut item.chunks), dx, dy);
            }
            container_main = container_main.max(main);
        }
        let content_height = if row {
            definite_height.unwrap_or(used_cross)
        } else {
            definite_height.or(main_size).unwrap_or(container_main)
        };
        Ok((content_height, first_baseline))
    }
}

/// CSS Flexbox §9.7: distributes free space by flex factors, freezing min/max violators.
fn resolve_flexible_lengths(items: &mut [FlexItem<'_>], main: f32, gap: f32, row: bool) {
    let gaps = gap * items.len().saturating_sub(1) as f32;
    let used: f32 = items.iter().map(|i| i.outer_hypothetical(row)).sum::<f32>() + gaps;
    let growing = used < main;
    for item in items.iter_mut() {
        let factor = if growing {
            item.style.flex_grow
        } else {
            item.style.flex_shrink
        };
        item.target = item.hypothetical;
        item.frozen = factor == 0.
            || (growing && item.base > item.hypothetical)
            || (!growing && item.base < item.hypothetical);
    }
    for _ in 0..=items.len() {
        if items.iter().all(|i| i.frozen) {
            break;
        }
        let occupied: f32 = items
            .iter()
            .map(|i| if i.frozen { i.target } else { i.base } + i.frame_main + i.margin_main(row))
            .sum::<f32>()
            + gaps;
        let mut free = main - occupied;
        let unfrozen = || items.iter().filter(|i| !i.frozen);
        if growing {
            let sum: f32 = unfrozen().map(|i| i.style.flex_grow).sum();
            if sum < 1. {
                free *= sum;
            }
            for item in items.iter_mut().filter(|i| !i.frozen) {
                item.target = item.base
                    + if sum > 0. {
                        free * item.style.flex_grow / sum
                    } else {
                        0.
                    };
            }
        } else {
            let sum: f32 = unfrozen().map(|i| i.style.flex_shrink * i.base).sum();
            for item in items.iter_mut().filter(|i| !i.frozen) {
                let scaled = item.style.flex_shrink * item.base;
                item.target = item.base + if sum > 0. { free * scaled / sum } else { 0. };
            }
        }
        let mut violation = 0.;
        for item in items.iter_mut().filter(|i| !i.frozen) {
            let clamped = item.target.min(item.max_main).max(item.min_main).max(0.);
            violation += clamped - item.target;
            item.target = clamped;
        }
        for item in items.iter_mut().filter(|i| !i.frozen) {
            let at_min = item.target <= item.min_main + 0.001 && violation > 0.;
            let at_max = item.target >= item.max_main - 0.001 && violation < 0.;
            if violation == 0. || at_min || at_max {
                item.frozen = true;
            }
        }
    }
}
