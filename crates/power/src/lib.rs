//! Tells the daemon when the PC starts, sleeps, wakes, shuts down or restarts.
//!
//! This crate has no C dependencies, so every platform's code can be checked
//! from any machine with `cargo check -p tvlink-power --target …`.

use std::time::Duration;

/// What the operating system is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    Start,
    Sleep,
    Wake,
    Shutdown,
    Restart,
    DisplayOff,
    DisplayOn,
    /// Someone started using the PC from another device, by streaming or remote desktop.
    RemoteStart,
    RemoteEnd,
}

/// Called for each event. For `Sleep`, `Shutdown` and `Restart` the OS is held up
/// until it returns, and it must do so within the given time.
pub trait Handler: Fn(PowerEvent, Duration) + Send + Sync + 'static {}
impl<T: Fn(PowerEvent, Duration) + Send + Sync + 'static> Handler for T {}

#[cfg(windows)]
mod remote;
#[cfg(windows)]
pub mod windows;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::watch;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::watch;
