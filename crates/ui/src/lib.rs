//! Soltex design system: one set of colours, fonts, icons and controls for every page.

mod controls;
mod curve;
pub mod fonts;
pub mod icon;
mod layout;
pub mod theme;

pub use controls::*;
pub use curve::*;
pub use layout::*;
pub use theme::{Accent, Look, Mode, Palette, apply};
