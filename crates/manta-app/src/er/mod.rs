//! Entity-Relationship (ER) Diagram model, layout, geometry, and export.

pub mod export;
pub mod layout;
pub mod model;
pub mod routing;
pub mod store;

/// Header height of a table card in logical pixels.
pub const HEADER_H: f32 = 30.0;
/// Row height of each column entry in a table card in logical pixels.
pub const ROW_H: f32 = 22.0;
/// Footer height of a table card (when truncated / summary shown) in logical pixels.
pub const FOOTER_H: f32 = 20.0;
/// Bottom padding inside a table card in logical pixels.
pub const CARD_PAD_B: f32 = 6.0;
/// Minimum table card width in logical pixels.
pub const MIN_CARD_W: f32 = 200.0;
/// Maximum table card width in logical pixels.
pub const MAX_CARD_W: f32 = 320.0;
