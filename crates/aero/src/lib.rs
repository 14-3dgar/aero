//! Aero's web engine. Platform UI dependencies stay outside the core modules.
pub mod client;
pub mod dom;
#[cfg(feature = "script")]
pub mod live;
pub mod navigation;
pub mod net;
pub mod page;
pub mod parser;
pub mod profile;
pub mod protocol;
pub mod render;
pub mod render_resources;
pub mod resources;
#[cfg(feature = "script")]
pub mod script;
pub mod style;
pub mod subresource;
