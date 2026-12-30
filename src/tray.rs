//! The tray icon: the menu bar on macOS, the notification area on Windows.
//!
//! The window can close to the tray once registration succeeds.

#[cfg_attr(target_os = "linux", path = "tray/linux.rs")]
#[cfg_attr(not(target_os = "linux"), path = "tray/native.rs")]
mod system;

pub use system::attach;
