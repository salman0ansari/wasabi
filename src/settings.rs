//! User settings, kept in `~/.config/wasabi/settings.toml`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Closing the window keeps wasabi running in the tray, connected and
    /// receiving messages. When false, closing the window quits.
    pub close_to_tray: bool,
    pub dark_mode: bool,
    /// How much of a new message its notification shows.
    pub notification_preview: Preview,
    /// Maximum downloaded media kept per account. Zero disables caching.
    pub media_cache_mib: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preview {
    /// Chat, sender and text.
    #[default]
    Full,
    /// Chat name only.
    SenderOnly,
    /// Just "New message".
    Hidden,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            close_to_tray: true,
            dark_mode: false,
            notification_preview: Preview::Full,
            media_cache_mib: 256,
        }
    }
}

impl Settings {
    fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("wasabi")
            .join("settings.toml")
    }

    /// Load the settings, falling back to the defaults if the file is
    /// missing or can't be read.
    pub fn load() -> Settings {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                log::warn!("ignoring unreadable settings file: {e}");
                Settings::default()
            }),
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self)?;
        // Write then rename, so a crash never leaves a half-written file.
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path).context("save settings")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_keys_take_defaults() {
        let s: Settings = toml::from_str("").unwrap();
        assert!(s.close_to_tray);
        assert_eq!(s.media_cache_mib, 256);
        let s: Settings = toml::from_str("media_cache_mib = 0").unwrap();
        assert_eq!(s.media_cache_mib, 0);
        let s: Settings = toml::from_str("close_to_tray = false").unwrap();
        assert!(!s.close_to_tray);
        assert_eq!(s.notification_preview, Preview::Full);
        let s: Settings = toml::from_str("notification_preview = \"sender_only\"").unwrap();
        assert_eq!(s.notification_preview, Preview::SenderOnly);
    }
}
