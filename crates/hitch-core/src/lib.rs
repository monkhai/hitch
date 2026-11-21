//! Hitch's core: everything that isn't drawing. Pure logic lives here so it can be tested,
//! property-checked and model-checked without a window.

pub mod curl;
pub mod fuzzy;
pub mod headers;
pub mod jsobj;
pub mod keymap;
pub mod model;
pub mod net;
pub mod pairs;
pub mod pane;
pub mod sse;
pub mod store;
pub mod vim;
pub mod workspace;
