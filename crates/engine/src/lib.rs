//! Sound processing and the audio host.

mod devices;
pub mod dsp;
pub mod eq;
mod error;
mod event;
mod graph;
pub mod host;
mod json;
mod mailbox;
pub mod microphone;
mod neural;
mod resample;
pub mod rnnoise;
pub mod settings;
#[cfg(test)]
mod testing;
mod wasapi;

pub use error::{Error, ErrorKind, Result};
