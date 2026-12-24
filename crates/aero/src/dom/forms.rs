//! Form control state (HTML §4.10): the value and its dirty flag, checkedness,
//! option selectedness, the text selection, form owners and listed elements.
//! State that equals the content attributes (a clean value, checkedness or
//! selectedness) is not stored: it is read from the attributes, so parser- and
//! attribute-made controls need no bookkeeping. The renderer's widgets and
//! the `:checked` selector read through these methods, so they reflect values
//! set by script. The setters are public for the browser layer too (user
//! edits set the same dirty state).
use super::{Document, Element, NodeId, NodeKind};

/// Live state of one form control element (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControlState {
    /// The value when its dirty flag is set (input in value mode, textarea raw
    /// value); None means the default value.
    pub value: Option<String>,
    /// Checkedness once it differs from the `checked` attribute (set by
    /// script, or unchecked by another radio of the group); None follows it.
    pub checked: Option<bool>,
    /// The dirty checkedness flag: attribute changes no longer apply.
    pub dirty_checked: bool,
    /// Option selectedness once set by script or by the select; None follows
    /// the `selected` attribute.
    pub selected: Option<bool>,
    /// An option's dirtiness: `selected` attribute changes no longer apply.
    pub dirty_selected: bool,
    /// A drop-down select left with no selected option by its `selectedIndex`
    /// or `value` setter; the next selectedness setting algorithm run (option
    /// insertion or removal, an option's selectedness change, reset) picks
    /// its first enabled option again.
    pub unselected: bool,
    /// Text selection as UTF-16 offsets (start, end) and direction (0 none,
    /// 1 forward, 2 backward); clamped to the value's length when read.
    pub selection: (u32, u32, u8),
}

/// The `type` of an input element: its state, from the attribute's keyword
/// (an unknown or missing value is the Text state).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputType {
    Hidden,
    Text,
    Search,
    Tel,
    Url,
    Email,
    Password,
    Date,
    Month,
    Week,
    Time,
    DateTimeLocal,
    Number,
    Range,
    Color,
    Checkbox,
    Radio,
    File,
    Submit,
    Image,
    Reset,
    Button,
}

/// How an input's `value` IDL attribute behaves (HTML §4.10.5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueMode {
    /// The element's value, with a dirty flag.
    Value,
    /// The `value` content attribute, or "".
    Default,
    /// The `value` content attribute, or "on".
    DefaultOn,
    /// The selected files' names ("" without files).
    Filename,
}

impl InputType {
    const KEYWORDS: [(&'static str, InputType); 22] = [
        ("hidden", Self::Hidden),
        ("text", Self::Text),
        ("search", Self::Search),
        ("tel", Self::Tel),
        ("url", Self::Url),
        ("email", Self::Email),
        ("password", Self::Password),
        ("date", Self::Date),
        ("month", Self::Month),
        ("week", Self::Week),
        ("time", Self::Time),
        ("datetime-local", Self::DateTimeLocal),
        ("number", Self::Number),
        ("range", Self::Range),
        ("color", Self::Color),
        ("checkbox", Self::Checkbox),
        ("radio", Self::Radio),
        ("file", Self::File),
        ("submit", Self::Submit),
        ("image", Self::Image),
        ("reset", Self::Reset),
        ("button", Self::Button),
    ];
    /// The state of a `type` attribute value (ASCII case-insensitive).
    pub fn parse(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::Text;
        };
        Self::KEYWORDS
            .iter()
            .find(|(keyword, _)| keyword.eq_ignore_ascii_case(value))
            .map_or(Self::Text, |(_, kind)| *kind)
    }
    /// The canonical keyword (the `type` IDL attribute).
    pub fn as_str(self) -> &'static str {
        Self::KEYWORDS
            .iter()
            .find(|(_, kind)| *kind == self)
            .map_or("text", |(keyword, _)| keyword)
    }
    pub fn value_mode(self) -> ValueMode {
        match self {
            Self::Hidden | Self::Submit | Self::Image | Self::Reset | Self::Button => {
                ValueMode::Default
            }
            Self::Checkbox | Self::Radio => ValueMode::DefaultOn,
            Self::File => ValueMode::Filename,
            _ => ValueMode::Value,
        }
    }
    /// Types whose selection APIs apply (text, search, url, tel, password).
    pub fn has_selection(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Search | Self::Url | Self::Tel | Self::Password
        )
    }
    /// Types edited as a line of text (typing changes the value).
    pub fn is_text_field(self) -> bool {
        self.has_selection() || matches!(self, Self::Email | Self::Number)
    }
}

const HTML: &str = "http://www.w3.org/1999/xhtml";

/// Listed form-associated elements (HTML §4.10.2), the members of
/// `form.elements` (minus image buttons).
const LISTED: [&str; 7] = [
    "button", "fieldset", "input", "object", "output", "select", "textarea",
];

fn strip_newlines(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n'))
        .collect()
}
fn trim_ascii(value: &str) -> &str {
    value.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '))
}

/// HTML "valid floating-point number" parsing: None unless the whole string
/// is one (no leading `+`, whitespace, `Infinity` or hex).
pub fn parse_number(value: &str) -> Option<f64> {
    let bytes = value.as_bytes();
    let mut index = usize::from(bytes.first() == Some(&b'-'));
    let digits = |index: &mut usize| {
        let start = *index;
        while bytes.get(*index).is_some_and(u8::is_ascii_digit) {
            *index += 1;
        }
        *index - start
    };
    let integer = digits(&mut index);
    let mut fraction = 0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        fraction = digits(&mut index);
        if fraction == 0 {
            return None;
        }
    }
    if integer == 0 && fraction == 0 {
        return None;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        if digits(&mut index) == 0 {
            return None;
        }
    }
    if index != bytes.len() {
        return None;
    }
    value
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}

/// "Best representation of the number as a floating-point number": the
/// shortest round-trip form, integers without a fraction.
pub fn format_number(number: f64) -> String {
    if number == 0. {
        return "0".into();
    }
    format!("{number}")
}

fn digits(value: &str, count: usize) -> Option<u32> {
    (value.len() == count && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}
fn year(value: &str) -> Option<u32> {
    (value.len() >= 4 && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
        .filter(|year| *year > 0)
}
fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
fn valid_month(value: &str) -> bool {
    let Some((y, m)) = value.rsplit_once('-') else {
        return false;
    };
    year(y).is_some() && digits(m, 2).is_some_and(|m| (1..=12).contains(&m))
}
fn valid_date(value: &str) -> bool {
    let Some((ym, d)) = value.rsplit_once('-') else {
        return false;
    };
    let Some((y, m)) = ym.rsplit_once('-') else {
        return false;
    };
    let (Some(y), Some(m), Some(d)) = (year(y), digits(m, 2), digits(d, 2)) else {
        return false;
    };
    (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)
}
fn valid_week(value: &str) -> bool {
    let Some((y, w)) = value.split_once("-W") else {
        return false;
    };
    // Every year has week 52; week 53 is accepted without the calendar check.
    year(y).is_some() && digits(w, 2).is_some_and(|w| (1..=53).contains(&w))
}
fn valid_time(value: &str) -> bool {
    let mut parts = value.splitn(3, ':');
    let (Some(h), Some(m)) = (parts.next(), parts.next()) else {
        return false;
    };
    let clock = digits(h, 2).is_some_and(|h| h < 24) && digits(m, 2).is_some_and(|m| m < 60);
    clock
        && parts.next().is_none_or(|s| {
            let (whole, fraction) = s.split_once('.').unwrap_or((s, "1"));
            digits(whole, 2).is_some_and(|s| s < 60)
                && (1..=3).contains(&fraction.len())
                && fraction.bytes().all(|b| b.is_ascii_digit())
        })
}

impl Document {
    fn html_element(&self, id: NodeId) -> Option<&Element> {
        match &self.get(id)?.kind {
            NodeKind::Element(element) if &*element.name.ns == HTML => Some(element),
            _ => None,
        }
    }
    fn is_html(&self, id: NodeId, local: &str) -> bool {
        self.html_element(id)
            .is_some_and(|element| &*element.name.local == local)
    }
    /// The element's control state, if it has any.
    pub fn control_state(&self, id: NodeId) -> Option<&ControlState> {
        match &self.get(id)?.kind {
            NodeKind::Element(element) => element.control.as_deref(),
            _ => None,
        }
    }
    /// The element's control state, created on first use. Bumps the version
    /// like every mutable node access, so cached reads and styles refresh.
    pub fn control_state_mut(&mut self, id: NodeId) -> Option<&mut ControlState> {
        match &mut self.get_mut(id)?.kind {
            NodeKind::Element(element) => Some(element.control.get_or_insert_default()),
            _ => None,
        }
    }

    /// The state of an input element's `type` attribute.
    pub fn input_type(&self, id: NodeId) -> InputType {
        InputType::parse(self.html_element(id).and_then(|e| e.attr("type")))
    }

    /// The value sanitization algorithm of an input of type `kind` (HTML
    /// §4.10.5.1); range values also depend on min, max and step.
    pub fn sanitize_value(&self, id: NodeId, kind: InputType, value: &str) -> String {
        match kind {
            InputType::Text | InputType::Search | InputType::Tel | InputType::Password => {
                strip_newlines(value)
            }
            InputType::Url => trim_ascii(&strip_newlines(value)).to_owned(),
            InputType::Email => {
                let value = strip_newlines(value);
                if self
                    .html_element(id)
                    .is_some_and(|e| e.attr("multiple").is_some())
                {
                    value
                        .split(',')
                        .map(trim_ascii)
                        .collect::<Vec<_>>()
                        .join(",")
                } else {
                    trim_ascii(&value).to_owned()
                }
            }
            InputType::Number => {
                if parse_number(value).is_some() {
                    value.to_owned()
                } else {
                    String::new()
                }
            }
            InputType::Range => format_number(self.range_value(id, parse_number(value))),
            InputType::Color => {
                let simple = value.len() == 7
                    && value.starts_with('#')
                    && value[1..].bytes().all(|b| b.is_ascii_hexdigit());
                if simple {
                    value.to_ascii_lowercase()
                } else {
                    "#000000".into()
                }
            }
            InputType::Date if valid_date(value) => value.to_owned(),
            InputType::Month if valid_month(value) => value.to_owned(),
            InputType::Week if valid_week(value) => value.to_owned(),
            InputType::Time if valid_time(value) => value.to_owned(),
            InputType::DateTimeLocal => {
                // A valid local date and time, normalized to the `T` separator.
                match value.split_once(['T', ' ']) {
                    Some((date, time)) if valid_date(date) && valid_time(time) => {
                        format!("{date}T{time}")
                    }
                    _ => String::new(),
                }
            }
            InputType::Date | InputType::Month | InputType::Week | InputType::Time => String::new(),
            _ => value.to_owned(),
        }
    }

    /// The range bounds (min, max) and step; `max` is never below `min`.
    pub fn range_bounds(&self, id: NodeId) -> (f64, f64, Option<f64>) {
        let attribute = |name: &str| {
            self.html_element(id)
                .and_then(|e| e.attr(name))
                .and_then(parse_number)
        };
        let min = attribute("min").unwrap_or(0.);
        let max = attribute("max").unwrap_or(100.).max(min);
        let step = match self.html_element(id).and_then(|e| e.attr("step")) {
            Some(step) if step.eq_ignore_ascii_case("any") => None,
            Some(step) => Some(parse_number(step).filter(|s| *s > 0.).unwrap_or(1.)),
            None => Some(1.),
        };
        (min, max, step)
    }

    /// A range input's value: an unparsable value becomes the default (the
    /// midpoint), then it is clamped and snapped to the step from `min`.
    fn range_value(&self, id: NodeId, value: Option<f64>) -> f64 {
        let (min, max, step) = self.range_bounds(id);
        let mut value = value.unwrap_or(min + (max - min) / 2.).clamp(min, max);
        if let Some(step) = step {
            let steps = ((value - min) / step).round();
            value = min + steps * step;
            if value > max {
                value -= step;
            }
            // Keep the decimal places of the step and min.
            value = (value * 1e12).round() / 1e12;
        }
        value
    }

    /// The value of an input element (its `value` IDL attribute).
    pub fn input_value(&self, id: NodeId) -> String {
        let kind = self.input_type(id);
        let attribute = self.html_element(id).and_then(|e| e.attr("value"));
        match kind.value_mode() {
            ValueMode::Default => attribute.unwrap_or_default().to_owned(),
            ValueMode::DefaultOn => attribute.unwrap_or("on").to_owned(),
            // What the control shows: script (forms.js) keeps the chosen
            // file's name here; the `value` attribute is ignored.
            ValueMode::Filename => self
                .control_state(id)
                .and_then(|state| state.value.clone())
                .unwrap_or_default(),
            ValueMode::Value => {
                let raw = self
                    .control_state(id)
                    .and_then(|state| state.value.as_deref())
                    .or(attribute)
                    .unwrap_or_default();
                self.sanitize_value(id, kind, raw)
            }
        }
    }

    /// Sets an input's value (value mode only): sanitized, with the dirty
    /// flag. Returns the new value.
    pub fn set_input_value(&mut self, id: NodeId, value: &str) -> String {
        let kind = self.input_type(id);
        let value = self.sanitize_value(id, kind, value);
        if let Some(state) = self.control_state_mut(id) {
            state.value = Some(value.clone());
        }
        value
    }

    /// A textarea's API value: the raw value (dirty, else its child text),
    /// with CRLF and CR normalized to LF.
    pub fn textarea_value(&self, id: NodeId) -> String {
        let raw = match self.control_state(id).and_then(|s| s.value.clone()) {
            Some(value) => value,
            None => self
                .children(id)
                .filter_map(|child| match &self.node(child).kind {
                    NodeKind::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect(),
        };
        raw.replace("\r\n", "\n").replace('\r', "\n")
    }

    /// Sets a textarea's raw value (normalized) with the dirty flag.
    pub fn set_textarea_value(&mut self, id: NodeId, value: &str) -> String {
        let value = value.replace("\r\n", "\n").replace('\r', "\n");
        if let Some(state) = self.control_state_mut(id) {
            state.value = Some(value.clone());
        }
        value
    }

    /// An input's checkedness.
    pub fn checkedness(&self, id: NodeId) -> bool {
        match self.control_state(id).and_then(|state| state.checked) {
            Some(checked) => checked,
            None => self
                .html_element(id)
                .is_some_and(|e| e.attr("checked").is_some()),
        }
    }

    /// Sets an input's checkedness with the dirty flag. A checked radio
    /// button unchecks the rest of its group.
    pub fn set_checkedness(&mut self, id: NodeId, checked: bool) {
        if let Some(state) = self.control_state_mut(id) {
            state.checked = Some(checked);
            state.dirty_checked = true;
        }
        self.uncheck_radio_group(id);
    }

    /// When `id` is a checked radio button, unchecks the rest of its group.
    /// Only their checkedness changes: their dirty flags do not, so a clean
    /// one still follows later `checked` attribute changes.
    fn uncheck_radio_group(&mut self, id: NodeId) {
        if !self.is_html(id, "input")
            || self.input_type(id) != InputType::Radio
            || !self.checkedness(id)
        {
            return;
        }
        for other in self.radio_group(id) {
            if other != id
                && self.checkedness(other)
                && let Some(state) = self.control_state_mut(other)
            {
                state.checked = Some(false);
            }
        }
    }

    /// The radio buttons in the same group as `id` (same tree, form owner and
    /// non-empty name), including itself, in tree order.
    pub fn radio_group(&self, id: NodeId) -> Vec<NodeId> {
        let Some(name) = self
            .html_element(id)
            .and_then(|e| e.attr("name"))
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
        else {
            return vec![id];
        };
        let owner = self.form_owner(id);
        self.descendants(self.tree_root(id).unwrap_or(id))
            .into_iter()
            .filter(|&other| {
                self.is_html(other, "input")
                    && self.input_type(other) == InputType::Radio
                    && self.html_element(other).and_then(|e| e.attr("name")) == Some(&name)
                    && self.form_owner(other) == owner
            })
            .collect()
    }

    /// Inclusive descendants of `id` in tree order.
    fn descendants(&self, id: NodeId) -> Vec<NodeId> {
        let mut nodes = Vec::new();
        let mut pending = vec![id];
        while let Some(node) = pending.pop() {
            nodes.push(node);
            let mut child = self.node(node).last_child;
            while let Some(c) = child {
                pending.push(c);
                child = self.node(c).previous_sibling;
            }
        }
        nodes
    }

    /// An option's selectedness. In a drop-down box it is the option that
    /// `selected_index` picks, which the selectedness setting algorithm would
    /// leave as the only selected one.
    pub fn option_selected(&self, id: NodeId) -> bool {
        match self.option_select(id) {
            Some(select) if self.select_single(select) => self
                .selected_index(select)
                .is_some_and(|index| self.select_options(select).get(index) == Some(&id)),
            _ => self.stored_selectedness(id),
        }
    }

    /// Selectedness as stored (dirty) or from the `selected` attribute.
    fn stored_selectedness(&self, id: NodeId) -> bool {
        match self.control_state(id).and_then(|state| state.selected) {
            Some(selected) => selected,
            None => self
                .html_element(id)
                .is_some_and(|e| e.attr("selected").is_some()),
        }
    }

    /// The list of options of a select: option children, and option children
    /// of optgroup children, in tree order.
    pub fn select_options(&self, select: NodeId) -> Vec<NodeId> {
        let mut options = Vec::new();
        for child in self.children(select) {
            if self.is_html(child, "option") {
                options.push(child);
            } else if self.is_html(child, "optgroup") {
                options.extend(
                    self.children(child)
                        .filter(|&option| self.is_html(option, "option")),
                );
            }
        }
        options
    }

    /// Whether a select shows a drop-down box (no `multiple`, display size 1),
    /// in which exactly one option is selected when any exists.
    fn select_single(&self, select: NodeId) -> bool {
        self.html_element(select).is_some_and(|e| {
            e.attr("multiple").is_none()
                && e.attr("size")
                    .and_then(|size| trim_ascii(size).parse::<u32>().ok())
                    .is_none_or(|size| size <= 1)
        })
    }

    fn option_disabled(&self, option: NodeId) -> bool {
        self.html_element(option)
            .is_some_and(|e| e.attr("disabled").is_some())
            || self.node(option).parent.is_some_and(|parent| {
                self.is_html(parent, "optgroup")
                    && self
                        .html_element(parent)
                        .is_some_and(|e| e.attr("disabled").is_some())
            })
    }

    /// `selectedIndex`: the first selected option, where a drop-down box
    /// shows its last selected option (the selectedness setting algorithm
    /// leaves only that one), else its first enabled option unless the
    /// select was explicitly left without a selection.
    pub fn selected_index(&self, select: NodeId) -> Option<usize> {
        let options = self.select_options(select);
        if !self.select_single(select) {
            return options.iter().position(|&o| self.stored_selectedness(o));
        }
        options
            .iter()
            .rposition(|&o| self.stored_selectedness(o))
            .or_else(|| {
                if self.control_state(select).is_some_and(|s| s.unselected) {
                    return None;
                }
                options.iter().position(|&o| !self.option_disabled(o))
            })
    }

    /// Sets an option's selectedness with its dirtiness, then asks its select
    /// for a reset (selecting one in a drop-down box deselects the others).
    pub fn set_option_selected(&mut self, option: NodeId, selected: bool) {
        if let Some(state) = self.control_state_mut(option) {
            state.selected = Some(selected);
            state.dirty_selected = true;
        }
        self.option_selectedness_changed(option);
    }

    /// The select of `option` after its selectedness changed: it leaves the
    /// explicit no-selection state, and in a drop-down box a selected option
    /// deselects the others (whose dirtiness does not change).
    fn option_selectedness_changed(&mut self, option: NodeId) {
        let Some(select) = self.option_select(option) else {
            return;
        };
        self.clear_unselected(select);
        if !self.select_single(select) || !self.stored_selectedness(option) {
            return;
        }
        for other in self.select_options(select) {
            if other != option
                && self.stored_selectedness(other)
                && let Some(state) = self.control_state_mut(other)
            {
                state.selected = Some(false);
            }
        }
    }

    fn clear_unselected(&mut self, select: NodeId) {
        if self.control_state(select).is_some_and(|s| s.unselected)
            && let Some(state) = self.control_state_mut(select)
        {
            state.unselected = false;
        }
    }

    /// Deselects every option but `chosen` (which becomes selected and
    /// dirty); without one, a drop-down box is left with no selection.
    fn select_only(&mut self, select: NodeId, chosen: Option<NodeId>) {
        for option in self.select_options(select) {
            if Some(option) != chosen
                && self.stored_selectedness(option)
                && let Some(state) = self.control_state_mut(option)
            {
                state.selected = Some(false);
            }
        }
        if let Some(state) = chosen.and_then(|option| self.control_state_mut(option)) {
            state.selected = Some(true);
            state.dirty_selected = true;
        }
        if chosen.is_none() {
            if let Some(state) = self.control_state_mut(select) {
                state.unselected = true;
            }
        } else {
            self.clear_unselected(select);
        }
    }

    /// Selects only the option at `index` (none when out of range).
    pub fn set_selected_index(&mut self, select: NodeId, index: i64) {
        let chosen = usize::try_from(index)
            .ok()
            .and_then(|index| self.select_options(select).get(index).copied());
        self.select_only(select, chosen);
    }

    /// The select element an option belongs to (parent, or the optgroup's).
    pub fn option_select(&self, option: NodeId) -> Option<NodeId> {
        let parent = self.node(option).parent?;
        if self.is_html(parent, "select") {
            return Some(parent);
        }
        let grandparent = self.node(parent).parent?;
        (self.is_html(parent, "optgroup") && self.is_html(grandparent, "select"))
            .then_some(grandparent)
    }

    /// An option's label text: its descendant text with ASCII whitespace
    /// stripped and collapsed.
    pub fn option_text(&self, option: NodeId) -> String {
        self.text_content(option)
            .split(['\t', '\n', '\x0C', '\r', ' '])
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// An option's value: its `value` attribute, else its text.
    pub fn option_value(&self, option: NodeId) -> String {
        match self.html_element(option).and_then(|e| e.attr("value")) {
            Some(value) => value.to_owned(),
            None => self.option_text(option),
        }
    }

    /// A select's value: the first selected option's value, or "".
    pub fn select_value(&self, select: NodeId) -> String {
        self.selected_index(select)
            .map(|index| self.option_value(self.select_options(select)[index]))
            .unwrap_or_default()
    }

    /// Setting a select's value selects the first option with that value and
    /// deselects every other one.
    pub fn set_select_value(&mut self, select: NodeId, value: &str) {
        let chosen = self
            .select_options(select)
            .into_iter()
            .find(|&option| self.option_value(option) == value);
        self.select_only(select, chosen);
    }

    /// The form owner of a form-associated element: the form its `form`
    /// attribute names (by ID in its tree), else its nearest form ancestor.
    pub fn form_owner(&self, id: NodeId) -> Option<NodeId> {
        let element = self.html_element(id)?;
        if &*element.name.local == "form" {
            return None;
        }
        if let Some(name) = element.attr("form") {
            if name.is_empty() {
                return None;
            }
            return self
                .descendants(self.tree_root(id).unwrap_or(id))
                .into_iter()
                .find(|&node| {
                    self.html_element(node)
                        .is_some_and(|e| e.attr("id") == Some(name))
                })
                .filter(|&node| self.is_html(node, "form"));
        }
        let mut ancestor = self.node(id).parent;
        while let Some(node) = ancestor {
            if self.is_html(node, "form") {
                return Some(node);
            }
            ancestor = self.node(node).parent;
        }
        None
    }

    /// The listed elements whose form owner is `form`, in tree order
    /// (`form.elements`, which skips image buttons).
    pub fn form_elements(&self, form: NodeId) -> Vec<NodeId> {
        let mut elements = self.form_listed_elements(form);
        elements.retain(|&node| {
            !(self.is_html(node, "input") && self.input_type(node) == InputType::Image)
        });
        elements
    }

    /// Every listed element whose form owner is `form`, image buttons
    /// included (the form's submittable elements and reset targets).
    pub fn form_listed_elements(&self, form: NodeId) -> Vec<NodeId> {
        self.descendants(self.tree_root(form).unwrap_or(form))
            .into_iter()
            .filter(|&node| {
                self.html_element(node)
                    .is_some_and(|e| LISTED.contains(&&*e.name.local))
                    && self.form_owner(node) == Some(form)
            })
            .collect()
    }

    /// The reset algorithm of a form: every control's dirty flags are
    /// cleared, so values, checkedness and selectedness follow their
    /// attributes again.
    pub fn reset_form(&mut self, form: NodeId) {
        for control in self.form_elements(form) {
            let options = if self.is_html(control, "select") {
                self.select_options(control)
            } else {
                Vec::new()
            };
            for node in std::iter::once(control).chain(options) {
                if self.control_state(node).is_some()
                    && let Some(state) = self.control_state_mut(node)
                {
                    *state = ControlState::default();
                }
            }
            // A reset radio that comes out checked unchecks the rest of its
            // group, so the last checked one in tree order stays checked.
            self.uncheck_radio_group(control);
        }
    }

    /// Before an attribute of `id` changes: an input's value mode and value
    /// when its `type` changes, for `form_attribute_changed`.
    pub(crate) fn form_attribute_changing(
        &self,
        id: NodeId,
        name: &str,
    ) -> Option<(ValueMode, String)> {
        if name != "type" || !self.is_html(id, "input") {
            return None;
        }
        let mode = self.input_type(id).value_mode();
        let value = if mode == ValueMode::Value {
            self.input_value(id)
        } else {
            String::new()
        };
        Some((mode, value))
    }

    /// After an attribute of `id` was set or removed: clean checkedness and
    /// selectedness follow `checked` and `selected` (a checked radio or a
    /// selected option deselecting the others), a radio that changes group
    /// keeps its group exclusive, and a `type` change runs the input's value
    /// mode transition (HTML §4.10.5).
    pub(crate) fn form_attribute_changed(
        &mut self,
        id: NodeId,
        name: &str,
        before: Option<(ValueMode, String)>,
    ) {
        if self.is_html(id, "input") {
            match name {
                "checked" => {
                    if self.control_state(id).is_some_and(|s| !s.dirty_checked)
                        && let Some(state) = self.control_state_mut(id)
                    {
                        state.checked = None;
                    }
                }
                "type" => {
                    let new = self.input_type(id).value_mode();
                    match before {
                        Some((ValueMode::Value, value))
                            if !value.is_empty()
                                && matches!(new, ValueMode::Default | ValueMode::DefaultOn) =>
                        {
                            let _ = self.set_attribute(id, "value", &value);
                        }
                        Some((old, _))
                            if old != new
                                && matches!(new, ValueMode::Value | ValueMode::Filename) =>
                        {
                            if self.control_state(id).is_some()
                                && let Some(state) = self.control_state_mut(id)
                            {
                                state.value = None;
                            }
                        }
                        _ => {}
                    }
                }
                "name" | "form" => {}
                _ => return,
            }
            self.uncheck_radio_group(id);
        } else if name == "selected" && self.is_html(id, "option") {
            if self.control_state(id).is_some_and(|s| !s.dirty_selected)
                && let Some(state) = self.control_state_mut(id)
            {
                state.selected = None;
            }
            self.option_selectedness_changed(id);
        }
    }

    /// After `child` was inserted under `parent` or removed from it: the
    /// insertion steps of radio buttons (a checked one unchecks the rest of
    /// its new group) and of options (a selected one deselects the others in
    /// a drop-down box), and a select whose options changed runs the
    /// selectedness setting algorithm again. Only documents that ever
    /// Clears `<select>` unselectedness when children of `parent` change.
    pub(crate) fn clear_select_unselected(&mut self, parent: NodeId) {
        if !self.form_controls {
            return;
        }
        let select = if self.is_html(parent, "select") {
            Some(parent)
        } else if self.is_html(parent, "optgroup") {
            self.node(parent)
                .parent
                .filter(|&grandparent| self.is_html(grandparent, "select"))
        } else {
            None
        };
        if let Some(select) = select {
            self.clear_unselected(select);
        }
    }

    /// Runs the radio/option insertion steps for a single newly inserted
    /// `<input>` or `<option>` element.
    #[cfg(feature = "script")]
    pub(crate) fn form_control_inserted(&mut self, node: NodeId, is_input: bool) {
        if is_input {
            self.uncheck_radio_group(node);
        } else if self.stored_selectedness(node) {
            self.option_selectedness_changed(node);
        }
    }

    /// Form tree-change steps: `<select>` unselectedness, and for documents that
    /// created an input or option walk the inserted subtree.
    pub(crate) fn form_tree_changed(&mut self, parent: NodeId, child: NodeId, inserted: bool) {
        if !self.form_controls {
            return;
        }
        self.clear_select_unselected(parent);
        if !inserted || !matches!(self.node(child).kind, NodeKind::Element(_)) {
            return;
        }
        // A leaf (a parser build links each node before its children): no walk.
        if self.node(child).first_child.is_none() {
            let (input, option) = match &self.node(child).kind {
                NodeKind::Element(element) if element.name.ns == html5ever::ns!(html) => (
                    element.name.local == html5ever::local_name!("input"),
                    element.name.local == html5ever::local_name!("option"),
                ),
                _ => (false, false),
            };
            if input {
                self.uncheck_radio_group(child);
            } else if option && self.stored_selectedness(child) {
                self.option_selectedness_changed(child);
            }
            return;
        }
        // One pass with atom comparisons (inserted lists are walked whole).
        let mut controls = Vec::new();
        for node in self.descendants(child) {
            if let NodeKind::Element(element) = &self.node(node).kind
                && element.name.ns == html5ever::ns!(html)
            {
                if element.name.local == html5ever::local_name!("input") {
                    controls.push((node, true));
                } else if element.name.local == html5ever::local_name!("option") {
                    controls.push((node, false));
                }
            }
        }
        for (node, input) in controls {
            if input {
                self.uncheck_radio_group(node);
            } else if self.stored_selectedness(node) {
                self.option_selectedness_changed(node);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(html: &str) -> Document {
        crate::parser::parse(html.as_bytes()).unwrap()
    }

    #[test]
    fn values_follow_attributes_until_dirty_and_are_sanitized() {
        let mut doc = parse(
            "<form id=f><input id=t value=a><input id=n type=NUMBER value=x>\
             <input id=r type=range min=0 max=10 step=2 value=5><input id=c type=checkbox checked>\
             <select id=s><option>a<option selected value=B>b</select><textarea id=a>x\r\ny</textarea></form>",
        );
        let id = |doc: &Document, value: &str| doc.get_element_by_id(value).unwrap();
        let (t, n, r, c, s, a) = (
            id(&doc, "t"),
            id(&doc, "n"),
            id(&doc, "r"),
            id(&doc, "c"),
            id(&doc, "s"),
            id(&doc, "a"),
        );
        assert_eq!(doc.input_value(t), "a");
        assert_eq!(doc.input_type(n), InputType::Number);
        assert_eq!(doc.input_value(n), "");
        assert_eq!(doc.input_value(r), "6");
        assert!(doc.checkedness(c));
        assert_eq!(doc.select_value(s), "B");
        assert_eq!(doc.textarea_value(a), "x\ny");
        doc.set_attribute(t, "value", "b").unwrap();
        assert_eq!(doc.input_value(t), "b");
        assert_eq!(doc.set_input_value(t, "line\nbreak"), "linebreak");
        doc.set_attribute(t, "value", "c").unwrap();
        assert_eq!(doc.input_value(t), "linebreak");
        doc.set_checkedness(c, false);
        doc.set_select_value(s, "a");
        assert_eq!(doc.selected_index(s), Some(0));
        let form = id(&doc, "f");
        assert_eq!(doc.form_elements(form).len(), 6);
        doc.reset_form(form);
        assert_eq!(doc.input_value(t), "c");
        assert!(doc.checkedness(c));
        assert_eq!(doc.selected_index(s), Some(1));
    }

    #[test]
    fn radio_groups_and_date_values() {
        let mut doc = parse(
            "<input id=a type=radio name=g checked><input id=b type=radio name=g>\
             <form><input id=c type=radio name=g checked></form><input id=d type=date value=2024-02-30>",
        );
        let id = |value: &str| doc.get_element_by_id(value).unwrap();
        let (a, b, c, d) = (id("a"), id("b"), id("c"), id("d"));
        assert_eq!(doc.radio_group(a), vec![a, b]);
        doc.set_checkedness(b, true);
        assert!(!doc.checkedness(a) && doc.checkedness(b) && doc.checkedness(c));
        assert_eq!(doc.input_value(d), "");
        assert_eq!(doc.set_input_value(d, "2024-02-29"), "2024-02-29");
        assert_eq!(parse_number("1e3"), Some(1000.));
        for invalid in ["", "+1", " 1", "1.", ".", "0x1", "Infinity", "1e"] {
            assert_eq!(parse_number(invalid), None, "{invalid}");
        }
    }
}
