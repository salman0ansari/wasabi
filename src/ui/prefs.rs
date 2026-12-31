//! The Settings page: who we are, a search, and a row for each section,
//! which opens its own page in the same side panel.

use std::cell::Cell;

use rune::{Cursor, El, ScrollSpec, TextStyle, Tx, col, el, row, text};
use tokio::sync::oneshot;

use super::rt::{BODY, TextField, When, color, header, list_row, round_button, style};
use super::{Icon, Wasabi, icon, muted, nav::Page, options, privacy, profile, theme};
use crate::settings::{Settings, TextSize};
use crate::wa::{Command, account};

thread_local! {
    // Read by free functions that draw messages; the UI runs on one thread.
    static CLOCK_24H: Cell<bool> = const { Cell::new(false) };
    static TEXT_SIZE: Cell<TextSize> = const { Cell::new(TextSize::Normal) };
    static COMPACT: Cell<bool> = const { Cell::new(false) };
}

/// Use these settings for everything drawn from now on.
pub(super) fn apply(settings: &Settings) {
    CLOCK_24H.set(settings.clock_24h);
    TEXT_SIZE.set(settings.text_size);
    COMPACT.set(settings.compact);
    crate::media::set_hd_uploads(settings.hd_uploads);
    crate::calls::audio::set_cleaning(settings.clean_sound, settings.noise());
}

pub(super) fn clock_24h() -> bool {
    CLOCK_24H.get()
}

/// Whether rows are to be small.
pub(super) fn compact() -> bool {
    COMPACT.get()
}

/// The text of a message, at the chosen size.
pub(super) fn message_style() -> TextStyle {
    match TEXT_SIZE.get() {
        TextSize::Small => TextStyle::new(13., 400.).lh(18.),
        TextSize::Normal => BODY,
        TextSize::Large => TextStyle::new(17., 400.).lh(24.),
    }
}

/// How much larger than usual message text is.
pub(super) fn message_scale() -> f32 {
    match TEXT_SIZE.get() {
        TextSize::Small => 13. / 14.,
        TextSize::Normal => 1.,
        TextSize::Large => 17. / 14.,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sub {
    Profile,
    Account,
    Privacy,
    Chats,
    Notifications,
    Storage,
    Shortcuts,
    Help,
}

/// One row of the list.
struct Section {
    sub: Sub,
    key: &'static str,
    icon: Icon,
    title: &'static str,
    note: &'static str,
    /// What else the search finds it by.
    also: &'static str,
}

impl Section {
    fn matches(&self, query: &str) -> bool {
        let extra = if cfg!(target_os = "linux") && self.sub == Sub::Chats {
            "performance hardware acceleration graphics gpu memory smooth scrolling mouse wheel"
        } else {
            ""
        };
        found(query, &[self.title, self.note, self.also, extra])
    }
}

const SECTIONS: [Section; 7] = [
    Section {
        sub: Sub::Account,
        key: "settings-account",
        icon: Icon::Key,
        title: "Account",
        note: "Linked number, unlink this device",
        also: "phone log out security code notifications",
    },
    Section {
        sub: Sub::Privacy,
        key: "settings-privacy",
        icon: Icon::Lock,
        title: "Privacy",
        note: "Last seen, profile photo, blocked contacts",
        also: "online about status read receipts groups disappearing messages timer unblock calls unknown accounts advanced",
    },
    Section {
        sub: Sub::Chats,
        key: "settings-chats",
        icon: Icon::MessageSquare,
        title: "Chats",
        note: "Theme, wallpaper, text size",
        also: "catppuccin nord gruvbox dracula tokyo night amoled high contrast dark light system appearance compact dense reduce motion animation background colour enter send clock time 12 24 hour photo upload \
               quality hd standard replace text emoji smiley animate stickers calls camera video echo noise microphone push hold space talk floating window",
    },
    Section {
        sub: Sub::Notifications,
        key: "settings-notifications",
        icon: Icon::Bell,
        title: "Notifications",
        note: "Messages, groups and what they show",
        also: "preview close to tray window sound outgoing reaction status test call ring ringtone",
    },
    Section {
        sub: Sub::Storage,
        key: "settings-storage",
        icon: Icon::Database,
        title: "Storage",
        note: "Space used by chat, large files, auto-download",
        also: "manage free usage size remove delete cache clear limit disk space quality download hd photos audio videos documents",
    },
    Section {
        sub: Sub::Shortcuts,
        key: "settings-shortcuts",
        icon: Icon::Keyboard,
        title: "Keyboard shortcuts",
        note: "Keys for quick actions",
        also: "keymap",
    },
    Section {
        sub: Sub::Help,
        key: "settings-help",
        icon: Icon::Info,
        title: "Help",
        note: "Version, licence, about wasabi",
        also: "unofficial application automatic updates release",
    },
];

/// Whether every word searched for is in one of these.
fn found(query: &str, texts: &[&str]) -> bool {
    let all = texts.join(" ").to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| all.contains(word))
}

/// Something asked of WhatsApp or the database.
#[derive(Default)]
pub(super) enum Load<T> {
    #[default]
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

/// What waits for a yes, drawn where the button was.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Confirm {
    ClearMedia,
    RemovePhoto,
    /// The blocked entry's jid.
    Unblock(String),
}

/// Where the page is and what it has read.
pub(super) struct State {
    pub sub: Option<Sub>,
    pub show_themes: bool,
    pub search: TextField,
    pub confirm: Option<Confirm>,
    pub profile: profile::State,
    pub privacy: privacy::State,
    pub storage: options::Storage,
    /// The names of the cameras plugged in, as of opening the page.
    pub cameras: Vec<String>,
    /// The desktop's choice, known once drawn.
    system_dark: Cell<Option<bool>>,
}

impl Default for State {
    fn default() -> Self {
        State {
            sub: None,
            show_themes: false,
            search: TextField::new("settings-search", "Search settings"),
            confirm: None,
            profile: Default::default(),
            privacy: Default::default(),
            storage: Default::default(),
            cameras: Vec::new(),
            system_dark: Default::default(),
        }
    }
}

impl Wasabi {
    /// Back to the top of the page, as on arriving from elsewhere.
    pub(super) fn reset_settings(&mut self) {
        self.prefs.sub = None;
        self.prefs.confirm = None;
        self.close_files();
        self.end_check();
        self.prefs.search.set("");
        self.prefs.privacy.choosing = None;
        self.leave_profile();
        if matches!(self.page, Page::Settings | Page::Profile) {
            self.load_about();
        }
    }

    pub(super) fn open_settings(&mut self, sub: Sub, tx: &mut Tx) {
        self.prefs.sub = Some(sub);
        self.prefs.confirm = None;
        tx.blur();
        match sub {
            Sub::Profile => self.load_about(),
            Sub::Privacy => self.load_privacy(),
            Sub::Storage => self.load_storage(),
            Sub::Chats => {
                self.prefs.cameras = crate::calls::camera::cameras()
                    .into_iter()
                    .map(|c| c.name)
                    .collect();
            }
            _ => {}
        }
    }

    /// One step back inside Settings. False when there is none to take.
    pub(super) fn settings_back(&mut self, tx: &mut Tx) -> bool {
        if !matches!(self.page, Page::Settings | Page::Profile) || self.plugins.open {
            return false;
        }
        let stepped = self.prefs.confirm.take().is_some()
            || self.leave_profile()
            || self.close_files()
            || self.prefs.privacy.choosing.take().is_some()
            || self.prefs.sub.take().is_some();
        if stepped {
            self.unlink_armed = false;
            self.end_check();
            tx.blur();
        } else if !self.prefs.search.text().is_empty() {
            self.prefs.search.set("");
        } else {
            return false;
        }
        true
    }

    /// Ask the WhatsApp side and hear what it says.
    pub(super) fn ask_account<T: Send + 'static>(
        &self,
        request: impl FnOnce(account::Reply<T>) -> account::Request,
        done: impl FnOnce(&mut Wasabi, Result<T, String>, &mut Tx) + Send + 'static,
    ) {
        let (reply, answer) = oneshot::channel();
        let _ = self.commands.send(Command::Account(request(reply)));
        self.wait(answer, |this, answer, tx| {
            let answer = answer.unwrap_or_else(|_| Err("wasabi isn't connected.".into()));
            done(this, answer, tx);
        })
        .detach();
    }

    pub(super) fn save_settings(&self) {
        apply(&self.settings);
        if let Err(e) = self.settings.save() {
            log::warn!("could not save settings: {e:#}");
        }
    }

    /// Whether the dark colours are in use.
    pub(super) fn dark(&self) -> bool {
        match self.prefs.system_dark.get() {
            Some(system) if self.settings.follow_system => system,
            _ => self.settings.dark_mode,
        }
    }

    /// Keep the colours with the desktop's choice, if that's what is wanted.
    pub(super) fn follow_system(&self, dark: bool) {
        let changed = self.prefs.system_dark.replace(Some(dark)) != Some(dark);
        if changed && self.settings.follow_system {
            theme::apply(theme::load(dark, None));
        }
    }

    /// With Ctrl+Enter sending, plain Enter still takes an offered mention.
    pub(super) fn enter_picks_mention(&mut self, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
        let mods = event.mods;
        if !self.settings.ctrl_enter_sends
            || event.key != rune::Key::Enter
            || mods.shift
            || mods.cmd
            || mods.alt
            || tx.focused() != Some(self.composer.key)
        {
            return false;
        }
        let text = self.composer.text().trim().to_owned();
        self.pick_on_enter(&text, tx)
    }

    /// The panel's contents on the Settings and Profile pages.
    pub(super) fn settings_panel(&self) -> El {
        let profile_page = self.page == Page::Profile;
        let sub = if profile_page {
            Some(Sub::Profile)
        } else {
            self.prefs.sub
        };
        let choosing = self.prefs.privacy.choosing;
        let title = match sub {
            None => "Settings",
            Some(Sub::Profile) => "Profile",
            Some(Sub::Privacy) => choosing.map_or("Privacy", privacy::title),
            Some(sub) => SECTIONS
                .iter()
                .find(|s| s.sub == sub)
                .map_or("Settings", |s| s.title),
        };
        let files = self.files_title().filter(|_| sub == Some(Sub::Storage));
        // The Profile button on the rail opens a page with nothing behind it.
        let back = (sub.is_some() && !profile_page).then(|| {
            round_button("settings-back", "Back", Icon::ArrowLeft).on_press(
                |s: &mut Wasabi, tx: &mut Tx| {
                    s.settings_back(tx);
                },
            )
        });
        if let Some(title) = files {
            return col()
                .grow(1.)
                .min_h(0.)
                .child(header(back, title))
                .child(self.files_page().grow(1.).min_h(0.));
        }
        let body = match sub {
            None => self.settings_list(),
            Some(Sub::Profile) => self.profile_page(),
            Some(Sub::Account) => self.account_page(),
            Some(Sub::Privacy) => self.privacy_page(),
            Some(Sub::Chats) => self.chats_page(),
            Some(Sub::Notifications) => self.notifications_page(),
            Some(Sub::Storage) => self.storage_page(),
            Some(Sub::Shortcuts) => self.shortcuts_page(),
            Some(Sub::Help) => help_page().child(self.update_controls()),
        };
        col().grow(1.).min_h(0.).child(header(back, title)).child(
            col()
                // Named by page, so each starts at its top.
                .key(format!(
                    "settings-body-{sub:?}-{}",
                    choosing.map_or("", privacy::title)
                ))
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .child(body.pb(16.)),
        )
    }

    fn settings_list(&self) -> El {
        let query = self.prefs.search.text().trim().to_owned();
        let name = self.own_name.clone().unwrap_or_else(|| "You".into());
        let you = found(&query, &[&name, "profile name about photo number"]);
        let rows: Vec<&Section> = SECTIONS.iter().filter(|s| s.matches(&query)).collect();
        let nothing = !you && rows.is_empty();
        col()
            .when(you, |d| d.child(self.you_row(name)))
            .child(
                col().px(20.).pt(4.).pb(8.).child(
                    row()
                        .h(40.)
                        .px(16.)
                        .gap(12.)
                        .center_y()
                        .radius(999.)
                        .fill(color(theme::raised()))
                        .child(icon(Icon::Search, 16.))
                        .child(
                            col()
                                .grow(1.)
                                .min_w(0.)
                                .child(self.prefs.search.view(|s| Some(&mut s.prefs.search))),
                        ),
                ),
            )
            .child(col().px(10.).children(rows.into_iter().map(|s| {
                let sub = s.sub;
                list_row()
                    .key(s.key)
                    .py(12.)
                    .gap(20.)
                    .label(s.title)
                    .hover_fill(color(theme::raised()))
                    .on_press(move |w: &mut Wasabi, tx: &mut Tx| w.open_settings(sub, tx))
                    .child(super::rt::line_icon(s.icon, color(theme::muted())))
                    .child(two_lines(s.title, s.note))
            })))
            .when(nothing, |d| {
                d.child(
                    col()
                        .px(20.)
                        .py(16.)
                        .child(muted("No settings found").wrap()),
                )
            })
    }

    /// Our photo, name and About, opening the Profile page.
    fn you_row(&self, name: String) -> El {
        let line = match &self.prefs.profile.about {
            Load::Ready(about) if !about.is_empty() => about.clone(),
            _ => self
                .own_jid
                .as_deref()
                .map(crate::store::display_jid)
                .unwrap_or_default(),
        };
        col().px(10.).pb(4.).child(
            list_row()
                .key("settings-you")
                .py(10.)
                .label("Profile")
                .hover_fill(color(theme::raised()))
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.open_settings(Sub::Profile, tx))
                .child(self.own_photo(72.))
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .child(
                            text(name)
                                .font(style(20., 400.))
                                .color(color(theme::text()))
                                .truncate(),
                        )
                        .child(
                            text(line)
                                .font(BODY)
                                .color(color(theme::muted()))
                                .truncate(),
                        ),
                ),
        )
    }
}

fn help_page() -> El {
    col()
        .px(20.)
        .py(8.)
        .gap(16.)
        .child(two_lines(
            "wasabi",
            concat!("Version ", env!("CARGO_PKG_VERSION")),
        ))
        .child(two_lines("Licence", env!("CARGO_PKG_LICENSE")))
        .child(
            muted(
                "wasabi is an unofficial WhatsApp client. It isn't made, endorsed or \
                 supported by WhatsApp or Meta.",
            )
            .wrap(),
        )
}

/// A 16 px title over a 14 px description.
pub(super) fn two_lines(title: impl Into<String>, note: impl Into<String>) -> El {
    let note = note.into();
    col()
        .grow(1.)
        .min_w(0.)
        .child(
            text(title.into())
                .font(style(16., 400.))
                .color(color(theme::text()))
                .wrap(),
        )
        .when(!note.is_empty(), |d| {
            d.child(text(note).font(BODY).color(color(theme::muted())).wrap())
        })
}

/// A label over an optional line explaining the current value; a control
/// goes in as the next child.
pub(super) fn setting(label: &'static str, note: Option<&'static str>) -> El {
    row()
        .px(20.)
        .py(10.)
        .center_y()
        .gap(16.)
        .child(two_lines(label, note.unwrap_or_default()))
}

/// Choices side by side, the current one raised.
pub(super) fn segmented<const N: usize>(
    id: &'static str,
    options: [(&'static str, bool); N],
    on_pick: fn(&mut Wasabi, usize, &mut Tx),
) -> El {
    row()
        .padding(3.)
        .radius(999.)
        .border(1., color(theme::border()))
        .gap(2.)
        .children(options.into_iter().enumerate().map(|(i, (label, on))| {
            let tint = color(if on {
                theme::on_chosen()
            } else {
                theme::muted()
            });
            el().key(format!("{id}-{i}"))
                .h(30.)
                .px(12.)
                .center()
                .radius(999.)
                .role("button")
                .label(label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .when(on, |d| d.fill(color(theme::chosen())))
                .when(!on, |d| d.hover_fill(color(theme::raised())))
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| on_pick(s, i, tx))
                .child(text(label).font(style(14., 600.)).color(tint))
        }))
}

pub(super) fn switch(key: &'static str, label: &'static str, on: bool) -> El {
    row()
        .key(key)
        .w(40.)
        .h(24.)
        .padding(3.)
        .radius(999.)
        .role("switch")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(color(if on { theme::accent() } else { theme::muted() }))
        .hover_brightness(1.08)
        .when(on, |d| d.justify_end())
        .child(
            el().key("knob")
                .size(18., 18.)
                .radius(999.)
                .fill(color(0xffffff))
                .motion(rune::tok::motion::SNAPPY),
        )
}

/// The mark of one choice out of several.
fn mark(on: bool) -> El {
    el().size(20., 20.)
        .radius(999.)
        .center()
        .border(2., color(if on { theme::accent() } else { theme::muted() }))
        .when(on, |d| {
            d.child(
                el().size(10., 10.)
                    .radius(999.)
                    .fill(color(theme::accent())),
            )
        })
}

/// A row with a radio mark. Add `.on_press` to make it choosable.
pub(super) fn radio(key: String, label: impl Into<String>, on: bool) -> El {
    let label = label.into();
    list_row()
        .key(key)
        .py(12.)
        .gap(20.)
        .role("radio")
        .label(label.clone())
        .hover_fill(color(theme::raised()))
        .child(mark(on))
        .child(two_lines(label, ""))
}

/// A choice that can be seen but not made here.
pub(super) fn fixed_radio(label: &'static str, on: bool, note: &'static str) -> El {
    row()
        .px(10.)
        .py(12.)
        .gap(20.)
        .center_y()
        .opacity(0.6)
        .label(format!("{label}: {note}"))
        .child(mark(on))
        .child(two_lines(label, note))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_finds_sections_by_any_of_their_words() {
        let hits = |query: &str| -> Vec<&str> {
            SECTIONS
                .iter()
                .filter(|s| s.matches(query))
                .map(|s| s.title)
                .collect()
        };
        assert_eq!(hits("").len(), SECTIONS.len());
        assert_eq!(hits("Theme"), ["Chats"]);
        assert_eq!(hits("blocked contacts"), ["Privacy"]);
        assert_eq!(hits("tray"), ["Notifications"]);
        if cfg!(target_os = "linux") {
            assert_eq!(hits("chats GPU"), ["Chats"]);
            assert_eq!(hits("mouse wheel"), ["Chats"]);
        } else {
            assert!(hits("GPU").is_empty());
        }
        assert!(hits("fly").is_empty());
    }
}
