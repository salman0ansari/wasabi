//! User settings, kept in `~/.config/wasabi/settings.toml`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::calls::voice::NoiseLevel;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Closing the window keeps wasabi running in the tray, connected and
    /// receiving messages. When false, closing the window quits.
    pub close_to_tray: bool,
    pub auto_update: bool,
    pub dark_mode: bool,
    pub theme_preset: Option<String>,
    /// Follow the desktop's light or dark choice instead of `dark_mode`.
    pub follow_system: bool,
    /// The doodles behind an open chat.
    pub wallpaper: bool,
    /// The colour behind an open chat.
    pub chat_colour: ChatColour,
    /// Ctrl+Enter sends and Enter starts a new line, instead of Enter sending.
    pub ctrl_enter_sends: bool,
    /// The size of message text.
    pub text_size: TextSize,
    pub clock_24h: bool,
    pub notifications: bool,
    pub notify_groups: bool,
    /// How much of a new message its notification shows.
    pub notification_preview: Preview,
    /// Whether a new message's notification asks the desktop for a sound.
    pub notification_sound: bool,
    /// A tick when a message sent from here goes out.
    pub sent_sound: bool,
    /// Say when someone reacts to one of our messages.
    pub notify_reactions: bool,
    /// Say when a contact posts a Status.
    pub notify_status: bool,
    /// Note in a chat that the contact's security code changed.
    pub security_notifications: bool,
    /// Maximum downloaded media kept per account. Zero disables caching.
    pub media_cache_mib: u32,
    /// Chats show photos in HD where there is an HD copy, instead of loading
    /// it when the photo is opened.
    pub hd_photos: bool,
    /// The note about headphones, on the first call, has been read.
    pub headphones_noted: bool,
    /// Echo is taken out of what the microphone hears in a call.
    pub clean_sound: bool,
    /// How much noise is. Without it, as much as `clean_sound` once meant for
    /// both.
    pub noise_suppression: Option<NoiseLevel>,
    /// Smaller rows, so that more of them fit.
    pub compact: bool,
    /// Things appear where they belong instead of moving there, even if the
    /// system doesn't ask for it.
    pub reduce_motion: bool,
    /// Build a GPU device for the window. Takes effect on the next launch.
    #[cfg(target_os = "linux")]
    pub hardware_acceleration: bool,
    /// Ease discrete mouse-wheel steps. Touchpads already supply smooth deltas.
    #[cfg(target_os = "linux")]
    pub smooth_scrolling: bool,
    /// Muted in a call unless Space is held.
    pub push_to_talk: bool,
    /// A call goes on in a small window above the others while wasabi's own
    /// isn't in use.
    pub float_calls: bool,
    /// The camera for video calls, by name; empty for whichever works.
    pub camera: String,
    /// Photos we send keep more detail.
    pub hd_uploads: bool,
    /// Download media as it comes on screen, without being asked.
    pub auto_photos: bool,
    pub auto_audio: bool,
    pub auto_videos: bool,
    pub auto_documents: bool,
    /// A typed smiley such as ":)" turns into its emoji.
    pub emoji_text: bool,
    /// Animated stickers move by themselves, not only under the pointer.
    pub animate_stickers: bool,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSize {
    Small,
    #[default]
    Normal,
    Large,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatColour {
    /// The theme's own.
    #[default]
    Default,
    Green,
    Teal,
    Blue,
    Violet,
    Rose,
    Amber,
    Grey,
}

impl ChatColour {
    pub const ALL: [ChatColour; 8] = [
        ChatColour::Default,
        ChatColour::Green,
        ChatColour::Teal,
        ChatColour::Blue,
        ChatColour::Violet,
        ChatColour::Rose,
        ChatColour::Amber,
        ChatColour::Grey,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ChatColour::Default => "Default",
            ChatColour::Green => "Green",
            ChatColour::Teal => "Teal",
            ChatColour::Blue => "Blue",
            ChatColour::Violet => "Violet",
            ChatColour::Rose => "Rose",
            ChatColour::Amber => "Amber",
            ChatColour::Grey => "Grey",
        }
    }

    /// The colour with this label, as a chat's own is kept.
    pub fn named(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.label() == label)
    }

    /// The colour in a light or dark theme; None for the theme's own.
    pub fn shade(self, dark: bool) -> Option<u32> {
        let (light, night) = match self {
            ChatColour::Default => return None,
            ChatColour::Green => (0xdcebd9, 0x15201a),
            ChatColour::Teal => (0xd3e9e6, 0x12201f),
            ChatColour::Blue => (0xd9e6f2, 0x141c26),
            ChatColour::Violet => (0xe5dff1, 0x1c1826),
            ChatColour::Rose => (0xf3dfe2, 0x24181b),
            ChatColour::Amber => (0xf5e7cb, 0x221c12),
            ChatColour::Grey => (0xe4e6e8, 0x1b1d1f),
        };
        Some(if dark { night } else { light })
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            close_to_tray: true,
            auto_update: false,
            dark_mode: false,
            theme_preset: None,
            follow_system: false,
            wallpaper: true,
            chat_colour: ChatColour::Default,
            ctrl_enter_sends: false,
            text_size: TextSize::Normal,
            clock_24h: false,
            notifications: true,
            notify_groups: true,
            notification_preview: Preview::Full,
            notification_sound: true,
            sent_sound: false,
            notify_reactions: false,
            notify_status: false,
            security_notifications: false,
            media_cache_mib: 256,
            hd_photos: false,
            headphones_noted: false,
            clean_sound: true,
            noise_suppression: None,
            compact: false,
            reduce_motion: false,
            #[cfg(target_os = "linux")]
            hardware_acceleration: false,
            #[cfg(target_os = "linux")]
            smooth_scrolling: false,
            push_to_talk: false,
            float_calls: true,
            camera: String::new(),
            hd_uploads: false,
            auto_photos: true,
            auto_audio: false,
            auto_videos: false,
            auto_documents: false,
            emoji_text: true,
            animate_stickers: true,
        }
    }
}

impl Settings {
    pub fn noise(&self) -> NoiseLevel {
        self.noise_suppression.unwrap_or(if self.clean_sound {
            NoiseLevel::Standard
        } else {
            NoiseLevel::Off
        })
    }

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

    #[cfg(target_os = "linux")]
    #[test]
    fn graphics_and_scrolling_preferences_survive_a_restart() {
        let mut settings: Settings = toml::from_str("dark_mode = true").unwrap();
        assert!(!settings.hardware_acceleration);
        assert!(!settings.smooth_scrolling);
        settings.hardware_acceleration = true;
        settings.smooth_scrolling = true;
        let saved = toml::to_string(&settings).unwrap();
        let restored: Settings = toml::from_str(&saved).unwrap();
        assert!(restored.hardware_acceleration && restored.smooth_scrolling && restored.dark_mode);
    }

    #[test]
    fn missing_keys_take_defaults() {
        let s: Settings = toml::from_str("").unwrap();
        assert!(s.close_to_tray);
        assert!(!s.auto_update);
        assert_eq!(s.media_cache_mib, 256);
        let s: Settings = toml::from_str("media_cache_mib = 0").unwrap();
        assert_eq!(s.media_cache_mib, 0);
        let s: Settings = toml::from_str("close_to_tray = false").unwrap();
        assert!(!s.close_to_tray);
        assert_eq!(s.notification_preview, Preview::Full);
        let s: Settings = toml::from_str("notification_preview = \"sender_only\"").unwrap();
        assert_eq!(s.notification_preview, Preview::SenderOnly);
        // A file from before these settings keeps how wasabi behaved.
        let s: Settings = toml::from_str("dark_mode = true").unwrap();
        assert!(s.wallpaper && s.notifications && s.notify_groups);
        assert!(!s.follow_system && !s.ctrl_enter_sends && !s.clock_24h);
        assert_eq!(s.text_size, TextSize::Normal);
        assert_eq!(s.chat_colour, ChatColour::Default);
        assert!(!s.headphones_noted && s.clean_sound && !s.push_to_talk && s.float_calls);
        assert!(!s.compact && !s.reduce_motion);
        assert_eq!(s.noise(), NoiseLevel::Standard);
        // One who turned off the switch for both keeps both off.
        let off: Settings = toml::from_str("clean_sound = false").unwrap();
        assert_eq!(off.noise(), NoiseLevel::Off);
        let high: Settings = toml::from_str("noise_suppression = \"high\"").unwrap();
        assert_eq!(high.noise(), NoiseLevel::High);
        assert!(s.camera.is_empty());
        assert!(s.notification_sound);
        assert!(!s.sent_sound && !s.notify_reactions && !s.notify_status);
        assert!(!s.security_notifications);
        assert!(!s.hd_photos && !s.hd_uploads);
        assert!(s.auto_photos && !s.auto_audio && !s.auto_videos && !s.auto_documents);
        assert!(s.emoji_text && s.animate_stickers);
    }
}
