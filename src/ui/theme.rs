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
    /// Behind the messages.
    bg = 0x161717,
    /// The chat list, headers and menus.
    panel = 0x161717,
    /// The icon bar, date labels and the page with no chat open.
    chrome = 0x1d1f1f,
    /// The message box, and whatever the pointer is over.
    raised = 0x242626,
    selected = 0x2d2e2e,
    border = 0x2d2e2e,
    text = 0xfafafa,
    muted = 0xa2a2a2,
    accent = 0x21c063,
    /// A chosen filter, and the text on it.
    chosen = 0x103529,
    on_chosen = 0xd9fdd3,
    bubble_out = 0x144d37,
    bubble_in = 0x242626,
    warn = 0xf3bb58,
    danger = 0xfa776b,
    link = 0x53bdeb,
    read = 0x53bdeb,
}

pub const LIGHT: Palette = Palette {
    bg: 0xf5f1eb,
    panel: 0xffffff,
    chrome: 0xf7f5f3,
    raised: 0xf6f5f4,
    selected: 0xf0eeec,
    border: 0xe5e4e2,
    text: 0x0a0a0a,
    muted: 0x636261,
    accent: 0x187a4c,
    chosen: 0xd9fdd3,
    on_chosen: 0x15603e,
    bubble_out: 0xd9fdd3,
    bubble_in: 0xffffff,
    warn: 0xad6200,
    danger: 0xc83732,
    link: 0x0967af,
    read: 0x007bfc,
};

thread_local! {
    // The UI runs on one thread; colours are read there only.
    static CURRENT: Cell<Palette> = const { Cell::new(LIGHT) };
}

/// The colours in use.
pub fn current() -> Palette {
    CURRENT.with(Cell::get)
}

/// Whether the panels are dark, whatever a theme file made of them.
pub fn is_dark() -> bool {
    let panel = panel();
    let part = |shift: u32| (panel >> shift) & 0xff;
    part(16) * 3 + part(8) * 6 + part(0) < 1280
}

/// Named dark bases. theme.toml overrides individual colours on any base.
pub const PRESETS: &[(&str, Palette)] = &[
    (
        "Catppuccin",
        Palette {
            bg: 0x181825,
            panel: 0x1e1e2e,
            chrome: 0x11111b,
            raised: 0x313244,
            selected: 0x45475a,
            border: 0x585b70,
            text: 0xcdd6f4,
            muted: 0xbac2de,
            accent: 0xcba6f7,
            chosen: 0x473659,
            bubble_out: 0x493764,
            link: 0x89dceb,
            bubble_in: 0x313244,
            on_chosen: 0xcdd6f4,
            read: 0x89dceb,
            ..DARK
        },
    ),
    (
        "Tokyo Night",
        Palette {
            bg: 0x16161e,
            panel: 0x1a1b26,
            chrome: 0x15161e,
            raised: 0x24283b,
            selected: 0x343b58,
            border: 0x414868,
            text: 0xc0caf5,
            muted: 0xa9b1d6,
            accent: 0x7aa2f7,
            chosen: 0x24385e,
            bubble_out: 0x283e65,
            link: 0x7dcfff,
            bubble_in: 0x24283b,
            on_chosen: 0xc0caf5,
            read: 0x7dcfff,
            ..DARK
        },
    ),
    (
        "Nord",
        Palette {
            bg: 0x272e39,
            panel: 0x2e3440,
            chrome: 0x242933,
            raised: 0x3b4252,
            selected: 0x434c5e,
            border: 0x4c566a,
            text: 0xeceff4,
            muted: 0xd8dee9,
            accent: 0x88c0d0,
            chosen: 0x334e59,
            bubble_out: 0x375361,
            link: 0x8fbcbb,
            bubble_in: 0x3b4252,
            on_chosen: 0xeceff4,
            read: 0x8fbcbb,
            ..DARK
        },
    ),
    (
        "Gruvbox",
        Palette {
            bg: 0x1d2021,
            panel: 0x282828,
            chrome: 0x1d2021,
            raised: 0x3c3836,
            selected: 0x504945,
            border: 0x665c54,
            text: 0xfbf1c7,
            muted: 0xd5c4a1,
            accent: 0xfabd2f,
            chosen: 0x514328,
            bubble_out: 0x50442e,
            link: 0x8ec07c,
            bubble_in: 0x3c3836,
            on_chosen: 0xfbf1c7,
            read: 0x8ec07c,
            ..DARK
        },
    ),
    (
        "Dracula",
        Palette {
            bg: 0x21222c,
            panel: 0x282a36,
            chrome: 0x1e1f29,
            raised: 0x343746,
            selected: 0x44475a,
            border: 0x6272a4,
            text: 0xf8f8f2,
            muted: 0xbfbfd9,
            accent: 0xff79c6,
            chosen: 0x563753,
            bubble_out: 0x533851,
            link: 0x8be9fd,
            bubble_in: 0x343746,
            on_chosen: 0xf8f8f2,
            read: 0x8be9fd,
            ..DARK
        },
    ),
    (
        "AMOLED black",
        Palette {
            bg: 0x000000,
            panel: 0x000000,
            chrome: 0x000000,
            raised: 0x151515,
            selected: 0x242424,
            border: 0x383838,
            text: 0xffffff,
            muted: 0xbbbbbb,
            accent: 0x36db81,
            chosen: 0x073523,
            bubble_out: 0x09452a,
            link: 0x6adfff,
            bubble_in: 0x151515,
            on_chosen: 0xffffff,
            read: 0x6adfff,
            ..DARK
        },
    ),
    (
        "High contrast",
        Palette {
            bg: 0x000000,
            panel: 0x000000,
            chrome: 0x000000,
            raised: 0x121212,
            selected: 0x353535,
            border: 0xffffff,
            text: 0xffffff,
            muted: 0xeeeeee,
            accent: 0xffff00,
            chosen: 0x003878,
            bubble_out: 0x003878,
            link: 0x00ffff,
            bubble_in: 0x121212,
            on_chosen: 0xffffff,
            read: 0x00ffff,
            ..DARK
        },
    ),
];

fn base(dark: bool, preset: Option<&str>) -> Palette {
    PRESETS
        .iter()
        .find(|(name, _)| Some(*name) == preset)
        .map_or(if dark { DARK } else { LIGHT }, |(_, palette)| *palette)
}

/// The theme file's palette, overrides on top of the selected base.
pub fn load(dark: bool, preset: Option<&str>) -> Palette {
    let base = base(dark, preset);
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
    fn presets_are_distinct_and_keep_file_overrides() {
        for &(name, palette) in PRESETS {
            assert_eq!(base(false, Some(name)), palette);
            assert_ne!(palette.text, palette.panel);
            let (custom, problems) = parse("accent = '123456'", palette);
            assert!(problems.is_empty());
            assert_eq!(
                custom,
                Palette {
                    accent: 0x123456,
                    ..palette
                }
            );
        }
        assert_eq!(base(true, Some("unknown")), DARK);
    }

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
