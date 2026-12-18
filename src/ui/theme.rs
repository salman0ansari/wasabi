//! Colours. Dark by default; `~/.config/wasabi/theme.toml` changes any of
//! them, and edits to it show at once:
//!
//! ```toml
//! accent = "#e0a458"
//! bubble_out = "#3a2c1a"
//! ```

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;

macro_rules! palette {
    ($($(#[$doc:meta])* $name:ident = $value:expr,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct Palette {
            $($(#[$doc])* pub $name: u32,)*
        }

        pub const DARK: Palette = Palette { $($name: $value,)* };

        $(
            $(#[$doc])*
            pub fn $name() -> u32 {
                CURRENT.with(|c| c.get().$name)
            }
        )*

        /// Set one colour by its name in the file. False if there's none.
        fn set(palette: &mut Palette, key: &str, value: u32) -> bool {
            match key {
                $(stringify!($name) => palette.$name = value,)*
                _ => return false,
            }
            true
        }
    };
}

palette! {
    bg = 0x0e1013,
    panel = 0x14171c,
    raised = 0x1b1f26,
    selected = 0x222832,
    border = 0x262b35,
    text = 0xe7e9ee,
    muted = 0x8b91a1,
    accent = 0x9bd35a,
    bubble_out = 0x24361f,
    bubble_in = 0x1d2129,
    warn = 0xe3b341,
    danger = 0xe5534b,
    link = 0x58a6ff,
    /// Read ticks: a distinct colour, so read and delivered never look alike.
    read = 0x5cb8f0,
}

thread_local! {
    // The UI runs on one thread; colours are read there only.
    static CURRENT: Cell<Palette> = const { Cell::new(DARK) };
}

/// The colours in use.
pub fn current() -> Palette {
    CURRENT.with(Cell::get)
}

/// The theme file's palette, or the dark one without a file.
pub fn load() -> Palette {
    match std::fs::read_to_string(path()) {
        Ok(text) => {
            let (palette, problems) = parse(&text);
            for problem in problems {
                log::warn!("theme: {problem}");
            }
            palette
        }
        Err(_) => DARK,
    }
}

/// When the theme file last changed, if there is one.
pub fn stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(path()).and_then(|m| m.modified()).ok()
}

/// Use these colours from now on.
pub fn apply(palette: Palette) {
    CURRENT.with(|c| c.set(palette));
}

pub fn path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("wasabi")
        .join("theme.toml")
}

/// The palette a theme file describes: the dark one with the file's
/// colours laid over it. Problems are returned to be reported; the rest
/// of the file still applies.
pub fn parse(text: &str) -> (Palette, Vec<String>) {
    let mut palette = DARK;
    let mut problems = Vec::new();
    match toml::from_str::<BTreeMap<String, String>>(text) {
        Ok(colours) => {
            for (key, value) in colours {
                match hex(&value) {
                    Some(value) if set(&mut palette, &key, value) => {}
                    Some(_) => problems.push(format!("unknown colour \"{key}\"")),
                    None => problems.push(format!("\"{key}\": \"{value}\" is not #rrggbb")),
                }
            }
        }
        Err(e) => problems.push(format!("unreadable: {e}")),
    }
    (palette, problems)
}

/// "#rrggbb" (the "#" optional) as a number.
fn hex(value: &str) -> Option<u32> {
    let digits = value.trim().trim_start_matches('#');
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(digits, 16).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_theme_changes_only_what_it_names() {
        let (palette, problems) = parse(
            r##"
            accent = "#e0a458"
            bubble_out = "3a2c1a"
            glow = "#ffffff"
            text = "white"
            "##,
        );
        assert_eq!(palette.accent, 0xe0a458);
        assert_eq!(palette.bubble_out, 0x3a2c1a);
        assert_eq!(palette.text, DARK.text);
        assert_eq!(palette.bg, DARK.bg);
        assert_eq!(problems.len(), 2);
    }

    #[test]
    fn a_broken_theme_keeps_the_dark_colours() {
        let (palette, problems) = parse("accent = ");
        assert_eq!(palette, DARK);
        assert_eq!(problems.len(), 1);
    }
}
