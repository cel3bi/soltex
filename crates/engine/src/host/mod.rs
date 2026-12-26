//! The audio host: the five-channel mixer in a process of its own, and the app's side of it.

mod client;
mod controller;
mod identity;
mod mixer;
pub(crate) mod models;
mod pipe;
#[cfg(feature = "testing")]
mod pretend;
mod probe;
mod protocol;
mod server;
mod service;
mod store;
mod stream;
mod view;

pub use client::HostProgram;
pub use models::{
    AudioBus, AudioProfile, ChannelProfile, ChannelState, ChannelStatus, Endpoint, ForBus, HostSnapshot, MicrophoneTest, PathStatus,
    PerBus, QueueStatus, StreamMixProfile, StreamMixStatus, StreamSend, StreamSourceStatus,
};
#[cfg(feature = "testing")]
pub use pretend::PretendEngine;
pub use server::run_audio_host;
pub use service::{AudioService, Changed, Watch};
pub use store::{PROFILE_FILE, load_profile, save_profile};
pub use view::{AudioView, Badge, ChannelRow, Connection, DeviceChoice, MicrophoneStrip, Notice};
