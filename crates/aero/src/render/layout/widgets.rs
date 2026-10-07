//! Default rendering of form controls: intrinsic sizes and painted contents
//! (value, placeholder, label, check state). Interaction lives in the browser layer.
use super::*;

pub(super) enum Widget {
    /// Single-line text field; `placeholder` marks placeholder text.
    Text {
        text: String,
        placeholder: bool,
    },
    Button(String),
    Check {
        checked: bool,
        radio: bool,
    },
    Select(String),
    TextArea(String),
}

/// Average advance used for `size`/`cols` (HTML's "average character width").
fn average_char_width(s: &ComputedStyle) -> f32 {
    text_width("0", Face::for_style(s), s.font_size)
}

impl<'a> Layout<'a> {
    pub(super) fn widget(&self, e: BoxRef<'a>) -> Option<Widget> {
        if e.pseudo.is_some() || !e.element.is_html() {
            return None;
        }
        let attr = |name: &str| e.attr(name).map(str::to_owned);
        match e.local_name() {
            "input" => {
                let kind = attr("type").unwrap_or_default().trim().to_ascii_lowercase();
                Some(match kind.as_str() {
                    "hidden" | "image" => return None,
                    "checkbox" | "radio" => Widget::Check {
                        checked: e.attr("checked").is_some(),
                        radio: kind == "radio",
                    },
                    "submit" => Widget::Button(attr("value").unwrap_or_else(|| "Submit".into())),
                    "reset" => Widget::Button(attr("value").unwrap_or_else(|| "Reset".into())),
                    "button" => Widget::Button(attr("value").unwrap_or_default()),
                    "file" => Widget::Button("Choose File".into()),
                    _ => {
                        let value = attr("value").unwrap_or_default();
                        if value.is_empty() {
                            Widget::Text {
                                text: attr("placeholder").unwrap_or_default(),
                                placeholder: true,
                            }
                        } else if kind == "password" {
                            Widget::Text {
                                text: "•".repeat(value.chars().count()),
                                placeholder: false,
                            }
                        } else {
                            Widget::Text {
                                text: value,
                                placeholder: false,
                            }
                        }
                    }
                })
            }
            "select" => {
                let mut options = Vec::new();
                let mut pending = vec![e.id];
                while let Some(id) = pending.pop() {
                    if let Some(o) = DomElement::new(self.doc, id)
                        && o.local_name() == "option"
                    {
                        options.push((
                            o.attr("selected").is_some(),
                            self.doc
                                .text_content(id)
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" "),
                        ));
                        continue;
                    }
                    let mut child = self.doc.node(id).last_child;
                    while let Some(c) = child {
                        pending.push(c);
                        child = self.doc.node(c).previous_sibling;
                    }
                }
                let shown = options
                    .iter()
                    .find(|(selected, _)| *selected)
                    .or(options.first());
                Some(Widget::Select(
                    shown.map(|(_, t)| t.clone()).unwrap_or_default(),
                ))
            }
            "textarea" => Some(Widget::TextArea(self.doc.text_content(e.id))),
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
            Widget::TextArea(_) => (
                number("cols", 20.) * average_char_width(s),
                number("rows", 2.) * line,
            ),
        }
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
                        text: text.to_owned(),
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
            } => {
                let color = if *placeholder {
                    [117, 117, 117, 255]
                } else {
                    color
                };
                text(&mut self.items, value, content.x, centered_baseline, color);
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
            Widget::TextArea(value) => {
                let line = line_height(s);
                for (i, l) in value.split('\n').enumerate() {
                    let baseline =
                        content.y + line * i as f32 + (line - (ascent + descent)) / 2. + ascent;
                    text(&mut self.items, l, content.x, baseline, color);
                }
            }
        }
        self.items.push(DisplayItem::PopClip);
    }
}
