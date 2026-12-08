//! Aero's style system: CSS parsing, selector matching, the cascade, and
//! computed values. It is DOM-agnostic; hosts implement [`Element`].
//!
//! Supported subset (M2): see `docs/CSS_SUPPORT.md` at the repository root. Unsupported
//! properties, values and at-rules are dropped with a [`Diagnostic`].
pub mod cascade;
pub mod computed;
pub mod element;
pub mod grid;
pub mod properties;
pub mod selector;
pub mod stylesheet;
pub mod transform;
pub mod values;
pub mod variables;

pub use cascade::{
    CascadeLevel, PresentationalHints, Pseudos, Reuse, ReuseStyles, SheetFilter, StyleTree, Stylist,
};
pub use computed::{
    BOTTOM, ComputedBackgroundSize, ComputedFlexBasis, ComputedImage, ComputedLineHeight,
    ComputedShadow, ComputedStyle, ComputedVerticalAlign, LEFT, RIGHT, TOP, TextDecoration,
};
pub use element::{DOCUMENT_SCOPE, Element, ElementState};
pub use properties::*;
/// Fast non-cryptographic hash maps (as used by [`StyleTree`]) for engine-internal tables.
pub use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
pub use selector::PseudoElement;
pub use stylesheet::{
    Device, Diagnostic, Origin, Stylesheet, media_matches, parse_style_attribute,
    supports_condition, supports_declaration,
};
pub use values::{ComputedLengthPercentage, ComputedSize, IntrinsicSize, Rgba};

use std::sync::{Arc, OnceLock};

/// The HTML user-agent stylesheet source.
pub const UA_CSS: &str = include_str!("ua.css");

/// Extra user-agent rules for quirks-mode documents (HTML §15.3.6, quirks-mode sections).
pub const UA_QUIRKS_CSS: &str = "table { font-weight: initial; font-style: initial; font-size: initial; line-height: initial; white-space: initial; text-align: initial; }\n\
    form { margin-bottom: 1em; }\n\
    img[align=left i] { margin-right: 3px; }\n\
    img[align=right i] { margin-left: 3px; }\n";

/// The parsed quirks-mode additions to the user-agent stylesheet.
pub fn ua_quirks_stylesheet() -> Arc<Stylesheet> {
    static SHEET: OnceLock<Arc<Stylesheet>> = OnceLock::new();
    SHEET
        .get_or_init(|| Arc::new(Stylesheet::parse(UA_QUIRKS_CSS)))
        .clone()
}

/// The parsed user-agent stylesheet, shared by all stylists.
pub fn ua_stylesheet() -> Arc<Stylesheet> {
    static SHEET: OnceLock<Arc<Stylesheet>> = OnceLock::new();
    SHEET
        .get_or_init(|| Arc::new(Stylesheet::parse(UA_CSS)))
        .clone()
}

#[cfg(test)]
mod tests;
