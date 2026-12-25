//! The tray icon: the menu bar on macOS, the notification area on Windows.
//!
//! [`start`] says whether closing the window can leave wasabi running, and
//! [`attach`] adds what the tray needs to the app.

#[cfg_attr(target_os = "linux", path = "tray/linux.rs")]
#[cfg_attr(not(target_os = "linux"), path = "tray/native.rs")]
mod system;

pub use system::{attach, start};
