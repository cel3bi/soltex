//! Taskbar looks, states and details.
//!
//! [`TaskbarService`] keeps Explorer's taskbar showing what [`TaskbarSettings`] ask for, through a helper DLL inside
//! Explorer (the `soltex-taskbar-helper` crate). [`catalog`] has the words and choices of the Taskbar page.

pub mod auto_hide;
pub mod catalog;
mod events;
pub mod helper;
mod model;
pub mod probe;
mod scroll;
mod service;
pub mod states;

pub use model::{TaskbarLookKind, TaskbarSettings, TaskbarState, TaskbarStateLook, TaskbarStates};
pub use scroll::VolumeCallback;
pub use service::{TaskbarService, TaskbarStatus};
