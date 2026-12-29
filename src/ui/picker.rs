//! The overlay for picking a chat or a command.
use super::rt::{field_box, list_row, round_button};
use super::sidebar::mute_choices;
use super::*;
use rune::Transition;

/// Where a command's mark goes, as wide as a chat's photo.
fn row_slot() -> El {
    el().size(40., 40.).center()
}

impl Wasabi {
    pub(super) fn start_forward(&mut self, message: Message, tx: &mut Tx) {
        self.open_picker(PickerMode::Forward(vec![message.row]), tx);
    }

    pub(super) fn open_picker(&mut self, mode: PickerMode, tx: &mut Tx) {
        // Ctrl+K again closes the palette.
        if matches!(mode, PickerMode::Palette)
            && matches!(self.picker.mode, Some(PickerMode::Palette))
        {
            self.close_picker(tx);
            return;
        }
        self.viewer = None;
        self.popup = None;
        self.picker.mode = Some(mode);
        self.picker.query.clear();
        self.picker.filter.set("");
        tx.focus_when_shown(self.picker.filter.key, false);
    }

    pub(super) fn close_picker(&mut self, tx: &mut Tx) {
        self.picker.mode = None;
        self.focus_main(tx);
    }

    /// What the picker lists for what's typed, best first.
    pub(super) fn choices(&self) -> Vec<Choice> {
        if matches!(self.picker.mode, Some(PickerMode::Emoji(_))) {
            return Vec::new();
        }
        if let Some(PickerMode::Contacts(sharing)) = &self.picker.mode {
            return sharing.choices(&self.picker.query);
        }
        let mut fuzzy = fuzzy::Fuzzy::new(&self.picker.query);
        let mut out = Vec::new();
        if matches!(self.picker.mode, Some(PickerMode::Palette)) {
            use crate::wa::ChatAction;
            let mut commands = vec![
                ("Search messages".to_owned(), PaletteCommand::Search),
                ("Starred messages".to_owned(), PaletteCommand::Starred),
                ("Calls".to_owned(), PaletteCommand::Calls),
                ("New group".to_owned(), PaletteCommand::NewGroup),
                ("Plugins".to_owned(), PaletteCommand::Plugins),
                (
                    "Join a group or call by link".to_owned(),
                    PaletteCommand::JoinGroup,
                ),
                (
                    "New video call link".to_owned(),
                    PaletteCommand::CallLink(true),
                ),
                (
                    "New voice call link".to_owned(),
                    PaletteCommand::CallLink(false),
                ),
                (
                    if self.show_archived {
                        "Back to chats"
                    } else {
                        "Show archived chats"
                    }
                    .to_owned(),
                    PaletteCommand::ToggleArchive,
                ),
                (
                    if self.settings.close_to_tray {
                        "Closing the window: quit wasabi instead"
                    } else {
                        "Closing the window: keep running in the tray"
                    }
                    .to_owned(),
                    PaletteCommand::ToggleCloseToTray,
                ),
            ];
            commands.extend(
                self.plugins
                    .commands
                    .iter()
                    .enumerate()
                    .map(|(ix, c)| (c.title.clone(), PaletteCommand::Plugin(ix))),
            );
            commands.extend(
                self.plugins
                    .panels
                    .iter()
                    .enumerate()
                    .map(|(ix, p)| (format!("Open {}", p.name), PaletteCommand::PluginPanel(ix))),
            );
            use crate::settings::Preview;
            commands.extend(
                [
                    (Preview::Full, "Notifications: show message text"),
                    (Preview::SenderOnly, "Notifications: show only who wrote"),
                    (Preview::Hidden, "Notifications: show only \"New message\""),
                ]
                .into_iter()
                .filter(|(p, _)| *p != self.settings.notification_preview)
                .map(|(p, label)| (label.to_owned(), PaletteCommand::Preview(p))),
            );
            if let Some(chat) = self.selected_chat() {
                if self.attachment.is_none() && self.editing.is_none() && self.replying_to.is_none()
                {
                    use crate::media::Pick;
                    commands.extend([
                        (
                            "Attach photos or video".into(),
                            PaletteCommand::Pick(Pick::Media),
                        ),
                        ("Attach file".into(), PaletteCommand::Pick(Pick::File)),
                        ("Attach sticker".into(), PaletteCommand::Pick(Pick::Sticker)),
                        ("Record voice note".into(), PaletteCommand::Record),
                    ]);
                }
                let name = &chat.name;
                let verb = |on: bool, yes: &str, no: &str| if on { no } else { yes }.to_owned();
                if chat.muted {
                    commands.push((
                        format!("Unmute {name}"),
                        PaletteCommand::Chat(ChatAction::Mute(0)),
                    ));
                } else {
                    commands.extend(mute_choices().into_iter().map(|(label, until)| {
                        (
                            format!("Mute {name}: {}", label.to_lowercase()),
                            PaletteCommand::Chat(ChatAction::Mute(until)),
                        )
                    }));
                }
                if chat.jid.ends_with("@g.us") {
                    commands.extend([
                        (format!("Group info: {name}"), PaletteCommand::GroupInfo),
                        (format!("Leave {name}"), PaletteCommand::LeaveGroup),
                    ]);
                    if self.admin_here() {
                        commands.extend([
                            (format!("Rename {name}"), PaletteCommand::Rename),
                            (
                                format!("Edit the description of {name}"),
                                PaletteCommand::Describe,
                            ),
                            (format!("Add someone to {name}"), PaletteCommand::AddMember),
                            (
                                format!("Invite link for {name}"),
                                PaletteCommand::InviteLink,
                            ),
                        ]);
                    }
                }
                commands.extend([
                    (format!("Search in {name}"), PaletteCommand::SearchChat),
                    (
                        format!("Select messages in {name}"),
                        PaletteCommand::SelectMessages,
                    ),
                    (
                        format!("Create a poll in {name}"),
                        PaletteCommand::CreatePoll,
                    ),
                    (
                        format!("{} {name}", verb(chat.pinned, "Pin", "Unpin")),
                        PaletteCommand::Chat(ChatAction::Pin(!chat.pinned)),
                    ),
                    (
                        format!("{} {name}", verb(chat.archived, "Archive", "Unarchive")),
                        PaletteCommand::Chat(ChatAction::Archive(!chat.archived)),
                    ),
                    (
                        format!("Mark {name} unread"),
                        PaletteCommand::Chat(ChatAction::MarkUnread),
                    ),
                ]);
            }
            out.extend(commands.into_iter().filter_map(|(label, command)| {
                Some((fuzzy.score(&label)?, Choice::Command(label, command)))
            }));
        }
        // Only people can be added to a group or a call.
        let people_only = matches!(
            self.picker.mode,
            Some(PickerMode::AddMember(_) | PickerMode::AddToCall(_))
        );
        let adding = matches!(self.picker.mode, Some(PickerMode::AddToCall(_)));
        let mut chats: Vec<_> = self
            .chats
            .iter()
            .filter(|c| !people_only || c.jid.ends_with("@s.whatsapp.net"))
            .filter(|c| !adding || !self.in_call(&c.jid))
            .filter_map(|c| Some((fuzzy.score(&c.name)?, c)))
            // With no query every chat ties, so the first 50 already win.
            .take(if self.picker.query.is_empty() {
                50
            } else {
                usize::MAX
            })
            .collect();
        // The sort is stable: among equal matches the inbox order holds.
        chats.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        out.extend(chats.into_iter().take(50).map(|(score, c)| {
            (
                score,
                Choice::Chat {
                    jid: c.jid.clone(),
                    name: c.name.clone(),
                },
            )
        }));
        // Best matches first; commands stay ahead of chats among equals.
        out.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        out.into_iter().map(|(_, choice)| choice).collect()
    }

    /// Do what was picked.
    pub(super) fn choose(&mut self, choice: Choice, tx: &mut Tx) {
        // Stays open, so several people can be picked in a row.
        if let (Some(PickerMode::Contacts(sharing)), Choice::Chat { jid, .. }) =
            (&mut self.picker.mode, &choice)
        {
            sharing.toggle(jid);
            self.picker.filter.set("");
            self.picker.query.clear();
            return;
        }
        let mode = self.picker.mode.take();
        // The message box gets the keyboard back, unless the choice moves it
        // elsewhere; whatever it opens asks for focus after this.
        let elsewhere = matches!(
            (&mode, &choice),
            (Some(PickerMode::PluginScope(_)), Choice::Chat { .. })
                | (
                    _,
                    Choice::Command(_, PaletteCommand::Plugins | PaletteCommand::PluginPanel(_))
                )
        );
        if !elsewhere {
            self.focus_main(tx);
        }
        match (mode, choice) {
            (Some(PickerMode::Forward(rows)), Choice::Chat { jid, .. }) => {
                for row in rows {
                    let chat = jid.clone();
                    let _ = self.commands.send(Command::Forward { row, chat });
                }
            }
            (Some(PickerMode::PluginScope(plugin)), Choice::Chat { jid, .. }) => {
                // Stays open, so several chats can be picked in a row.
                self.toggle_plugin_chat(&plugin, &jid);
                self.picker.mode = Some(PickerMode::PluginScope(plugin));
                // Empty the box and show every chat again.
                self.picker.filter.set("");
                self.picker.query.clear();
            }
            (Some(PickerMode::AddMember(chat)), Choice::Chat { jid, .. }) => {
                let _ = self.commands.send(Command::Group {
                    chat,
                    act: crate::wa::GroupAct::Add(jid),
                });
            }
            (Some(PickerMode::AddToCall(seq)), Choice::Chat { jid, .. }) => {
                self.add_to_call(seq, jid);
            }
            (_, Choice::Chat { jid, .. }) => {
                if let Some(chat) = self.chats.iter().find(|c| c.jid == jid)
                    && chat.archived != self.show_archived
                {
                    self.toggle_archive(tx);
                }
                self.open_chat(jid, tx);
            }
            (_, Choice::Command(_, command)) => match command {
                PaletteCommand::Pick(pick) => self.pick(pick, tx),
                PaletteCommand::Record => self.record(tx),
                PaletteCommand::Search => self.scope_search(None, tx),
                PaletteCommand::CreatePoll => self.start_poll(tx),
                PaletteCommand::SearchChat => self.search_open_chat(tx),
                PaletteCommand::NewGroup => self.ask(prompt::Ask::NewGroup, "", tx),
                PaletteCommand::Plugins => self.open_plugins(tx),
                PaletteCommand::Plugin(ix) => self.run_plugin_command(ix),
                PaletteCommand::PluginPanel(ix) => self.open_plugin_panel(ix, tx),
                PaletteCommand::CallLink(video) => self.new_call_link(video),
                PaletteCommand::JoinGroup => self.ask(prompt::Ask::Join, "", tx),
                PaletteCommand::GroupInfo => self.open_info(tx),
                PaletteCommand::Rename => {
                    if let Some(chat) = self.selected_chat() {
                        let (jid, name) = (chat.jid.clone(), chat.name.clone());
                        self.ask(prompt::Ask::Rename(jid), &name, tx);
                    }
                }
                PaletteCommand::Describe => {
                    if let Some(jid) = self.selected.clone() {
                        let now = self.group_description().unwrap_or_default();
                        self.ask(prompt::Ask::Describe(jid), &now, tx);
                    }
                }
                PaletteCommand::AddMember => {
                    if let Some(jid) = self.selected.clone() {
                        self.open_picker(PickerMode::AddMember(jid), tx);
                    }
                }
                PaletteCommand::InviteLink => {
                    if let Some(chat) = self.selected.clone() {
                        let _ = self.commands.send(Command::Group {
                            chat,
                            act: crate::wa::GroupAct::Invite(false),
                        });
                    }
                }
                PaletteCommand::LeaveGroup => {
                    self.open_info(tx);
                    self.arm_leave(tx);
                }
                PaletteCommand::ToggleArchive => self.toggle_archive(tx),
                PaletteCommand::Calls => self.navigate(nav::Page::Calls, false, tx),
                PaletteCommand::Starred => self.navigate(nav::Page::Starred, false, tx),
                PaletteCommand::SelectMessages => self.start_selecting(tx),
                PaletteCommand::ToggleCloseToTray => self.toggle_close_to_tray(tx),
                PaletteCommand::Preview(preview) => {
                    self.settings.notification_preview = preview;
                    if let Err(e) = self.settings.save() {
                        log::warn!("could not save settings: {e:#}");
                    }
                }
                PaletteCommand::Chat(action) => {
                    if let Some(chat) = self.selected.clone() {
                        let _ = self.commands.send(Command::ChatAction { chat, action });
                    }
                }
            },
        }
    }

    /// The picker overlay, over everything else.
    pub(super) fn render_picker(&self) -> El {
        let (width, height) = self.window.get();
        let title = match &self.picker.mode {
            Some(PickerMode::Forward(rows)) if rows.len() > 1 => "Forward messages",
            Some(PickerMode::Forward(_)) => "Forward message",
            Some(PickerMode::AddMember(_)) => "Add to the group",
            Some(PickerMode::AddToCall(_)) => "Add someone to the call",
            Some(PickerMode::Emoji(_)) => "Choose an emoji",
            Some(PickerMode::PluginScope(_)) => "Chats the plugin may use",
            Some(PickerMode::Contacts(_)) => "Share contacts",
            _ => "Go to a chat or command",
        };
        let label = |label: String| {
            text(label)
                .font(BODY)
                .color(color(theme::text()))
                .truncate()
        };
        let rows: Vec<El> = self
            .choices()
            .into_iter()
            .enumerate()
            .map(|(ix, choice)| {
                let row = list_row()
                    .h(56.)
                    // The first choice is what Enter picks.
                    .when(ix == 0, |d| d.fill(color(theme::raised())))
                    .hover_fill(color(theme::raised()));
                let row = match &choice {
                    Choice::Chat { name, jid } => row
                        .key(format!("choice-{jid}"))
                        .label(name.clone())
                        .child(self.portrait(jid, name, 40.))
                        .child(label(name.clone()).grow(1.).min_w(0.))
                        .when(self.plugin_scope_has(jid) || self.sharing_has(jid), |d| {
                            d.child(icon(Icon::Check, 20.).color(color(theme::accent())))
                        }),
                    Choice::Command(name, _) => row
                        .key(format!("choice-{name}"))
                        .label(name.clone())
                        .child(
                            row_slot()
                                .child(icon(Icon::ChevronRight, 20.).color(color(theme::accent()))),
                        )
                        .child(label(name.clone()).grow(1.).min_w(0.)),
                };
                let choice = Cell::new(Some(choice));
                col()
                    .px(10.)
                    .child(row.on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                        if let Some(choice) = choice.take() {
                            s.choose(choice, tx);
                        }
                    }))
            })
            .collect();
        let panel = col()
            .key("picker-panel")
            .size(460., 520.)
            .max_w_full()
            .max_h(height - 32.)
            .radius(16.)
            .clip_rounded(16.)
            .shadow(10., 24., color(0).alpha(0.3))
            .fill(color(theme::panel()))
            .border(1., color(theme::border()))
            // Clicks inside the panel don't close it.
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(Transition::offset(0., 8.))
            .child(
                row()
                    .pl(20.)
                    .pr(12.)
                    .h(56.)
                    .center_y()
                    .justify_between()
                    .gap(8.)
                    .child(
                        text(title)
                            .font(style(18., 600.))
                            .color(color(theme::text()))
                            .truncate()
                            .shrink()
                            .min_w(0.),
                    )
                    .child(
                        round_button("close-picker", "Close", Icon::X)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_picker(tx)),
                    ),
            )
            .child(col().px(16.).pb(8.).child(field_box(
                self.picker.filter.view(|s| Some(&mut s.picker.filter)),
            )))
            .child(
                col()
                    .key("picker-choices")
                    .scroll(ScrollSpec::default())
                    .grow(1.)
                    .min_h(0.)
                    .pb(8.)
                    .children(rows),
            )
            .when_some(self.share_footer(), |d, footer| d.child(footer));
        el().key("picker-overlay")
            .size(width, height)
            .fill(color(0).alpha(0.6))
            .center()
            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_picker(tx))
            .transition(Transition::opacity())
            .child(panel)
    }
}
