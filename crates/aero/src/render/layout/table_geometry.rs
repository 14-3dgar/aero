//! Table-internal boxes use the final grid's tracks, not CSS width/height hints
//! or painted backgrounds. Sizing and placement remain in the table algorithm.
use super::*;

impl<'a> Layout<'a> {
    pub(super) fn table_internal_box(&mut self, owner: BoxRef<'a>, rect: Rect) {
        self.items.push(DisplayItem::BoxFragment {
            metrics: super::super::BoxMetrics {
                node: owner.id,
                pseudo: owner.pseudo.map(Into::into),
                border_box: rect,
                content_size: (rect.width, rect.height),
                // Separate-table internal boxes have no used padding or margin;
                // collapsed border allocation is not implemented by this grid.
                padding: [0.; 4],
                border: [0.; 4],
                margin: [0.; 4],
                inline: false,
            },
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn table_column_boxes(
        &mut self,
        table: BoxRef<'a>,
        content_x: f32,
        top: f32,
        height: f32,
        widths: &[f32],
        spacing: f32,
        grid_width: f32,
    ) {
        let mut children = Vec::new();
        self.flat_children(table, &mut children, 0);
        let mut owners = Vec::new();
        let mut column = 0usize;
        for child in children {
            let Flow::Box(child) = child else { continue };
            match self.style(child).display {
                Display::TableColumn => {
                    let span = span(child);
                    owners.push((child, column, span));
                    column += span;
                }
                Display::TableColumnGroup => {
                    let start = column;
                    let mut columns = Vec::new();
                    self.flat_children(child, &mut columns, 0);
                    for item in columns {
                        if let Flow::Box(item) = item
                            && self.style(item).display == Display::TableColumn
                        {
                            let span = span(item);
                            owners.push((item, column, span));
                            column += span;
                        }
                    }
                    if column == start {
                        column += span(child);
                    }
                    owners.push((child, start, column - start));
                }
                _ => {}
            }
        }
        let mut starts = Vec::with_capacity(widths.len());
        let mut x = content_x + spacing;
        for width in widths {
            starts.push(x);
            x += width + spacing;
        }
        let rtl = self.style(table).direction == aero_style::Direction::Rtl;
        for (owner, start, span) in owners {
            // The current table sizing algorithm discovers tracks from cells.
            // A declared column outside that grid has no represented native box.
            if start >= widths.len() {
                continue;
            }
            let end = (start + span).min(widths.len());
            let width = widths[start..end].iter().sum::<f32>() + spacing * (end - start - 1) as f32;
            let x = if rtl {
                content_x + grid_width - (starts[start] - content_x) - width
            } else {
                starts[start]
            };
            self.table_internal_box(
                owner,
                Rect {
                    x,
                    y: top,
                    width,
                    height,
                },
            );
        }
    }
}

fn span(owner: BoxRef<'_>) -> usize {
    owner
        .attr("span")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 1000)
}
