//! Geometry for the rendering-step observers (`layout_observers.js`):
//! ResizeObserver box sizes and IntersectionObserver rectangles, read from
//! the target document's layout snapshot through `Agent::observe`, so every
//! observation of one rendering step shares one snapshot.
//! References: https://drafts.csswg.org/resize-observer/,
//! https://w3c.github.io/IntersectionObserver/.
use super::with_agent;
use crate::dom::{Document, NodeId, NodeKind};
use crate::render::Rect;
use mozjs::{
    context::{JSContext, RawJSContext},
    jsapi::{CallArgs, HandleValueArray, Value},
    jsval::{DoubleValue, NullValue, ObjectValue},
    rust::wrappers2::NewArrayObject,
};
use std::ptr::NonNull;

const EMPTY: Rect = Rect {
    x: 0.,
    y: 0.,
    width: 0.,
    height: 0.,
};

/// Elements whose content box is not defined by their inline content.
const REPLACED: &[&str] = &[
    "img", "canvas", "video", "iframe", "embed", "object", "input", "select", "textarea", "button",
    "svg",
];

fn element_name(document: &Document, node: NodeId) -> Option<&str> {
    match &document.node(node).kind {
        NodeKind::Element(element) => Some(&*element.name.local),
        _ => None,
    }
}

/// Whether `node` is an element of the document that owns the arena's
/// browsing context, connected (shadow-including) to it.
fn rendered(document: &Document, node: NodeId) -> bool {
    element_name(document, node).is_some()
        && document.owner_document(node) == Some(document.root)
        && document.in_document(node)
}

/// The next node up the containing chain: the flat-tree parent, else the
/// tree parent or a shadow root's host.
fn up(document: &Document, node: NodeId) -> Option<NodeId> {
    document.flat_parent(node).or_else(|| {
        let parent = document.get(node)?.parent?;
        Some(
            document
                .shadow_data(parent)
                .map_or(parent, |data| data.host),
        )
    })
}

fn px(value: &str) -> f64 {
    value
        .trim()
        .strip_suffix("px")
        .and_then(|number| number.trim().parse::<f64>().ok())
        .unwrap_or(0.)
}

/// Runs `f` on the snapshot of the document that owns node handle `arg`,
/// returning the numbers as an array (null for `None`).
unsafe fn numbers(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
    f: impl FnOnce(&CallArgs) -> anyhow::Result<Option<Vec<f64>>>,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        match f(&args) {
            Ok(None) => {
                args.rval().set(NullValue());
                true
            }
            Ok(Some(values)) => {
                // Doubles are not GC things, so the vector needs no root.
                let values: Vec<Value> = values.into_iter().map(DoubleValue).collect();
                let array = NewArrayObject(
                    &mut cx,
                    &HandleValueArray {
                        length_: values.len(),
                        elements_: values.as_ptr(),
                    },
                );
                if array.is_null() {
                    return false;
                }
                args.rval().set(ObjectValue(array));
                true
            }
            Err(error) => {
                let message = std::ffi::CString::new(error.to_string().replace('\0', " "))
                    .unwrap_or_default();
                mozjs::error::throw_type_error(&mut cx, &message);
                false
            }
        }
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

fn handle(args: &CallArgs, index: u32) -> anyhow::Result<Option<u32>> {
    let value = args.get(index).get();
    if value.is_null_or_undefined() {
        return Ok(None);
    }
    anyhow::ensure!(value.is_int32(), "expected node argument");
    u32::try_from(value.to_int32())
        .map(Some)
        .map_err(|_| anyhow::anyhow!("invalid node handle"))
}

/// `layoutBoxes(target)` → `[contentWidth, contentHeight, borderWidth,
/// borderHeight, paddingLeft, paddingTop]`, all zero for an element with no
/// box or a non-replaced inline box (ResizeObserver's box sizes).
pub(super) unsafe extern "C" fn layout_boxes(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    unsafe {
        numbers(raw, argc, vp, |args| {
            let handle = handle(args, 0)?.ok_or_else(|| anyhow::anyhow!("expected a target"))?;
            with_agent(|agent| {
                let node = agent.node(handle)?;
                let realm = agent.doc_index(node)?;
                agent.observe(realm, |document, snapshot| {
                    let zero = Some(vec![0.; 6]);
                    if !rendered(document, node) {
                        return zero;
                    }
                    let Some((width, height)) = snapshot.content_size(node) else {
                        return zero;
                    };
                    let name = element_name(document, node).unwrap_or_default();
                    if snapshot.resolved(node, "", "display") == "inline"
                        && !REPLACED.contains(&name)
                    {
                        return zero;
                    }
                    let side = |property: &str| px(&snapshot.resolved(node, "", property));
                    let (left, top) = (side("padding-left"), side("padding-top"));
                    let horizontal = left
                        + side("padding-right")
                        + side("border-left-width")
                        + side("border-right-width");
                    let vertical = top
                        + side("padding-bottom")
                        + side("border-top-width")
                        + side("border-bottom-width");
                    let (width, height) = (f64::from(width), f64::from(height));
                    Some(vec![
                        width,
                        height,
                        width + horizontal,
                        height + vertical,
                        left,
                        top,
                    ])
                })
            })
        })
    }
}

fn union(rects: &[Rect]) -> Option<Rect> {
    let nonempty: Vec<&Rect> = rects
        .iter()
        .filter(|rect| rect.width != 0. && rect.height != 0.)
        .collect();
    if nonempty.is_empty() {
        return rects.first().copied();
    }
    let (mut left, mut top) = (f32::INFINITY, f32::INFINITY);
    let (mut right, mut bottom) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for rect in nonempty {
        left = left.min(rect.x);
        top = top.min(rect.y);
        right = right.max(rect.x + rect.width);
        bottom = bottom.max(rect.y + rect.height);
    }
    Some(Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

/// Edge-inclusive intersection (adjacent rectangles intersect with zero area).
fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    (right >= x && bottom >= y).then_some(Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

/// `layoutIntersect(target, root)` → `[targetX, targetY, targetWidth,
/// targetHeight, rootX, rootY, rootWidth, rootHeight, clipX, clipY,
/// clipWidth, clipHeight, clipped]` in viewport coordinates, or null when the
/// target is not rendered or `root` (null: the viewport) is not one of its
/// containing ancestors. The root rectangle is the viewport or the root's
/// padding box; the clip rectangle is the target's border box clipped by the
/// padding boxes of the overflow-clipping elements between it and the root
/// (`clipped` is 0 when that leaves nothing, edge-adjacency included).
pub(super) unsafe extern "C" fn layout_intersect(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    unsafe {
        numbers(raw, argc, vp, |args| {
            let target = handle(args, 0)?.ok_or_else(|| anyhow::anyhow!("expected a target"))?;
            let root = handle(args, 1)?;
            with_agent(|agent| {
                let node = agent.node(target)?;
                let root = root.map(|root| agent.node(root)).transpose()?;
                let realm = agent.doc_index(node)?;
                if root.is_some_and(|root| agent.doc_index(root).ok() != Some(realm)) {
                    return Ok(None);
                }
                let (width, height, scroll) = {
                    let view = agent.entry(realm)?.view.borrow();
                    let inputs = &view.inputs;
                    (inputs.width as f32, inputs.height as f32, inputs.scroll_y)
                };
                agent.observe(realm, |document, snapshot| {
                    if !rendered(document, node) || root.is_some_and(|r| !rendered(document, r)) {
                        return None;
                    }
                    let document_element = document
                        .children(document.root)
                        .find(|id| matches!(document.node(*id).kind, NodeKind::Element(_)));
                    let body = document_element.and_then(|html| {
                        document
                            .children(html)
                            .find(|id| element_name(document, *id) == Some("body"))
                    });
                    let padding_box = |element: NodeId| {
                        let border = *snapshot
                            .rects(element, scroll, &document.scroll_offsets, height)
                            .first()?;
                        let m = snapshot.scroll_metrics(document, element, (width, height));
                        Some(Rect {
                            x: border.x + m.client_left,
                            y: border.y + m.client_top,
                            width: m.client_width,
                            height: m.client_height,
                        })
                    };
                    let viewport = Rect {
                        x: 0.,
                        y: 0.,
                        width,
                        height,
                    };
                    let root_rect = match root {
                        Some(root) if Some(root) != document_element => {
                            padding_box(root).unwrap_or(EMPTY)
                        }
                        _ => viewport,
                    };
                    let bounds =
                        union(&snapshot.rects(node, scroll, &document.scroll_offsets, height))
                            .unwrap_or(EMPTY);
                    let mut clip = Some(bounds);
                    let mut current = up(document, node);
                    loop {
                        let Some(ancestor) = current else {
                            // The chain ended before reaching the root.
                            if root.is_some() {
                                return None;
                            }
                            break;
                        };
                        if Some(ancestor) == root {
                            break;
                        }
                        if element_name(document, ancestor).is_some()
                            && Some(ancestor) != document_element
                            && Some(ancestor) != body
                        {
                            let clips = ["overflow-x", "overflow-y"]
                                .iter()
                                .any(|axis| snapshot.resolved(ancestor, "", axis) != "visible");
                            if clips && let Some(area) = padding_box(ancestor) {
                                clip = clip.and_then(|rect| intersect(rect, area));
                            }
                        }
                        current = up(document, ancestor);
                    }
                    let clipped = clip.is_some();
                    let clip = clip.unwrap_or(EMPTY);
                    Some(
                        [bounds, root_rect, clip]
                            .iter()
                            .flat_map(|r| [r.x, r.y, r.width, r.height])
                            .map(f64::from)
                            .chain([f64::from(u8::from(clipped))])
                            .collect(),
                    )
                })
            })
        })
    }
}
