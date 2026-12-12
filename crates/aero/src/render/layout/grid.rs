//! Grid layout (CSS Grid §8 placement, §11 track sizing; simplified).
use super::*;
use aero_style::grid::{AutoRepeat, Breadth, GridLine, TrackSize};
use aero_style::{Alignment as A, ComputedLengthPercentage as CLP};

type Track = TrackSize<CLP>;

enum GridSource<'a> {
    Element(BoxRef<'a>),
    Anonymous(Vec<Flow<'a>>),
}

/// A laid-out grid item: display items and positioned descendants at the item's
/// origin, border-box height and first baseline.
type GridItemOut = (Vec<DisplayItem>, f32, Option<f32>, Vec<super::Chunk>);

struct GridItem<'a> {
    source: GridSource<'a>,
    style: &'a ComputedStyle,
    rows: (usize, usize),
    cols: (usize, usize),
    /// Outer (margin-box) min/max-content widths.
    min_w: f32,
    max_w: f32,
    /// Outer minimum contribution for `auto` minimum tracks (CSS Grid §6.6): the
    /// specified `min-width`, or the min-content width unless it is a scroll container.
    minimum_w: f32,
    /// Outer height at the item's laid-out width.
    height: f32,
    items: Vec<DisplayItem>,
    /// Positioned descendants for the enclosing stacking context, at the item's origin.
    chunks: Vec<super::Chunk>,
    first_baseline: Option<f32>,
}

/// An axis placement before auto-placement: definite start or auto, plus span.
#[derive(Clone, Copy)]
struct Placement {
    start: Option<usize>,
    span: usize,
}

struct Axis<'s> {
    tracks: Vec<Track>,
    names: Vec<Vec<String>>,
    auto_tracks: &'s [Track],
    /// Number of explicit tracks.
    explicit: usize,
}

impl Axis<'_> {
    fn track(&self, i: usize) -> Track {
        if i < self.tracks.len() {
            self.tracks[i]
        } else if self.auto_tracks.is_empty() {
            TrackSize {
                min: Breadth::Auto,
                max: Breadth::Auto,
                fit_content: None,
            }
        } else {
            self.auto_tracks[(i - self.tracks.len()) % self.auto_tracks.len()]
        }
    }

    /// 0-based index of the `n`th (1-based, negative from the end) line named `name`.
    fn named_line(&self, name: &str, n: i32) -> Option<usize> {
        let lines: Vec<usize> = self
            .names
            .iter()
            .enumerate()
            .filter(|(_, ns)| ns.iter().any(|x| x == name))
            .map(|(i, _)| i)
            .collect();
        if lines.is_empty() {
            return None;
        }
        let index = if n > 0 {
            (n - 1) as usize
        } else {
            lines.len().checked_sub((-n) as usize)?
        };
        lines.get(index.min(lines.len() - 1)).copied()
    }
}

fn definite_breadth(b: Breadth<CLP>, basis: Option<f32>) -> Option<f32> {
    match b {
        Breadth::Length(CLP::Px(v)) => Some(v),
        Breadth::Length(lp) => basis.map(|b| lp.resolve(b)),
        _ => None,
    }
}

/// Expands `repeat(auto-fill|auto-fit, …)` for the available space.
fn expand_tracks(
    list: &aero_style::grid::ComputedTrackList,
    available: Option<f32>,
    gap: f32,
) -> (Vec<Track>, Vec<Vec<String>>) {
    let mut tracks = list.tracks.clone();
    let mut names = list.names.clone();
    if let Some((kind, index, repeat)) = &list.auto_repeat {
        let size = |t: &Track| {
            definite_breadth(t.max, available)
                .or(definite_breadth(t.min, available))
                .unwrap_or(0.)
        };
        let fixed: f32 = tracks.iter().map(size).sum::<f32>() + gap * tracks.len() as f32;
        let unit: f32 = repeat.iter().map(size).sum::<f32>() + gap * repeat.len() as f32;
        let count = match available {
            Some(avail) if unit > 0. => (((avail - fixed + gap) / unit).floor() as usize).max(1),
            _ => 1,
        }
        .min(1000);
        let _ = kind == &AutoRepeat::Fit;
        let mut inserted = Vec::new();
        for _ in 0..count {
            inserted.extend(repeat.iter().copied());
        }
        let at = (*index).min(tracks.len());
        tracks.splice(at..at, inserted.iter().copied());
        let at_names = (at + 1).min(names.len());
        names.splice(
            at_names..at_names,
            std::iter::repeat_n(Vec::new(), inserted.len()),
        );
    }
    while names.len() < tracks.len() + 1 {
        names.push(Vec::new());
    }
    (tracks, names)
}

/// Placement limits beyond those of the computed values (±10000 lines): items
/// start within the first 20000 tracks and span at most 1000, so a handful of
/// `span 2000000000` items cannot make placement or track sizing allocate for
/// billions of tracks.
const MAX_LINE_INDEX: usize = 2 * aero_style::grid::MAX_GRID_LINES as usize;
const MAX_SPAN: usize = 1000;

/// Resolves a start/end pair on one axis (§8.3).
fn resolve_lines(
    start: &GridLine,
    end: &GridLine,
    axis: &Axis<'_>,
    areas: &aero_style::grid::TemplateAreas,
    rows: bool,
) -> Placement {
    let area_line = |name: &str, is_start: bool| -> Option<usize> {
        if let Some(a) = areas.areas.iter().find(|a| a.name == name) {
            let (s, e) = if rows { a.rows } else { a.columns };
            return Some(if is_start { s } else { e });
        }
        let suffixed = format!("{name}-{}", if is_start { "start" } else { "end" });
        axis.named_line(&suffixed, 1)
            .or_else(|| axis.named_line(name, 1))
    };
    let line = |l: &GridLine, is_start: bool| -> Option<usize> {
        match l {
            GridLine::Line(n, None) => {
                let total = axis.explicit as i32 + 1;
                let index = if *n > 0 { n - 1 } else { total + n };
                Some(index.max(0) as usize)
            }
            GridLine::Line(n, Some(name)) => axis.named_line(name, *n),
            GridLine::Ident(name) => area_line(name, is_start),
            _ => None,
        }
        .map(|index| index.min(MAX_LINE_INDEX))
    };
    let span_of = |l: &GridLine| {
        if let GridLine::Span(n, _) = l {
            Some((*n as usize).min(MAX_SPAN))
        } else {
            None
        }
    };
    match (line(start, true), line(end, false)) {
        (Some(s), Some(e)) if e > s => Placement {
            start: Some(s),
            span: (e - s).min(MAX_SPAN),
        },
        (Some(s), Some(e)) if e < s => Placement {
            start: Some(e),
            span: (s - e).min(MAX_SPAN),
        },
        (Some(s), _) => Placement {
            start: Some(s),
            span: span_of(end).unwrap_or(1).max(1),
        },
        (None, Some(e)) => {
            let span = span_of(start).unwrap_or(1).max(1);
            Placement {
                start: Some(e.saturating_sub(span)),
                span,
            }
        }
        (None, None) => Placement {
            start: None,
            span: span_of(start).or(span_of(end)).unwrap_or(1).max(1),
        },
    }
}

/// Placed grid areas: for each major-axis track, the occupied minor-axis tracks
/// as sorted, disjoint `[start, end)` ranges. Memory and time grow with the
/// number of items and their major spans, not with how far out they are placed.
struct Occupancy {
    lines: Vec<Vec<(usize, usize)>>,
    columns: usize,
}

impl Occupancy {
    /// The end of an occupied range that overlaps the area, if any: no area of
    /// the same rows starting before it fits.
    fn blocker(&self, row: usize, col: usize, rows: usize, cols: usize) -> Option<usize> {
        let end = col + cols;
        for line in self.lines.iter().skip(row).take(rows) {
            let i = line.partition_point(|&(_, e)| e <= col);
            if let Some(&(s, e)) = line.get(i)
                && s < end
            {
                return Some(e);
            }
        }
        None
    }
    fn free(&self, row: usize, col: usize, rows: usize, cols: usize) -> bool {
        self.blocker(row, col, rows, cols).is_none()
    }
    /// The first column at or after `col` where the area fits in `row`.
    fn first_fit(&self, row: usize, mut col: usize, rows: usize, cols: usize) -> usize {
        while let Some(end) = self.blocker(row, col, rows, cols) {
            col = end;
        }
        col
    }
    fn mark(&mut self, row: usize, col: usize, rows: usize, cols: usize) {
        if self.lines.len() < row + rows {
            self.lines.resize(row + rows, Vec::new());
        }
        let (mut start, mut end) = (col, col + cols);
        for line in &mut self.lines[row..row + rows] {
            // Merge with the ranges it overlaps or touches.
            let first = line.partition_point(|&(_, e)| e < start);
            let last = line.partition_point(|&(s, _)| s <= end);
            if first < last {
                start = start.min(line[first].0);
                end = end.max(line[last - 1].1);
            }
            line.splice(first..last, [(start, end)]);
            (start, end) = (col, col + cols);
        }
        self.columns = self.columns.max(col + cols);
    }
}

/// Track sizes for one axis given per-item (track range, min contribution, max contribution).
/// An item's track span with its (minimum, min-content, max-content) contributions.
type Contribution = ((usize, usize), f32, f32, f32);

fn size_tracks(
    axis: &Axis<'_>,
    count: usize,
    available: Option<f32>,
    gap: f32,
    contributions: &[Contribution],
    stretch: bool,
) -> Vec<f32> {
    let gaps = gap * count.saturating_sub(1) as f32;
    let mut base = vec![0f32; count];
    let mut limit = vec![0f32; count];
    let mut flex = vec![0f32; count];
    for i in 0..count {
        let t = axis.track(i);
        let single: Vec<&Contribution> =
            contributions.iter().filter(|c| c.0 == (i, i + 1)).collect();
        let minimum = single.iter().map(|c| c.1).fold(0., f32::max);
        let min_c = single.iter().map(|c| c.2).fold(0., f32::max);
        let max_c = single.iter().map(|c| c.3).fold(0., f32::max);
        base[i] = match t.min {
            Breadth::Length(lp) => definite_breadth(Breadth::Length(lp), available).unwrap_or(0.),
            Breadth::MaxContent => max_c,
            Breadth::Fr(_) => 0.,
            Breadth::Auto => minimum,
            Breadth::MinContent => min_c,
        };
        limit[i] = match t.max {
            Breadth::Length(lp) => {
                definite_breadth(Breadth::Length(lp), available).unwrap_or(max_c)
            }
            Breadth::MinContent => min_c,
            Breadth::Fr(f) => {
                flex[i] = f;
                f32::INFINITY
            }
            Breadth::Auto | Breadth::MaxContent => max_c,
        };
        if let Some(fit) = t.fit_content {
            limit[i] = max_c.min(fit.resolve(available.unwrap_or(0.))).max(base[i]);
        }
        if limit[i] < base[i] {
            limit[i] = base[i];
        }
    }
    // Spanning items (outside flexible tracks) grow only the tracks of their
    // span whose sizing function is intrinsic, evenly (§11.5.3): base sizes
    // of intrinsic minimums (minimum contribution for `auto`, content
    // contributions for min-/max-content), then limits of intrinsic maximums.
    // Fixed tracks never grow, so an item spanning only those overflows.
    for &((s, e), minimum, min_c, max_c) in contributions.iter().filter(|c| c.0.1 - c.0.0 > 1) {
        let range = s..e.min(count);
        if range.is_empty() || range.clone().any(|i| flex[i] > 0.) {
            continue;
        }
        let span_gaps = gap * (range.len() - 1) as f32;
        let grow_base = |base: &mut Vec<f32>,
                         limit: &mut Vec<f32>,
                         wanted: f32,
                         pick: fn(Breadth<CLP>) -> bool| {
            let targets: Vec<usize> = range.clone().filter(|&i| pick(axis.track(i).min)).collect();
            let have: f32 = range.clone().map(|i| base[i]).sum::<f32>() + span_gaps;
            if targets.is_empty() || wanted <= have {
                return;
            }
            let extra = (wanted - have) / targets.len() as f32;
            for i in targets {
                base[i] += extra;
                limit[i] = limit[i].max(base[i]);
            }
        };
        grow_base(&mut base, &mut limit, minimum, |b| {
            matches!(b, Breadth::Auto | Breadth::MinContent | Breadth::MaxContent)
        });
        grow_base(&mut base, &mut limit, min_c, |b| {
            matches!(b, Breadth::MinContent | Breadth::MaxContent)
        });
        grow_base(&mut base, &mut limit, max_c, |b| {
            matches!(b, Breadth::MaxContent)
        });
        let targets: Vec<usize> = range
            .clone()
            .filter(|&i| {
                let t = axis.track(i);
                t.fit_content.is_some()
                    || matches!(
                        t.max,
                        Breadth::Auto | Breadth::MinContent | Breadth::MaxContent
                    )
            })
            .collect();
        let have: f32 = range.clone().map(|i| limit[i]).sum::<f32>() + span_gaps;
        if !targets.is_empty() && max_c > have {
            let extra = (max_c - have) / targets.len() as f32;
            for i in targets {
                limit[i] += extra;
            }
        }
    }
    let mut sizes = base.clone();
    // Grow non-flexible tracks toward their limits with the free space.
    if let Some(avail) = available {
        let mut free = avail - sizes.iter().sum::<f32>() - gaps;
        for _ in 0..count.max(1) {
            if free <= 0.01 {
                break;
            }
            let growable: Vec<usize> = (0..count)
                .filter(|&i| flex[i] == 0. && limit[i].is_finite() && sizes[i] < limit[i])
                .collect();
            if growable.is_empty() {
                break;
            }
            let share = free / growable.len() as f32;
            for i in growable {
                let grow = share.min(limit[i] - sizes[i]);
                sizes[i] += grow;
                free -= grow;
            }
        }
    } else {
        for i in 0..count {
            if limit[i].is_finite() {
                sizes[i] = limit[i];
            }
        }
    }
    // Flexible tracks share what remains (§11.7), never below their base size.
    let total_flex: f32 = flex.iter().sum();
    if total_flex > 0. {
        match available {
            Some(avail) => {
                let mut inflexible = vec![false; count];
                for _ in 0..count {
                    let used: f32 = (0..count)
                        .filter(|&i| flex[i] == 0. || inflexible[i])
                        .map(|i| sizes[i])
                        .sum::<f32>()
                        + gaps;
                    let sum: f32 = (0..count)
                        .filter(|&i| flex[i] > 0. && !inflexible[i])
                        .map(|i| flex[i])
                        .sum();
                    let unit = (avail - used).max(0.) / sum.max(1.);
                    let mut changed = false;
                    for i in 0..count {
                        if flex[i] > 0. && !inflexible[i] {
                            if flex[i] * unit < base[i] {
                                inflexible[i] = true;
                                sizes[i] = base[i];
                                changed = true;
                            } else {
                                sizes[i] = flex[i] * unit;
                            }
                        }
                    }
                    if !changed {
                        break;
                    }
                }
            }
            None => {
                // Indefinite (§11.7.1): the unit is the largest of each flexible track's
                // base size per fr and, for each item crossing a flexible track, the
                // space its max-content contribution leaves past the inflexible tracks
                // and gaps it spans, per fr spanned (a flex sum below 1 counts as 1).
                let tracks = (0..count)
                    .filter(|&i| flex[i] > 0.)
                    .map(|i| base[i] / flex[i].max(1.));
                let items = contributions.iter().filter_map(|&((s, e), _, _, max_c)| {
                    let range = s..e.min(count);
                    let fr: f32 = range.clone().map(|i| flex[i]).sum();
                    if fr <= 0. {
                        return None;
                    }
                    let fixed: f32 = range
                        .clone()
                        .filter(|&i| flex[i] == 0.)
                        .map(|i| sizes[i])
                        .sum();
                    let span_gaps = gap * range.len().saturating_sub(1) as f32;
                    Some((max_c - fixed - span_gaps).max(0.) / fr.max(1.))
                });
                let unit = tracks.chain(items).fold(0., f32::max);
                for i in 0..count {
                    if flex[i] > 0. {
                        sizes[i] = (flex[i] * unit).max(base[i]);
                    }
                }
            }
        }
    } else if stretch && let Some(avail) = available {
        // `normal`/`stretch` content alignment grows `auto` tracks to fill the container.
        let free = avail - sizes.iter().sum::<f32>() - gaps;
        let autos: Vec<usize> = (0..count)
            .filter(|&i| matches!(axis.track(i).max, Breadth::Auto))
            .collect();
        if free > 0. && !autos.is_empty() {
            let share = free / autos.len() as f32;
            for i in autos {
                sizes[i] += share;
            }
        }
    }
    sizes
}

/// Offsets of each track start, applying content distribution.
fn track_offsets(sizes: &[f32], gap: f32, available: Option<f32>, alignment: A) -> Vec<f32> {
    let n = sizes.len();
    let used = sizes.iter().sum::<f32>() + gap * n.saturating_sub(1) as f32;
    let free = available.map_or(0., |a| (a - used).max(0.));
    let (mut pos, mut between) = (0., gap);
    if free > 0. && n > 0 {
        match alignment {
            A::Center => pos = free / 2.,
            A::End | A::FlexEnd | A::Right => pos = free,
            A::SpaceBetween if n > 1 => between += free / (n - 1) as f32,
            A::SpaceAround => {
                pos = free / n as f32 / 2.;
                between += free / n as f32;
            }
            A::SpaceEvenly => {
                pos = free / (n + 1) as f32;
                between += free / (n + 1) as f32;
            }
            _ => {}
        }
    }
    let mut out = Vec::with_capacity(n + 1);
    for size in sizes {
        out.push(pos);
        pos += size + between;
    }
    out.push(pos - between);
    out
}

impl<'a> Layout<'a> {
    /// In-flow grid items in order-modified document order, plus absolutely positioned children.
    fn grid_sources(&self, e: BoxRef<'a>) -> (Vec<GridSource<'a>>, Vec<BoxRef<'a>>) {
        let mut absolutes = Vec::new();
        let mut nodes = Vec::new();
        self.flat_children(e, &mut nodes, 0);
        let mut sources: Vec<(i32, GridSource<'a>)> = Vec::new();
        let mut run: Vec<Flow<'a>> = Vec::new();
        let flush = |run: &mut Vec<Flow<'a>>,
                     sources: &mut Vec<(i32, GridSource<'a>)>,
                     layout: &Self| {
            let meaningful = run.iter().any(|&n| match n {
                Flow::Text(id) => matches!(&layout.doc.node(id).kind, NodeKind::Text(t) if !is_collapsible_space(t)),
                _ => true,
            });
            if meaningful {
                sources.push((0, GridSource::Anonymous(std::mem::take(run))));
            }
            run.clear();
        };
        for n in nodes {
            match n {
                Flow::Box(c) => {
                    flush(&mut run, &mut sources, self);
                    let cs = self.style(c);
                    if is_absolute(cs) {
                        absolutes.push(c);
                    } else {
                        sources.push((cs.order, GridSource::Element(c)));
                    }
                }
                other => run.push(other),
            }
        }
        flush(&mut run, &mut sources, self);
        sources.sort_by_key(|(order, _)| *order);
        (sources.into_iter().map(|(_, s)| s).collect(), absolutes)
    }

    #[allow(clippy::too_many_arguments)]
    fn grid_item_layout(
        &mut self,
        item: &GridItem<'a>,
        container: &'a ComputedStyle,
        cb_width: f32,
        width: f32,
        height: Option<f32>,
        cb_height: Option<f32>,
        depth: usize,
    ) -> anyhow::Result<GridItemOut> {
        let start = self.items.len();
        self.bfcs.push(Vec::new());
        let (result, chunks) = self.scoped_chunks(|l| match &item.source {
            GridSource::Element(c) => {
                let ml = item.style.margin[LEFT].resolve(cb_width).unwrap_or(0.);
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
                        cb_height,
                        content_offset: 0.,
                    },
                    depth,
                );
                l.item_z_index = false;
                out.map(|out| (out.height, out.first_baseline))
            }
            GridSource::Anonymous(nodes) => l
                .inline(container, nodes, 0., width, 0., depth)
                .map(|out| (height.unwrap_or(out.height), out.first_baseline)),
        });
        self.bfcs.pop();
        let (h, baseline) = result?;
        Ok((self.items.drain(start..).collect(), h, baseline, chunks))
    }

    fn grid_axes(
        &self,
        s: &'a ComputedStyle,
        width: Option<f32>,
        height: Option<f32>,
    ) -> (Axis<'a>, Axis<'a>, f32, f32) {
        let col_gap = s.column_gap.map_or(0., |g| g.resolve(width.unwrap_or(0.)));
        let row_gap = s.row_gap.map_or(0., |g| g.resolve(height.unwrap_or(0.)));
        let (ct, cn) = expand_tracks(&s.grid_template_columns, width, col_gap);
        let (rt, rn) = expand_tracks(&s.grid_template_rows, height, row_gap);
        let areas = &s.grid_template_areas;
        let cols = Axis {
            explicit: ct.len().max(areas.columns),
            tracks: ct,
            names: cn,
            auto_tracks: &s.grid_auto_columns,
        };
        let rows = Axis {
            explicit: rt.len().max(areas.rows),
            tracks: rt,
            names: rn,
            auto_tracks: &s.grid_auto_rows,
        };
        (cols, rows, col_gap, row_gap)
    }

    /// Places items; returns them with track ranges and the grid size (rows, columns).
    fn grid_place(
        &self,
        e: BoxRef<'a>,
        s: &'a ComputedStyle,
        cols: &Axis<'a>,
        rows: &Axis<'a>,
        depth: usize,
    ) -> (Vec<GridItem<'a>>, usize, usize, Vec<BoxRef<'a>>) {
        let areas = &s.grid_template_areas;
        let column_flow = s.grid_auto_flow.column;
        let mut occupancy = Occupancy {
            lines: Vec::new(),
            columns: cols.explicit,
        };
        let mut items = Vec::new();
        let mut pending = Vec::new();
        let (sources, absolutes) = self.grid_sources(e);
        for source in sources {
            let style = match &source {
                GridSource::Element(c) => self.style(*c),
                GridSource::Anonymous(_) => s,
            };
            let (row, col) = match &source {
                GridSource::Element(_) => (
                    resolve_lines(
                        &style.grid_row_start,
                        &style.grid_row_end,
                        rows,
                        areas,
                        true,
                    ),
                    resolve_lines(
                        &style.grid_column_start,
                        &style.grid_column_end,
                        cols,
                        areas,
                        false,
                    ),
                ),
                GridSource::Anonymous(_) => (
                    Placement {
                        start: None,
                        span: 1,
                    },
                    Placement {
                        start: None,
                        span: 1,
                    },
                ),
            };
            let (min_w, max_w) = match &source {
                GridSource::Element(c) => self.outer_intrinsic(*c, depth + 1),
                GridSource::Anonymous(nodes) => {
                    let mut acc = InlineIntrinsic::default();
                    for &n in nodes {
                        self.inline_intrinsic(n, &mut acc, depth + 1);
                    }
                    acc.finish()
                }
            };
            let minimum_w = match &source {
                GridSource::Element(_) => {
                    let box_frame = frame_h(style, 0.);
                    let margins = style.margin[LEFT].resolve(0.).unwrap_or(0.)
                        + style.margin[RIGHT].resolve(0.).unwrap_or(0.);
                    match style.min_width {
                        ComputedSize::LengthPercentage(lp) => {
                            let v = lp.resolve(0.);
                            margins
                                + match style.box_sizing {
                                    aero_style::BoxSizing::BorderBox => v.max(box_frame),
                                    aero_style::BoxSizing::ContentBox => v + box_frame,
                                }
                        }
                        // Scroll containers have no content-based automatic minimum.
                        ComputedSize::Auto if style.overflow_x != Overflow::Visible => {
                            box_frame + margins
                        }
                        ComputedSize::Auto | ComputedSize::Intrinsic(_) => min_w,
                    }
                }
                GridSource::Anonymous(_) => min_w,
            };
            let item = GridItem {
                source,
                style,
                rows: (0, 0),
                cols: (0, 0),
                min_w,
                max_w,
                minimum_w,
                height: 0.,
                items: Vec::new(),
                chunks: Vec::new(),
                first_baseline: None,
            };
            // Transpose so that the auto-flow direction is always "rows".
            let (major, minor) = if column_flow { (col, row) } else { (row, col) };
            if let (Some(r), Some(c)) = (major.start, minor.start) {
                occupancy.mark(r, c, major.span, minor.span);
                items.push((item, r, c, major.span, minor.span));
            } else {
                pending.push((item, major, minor));
            }
        }
        let minor_count = |o: &Occupancy| {
            if column_flow {
                rows.explicit.max(o.columns)
            } else {
                cols.explicit.max(o.columns)
            }
        };
        let (mut cursor_r, mut cursor_c) = (0usize, 0usize);
        for (item, major, minor) in pending {
            let width = minor_count(&occupancy).max(minor.span).max(1);
            let (r, c) = match (major.start, minor.start) {
                (Some(r), None) => (r, occupancy.first_fit(r, 0, major.span, minor.span)),
                (None, Some(c)) => {
                    let mut r = if c < cursor_c { cursor_r + 1 } else { cursor_r };
                    if s.grid_auto_flow.dense {
                        r = 0;
                    }
                    while !occupancy.free(r, c, major.span, minor.span) {
                        r += 1;
                    }
                    (r, c)
                }
                _ => {
                    let (mut r, mut c) = if s.grid_auto_flow.dense {
                        (0, 0)
                    } else {
                        (cursor_r, cursor_c)
                    };
                    loop {
                        if c + minor.span > width {
                            r += 1;
                            c = 0;
                            continue;
                        }
                        match occupancy.blocker(r, c, major.span, minor.span) {
                            None => break,
                            Some(end) => c = end,
                        }
                    }
                    (r, c)
                }
            };
            occupancy.mark(r, c, major.span, minor.span);
            cursor_r = r;
            cursor_c = c + minor.span;
            items.push((item, r, c, major.span, minor.span));
        }
        let major_count = occupancy.lines.len();
        let mut row_count = 0;
        let mut col_count = 0;
        let placed = items
            .into_iter()
            .map(|(mut item, r, c, rs, cs)| {
                let (rows_range, cols_range) = if column_flow {
                    ((c, c + cs), (r, r + rs))
                } else {
                    ((r, r + rs), (c, c + cs))
                };
                item.rows = rows_range;
                item.cols = cols_range;
                row_count = row_count.max(rows_range.1);
                col_count = col_count.max(cols_range.1);
                item
            })
            .collect();
        let _ = major_count;
        (
            placed,
            row_count.max(rows.explicit),
            col_count.max(cols.explicit),
            absolutes,
        )
    }

    /// Grid container (min, max) content widths.
    pub(super) fn grid_intrinsic(&self, e: BoxRef<'a>, depth: usize) -> (f32, f32) {
        let s = self.style(e);
        let (cols, rows, col_gap, _) = self.grid_axes(s, None, None);
        let (items, _, col_count, _) = self.grid_place(e, s, &cols, &rows, depth);
        let mins: Vec<_> = items
            .iter()
            .map(|i| (i.cols, i.minimum_w, i.min_w, i.min_w))
            .collect();
        let maxs: Vec<_> = items
            .iter()
            .map(|i| (i.cols, i.minimum_w, i.min_w, i.max_w))
            .collect();
        let gaps = col_gap * col_count.saturating_sub(1) as f32;
        let min: f32 = size_tracks(&cols, col_count, Some(0.), col_gap, &mins, false)
            .iter()
            .sum::<f32>()
            + gaps;
        let max: f32 = size_tracks(&cols, col_count, None, col_gap, &maxs, false)
            .iter()
            .sum::<f32>()
            + gaps;
        (min, max.max(min))
    }

    /// Lays out the grid in the container's content box. Returns (content height, first baseline).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn grid(
        &mut self,
        e: BoxRef<'a>,
        s: &'a ComputedStyle,
        content_x: f32,
        content_top: f32,
        content_width: f32,
        definite_height: Option<f32>,
        depth: usize,
    ) -> anyhow::Result<(f32, Option<f32>)> {
        let (cols, rows, col_gap, row_gap) =
            self.grid_axes(s, Some(content_width), definite_height);
        let (mut items, row_count, col_count, absolutes) =
            self.grid_place(e, s, &cols, &rows, depth);
        for c in absolutes {
            self.defer_absolute(c, content_x, content_top);
        }
        let contributions: Vec<_> = items
            .iter()
            .map(|i| (i.cols, i.minimum_w, i.min_w, i.max_w))
            .collect();
        let stretch_cols = matches!(s.justify_content, A::Normal | A::Stretch);
        let col_sizes = size_tracks(
            &cols,
            col_count,
            Some(content_width),
            col_gap,
            &contributions,
            stretch_cols,
        );
        let col_offsets =
            track_offsets(&col_sizes, col_gap, Some(content_width), s.justify_content);
        let stretch_rows =
            definite_height.is_some() && matches!(s.align_content, A::Normal | A::Stretch);
        // The grid area height before row sizing, when it doesn't depend on the items:
        // fixed rows, or the only row of a definite-height grid that stretches it.
        let known_area_height = |rows_span: (usize, usize)| -> Option<f32> {
            if row_count == 1 && stretch_rows {
                return definite_height;
            }
            let mut total = row_gap * (rows_span.1 - rows_span.0).saturating_sub(1) as f32;
            for i in rows_span.0..rows_span.1 {
                let track = rows.track(i);
                let min = definite_breadth(track.min, definite_height)?;
                let max = definite_breadth(track.max, definite_height)?;
                if (min - max).abs() > 0.01 {
                    return None;
                }
                total += min;
            }
            Some(total)
        };
        // Lay out items at their column widths to get heights.
        for item in &mut items {
            let area = (col_offsets[item.cols.1]
                - col_offsets[item.cols.0]
                - if item.cols.1 < col_count { col_gap } else { 0. })
            .max(0.);
            let cb_height = known_area_height(item.rows);
            // The grid area is the item's containing block: its percentage
            // margins and padding resolve against the area's width (§6.2).
            let width = self.grid_item_width(item, area, area, cb_height);
            let (buffer, height, baseline, chunks) =
                self.grid_item_layout(item, s, area, width, None, cb_height, depth + 1)?;
            item.chunks = chunks;
            let margins_v = item.style.margin[TOP].resolve(area).unwrap_or(0.)
                + item.style.margin[BOTTOM].resolve(area).unwrap_or(0.);
            item.items = buffer;
            item.height = height + margins_v;
            item.first_baseline = baseline;
        }
        let row_contrib: Vec<_> = items
            .iter()
            .map(|i| {
                let minimum = match &i.source {
                    GridSource::Element(_) => {
                        let st = i.style;
                        let area = (col_offsets[i.cols.1]
                            - col_offsets[i.cols.0]
                            - if i.cols.1 < col_count { col_gap } else { 0. })
                        .max(0.);
                        let box_frame = st.border_width[TOP]
                            + st.border_width[BOTTOM]
                            + lp(st.padding[TOP], area)
                            + lp(st.padding[BOTTOM], area);
                        let margins = st.margin[TOP].resolve(area).unwrap_or(0.)
                            + st.margin[BOTTOM].resolve(area).unwrap_or(0.);
                        match st.min_height {
                            ComputedSize::LengthPercentage(min_lp)
                                if !min_lp.has_percentage() || definite_height.is_some() =>
                            {
                                let v = min_lp.resolve(definite_height.unwrap_or(0.));
                                margins
                                    + match st.box_sizing {
                                        aero_style::BoxSizing::BorderBox => v.max(box_frame),
                                        aero_style::BoxSizing::ContentBox => v + box_frame,
                                    }
                            }
                            // Scroll containers have no content-based automatic minimum (CSS Grid §6.6).
                            ComputedSize::Auto if st.overflow_y != Overflow::Visible => {
                                box_frame + margins
                            }
                            ComputedSize::Auto
                            | ComputedSize::Intrinsic(_)
                            | ComputedSize::LengthPercentage(_) => i.height,
                        }
                    }
                    GridSource::Anonymous(_) => i.height,
                };
                (i.rows, minimum, i.height, i.height)
            })
            .collect();
        let row_sizes = size_tracks(
            &rows,
            row_count,
            definite_height,
            row_gap,
            &row_contrib,
            stretch_rows,
        );
        let row_offsets = track_offsets(&row_sizes, row_gap, definite_height, s.align_content);
        let mut first_baseline = None;
        for mut item in items {
            let area_w = (col_offsets[item.cols.1]
                - col_offsets[item.cols.0]
                - if item.cols.1 < col_count { col_gap } else { 0. })
            .max(0.);
            let area_h = (row_offsets[item.rows.1]
                - row_offsets[item.rows.0]
                - if item.rows.1 < row_count { row_gap } else { 0. })
            .max(0.);
            let st = item.style;
            let m = |side: usize| st.margin[side].resolve(area_w);
            let (mt, mb) = (m(TOP).unwrap_or(0.), m(BOTTOM).unwrap_or(0.));
            let (ml, mr) = (m(LEFT).unwrap_or(0.), m(RIGHT).unwrap_or(0.));
            let align = if st.align_self == A::Auto {
                s.align_items
            } else {
                st.align_self
            };
            let auto_height =
                matches!(item.source, GridSource::Anonymous(_)) || st.height.is_auto();
            let anonymous_or_auto_margins = m(TOP).is_some() && m(BOTTOM).is_some();
            let stretch =
                matches!(align, A::Normal | A::Stretch) && auto_height && anonymous_or_auto_margins;
            // Percentage heights resolve against the grid area once rows are sized.
            let percent_height = matches!(item.source, GridSource::Element(_))
                && [st.height, st.min_height, st.max_height].iter().any(|size| {
                    matches!(size, ComputedSize::LengthPercentage(lp) if lp.has_percentage())
                })
                && known_area_height(item.rows).is_none_or(|h| (h - area_h).abs() > 0.01);
            let width = self.grid_item_width(&item, area_w, area_w, Some(area_h));
            if (stretch && (item.height - (area_h)).abs() > 0.01) || percent_height {
                let fv = st.border_width[TOP]
                    + st.border_width[BOTTOM]
                    + lp(st.padding[TOP], area_w)
                    + lp(st.padding[BOTTOM], area_w);
                let target = stretch.then_some((area_h - mt - mb - fv).max(0.));
                let (buffer, h, baseline, chunks) = self.grid_item_layout(
                    &item,
                    s,
                    area_w,
                    width,
                    target,
                    Some(area_h),
                    depth + 1,
                )?;
                item.items = buffer;
                item.chunks = chunks;
                item.height = h + mt + mb;
                item.first_baseline = baseline;
            }
            let border_w = width
                + if matches!(item.source, GridSource::Element(_)) {
                    frame_h(st, area_w)
                } else {
                    0.
                };
            let free_x = (area_w - border_w - ml - mr).max(0.);
            let justify = if st.justify_self == A::Auto {
                s.justify_items
            } else {
                st.justify_self
            };
            let auto_x = (m(LEFT).is_none(), m(RIGHT).is_none());
            let dx = match (auto_x, justify) {
                ((true, true), _) => free_x / 2.,
                ((true, false), _) => free_x,
                (_, A::Center) => free_x / 2.,
                (_, A::End | A::FlexEnd | A::Right | A::SelfEnd) => free_x,
                _ => 0.,
            };
            let free_y = (area_h - item.height).max(0.);
            let dy = match align {
                A::Center => free_y / 2.,
                A::End | A::FlexEnd | A::SelfEnd => free_y,
                _ => 0.,
            };
            let mut x = content_x + col_offsets[item.cols.0] + ml + dx;
            if s.direction == aero_style::Direction::Rtl {
                // Column 1 starts at the right edge: mirror the item's border box.
                x = content_x + content_width - (x - content_x) - border_w;
            }
            let y = content_top + row_offsets[item.rows.0] + mt + dy;
            if first_baseline.is_none() && item.rows.0 == 0 {
                first_baseline = item.first_baseline.map(|b| b + y);
            }
            for mut child in std::mem::take(&mut item.items) {
                translate(&mut child, x, y);
                self.items.push(child);
            }
            self.place_chunks(std::mem::take(&mut item.chunks), x, y);
        }
        let used = row_offsets.last().copied().unwrap_or(0.);
        Ok((definite_height.unwrap_or(used), first_baseline))
    }

    /// Content width of an item in an area: stretch for auto widths, else its specified or fit-content width.
    fn grid_item_width(
        &self,
        item: &GridItem<'a>,
        area: f32,
        cb_width: f32,
        cb_height: Option<f32>,
    ) -> f32 {
        let st = item.style;
        let GridSource::Element(c) = &item.source else {
            return area;
        };
        let margins = st.margin[LEFT].resolve(cb_width).unwrap_or(0.)
            + st.margin[RIGHT].resolve(cb_width).unwrap_or(0.);
        let frame = frame_h(st, cb_width);
        let content = |w: f32| match st.box_sizing {
            aero_style::BoxSizing::BorderBox => (w - frame).max(0.),
            aero_style::BoxSizing::ContentBox => w,
        };
        if let Some(w) = st.width.resolve(area) {
            return content(w);
        }
        let justify = if st.justify_self == A::Auto {
            self.style_parent_justify(c)
        } else {
            st.justify_self
        };
        let auto_margins = st.margin[LEFT].resolve(cb_width).is_none()
            || st.margin[RIGHT].resolve(cb_width).is_none();
        let available = (area - margins - frame).max(0.);
        let replaced = self.replaced_size(*c, area, cb_height, None);
        if let Some((w, _)) = replaced {
            // Replaced items keep their used width (from a definite height and ratio, say).
            w
        } else if matches!(justify, A::Normal | A::Stretch) && !auto_margins {
            available
        } else {
            let (min, max) = self.intrinsic(*c, 0);
            min.max(available).min(max)
        }
    }

    fn style_parent_justify(&self, c: &BoxRef<'a>) -> A {
        c.parent_element()
            .and_then(|p| self.styled.style_for(p))
            .map_or(A::Normal, |p| p.justify_items)
    }
}
