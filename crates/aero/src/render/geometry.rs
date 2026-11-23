//! Layout metadata for CSSOM queries. These records never participate in paint,
//! hit testing or IPC. Clips and effects that only change pixels do not trim boxes.
use super::{DisplayItem, Rect, ScrollOffsets, raster};
use crate::dom::NodeId;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BoxPseudo {
    Before,
    After,
    Marker,
    Other,
}

impl From<aero_style::PseudoElement> for BoxPseudo {
    fn from(pseudo: aero_style::PseudoElement) -> Self {
        match pseudo {
            aero_style::PseudoElement::Before => Self::Before,
            aero_style::PseudoElement::After => Self::After,
            aero_style::PseudoElement::Marker => Self::Marker,
            aero_style::PseudoElement::Unrendered => Self::Other,
        }
    }
}

/// Untransformed used box metrics; edge arrays use top/right/bottom/left order.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct BoxMetrics {
    pub node: NodeId,
    pub pseudo: Option<BoxPseudo>,
    pub border_box: Rect,
    pub content_size: (f32, f32),
    pub padding: [f32; 4],
    pub border: [f32; 4],
    pub margin: [f32; 4],
    pub inline: bool,
}

impl BoxMetrics {
    /// The content box (inside border and padding), untransformed.
    pub fn content_box(&self) -> Rect {
        Rect {
            x: self.border_box.x + self.border[3] + self.padding[3],
            y: self.border_box.y + self.border[0] + self.padding[0],
            width: self.content_size.0,
            height: self.content_size.1,
        }
    }
}

#[derive(Debug)]
enum Effect {
    Transform([f32; 6]),
    Sticky {
        rect: Rect,
        container: Option<Rect>,
        top: Option<f32>,
        bottom: Option<f32>,
    },
    Fixed,
    Scroll(NodeId),
}

/// Sharing ancestry keeps memory linear even for deep transformed documents.
#[derive(Debug)]
struct Effects {
    effect: Effect,
    parent: Option<Arc<Effects>>,
}

#[derive(Debug)]
pub struct BoxFragment {
    pub metrics: BoxMetrics,
    effects: Option<Arc<Effects>>,
}

impl BoxFragment {
    /// Axis-aligned border box in viewport CSS pixels, including transforms,
    /// the scroll positions of scroll containers (`offsets`) and the renderer's
    /// fixed/sticky positioning, independent of overflow clipping.
    pub fn client_rect(&self, scroll: f32, offsets: &ScrollOffsets, viewport_height: f32) -> Rect {
        if self.effects.is_none() {
            return Rect {
                y: self.metrics.border_box.y - scroll,
                ..self.metrics.border_box
            };
        }
        let mut effects = Vec::new();
        let mut current = self.effects.as_deref();
        while let Some(ancestor) = current {
            effects.push(&ancestor.effect);
            current = ancestor.parent.as_deref();
        }
        let mut matrix = [1f64, 0., 0., 1., 0., 0.];
        let (mut scroll_x, mut scroll_y) = (0f64, f64::from(scroll));
        for effect in effects.into_iter().rev() {
            match effect {
                Effect::Fixed => scroll_y -= f64::from(scroll),
                Effect::Scroll(node) => {
                    let (x, y) = offsets.get(node).copied().unwrap_or_default();
                    scroll_x += f64::from(x);
                    scroll_y += f64::from(y);
                }
                Effect::Sticky {
                    rect,
                    container,
                    top,
                    bottom,
                } => {
                    scroll_y -= f64::from(raster::sticky_shift(
                        *rect,
                        *container,
                        *top,
                        *bottom,
                        scroll,
                        viewport_height,
                    ));
                }
                Effect::Transform(transform) => {
                    let [a, b, c, d, e, f] = transform.map(f64::from);
                    // Conjugate document coordinates into this layer's viewport
                    // coordinates, matching raster and pointer hit testing.
                    let viewport = [
                        a,
                        b,
                        c,
                        d,
                        e + a * scroll_x + c * scroll_y - scroll_x,
                        f + b * scroll_x + d * scroll_y - scroll_y,
                    ];
                    matrix = multiply(matrix, viewport);
                }
            }
        }
        let r = self.metrics.border_box;
        let corners = [
            (r.x, r.y),
            (r.x + r.width, r.y),
            (r.x, r.y + r.height),
            (r.x + r.width, r.y + r.height),
        ];
        let (mut left, mut top, mut right, mut bottom) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for (x, y) in corners {
            let (x, y) = (f64::from(x) - scroll_x, f64::from(y) - scroll_y);
            let (x, y) = (
                matrix[0] * x + matrix[2] * y + matrix[4],
                matrix[1] * x + matrix[3] * y + matrix[5],
            );
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        Rect {
            x: left as f32,
            y: top as f32,
            width: (right - left) as f32,
            height: (bottom - top) as f32,
        }
    }
}

fn multiply(outer: [f64; 6], inner: [f64; 6]) -> [f64; 6] {
    let [a, b, c, d, e, f] = outer;
    let [u, v, w, x, y, z] = inner;
    [
        a * u + c * v,
        b * u + d * v,
        a * w + c * x,
        b * w + d * x,
        a * y + c * z + e,
        b * y + d * z + f,
    ]
}

/// Collects box fragments from a finished item list in paint order, with the
/// effects (transforms, sticky and fixed layers) open around each.
pub(super) struct BoxCollector {
    stack: Vec<Option<Arc<Effects>>>,
    pub boxes: Vec<BoxFragment>,
}

impl BoxCollector {
    pub fn new() -> Self {
        Self {
            stack: vec![None],
            boxes: Vec::new(),
        }
    }

    /// Takes `item` if it is a box fragment (it is then dropped from the
    /// list), else tracks the effect it opens or closes and keeps it.
    pub fn keep(&mut self, item: &DisplayItem) -> bool {
        let effect = match item {
            DisplayItem::PushTransform { matrix } => Some(Effect::Transform(*matrix)),
            DisplayItem::PushSticky {
                rect,
                container,
                top,
                bottom,
            } => Some(Effect::Sticky {
                rect: *rect,
                container: *container,
                top: *top,
                bottom: *bottom,
            }),
            DisplayItem::PushFixed => Some(Effect::Fixed),
            DisplayItem::PushScroll { node } => Some(Effect::Scroll(*node)),
            DisplayItem::PopSticky | DisplayItem::PopTransform | DisplayItem::PopScroll => {
                if self.stack.len() > 1 {
                    self.stack.pop();
                }
                None
            }
            DisplayItem::BoxFragment { metrics } => {
                self.boxes.push(BoxFragment {
                    metrics: *metrics,
                    effects: self.stack.last().cloned().flatten(),
                });
                return false;
            }
            _ => None,
        };
        if let Some(effect) = effect {
            let parent = self.stack.last().cloned().flatten();
            self.stack.push(Some(Arc::new(Effects { effect, parent })));
        }
        true
    }
}

/// Strip layout markers once every placement/stacking pass has finished. Persistent
/// effect links are allocated only at layer boundaries, rather than per box.
#[cfg(test)]
pub(super) fn take_boxes(items: &mut Vec<DisplayItem>) -> Vec<BoxFragment> {
    let mut collector = BoxCollector::new();
    items.retain(|item| collector.keep(item));
    collector.boxes
}

impl super::DisplayList {
    /// Fragment order currently follows layout/paint traversal. Pseudo-element
    /// fragments are separate from their originating element's boxes.
    pub fn box_rects(
        &self,
        node: NodeId,
        pseudo: Option<BoxPseudo>,
        scroll: f32,
        height: f32,
    ) -> Vec<Rect> {
        self.boxes
            .iter()
            .filter(|b| b.metrics.node == node && b.metrics.pseudo == pseudo)
            .map(|b| b.client_rect(scroll, &ScrollOffsets::default(), height))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(node: NodeId, rect: Rect) -> DisplayItem {
        DisplayItem::BoxFragment {
            metrics: BoxMetrics {
                node,
                pseudo: None,
                border_box: rect,
                content_size: (rect.width, rect.height),
                padding: [0.; 4],
                border: [0.; 4],
                margin: [0.; 4],
                inline: false,
            },
        }
    }

    #[test]
    fn inline_fragments_match_headless_reference() {
        let html = br#"<!doctype html><meta charset=utf-8><style>
        body{margin:0;font:16px/20px "DejaVu Sans"} #wrap{width:90px}
        #outer{padding:0 2px;border:1px solid} #inner{font-weight:normal}
        .line{height:20px} #relative{position:relative;left:5px;top:3px}
        #hidden{visibility:hidden} #spaced{padding:0 2px}
        </style><div id=wrap><span id=outer>one <b id=inner>two three</b> four</span></div><div class=line>X<span id=empty></span>Y <span id=spaces> </span> Z</div><div class=line><span id=relative>A<b id=relative-child>B</b>C</span></div><div class=line><span id=hidden>hidden</span></div><div class=line>A <span id=leading> B</span><span id=trailing>C </span>D</div><div class=line><span id=only-br><br id=br></span></div><div><span id=empty-only></span></div><div><span id=spaced><i id=spaced-inner style="margin-left:3px;padding-left:4px;margin-right:5px;padding-right:6px">AA</i></span></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = super::super::layout_viewport(&document, 800, 600).unwrap();
        // Chrome uses rounded line metrics and 1/64px placement; Aero currently
        // uses unrounded bundled-font metrics. Allow 1px only for this reference.
        let expected: &[(&str, &[[f32; 4]])] = &[
            (
                "outer",
                &[[0., -1., 67.015625, 21.], [0., 19., 82.5625, 21.]],
            ),
            (
                "inner",
                &[[37.859375, 0., 29.15625, 19.], [0., 20., 42.328125, 19.]],
            ),
            ("empty", &[[10.96875, 40., 0., 19.]]),
            ("spaces", &[[25.828125, 40., 0., 19.]]),
            ("relative", &[[5., 63., 34.328125, 19.]]),
            ("relative-child", &[[15.953125, 63., 12.203125, 19.]]),
            ("hidden", &[[0., 80., 54.890625, 19.]]),
            ("leading", &[[16.03125, 100., 10.703125, 19.]]),
            ("trailing", &[[26.734375, 100., 16.265625, 19.]]),
            ("only-br", &[[0., 120., 0., 19.]]),
            ("br", &[[0., 120., 0., 19.]]),
            ("empty-only", &[[0., 140., 0., 0.]]),
            ("spaced", &[[0., 140., 43.890625, 19.]]),
            ("spaced-inner", &[[5., 140., 31.890625, 19.]]),
        ];
        for (id, expected) in expected {
            let node = document.get_element_by_id(id).unwrap();
            let actual = list.box_rects(node, None, 0., 600.);
            assert_eq!(actual.len(), expected.len(), "{id}");
            for (rect, expected) in actual.iter().zip(*expected) {
                for (got, wanted) in [rect.x, rect.y, rect.width, rect.height]
                    .into_iter()
                    .zip(expected)
                {
                    assert!(
                        (got - wanted).abs() < 1.,
                        "{id}: {rect:?} versus {expected:?}"
                    );
                }
            }
        }
    }

    /// Line heights with `vertical-align` on inline text boxes, from headless Chrome
    /// with the same DejaVu Sans: Blink's half-leading split (the ascent side takes
    /// the floor), `middle` against the parent's x-height, and `text-top`/`text-bottom`.
    #[test]
    fn vertical_align_line_heights_match_headless_reference() {
        let html = br#"<!doctype html><body style="margin:0;font:16px/23.2px 'DejaVu Sans'">
            <div id=d1>x<span style="font-size:10.56px;vertical-align:middle">tag</span></div>
            <div id=d2 style="line-height:16px">x<span style="font-size:32px;vertical-align:middle">tag</span></div>
            <div id=d3>x<span style="font-size:10.56px;vertical-align:text-top">tag</span></div>
            <div id=d4>x<span style="font-size:10.56px;vertical-align:text-bottom">tag</span></div>
            <div id=d5>x<span style="font-size:10.56px">tag</span></div>"#;
        let document = crate::parser::parse(html).unwrap();
        let list = super::super::layout_viewport(&document, 800, 600).unwrap();
        for (id, height) in [
            ("d1", 24.09375),
            ("d2", 16.5),
            ("d3", 25.203125),
            ("d4", 25.40625),
            ("d5", 25.203125),
        ] {
            let node = document.get_element_by_id(id).unwrap();
            let rect = list.box_rects(node, None, 0., 600.)[0];
            assert!(
                (rect.height - height).abs() < 0.05,
                "{id}: {rect:?} versus {height}"
            );
        }
    }

    #[test]
    fn inline_empty_edges_and_closing_after_br_keep_the_last_fragment() {
        let document = crate::parser::parse(br#"<!doctype html><style>
        body{margin:0;font:16px/20px "DejaVu Sans"}.line{height:40px}
        #endbr{padding:0 2px;border:1px solid} #emptyouter{padding:0 3px}
        </style><div class=line><span id=endbr>A<br id=aftertext></span>B</div><div class=line><span id=emptyouter><i id=emptyinner style="padding:0 4px"></i></span></div><div class=line><span id=emptyspace> </span><span id=wordafter>A</span></div><div class=line>X<span id=emptytrail> </span></div>"#).unwrap();
        let list = super::super::layout_viewport(&document, 800, 600).unwrap();
        // Independent headless Chrome capture; see the ordinary inline reference
        // test for the current line-metric rounding tolerance.
        let expected = [
            ("endbr", [0., -1., 16.953125, 21.]),
            ("aftertext", [13.953125, 0., 0., 19.]),
            ("emptyouter", [0., 40., 14., 19.]),
            ("emptyinner", [3., 40., 8., 19.]),
            ("emptyspace", [0., 80., 0., 19.]),
            ("wordafter", [0., 80., 10.953125, 19.]),
            ("emptytrail", [10.96875, 120., 0., 19.]),
        ];
        for (id, expected) in expected {
            let actual = list.box_rects(document.get_element_by_id(id).unwrap(), None, 0., 600.);
            assert_eq!(actual.len(), 1, "{id}: {actual:?}");
            let r = actual[0];
            for (got, wanted) in [r.x, r.y, r.width, r.height].into_iter().zip(expected) {
                assert!((got - wanted).abs() < 1., "{id}: {r:?} versus {expected:?}");
            }
        }
    }

    #[test]
    fn inline_hidden_clipped_ellipsized_and_transformed_boxes_remain_queryable() {
        let document = crate::parser::parse(br#"<!doctype html><style>
        body {margin:0;font:16px/20px "DejaVu Sans"}
        #clip {position:absolute;left:10px;top:30px;width:35px;overflow:hidden;white-space:nowrap;text-overflow:ellipsis;transform-origin:0 0;transform:scale(2)}
        #text {visibility:hidden;pointer-events:none;padding:0 2px;border:1px solid}
        #none {display:none} #contents {display:contents}
        #center {position:absolute;left:100px;top:80px;width:200px;text-align:center}
        </style><div id=clip><span id=text>long overflowing text</span></div><div id=center><span id=centered>A</span></div><span id=none>X</span><span id=contents><span id=child>Y</span></span>"#).unwrap();
        let list = super::super::layout_viewport(&document, 400, 200).unwrap();
        let node = document.get_element_by_id("text").unwrap();
        let rect = list.box_rects(node, None, 0., 200.);
        assert_eq!(rect.len(), 1);
        assert_eq!(rect[0].x, 10.);
        assert!(
            rect[0].width > 200.,
            "ellipsis or clipping trimmed {rect:?}"
        );
        assert_eq!(rect[0].height, 42.);
        assert_ne!(
            list.node_at(15., 40., 0., &ScrollOffsets::default(), 200.),
            Some(node)
        );
        assert_eq!(list.box_rects(node, None, 20., 200.)[0].y, rect[0].y - 20.);
        for id in ["none", "contents"] {
            assert!(
                list.box_rects(document.get_element_by_id(id).unwrap(), None, 0., 200.)
                    .is_empty()
            );
        }
        let centered = list.box_rects(
            document.get_element_by_id("centered").unwrap(),
            None,
            0.,
            200.,
        )[0];
        assert!((centered.x + centered.width / 2. - 200.).abs() < 0.01);
        assert!(
            !list
                .box_rects(document.get_element_by_id("child").unwrap(), None, 0., 200.)
                .is_empty()
        );
    }

    #[test]
    fn inline_pseudos_and_atomic_descendants_keep_distinct_owner_boxes() {
        let document = crate::parser::parse(br#"<!doctype html><style>
        body {margin:0;font:16px/20px "DejaVu Sans"}
        #outer {padding:0 2px;border:1px solid}
        #outer::before {content:'before';padding:0 3px} #outer::after {content:'after';padding:0 4px}
        #atom {display:inline-block;width:20px;height:30px;margin:0 5px}
        </style><span id=outer>A<span id=atom></span>B</span>"#).unwrap();
        let list = super::super::layout_viewport(&document, 400, 200).unwrap();
        let outer = document.get_element_by_id("outer").unwrap();
        let rect = list.box_rects(outer, None, 0., 200.);
        let before = list.box_rects(outer, Some(BoxPseudo::Before), 0., 200.);
        let after = list.box_rects(outer, Some(BoxPseudo::After), 0., 200.);
        assert_eq!(rect.len(), 1);
        assert_eq!(before.len(), 1);
        assert_eq!(after.len(), 1);
        assert!(before[0].x >= rect[0].x);
        assert!(after[0].x + after[0].width <= rect[0].x + rect[0].width);
        let atom = list.box_rects(document.get_element_by_id("atom").unwrap(), None, 0., 200.);
        assert_eq!(atom.len(), 1);
        assert_eq!(atom[0].width, 20.);
        assert_eq!(atom[0].height, 30.);
        assert_eq!(
            rect[0].height, 21.,
            "overflowing atomic content is separate from the inline font box"
        );
    }

    #[test]
    fn table_internal_tracks_match_headless_chrome_with_groups_and_spans() {
        let document = crate::parser::parse(br#"<!doctype html><style>
        body{margin:0} table{width:162px;table-layout:fixed;border-spacing:3px 5px}
        td,th{height:20px;padding:0;font-weight:normal} caption{height:12px}
        #body{visibility:hidden} col{padding:40px;margin:20px}
        </style><table><caption id=caption></caption><colgroup id=cols><col id=first span=2><col id=last></colgroup><tfoot id=foot><tr id=footrow><td></td><td></td><td></td></tr></tfoot><thead id=head><tr id=headrow><td></td><td></td><td></td></tr></thead><tbody id=body><tr id=row1><td id=spanning rowspan=2></td><td></td><td></td></tr><tr id=row2><td></td><td></td></tr></tbody></table>"#).unwrap();
        let list = super::super::layout_viewport(&document, 800, 600).unwrap();
        // These track sizes are integral and independent of font metrics; unlike
        // the inline reference they must agree exactly with the browser capture.
        let expected = [
            ("caption", [0., 0., 162., 12.]),
            ("cols", [3., 17., 156., 95.]),
            ("first", [3., 17., 103., 95.]),
            ("last", [109., 17., 50., 95.]),
            ("head", [3., 17., 156., 20.]),
            ("headrow", [3., 17., 156., 20.]),
            ("body", [3., 42., 156., 45.]),
            ("row1", [3., 42., 156., 20.]),
            ("row2", [3., 67., 156., 20.]),
            ("foot", [3., 92., 156., 20.]),
            ("footrow", [3., 92., 156., 20.]),
            ("spanning", [3., 42., 50., 45.]),
        ];
        for (id, [x, y, width, height]) in expected {
            let node = document.get_element_by_id(id).unwrap();
            assert_eq!(
                list.box_rects(node, None, 0., 600.),
                [Rect {
                    x,
                    y,
                    width,
                    height
                }],
                "{id}"
            );
        }
        let first = document.get_element_by_id("first").unwrap();
        let metrics = list
            .boxes
            .iter()
            .find(|b| b.metrics.node == first)
            .unwrap()
            .metrics;
        assert_eq!(metrics.padding, [0.; 4]);
        assert_eq!(metrics.margin, [0.; 4]);
        assert_ne!(
            list.node_at(10., 50., 0., &ScrollOffsets::default(), 600.),
            document.get_element_by_id("row1")
        );
    }

    #[test]
    fn table_column_group_span_and_rtl_boxes_follow_actual_placement_layers() {
        let document = crate::parser::parse(br#"<!doctype html><style>
        body{margin:0} #t{position:absolute;left:20px;top:30px;width:100px;table-layout:fixed;border-spacing:0;direction:rtl;transform-origin:0 0;transform:scale(2)}
        td{height:20px;padding:0} #absent{display:none}
        </style><table id=t><colgroup id=group span=2></colgroup><colgroup><col id=third><col id=fourth></colgroup><tbody id=rows><tr id=row><td id=cell></td><td></td><td></td><td></td></tr></tbody><tbody id=absent><tr id=absentrow><td></td></tr></tbody></table>"#).unwrap();
        let list = super::super::layout_viewport(&document, 320, 200).unwrap();
        let expected = [
            ("group", [120., 30., 100., 40.]),
            ("third", [70., 30., 50., 40.]),
            ("fourth", [20., 30., 50., 40.]),
            ("rows", [20., 30., 200., 40.]),
            ("row", [20., 30., 200., 40.]),
            ("cell", [170., 30., 50., 40.]),
        ];
        for (id, [x, y, width, height]) in expected {
            let node = document.get_element_by_id(id).unwrap();
            assert_eq!(
                list.box_rects(node, None, 0., 200.),
                [Rect {
                    x,
                    y,
                    width,
                    height
                }],
                "{id}"
            );
            assert_eq!(list.box_rects(node, None, 10., 200.)[0].y, y - 10.);
        }
        for id in ["absent", "absentrow"] {
            assert!(
                list.box_rects(document.get_element_by_id(id).unwrap(), None, 0., 200.)
                    .is_empty()
            );
        }
    }

    #[test]
    fn anonymous_table_rows_do_not_duplicate_the_first_cell_owner() {
        let document = crate::parser::parse(br#"<!doctype html><style>
        body{margin:0} #table{display:table;width:100px;border-spacing:0}
        #cell{width:20px;height:10px} #ordinary{display:table-row} #ordinary div{display:table-cell;height:20px}
        </style><div id=table><div id=cell></div><div id=ordinary><div id=explicit></div></div></div>"#).unwrap();
        let list = super::super::layout_viewport(&document, 320, 200).unwrap();
        for id in ["cell", "ordinary", "explicit"] {
            assert_eq!(
                list.box_rects(document.get_element_by_id(id).unwrap(), None, 0., 200.)
                    .len(),
                1,
                "{id}"
            );
        }
    }

    #[test]
    fn extraction_preserves_paint_and_uses_transforms_fixed_sticky_without_clips() {
        let document = crate::parser::parse(b"<div id=box></div>").unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let rect = Rect {
            x: 10.,
            y: 20.,
            width: 30.,
            height: 40.,
        };
        let mut items = vec![
            DisplayItem::PushTransform {
                matrix: [0., 1., -1., 0., 100., 0.],
            },
            DisplayItem::PushClip {
                rect: Rect {
                    x: 0.,
                    y: 0.,
                    width: 1.,
                    height: 1.,
                },
            },
            marker(node, rect),
            DisplayItem::Rect {
                rect,
                color: [255, 0, 0, 255],
            },
            DisplayItem::PopClip,
            DisplayItem::PopTransform,
            DisplayItem::PushFixed,
            marker(node, rect),
            DisplayItem::PopSticky,
            DisplayItem::PushSticky {
                rect: Rect {
                    y: 50.,
                    height: 10.,
                    ..rect
                },
                container: Some(Rect {
                    x: 0.,
                    y: 0.,
                    width: 100.,
                    height: 200.,
                }),
                top: Some(5.),
                bottom: None,
            },
            marker(
                node,
                Rect {
                    y: 50.,
                    height: 10.,
                    ..rect
                },
            ),
            DisplayItem::PopSticky,
        ];
        let before = super::super::DisplayList {
            items: items.clone(),
            boxes: Vec::new(),
            width: 100,
            content_height: 200.,
            images: Vec::new(),
        };
        let before_pixels = super::super::rasterize(&before, 100, 15.).unwrap();
        let boxes = take_boxes(&mut items);
        assert_eq!(boxes.len(), 3);
        assert_eq!(
            boxes[0].client_rect(15., &ScrollOffsets::default(), 100.),
            Rect {
                x: 40.,
                y: -5.,
                width: 40.,
                height: 30.
            }
        );
        assert_eq!(
            boxes[1].client_rect(15., &ScrollOffsets::default(), 100.),
            rect
        );
        assert_eq!(
            boxes[2].client_rect(60., &ScrollOffsets::default(), 100.),
            Rect {
                x: 10.,
                y: 5.,
                width: 30.,
                height: 10.
            }
        );
        assert_eq!(
            boxes[2]
                .client_rect(250., &ScrollOffsets::default(), 100.)
                .y,
            -60.
        );
        assert!(
            items
                .iter()
                .all(|item| !matches!(item, DisplayItem::BoxFragment { .. }))
        );
        let list = super::super::DisplayList {
            items,
            boxes,
            width: 100,
            content_height: 200.,
            images: Vec::new(),
        };
        assert_eq!(
            super::super::rasterize(&list, 100, 15.).unwrap(),
            before_pixels
        );
        let encoded = serde_json::to_string(&list).unwrap();
        assert!(!encoded.contains("BoxFragment"));
        assert!(!encoded.contains("\"boxes\""));
        let decoded: super::super::DisplayList = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.boxes.is_empty());
    }

    #[test]
    fn nested_and_singular_transforms_keep_box_corners() {
        let document = crate::parser::parse(b"<div id=box></div>").unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let rect = Rect {
            x: 3.,
            y: 4.,
            width: 5.,
            height: 6.,
        };
        let mut items = vec![
            DisplayItem::PushTransform {
                matrix: [2., 0., 0., 2., 0., 0.],
            },
            DisplayItem::PushTransform {
                matrix: [1., 0., 0., 1., 5., 7.],
            },
            marker(node, rect),
            DisplayItem::PopTransform,
            DisplayItem::PopTransform,
            DisplayItem::PushTransform {
                matrix: [0., 0., 0., 1., 8., 0.],
            },
            marker(node, rect),
            DisplayItem::PopTransform,
        ];
        let boxes = take_boxes(&mut items);
        assert_eq!(
            boxes[0].client_rect(100., &ScrollOffsets::default(), 200.),
            Rect {
                x: 16.,
                y: -78.,
                width: 10.,
                height: 12.
            }
        );
        assert_eq!(
            boxes[1].client_rect(100., &ScrollOffsets::default(), 200.),
            Rect {
                x: 8.,
                y: -96.,
                width: 0.,
                height: 6.
            }
        );
    }

    #[test]
    fn layout_records_hidden_boxes_and_used_sizes_without_creating_hit_targets() {
        let document=crate::parser::parse(br#"<!doctype html><style>
        body {margin:0} #box {position:absolute;left:30px;top:10px;width:100px;height:20px;padding:5px;border:2px solid;visibility:hidden;pointer-events:none}
        #none {display:none} #contents {display:contents} #contents div {position:absolute;left:60px;top:80px;width:9px;height:11px}
        </style><div id=box></div><div id=none></div><div id=contents><div id=child></div></div>"#).unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let list = super::super::layout_viewport(&document, 320, 200).unwrap();
        assert_eq!(
            list.box_rects(node, None, 0., 200.),
            [Rect {
                x: 30.,
                y: 10.,
                width: 114.,
                height: 34.
            }]
        );
        assert_ne!(
            list.node_at(35., 15., 0., &ScrollOffsets::default(), 200.),
            Some(node)
        );
        let metrics = &list
            .boxes
            .iter()
            .find(|b| b.metrics.node == node)
            .unwrap()
            .metrics;
        assert_eq!(metrics.content_size, (100., 20.));
        assert_eq!(metrics.padding, [5.; 4]);
        assert_eq!(metrics.border, [2.; 4]);
        for id in ["none", "contents"] {
            assert!(
                list.box_rects(document.get_element_by_id(id).unwrap(), None, 0., 200.)
                    .is_empty()
            );
        }
        assert_eq!(
            list.box_rects(document.get_element_by_id("child").unwrap(), None, 0., 200.),
            [Rect {
                x: 60.,
                y: 80.,
                width: 9.,
                height: 11.
            }]
        );
    }

    #[test]
    fn container_queries_return_final_used_geometry_and_final_styles() {
        let document=crate::parser::parse(br#"<!doctype html><style>body {margin:0} #container {width:200px;container-type:inline-size} #child {width:10px;height:20px} @container (min-width:150px) {#child {width:77px}}</style><div id=container><div id=child></div></div>"#).unwrap();
        let node = document.get_element_by_id("child").unwrap();
        let element = crate::style::DomElement::new(&document, node).unwrap();
        let styled = crate::style::style_document(
            &document,
            aero_style::Device {
                viewport_width: 320.,
                viewport_height: 200.,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            styled.tree.styles[&element].serialize(aero_style::LonghandId::Width),
            "10px"
        );
        let (list, restyled) = super::super::layout_document_with_styles(
            &document,
            &styled,
            320,
            200,
            &super::super::ImageCache::default(),
        )
        .unwrap();
        let final_styles = restyled.expect("container query must return the second cascade");
        assert_eq!(
            final_styles.tree.styles[&element].serialize(aero_style::LonghandId::Width),
            "77px"
        );
        assert_eq!(list.box_rects(node, None, 0., 200.)[0].width, 77.);
        let frame = crate::protocol::render_document_frame(
            &document,
            &crate::protocol::RenderRequest {
                version: crate::protocol::VERSION,
                request_id: 1,
                html: Vec::new(),
                width: 320,
                height: 200,
                scroll_y: 0.,
                url: None,
                resources: Vec::new(),
                discovery_only: false,
                diagnostics: true,
            },
        )
        .unwrap();
        assert!(frame.styles.contains("width: 77px"), "{}", frame.styles);
        assert!(!frame.styles.contains("width: 10px"));
    }

    #[test]
    fn block_records_follow_actual_positioning_and_match_pointer_transforms() {
        let document = crate::parser::parse(br#"<!doctype html><style>
        body {margin:0} #transformed {position:absolute;left:20px;top:30px;width:40px;height:10px;transform-origin:0 0;transform:translate(5px,7px) scale(2)}
        #fixed {position:fixed;left:9px;top:8px;width:10px;height:11px}
        #container {position:absolute;left:160px;top:50px;width:100px;height:200px}
        #sticky {position:sticky;top:5px;margin-top:60px;width:10px;height:10px}
        </style><div id=transformed></div><div id=fixed></div><div id=container><div id=sticky></div></div>"#).unwrap();
        let list = super::super::layout_viewport(&document, 320, 200).unwrap();
        let transformed = document.get_element_by_id("transformed").unwrap();
        assert_eq!(
            list.box_rects(transformed, None, 0., 200.),
            [Rect {
                x: 25.,
                y: 37.,
                width: 80.,
                height: 20.
            }]
        );
        assert_eq!(list.box_rects(transformed, None, 30., 200.)[0].y, 7.);
        assert_eq!(
            list.node_at(30., 10., 30., &ScrollOffsets::default(), 200.),
            Some(transformed)
        );
        let fixed = document.get_element_by_id("fixed").unwrap();
        assert_eq!(
            list.box_rects(fixed, None, 100., 200.),
            [Rect {
                x: 9.,
                y: 8.,
                width: 10.,
                height: 11.
            }]
        );
        assert_eq!(
            list.node_at(10., 10., 100., &ScrollOffsets::default(), 200.),
            Some(fixed)
        );
        let sticky = document.get_element_by_id("sticky").unwrap();
        let initial = list.box_rects(sticky, None, 0., 200.)[0];
        let scroll = initial.y + 10.;
        let stuck = list.box_rects(sticky, None, scroll, 200.)[0];
        assert_eq!(stuck.y, 5.);
        assert_eq!(
            list.node_at(
                stuck.x + 1.,
                stuck.y + 1.,
                scroll,
                &ScrollOffsets::default(),
                200.
            ),
            Some(sticky)
        );
    }

    #[test]
    fn placement_passes_move_metrics_with_flex_grid_and_table_cells() {
        let document=crate::parser::parse(br#"<!doctype html><style>
        body {margin:0} #flex {display:flex;width:200px;height:50px;align-items:center;justify-content:center} #flex div {width:20px;height:10px}
        #grid {display:grid;grid-template-columns:50px 50px;grid-template-rows:30px;width:100px}
        table {width:100px;border-spacing:0} td {width:30px;height:20px;padding:0}
        </style><div id=flex><div id=flex-child></div></div><div id=grid><div id=grid-one></div><div id=grid-two></div></div><table><tr><td id=cell-one></td><td id=cell-two></td></tr></table>"#).unwrap();
        let list = super::super::layout_viewport(&document, 320, 200).unwrap();
        let rect = |id| list.box_rects(document.get_element_by_id(id).unwrap(), None, 0., 200.)[0];
        assert_eq!(
            rect("flex-child"),
            Rect {
                x: 90.,
                y: 20.,
                width: 20.,
                height: 10.
            }
        );
        assert_eq!(
            rect("grid-one"),
            Rect {
                x: 0.,
                y: 50.,
                width: 50.,
                height: 30.
            }
        );
        assert_eq!(
            rect("grid-two"),
            Rect {
                x: 50.,
                y: 50.,
                width: 50.,
                height: 30.
            }
        );
        assert_eq!(
            rect("cell-one"),
            Rect {
                x: 0.,
                y: 80.,
                width: 50.,
                height: 20.
            }
        );
        assert_eq!(
            rect("cell-two"),
            Rect {
                x: 50.,
                y: 80.,
                width: 50.,
                height: 20.
            }
        );
    }

    #[test]
    fn pseudo_boxes_remain_separate_from_the_originating_element() {
        let document=crate::parser::parse(br#"<!doctype html><style>body {margin:0} #owner {width:50px;height:30px} #owner::before {content:'';display:block;width:11px;height:12px}</style><div id=owner></div>"#).unwrap();
        let node = document.get_element_by_id("owner").unwrap();
        let list = super::super::layout_viewport(&document, 320, 200).unwrap();
        assert_eq!(
            list.box_rects(node, None, 0., 200.),
            [Rect {
                x: 0.,
                y: 0.,
                width: 50.,
                height: 30.
            }]
        );
        assert_eq!(
            list.box_rects(node, Some(BoxPseudo::Before), 0., 200.),
            [Rect {
                x: 0.,
                y: 0.,
                width: 11.,
                height: 12.
            }]
        );
    }
}
