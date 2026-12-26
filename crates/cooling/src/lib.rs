//! Pump and fan control: the NZXT Kraken 2023 and the NZXT RGB & Fan Controller over USB, the graphics card's
//! temperature, and the client and control loop of the helper that drives the motherboard's fan headers.

mod board;
mod clock;
mod conflicts;
mod curve;
mod device;
mod engine;
#[cfg(test)]
mod fakes;
mod fan_controller;
mod graphics;
mod helper_setup;
mod hid;
mod json;
mod kraken;
mod overlapped;
pub mod page;
mod pipe;
mod service;
mod settings;
mod xml;

pub use board::{BoardConfig, BoardController, BoardHardware, BoardHeader, BoardReading, BoardSample};
pub use clock::{Clock, SystemClock};
pub use conflicts::{ConflictKind, CoolingConflict, CoolingConflicts, WindowsConflicts};
pub use curve::{
    CASE_FANS_WHEN_CLOSED, CurvePoint, CurveRange, CurveSource, DutyFollower, FAN_MINIMUM, FULL, FanCurve, PUMP_MINIMUM, STALE_AFTER,
};
pub use fan_controller::FanKind;
pub use graphics::{GraphicsCardReading, GraphicsCardSensor, NvidiaSensor};
pub use helper_setup::{HelperSetup, WindowsHelperSetup};
pub use hid::{HidBus, HidChannel, HidDeviceInfo, WindowsHidBus};
pub use overlapped::Event;
pub use pipe::{BoardLink, BoardPipeClient, BoardPipeServer, HelperState, SERVICE_NAME, helper_installed};
pub use service::{
    BoardView, ControlState, CoolingParts, CoolingProblem, CoolingService, CoolingSnapshot, FanControllerReading, FanReading,
    KrakenReading, ProblemSeverity,
};
pub use settings::{CoolingPreset, CoolingSettings, CoolingTarget, preset_curve};
