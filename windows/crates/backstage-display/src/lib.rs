//! Backstage's indirect display device and daemon lease ownership.

#[cfg(any(windows, test))]
mod frames;
mod leases;
mod protocol;
#[cfg(any(windows, test))]
mod request;

#[cfg(windows)]
mod device;
#[cfg(windows)]
mod journal;
#[cfg(windows)]
pub mod topology;

#[cfg(windows)]
pub use frames::FrameDiagnostics;
pub use leases::Session;
#[cfg(windows)]
pub use leases::{Diagnostics, DisplayLeases, SlotDiagnostic};
pub use protocol::{DisplayMode, DriverState, DriverVersion, MAX_SLOTS, SlotState};

#[cfg(all(windows, feature = "e1-linger-trace"))]
pub use request::E1LingerTrace;

#[cfg(windows)]
pub use device::{DevicePin, DriverDevice, DriverIdentity, adapter_instance};
