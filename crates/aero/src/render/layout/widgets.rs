//! Default rendering of form controls: intrinsic sizes and painted contents
//! (value, placeholder, label, check state). Interaction lives in the browser layer.
use super::*;
use crate::dom::InputType;

pub(super) enum Widget {
    /// Single-line text field; `placeholder` marks placeholder text.
    Text {
        text: String,
        placeholder: bool,
        selection: Option<Selection>,
    },
    Button(String),
    Check {
        checked: bool,
        radio: bool,
    },
    Select(String),
    /// A slider, with its value's position between min and max (0 to 1).
    Range(f32),
    TextArea {
        text: String,
        selection: Option<Selection>,
    },
}

/// The selection of a focused text control, as byte offsets into its shown
/// text (a caret when empty).
#[derive(Clone, Copy)]
pub(super) struct Selection {
    start: usize,
    end: usize,
}

/// The byte offset of the char at UTF-16 offset `units` of `text` (the
/// end when past it).
fn utf16_byte_offset(text: &str, units: u32) -> usize {
    let mut seen = 0;
    for (index, c) in text.char_indices() {
        if seen >= units as usize {
            return index;
        }
        seen += c.len_utf16();
    }
    text.len()
}

/// Average advance used for `size`/`cols` (HTML's "average character width").
fn average_char_width(s: &ComputedStyle) -> f32 {
    text_width("0", Face::for_style(s), s.font_size)
}

impl<'a> Layout<'a> {
    /// The selection of `id` when it has focus, in `shown` (which has one
    /// char per char of `value`, e.g. password bullets).
    fn focused_selection(
        &self,
        id: crate::dom::NodeId,
        value: &str,
        shown: &str,
    ) -> Option<Selection> {
        if self.doc.interaction.focus != Some(id) {
            return None;
        }
        let (start, end, _) = self
            .doc
            .control_state(id)
            .map_or((0, 0, 0), |s| s.selection);
        // UTF-16 offsets of the value → char counts → byte offsets of `shown`.
        let chars = |units| value[..utf16_byte_offset(value, units)].chars().count();
        let byte = |chars: usize| {
            shown
                .char_indices()
                .nth(chars)
                .map_or(shown.len(), |(i, _)| i)
        };
        Some(Selection {
            start: byte(chars(start)),
            end: byte(chars(end.max(start))),
        })
    }

    pub(super) fn widget(&self, e: BoxRef<'a>) -> Option<Widget> {
        if e.pseudo.is_some() || !e.element.is_html() {
            return None;
        }
        let attr = |name: &str| e.attr(name).map(str::to_owned);
        match e.local_name() {
            "input" => {
                let kind = self.doc.input_type(e.id);
                // Live values and checkedness (dom/forms.rs), so values set by
                // script render.
                Some(match kind {
                    InputType::Hidden | InputType::Image => return None,
                    InputType::Checkbox | InputType::Radio => Widget::Check {
                        checked: self.doc.checkedness(e.id),
                        radio: kind == InputType::Radio,
                    },
                    InputType::Submit => {
                        Widget::Button(attr("value").unwrap_or_else(|| "Submit".into()))
                    }
                    InputType::Reset => {
                        Widget::Button(attr("value").unwrap_or_else(|| "Reset".into()))
                    }
                    InputType::Button => Widget::Button(attr("value").unwrap_or_default()),
                    InputType::File => Widget::Button("Choose File".into()),
                    InputType::Range => {
                        let (min, max, _) = self.doc.range_bounds(e.id);
                        let value = self.doc.input_value(e.id).parse::<f64>().unwrap_or(min);
                        let fraction = if max > min {
                            ((value - min) / (max - min)).clamp(0., 1.)
                        } else {
                            0.
                        };
                        Widget::Range(fraction as f32)
                    }
                    _ => {
                        let value = self.doc.input_value(e.id);
                        if value.is_empty() {
                            Widget::Text {
                                text: attr("placeholder").unwrap_or_default(),
                                placeholder: true,
                                selection: self.focused_selection(e.id, "", ""),
                            }
                        } else {
                            let shown = if kind == InputType::Password {
                                "•".repeat(value.chars().count())
                            } else {
                                value.clone()
                            };
                            Widget::Text {
                                selection: self.focused_selection(e.id, &value, &shown),
                                text: shown,
                                placeholder: false,
                            }
                        }
                    }
                })
            }
            "select" => {
                let options = self.doc.select_options(e.id);
                let shown = self
                    .doc
                    .selected_index(e.id)
                    .map(|index| self.doc.option_text(options[index]));
                Some(Widget::Select(shown.unwrap_or_default()))
            }
            "textarea" => {
                let text = self.doc.textarea_value(e.id);
                Some(Widget::TextArea {
                    selection: self.focused_selection(e.id, &text, &text),
                    text,
                })
            }
            _ => None,
        }
    }

    /// Intrinsic content size (width, height) of a form control.
    pub(super) fn widget_size(&self, e: BoxRef<'a>, widget: &Widget) -> (f32, f32) {
        let s = self.style(e);
        let face = Face::for_style(s);
        let line = line_height(s);
        let number = |name: &str, default: f32| {
            e.attr(name)
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| *v > 0.)
                .unwrap_or(default)
        };
        match widget {
            Widget::Text { .. } => (number("size", 20.) * average_char_width(s), line),
            Widget::Button(label) => (text_width(label, face, s.font_size), line),
            Widget::Check { .. } => (13., 13.),
            // Chrome's default slider.
            Widget::Range(_) => (129., 16.),
            Widget::Select(text) => {
                // Width of the widest option keeps the control stable when the selection changes.
                let widest = {
                    let mut widest = text_width(text, face, s.font_size);
                    let mut pending = vec![e.id];
                    while let Some(id) = pending.pop() {
                        if let NodeKind::Text(t) = &self.doc.node(id).kind {
                            widest = widest.max(text_width(t.trim(), face, s.font_size));
                        }
                        let mut child = self.doc.node(id).last_child;
                        while let Some(c) = child {
                            pending.push(c);
                            child = self.doc.node(c).previous_sibling;
                        }
                    }
                    widest
                };
                (widest, line)
            }
            Widget::TextArea { .. } => (
                number("cols", 20.) * average_char_width(s),
                number("rows", 2.) * line,
            ),
        }
    }

    /// A text caret at `x` across `line`.
    fn caret(&mut self, x: f32, line: Rect, color: [u8; 4]) {
        self.items.push(DisplayItem::Rect {
            rect: Rect {
                x: x.round(),
                width: 1.,
                ..line
            },
            color,
        });
    }

    /// The caret (an empty selection) or the highlight behind the selected
    /// part of `text`, painted from `x` across `line`.
    #[allow(clippy::too_many_arguments)]
    fn selection(
        &mut self,
        text: &str,
        selection: Selection,
        x: f32,
        line: Rect,
        face: Face,
        size: f32,
        color: [u8; 4],
    ) {
        let start = x + text_width(&text[..selection.start], face, size);
        if selection.start == selection.end {
            self.caret(start, line, color);
            return;
        }
        let end = x + text_width(&text[..selection.end], face, size);
        self.items.push(DisplayItem::Rect {
            rect: Rect {
                x: start,
                width: end - start,
                ..line
            },
            color: [179, 215, 255, 255],
        });
    }

    /// Paints a control's contents inside its content box.
    pub(super) fn paint_widget(
        &mut self,
        e: BoxRef<'a>,
        widget: &Widget,
        content: Rect,
        border_box: Rect,
    ) {
        let s = self.style(e);
        if s.visibility != Visibility::Visible {
            return;
        }
        let face = Face::for_style(s);
        let (ascent, descent) = face.metrics(s.font_size);
        let text =
            |items: &mut Vec<DisplayItem>, text: &str, x: f32, baseline: f32, color: [u8; 4]| {
                if !text.is_empty() {
                    items.push(DisplayItem::Text {
                        node: e.id,
                        x,
                        baseline,
                        text: text.into(),
                        size: s.font_size,
                        face,
                        color,
                        href: None,
                        letter_spacing: s.letter_spacing,
                    });
                }
            };
        let centered_baseline = content.y + (content.height - (ascent + descent)) / 2. + ascent;
        let color = rgba(s.color);
        self.items.push(DisplayItem::PushClip { rect: border_box });
        match widget {
            Widget::Text {
                text: value,
                placeholder,
                selection,
            } => {
                // Placeholder text in its `::placeholder` style (the UA
                // sheet gives every field one).
                let placeholder_style = placeholder
                    .then(|| {
                        self.styled
                            .tree
                            .pseudo_styles
                            .get(&(e.element, PseudoElement::Placeholder))
                    })
                    .flatten();
                let shown_color = placeholder_style.map_or(color, |p| rgba(p.color));
                let line = Rect {
                    y: centered_baseline - ascent,
                    height: ascent + descent,
                    ..content
                };
                // A value wider than the field scrolls to keep the caret in view.
                let scroll = selection.filter(|_| !*placeholder).map_or(0., |selection| {
                    let caret = text_width(&value[..selection.end], face, s.font_size);
                    (caret - content.width + 1.).max(0.)
                });
                let x = content.x - scroll;
                match selection {
                    Some(_) if *placeholder => self.caret(x, line, color),
                    Some(selection) => {
                        self.selection(value, *selection, x, line, face, s.font_size, color)
                    }
                    None => {}
                }
                match placeholder_style {
                    // Its own font, on the field's baseline.
                    Some(p) if !value.is_empty() => self.items.push(DisplayItem::Text {
                        node: e.id,
                        x,
                        baseline: centered_baseline,
                        text: value.as_str().into(),
                        size: p.font_size,
                        face: Face::for_style(p),
                        color: shown_color,
                        href: None,
                        letter_spacing: p.letter_spacing,
                    }),
                    _ => text(&mut self.items, value, x, centered_baseline, shown_color),
                }
            }
            Widget::Button(label) => {
                // Centered, but a label wider than the button overflows its end edge.
                let w = text_width(label, face, s.font_size);
                text(
                    &mut self.items,
                    label,
                    content.x + ((content.width - w) / 2.).max(0.),
                    centered_baseline,
                    color,
                );
            }
            Widget::Range(fraction) => {
                // A track, filled in the accent color up to the thumb, and a
                // round thumb (Chrome's look).
                let accent = [0, 117, 255, 255];
                let thumb = 16f32.min(content.height).min(content.width);
                let track_h = 8f32.min(content.height);
                let center_y = content.y + content.height / 2.;
                let track = Rect {
                    x: content.x,
                    y: center_y - track_h / 2.,
                    width: content.width,
                    height: track_h,
                };
                let thumb_x = content.x + (content.width - thumb) * fraction;
                let radius = [(track_h / 2., track_h / 2.); 4];
                self.items.push(DisplayItem::RoundedRect {
                    rect: track,
                    radii: radius,
                    color: [178, 178, 178, 255],
                });
                self.items.push(DisplayItem::RoundedRect {
                    rect: Rect {
                        x: track.x + 1.,
                        y: track.y + 1.,
                        width: (track.width - 2.).max(0.),
                        height: (track.height - 2.).max(0.),
                    },
                    radii: [(track_h / 2. - 1., track_h / 2. - 1.); 4],
                    color: [239, 239, 239, 255],
                });
                self.items.push(DisplayItem::RoundedRect {
                    rect: Rect {
                        width: (thumb_x + thumb / 2. - track.x).max(0.),
                        ..track
                    },
                    radii: radius,
                    color: accent,
                });
                self.items.push(DisplayItem::RoundedRect {
                    rect: Rect {
                        x: thumb_x,
                        y: center_y - thumb / 2.,
                        width: thumb,
                        height: thumb,
                    },
                    radii: [(thumb / 2., thumb / 2.); 4],
                    color: accent,
                });
            }
            Widget::Check { checked, radio } => {
                if *checked {
                    let accent = [0, 117, 255, 255];
                    if *radio {
                        let r = border_box.width.min(border_box.height) / 2.;
                        let dot = Rect {
                            x: border_box.x + r / 2.,
                            y: border_box.y + r / 2.,
                            width: r,
                            height: r,
                        };
                        self.items.push(DisplayItem::RoundedRect {
                            rect: border_box,
                            radii: [(r, r); 4],
                            color: accent,
                        });
                        self.items.push(DisplayItem::RoundedRect {
                            rect: dot,
                            radii: [(r / 2., r / 2.); 4],
                            color: [255, 255, 255, 255],
                        });
                    } else {
                        self.items.push(DisplayItem::RoundedRect {
                            rect: border_box,
                            radii: [(2., 2.); 4],
                            color: accent,
                        });
                        let size = border_box.height * 0.9;
                        let w = text_width("✓", Face::SansBold, size);
                        self.items.push(DisplayItem::Text {
                            node: e.id,
                            x: border_box.x + (border_box.width - w) / 2.,
                            baseline: border_box.y + border_box.height * 0.82,
                            text: "✓".into(),
                            size,
                            face: Face::SansBold,
                            color: [255, 255, 255, 255],
                            href: None,
                            letter_spacing: 0.,
                        });
                    }
                }
            }
            Widget::Select(value) => {
                text(&mut self.items, value, content.x, centered_baseline, color);
                // The arrow comes from the bundled face, which always has the glyph.
                let arrow_x = border_box.x + border_box.width - 14.;
                self.items.push(DisplayItem::Text {
                    node: e.id,
                    x: arrow_x,
                    baseline: centered_baseline,
                    text: "▾".into(),
                    size: s.font_size,
                    face: Face::Sans,
                    color,
                    href: None,
                    letter_spacing: 0.,
                });
            }
            Widget::TextArea {
                text: value,
                selection,
            } => {
                let line = line_height(s);
                let mut start = 0;
                for (i, l) in value.split('\n').enumerate() {
                    let top = content.y + line * i as f32;
                    let baseline = top + (line - (ascent + descent)) / 2. + ascent;
                    let end = start + l.len();
                    // The part of the selection on this line (the caret's line).
                    if let Some(selection) = selection
                        && selection.start <= end
                        && selection.end >= start
                        && (selection.start != selection.end || selection.start >= start)
                    {
                        let on_line = Selection {
                            start: selection.start.clamp(start, end) - start,
                            end: selection.end.clamp(start, end) - start,
                        };
                        let rect = Rect {
                            y: baseline - ascent,
                            height: ascent + descent,
                            ..content
                        };
                        self.selection(l, on_line, content.x, rect, face, s.font_size, color);
                    }
                    text(&mut self.items, l, content.x, baseline, color);
                    start = end + 1;
                }
            }
        }
        self.items.push(DisplayItem::PopClip);
    }
}
