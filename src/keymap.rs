//! App shortcuts. WhatsApp Desktop's by default, with Cmd for Ctrl on macOS;
//! `keymap.toml` in the config folder changes any of them, one action per line:
//!
//! ```toml
//! palette = "ctrl-p"
//! next_chat = ["ctrl-tab", "alt-down"]
//! archive_chat = []   # no shortcut
//! ```
//!
//! Keys are written with modifiers joined by "-", such as "ctrl-shift-m".
//! Text editing keys inside fields can't be changed.
//!
//! Plugin commands are named `plugin.<plugin id>.<command id>`:
//!
//! ```toml
//! "plugin.echo.hello" = "ctrl-alt-h"
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;

/// `k` with the main shortcut key.
#[cfg(target_os = "macos")]
macro_rules! primary {
    ($k:literal) => {
        concat!("cmd-", $k)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! primary {
    ($k:literal) => {
        concat!("ctrl-", $k)
    };
}

/// Every action that can have a shortcut, with its default keys.
pub const DEFAULTS: &[(&str, &[&str])] = &[
    ("palette", &[primary!("k")]),
    ("cancel", &["escape"]),
    ("search", &[primary!("f")]),
    ("next_chat", &["ctrl-tab", primary!("shift-]")]),
    ("previous_chat", &["ctrl-shift-tab", primary!("shift-[")]),
    ("archive_chat", &[primary!("e")]),
    ("mute_chat", &[primary!("shift-m")]),
    ("mark_unread", &[primary!("shift-u")]),
    ("pin_chat", &[primary!("shift-p")]),
];

const PLUGIN: &str = "plugin.";

/// The keys the file gives plugin commands, by `plugin.<id>.<command>`.
pub fn plugin_keys(file: Option<&str>) -> BTreeMap<String, Vec<String>> {
    let Some(Ok(all)) = file.map(toml::from_str::<BTreeMap<String, Keys>>) else {
        return BTreeMap::new();
    };
    all.into_iter()
        .filter(|(action, _)| action.starts_with(PLUGIN))
        .map(|(action, keys)| {
            let keys = match keys {
                Keys::One(key) => vec![key],
                Keys::Many(keys) => keys,
            };
            (action, keys)
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Keys {
    One(String),
    Many(Vec<String>),
}

pub fn path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("wasabi")
        .join("keymap.toml")
}

/// The file's contents, if there is one.
pub fn read() -> Option<String> {
    std::fs::read_to_string(path()).ok()
}

/// Each (action, key) to bind: the defaults, with the file's changes laid
/// over them. Problems with the file are returned to be reported; the
/// rest of it still applies.
pub fn resolve(file: Option<&str>) -> (Vec<(&'static str, String)>, Vec<String>) {
    let mut problems = Vec::new();
    let mut chosen: BTreeMap<&'static str, Vec<String>> = DEFAULTS
        .iter()
        .map(|(action, keys)| (*action, keys.iter().map(|k| k.to_string()).collect()))
        .collect();
    if let Some(text) = file {
        match toml::from_str::<BTreeMap<String, Keys>>(text) {
            Ok(changes) => {
                for (action, keys) in changes {
                    if action.starts_with(PLUGIN) {
                        continue;
                    }
                    match DEFAULTS.iter().find(|(name, _)| *name == action) {
                        Some((name, _)) => {
                            let keys = match keys {
                                Keys::One(key) => vec![key],
                                Keys::Many(keys) => keys,
                            };
                            chosen.insert(name, keys);
                        }
                        None => problems.push(format!("unknown action \"{action}\"")),
                    }
                }
            }
            Err(e) => problems.push(format!("unreadable: {e}")),
        }
    }
    // Keep the order of DEFAULTS, for a stable result.
    let bindings = DEFAULTS
        .iter()
        .flat_map(|(action, _)| {
            chosen[action]
                .iter()
                .map(move |key| (*action, key.trim().to_owned()))
        })
        .filter(|(_, key)| !key.is_empty())
        .collect();
    (bindings, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys_of<'a>(bindings: &'a [(&str, String)], action: &str) -> Vec<&'a str> {
        bindings
            .iter()
            .filter(|(a, _)| *a == action)
            .map(|(_, k)| k.as_str())
            .collect()
    }

    #[test]
    fn defaults_apply_without_a_file() {
        let (bindings, problems) = resolve(None);
        assert!(problems.is_empty());
        assert_eq!(keys_of(&bindings, "palette"), [primary!("k")]);
        assert_eq!(keys_of(&bindings, "next_chat").len(), 2);
    }

    #[test]
    fn the_file_changes_and_removes_shortcuts() {
        let file = r#"
            palette = "ctrl-p"
            next_chat = ["alt-down"]
            archive_chat = []
            fly = "ctrl-q"
        "#;
        let (bindings, problems) = resolve(Some(file));
        assert_eq!(keys_of(&bindings, "palette"), ["ctrl-p"]);
        assert_eq!(keys_of(&bindings, "next_chat"), ["alt-down"]);
        assert!(keys_of(&bindings, "archive_chat").is_empty());
        // Untouched actions keep their defaults.
        assert_eq!(keys_of(&bindings, "search"), [primary!("f")]);
        assert_eq!(problems, ["unknown action \"fly\""]);
    }

    #[test]
    fn plugin_commands_get_their_own_keys() {
        let file = r#"
            palette = "ctrl-p"
            "plugin.echo.hello" = "ctrl-alt-h"
            "plugin.echo.count" = []
        "#;
        let (_, problems) = resolve(Some(file));
        assert!(problems.is_empty());
        let keys = plugin_keys(Some(file));
        assert_eq!(keys["plugin.echo.hello"], ["ctrl-alt-h"]);
        assert!(keys["plugin.echo.count"].is_empty());
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn a_broken_file_keeps_the_defaults() {
        let (bindings, problems) = resolve(Some("palette = "));
        assert_eq!(keys_of(&bindings, "palette"), [primary!("k")]);
        assert_eq!(problems.len(), 1);
    }
}
