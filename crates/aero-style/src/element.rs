//! The DOM interface style computation needs. Hosts implement it for a cheap
//! copyable handle, e.g. `(&Document, NodeId)`.

/// Dynamic element state for state pseudo-classes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ElementState(pub u16);

impl ElementState {
    pub const HOVER: Self = Self(1);
    pub const ACTIVE: Self = Self(1 << 1);
    pub const FOCUS: Self = Self(1 << 2);
    pub const FOCUS_VISIBLE: Self = Self(1 << 3);
    pub const FOCUS_WITHIN: Self = Self(1 << 4);
    pub const CHECKED: Self = Self(1 << 5);
    pub const DISABLED: Self = Self(1 << 6);
    pub const ENABLED: Self = Self(1 << 7);
    pub const TARGET: Self = Self(1 << 8);
    pub const MODAL: Self = Self(1 << 9);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for ElementState {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

pub trait Element: Copy + Eq + std::hash::Hash {
    /// A key that tells this element apart from the others of its document
    /// (`MatchContext::scope`).
    fn opaque(&self) -> u64;
    fn parent_element(&self) -> Option<Self>;
    fn prev_sibling_element(&self) -> Option<Self>;
    fn next_sibling_element(&self) -> Option<Self>;
    fn first_child_element(&self) -> Option<Self>;
    /// True for the document element (`<html>`), whose parent is the document.
    fn is_document_element(&self) -> bool;
    /// ASCII-lowercase local name for HTML elements.
    fn local_name(&self) -> &str;
    fn id(&self) -> Option<&str>;
    fn attr(&self, name: &str) -> Option<&str>;
    /// Calls `f` with each attribute's (lowercase) name. Rules whose subject needs an
    /// attribute are only tried on elements that report it.
    fn for_each_attr_name(&self, f: &mut dyn FnMut(&str));
    /// `:empty`: no element children and no non-empty text.
    fn is_empty(&self) -> bool;

    fn has_class(&self, class: &str, case_insensitive: bool) -> bool {
        self.attr("class")
            .is_some_and(|v| class_list_contains(v, class, case_insensitive))
    }

    /// `a`/`area` with `href` (`:link`, `:any-link`).
    fn is_link(&self) -> bool {
        matches!(self.local_name(), "a" | "area") && self.attr("href").is_some()
    }

    fn state(&self) -> ElementState {
        ElementState::default()
    }

    /// A native CSSOM block can retain pending substitutions which its attribute
    /// serialization cannot represent. Hosts without CSSOM use the text below.
    fn inline_declarations(&self) -> Option<&[crate::Declaration]> {
        None
    }

    /// Text of the `style` attribute.
    fn style_attribute(&self) -> Option<&str> {
        self.attr("style")
    }

    // Shadow trees (CSS Scoping 1). Hosts without shadow DOM keep the defaults:
    // every element is in the document tree and the flat tree is the tree.

    /// The style scope of the tree the element is in: [`DOCUMENT_SCOPE`] for the
    /// document tree, else the scope the host gave the sheets of its shadow root.
    fn tree_scope(&self) -> u32 {
        DOCUMENT_SCOPE
    }

    /// For a shadow host, the style scope of its shadow root.
    fn shadow_scope(&self) -> Option<u32> {
        None
    }

    /// The shadow host, for an element whose parent is a shadow root. Selectors
    /// of the shadow tree see the host as that element's (featureless) parent.
    fn shadow_host(&self) -> Option<Self> {
        None
    }

    /// The slot the element is assigned to (`::slotted()`).
    fn assigned_slot(&self) -> Option<Self> {
        None
    }

    /// First child in the flat tree, which styling walks (inheritance follows it).
    fn style_first_child(&self) -> Option<Self> {
        self.first_child_element()
    }

    /// Next sibling in the flat tree.
    fn style_next_sibling(&self) -> Option<Self> {
        self.next_sibling_element()
    }

    /// Parent in the flat tree: the slot for slotted elements, the host for the
    /// top-level elements of a shadow tree.
    fn style_parent(&self) -> Option<Self> {
        self.parent_element()
    }
}

/// The [`Element::tree_scope`] of the document tree. User-agent and user rules
/// apply in every tree; author sheets apply to the tree of their scope.
pub const DOCUMENT_SCOPE: u32 = 0;

/// Whether the whitespace-separated `list` (a `class` attribute) contains `name`.
/// A byte scan that compares only tokens of `name`'s length: selector matching calls
/// this for every class selector tried, and most calls are misses.
pub fn class_list_contains(list: &str, name: &str, case_insensitive: bool) -> bool {
    let (list, name) = (list.as_bytes(), name.as_bytes());
    if name.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < list.len() {
        while i < list.len() && list[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < list.len() && !list[i].is_ascii_whitespace() {
            i += 1;
        }
        let token = &list[start..i];
        if token.len() == name.len()
            && (token == name || (case_insensitive && token.eq_ignore_ascii_case(name)))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::class_list_contains;

    #[test]
    fn class_lists_match_whole_tokens() {
        assert!(class_list_contains("a b c", "b", false));
        assert!(class_list_contains("btn", "btn", false));
        assert!(class_list_contains("\tbtn\n", "btn", false));
        assert!(!class_list_contains("btn-primary", "btn", false));
        assert!(!class_list_contains("xbtn btn-x", "btn", false));
        assert!(class_list_contains("xbtn btn", "btn", false));
        assert!(class_list_contains("aa aaa", "aaa", false));
        assert!(!class_list_contains("aaaa", "aaa", false));
        assert!(class_list_contains("ÉtÉ été", "été", false));
        assert!(!class_list_contains("a", "", false));
        assert!(class_list_contains("Foo bar", "foo", true));
        assert!(!class_list_contains("Foo bar", "foo", false));
    }
}
