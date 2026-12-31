//! The Account, Chats, Notifications, Storage and Keyboard shortcut pages.

use rune::{Cursor, El, Tx, col, el, row, text};

use super::keys::Shortcut;
use super::prefs::{Confirm, Load, radio, segmented, setting, switch, two_lines};
use super::rt::{When, color, list_row, pill_button, style};
use super::updates::heading;
use super::{Icon, Wasabi, icon, muted, read, theme};
use crate::calls::voice::NoiseLevel;
use crate::model::Kind;
use crate::settings::{ChatColour, Preview, TextSize};
use crate::wa::{Command, account::Request};

/// Media cache limits to choose from, in MiB.
const LIMITS: [u32; 6] = [0, 128, 256, 512, 1024, 2048];

/// A kind of media that can download by itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Auto {
    Photos,
    Audio,
    Videos,
    Documents,
}

/// How much downloaded media there is.
pub(super) type Storage = Load<u64>;

fn limit_label(mib: u32) -> String {
    match mib {
        0 => "Keep none".into(),
        m if m >= 1024 && m % 1024 == 0 => format!("{} GB", m / 1024),
        m => format!("{m} MB"),
    }
}

pub(super) fn size_label(bytes: u64) -> String {
    let mib = bytes as f64 / (1024. * 1024.);
    if bytes == 0 {
        "Nothing".into()
    } else if mib < 1. {
        format!("{} KB", bytes.div_ceil(1024))
    } else if mib >= 1024. {
        format!("{:.1} GB", mib / 1024.)
    } else {
        format!("{mib:.1} MB")
    }
}

/// What a shortcut in the keymap does.
fn action_label(action: &str) -> Option<&'static str> {
    Some(match action {
        "palette" => "Command palette",
        "cancel" => "Close or go back",
        "search" => "Search chats",
        "next_chat" => "Next chat",
        "previous_chat" => "Previous chat",
        "archive_chat" => "Archive or unarchive chat",
        "mute_chat" => "Mute or unmute chat",
        "mark_unread" => "Mark chat as unread",
        "pin_chat" => "Pin or unpin chat",
        _ => return None,
    })
}

/// The other way to send, with the main shortcut key.
const SEND_KEYS: &str = if cfg!(target_os = "macos") {
    "Cmd+Enter"
} else {
    "Ctrl+Enter"
};

/// Where the shortcuts can be changed, as it's told to people.
fn keymap_file() -> String {
    if cfg!(target_os = "linux") {
        "~/.config/wasabi/keymap.toml".into()
    } else {
        crate::keymap::path().display().to_string()
    }
}

/// "ctrl+shift+]" as it's written on keys.
fn keys_label(chord: &str) -> String {
    chord
        .split('+')
        .map(|part| {
            let mut letters = part.chars();
            if cfg!(target_os = "macos") {
                match part {
                    "cmd" | "super" | "mod" => return "Cmd".to_owned(),
                    "alt" => return "Option".to_owned(),
                    _ => {}
                }
            }
            match letters.next() {
                Some(first) => first.to_uppercase().chain(letters).collect(),
                None => "+".to_owned(),
            }
        })
        .collect::<Vec<String>>()
        .join("+")
}

impl Wasabi {
    pub(super) fn account_page(&self) -> El {
        let armed = self.unlink_armed;
        let number = self.own_jid.as_deref().map(crate::store::display_jid);
        let security = self.settings.security_notifications;
        col()
            .child(
                setting("Linked number", None)
                    .child(muted(number.unwrap_or_else(|| "Unknown".into()))),
            )
            .child(
                setting(
                    "Security notifications",
                    Some("Say in a chat when a contact's security code changes"),
                )
                .child(
                    switch("security-notifications", "Security notifications", security).on_press(
                        |w: &mut Wasabi| {
                            w.settings.security_notifications = !w.settings.security_notifications;
                            w.save_settings();
                        },
                    ),
                ),
            )
            .child(
                col().px(10.).child(
                    list_row()
                        .key("unlink")
                        .py(16.)
                        .gap(20.)
                        .label("Unlink this device")
                        .hover_fill(color(theme::raised()))
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| s.unlink(tx))
                        .child(super::rt::line_icon(Icon::LogOut, color(theme::danger())))
                        .child(
                            col().grow(1.).min_w(0.).child(
                                text(if armed {
                                    "Click again to unlink and delete everything here"
                                } else {
                                    "Unlink this device"
                                })
                                .font(style(16., if armed { 600. } else { 400. }))
                                .color(color(theme::danger()))
                                .wrap(),
                            ),
                        ),
                ),
            )
    }

    /// The backgrounds a chat can have. `place` tells two rows of them apart.
    pub(super) fn colour_choices(
        &self,
        place: &'static str,
        now: Option<ChatColour>,
        pick: fn(&mut Wasabi, ChatColour),
    ) -> El {
        row()
            .px(20.)
            .pb(12.)
            .gap(8.)
            .flex_wrap()
            .children(ChatColour::ALL.map(|choice| {
                let chosen = now == Some(choice);
                let shade = choice.shade(theme::is_dark()).unwrap_or_else(theme::bg);
                el().key(format!("{place}-{}", choice.label()))
                    .role("button")
                    .label(format!("{} chat background", choice.label()))
                    .focusable(true)
                    .size(32., 32.)
                    .radius(16.)
                    .center()
                    .fill(color(shade))
                    .border(
                        if chosen { 2. } else { 1. },
                        color(if chosen {
                            theme::accent()
                        } else {
                            theme::border()
                        }),
                    )
                    .cursor(Cursor::Pointer)
                    .press_scale(0.96)
                    .when(chosen, |d| {
                        d.child(icon(Icon::Check, 18.).color(color(theme::accent())))
                    })
                    .on_press(move |s: &mut Wasabi| pick(s, choice))
            }))
    }

    pub(super) fn chats_page(&self) -> El {
        let page = self.chat_options();
        #[cfg(target_os = "linux")]
        let page = page
            .child(heading("Performance"))
            .child(
                setting(
                    "Hardware acceleration",
                    Some("Use the GPU to draw the window after restarting. Uses more memory."),
                )
                .child(
                    switch(
                        "hardware-acceleration",
                        "Hardware acceleration",
                        self.settings.hardware_acceleration,
                    )
                    .on_press(|w: &mut Wasabi| {
                        w.settings.hardware_acceleration = !w.settings.hardware_acceleration;
                        w.save_settings();
                    }),
                ),
            )
            .child(
                setting(
                    "Smooth scrolling",
                    Some("Animate each step of the mouse wheel"),
                )
                .child(
                    switch(
                        "smooth-scrolling",
                        "Smooth scrolling",
                        self.settings.smooth_scrolling,
                    )
                    .on_press(|w: &mut Wasabi, tx: &mut Tx| {
                        w.settings.smooth_scrolling = !w.settings.smooth_scrolling;
                        tx.set_wheel_glide(w.settings.smooth_scrolling);
                        w.save_settings();
                    }),
                ),
            );
        page
    }

    fn chat_options(&self) -> El {
        let s = &self.settings;
        let dark = self.dark();
        let system = s.follow_system;
        let preset = s.theme_preset.as_deref();
        col()
            .child(heading("Appearance"))
            .child(
                setting("Theme", None).child(
                    super::rt::pill_button(
                        "more-themes",
                        if self.prefs.show_themes {
                            "Close"
                        } else {
                            "More themes"
                        },
                        None,
                    )
                    .on_press(|w: &mut Wasabi| w.prefs.show_themes = !w.prefs.show_themes),
                ),
            )
            .when(self.prefs.show_themes || preset.is_some(), |d| {
                d.children(
                    theme::PRESETS
                        .iter()
                        .enumerate()
                        .filter(|(_, (name, _))| self.prefs.show_themes || preset == Some(*name))
                        .map(|(i, &(name, palette))| {
                            radio(format!("theme-preset-{i}"), name, preset == Some(name))
                                .child(
                                    el().size(20., 20.)
                                        .radius(10.)
                                        .fill(color(palette.accent))
                                        .border(2., color(palette.panel)),
                                )
                                .on_press(move |w: &mut Wasabi| w.choose_theme(i + 3))
                        }),
                )
            })
            .child(row().px(20.).pb(8.).child(segmented(
                "theme",
                [
                    ("Light", preset.is_none() && !system && !dark),
                    ("Dark", preset.is_none() && !system && dark),
                    ("System", system),
                ],
                |this, i, _tx| this.choose_theme(i),
            )))
            .child(
                setting("Wallpaper pattern", Some("The doodles behind a chat")).child(
                    switch("wallpaper", "Wallpaper pattern", s.wallpaper).on_press(
                        |w: &mut Wasabi| {
                            w.settings.wallpaper = !w.settings.wallpaper;
                            w.save_settings();
                        },
                    ),
                ),
            )
            .child(setting("Chat background", Some(s.chat_colour.label())))
            .child(
                self.colour_choices("chat-colour", Some(s.chat_colour), |s, colour| {
                    s.settings.chat_colour = colour;
                    s.save_settings();
                }),
            )
            .child(
                setting("Compact", Some("Smaller rows, more on the screen")).child(
                    switch("compact", "Compact", s.compact).on_press(|w: &mut Wasabi| {
                        w.settings.compact = !w.settings.compact;
                        w.save_settings();
                    }),
                ),
            )
            .child(
                setting(
                    "Reduce motion",
                    Some("Always on when your system asks for it"),
                )
                .child(
                    switch("reduce-motion", "Reduce motion", s.reduce_motion).on_press(
                        |w: &mut Wasabi| {
                            w.settings.reduce_motion = !w.settings.reduce_motion;
                            w.save_settings();
                        },
                    ),
                ),
            )
            .child(setting("Message text size", None))
            .child(row().px(20.).pb(8.).child(segmented(
                "text-size",
                [
                    ("Small", s.text_size == TextSize::Small),
                    ("Normal", s.text_size == TextSize::Normal),
                    ("Large", s.text_size == TextSize::Large),
                ],
                |this, i, _tx| {
                    this.settings.text_size =
                        [TextSize::Small, TextSize::Normal, TextSize::Large][i];
                    this.save_settings();
                },
            )))
            .child(setting("Clock", None))
            .child(row().px(20.).pb(8.).child(segmented(
                "clock",
                [("12-hour", !s.clock_24h), ("24-hour", s.clock_24h)],
                |this, i, _tx| {
                    this.settings.clock_24h = i == 1;
                    this.save_settings();
                },
            )))
            .child(heading("Media"))
            .child(setting(
                "Photo upload quality",
                Some(if s.hd_uploads {
                    "Sharper, and slower to send"
                } else {
                    "Smaller, and quicker to send"
                }),
            ))
            .child(row().px(20.).pb(8.).child(segmented(
                "upload-quality",
                [("Standard", !s.hd_uploads), ("HD", s.hd_uploads)],
                |this, i, _tx| {
                    this.settings.hd_uploads = i == 1;
                    this.save_settings();
                },
            )))
            .child(
                setting(
                    "Animate stickers and GIFs",
                    Some(if self.reduced_motion.get() {
                        "Autoplay paused by Reduce motion"
                    } else if s.animate_stickers {
                        "They move by themselves"
                    } else {
                        "Stickers move under the pointer"
                    }),
                )
                .child(
                    switch("animate-stickers", "Animate stickers", s.animate_stickers).on_press(
                        |w: &mut Wasabi| {
                            w.settings.animate_stickers = !w.settings.animate_stickers;
                            w.save_settings();
                            w.start_gifs();
                        },
                    ),
                ),
            )
            .child(heading("Typing"))
            .child(setting(
                "Send with",
                Some(if s.ctrl_enter_sends {
                    "Enter starts a new line"
                } else {
                    "Shift+Enter starts a new line"
                }),
            ))
            .child(row().px(20.).pb(8.).child(segmented(
                "send-with",
                [
                    ("Enter", !s.ctrl_enter_sends),
                    (SEND_KEYS, s.ctrl_enter_sends),
                ],
                |this, i, _tx| {
                    this.settings.ctrl_enter_sends = i == 1;
                    this.save_settings();
                },
            )))
            .child(
                setting(
                    "Replace text with emoji",
                    Some("Such as :) when a space follows"),
                )
                .child(
                    switch("emoji-text", "Replace text with emoji", s.emoji_text).on_press(
                        |w: &mut Wasabi| {
                            w.settings.emoji_text = !w.settings.emoji_text;
                            w.save_settings();
                        },
                    ),
                ),
            )
            .child(heading("Calls"))
            .child(
                setting(
                    "Echo removal",
                    Some("Keeps the others from hearing themselves"),
                )
                .child(
                    switch("clean-sound", "Echo removal", s.clean_sound).on_press(
                        |w: &mut Wasabi| {
                            // The noise keeps the level it has.
                            w.settings.noise_suppression = Some(w.settings.noise());
                            w.settings.clean_sound = !w.settings.clean_sound;
                            w.save_settings();
                        },
                    ),
                ),
            )
            .child(setting(
                "Noise suppression",
                Some(match s.noise() {
                    NoiseLevel::Off => "The others hear all of your room",
                    NoiseLevel::Low => "Quietens the room, for the most natural voice",
                    NoiseLevel::Standard => "Takes out most steady noise",
                    NoiseLevel::High => "For loud places. Your voice may sound thinner",
                }),
            ))
            .child(row().px(20.).pb(8.).child(segmented(
                "noise",
                [
                    ("Off", s.noise() == NoiseLevel::Off),
                    ("Low", s.noise() == NoiseLevel::Low),
                    ("Standard", s.noise() == NoiseLevel::Standard),
                    ("High", s.noise() == NoiseLevel::High),
                ],
                |w, i, _tx| {
                    w.settings.noise_suppression = NoiseLevel::ALL.get(i).copied();
                    w.save_settings();
                },
            )))
            .child(setting("Microphone and speaker", None))
            .child(col().px(20.).pb(12.).child(self.sound_check()))
            .child(
                setting(
                    "Hold Space to talk",
                    Some("You’re muted in a call unless you hold it"),
                )
                .child(
                    switch("push-to-talk", "Hold Space to talk", s.push_to_talk).on_press(
                        |w: &mut Wasabi| {
                            w.settings.push_to_talk = !w.settings.push_to_talk;
                            w.save_settings();
                            w.hush();
                        },
                    ),
                ),
            )
            .child(
                setting(
                    "Floating call window",
                    Some("A small one above the others while you use another app"),
                )
                .child(
                    switch("float-calls", "Floating call window", s.float_calls).on_press(
                        |w: &mut Wasabi| {
                            w.settings.float_calls = !w.settings.float_calls;
                            w.save_settings();
                            w.float_call();
                        },
                    ),
                ),
            )
            .when(self.prefs.cameras.len() > 1, |d| {
                let cameras = &self.prefs.cameras;
                // The one a call would use: the saved one, or the first.
                let chosen = cameras.iter().position(|c| *c == s.camera).unwrap_or(0);
                d.child(setting("Camera", Some("For video calls")))
                    .child(
                        col()
                            .px(10.)
                            .children(cameras.iter().enumerate().map(|(i, name)| {
                                let pick = name.clone();
                                radio(format!("camera-{i}"), name.clone(), i == chosen).on_press(
                                    move |w: &mut Wasabi| {
                                        w.settings.camera.clone_from(&pick);
                                        w.save_settings();
                                    },
                                )
                            })),
                    )
            })
    }

    /// Light, Dark, System, then the named presets.
    fn choose_theme(&mut self, i: usize) {
        self.prefs.show_themes = false;
        self.settings.theme_preset = i
            .checked_sub(3)
            .and_then(|index| theme::PRESETS.get(index))
            .map(|(name, _)| name.to_string());
        self.settings.follow_system = i == 2;
        if i < 2 {
            self.settings.dark_mode = i == 1;
        }
        self.set_theme(theme::load(
            self.dark(),
            self.settings.theme_preset.as_deref(),
        ));
        self.save_settings();
    }

    pub(super) fn notifications_page(&self) -> El {
        let s = &self.settings;
        let on = s.notifications;
        col()
            .child(
                setting("Message notifications", Some(if on { "On" } else { "Off" })).child(
                    switch("notifications", "Message notifications", on).on_press(
                        |w: &mut Wasabi| {
                            w.settings.notifications = !w.settings.notifications;
                            w.save_settings();
                        },
                    ),
                ),
            )
            .when(on, |d| {
                let preview = s.notification_preview;
                d.child(
                    setting("Group notifications", Some("New messages in groups")).child(
                        switch("notify-groups", "Group notifications", s.notify_groups).on_press(
                            |w: &mut Wasabi| {
                                w.settings.notify_groups = !w.settings.notify_groups;
                                w.save_settings();
                            },
                        ),
                    ),
                )
                .child(
                    setting("Reaction notifications", Some("Reactions to your messages")).child(
                        switch(
                            "notify-reactions",
                            "Reaction notifications",
                            s.notify_reactions,
                        )
                        .on_press(|w: &mut Wasabi| {
                            w.settings.notify_reactions = !w.settings.notify_reactions;
                            w.save_settings();
                        }),
                    ),
                )
                .child(
                    setting(
                        "Status notifications",
                        Some("When a contact posts a Status"),
                    )
                    .child(
                        switch("notify-status", "Status notifications", s.notify_status).on_press(
                            |w: &mut Wasabi| {
                                w.settings.notify_status = !w.settings.notify_status;
                                w.save_settings();
                            },
                        ),
                    ),
                )
                .child(
                    setting("Play sound", Some("For incoming notifications")).child(
                        switch("notification-sound", "Play sound", s.notification_sound).on_press(
                            |w: &mut Wasabi| {
                                w.settings.notification_sound = !w.settings.notification_sound;
                                w.save_settings();
                            },
                        ),
                    ),
                )
                .child(heading("Show in notifications"))
                .child(
                    col().px(10.).children(
                        [
                            (Preview::Full, "Chat, sender and message"),
                            (Preview::SenderOnly, "Only who it's from"),
                            (Preview::Hidden, "Only \u{201c}New message\u{201d}"),
                        ]
                        .map(|(choice, label)| {
                            radio(format!("preview-{choice:?}"), label, preview == choice).on_press(
                                move |w: &mut Wasabi| {
                                    w.settings.notification_preview = choice;
                                    w.save_settings();
                                },
                            )
                        }),
                    ),
                )
                .child(
                    setting("Send test notification", None).child(
                        pill_button("test-notification", "Send", None)
                            .label("Send test notification")
                            .on_press(|w: &mut Wasabi| w.test_notification()),
                    ),
                )
            })
            .child(heading("Sent messages"))
            .child(
                setting(
                    "Play sound for outgoing messages",
                    Some("A short tick when a message goes out"),
                )
                .child(
                    switch(
                        "sent-sound",
                        "Play sound for outgoing messages",
                        s.sent_sound,
                    )
                    .on_press(|w: &mut Wasabi| {
                        w.settings.sent_sound = !w.settings.sent_sound;
                        w.save_settings();
                    }),
                ),
            )
            .when(self.has_tray, |d| {
                let keeps = s.close_to_tray;
                d.child(heading("Window")).child(
                    setting(
                        "Close to tray",
                        Some(if keeps {
                            "Closing the window keeps wasabi connected"
                        } else {
                            "Closing the window quits wasabi"
                        }),
                    )
                    .child(
                        switch("close-to-tray", "Close to tray", keeps)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.toggle_close_to_tray(tx)),
                    ),
                )
            })
    }

    pub(super) fn load_storage(&mut self) {
        self.load_usage();
        if !matches!(self.prefs.storage, Load::Ready(_)) {
            self.prefs.storage = Load::Loading;
        }
        let paths = self.paths.clone();
        self.work(
            move || read(&paths, |s| s.media_bytes()).map_err(|e| e.to_string()),
            |this, bytes, _tx| {
                this.prefs.storage = match bytes {
                    Ok(bytes) => Load::Ready(bytes),
                    Err(e) => Load::Failed(e),
                };
            },
        )
        .detach();
    }

    fn set_cache_limit(&mut self, mib: u32) {
        self.settings.media_cache_mib = mib;
        self.save_settings();
        self.ask_account(
            move |reply| Request::CacheLimit(mib, reply),
            |this, _, _tx| this.load_storage(),
        );
    }

    fn clear_media(&mut self) {
        self.prefs.confirm = None;
        self.prefs.storage = Load::Loading;
        self.ask_account(Request::ClearMedia, |this, answer, _tx| match answer {
            Ok(()) => this.load_storage(),
            Err(e) => this.prefs.storage = Load::Failed(e),
        });
    }

    fn auto_switch(&self, what: Auto) -> El {
        let s = &self.settings;
        let (key, label, on) = match what {
            Auto::Photos => ("auto-photos", "Photos", s.auto_photos),
            Auto::Audio => ("auto-audio", "Audio", s.auto_audio),
            Auto::Videos => ("auto-videos", "Videos", s.auto_videos),
            Auto::Documents => ("auto-documents", "Documents", s.auto_documents),
        };
        let note = match what {
            Auto::Photos if on => "Load as you see them",
            Auto::Photos => "Load when you click them",
            _ if on && s.media_cache_mib == 0 => "Needs downloads to be kept",
            _ if on => "Ready to open once you've seen them",
            _ => "Download when you open them",
        };
        setting(label, Some(note)).child(
            switch(key, label, on)
                .on_press(move |w: &mut Wasabi, tx: &mut Tx| w.toggle_auto(what, tx)),
        )
    }

    fn toggle_auto(&mut self, what: Auto, _tx: &mut Tx) {
        let s = &mut self.settings;
        let (on, kinds): (_, &[Kind]) = match what {
            Auto::Photos => (&mut s.auto_photos, &[]),
            Auto::Audio => (&mut s.auto_audio, &[Kind::Voice, Kind::Audio]),
            Auto::Videos => (&mut s.auto_videos, &[Kind::Video]),
            Auto::Documents => (&mut s.auto_documents, &[Kind::Document]),
        };
        *on = !*on;
        if !*on {
            for kind in kinds {
                let _ = self.commands.send(Command::StopPrefetch(*kind));
            }
        }
        if what == Auto::Photos {
            // Drawn again, previews load or wait as now chosen.
            self.pictures.reload();
            self.start_gifs();
        }
        self.save_settings();
    }

    pub(super) fn storage_page(&self) -> El {
        let used = match &self.prefs.storage {
            Load::Ready(bytes) => size_label(*bytes),
            Load::Failed(e) => format!("Couldn't load. {e}"),
            _ => "Counting…".into(),
        };
        let now = self.settings.media_cache_mib;
        let mut limits = LIMITS.to_vec();
        // A size written in the settings file is shown too.
        if !limits.contains(&now) {
            limits.push(now);
            limits.sort_unstable();
        }
        let actions = col().px(20.).py(8.).gap(8.);
        col()
            .child(
                row()
                    .px(20.)
                    .py(10.)
                    .child(two_lines("Downloaded media", used)),
            )
            .child(if self.prefs.confirm == Some(Confirm::ClearMedia) {
                actions
                    .child(muted("Clear downloaded photos and files? Your messages stay.").wrap())
                    .child(
                        row()
                            .justify_end()
                            .gap(8.)
                            .child(
                                pill_button("clear-cancel", "Cancel", None)
                                    .on_press(|s: &mut Wasabi| s.prefs.confirm = None),
                            )
                            .child(
                                pill_button("clear-ok", "Clear", Some(theme::danger()))
                                    .on_press(|s: &mut Wasabi| s.clear_media()),
                            ),
                    )
            } else {
                actions.child(
                    row().child(
                        pill_button("clear-media", "Clear downloaded media", None)
                            .on_press(|s: &mut Wasabi| s.prefs.confirm = Some(Confirm::ClearMedia)),
                    ),
                )
            })
            .children(self.largest_link())
            .child(heading("Media auto-download"))
            .child(self.auto_switch(Auto::Photos))
            .child(self.auto_switch(Auto::Audio))
            .child(self.auto_switch(Auto::Videos))
            .child(self.auto_switch(Auto::Documents))
            .child(
                setting(
                    "Download photos in HD",
                    Some(if self.settings.hd_photos && !self.settings.auto_photos {
                        "Photos you download come in HD"
                    } else if self.settings.hd_photos {
                        "Uses more data and storage"
                    } else {
                        "HD loads when you open a photo"
                    }),
                )
                .child(
                    switch(
                        "hd-photos",
                        "Download photos in HD",
                        self.settings.hd_photos,
                    )
                    .on_press(|w: &mut Wasabi| {
                        w.settings.hd_photos = !w.settings.hd_photos;
                        w.save_settings();
                    }),
                ),
            )
            .child(heading("Keep at most"))
            .child(col().px(10.).children(limits.into_iter().map(|mib| {
                radio(format!("limit-{mib}"), limit_label(mib), mib == now)
                    .on_press(move |s: &mut Wasabi| s.set_cache_limit(mib))
            })))
            .child(
                col().px(20.).py(8.).child(
                    muted("A smaller size removes the oldest downloads. Messages stay.").wrap(),
                ),
            )
            .child(self.usage_list())
    }

    pub(super) fn shortcuts_page(&self) -> El {
        // Each thing done, with every key for it, in the keymap's order.
        let mut lines: Vec<(String, Vec<String>)> = Vec::new();
        for (chord, shortcut) in self.keys.list() {
            let what = match shortcut {
                Shortcut::App(action) => action_label(action).unwrap_or(action).to_owned(),
                Shortcut::Plugin { plugin, id } => self
                    .plugins
                    .commands
                    .iter()
                    .find(|c| c.plugin == *plugin && c.id == *id)
                    .map_or_else(|| format!("{plugin}: {id}"), |c| c.title.clone()),
            };
            match lines.iter_mut().find(|(w, _)| *w == what) {
                Some((_, keys)) => keys.push(keys_label(&chord)),
                None => lines.push((what, vec![keys_label(&chord)])),
            }
        }
        let send = if self.settings.ctrl_enter_sends {
            [("Send message", SEND_KEYS), ("New line", "Enter")]
        } else {
            [("Send message", "Enter"), ("New line", "Shift+Enter")]
        };
        col()
            .child(heading("Anywhere"))
            .children(lines.into_iter().map(|(what, keys)| shortcut(what, keys)))
            .child(heading("Writing"))
            .children(send.map(|(what, keys)| shortcut(what.to_owned(), vec![keys.to_owned()])))
            .child(heading("Photos and Status"))
            .child(shortcut(
                "Previous and next".into(),
                vec!["Left".into(), "Right".into()],
            ))
            .child(
                col()
                    .px(20.)
                    .py(12.)
                    .child(muted(format!("Change these in {}.", keymap_file())).wrap()),
            )
    }
}

fn shortcut(what: String, keys: Vec<String>) -> El {
    row()
        .px(20.)
        .py(6.)
        .gap(12.)
        .center_y()
        .child(
            text(what)
                .font(style(14., 400.))
                .color(color(theme::text()))
                .wrap()
                .grow(1.)
                .min_w(0.),
        )
        .child(
            col()
                .items_end()
                .gap(4.)
                .children(keys.into_iter().map(|k| {
                    el().px(8.)
                        .py(2.)
                        .radius(6.)
                        .border(1., color(theme::border()))
                        .fill(color(theme::raised()))
                        .child(text(k).font(style(12., 600.)).color(color(theme::muted())))
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_keymap_action_has_a_name() {
        for (action, _) in crate::keymap::DEFAULTS {
            assert!(action_label(action).is_some(), "{action}");
        }
        assert_eq!(keys_label("ctrl+shift+]"), "Ctrl+Shift+]");
        assert_eq!(keys_label("escape"), "Escape");
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(limit_label(0), "Keep none");
        assert_eq!(limit_label(256), "256 MB");
        assert_eq!(limit_label(2048), "2 GB");
        assert_eq!(size_label(0), "Nothing");
        assert_eq!(size_label(2048), "2 KB");
        assert_eq!(size_label(3 * 1024 * 1024 / 2), "1.5 MB");
    }
}
