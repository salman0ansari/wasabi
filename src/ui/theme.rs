//! Colours. Light by default; `~/.config/wasabi/theme.toml` changes any of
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
    bg = 0x101517,
    panel = 0x191f22,
    raised = 0x252d30,
    selected = 0x183e33,
    border = 0x2d3639,
    text = 0xeff5f3,
    muted = 0xa2adaa,
    accent = 0x39d891,
    bubble_out = 0x104c38,
    bubble_in = 0x242d31,
    warn = 0xf3bb58,
    danger = 0xfa776b,
    link = 0x6abafe,
    read = 0x66dac5,
}

pub const LIGHT: Palette = Palette {
    bg: 0xf9f4ef,
    panel: 0xffffff,
    raised: 0xf4f4f4,
    selected: 0xedfaf1,
    border: 0xe9eaea,
    text: 0x101113,
    muted: 0x64686d,
    accent: 0x008944,
    bubble_out: 0xddfad5,
    bubble_in: 0xffffff,
    warn: 0xad6200,
    danger: 0xc83732,
    link: 0x0967af,
    read: 0x007469,
};

thread_local! {
    // The UI runs on one thread; colours are read there only.
    static CURRENT: Cell<Palette> = const { Cell::new(LIGHT) };
}

/// The colours in use.
pub fn current() -> Palette {
    CURRENT.with(Cell::get)
}

/// The theme file's palette, overrides on top of the selected base.
pub fn load(dark: bool) -> Palette {
    let base = if dark { DARK } else { LIGHT };
    match std::fs::read_to_string(path()) {
        Ok(text) => {
            let (palette, problems) = parse(&text, base);
            for problem in problems {
                log::warn!("theme: {problem}");
            }
            palette
        }
        Err(_) => base,
    }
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

/// The palette a theme file describes: the selected palette with the file's
/// colours laid over it. Problems are returned to be reported; the rest
/// of the file still applies.
pub fn parse(text: &str, base: Palette) -> (Palette, Vec<String>) {
    let mut palette = base;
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
            DARK,
        );
        assert_eq!(palette.accent, 0xe0a458);
        assert_eq!(palette.bubble_out, 0x3a2c1a);
        assert_eq!(palette.text, DARK.text);
        assert_eq!(palette.bg, DARK.bg);
        assert_eq!(problems.len(), 2);
    }

    #[test]
    fn a_broken_theme_keeps_the_dark_colours() {
        let (palette, problems) = parse("accent = ", DARK);
        assert_eq!(palette, DARK);
        assert_eq!(problems.len(), 1);
    }
}
