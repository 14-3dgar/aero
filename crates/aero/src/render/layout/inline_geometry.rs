//! Inline layout records independent of visibility, backgrounds and hit regions.
//! Words share a persistent ancestry chain; per-line grouping is bounded by the
//! number of actual inline boxes rather than words times nesting depth.
use super::*;
use std::{cell::Cell, collections::HashMap, rc::Rc};

#[derive(Clone)]
pub(super) struct InlineItem<'s> {
    ancestors: Option<Rc<InlineBox<'s>>>,
    space: Option<Rc<InlineBox<'s>>>,
    token: u64,
    first_piece: bool,
    last_piece: bool,
}

impl Default for InlineItem<'_> {
    fn default() -> Self {
        Self {
            ancestors: None,
            space: None,
            token: 0,
            first_piece: true,
            last_piece: true,
        }
    }
}

impl InlineItem<'_> {
    pub fn split(&self, index: usize, count: usize) -> Self {
        Self {
            first_piece: self.first_piece && index == 0,
            last_piece: self.last_piece && index + 1 == count,
            ..self.clone()
        }
    }
}

pub(super) struct InlineBox<'s> {
    parent: Option<Rc<InlineBox<'s>>>,
    node: NodeId,
    pseudo: Option<PseudoElement>,
    style: &'s ComputedStyle,
    padding: [f32; 4],
    margin: [f32; 4],
    raise: f32,
    offset: Cell<(f32, f32)>,
    anchor: f32,
    first: Cell<Option<u64>>,
    last: Cell<Option<u64>>,
    prefix: Cell<f32>,
    suffix: Cell<f32>,
    closed: Cell<bool>,
    emitted: Cell<bool>,
    whitespace: Cell<bool>,
    last_fragment: Cell<Option<usize>>,
}

struct Empty<'s> {
    leaf: Rc<InlineBox<'s>>,
    x: f32,
    width: f32,
    parents: bool,
    after_space: bool,
    line_content: bool,
}

#[derive(Default)]
pub(super) struct InlineGeometry<'s> {
    current: Option<Rc<InlineBox<'s>>>,
    space: Option<Rc<InlineBox<'s>>>,
    next: u64,
    empty: Vec<Empty<'s>>,
    pending: Vec<InlineFragment<'s>>,
}

impl<'s> InlineGeometry<'s> {
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        &mut self,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        style: &'s ComputedStyle,
        basis: f32,
        raise: f32,
        offset: (f32, f32),
        x: f32,
    ) -> Rc<InlineBox<'s>> {
        let padding = style.padding.map(|p| lp(p, basis));
        let leaf = Rc::new(InlineBox {
            parent: self.current.clone(),
            node,
            pseudo,
            style,
            padding,
            margin: style.margin.map(|m| m.resolve(basis).unwrap_or(0.)),
            raise,
            offset: Cell::new(offset),
            anchor: x - padding[LEFT] - style.border_width[LEFT],
            first: Cell::new(None),
            last: Cell::new(None),
            prefix: Cell::new(padding[LEFT] + style.border_width[LEFT]),
            suffix: Cell::new(0.),
            closed: Cell::new(false),
            emitted: Cell::new(false),
            whitespace: Cell::new(false),
            last_fragment: Cell::new(None),
        });
        self.current = Some(Rc::clone(&leaf));
        leaf
    }

    pub fn position(leaf: &InlineBox<'_>, offset: (f32, f32)) {
        leaf.offset.set(offset);
    }

    /// Child edges become part of its enclosing inline's content width, while the
    /// child's own margin stays outside its border box.
    pub fn edges(&mut self, width: f32) {
        let mut current = self.current.as_deref();
        while let Some(ancestor) = current {
            if ancestor.first.get().is_none() && !ancestor.emitted.get() {
                ancestor.prefix.set(ancestor.prefix.get() + width);
            } else {
                ancestor.suffix.set(ancestor.suffix.get() + width);
            }
            current = ancestor.parent.as_deref();
        }
    }

    pub fn end(&mut self, leaf: Rc<InlineBox<'s>>, x: f32, trail: f32, pending_space: bool) {
        leaf.closed.set(true);
        leaf.suffix.set(leaf.suffix.get() + trail);
        self.current = leaf.parent.clone();
        if leaf.first.get().is_none() && !leaf.emitted.get() {
            let after_space =
                pending_space && leaf.whitespace.get() && !contains(self.space.as_deref(), &leaf);
            self.empty.push(Empty {
                x: leaf.anchor,
                width: (x - leaf.anchor + trail).max(0.),
                leaf,
                parents: false,
                after_space,
                line_content: false,
            });
        }
    }

    pub fn clear_space(&mut self) {
        self.space = None;
    }

    pub fn whitespace(&mut self, new_space: bool) {
        let mut current = self.current.as_deref();
        while let Some(ancestor) = current {
            ancestor.whitespace.set(true);
            current = ancestor.parent.as_deref();
        }
        if new_space {
            self.space = self.current.clone();
        }
    }

    pub fn word(&mut self, x: f32, space_before: f32) -> InlineItem<'s> {
        self.next += 1;
        let mut current = self.current.as_deref();
        while let Some(ancestor) = current {
            if ancestor.first.get().is_none() {
                ancestor.first.set(Some(self.next));
            }
            ancestor.last.set(Some(self.next));
            ancestor.suffix.set(0.);
            current = ancestor.parent.as_deref();
        }
        for empty in &mut self.empty {
            if empty.after_space {
                empty.x = x;
                empty.after_space = false;
            }
        }
        let space = std::mem::take(&mut self.space).filter(|_| space_before > 0.);
        InlineItem {
            ancestors: self.current.clone(),
            space,
            token: self.next,
            first_piece: true,
            last_piece: true,
        }
    }

    pub fn break_box(
        &mut self,
        node: NodeId,
        style: &'s ComputedStyle,
        basis: f32,
        raise: f32,
        offset: (f32, f32),
        x: f32,
    ) {
        let leaf = self.begin(node, None, style, basis, raise, offset, x);
        leaf.closed.set(true);
        self.current = leaf.parent.clone();
        self.empty.push(Empty {
            leaf,
            x,
            width: 0.,
            parents: true,
            after_space: false,
            line_content: true,
        });
    }

    pub fn shift_empty(&mut self, dx: f32) {
        for empty in &mut self.empty {
            empty.x += dx;
        }
    }

    pub fn has_empty(&self) -> bool {
        !self.empty.is_empty()
    }

    pub fn has_edges(&self) -> bool {
        self.empty.iter().any(|e| e.width > 0.)
    }

    pub fn retain(&mut self, fragments: Vec<InlineFragment<'s>>, shift: f32) {
        for mut fragment in fragments {
            fragment.rect.x += shift;
            fragment.leaf.last_fragment.set(Some(self.pending.len()));
            self.pending.push(fragment);
        }
    }

    // An inline may close immediately after a forced line break. Delay its end
    // decoration until all children have been processed, then attach that edge to
    // its last fragment instead of inventing a box on the following line.
    pub fn finish(self) -> Vec<super::super::BoxMetrics> {
        self.pending
            .into_iter()
            .enumerate()
            .map(|(index, fragment)| {
                let leaf = fragment.leaf;
                let mut rect = fragment.rect;
                if leaf.closed.get() && leaf.last_fragment.get() == Some(index) {
                    rect.width += leaf.suffix.get() - fragment.trail;
                }
                let frame_h = leaf.padding[LEFT]
                    + leaf.padding[RIGHT]
                    + leaf.style.border_width[LEFT]
                    + leaf.style.border_width[RIGHT];
                let frame_v = leaf.padding[TOP]
                    + leaf.padding[BOTTOM]
                    + leaf.style.border_width[TOP]
                    + leaf.style.border_width[BOTTOM];
                super::super::BoxMetrics {
                    node: leaf.node,
                    pseudo: leaf.pseudo.map(Into::into),
                    border_box: rect,
                    content_size: (
                        (rect.width - frame_h).max(0.),
                        (rect.height - frame_v).max(0.),
                    ),
                    padding: leaf.padding,
                    border: leaf.style.border_width,
                    margin: leaf.margin,
                    inline: true,
                }
            })
            .collect()
    }

    /// Capture full inline areas before ellipsis removes text from the paint list.
    pub fn fragments(
        &mut self,
        line: &[LineItem<'s>],
        baseline: f32,
        line_content: bool,
    ) -> Vec<InlineFragment<'s>> {
        let mut groups: Vec<InlineFragment<'s>> = Vec::new();
        let mut indices = HashMap::new();
        for item in line {
            let mut current = item.geometry.ancestors.clone();
            while let Some(ancestor) = current {
                let lead = if item.geometry.first_piece
                    && ancestor.first.get() == Some(item.geometry.token)
                    && !ancestor.emitted.get()
                {
                    ancestor.prefix.get()
                } else {
                    0.
                };
                let trail = if item.geometry.last_piece
                    && ancestor.closed.get()
                    && ancestor.last.get() == Some(item.geometry.token)
                {
                    ancestor.suffix.get()
                } else {
                    0.
                };
                add(
                    &mut groups,
                    &mut indices,
                    Rc::clone(&ancestor),
                    item.x - lead,
                    item.width + lead + trail,
                    baseline,
                    true,
                    trail,
                );
                current = ancestor.parent.clone();
            }
            if item.space_before > 0. {
                let mut current = item.geometry.space.clone();
                while let Some(ancestor) = current {
                    add(
                        &mut groups,
                        &mut indices,
                        Rc::clone(&ancestor),
                        item.x - item.space_before,
                        item.space_before,
                        baseline,
                        true,
                        0.,
                    );
                    current = ancestor.parent.clone();
                }
            }
        }
        for empty in self.empty.drain(..) {
            let mut current = Some(empty.leaf);
            while let Some(ancestor) = current {
                let lead =
                    if empty.parents && ancestor.first.get().is_none() && !ancestor.emitted.get() {
                        ancestor.prefix.get()
                    } else {
                        0.
                    };
                let trail = if !empty.parents {
                    ancestor.suffix.get()
                } else {
                    0.
                };
                add(
                    &mut groups,
                    &mut indices,
                    Rc::clone(&ancestor),
                    empty.x - lead,
                    empty.width + lead,
                    baseline,
                    line_content || empty.line_content,
                    trail,
                );
                current = if empty.parents {
                    ancestor.parent.clone()
                } else {
                    None
                };
            }
        }
        for fragment in &groups {
            fragment.leaf.emitted.set(true);
        }
        groups
    }
}

fn contains(mut current: Option<&InlineBox<'_>>, leaf: &InlineBox<'_>) -> bool {
    while let Some(ancestor) = current {
        if std::ptr::eq(ancestor, leaf) {
            return true;
        }
        current = ancestor.parent.as_deref();
    }
    false
}

pub(super) struct InlineFragment<'s> {
    leaf: Rc<InlineBox<'s>>,
    rect: Rect,
    trail: f32,
}

#[allow(clippy::too_many_arguments)]
fn add<'s>(
    groups: &mut Vec<InlineFragment<'s>>,
    indices: &mut HashMap<usize, usize>,
    leaf: Rc<InlineBox<'s>>,
    x: f32,
    width: f32,
    baseline: f32,
    line_content: bool,
    trail: f32,
) {
    let (ascent, descent) = Face::for_style(leaf.style).metrics(leaf.style.font_size);
    let offset = leaf.offset.get();
    let top = leaf.padding[TOP] + leaf.style.border_width[TOP];
    let bottom = leaf.padding[BOTTOM] + leaf.style.border_width[BOTTOM];
    let rect = if line_content || top + bottom > 0. {
        Rect {
            x: x + offset.0,
            y: baseline - leaf.raise - ascent - top + offset.1,
            width,
            height: ascent + descent + top + bottom,
        }
    } else {
        Rect {
            x: x + offset.0,
            y: baseline + offset.1,
            width,
            height: 0.,
        }
    };
    let key = Rc::as_ptr(&leaf) as usize;
    if let Some(&index) = indices.get(&key) {
        groups[index].trail = groups[index].trail.max(trail);
        let existing = &mut groups[index].rect;
        let right = (existing.x + existing.width).max(rect.x + rect.width);
        let bottom = (existing.y + existing.height).max(rect.y + rect.height);
        existing.x = existing.x.min(rect.x);
        existing.y = existing.y.min(rect.y);
        existing.width = right - existing.x;
        existing.height = bottom - existing.y;
    } else {
        indices.insert(key, groups.len());
        groups.push(InlineFragment { leaf, rect, trail });
    }
}
