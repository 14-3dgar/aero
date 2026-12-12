//! Table layout (CSS 2 §17): grid construction with row/column spans,
//! automatic and fixed column widths, row heights and cell vertical alignment.
use super::*;

struct Cell<'a> {
    b: BoxRef<'a>,
    row: usize,
    col: usize,
    colspan: usize,
    rowspan: usize,
    /// Natural border-box height from the first layout pass.
    natural: f32,
}

struct Row<'a> {
    b: BoxRef<'a>,
    group: Option<BoxRef<'a>>,
    /// Cells of an anonymous row (CSS 2 §17.2.1): consecutive table children that are
    /// not rows. Empty for a real row; otherwise `b` is the first of them.
    anonymous: Vec<BoxRef<'a>>,
}

struct Grid<'a> {
    rows: Vec<Row<'a>>,
    cells: Vec<Cell<'a>>,
    columns: usize,
    top_captions: Vec<BoxRef<'a>>,
    bottom_captions: Vec<BoxRef<'a>>,
}

#[derive(Clone, Copy, Debug)]
enum ColumnKind {
    Auto,
    Fixed,
    Percent(f32),
}

fn span_attr(b: BoxRef<'_>, name: &str, max: usize) -> usize {
    b.attr(name)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(1, |n| n.clamp(1, max))
}

impl<'a> Layout<'a> {
    fn table_grid(&self, children: &[Flow<'a>]) -> Grid<'a> {
        let (mut header, mut body, mut footer) = (Vec::new(), Vec::new(), Vec::new());
        let (mut top_captions, mut bottom_captions) = (Vec::new(), Vec::new());
        // The previous child went into an anonymous row that can take more cells.
        let mut open_anonymous = false;
        for &flow in children {
            let Flow::Box(c) = flow else {
                continue;
            };
            let cs = self.style(c);
            let anonymous_before = std::mem::take(&mut open_anonymous);
            let target = match cs.display {
                Display::TableHeaderGroup => Some(&mut header),
                Display::TableFooterGroup => Some(&mut footer),
                Display::TableRowGroup => Some(&mut body),
                Display::TableRow => {
                    body.push(Row {
                        b: c,
                        group: None,
                        anonymous: Vec::new(),
                    });
                    None
                }
                Display::TableCaption => {
                    if cs.caption_side == aero_style::CaptionSide::Bottom {
                        bottom_captions.push(c);
                    } else {
                        top_captions.push(c);
                    }
                    None
                }
                Display::TableColumn | Display::TableColumnGroup => None,
                // Other children share an anonymous row (CSS 2 §17.2.1); each box acts as a cell.
                _ => {
                    if is_absolute(cs) {
                        open_anonymous = anonymous_before;
                    } else {
                        match body.last_mut() {
                            Some(row) if anonymous_before => row.anonymous.push(c),
                            _ => body.push(Row {
                                b: c,
                                group: None,
                                anonymous: vec![c],
                            }),
                        }
                        open_anonymous = true;
                    }
                    None
                }
            };
            if let Some(rows) = target {
                let mut group_children = Vec::new();
                self.flat_children(c, &mut group_children, 0);
                for g in group_children {
                    if let Flow::Box(r) = g
                        && self.style(r).display == Display::TableRow
                    {
                        rows.push(Row {
                            b: r,
                            group: Some(c),
                            anonymous: Vec::new(),
                        });
                    }
                }
            }
        }
        let rows: Vec<Row<'a>> = header.into_iter().chain(body).chain(footer).collect();
        let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); rows.len()];
        let mut cells = Vec::new();
        let mut columns = 0;
        for (r, row) in rows.iter().enumerate() {
            let row_cells: Vec<BoxRef<'a>> = if row.anonymous.is_empty() {
                let mut row_children = Vec::new();
                self.flat_children(row.b, &mut row_children, 0);
                row_children
                    .into_iter()
                    .filter_map(|flow| match flow {
                        Flow::Box(cell) => Some(cell),
                        _ => None,
                    })
                    .collect()
            } else {
                row.anonymous.clone()
            };
            let mut col = 0;
            for cell in row_cells {
                if is_absolute(self.style(cell)) {
                    continue;
                }
                while occupied[r].get(col).copied().unwrap_or(false) {
                    col += 1;
                }
                let colspan = span_attr(cell, "colspan", 1000);
                let rowspan = span_attr(cell, "rowspan", 65534).min(rows.len() - r);
                for row_slots in &mut occupied[r..r + rowspan] {
                    if row_slots.len() < col + colspan {
                        row_slots.resize(col + colspan, false);
                    }
                    for slot in &mut row_slots[col..col + colspan] {
                        *slot = true;
                    }
                }
                cells.push(Cell {
                    b: cell,
                    row: r,
                    col,
                    colspan,
                    rowspan,
                    natural: 0.,
                });
                col += colspan;
                columns = columns.max(col);
            }
        }
        Grid {
            rows,
            cells,
            columns,
            top_captions,
            bottom_captions,
        }
    }

    fn table_spacing(s: &ComputedStyle) -> (f32, f32) {
        if s.border_collapse == aero_style::BorderCollapse::Collapse {
            (0., 0.)
        } else {
            s.border_spacing
        }
    }

    /// Per-column (min, max) border-box widths.
    fn column_intrinsics(&self, grid: &Grid<'a>, spacing: f32, depth: usize) -> Vec<(f32, f32)> {
        let mut cols = vec![(0f32, 0f32); grid.columns];
        let mut spans: Vec<(&Cell<'a>, f32, f32)> = Vec::new();
        for cell in &grid.cells {
            let (min, max) = self.outer_intrinsic(cell.b, depth + 1);
            // A specified width never makes a column narrower than the cell's content.
            let content_min =
                self.content_intrinsic(cell.b, depth + 1).0 + frame_h(self.style(cell.b), 0.);
            let (min, max) = (min.max(content_min), max.max(content_min));
            if cell.colspan == 1 {
                let c = &mut cols[cell.col];
                c.0 = c.0.max(min);
                c.1 = c.1.max(max);
            } else {
                spans.push((cell, min, max));
            }
        }
        for (cell, min, max) in spans {
            let range = cell.col..cell.col + cell.colspan;
            let gaps = spacing * (cell.colspan - 1) as f32;
            let have_min: f32 = cols[range.clone()].iter().map(|c| c.0).sum::<f32>() + gaps;
            let have_max: f32 = cols[range.clone()].iter().map(|c| c.1).sum::<f32>() + gaps;
            let n = cell.colspan as f32;
            for c in &mut cols[range] {
                if min > have_min {
                    c.0 += (min - have_min) / n;
                }
                if max > have_max {
                    c.1 += (max - have_max) / n;
                }
            }
        }
        for c in &mut cols {
            c.1 = c.1.max(c.0);
        }
        cols
    }

    /// How each column's width is specified, from its single-column cells: a
    /// percentage wins over a length, which wins over `auto` (CSS 2 §17.5.2.2).
    fn column_kinds(&self, grid: &Grid<'a>) -> Vec<ColumnKind> {
        let mut kinds = vec![ColumnKind::Auto; grid.columns];
        for cell in grid.cells.iter().filter(|c| c.colspan == 1) {
            let kind = match self.style(cell.b).width {
                ComputedSize::LengthPercentage(ComputedLengthPercentage::Percent(p)) => {
                    ColumnKind::Percent(p)
                }
                ComputedSize::LengthPercentage(_) => ColumnKind::Fixed,
                _ => continue,
            };
            let slot = &mut kinds[cell.col];
            *slot = match (*slot, kind) {
                (ColumnKind::Percent(a), ColumnKind::Percent(b)) => ColumnKind::Percent(a.max(b)),
                (ColumnKind::Percent(a), _) => ColumnKind::Percent(a),
                (_, kind) => kind,
            };
        }
        kinds
    }

    /// Table (min, max) content widths for shrink-to-fit sizing.
    pub(super) fn table_intrinsic(&self, table: BoxRef<'a>, depth: usize) -> (f32, f32) {
        let mut children = Vec::new();
        self.flat_children(table, &mut children, 0);
        self.table_intrinsic_from_children(self.style(table), &children, depth)
    }

    pub(super) fn table_intrinsic_from_children(
        &self,
        s: &'a ComputedStyle,
        children: &[Flow<'a>],
        depth: usize,
    ) -> (f32, f32) {
        let grid = self.table_grid(children);
        let (sh, _) = Self::table_spacing(s);
        let cols = self.column_intrinsics(&grid, sh, depth);
        let gaps = if grid.columns > 0 {
            sh * (grid.columns + 1) as f32
        } else {
            0.
        };
        let mut min = cols.iter().map(|c| c.0).sum::<f32>() + gaps;
        let mut max = cols.iter().map(|c| c.1).sum::<f32>() + gaps;
        for caption in grid.top_captions.iter().chain(&grid.bottom_captions) {
            let (cmin, _) = self.outer_intrinsic(*caption, depth + 1);
            min = min.max(cmin);
            max = max.max(cmin);
        }
        (min, max)
    }

    fn column_widths(
        &self,
        s: &'a ComputedStyle,
        is_anonymous: bool,
        grid: &Grid<'a>,
        width: f32,
        spacing: f32,
        depth: usize,
    ) -> Vec<f32> {
        let n = grid.columns;
        if n == 0 {
            return Vec::new();
        }
        let available = (width - spacing * (n + 1) as f32).max(0.);
        if !is_anonymous && s.table_layout == aero_style::TableLayout::Fixed && !s.width.is_auto() {
            // Fixed layout: widths from the first row's cells; the rest share what remains.
            let mut widths = vec![None; n];
            for cell in grid.cells.iter().filter(|c| c.row == 0) {
                let cs = self.style(cell.b);
                if let Some(w) = cs.width.resolve(width) {
                    let border_box = match cs.box_sizing {
                        aero_style::BoxSizing::BorderBox => w,
                        aero_style::BoxSizing::ContentBox => w + frame_h(cs, width),
                    };
                    for slot in &mut widths[cell.col..cell.col + cell.colspan] {
                        *slot = Some(border_box / cell.colspan as f32);
                    }
                }
            }
            let fixed: f32 = widths.iter().flatten().sum();
            let free = widths.iter().filter(|w| w.is_none()).count();
            let share = if free > 0 {
                ((available - fixed) / free as f32).max(0.)
            } else {
                0.
            };
            return widths.into_iter().map(|w| w.unwrap_or(share)).collect();
        }
        let cols = self.column_intrinsics(grid, spacing, depth);
        let sum_min: f32 = cols.iter().map(|c| c.0).sum();
        let sum_max: f32 = cols.iter().map(|c| c.1).sum();
        if available >= sum_max {
            // Percentage columns take their share of the table; the remaining space goes
            // to auto-width columns, or to fixed-width ones when every column has a width.
            let kinds = self.column_kinds(grid);
            let mut widths: Vec<f32> = cols
                .iter()
                .zip(&kinds)
                .map(|(c, kind)| match kind {
                    ColumnKind::Percent(p) => c.1.max(available * p / 100.),
                    _ => c.1,
                })
                .collect();
            let used: f32 = widths.iter().sum();
            let extra = (available - used).max(0.);
            let pick = |want: fn(&ColumnKind) -> bool| -> Vec<usize> {
                (0..n).filter(|&i| want(&kinds[i])).collect()
            };
            let mut targets = pick(|k| matches!(k, ColumnKind::Auto));
            if targets.is_empty() {
                targets = pick(|k| matches!(k, ColumnKind::Fixed));
            }
            if targets.is_empty() {
                targets = (0..n).collect();
            }
            let weight: f32 = targets.iter().map(|&i| widths[i]).sum();
            for &i in &targets {
                widths[i] += if weight > 0. {
                    extra * widths[i] / weight
                } else {
                    extra / targets.len() as f32
                };
            }
            widths
        } else if available > sum_min && sum_max > sum_min {
            let ratio = (available - sum_min) / (sum_max - sum_min);
            cols.iter().map(|c| c.0 + (c.1 - c.0) * ratio).collect()
        } else {
            cols.iter().map(|c| c.0).collect()
        }
    }

    /// Lays out the table grid in the table box's content area. Returns (content height, first baseline).
    pub(super) fn table(
        &mut self,
        table: BoxRef<'a>,
        s: &'a ComputedStyle,
        content_x: f32,
        content_top: f32,
        content_width: f32,
        depth: usize,
    ) -> anyhow::Result<(f32, Option<f32>)> {
        let mut children = Vec::new();
        self.flat_children(table, &mut children, 0);
        self.table_from_children(
            s,
            &children,
            content_x,
            content_top,
            content_width,
            false,
            depth,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn table_from_children(
        &mut self,
        s: &'a ComputedStyle,
        children: &[Flow<'a>],
        content_x: f32,
        content_top: f32,
        content_width: f32,
        is_anonymous: bool,
        depth: usize,
    ) -> anyhow::Result<(f32, Option<f32>)> {
        let mut grid = self.table_grid(children);
        let (sh, sv) = Self::table_spacing(s);
        let widths = self.column_widths(s, is_anonymous, &grid, content_width, sh, depth);
        let grid_width: f32 = widths.iter().sum::<f32>() + sh * (widths.len() + 1) as f32;
        let mut col_x = Vec::with_capacity(widths.len());
        let mut x = content_x + sh;
        for w in &widths {
            col_x.push(x);
            x += w + sh;
        }
        let mut y = content_top;
        for caption in std::mem::take(&mut grid.top_captions) {
            let out = self.scoped(|l| {
                l.block(
                    caption,
                    content_width,
                    content_x,
                    y,
                    Sizing::default(),
                    depth + 1,
                )
            })?;
            y += out.height;
        }
        let span_width = |cell: &Cell<'a>| -> f32 {
            widths[cell.col..cell.col + cell.colspan]
                .iter()
                .sum::<f32>()
                + sh * (cell.colspan - 1) as f32
        };

        // Pass 1: natural cell heights.
        for cell in &mut grid.cells {
            let cs = self.style(cell.b);
            let content = (span_width(cell) - frame_h(cs, content_width)).max(0.);
            let start = self.items.len();
            self.bfcs.push(Vec::new());
            let out = self.scoped(|l| {
                l.block(
                    cell.b,
                    content_width,
                    0.,
                    0.,
                    Sizing {
                        width: Some(content),
                        formatting_root: true,
                        ..Sizing::default()
                    },
                    depth + 1,
                )
            });
            self.bfcs.pop();
            self.items.truncate(start);
            cell.natural = out?.height;
        }

        // Row heights, then rows spanned by tall rowspan cells.
        let mut row_heights: Vec<f32> = grid
            .rows
            .iter()
            .map(|r| {
                if r.anonymous.is_empty() {
                    definite_px(self.style(r.b).height).unwrap_or(0.)
                } else {
                    0.
                }
            })
            .collect();
        for cell in grid.cells.iter().filter(|c| c.rowspan == 1) {
            row_heights[cell.row] = row_heights[cell.row].max(cell.natural);
        }
        for cell in grid.cells.iter().filter(|c| c.rowspan > 1) {
            let range = cell.row..cell.row + cell.rowspan;
            let have: f32 =
                row_heights[range.clone()].iter().sum::<f32>() + sv * (cell.rowspan - 1) as f32;
            if cell.natural > have {
                row_heights[range.end - 1] += cell.natural - have;
            }
        }
        if !grid.rows.is_empty() {
            y += sv;
        }
        let mut row_y = Vec::with_capacity(row_heights.len());
        for h in &row_heights {
            row_y.push(y);
            y += h + sv;
        }

        // Row and row-group backgrounds sit beneath the cells.
        let mut painted_groups = Vec::new();
        for (r, row) in grid.rows.iter().enumerate() {
            if let Some(group) = row.group
                && !painted_groups.contains(&group.element.id)
            {
                painted_groups.push(group.element.id);
                let gs = self.style(group);
                let last = grid
                    .rows
                    .iter()
                    .rposition(|x| x.group == Some(group))
                    .unwrap_or(r);
                self.table_internal_box(
                    group,
                    Rect {
                        x: content_x + sh,
                        y: row_y[r],
                        width: (grid_width - 2. * sh).max(0.),
                        height: row_y[last] + row_heights[last] - row_y[r],
                    },
                );
                if gs.background_color.a > 0 && gs.visibility == Visibility::Visible {
                    self.items.push(DisplayItem::Rect {
                        rect: Rect {
                            x: content_x + sh,
                            y: row_y[r],
                            width: (grid_width - 2. * sh).max(0.),
                            height: row_y[last] + row_heights[last] - row_y[r],
                        },
                        color: rgba(gs.background_color),
                    });
                }
            }
            let rs = self.style(row.b);
            if row.anonymous.is_empty() {
                self.table_internal_box(
                    row.b,
                    Rect {
                        x: content_x + sh,
                        y: row_y[r],
                        width: (grid_width - 2. * sh).max(0.),
                        height: row_heights[r],
                    },
                );
            }
            if row.anonymous.is_empty()
                && rs.background_color.a > 0
                && rs.visibility == Visibility::Visible
            {
                self.items.push(DisplayItem::Rect {
                    rect: Rect {
                        x: content_x + sh,
                        y: row_y[r],
                        width: (grid_width - 2. * sh).max(0.),
                        height: row_heights[r],
                    },
                    color: rgba(rs.background_color),
                });
            }
        }

        let grid_top = row_y.first().copied().unwrap_or(y);
        let grid_height = row_y
            .last()
            .zip(row_heights.last())
            .map_or(0., |(last, height)| last + height - grid_top);
        self.table_column_boxes(
            s,
            children,
            content_x,
            grid_top,
            grid_height,
            &widths,
            sh,
            grid_width,
        );

        // Pass 2: cells at their final size with vertical alignment.
        let mut first_baseline = None;
        for cell in &grid.cells {
            let cs = self.style(cell.b);
            let height: f32 = row_heights[cell.row..cell.row + cell.rowspan]
                .iter()
                .sum::<f32>()
                + sv * (cell.rowspan - 1) as f32;
            let frame_v = cs.border_width[TOP]
                + cs.border_width[BOTTOM]
                + lp(cs.padding[TOP], content_width)
                + lp(cs.padding[BOTTOM], content_width);
            let free = (height - cell.natural).max(0.);
            use aero_style::{ComputedVerticalAlign as V, VerticalAlignKeyword as K};
            let offset = match cs.vertical_align {
                V::Keyword(K::Middle) => free / 2.,
                V::Keyword(K::Bottom | K::TextBottom) => free,
                _ => 0.,
            };
            let content = (span_width(cell) - frame_h(cs, content_width)).max(0.);
            // Right-to-left tables put the first column at the right edge.
            let x = if s.direction == aero_style::Direction::Rtl {
                content_x + grid_width - (col_x[cell.col] - content_x) - span_width(cell)
            } else {
                col_x[cell.col]
            };
            self.bfcs.push(Vec::new());
            let out = self.block(
                cell.b,
                content_width,
                x,
                row_y[cell.row],
                Sizing {
                    width: Some(content),
                    height: Some((height - frame_v).max(0.)),
                    formatting_root: true,
                    content_offset: offset,
                    ..Sizing::default()
                },
                depth + 1,
            );
            self.bfcs.pop();
            let out = out?;
            if cell.row == 0 && first_baseline.is_none() {
                first_baseline = out.first_baseline;
            }
        }
        for caption in std::mem::take(&mut grid.bottom_captions) {
            let out = self.block(
                caption,
                content_width,
                content_x,
                y,
                Sizing::default(),
                depth + 1,
            )?;
            y += out.height;
        }
        Ok((y - content_top, first_baseline))
    }
}
