//! Soltex design system: one set of colours, fonts, icons and controls for every page.

pub mod fonts;
pub mod icon;
pub mod theme;
mod controls;
mod layout;

pub use controls::*;
pub use layout::*;
pub use theme::{Accent, Look, Mode, Palette, apply};
