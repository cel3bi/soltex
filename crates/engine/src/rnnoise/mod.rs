//! RNNoise 0.2: a recurrent network that keeps speech and removes everything else, 480 samples at 48 kHz at a time.
//!
//! The algorithm and the trained model are by Jean-Marc Valin and contributors under the BSD licence in
//! `assets/rnnoise/COPYING`. `tools/rnnoise_model.py` packs the model from the release archive into the embedded file.

mod denoise;
mod fft;
mod kernels;
mod model;
mod pitch;
#[cfg(test)]
mod reference;
#[cfg(test)]
pub(crate) use reference::signals as reference_signals;

pub use denoise::Denoiser;
pub use kernels::Kernel;

/// Samples per frame, at 48 kHz.
pub const FRAME: usize = 480;
/// Frames of delay between input and output: the network looks one frame ahead and the window overlaps by one.
pub const DELAY: usize = 960;
/// Sample scale the network was trained on: 16-bit values.
pub const SCALE: f32 = 32768.0;
