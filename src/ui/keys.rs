//! App-wide shortcuts, from the keymap file over the defaults, and the
//! running plugins' commands.
use super::*;

/// What a shortcut does.
#[derive(Clone, Debug)]
pub(super) enum Shortcut {
    /// One of the names in `keymap::DEFAULTS`.
    App(&'static str),
    Plugin {
        plugin: String,
        id: String,
    },
}

pub(super) struct Keys(Vec<(rune::Chord, Shortcut)>);

/// "ctrl-shift-]" as Rune writes it, "ctrl+shift+]".
fn chord(key: &str) -> Result<rune::Chord, String> {
    let mut rest = key.trim();
    let mut out = String::new();
    while let Some((modifier, after)) = rest.split_once('-')
        && !modifier.is_empty()
        && !after.is_empty()
    {
        out.push_str(modifier);
        out.push('+');
        rest = after;
    }
    out.push_str(rest);
    rune::Chord::parse(&out).map_err(|e| format!("{e:?}"))
}

impl Keys {
    /// Read every shortcut again. A plugin's suggested key never takes one
    /// already in use; keymap.toml can give any command a key.
    pub fn load(commands: &[crate::plugins::PluginCommand]) -> Self {
        let file = crate::keymap::read();
        let (bindings, problems) = crate::keymap::resolve(file.as_deref());
        for problem in problems {
            log::warn!("keymap: {problem}");
        }
        let mut taken = std::collections::HashSet::new();
        let mut keys = Vec::new();
        for (action, key) in bindings {
            match chord(&key) {
                Ok(chord) => {
                    keys.push((chord, Shortcut::App(action)));
                    taken.insert(key);
                }
                Err(e) => log::warn!("keymap: bad key \"{key}\": {e}"),
            }
        }
        let chosen = crate::keymap::plugin_keys(file.as_deref());
        for c in commands {
            let name = format!("plugin.{}.{}", c.plugin, c.id);
            let wanted: Vec<String> = match chosen.get(&name) {
                Some(keys) => keys.clone(),
                None => c
                    .shortcut
                    .iter()
                    .filter(|k| !taken.contains(k.trim()))
                    .cloned()
                    .collect(),
            };
            for key in wanted {
                let key = key.trim().to_owned();
                let action = Shortcut::Plugin {
                    plugin: c.plugin.clone(),
                    id: c.id.clone(),
                };
                match chord(&key) {
                    Ok(chord) => {
                        // A key chosen in the file wins over the default.
                        keys.insert(0, (chord, action));
                        taken.insert(key);
                    }
                    Err(e) => log::warn!("keymap: bad key \"{key}\" for {name}: {e}"),
                }
            }
        }
        Keys(keys)
    }

    /// Every shortcut in use, with its keys as Rune writes them.
    pub(super) fn list(&self) -> impl Iterator<Item = (String, &Shortcut)> {
        self.0
            .iter()
            .map(|(chord, shortcut)| (chord.to_string(), shortcut))
    }

    fn find(&self, event: &KeyEvent, tx: &Tx) -> Option<Shortcut> {
        self.0
            .iter()
            .find(|(chord, _)| chord.matches_tx(event, tx))
            .map(|(_, shortcut)| shortcut.clone())
    }
}

fn is_space(event: &KeyEvent) -> bool {
    matches!(&event.key, rune::Key::Text(t) if &**t == " ")
}

impl Wasabi {
    /// Sees every key before the focused element. Returns whether it was used.
    pub fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        // Over a call only Close works: the rest would act on what's hidden.
        if self.call_screen_open() {
            let shortcut = self.keys.find(event, tx);
            let close = matches!(shortcut, Some(Shortcut::App("cancel")));
            // Someone to add is being picked: the letters are for its search.
            if self.picker.mode.is_some() {
                if close {
                    self.cancel(tx);
                }
                return shortcut.is_some();
            }
            if is_space(event) && self.talk(true) {
                return true;
            }
            return close && self.minimize_call(tx);
        }
        if self.popup.as_ref().is_some_and(popup::Popup::active) {
            if self.popup_key(event, tx) {
                return true;
            }
        } else if self.picker.mode.is_none() {
            if is_space(event)
                && let Some(video) = self.viewed_video()
            {
                video.toggle();
                return true;
            }
            let forward = match event.key {
                rune::Key::Left => Some(false),
                rune::Key::Right => Some(true),
                _ => None,
            };
            if let Some(forward) = forward {
                if self.status.is_some() {
                    self.step_status(forward, tx);
                    return true;
                }
                if self.viewer.is_some() {
                    self.step_photo(forward, tx);
                    return true;
                }
            }
        }
        if self.enter_picks_mention(event, tx) || self.smiley_key(event, tx) {
            return true;
        }
        match self.keys.find(event, tx) {
            Some(shortcut) => {
                self.shortcut(shortcut, tx);
                true
            }
            None => false,
        }
    }

    /// Sees every key that is let go.
    pub fn key_up(&mut self, event: &KeyEvent, _tx: &mut Tx) -> bool {
        is_space(event) && self.talk(false)
    }

    fn shortcut(&mut self, shortcut: Shortcut, tx: &mut Tx) {
        let action = match shortcut {
            Shortcut::App(action) => action,
            Shortcut::Plugin { plugin, id } => {
                crate::plugins::request(crate::plugins::Request::Run {
                    plugin,
                    id,
                    chat: self.selected.clone(),
                });
                return;
            }
        };
        match action {
            "palette" => self.open_picker(PickerMode::Palette, tx),
            "cancel" => self.cancel(tx),
            "search" => {
                self.popup = None;
                self.plugins.open = false;
                self.page = nav::Page::Chats;
                self.rebuild_inbox();
                tx.focus_when_shown(self.search.input.key, false);
            }
            "next_chat" => self.step_chat(1, tx),
            "previous_chat" => self.step_chat(-1, tx),
            "archive_chat" => self.act_on_open_chat(|c| ChatAction::Archive(!c.archived)),
            "mute_chat" => {
                self.act_on_open_chat(|c| ChatAction::Mute(if c.muted { 0 } else { -1 }))
            }
            "mark_unread" => self.act_on_open_chat(|_| ChatAction::MarkUnread),
            "pin_chat" => self.act_on_open_chat(|c| ChatAction::Pin(!c.pinned)),
            other => log::warn!("keymap: no action \"{other}\""),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_shortcut_is_a_key_rune_knows() {
        for (action, keys) in crate::keymap::DEFAULTS {
            for key in *keys {
                assert!(
                    chord(key).is_ok(),
                    "{action}: {key}: {:?}",
                    chord(key).err()
                );
            }
        }
    }
}
