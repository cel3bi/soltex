//! Small Windows helpers shared by every Soltex crate.

pub mod dpapi;
pub mod files;
pub mod paths;
pub mod registry;
pub mod text;

pub use text::{from_wide, wide};
